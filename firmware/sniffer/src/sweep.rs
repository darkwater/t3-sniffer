//! RSSI sweep: steps the receiver across a range in one bin per display column and reads the
//! RSSI at each, with the LNA fixed at max gain so readings are comparable.
//!
//! Each bin gets [`DWELL`] per sweep, so a sweep of 128 bins takes ~60 ms and a short burst is
//! only caught when it overlaps its bin's turn. Holding a remote's button (or pressing it a few
//! times) fills in the peak hold.

use alloc::{format, string::String, vec, vec::Vec};
use core::fmt::Write;

use embassy_time::{Duration, Instant, Timer};
use screen::Screen;
use t3::{
    board::Radio,
    sx1276::{DataMode, Modulation, RadioConfig},
};

use crate::link::{self, Put};

pub const BINS: usize = screen::WIDTH as usize;
/// PLL lock (~100 µs) plus RSSI settling at the narrowest bandwidths used here.
pub const DWELL: Duration = Duration::from_micros(400);
/// No point drawing faster than this (the flush takes ~25 ms, on the other core).
pub const DISPLAY_INTERVAL: Duration = Duration::from_millis(250);
/// How often a spectrum goes to the client: enough for a smooth waterfall, little enough for BLE.
pub const LINK_INTERVAL: Duration = Duration::from_millis(100);
/// A bin this far above the noise floor gets logged.
const LOG_MARGIN_DB: i16 = 10;

#[derive(Clone, Copy, Debug)]
pub struct SweepConfig {
    pub from_hz: u32,
    pub to_hz: u32,
}

impl SweepConfig {
    /// The whole 868 MHz SRD band.
    pub const DEFAULT: Self = Self {
        from_hz: 863_000_000,
        to_hz: 870_000_000,
    };

    pub fn bin_width(&self) -> u32 {
        (self.to_hz - self.from_hz) / BINS as u32
    }

    pub fn bin_center(&self, bin: usize) -> u32 {
        self.from_hz + self.bin_width() * bin as u32 + self.bin_width() / 2
    }
}

pub async fn run(config: SweepConfig, radio: &mut Radio) -> ! {
    radio.init(&RadioConfig {
        freq_hz: config.bin_center(0),
        modulation: Modulation::Fsk,
        bitrate: 38_400,
        fdev_hz: 20_000,
        // Each bin's passband (2 × single-sideband) about as wide as the bin.
        rx_bw_hz: config.bin_width() / 2,
        mode: DataMode::Continuous { agc: false },
    });
    radio.listen();

    let mut live = vec![0i16; BINS];
    let mut peak = vec![i16::MIN; BINS];
    let mut held = Held::new();
    let mut last_display = Instant::MIN;
    let mut last_link = Instant::MIN;
    loop {
        for (bin, rssi) in live.iter_mut().enumerate() {
            radio.retune(config.bin_center(bin));
            Timer::after(DWELL).await;
            *rssi = radio.rssi();
        }

        for (peak, &live) in peak.iter_mut().zip(&live) {
            *peak = (*peak).max(live);
        }
        held.add(&live);

        if last_link.elapsed() >= LINK_INTERVAL {
            last_link = Instant::now();
            held.send(&config);
        }

        let floor = median(&live);
        log_signals(&config, &live, floor);

        if last_display.elapsed() >= DISPLAY_INTERVAL {
            last_display = Instant::now();
            let (top, &top_rssi) = peak.iter().enumerate().max_by_key(|&(_, p)| p).unwrap();
            let title = format!("{} {top_rssi} fl{floor}", Mhz(config.bin_center(top)));
            crate::oled::show(Screen::Spectrum {
                    title,
                    live: live.clone(),
                    peak: peak.clone(),
                });
        }
    }
}

/// One line per sweep that saw anything: each run of adjacent bins above the floor + margin as
/// `868.11-868.22 (-58 @ 868.17)`.
fn log_signals(config: &SweepConfig, live: &[i16], floor: i16) {
    let mut line = String::new();
    let mut bin = 0;
    while bin < live.len() {
        if live[bin] < floor + LOG_MARGIN_DB {
            bin += 1;
            continue;
        }
        let start = bin;
        let mut top = bin;
        while bin < live.len() && live[bin] >= floor + LOG_MARGIN_DB {
            if live[bin] > live[top] {
                top = bin;
            }
            bin += 1;
        }
        let (from, to) = (Mhz(config.bin_center(start)), Mhz(config.bin_center(bin - 1)));
        let peak = Mhz(config.bin_center(top));
        let _ = write!(line, "  {from}-{to} ({} @ {peak})", live[top]);
    }
    if !line.is_empty() {
        let time = Instant::now().as_millis();
        crate::say!("{time:8}ms floor {floor}:{line}");
    }
}

/// The strongest reading per bin since the last [`Held::send`]: sweeps come faster than
/// [`LINK_INTERVAL`], and sending only the latest would lose short bursts in between.
pub struct Held(Vec<i16>);

impl Held {
    pub fn new() -> Self {
        Self(vec![i16::MIN; BINS])
    }

    pub fn add(&mut self, live: &[i16]) {
        for (held, &live) in self.0.iter_mut().zip(live) {
            *held = (*held).max(live);
        }
    }

    /// Sends what was held as a spectrum and starts over.
    pub fn send(&mut self, config: &SweepConfig) {
        send_spectrum(config, &self.0);
        self.0.fill(i16::MIN);
    }
}

pub fn send_spectrum(config: &SweepConfig, live: &[i16]) {
    let mut msg = link::message(link::SPECTRUM, 8 + live.len());
    msg.put_u32(config.from_hz);
    msg.put_u32(config.to_hz);
    msg.extend(live.iter().map(|&dbm| dbm.clamp(-128, 127) as i8 as u8));
    link::send(msg);
}

pub fn median(values: &[i16]) -> i16 {
    let mut sorted: Vec<i16> = values.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}

/// Hz shown as MHz with two decimals (`868.30`).
pub struct Mhz(pub u32);

impl core::fmt::Display for Mhz {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let khz10 = (self.0 + 5_000) / 10_000;
        write!(f, "{}.{:02}", khz10 / 100, khz10 % 100)
    }
}

/// Hz as MHz with as many decimals as needed (`868`, `868.455`), as the commands take it.
pub struct Mhz6(pub u32);

impl core::fmt::Display for Mhz6 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let (mhz, mut frac, mut digits) = (self.0 / 1_000_000, self.0 % 1_000_000, 6);
        if frac == 0 {
            return write!(f, "{mhz}");
        }
        while frac % 10 == 0 {
            frac /= 10;
            digits -= 1;
        }
        write!(f, "{mhz}.{frac:0digits$}")
    }
}
