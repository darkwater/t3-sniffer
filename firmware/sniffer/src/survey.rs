//! Survey: for finding out what's around, unattended. Watches the range for anything that
//! transmits, and captures each signal like [`raw`](crate::raw), with its frequency. Also sends
//! a spectrum like [`sweep`](crate::sweep) now and then.
//!
//! Detecting short bursts is the hard part: a sweep of 128 narrow bins takes ~60 ms and looks at
//! each bin for 0.4 ms of that, so it would notice a 5 ms burst less than one time in ten.
//! Instead, the range is watched in [`WATCH_STEP_HZ`] wide steps at the receiver's widest
//! bandwidth, where the RSSI settles quickly: 14 steps over 863–870, a round every ~5 ms.
//! When a step rises clearly above its noise floor, the signal is located at
//! [`CAPTURE_BW_HZ`] resolution within the step and captured. The price is ~10 dB of
//! sensitivity against a narrow sweep.
//!
//! - Each step has its own floor, which follows the readings down quickly and up slowly, so a
//!   transmitter that's always on stops triggering after a while.
//! - Captures miss the first few ms of a burst (the time to notice and locate it), so they show
//!   the frequency, timing, symbol rate and the rest of the frame.
//! - Captures use FSK demodulation; OOK signals come out as noise in the pulses, but still get
//!   their frequency, strength and duration recorded.
//! - LoRa comes out of the FSK demodulator as a telltale pattern: the chirps' sweep crosses
//!   the slicer about twice per symbol, so the longer pulses are of similar length and their
//!   pattern repeats once per symbol (see [`chirp_symbol_us`]). When a capture looks like
//!   that, the survey follows it: the radio switches to LoRa on the
//!   nearest standard channel, with a spreading factor and bandwidth that fit the symbol time
//!   and the LoRaWAN sync word first, and listens for a few seconds (longer while packets come
//!   in: such devices tend to send in bursts). Settings that worked are remembered per channel;
//!   otherwise the next follow there tries the next combination. See [`Follow`].
//! - The detailed spectrum takes ~60 ms, during which bursts are only seen if they're strong
//!   enough to stand out in the narrow sweep too, so it's done every [`SPECTRUM_INTERVAL`].
//! - The capture bandwidth's noise floor, which sets where captures start and end, is measured
//!   again every [`CAPTURE_FLOOR_INTERVAL`]: on the move it changes by 10 dB and more. A
//!   capture only starts when two readings in a row are above the start threshold.

use alloc::{vec, vec::Vec};

use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Instant, Timer};
use esp_hal::gpio::Input;
use t3::{
    board::Radio,
    sx1276::{DataMode, LoraConfig, Modulation, RadioConfig, rx_bw_actual},
};

use crate::{
    lora,
    raw::{self, End, MaybeAnalysis},
    sweep::{BINS, DWELL, Mhz6, SweepConfig, median},
};

/// Width of a watch step: the receiver's widest setting (250 kHz single-sideband).
const WATCH_STEP_HZ: u32 = 500_000;
const WATCH_BW_HZ: u32 = WATCH_STEP_HZ / 2;
/// PLL lock plus RSSI settling at the watch bandwidth.
const WATCH_DWELL: Duration = Duration::from_micros(150);
/// A step this far above its floor is looked into.
const MARGIN_DB: i16 = 14;
const CAPTURE_BW_HZ: u32 = 100_000;
/// Locating a signal within a step: positions this far apart, measured at the capture bandwidth.
const LOCATE_STEP_HZ: u32 = 100_000;
const LOCATE_DWELL: Duration = Duration::from_micros(200);
/// Between the two readings that must both be above the start threshold for a capture.
const START_CONFIRM: Duration = Duration::from_micros(100);
/// A capture ends when the RSSI falls to this far above the capture bandwidth's noise floor.
const END_MARGIN_DB: i16 = 6;
/// Don't look into the same step again for this long, so a long transmission doesn't keep the
/// survey from watching the rest; longer if it ran into the capture time limit.
const COOLDOWN: Duration = Duration::from_millis(50);
const COOLDOWN_LONG: Duration = Duration::from_secs(2);
/// Floors in 1/16 dB. Down: a quarter of the way to a lower reading per round. Up: at most this
/// much per round.
const FLOOR_RISE: i32 = 1;
/// Rounds per floor update: rising by 1/16 dB per ~50 ms is ~1.2 dB/s.
const FLOOR_ROUNDS: u32 = 16;
const SPECTRUM_INTERVAL: Duration = Duration::from_millis(250);
/// The capture bandwidth's noise floor is measured again this often (~13 ms each), since it
/// changes with the surroundings, especially on the move.
const CAPTURE_FLOOR_INTERVAL: Duration = Duration::from_secs(10);
/// A change of the capture end threshold this big is logged.
const CAPTURE_FLOOR_LOG_DB: i16 = 3;

