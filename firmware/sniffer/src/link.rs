//! What the sniffer tells a connected client (the web page over BLE), and the commands it gets
//! back. The modes call [`send`] and friends without caring whether anyone is listening.
//!
//! Wire format: a stream of messages, each `len: u16 LE | kind: u8 | payload` with `len`
//! counting `kind` + payload. Every message starts at a notification boundary and is split
//! over as many notifications as it needs. All numbers little-endian.
//!
//! | kind   | payload                                                                              |
//! | ---    | ---                                                                                  |
//! | `0x01` | log line, UTF-8                                                                      |
//! | `0x02` | current mode as a command line, UTF-8 (`sweep 863.000 870.000`)                      |
//! | `0x03` | clock: `unix_ms: u64, tz_min: i16, instant_us: u64`: `instant_us` after boot it was `unix_ms` (UTC); local time is `tz_min` ahead |
//! | `0x04` | recording status (not recorded): `state: u8` (0 no card, 1 recording, 2 off, 3 card error), `session: u16, part: u16, bytes: u32, dropped: u32, clock_set: u8` |
//! | `0x06` | version, first thing a new client gets: `protocol: u16` ([`PROTOCOL`]), then the firmware ([`FIRMWARE`]), UTF-8 |
//! | `0x05` | session (only in recordings, see [`record`](crate::record)): `session: u16, part: u16, card_bytes: u64`, then the firmware, UTF-8 |
//! | `0x07` | position from the client's GPS: `lat_e7: i32, lon_e7: i32` (degrees × 10⁷), `alt_m: i16` (`i16::MIN`: unknown), `accuracy_m: u16, fix_unix_ms: u64` (when the phone got the fix) |
//! | `0x10` | spectrum: `from_hz: u32, to_hz: u32`, then one `i8` dBm per bin (bin centers)        |
//! | `0x11` | capture: `time_ms: u32, count: u32, rssi: i16, duration_us: u32, end: u8, first_level: u8, symbol_us: u32` (0: unknown), `freq_hz: u32`, then one `u16` µs per pulse (capped at 65535) |
//! | `0x12` | frame: `time_ms: u32, count: u32`, then the frame bytes                              |
//! | `0x13` | LoRa packet: `time_ms: u32, count: u32, freq_hz: u32, sf: u8, bw_hz: u32, cr: u8` (4/cr, from the packet header), `sync: u8, inverted_iq: u8, rssi: i16, snr_q: i8` (quarter dB), `crc: u8` (0 ok, 1 bad, 2 none), then the payload |
//!
//! `end`: 0 signal gone, 1 buffer full, 2 timed out.
//!
//! Everything but the recording status also goes to the SD card, see [`record`](crate::record).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel, mutex::Mutex};
use heapless::String as HString;
use t3::console::LINE_LEN;

use crate::record;

pub const LOG: u8 = 0x01;
pub const MODE: u8 = 0x02;
pub const CLOCK: u8 = 0x03;
pub const REC_STATUS: u8 = 0x04;
pub const SESSION: u8 = 0x05;
pub const VERSION: u8 = 0x06;
pub const POSITION: u8 = 0x07;

/// Bumped whenever the messages or commands change incompatibly; the web page checks it.
/// 1: the first BLE link. 2: SD recording (clock, rec status, `rec`, `time`). 3: captures carry
/// their frequency; `survey`. 4: `lora`, `pos`.
pub const PROTOCOL: u16 = 4;
pub const FIRMWARE: &str = concat!("t3-sniffer ", env!("GIT_REV"));
pub const SPECTRUM: u8 = 0x10;
pub const CAPTURE: u8 = 0x11;
pub const FRAME: u8 = 0x12;
pub const LORA: u8 = 0x13;

