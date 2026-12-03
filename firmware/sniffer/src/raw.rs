//! Raw capture: the radio in continuous mode puts the demodulated signal on DIO2 (no bit
//! synchronizer, no packet handling). When the RSSI crosses the threshold, DIO2 is sampled in a
//! busy loop (interrupts off) until the RSSI drops again, and the pulse lengths get logged.
//!
//! Without a signal, FSK demodulates noise, so DIO2 toggles randomly; the start and end of a
//! capture contain some of that.
//!
//! The RSSI is re-checked over SPI every [`RSSI_CHECK`], which takes a few µs during which edges
//! would be missed. So the check is only done right after an edge (pulses are at least one
//! symbol long) or when DIO2 has been quiet for a while.

use alloc::{string::String, vec, vec::Vec};
use core::fmt::Write;

use embassy_time::{Duration, Instant, Timer};
use esp_hal::{gpio::Input, xtensa_lx::timer::get_cycle_count};
use esp_println::println;
use t3::{
    board::{CPU_HZ, Radio},
    sx1276::{DataMode, Modulation, RadioConfig, rx_bw_actual},
};

use crate::{
    link::{self, Put},
    sweep::Mhz,
};

const MAX_PULSES: usize = 4096;
const MAX_CAPTURE_US: u32 = 500_000;
const RSSI_CHECK_US: u32 = 1_000;
/// The RSSI has to be this far below the threshold, twice in a row, to end a capture.
pub const HYSTERESIS_DB: i16 = 3;
/// Automatic threshold: this far above the median RSSI with nothing transmitting (hopefully).
const AUTO_MARGIN_DB: i16 = 12;
/// Pulses shorter than this are ignored when estimating the symbol length (noise glitches).
const MIN_SYMBOL_US: u32 = 4;
const CYCLES_PER_US: u32 = CPU_HZ / 1_000_000;

#[derive(Clone, Copy, Debug)]
pub struct RawConfig {
    pub freq_hz: u32,
    pub modulation: Modulation,
    /// Single-sideband; has to fit the deviation plus some frequency error.
    pub rx_bw_hz: u32,
    /// `None`: measure the noise floor and add [`AUTO_MARGIN_DB`].
    pub threshold_dbm: Option<i16>,
}

impl RawConfig {
    pub fn new(freq_hz: u32) -> Self {
        Self {
            freq_hz,
            modulation: Modulation::Fsk,
            rx_bw_hz: 100_000,
            threshold_dbm: None,
        }
    }
}

pub enum End {
    SignalGone,
    BufferFull,
    Timeout,
}

pub struct Capture {
    /// DIO2 level during the first pulse; they alternate from there.
    pub first_level: bool,
    /// Pulse lengths in µs.
    pub pulses: Vec<u32>,
    pub duration_us: u32,
    pub end: End,
}

#[allow(clippy::large_stack_frames, reason = "the capture and its analysis")]
pub async fn run(
    config: RawConfig,
    radio: &mut Radio,
    dio2: &mut Input<'_>,
) -> ! {
    radio.init(&RadioConfig {
        freq_hz: config.freq_hz,
        modulation: config.modulation,
        bitrate: 38_400, // unused without the bit synchronizer
        fdev_hz: 20_000, // TX only
        rx_bw_hz: config.rx_bw_hz,
        mode: DataMode::Continuous { agc: true },
    });
    radio.listen();

    let freq = Mhz(config.freq_hz);
    let modulation = match config.modulation {
        Modulation::Fsk => "FSK",
        Modulation::Ook => "OOK",
    };
    let bw_khz = rx_bw_actual(config.rx_bw_hz) / 1000;

    let threshold = match config.threshold_dbm {
        Some(dbm) => dbm,
        None => {
            let floor = noise_floor(radio).await;
            crate::say!("Noise floor {floor} dBm");
            floor + AUTO_MARGIN_DB
        }
    };
    radio.set_rssi_threshold(threshold);
    crate::say!("Raw: {freq} MHz {modulation}, bw {bw_khz} kHz, threshold {threshold} dBm");

    let mut count: u32 = 0;
    loop {
        radio.relisten();
        radio.wait_rssi().await;
        let time = Instant::now().as_millis();
        let rssi = radio.rssi();

        let capture = critical_section::with(|_| capture(radio, dio2, threshold));
        count += 1;

        let end = match capture.end {
            End::SignalGone => "",
            End::BufferFull => " (buffer full)",
            End::Timeout => " (timed out)",
        };
        let analysis = analyze(&capture.pulses);
        let analysis = MaybeAnalysis(&analysis);
        crate::say!(
            "{time:8}ms #{count} rssi {rssi} dBm, {} pulses in {} µs{end}, {analysis}",
            capture.pulses.len(),
            capture.duration_us,
        );
        log_pulses(&capture);
        send_capture(config.freq_hz, time as u32, count, rssi, &capture, analysis.0.as_ref());
        let symbol_us = analysis.0.as_ref().map_or(0, |a| a.symbol_us);
        crate::oled::send(display_capture(count, config.freq_hz, rssi, &capture, symbol_us));
    }
}