/// Per-frequency noise floors with the update rule above.
struct Floors(Option<Vec<i32>>);

impl Floors {
    fn above(&self, i: usize, rssi: i16) -> bool {
        self.0
            .as_ref()
            .is_some_and(|f| (rssi as i32) * 16 >= f[i] + MARGIN_DB as i32 * 16)
    }

    fn update(&mut self, readings: &[i16]) {
        match &mut self.0 {
            None => self.0 = Some(readings.iter().map(|&r| r as i32 * 16).collect()),
            Some(floor) => {
                for (f, &r) in floor.iter_mut().zip(readings) {
                    let r = r as i32 * 16;
                    if r < *f {
                        *f -= (*f - r + 3) / 4;
                    } else {
                        *f += (r - *f).min(FLOOR_RISE);
                    }
                }
            }
        }
    }
}

struct Survey<'a, 'd> {
    config: SweepConfig,
    radio: &'a mut Radio,
    dio2: &'a mut Input<'d>,
    end_threshold: i16,
    count: u32,
    follow: Follow,
}

/// Listening to a LoRa transmission the survey noticed: [`FOLLOW`] at first, extended by
/// [`FOLLOW_MORE`] per good packet, at most [`FOLLOW_MAX`].
const FOLLOW: Duration = Duration::from_secs(3);
const FOLLOW_MORE: Duration = Duration::from_secs(2);
const FOLLOW_MAX: Duration = Duration::from_secs(10);
/// After a channel's combinations have all been tried without a packet, leave it alone this
/// long; after a successful follow, this long.
const FOLLOW_GIVE_UP: Duration = Duration::from_secs(60);
const FOLLOW_AGAIN: Duration = Duration::from_secs(10);
/// After a follow without packets, no follow on a channel without learned settings for this
/// long, whatever the channel: the survey is deaf to everything else while following, and
/// noise or other modulations can look like chirps several times a minute.
const FOLLOW_PAUSE: Duration = Duration::from_secs(15);
/// Where LoRa usually is: the EU868 LoRaWAN channels, Meshtastic and MeshCore.
const LORA_CHANNELS: [u32; 10] = [
    868_100_000, 868_300_000, 868_500_000, 867_100_000, 867_300_000, 867_500_000, 867_700_000,
    867_900_000, 869_525_000, 869_618_000,
];
/// LoRaWAN, private (incl. MeshCore), Meshtastic.
const LORA_SYNCS: [u8; 3] = [0x34, 0x12, 0x2B];

/// Per channel: settings that worked, or how many combinations have been tried, and when it
/// may be followed next.
struct Follow {
    channels: Vec<FollowChannel>,
    /// No follows on unlearned channels before this; see [`FOLLOW_PAUSE`].
    paused_until: Instant,
    lora: lora::Counter,
}

impl Default for Follow {
    fn default() -> Self {
        Self { channels: Vec::new(), paused_until: Instant::MIN, lora: lora::Counter::default() }
    }
}

struct FollowChannel {
    freq_hz: u32,
    learned: Option<LoraConfig>,
    attempts: usize,
    next: Instant,
}

