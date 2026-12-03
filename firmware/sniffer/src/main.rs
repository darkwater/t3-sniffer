//! A general 868 MHz sniffer. Modes, chosen on the serial console:
//!
//! - `sweep`: RSSI across a frequency range, as a bar graph with peak hold. Finds where
//!   something transmits.
//! - `raw`: captures the demodulated signal (pulse timings) at one frequency whenever the RSSI
//!   crosses a threshold, and guesses the symbol rate. Works without knowing the protocol.
//! - `iohome`: logs every io-homecontrol 1W frame.
//! - `survey` (the default): sweeps, and captures whatever shows up like `raw`, with its
//!   frequency. For exploring unattended.
//!
//! The same commands work over BLE (see [`ble`] and [`link`]), which is how the web page in
//! `web/` talks to it. With a microSD card in, everything is also recorded (see [`record`]), and
//! the mode is kept for the next boot.
//!
//! Only one core is used, and the sniffer runs at a higher priority than the rest; see the
//! comment in [`main`] for why.
//!
//! Everything here only receives on 868 MHz; BLE (2.4 GHz) is the only transmitter in use.

#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]
#![deny(clippy::large_stack_frames)]

extern crate alloc;

use alloc::format;

use embassy_executor::Spawner;
use core::{pin::pin, sync::atomic::Ordering};

use embassy_futures::select::{Either3, select3};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use esp_backtrace as _;
use esp_hal::{
    gpio::{Input, InputConfig},
    interrupt::Priority,
    peripherals::{GPIO3, GPIO32, UART0},
};
use esp_rtos::embassy::InterruptExecutor;
use static_cell::StaticCell;
use esp_println::println;
use log::info;
use screen::Screen;
use t3::{
    board::{Board, Radio},
    console::LineReader,
    sx1276::{Modulation, RadioConfig},
};

use crate::{
    link::Put,
    raw::RawConfig,
    sweep::{Mhz6, SweepConfig},
};

mod ble;
mod link;
mod oled;
mod raw;
mod record;
mod survey;
mod sweep;

esp_bootloader_esp_idf::esp_app_desc!();

const HELP: &str = "\
commands:
  sweep [<from MHz> <to MHz>]          RSSI sweep (default 863-870)
  raw <MHz> [fsk|ook] [<bw kHz>] [<threshold dBm>]
                                       capture pulses when the RSSI crosses the threshold
                                       (default fsk, 100 kHz, noise floor + 12 dB)
  iohome                               io-homecontrol 1W frames on 868.95
  survey [<from MHz> <to MHz>]         sweep, and capture whatever shows up (default 863-870)
  <empty line>                         restart the current mode (clears peak hold)
  rec [on|off]                         SD card recording status, or switch it
  time <unix ms> [<UTC offset min>]    set the clock (the web page does this on connect)";

/// How long to wait at boot for the SD card's saved config.
const BOOT_CONFIG_WAIT: Duration = Duration::from_secs(3);
/// How often the client gets the recording status.
const STATUS_INTERVAL: Duration = Duration::from_secs(2);

enum Command {
    Mode(Mode),
    /// Empty line.
    Restart,
    Rec(Option<bool>),
    Time { unix_ms: u64, tz_min: i16 },
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    Sweep(SweepConfig),
    Raw(RawConfig),
    IoHome,
    Survey(SweepConfig),
}

