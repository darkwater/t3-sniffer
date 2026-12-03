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
//! - The detailed spectrum takes ~60 ms, during which bursts are only seen if they're strong
//!   enough to stand out in the narrow sweep too, so it's done every [`SPECTRUM_INTERVAL`].

use alloc::{format, string::String, vec, vec::Vec};

use embassy_time::{Duration, Instant, Timer};
use esp_hal::gpio::Input;
use screen::Screen;
use t3::{
    board::Radio,
    sx1276::{DataMode, Modulation, RadioConfig, rx_bw_actual},
};

use crate::{
    raw::{self, End, MaybeAnalysis},
    sweep::{BINS, DWELL, Mhz, Mhz6, SweepConfig, median},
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
const DISPLAY_INTERVAL: Duration = Duration::from_millis(500);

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
    /// The last capture, for the display.
    last: String,
}

#[allow(clippy::large_stack_frames, reason = "the capture and its analysis")]
pub async fn run(config: SweepConfig, radio: &mut Radio, dio2: &mut Input<'_>) -> ! {
    radio.init(&RadioConfig {
        freq_hz: config.from_hz,
        modulation: Modulation::Fsk,
        bitrate: 38_400,
        fdev_hz: 20_000,
        rx_bw_hz: WATCH_BW_HZ,
        mode: DataMode::Continuous { agc: false },
    });
    radio.listen();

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
        last: String::from("watching"),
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
    let mut last_display = Instant::MIN;
    loop {
        survey.radio.set_continuous(WATCH_BW_HZ, false);
        for (i, &freq) in steps.iter().enumerate() {
            survey.radio.retune(freq);
            Timer::after(WATCH_DWELL).await;
            let rssi = survey.radio.rssi();
            readings[i] = rssi;
            lowest[i] = lowest[i].min(rssi);
            if floors.above(i, rssi) && Instant::now() >= cooldown[i] {
                let long = survey.locate_and_capture(freq, WATCH_STEP_HZ).await;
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
        }

        if last_display.elapsed() >= DISPLAY_INTERVAL {
            last_display = Instant::now();
            crate::oled::show(Screen::Spectrum {
                title: format!("{} fl{}", survey.last, median(&spectrum)),
                live: spectrum.clone(),
                peak: spectrum.clone(),
            });
        }
    }
}

impl Survey<'_, '_> {
    /// Finds the strongest [`LOCATE_STEP_HZ`] position within `span` around `center` and
    /// captures there, if it's still on. True if the capture ran into the time limit.
    #[allow(clippy::large_stack_frames, reason = "the capture and its analysis")]
    async fn locate_and_capture(&mut self, center: u32, span: u32) -> bool {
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
        let rssi = self.radio.rssi();
        if rssi < self.end_threshold + raw::HYSTERESIS_DB {
            return false; // gone already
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
        self.last = format!("#{count} {} {rssi}", Mhz(best));
        matches!(capture.end, End::Timeout)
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