/// The symbol time a chirp-looking capture suggests, if it looks like one: most pulses of 60 µs
/// and up within 35% of their median.
///
/// Each chirp crosses the slicer where its sweep passes the capture frequency and again where
/// it wraps around, so the level repeats once per symbol. How a symbol splits into high and low
/// depends on how far off the channel the capture is (centred: about half and half; off by more
/// than half the bandwidth: one long pulse and a glitch), so the symbol time is taken as the
/// median distance between starts of long pulses of the same level, the level with the most
/// long-pulse time.
fn chirp_symbol_us(pulses: &[u32]) -> Option<u32> {
    let mut long: Vec<u32> = pulses.iter().copied().filter(|&p| p >= 60).collect();
    if long.len() < 12 {
        return None;
    }
    long.sort_unstable();
    let median = long[long.len() / 2];
    let near = long.iter().filter(|&&p| p * 100 >= median * 65 && p * 100 <= median * 135).count();
    if near * 10 < long.len() * 6 {
        return None;
    }

    let mut starts: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
    let mut total = [0u32; 2];
    let mut t = 0u32;
    for (i, &p) in pulses.iter().enumerate() {
        if p >= 60 {
            starts[i % 2].push(t);
            total[i % 2] += p;
        }
        t += p;
    }
    let starts = if total[0] >= total[1] { &starts[0] } else { &starts[1] };
    let mut gaps: Vec<u32> = starts.windows(2).map(|w| w[1] - w[0]).collect();
    if gaps.is_empty() {
        return None;
    }
    gaps.sort_unstable();
    Some(gaps[gaps.len() / 2])
}

/// (SF, bandwidth) pairs whose symbol time is within 50% of `symbol_us`, closest first. The
/// estimate is rough (two captures of what was probably the same device: 580 and 372 µs).
fn lora_candidates(symbol_us: u32) -> Vec<(u8, u32)> {
    let mut out: Vec<(u8, u32, u32)> = Vec::new();
    for bw in [125_000u32, 250_000, 62_500, 500_000] {
        for sf in 7..=12u8 {
            let t = ((1u64 << sf) * 1_000_000 / bw as u64) as u32;
            let diff = t.abs_diff(symbol_us);
            if diff * 100 <= symbol_us * 50 {
                out.push((sf, bw, diff));
            }
        }
    }
    out.sort_by_key(|&(_, _, diff)| diff);
    out.into_iter().map(|(sf, bw, _)| (sf, bw)).collect()
}

/// The standard LoRa channel nearest to `freq_hz` if there's one within 150 kHz.
fn lora_channel(freq_hz: u32) -> u32 {
    LORA_CHANNELS
        .iter()
        .copied()
        .min_by_key(|c| c.abs_diff(freq_hz))
        .filter(|c| c.abs_diff(freq_hz) <= 150_000)
        .unwrap_or(freq_hz)
}

fn fsk_init(radio: &mut Radio, config: &SweepConfig) {
    radio.init(&RadioConfig {
        freq_hz: config.from_hz,
        modulation: Modulation::Fsk,
        bitrate: 38_400,
        fdev_hz: 20_000,
        rx_bw_hz: WATCH_BW_HZ,
        mode: DataMode::Continuous { agc: false },
    });
    radio.listen();
}

