//! The display's state ([`Ui`]), the events that change it ([`Event`]) and how it's drawn.

use alloc::{collections::VecDeque, format, string::String, vec::Vec};

use embedded_graphics::{
    mono_font::{
        MonoFont, MonoTextStyle,
        ascii::{FONT_4X6, FONT_5X7, FONT_6X10, FONT_10X20},
    },
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::{Circle, Line, PrimitiveStyle, Rectangle},
    text::{Alignment, Baseline, Text, TextStyleBuilder},
};

use crate::{HEIGHT, WIDTH};

const W: usize = WIDTH as usize;
/// Below the status bar (rows 0–6) and its dotted line (row 7).
const MAIN_TOP: i32 = 9;
/// The last row of the mode's picture; the axis and the ticker go below.
const MAIN_BOTTOM: i32 = 50;
const AXIS_Y: i32 = 52;
const TICKER_Y: i32 = 58;
/// Spectra merged into one waterfall row.
const MERGE: u8 = 2;
/// How long a catch's ping ring expands.
const PING_MS: u64 = 700;
/// Seconds per activity bar, and bars (2 px wide each).
const ACTIVITY_SLOT_MS: u64 = 2_000;
const ACTIVITY_BARS: usize = 64;
/// LoRa chirp animation: pixels per symbol, and how fast the symbols scroll past.
const CHIRP_PX: i32 = 8;
const CHIRP_PX_PER_MS: f32 = 0.09;
/// The whole picture moves by a pixel every so often, so nothing burns into the OLED.
const SHIFT_MS: u64 = 3 * 60 * 1000;

