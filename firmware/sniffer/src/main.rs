//! A general 868 MHz sniffer. Modes, chosen on the serial console:
//!
//! - `sweep`: RSSI across a frequency range, as a bar graph with peak hold. Finds where
//!   something transmits.
//! - `raw`: captures the demodulated signal (pulse timings) at one frequency whenever the RSSI
//!   crosses a threshold, and guesses the symbol rate. Works without knowing the protocol.
//! - `iohome`: logs every io-homecontrol 1W frame.
//!
//! The same commands work over BLE (see [`ble`] and [`link`]), which is how the web page in
//! `web/` talks to it.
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
use embassy_futures::select::{Either3, select3};
use embassy_time::Instant;
use esp_backtrace as _;
use esp_hal::gpio::{Input, InputConfig};
use esp_println::println;
use log::info;
use screen::Screen;
use t3::{
    board::{Board, Radio},
    console::LineReader,
    display::Display,
    sx1276::{Modulation, RadioConfig},
};

use crate::{
    link::Put,
    raw::RawConfig,
    sweep::{Mhz6, SweepConfig},
};

mod ble;
mod link;
mod raw;
mod sweep;

esp_bootloader_esp_idf::esp_app_desc!();

const HELP: &str = "\
commands:
  sweep [<from MHz> <to MHz>]          RSSI sweep (default 863-870)
  raw <MHz> [fsk|ook] [<bw kHz>] [<threshold dBm>]
                                       capture pulses when the RSSI crosses the threshold
                                       (default fsk, 100 kHz, noise floor + 12 dB)
  iohome                               io-homecontrol 1W frames on 868.95
  <empty line>                         restart the current mode (clears peak hold)";

#[derive(Clone, Copy, Debug)]
enum Mode {
    Sweep(SweepConfig),
    Raw(RawConfig),
    IoHome,
}

#[allow(
    clippy::large_stack_frames,
    reason = "it's not unusual to allocate larger buffers etc. in main"
)]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    let board = Board::init().await;
    let mut display = board.display;
    let mut radio = board.radio;
    let mut dio2 = Input::new(board.radio_dio2, InputConfig::default());
    let mut console = LineReader::new(board.uart0, board.uart0_rx);
    spawner.spawn(ble::run(board.bt).expect("BLE task"));

    println!("{HELP}");
    let mut mode = Mode::Sweep(SweepConfig::DEFAULT);
    loop {
        info!("Mode: {mode:?}");
        link::set_mode(&command(&mode)).await;
        let run = run(mode, &mut radio, &mut display, &mut dio2);
        let line = match select3(console.next_line(), link::COMMANDS.receive(), run).await {
            Either3::First(line) | Either3::Second(line) => line,
        };

        if line.is_empty() {
            continue;
        }
        match parse(&line) {
            Some(new) => mode = new,
            None => println!("{HELP}"),
        }
    }
}

#[allow(clippy::large_stack_frames, reason = "holds the largest mode's future")]
async fn run(mode: Mode, radio: &mut Radio, display: &mut Display, dio2: &mut Input<'_>) -> ! {
    match mode {
        Mode::Sweep(config) => sweep::run(config, radio, display).await,
        Mode::Raw(config) => raw::run(config, radio, display, dio2).await,
        Mode::IoHome => iohome(radio, display).await,
    }
}

#[allow(clippy::large_stack_frames, reason = "the display driver's futures are large")]
async fn iohome(radio: &mut Radio, display: &mut Display) -> ! {
    radio.init(&RadioConfig::IOHOME_1W);
    radio.listen();
    display
        .show(&Screen::text("io-homecontrol 1W\n868.95 MHz"))
        .await;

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

        display.show(&Screen::frame(count, frame)).await;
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
    }
}

fn parse(line: &str) -> Option<Mode> {
    let mut words = line.split_whitespace();
    let mode = match words.next()? {
        "sweep" => match (words.next(), words.next()) {
            (None, _) => Mode::Sweep(SweepConfig::DEFAULT),
            (Some(from), Some(to)) => {
                let (from_hz, to_hz) = (parse_mhz(from)?, parse_mhz(to)?);
                if from_hz >= to_hz {
                    return None;
                }
                Mode::Sweep(SweepConfig { from_hz, to_hz })
            }
            _ => return None,
        },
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
    if words.next().is_some() {
        return None;
    }
    Some(mode)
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