#[allow(clippy::large_stack_frames, reason = "the capture and its analysis")]
pub async fn run(config: SweepConfig, radio: &mut Radio, dio2: &mut Input<'_>) -> ! {
    fsk_init(radio, &config);

    let span = config.to_hz - config.from_hz;
    let steps: Vec<u32> = (0..span.div_ceil(WATCH_STEP_HZ))
        .map(|i| (config.from_hz + i * WATCH_STEP_HZ + WATCH_STEP_HZ / 2).min(config.to_hz))
        .collect();

    let mut survey = Survey {
        end_threshold: 0,
        config,
        radio,
        dio2,
        count: 0,
        follow: Follow::default(),
    };
    survey.end_threshold = survey.capture_floor().await + END_MARGIN_DB;
    crate::say!(
        "Survey: {}-{} MHz in {} steps of {} kHz, captures at {} kHz until below {} dBm",
        Mhz6(config.from_hz),
        Mhz6(config.to_hz),
        steps.len(),
        WATCH_STEP_HZ / 1000,
        rx_bw_actual(CAPTURE_BW_HZ) / 1000,
        survey.end_threshold,
    );

    let mut floors = Floors(None);
    let mut readings = vec![0i16; steps.len()];
    let mut lowest = vec![i16::MAX; steps.len()];
    let mut cooldown = vec![Instant::MIN; steps.len()];
    let mut rounds = 0;
    let mut spectrum = vec![0i16; BINS];
    let mut last_spectrum = Instant::MIN;
    let mut last_capture_floor = Instant::now();
    let mut logged_threshold = survey.end_threshold;
    loop {
        survey.radio.set_continuous(WATCH_BW_HZ, false);
        for (i, &freq) in steps.iter().enumerate() {
            survey.radio.retune(freq);
            Timer::after(WATCH_DWELL).await;
            let rssi = survey.radio.rssi();
            readings[i] = rssi;
            lowest[i] = lowest[i].min(rssi);
            if floors.above(i, rssi) && Instant::now() >= cooldown[i] {
                let (long, chirp) = survey.locate_and_capture(freq, WATCH_STEP_HZ).await;
                if let Some((at, symbol_us)) = chirp {
                    survey.follow_lora(at, symbol_us).await;
                }
                cooldown[i] = Instant::now() + if long { COOLDOWN_LONG } else { COOLDOWN };
                survey.radio.set_continuous(WATCH_BW_HZ, false);
            }
        }
        // The floors follow the quietest reading of each step over a few rounds, so a burst
        // that's just being looked into doesn't raise them.
        rounds += 1;
        if rounds % FLOOR_ROUNDS == 0 || floors.0.is_none() {
            floors.update(&lowest);
            lowest.fill(i16::MAX);
        }

        if last_spectrum.elapsed() >= SPECTRUM_INTERVAL {
            last_spectrum = Instant::now();
            survey.spectrum(&mut spectrum).await;
            crate::sweep::send_spectrum(&survey.config, &spectrum);
            crate::oled::send(screen::Event::Spectrum(spectrum.clone()));
        }

        if last_capture_floor.elapsed() >= CAPTURE_FLOOR_INTERVAL {
            last_capture_floor = Instant::now();
            survey.end_threshold = survey.capture_floor().await + END_MARGIN_DB;
            if survey.end_threshold.abs_diff(logged_threshold) >= CAPTURE_FLOOR_LOG_DB as u16 {
                logged_threshold = survey.end_threshold;
                crate::say!("Captures now until below {} dBm", survey.end_threshold);
            }
        }
    }
}

impl Survey<'_, '_> {
    /// Finds the strongest [`LOCATE_STEP_HZ`] position within `span` around `center` and
    /// captures there, if it's still on. Says whether the capture ran into the time limit, and
    /// where and at what symbol time it looked like LoRa.
    #[allow(clippy::large_stack_frames, reason = "the capture and its analysis")]
    async fn locate_and_capture(&mut self, center: u32, span: u32) -> (bool, Option<(u32, u32)>) {
        self.radio.set_continuous(CAPTURE_BW_HZ, false);
        let positions = (span / LOCATE_STEP_HZ).max(1);
        let first = center - (positions - 1) * LOCATE_STEP_HZ / 2;
        let (mut best, mut best_rssi) = (center, i16::MIN);
        for p in 0..positions {
            let freq = first + p * LOCATE_STEP_HZ;
            self.radio.retune(freq);
            Timer::after(LOCATE_DWELL).await;
            let rssi = self.radio.rssi();
            if rssi > best_rssi {
                (best, best_rssi) = (freq, rssi);
            }
        }

        self.radio.set_continuous(CAPTURE_BW_HZ, true);
        self.radio.retune(best);
        Timer::after(LOCATE_DWELL).await;
        let time = Instant::now().as_millis();
        // Two readings in a row, so a noise peak doesn't start a capture.
        let start = self.end_threshold + raw::HYSTERESIS_DB;
        let rssi = self.radio.rssi();
        if rssi < start {
            return (false, None); // gone already
        }
        Timer::after(START_CONFIRM).await;
        if self.radio.rssi() < start {
            return (false, None);
        }
        let (radio, dio2, threshold) = (&mut *self.radio, &*self.dio2, self.end_threshold);
        let capture = critical_section::with(|_| raw::capture(radio, dio2, threshold));
        self.count += 1;
        let count = self.count;
        let end = match capture.end {
            End::SignalGone => "",
            End::BufferFull => " (buffer full)",
            End::Timeout => " (timed out)",
        };
        let analysis = raw::analyze(&capture.pulses);
        let analysis = MaybeAnalysis(&analysis);
        crate::say!(
            "{time:8}ms #{count} rssi {rssi} dBm at {} MHz, {} pulses in {} µs{end}, {analysis}",
            Mhz6(best),
            capture.pulses.len(),
            capture.duration_us,
        );
        raw::send_capture(best, time as u32, count, rssi, &capture, analysis.0.as_ref());
        let symbol_us = analysis.0.as_ref().map_or(0, |a| a.symbol_us);
        crate::oled::send(raw::display_capture(count, best, rssi, &capture, symbol_us));
        let chirp = chirp_symbol_us(&capture.pulses).map(|t| (best, t));
        (matches!(capture.end, End::Timeout), chirp)
    }