/// Median RSSI over ~100 ms.
async fn noise_floor(radio: &mut Radio) -> i16 {
    let mut samples = [0i16; 64];
    for sample in &mut samples {
        Timer::after(Duration::from_micros(1_500)).await;
        *sample = radio.rssi();
    }
    samples.sort_unstable();
    samples[samples.len() / 2]
}

/// Samples DIO2 until the RSSI drops below `threshold` (less [`HYSTERESIS_DB`]), the buffer is
/// full or [`MAX_CAPTURE_US`] has passed. Call with interrupts off.
pub fn capture(radio: &mut Radio, dio2: &Input<'_>, threshold: i16) -> Capture {
    let mut pulses = vec![0u32; MAX_PULSES];
    let mut len = 0;

    let start = get_cycle_count();
    let first_level = dio2.is_high();
    let mut level = first_level;
    let mut last_edge = start;
    let mut last_check = start;
    let mut quiet_checks = 0;

    let end = loop {
        let now = get_cycle_count();
        if dio2.is_high() != level {
            level = !level;
            pulses[len] = now.wrapping_sub(last_edge);
            len += 1;
            last_edge = now;
            if len == MAX_PULSES {
                break End::BufferFull;
            }
        }

        let since_edge = now.wrapping_sub(last_edge);
        let just_had_edge = since_edge < CYCLES_PER_US;
        let quiet = since_edge > 500 * CYCLES_PER_US;
        if now.wrapping_sub(last_check) >= RSSI_CHECK_US * CYCLES_PER_US && (just_had_edge || quiet)
        {
            last_check = now;
            if radio.rssi() < threshold - HYSTERESIS_DB {
                quiet_checks += 1;
                if quiet_checks == 2 {
                    break End::SignalGone;
                }
            } else {
                quiet_checks = 0;
            }
        }

        if now.wrapping_sub(start) >= MAX_CAPTURE_US * CYCLES_PER_US {
            break End::Timeout;
        }
    };

    let duration_us = get_cycle_count().wrapping_sub(start) / CYCLES_PER_US;
    pulses.truncate(len);
    for pulse in &mut pulses {
        *pulse = (*pulse + CYCLES_PER_US / 2) / CYCLES_PER_US;
    }
    Capture {
        first_level,
        pulses,
        duration_us,
        end,
    }
}

/// A capture for the display: the first pulses are enough for its scope trace.
pub fn display_capture(
    count: u32,
    freq_hz: u32,
    rssi: i16,
    capture: &Capture,
    symbol_us: u32,
) -> screen::Event {
    screen::Event::Capture(screen::Capture {
        count,
        freq_hz,
        rssi,
        symbol_us,
        duration_us: capture.duration_us,
        first_level: capture.first_level,
        pulses: capture.pulses.iter().take(256).map(|&p| p.min(u16::MAX as u32) as u16).collect(),
        pulse_count: capture.pulses.len() as u32,
    })
}