#[allow(
    clippy::large_stack_frames,
    reason = "it's not unusual to allocate larger buffers etc. in main"
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    let board = Board::init().await;
    info!("{}, protocol {}", link::FIRMWARE, link::PROTOCOL);

    // All on this core: on ESP32 revisions before v3.0, peripheral reads on one core can come back
    // corrupted while the other core reads system registers (erratum CPU-3.10), which esp-hal
    // doesn't work around. Seen as SD card CRC errors with the recorder on the second core.
    //
    // Instead, the sniffer runs in an interrupt-driven executor, which preempts everything here
    // in thread mode: the SD card driver blocks while the card is busy (up to ~300 ms seen),
    // and the radio mustn't wait for that.
    static SNIFFER: StaticCell<InterruptExecutor<1>> = StaticCell::new();
    let sniffer = SNIFFER.init(InterruptExecutor::new(board.from_cpu_intr1));
    sniffer.start(Priority::Priority1).spawn(
        sniff(board.radio, board.radio_dio2, board.uart0, board.uart0_rx).expect("sniffer task"),
    );

    spawner.spawn(ble::run(board.bt).expect("BLE task"));
    spawner.spawn(status().expect("status task"));
    spawner.spawn(oled::run(board.display).expect("display task"));
    spawner.spawn(record::run(board.sd_spi, board.sd_cs, board.led).expect("recorder task"));
    loop {
        Timer::after(Duration::from_secs(3600)).await;
    }
}

/// The modes and the commands that pick them.
#[allow(clippy::large_stack_frames, reason = "holds the largest mode's future")]
#[embassy_executor::task]
async fn sniff(mut radio: Radio, dio2: GPIO32<'static>, uart0: UART0<'static>, uart0_rx: GPIO3<'static>) {
    let mut dio2 = Input::new(dio2, InputConfig::default());
    let mut console = LineReader::new(uart0, uart0_rx);
    println!("{HELP}");
    let mut mode = Mode::Survey(SweepConfig::DEFAULT);
    match with_timeout(BOOT_CONFIG_WAIT, record::BOOT_CONFIG.wait()).await {
        Ok(Some(config)) => {
            for line in config.lines() {
                match parse(line.trim()) {
                    Some(Command::Mode(saved)) => mode = saved,
                    Some(Command::Rec(Some(on))) => record::ENABLED.store(on, Ordering::Relaxed),
                    _ => {}
                }
            }
            info!("SD card config: {config:?}");
        }
        Ok(None) => info!("No SD card"),
        Err(_) => info!("SD card not ready in time; starting with the defaults"),
    }

    loop {
        info!("Mode: {mode:?}");
        let mode_command = command(&mode);
        link::set_mode(&mode_command).await;
        let mut run = pin!(run(mode, &mut radio, &mut dio2));
        // Commands that don't change the mode leave it running.
        loop {
            let line = match select3(console.next_line(), link::COMMANDS.receive(), &mut run).await
            {
                Either3::First(line) | Either3::Second(line) => line,
            };
            match parse(&line) {
                Some(Command::Mode(new)) => {
                    mode = new;
                    record::save_config(&command(&mode));
                    break;
                }
                Some(Command::Restart) => break,
                Some(Command::Rec(on)) => {
                    if let Some(on) = on {
                        record::ENABLED.store(on, Ordering::Relaxed);
                        record::save_config(&mode_command);
                    }
                    say!("{}", record::status_line());
                }
                Some(Command::Time { unix_ms, tz_min }) => {
                    record::set_clock(unix_ms, tz_min);
                    say!("Clock set: {unix_ms} ms, UTC{tz_min:+} min");
                }
                None => println!("{HELP}"),
            }
        }
    }
}

/// Sends the recording status to the client now and then.
#[embassy_executor::task]
async fn status() {
    loop {
        Timer::after(STATUS_INTERVAL).await;
        link::notify(record::status_message());
    }
}

#[allow(clippy::large_stack_frames, reason = "holds the largest mode's future")]
async fn run(mode: Mode, radio: &mut Radio, dio2: &mut Input<'_>) -> ! {
    match mode {
        Mode::Sweep(config) => sweep::run(config, radio).await,
        Mode::Raw(config) => raw::run(config, radio, dio2).await,
        Mode::IoHome => iohome(radio).await,
        Mode::Survey(config) => survey::run(config, radio, dio2).await,
    }
}