    /// Listens to what looked like LoRa at `freq_hz`, then goes back to FSK.
    #[allow(clippy::large_stack_frames, reason = "the packet buffer")]
    async fn follow_lora(&mut self, freq_hz: u32, symbol_us: u32) {
        let channel = lora_channel(freq_hz);
        let now = Instant::now();
        let index = match self.follow.channels.iter().position(|c| c.freq_hz == channel) {
            Some(i) => i,
            None => {
                self.follow.channels.push(FollowChannel {
                    freq_hz: channel,
                    learned: None,
                    attempts: 0,
                    next: now,
                });
                self.follow.channels.len() - 1
            }
        };
        let state = &mut self.follow.channels[index];
        if now < state.next || (state.learned.is_none() && now < self.follow.paused_until) {
            return;
        }
        let config = match state.learned {
            Some(config) => config,
            None => {
                let candidates = lora_candidates(symbol_us);
                let combos = candidates.len() * LORA_SYNCS.len();
                if combos == 0 {
                    return;
                }
                let n = state.attempts % combos;
                let (sf, bw_hz) = candidates[n / LORA_SYNCS.len()];
                state.attempts += 1;
                if state.attempts.is_multiple_of(combos) {
                    state.next = now + FOLLOW_GIVE_UP; // tried them all; let it rest
                }
                LoraConfig {
                    freq_hz: channel,
                    sf,
                    bw_hz,
                    cr: 5,
                    sync: LORA_SYNCS[n % LORA_SYNCS.len()],
                    preamble: 8,
                    invert_iq: false,
                }
            }
        };
        crate::say!(
            "Following LoRa (symbol ~{symbol_us} µs) at {} MHz: SF{} BW {} Hz sync {:#04x}",
            Mhz6(channel),
            config.sf,
            config.bw_hz,
            config.sync,
        );
        self.radio.init_lora(&config);
        let start = Instant::now();
        let mut until = start + FOLLOW;
        let mut good = 0;
        loop {
            let mut buf = [0u8; 256];
            match select(self.radio.receive_lora(&mut buf), Timer::at(until)).await {
                Either::First(packet) => {
                    let payload = &buf[..packet.len];
                    if lora::report(&config, &packet, payload, &mut self.follow.lora) {
                        good += 1;
                        until = (Instant::now() + FOLLOW_MORE).min(start + FOLLOW_MAX);
                    }
                }
                Either::Second(()) => break,
            }
        }
        let state = &mut self.follow.channels[index];
        if good > 0 {
            state.learned = Some(config);
            state.next = Instant::now() + FOLLOW_AGAIN;
        } else {
            self.follow.paused_until = Instant::now() + FOLLOW_PAUSE;
        }
        crate::say!("Followed LoRa at {} MHz: {good} good packets", Mhz6(channel));
        fsk_init(self.radio, &self.config);
    }

    /// One detailed sweep, like [`sweep`](crate::sweep)'s, into `out`.
    async fn spectrum(&mut self, out: &mut [i16]) {
        self.radio.set_continuous(self.config.bin_width() / 2, false);
        for (bin, rssi) in out.iter_mut().enumerate() {
            self.radio.retune(self.config.bin_center(bin));
            Timer::after(DWELL).await;
            *rssi = self.radio.rssi();
        }
    }

    /// The noise floor at the capture bandwidth: the median over the range.
    async fn capture_floor(&mut self) -> i16 {
        self.radio.set_continuous(CAPTURE_BW_HZ, true);
        let mut samples = vec![0i16; BINS / 2];
        for (i, sample) in samples.iter_mut().enumerate() {
            self.radio.retune(self.config.bin_center(i * 2));
            Timer::after(LOCATE_DWELL).await;
            *sample = self.radio.rssi();
        }
        median(&samples)
    }
}