pub fn send_capture(
    freq_hz: u32,
    time_ms: u32,
    count: u32,
    rssi: i16,
    capture: &Capture,
    analysis: Option<&Analysis>,
) {
    let mut msg = link::message(link::CAPTURE, 24 + 2 * capture.pulses.len());
    msg.put_u32(time_ms);
    msg.put_u32(count);
    msg.put_i16(rssi);
    msg.put_u32(capture.duration_us);
    msg.push(match capture.end {
        End::SignalGone => 0,
        End::BufferFull => 1,
        End::Timeout => 2,
    });
    msg.push(capture.first_level as u8);
    msg.put_u32(analysis.map_or(0, |a| a.symbol_us));
    msg.put_u32(freq_hz);
    for &pulse in &capture.pulses {
        msg.put_u16(pulse.min(u16::MAX as u32) as u16);
    }
    link::send(msg);
}

/// One line per 20 pulses: `+26 -52 +26 …`, `+` for DIO2 high.
fn log_pulses(capture: &Capture) {
    let mut level = capture.first_level;
    let mut line = String::new();
    for (i, &pulse) in capture.pulses.iter().enumerate() {
        let _ = write!(line, "{}{pulse} ", if level { '+' } else { '-' });
        level = !level;
        if i % 20 == 19 {
            println!("{}", line.trim_end());
            line.clear();
        }
    }
    if !line.is_empty() {
        println!("{}", line.trim_end());
    }
}

/// A guess at the symbol length, and how many pulses are how many symbols long. Only 1× and 2×:
/// Manchester. 1× to many: NRZ. Mostly two lengths that aren't 1:2, or a constant
/// period: PWM.
pub struct Analysis {
    pub symbol_us: u32,
    /// Pulses of 1, 2, 3, 4, 5, and 6+ symbols.
    histogram: [usize; 6],
}

pub fn analyze(pulses: &[u32]) -> Option<Analysis> {
    // The first pulse started before the capture and the last one was cut off.
    let inner = pulses.get(1..pulses.len().saturating_sub(1))?;

    // Highs and lows come out unequal when the slicer isn't centered (frequency offset, OOK
    // threshold), but a high plus the low after it isn't affected. So: the shortest common pair
    // (the average of those near the 10th percentile) is two symbols.
    let mut pairs: Vec<u32> = inner
        .chunks_exact(2)
        .map(|pair| pair[0] + pair[1])
        .filter(|&p| p >= 2 * MIN_SYMBOL_US)
        .collect();
    if pairs.len() < 8 {
        return None;
    }
    pairs.sort_unstable();
    let p10 = pairs[pairs.len() / 10];
    let near: Vec<u32> = pairs
        .iter()
        .copied()
        .filter(|&p| p * 4 >= p10 * 3 && p * 4 <= p10 * 5)
        .collect();
    let symbol_us = (near.iter().sum::<u32>() / near.len() as u32 / 2).max(1);

    let mut histogram = [0; 6];
    for &pulse in inner {
        let symbols = ((pulse + symbol_us / 2) / symbol_us).clamp(1, 6);
        histogram[symbols as usize - 1] += 1;
    }
    Some(Analysis { symbol_us, histogram })
}

/// `{}`: one line for the log. `{:#}`: lines for the display (21 columns).
impl core::fmt::Display for Analysis {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let baud = 1_000_000 / self.symbol_us;
        let [h1, h2, h3, h4, h5, h6] = self.histogram;
        if f.alternate() {
            write!(
                f,
                "sym {}us {baud}Bd\n1:{h1} 2:{h2} 3:{h3}\n4:{h4} 5:{h5} 6+:{h6}",
                self.symbol_us
            )
        } else {
            write!(
                f,
                "symbol ~{} µs (~{baud} Bd), pulses by symbols 1:{h1} 2:{h2} 3:{h3} 4:{h4} 5:{h5} 6+:{h6}",
                self.symbol_us
            )
        }
    }
}

/// Displays `Option<Analysis>`, with a placeholder for captures too short to analyze.
pub struct MaybeAnalysis<'a>(pub &'a Option<Analysis>);

impl core::fmt::Display for MaybeAnalysis<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.0 {
            Some(analysis) => analysis.fmt(f),
            None => f.write_str("too short to analyze"),
        }
    }
}