async fn iohome(radio: &mut Radio) -> ! {
    radio.init(&RadioConfig::IOHOME_1W);
    radio.listen();
    oled::show(Screen::text("io-homecontrol 1W\n868.95 MHz"));

    let mut count: u32 = 0;
    loop {
        let mut buf = [0u8; 64];
        let len = radio.receive(&mut buf).await;
        let time = Instant::now().as_millis();
        let frame = &buf[..len];
        count += 1;
        info!("{time:8}ms #{count} len={len} {frame:02x?}");
        let mut msg = link::message(link::FRAME, 8 + len);
        msg.put_u32(time as u32);
        msg.put_u32(count);
        msg.extend_from_slice(frame);
        link::send(msg);

        oled::show(Screen::frame(count, frame));
    }
}

/// The command line that selects `mode`, for the client to show and edit.
fn command(mode: &Mode) -> alloc::string::String {
    match mode {
        Mode::Sweep(c) => format!("sweep {} {}", Mhz6(c.from_hz), Mhz6(c.to_hz)),
        Mode::Raw(c) => {
            let modulation = match c.modulation {
                Modulation::Fsk => "fsk",
                Modulation::Ook => "ook",
            };
            let mut line = format!("raw {} {modulation} {}", Mhz6(c.freq_hz), c.rx_bw_hz / 1000);
            if let Some(dbm) = c.threshold_dbm {
                line += &format!(" {dbm}");
            }
            line
        }
        Mode::IoHome => "iohome".into(),
        Mode::Survey(c) => format!("survey {} {}", Mhz6(c.from_hz), Mhz6(c.to_hz)),
    }
}

fn parse(line: &str) -> Option<Command> {
    let mut words = line.split_whitespace();
    let Some(first) = words.next() else {
        return Some(Command::Restart);
    };
    let command = match first {
        "rec" => Command::Rec(match words.next() {
            None => None,
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some(_) => return None,
        }),
        "time" => Command::Time {
            unix_ms: words.next()?.parse().ok()?,
            tz_min: words.next().map_or(Some(0), |w| w.parse().ok())?,
        },
        _ => Command::Mode(parse_mode(first, &mut words)?),
    };
    if words.next().is_some() {
        return None;
    }
    Some(command)
}

fn parse_mode<'a>(first: &str, words: &mut impl Iterator<Item = &'a str>) -> Option<Mode> {
    let mode = match first {
        "sweep" => Mode::Sweep(parse_range(words)?),
        "survey" => Mode::Survey(parse_range(words)?),
        "raw" => {
            let mut config = RawConfig::new(parse_mhz(words.next()?)?);
            for word in words.by_ref() {
                match word {
                    "fsk" => config.modulation = Modulation::Fsk,
                    "ook" => config.modulation = Modulation::Ook,
                    _ if word.starts_with('-') => config.threshold_dbm = Some(word.parse().ok()?),
                    _ => config.rx_bw_hz = word.parse::<u32>().ok()? * 1000,
                }
            }
            Mode::Raw(config)
        }
        "iohome" => Mode::IoHome,
        _ => return None,
    };
    Some(mode)
}

/// Nothing (the default range) or `<from MHz> <to MHz>`.
fn parse_range<'a>(words: &mut impl Iterator<Item = &'a str>) -> Option<SweepConfig> {
    match (words.next(), words.next()) {
        (None, _) => Some(SweepConfig::DEFAULT),
        (Some(from), Some(to)) => {
            let (from_hz, to_hz) = (parse_mhz(from)?, parse_mhz(to)?);
            (from_hz < to_hz).then_some(SweepConfig { from_hz, to_hz })
        }
        _ => None,
    }
}

/// `868`, `868.3`, `868.95` → Hz. Only plausible frequencies for this board (137–1020 MHz).
fn parse_mhz(word: &str) -> Option<u32> {
    let (int, frac) = word.split_once('.').unwrap_or((word, ""));
    if frac.len() > 6 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut hz = int.parse::<u32>().ok()?.checked_mul(1_000_000)?;
    let mut scale = 100_000;
    for digit in frac.bytes() {
        hz += (digit - b'0') as u32 * scale;
        scale /= 10;
    }
    (137_000_000..=1_020_000_000).contains(&hz).then_some(hz)
}