/// Encoded messages on their way to the client. Full means the link can't keep up; then new
/// messages are dropped, never the radio held up.
pub static OUT: Channel<CriticalSectionRawMutex, Vec<u8>, 16> = Channel::new();
/// Command lines from the client, same syntax as the serial console.
pub static COMMANDS: Channel<CriticalSectionRawMutex, HString<LINE_LEN>, 4> = Channel::new();
/// Whether anyone is subscribed; nothing gets queued otherwise.
pub static CONNECTED: AtomicBool = AtomicBool::new(false);
/// The last mode message, re-sent to each new client.
pub static CURRENT_MODE: Mutex<CriticalSectionRawMutex, Option<Vec<u8>>> = Mutex::new(None);

/// Starts a message; push the payload, then hand it to [`send`].
pub fn message(kind: u8, payload_len: usize) -> Vec<u8> {
    let mut msg = Vec::with_capacity(3 + payload_len);
    msg.extend_from_slice(&[0, 0, kind]);
    msg
}

/// Whether a message would go anywhere; skip building it otherwise.
pub fn wanted() -> bool {
    CONNECTED.load(Ordering::Relaxed) || record::ACTIVE.load(Ordering::Relaxed)
}

/// To the client and the SD card.
pub fn send(mut msg: Vec<u8>) {
    let connected = CONNECTED.load(Ordering::Relaxed);
    let recording = record::ACTIVE.load(Ordering::Relaxed);
    finish(&mut msg);
    match (connected, recording) {
        (true, true) => {
            record::push(msg.clone());
            let _ = OUT.try_send(msg);
        }
        (true, false) => {
            let _ = OUT.try_send(msg);
        }
        (false, true) => record::push(msg),
        (false, false) => {}
    }
}

/// To the client only.
pub fn notify(mut msg: Vec<u8>) {
    if CONNECTED.load(Ordering::Relaxed) {
        finish(&mut msg);
        let _ = OUT.try_send(msg);
    }
}

/// Fills in the length; [`send`] does this itself.
pub fn finish(msg: &mut [u8]) {
    let len = u16::try_from(msg.len() - 2).unwrap_or(u16::MAX);
    msg[..2].copy_from_slice(&len.to_le_bytes());
}

pub fn log(line: &str) {
    if !wanted() {
        return;
    }
    let mut msg = message(LOG, line.len());
    msg.extend_from_slice(line.as_bytes());
    send(msg);
}

/// The [`VERSION`] message, finished.
pub fn version_message() -> Vec<u8> {
    let mut msg = message(VERSION, 2 + FIRMWARE.len());
    msg.put_u16(PROTOCOL);
    msg.extend_from_slice(FIRMWARE.as_bytes());
    finish(&mut msg);
    msg
}

pub async fn set_mode(command: &str) {
    let mut msg = message(MODE, command.len());
    msg.extend_from_slice(command.as_bytes());
    finish(&mut msg);
    *CURRENT_MODE.lock().await = Some(msg.clone());
    record::push(msg.clone());
    if CONNECTED.load(Ordering::Relaxed) {
        let _ = OUT.try_send(msg);
    }
}

/// `info!` and [`log`] in one.
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {{
        let line: alloc::string::String = alloc::format!($($arg)*);
        log::info!("{line}");
        $crate::link::log(&line);
    }};
}

pub trait Put {
    fn put_u16(&mut self, v: u16);
    fn put_u32(&mut self, v: u32);
    fn put_i16(&mut self, v: i16);
    fn put_u64(&mut self, v: u64);
}

impl Put for Vec<u8> {
    fn put_u16(&mut self, v: u16) {
        self.extend_from_slice(&v.to_le_bytes());
    }
    fn put_u32(&mut self, v: u32) {
        self.extend_from_slice(&v.to_le_bytes());
    }
    fn put_i16(&mut self, v: i16) {
        self.extend_from_slice(&v.to_le_bytes());
    }
    fn put_u64(&mut self, v: u64) {
        self.extend_from_slice(&v.to_le_bytes());
    }
}