/// 4×4 ordered dither thresholds: a level of n/16 lights n of every 16 pixels, evenly spread.
const BAYER: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeKind {
    Survey,
    Sweep,
    Raw,
    IoHome,
    Lora,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeInfo {
    pub kind: ModeKind,
    /// Status bar, left: `SURVEY`, `MESHTASTIC`, `RAW 868.455`.
    pub title: String,
    /// Ticker while nothing has been caught yet: `868.455 FSK 100k`.
    pub detail: String,
    /// The band shown on the axis (survey, sweep); 0 for none.
    pub from_hz: u32,
    pub to_hz: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    pub count: u32,
    pub freq_hz: u32,
    pub rssi: i16,
    /// 0: unknown.
    pub symbol_us: u32,
    pub duration_us: u32,
    pub first_level: bool,
    /// The first pulses (µs), for the scope trace; the count of all of them is `pulse_count`.
    pub pulses: Vec<u16>,
    pub pulse_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoraPacket {
    pub count: u32,
    pub freq_hz: u32,
    pub sf: u8,
    pub rssi: i16,
    /// Quarter dB.
    pub snr_q: i8,
    pub good: bool,
    pub cr: u8,
    pub sync: u8,
    /// The first bytes, which the chirp animation is drawn from.
    pub bytes: Vec<u8>,
    pub len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Mode(ModeInfo),
    /// RSSI per bin across the mode's band.
    Spectrum(Vec<i16>),
    Capture(Capture),
    Lora(LoraPacket),
    Frame { count: u32, bytes: Vec<u8> },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rec {
    #[default]
    NoCard,
    Recording,
    Off,
    Error,
}

/// What the status bar shows, read fresh for every frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Status {
    pub ble: bool,
    pub rec: Rec,
    /// Local time, once a client has set the clock.
    pub clock: Option<(u8, u8)>,
    pub uptime_s: u32,
}

struct Row {
    dbm: [i8; W],
    /// Columns where something was caught while this row was current.
    marks: u128,
}

pub struct Ui {
    mode: Option<(ModeInfo, u64)>,
    rows: VecDeque<Row>,
    pending: Option<([i8; W], u8)>,
    pending_marks: u128,
    /// Noise floor of the latest row, which the waterfall's shading is relative to.
    floor: i16,
    live: Vec<i16>,
    peak: Vec<i16>,
    last_capture: Option<(Capture, u64)>,
    ping: Option<(i32, u64)>,
    activity: [u16; ACTIVITY_BARS],
    activity_slot: u64,
    lora: Option<(LoraPacket, u64)>,
    lora_good: u32,
    lora_junk: u32,
    frame: Option<(u32, Vec<u8>, u64)>,
}

impl Default for Ui {
    fn default() -> Self {
        Self::new()
    }
}

impl Ui {
    pub fn new() -> Self {
        Self {
            mode: None,
            rows: VecDeque::new(),
            pending: None,
            pending_marks: 0,
            floor: -110,
            live: Vec::new(),
            peak: Vec::new(),
            last_capture: None,
            ping: None,
            activity: [0; ACTIVITY_BARS],
            activity_slot: 0,
            lora: None,
            lora_good: 0,
            lora_junk: 0,
            frame: None,
        }
    }

    /// `now_ms`: any monotonic clock, the same one [`Self::draw`] gets.
    pub fn apply(&mut self, event: Event, now_ms: u64) {
        match event {
            Event::Mode(info) => {
                *self = Self::new();
                self.mode = Some((info, now_ms));
            }
            Event::Spectrum(dbm) => {
                let row = resample(&dbm);
                for (x, &d) in row.iter().enumerate() {
                    if let Some(p) = self.peak.get_mut(x) {
                        *p = (*p).max(d as i16);
                    }
                }
                if self.peak.len() != W {
                    self.peak = row.iter().map(|&d| d as i16).collect();
                }
                self.live = row.iter().map(|&d| d as i16).collect();
                let (merged, n) = match self.pending.take() {
                    None => (row, 1),
                    Some((mut acc, n)) => {
                        for (a, &r) in acc.iter_mut().zip(&row) {
                            *a = (*a).max(r);
                        }
                        (acc, n + 1)
                    }
                };
                if n >= MERGE {
                    self.push_row(merged);
                } else {
                    self.pending = Some((merged, n));
                }
            }
            Event::Capture(capture) => {
                if let Some(x) = self.column(capture.freq_hz) {
                    self.pending_marks |= 1u128 << x;
                    if let Some(row) = self.rows.front_mut() {
                        row.marks |= 1u128 << x;
                    }
                    self.ping = Some((x as i32, now_ms));
                }
                self.count_activity(now_ms);
                self.last_capture = Some((capture, now_ms));
            }
            Event::Lora(packet) => {
                if packet.good {
                    self.lora_good += 1;
                    self.count_activity(now_ms);
                    // In survey, a LoRa packet it followed is a catch on the waterfall too.
                    if let Some(x) = self.column(packet.freq_hz) {
                        self.pending_marks |= 1u128 << x;
                        if let Some(row) = self.rows.front_mut() {
                            row.marks |= 1u128 << x;
                        }
                        self.ping = Some((x as i32, now_ms));
                    }
                    self.lora = Some((packet, now_ms));
                } else {
                    self.lora_junk += 1;
                }
            }
            Event::Frame { count, bytes } => {
                self.count_activity(now_ms);
                self.frame = Some((count, bytes, now_ms));
            }
        }
    }

    fn push_row(&mut self, dbm: [i8; W]) {
        let mut sorted = dbm;
        sorted.sort_unstable();
        self.floor = sorted[W / 2] as i16;
        self.rows.push_front(Row {
            dbm,
            marks: core::mem::take(&mut self.pending_marks),
        });
        self.rows.truncate((MAIN_BOTTOM - MAIN_TOP + 1) as usize);
    }

    fn band(&self) -> Option<(u32, u32)> {
        let (info, _) = self.mode.as_ref()?;
        (info.to_hz > info.from_hz).then_some((info.from_hz, info.to_hz))
    }

    fn column(&self, freq_hz: u32) -> Option<usize> {
        let (from, to) = self.band()?;
        if !(from..to).contains(&freq_hz) {
            return None;
        }
        Some(((freq_hz - from) as u64 * W as u64 / (to - from) as u64) as usize)
    }

    fn count_activity(&mut self, now_ms: u64) {
        let slot = now_ms / ACTIVITY_SLOT_MS;
        let shift = slot.saturating_sub(self.activity_slot) as usize;
        if shift >= ACTIVITY_BARS {
            self.activity = [0; ACTIVITY_BARS];
        } else if shift > 0 {
            self.activity.copy_within(shift.., 0);
            self.activity[ACTIVITY_BARS - shift..].fill(0);
        }
        self.activity_slot = slot;
        self.activity[ACTIVITY_BARS - 1] = self.activity[ACTIVITY_BARS - 1].saturating_add(1);
    }

    /// Draws the whole display for the moment `now_ms`.
    pub fn draw<D: DrawTarget<Color = BinaryColor>>(
        &self,
        status: &Status,
        now_ms: u64,
        target: &mut D,
    ) -> Result<(), D::Error> {
        target.clear(BinaryColor::Off)?;
        // Burn-in protection: a 1 px walk around a square, one step every few minutes.
        let step = (now_ms / SHIFT_MS) % 4;
        let offset = [Point::new(0, 0), Point::new(1, 0), Point::new(1, 1), Point::new(0, 1)];
        let target = &mut target.translated(offset[step as usize]);

        let Some((info, since)) = &self.mode else {
            return splash(now_ms, target);
        };
        self.status_bar(info, status, now_ms, target)?;
        match info.kind {
            ModeKind::Survey => {
                self.waterfall(MAIN_TOP, MAIN_BOTTOM, target)?;
                self.marker_and_ping(now_ms, target)?;
                self.axis(target)?;
            }
            ModeKind::Sweep => {
                self.spectrum(MAIN_TOP, 29, target)?;
                self.waterfall(31, MAIN_BOTTOM, target)?;
                self.axis(target)?;
            }
            ModeKind::Raw => {
                self.scope(MAIN_TOP + 2, 28, target)?;
                self.activity_bars(34, MAIN_BOTTOM, now_ms, target)?;
            }
            ModeKind::IoHome => self.iohome(now_ms, target)?,
            ModeKind::Lora => self.lora(now_ms, *since, target)?,
        }
        let ticker = self.ticker(info, now_ms);
        self.ticker_line(&ticker, target)
    }

    fn status_bar<D: DrawTarget<Color = BinaryColor>>(
        &self,
        info: &ModeInfo,
        status: &Status,
        now_ms: u64,
        target: &mut D,
    ) -> Result<(), D::Error> {
        text(&info.title, Point::new(0, 0), &FONT_4X6, target)?;

        // Right to left: recording, Bluetooth, time.
        let mut x = WIDTH as i32 - 5;
        let blink_on = now_ms % 1000 < 700;
        match status.rec {
            Rec::Recording if blink_on => icon(&REC_ON, Point::new(x, 1), target)?,
            Rec::Recording => {}
            Rec::Off => icon(&REC_OFF, Point::new(x, 1), target)?,
            Rec::Error => text("!", Point::new(x + 1, 0), &FONT_4X6, target)?,
            Rec::NoCard => {}
        }
        if status.rec != Rec::NoCard {
            x -= 7;
        }
        if status.ble {
            icon(&BLUETOOTH, Point::new(x, 0), target)?;
            x -= 7;
        }
        let time = match status.clock {
            Some((h, m)) => {
                let colon = if now_ms % 2000 < 1000 { ':' } else { ' ' };
                format!("{h:02}{colon}{m:02}")
            }
            None => {
                let s = status.uptime_s;
                if s < 3600 {
                    format!("+{}:{:02}", s / 60, s % 60)
                } else {
                    format!("+{}h{:02}", s / 3600, s / 60 % 60)
                }
            }
        };
        let width = time.len() as i32 * 4;
        text(&time, Point::new(x - width + 4, 0), &FONT_4X6, target)?;

        // A dotted line under it.
        target.draw_iter((0..WIDTH as i32).step_by(2).map(|x| Pixel(Point::new(x, 7), BinaryColor::On)))
    }

    /// History of the band, newest at the top: signal strength above the floor as dot density,
    /// catches as solid marks.
    fn waterfall<D: DrawTarget<Color = BinaryColor>>(
        &self,
        top: i32,
        bottom: i32,
        target: &mut D,
    ) -> Result<(), D::Error> {
        let floor = self.floor;
        let pixels = self.rows.iter().take((bottom - top + 1) as usize).enumerate().flat_map(
            move |(r, row)| {
                let y = top + r as i32;
                (0..W).filter_map(move |x| {
                    let marked = row.marks & (3u128 << x.saturating_sub(1)) != 0;
                    // 3 dB above the floor starts showing, 27 dB above is solid.
                    let level = ((row.dbm[x] as i16 - floor - 3) * 16 / 24).clamp(0, 16) as u8;
                    let lit = marked || level > BAYER[y as usize & 3][x & 3];
                    lit.then_some(Pixel(Point::new(x as i32, y), BinaryColor::On))
                })
            },
        );
        target.draw_iter(pixels)
    }

    /// The latest catch: a tick above the waterfall, and a ring expanding from it for a moment.
    fn marker_and_ping<D: DrawTarget<Color = BinaryColor>>(
        &self,
        now_ms: u64,
        target: &mut D,
    ) -> Result<(), D::Error> {
        let Some((x, at)) = self.ping else {
            return Ok(());
        };
        let age = now_ms.saturating_sub(at);
        if age < 10_000 {
            Line::new(Point::new(x, MAIN_TOP - 1), Point::new(x, MAIN_TOP + 1))
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
                .draw(target)?;
        }
        if age < PING_MS {
            let r = 2 + (age * 22 / PING_MS) as u32;
            let area = Rectangle::with_corners(
                Point::new(0, MAIN_TOP),
                Point::new(WIDTH as i32 - 1, MAIN_BOTTOM),
            );
            Circle::with_center(Point::new(x, MAIN_TOP), r * 2)
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
                .draw(&mut target.clipped(&area))?;
        }
        Ok(())
    }

    /// The latest sweep as bars, the peak hold as dots, scaled between the floor and 50 dB
    /// above it.
    fn spectrum<D: DrawTarget<Color = BinaryColor>>(
        &self,
        top: i32,
        bottom: i32,
        target: &mut D,
    ) -> Result<(), D::Error> {
        let lo = self.floor - 3;
        let y = |dbm: i16| bottom - ((dbm - lo).clamp(0, 50) as i32 * (bottom - top) / 50);
        for (x, &dbm) in self.live.iter().enumerate() {
            let y = y(dbm);
            if y < bottom {
                Line::new(Point::new(x as i32, y), Point::new(x as i32, bottom))
                    .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
                    .draw(target)?;
            }
        }
        target.draw_iter(
            self.peak
                .iter()
                .enumerate()
                .map(|(x, &dbm)| Pixel(Point::new(x as i32, y(dbm).min(bottom - 1)), BinaryColor::On)),
        )
    }

    /// Ticks along the band every 1, 2, 5, … MHz, a longer one every fifth; the 868.0–868.6
    /// and 869.4–869.65 MHz sub-bands (where most devices live) underlined.
    fn axis<D: DrawTarget<Color = BinaryColor>>(&self, target: &mut D) -> Result<(), D::Error> {
        let Some((from, to)) = self.band() else {
            return Ok(());
        };
        let span_mhz = (to - from) / 1_000_000;
        let step = [1, 2, 5, 10, 20, 50, 100]
            .into_iter()
            .find(|s| span_mhz / s <= 20)
            .unwrap_or(200);
        let mut mhz = from.div_ceil(1_000_000).div_ceil(step) * step;
        while mhz * 1_000_000 < to {
            if let Some(x) = self.column(mhz * 1_000_000) {
                let len = if mhz % (step * 5) == 0 { 2 } else { 1 };
                Line::new(Point::new(x as i32, AXIS_Y), Point::new(x as i32, AXIS_Y + len))
                    .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
                    .draw(target)?;
            }
            mhz += step;
        }
        for (a, b) in [(868_000_000, 868_600_000), (869_400_000, 869_650_000)] {
            if let (Some(xa), Some(xb)) = (self.column(a), self.column(b)) {
                target.draw_iter(
                    (xa..=xb).map(|x| Pixel(Point::new(x as i32, AXIS_Y - 1), BinaryColor::On)),
                )?;
            }
        }
        Ok(())
    }

    /// The last capture's demodulated signal, a few dozen symbols of it.
    fn scope<D: DrawTarget<Color = BinaryColor>>(
        &self,
        top: i32,
        bottom: i32,
        target: &mut D,
    ) -> Result<(), D::Error> {
        let Some((c, _)) = &self.last_capture else {
            // Flat line while waiting.
            return Line::new(Point::new(0, bottom), Point::new(WIDTH as i32 - 1, bottom))
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
                .draw(target);
        };
        let total: u32 = c.pulses.iter().map(|&p| p as u32).sum::<u32>().max(1);
        // ~2 px per symbol when the symbol rate is known, otherwise everything we have.
        let us_per_px = if c.symbol_us > 0 { (c.symbol_us as f32 / 2.0).max(0.25) } else { total as f32 / W as f32 };
        let style = PrimitiveStyle::with_stroke(BinaryColor::On, 1);
        let mut level = c.first_level;
        let mut x = 0.0f32;
        for &pulse in &c.pulses {
            let y = if level { top } else { bottom };
            let x2 = x + pulse as f32 / us_per_px;
            Line::new(Point::new(x as i32, y), Point::new((x2 as i32).min(W as i32 - 1), y))
                .into_styled(style)
                .draw(target)?;
            if x2 >= W as f32 {
                break;
            }
            Line::new(Point::new(x2 as i32, top), Point::new(x2 as i32, bottom))
                .into_styled(style)
                .draw(target)?;
            x = x2;
            level = !level;
        }
        Ok(())
    }

    /// Catches per 2 s over the last ~2 minutes, newest on the right.
    fn activity_bars<D: DrawTarget<Color = BinaryColor>>(
        &self,
        top: i32,
        bottom: i32,
        now_ms: u64,
        target: &mut D,
    ) -> Result<(), D::Error> {
        let shift = (now_ms / ACTIVITY_SLOT_MS).saturating_sub(self.activity_slot) as usize;
        let max = self.activity.iter().copied().max().unwrap_or(0).max(4) as i32;
        for i in 0..ACTIVITY_BARS {
            let n = if i + shift < ACTIVITY_BARS { self.activity[i + shift] } else { 0 } as i32;
            let x = i as i32 * 2;
            let h = if n == 0 { 0 } else { 1 + n * (bottom - top) / max };
            if h > 0 {
                Rectangle::new(Point::new(x, bottom - h + 1), Size::new(1, h as u32))
                    .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
                    .draw(target)?;
            }
        }
        // Baseline, dotted.
        target.draw_iter((0..WIDTH as i32).step_by(4).map(|x| Pixel(Point::new(x, bottom + 1), BinaryColor::On)))
    }

    fn iohome<D: DrawTarget<Color = BinaryColor>>(
        &self,
        now_ms: u64,
        target: &mut D,
    ) -> Result<(), D::Error> {
        let count = self.frame.as_ref().map_or(0, |(c, _, _)| *c);
        text(&format!("{count}"), Point::new(0, MAIN_TOP + 1), &FONT_10X20, target)?;
        text("frames", Point::new(0, MAIN_TOP + 21), &FONT_4X6, target)?;
        if let Some((_, b, _)) = &self.frame
            && b.len() >= 9
        {
            let hex = |s: &[u8]| s.iter().map(|x| format!("{x:02x}")).collect::<String>();
            text(&format!("{}>{}", hex(&b[5..8]), hex(&b[2..5])), Point::new(56, MAIN_TOP + 3), &FONT_5X7, target)?;
            text(&format!("cmd {:02x}", b[8]), Point::new(56, MAIN_TOP + 12), &FONT_5X7, target)?;
        }
        self.activity_bars(36, MAIN_BOTTOM, now_ms, target)
    }

    /// Left: a spectrogram of the last packet's chirps (preamble, sync, then one chirp per
    /// byte), scrolling past when it arrives. Right: counts and signal quality.
    fn lora<D: DrawTarget<Color = BinaryColor>>(
        &self,
        now_ms: u64,
        since: u64,
        target: &mut D,
    ) -> Result<(), D::Error> {
        let area = Rectangle::with_corners(Point::new(0, MAIN_TOP), Point::new(63, MAIN_BOTTOM));
        let h = MAIN_BOTTOM - MAIN_TOP + 1;
        // A packet scrolls past once; otherwise (and afterwards) a faint preamble loops slowly.
        let passing = self.lora.as_ref().and_then(|(p, at)| {
            let symbols = chirp_symbols(p);
            let head = (now_ms.saturating_sub(*at) as f32 * CHIRP_PX_PER_MS) as i32;
            (head < symbols.len() as i32 * CHIRP_PX + 64).then_some((symbols, head))
        });
        let solid = passing.is_some();
        let (symbols, head) = passing.unwrap_or_else(|| {
            let symbols = [Symbol::Up(0); 8].to_vec();
            let head = (now_ms.saturating_sub(since) as f32 * 0.01) as i32;
            (symbols, head)
        });
        let stream_px = symbols.len() as i32 * CHIRP_PX;
        let mut prev: Option<Point> = None;
        for x in 0..64 {
            // The stream enters from the right.
            let s = head - (63 - x);
            let s = if solid { s } else { s.rem_euclid(stream_px) };
            if s < 0 || s >= stream_px {
                prev = None;
                continue;
            }
            let (sym, t) = (symbols[(s / CHIRP_PX) as usize], s % CHIRP_PX);
            let rel = match sym {
                Symbol::Up(v) => (v as i32 * h / 256 + t * h / CHIRP_PX) % h,
                Symbol::Down => h - 1 - t * h / CHIRP_PX,
            };
            let p = Point::new(x, MAIN_BOTTOM - rel);
            match prev {
                // Solid while a packet passes, every other pixel while listening.
                Some(q) if (p.y - q.y).abs() < h / 2 => {
                    let points = Line::new(q, p).points().skip(1);
                    let lit = points.filter(|pt| solid || (pt.x + pt.y) % 2 == 0);
                    target.clipped(&area).draw_iter(lit.map(|pt| Pixel(pt, BinaryColor::On)))?;
                }
                _ => Pixel(p, BinaryColor::On).draw(target)?,
            }
            prev = Some(p);
        }

        let right = 68;
        text(&format!("{}", self.lora_good), Point::new(right, MAIN_TOP + 1), &FONT_10X20, target)?;
        let noise = if self.lora_junk > 0 { format!("pkts +{} noise", self.lora_junk) } else { "pkts".into() };
        text(&noise, Point::new(right, MAIN_TOP + 21), &FONT_4X6, target)?;
        if let Some((p, _)) = &self.lora {
            let snr = p.snr_q as i32 * 10 / 4;
            text(&format!("{} dBm", p.rssi), Point::new(right, MAIN_TOP + 29), &FONT_5X7, target)?;
            text(
                &format!("SNR {}{}.{}", if snr < 0 { "-" } else { "" }, snr.abs() / 10, snr.abs() % 10),
                Point::new(right, MAIN_TOP + 37),
                &FONT_5X7,
                target,
            )?;
        }
        Ok(())
    }

    fn ticker(&self, info: &ModeInfo, now_ms: u64) -> String {
        let age = |at: u64| {
            let s = now_ms.saturating_sub(at) / 1000;
            match s {
                0..60 => format!("{s}s"),
                60..3600 => format!("{}m", s / 60),
                _ => format!("{}h", s / 3600),
            }
        };
        match info.kind {
            ModeKind::Survey
                if self.lora.as_ref().map(|(_, at)| *at)
                    > self.last_capture.as_ref().map(|(_, at)| *at) =>
            {
                let (p, at) = self.lora.as_ref().unwrap();
                format!("LoRa {} SF{} {}B {} {}", mhz3(p.freq_hz), p.sf, p.len, p.rssi, age(*at))
            }
            ModeKind::Survey | ModeKind::Raw => match &self.last_capture {
                Some((c, at)) => {
                    let rate = if c.symbol_us > 0 { format!(" {}", baud(c.symbol_us)) } else { String::new() };
                    if info.kind == ModeKind::Survey {
                        format!("#{} {} {}{rate} {}", c.count, mhz3(c.freq_hz), c.rssi, age(*at))
                    } else {
                        format!("#{} {}dBm{rate} {}p {}", c.count, c.rssi, c.pulse_count, age(*at))
                    }
                }
                None if info.kind == ModeKind::Survey => {
                    format!("watching{}", &"..."[..(now_ms / 500 % 4) as usize])
                }
                None => info.detail.clone(),
            },
            ModeKind::Sweep => match self.peak.iter().enumerate().max_by_key(|&(_, p)| p) {
                Some((x, &p)) if !self.peak.is_empty() => {
                    let (from, to) = self.band().unwrap_or((0, 0));
                    let hz = from + ((to - from) as u64 * (2 * x as u64 + 1) / (2 * W as u64)) as u32;
                    format!("pk {} {} fl {}", mhz3(hz), p, self.floor)
                }
                _ => info.detail.clone(),
            },
            ModeKind::Lora => match &self.lora {
                Some((p, at)) => format!("{}B 4/{} {} ago", p.len, p.cr, age(*at)),
                None => info.detail.clone(),
            },
            ModeKind::IoHome => match &self.frame {
                Some((count, b, at)) => format!("#{count} len {} {} ago", b.len(), age(*at)),
                None => info.detail.clone(),
            },
        }
    }

    /// The ticker, centered; with a band, its edges at the ends.
    fn ticker_line<D: DrawTarget<Color = BinaryColor>>(
        &self,
        message: &str,
        target: &mut D,
    ) -> Result<(), D::Error> {
        let mut message: String = message.chars().take(32).collect();
        if let Some((from, to)) = self.band() {
            let (a, b) = (format!("{}", from / 1_000_000), format!("{}", to / 1_000_000));
            text(&a, Point::new(0, TICKER_Y), &FONT_4X6, target)?;
            text(&b, Point::new(WIDTH as i32 - 4 * b.len() as i32, TICKER_Y), &FONT_4X6, target)?;
            let room = 32 - a.len() - b.len() - 2;
            message = message.chars().take(room).collect();
        }
        let style = TextStyleBuilder::new().alignment(Alignment::Center).baseline(Baseline::Top).build();
        Text::with_text_style(
            &message,
            Point::new(WIDTH as i32 / 2, TICKER_Y),
            MonoTextStyle::new(&FONT_4X6, BinaryColor::On),
            style,
        )
        .draw(target)?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Symbol {
    /// An upchirp starting at this fraction (of 256) of the band.
    Up(u8),
    Down,
}

/// A LoRa frame as drawn: 8 preamble upchirps, the sync word's two nibbles, 2 downchirps, then
/// one chirp per payload byte (the real thing has one per SF bits, but this keeps its shape).
fn chirp_symbols(p: &LoraPacket) -> Vec<Symbol> {
    let mut s = Vec::new();
    s.extend([Symbol::Up(0); 8]);
    s.push(Symbol::Up(p.sync & 0xF0));
    s.push(Symbol::Up(p.sync << 4));
    s.extend([Symbol::Down; 2]);
    s.extend(p.bytes.iter().take(40).map(|&b| Symbol::Up(b)));
    s
}

fn splash<D: DrawTarget<Color = BinaryColor>>(now_ms: u64, target: &mut D) -> Result<(), D::Error> {
    text("t3", Point::new(10, 8), &FONT_10X20, target)?;
    text("sniffer", Point::new(34, 16), &FONT_6X10, target)?;
    text("868 MHz", Point::new(84, 18), &FONT_4X6, target)?;
    // A carrier drifting by.
    let phase = (now_ms / 20) as usize;
    let mut prev = None;
    for x in 0..WIDTH as i32 {
        let y = 48 + SINE[(x as usize * 3 + phase) % SINE.len()] as i32 * 7 / 127;
        let p = Point::new(x, y);
        if let Some(q) = prev {
            Line::new(q, p).into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1)).draw(target)?;
        }
        prev = Some(p);
    }
    Ok(())
}

/// One period of a sine, -127..127.
const SINE: [i8; 32] = [
    0, 25, 49, 71, 90, 106, 117, 125, 127, 125, 117, 106, 90, 71, 49, 25, 0, -25, -49, -71, -90,
    -106, -117, -125, -127, -125, -117, -106, -90, -71, -49, -25,
];

/// `bins` resampled to one per column (max of the bins in a column), clamped to i8.
fn resample(bins: &[i16]) -> [i8; W] {
    let mut out = [i8::MIN; W];
    if bins.is_empty() {
        return out;
    }
    for (i, &d) in bins.iter().enumerate() {
        let x = i * W / bins.len();
        out[x] = out[x].max(d.clamp(-128, 127) as i8);
    }
    // Columns no bin landed in (fewer bins than columns): copy the left neighbour.
    for x in 1..W {
        if out[x] == i8::MIN {
            out[x] = out[x - 1];
        }
    }
    out
}

fn mhz3(hz: u32) -> String {
    let khz = (hz + 500) / 1000;
    format!("{}.{:03}", khz / 1000, khz % 1000)
}

fn baud(symbol_us: u32) -> String {
    let bd = 1_000_000 / symbol_us.max(1);
    if bd >= 1000 { format!("{}.{}k", bd / 1000, bd % 1000 / 100) } else { format!("{bd}") }
}

fn text<D: DrawTarget<Color = BinaryColor>>(
    s: &str,
    at: Point,
    font: &'static MonoFont<'static>,
    target: &mut D,
) -> Result<(), D::Error> {
    Text::with_baseline(s, at, MonoTextStyle::new(font, BinaryColor::On), Baseline::Top).draw(target)?;
    Ok(())
}

/// 5 px wide bitmaps, one byte per row, bit 4 leftmost.
fn icon<D: DrawTarget<Color = BinaryColor>>(rows: &[u8], at: Point, target: &mut D) -> Result<(), D::Error> {
    target.draw_iter(rows.iter().enumerate().flat_map(|(y, &bits)| {
        (0..5).filter(move |x| bits & (0x10 >> x) != 0).map(move |x| Pixel(at + Point::new(x, y as i32), BinaryColor::On))
    }))
}

const BLUETOOTH: [u8; 7] = [0b00110, 0b10101, 0b01110, 0b00100, 0b01110, 0b10101, 0b00110];
const REC_ON: [u8; 5] = [0b01110, 0b11111, 0b11111, 0b11111, 0b01110];
const REC_OFF: [u8; 5] = [0b01110, 0b10001, 0b10001, 0b10001, 0b01110];

#[allow(dead_code)]
const _: () = assert!(HEIGHT == 64);
