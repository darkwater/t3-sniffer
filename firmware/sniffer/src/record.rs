//! Recording to the microSD card: everything the sniffer sends to a client (see [`link`]) is
//! also written to the card, with a timestamp, whether or not anyone is connected.
//!
//! The card driver blocks, and it shares the core with the radio and BLE (see `main` for why
//! there's no second core), so the data goes out one 512-byte block at a time, with the other
//! tasks running in between. A block takes ~1 ms; the card can be busy for longer now and then.
//! The longest stall is tracked and shown by `rec`.
//!
//! Each power-on is a session; its records go to `R<session>_<part>.T3R` in the root directory
//! (`R0007_00.T3R`, `R0007_01.T3R`, …), a new part every [`PART_MAX`] bytes. A file is
//! [`MAGIC`] followed by records:
//!
//! `t_us: u64 | len: u16 | kind: u8 | payload`, little-endian
//!
//! `t_us` is the time since boot (Embassy's `Instant`); the rest is a [`link`] message. Each
//! part starts with a `session` record, the current mode and the clock reference if there is
//! one, so parts can be read on their own. Real time comes from the `clock` record, written when
//! a client sends the time (`time <unix ms> [<UTC offset min>]`, the web page does it on
//! connect): it pairs a Unix time with an `Instant`, and applies to the whole session, even to
//! records from before it arrived.
//!
//! `CONFIG.TXT` holds command lines replayed at boot (the last mode, `rec on|off`), so the
//! board can be set up from the phone and then run from a battery on its own.
//!
//! The data is buffered and written every [`FLUSH`]; losing power loses at most that much. The
//! LED flashes on each write.

#![allow(
    clippy::large_stack_frames,
    reason = "the volume manager holds a block cache"
)]

use alloc::{format, string::String, vec::Vec};
use core::{
    cell::Cell,
    sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicUsize, Ordering},
};

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_sync::{
    blocking_mutex::{Mutex as BlockingMutex, raw::CriticalSectionRawMutex},
    channel::Channel,
    signal::Signal,
};
use embassy_time::{Duration, Instant, Timer};
use embedded_hal::digital::{ErrorType, OutputPin};
use embedded_hal_bus::spi::{ExclusiveDevice, NoDelay};
use embedded_sdmmc::{Mode as FileMode, SdCard, SdCardError, TimeSource, Timestamp, VolumeIdx};
use esp_hal::{
    Blocking,
    delay::Delay,
    gpio::Output,
    spi::master::{Config as SpiConfig, Spi},
    time::Rate,
};
use log::{info, warn};

use crate::link::{self, Put};

/// The last byte but two is the format version: 1 until captures carried their frequency
/// (protocol 3), 2 since.
pub const MAGIC: &[u8; 8] = b"T3REC\x02\0\0";
const PART_MAX: u32 = 64 * 1024 * 1024;
const FLUSH: Duration = Duration::from_secs(5);
/// Write to the card in pieces of at least this much (whole blocks are cheapest).
const CHUNK: usize = 4096;
/// Records waiting for the writer, in bytes; beyond this, new ones are dropped.
const QUEUE_BYTES_MAX: usize = 48 * 1024;
/// Card operations slower than this get logged.
const SLOW_US: u32 = 20_000;
const RETRY: Duration = Duration::from_secs(5);
const CONFIG_FILE: &str = "CONFIG.TXT";

/// Recording wanted (`rec on|off`).
pub static ENABLED: AtomicBool = AtomicBool::new(true);
/// A file is open and taking records; [`push`] is a no-op otherwise.
pub static ACTIVE: AtomicBool = AtomicBool::new(false);

pub const STATE_NO_CARD: u8 = 0;
pub const STATE_RECORDING: u8 = 1;
pub const STATE_OFF: u8 = 2;
pub const STATE_ERROR: u8 = 3;
pub static STATE: AtomicU8 = AtomicU8::new(STATE_NO_CARD);
pub static SESSION: AtomicU16 = AtomicU16::new(0);
pub static PART: AtomicU16 = AtomicU16::new(0);
/// Bytes written this session, over all parts.
pub static BYTES: AtomicU32 = AtomicU32::new(0);
pub static DROPPED: AtomicU32 = AtomicU32::new(0);
/// The longest the card driver has held up everything else, in µs.
pub static MAX_STALL_US: AtomicU32 = AtomicU32::new(0);

/// `CONFIG.TXT` as read at boot; `None` without a card.
pub static BOOT_CONFIG: Signal<CriticalSectionRawMutex, Option<String>> = Signal::new();
static SAVE: Signal<CriticalSectionRawMutex, String> = Signal::new();

struct Record {
    t_us: u64,
    /// A finished link message.
    msg: Vec<u8>,
}

static QUEUE: Channel<CriticalSectionRawMutex, Record, 64> = Channel::new();
static QUEUED: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct Clock {
    instant_us: u64,
    unix_ms: u64,
    tz_min: i16,
}

static CLOCK: BlockingMutex<CriticalSectionRawMutex, Cell<Option<Clock>>> =
    BlockingMutex::new(Cell::new(None));

/// Queues a finished link message for the card.
pub fn push(msg: Vec<u8>) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let len = msg.len();
    if QUEUED.load(Ordering::Relaxed) + len > QUEUE_BYTES_MAX {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let t_us = Instant::now().as_micros();
    QUEUED.fetch_add(len, Ordering::Relaxed);
    if QUEUE.try_send(Record { t_us, msg }).is_err() {
        QUEUED.fetch_sub(len, Ordering::Relaxed);
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

/// The real time is now `unix_ms` (UTC), and local time is `tz_min` ahead of it.
pub fn set_clock(unix_ms: u64, tz_min: i16) {
    let clock = Clock {
        instant_us: Instant::now().as_micros(),
        unix_ms,
        tz_min,
    };
    CLOCK.lock(|c| c.set(Some(clock)));
    link::send(clock_message(&clock));
}

/// A GPS fix from the client: degrees × 10⁷, metres, and when the phone got it.
pub fn set_position(lat_e7: i32, lon_e7: i32, alt_m: Option<i16>, accuracy_m: u16, fix_unix_ms: u64) {
    let mut msg = link::message(link::POSITION, 20);
    msg.put_u32(lat_e7 as u32);
    msg.put_u32(lon_e7 as u32);
    msg.put_i16(alt_m.unwrap_or(i16::MIN));
    msg.put_u16(accuracy_m);
    msg.put_u64(fix_unix_ms);
    link::send(msg);
}

/// Local time as (hours, minutes), once a client has set the clock.
pub fn local_hm() -> Option<(u8, u8)> {
    let clock = CLOCK.lock(|c| c.get())?;
    let elapsed_ms = Instant::now().as_micros().saturating_sub(clock.instant_us) / 1000;
    let local_s = (clock.unix_ms as i64 + elapsed_ms as i64 + clock.tz_min as i64 * 60_000) / 1000;
    let tod = local_s.rem_euclid(86_400);
    Some(((tod / 3600) as u8, (tod / 60 % 60) as u8))
}

pub fn clock_set() -> bool {
    CLOCK.lock(|c| c.get().is_some())
}

/// `clock`: `unix_ms: u64, tz_min: i16, instant_us: u64`: at `instant_us` after boot it was
/// `unix_ms`.
fn clock_message(clock: &Clock) -> Vec<u8> {
    let mut msg = link::message(link::CLOCK, 18);
    msg.put_u64(clock.unix_ms);
    msg.put_i16(clock.tz_min);
    msg.put_u64(clock.instant_us);
    msg
}

/// Remembers the mode and recording switch for the next boot.
pub fn save_config(mode_command: &str) {
    let rec = if ENABLED.load(Ordering::Relaxed) { "on" } else { "off" };
    SAVE.signal(format!("{mode_command}\nrec {rec}\n"));
}

pub fn status_line() -> String {
    let bytes = BYTES.load(Ordering::Relaxed);
    let session = SESSION.load(Ordering::Relaxed);
    let part = PART.load(Ordering::Relaxed);
    let dropped = DROPPED.load(Ordering::Relaxed);
    let clock = if clock_set() { "clock set" } else { "no clock" };
    match STATE.load(Ordering::Relaxed) {
        STATE_RECORDING => format!(
            "Recording to R{session:04}_{part:02}.T3R, {} kB this session, {dropped} dropped, \
            longest stall {} ms, {clock}",
            bytes / 1024,
            MAX_STALL_US.load(Ordering::Relaxed) / 1000,
        ),
        STATE_OFF => format!("Recording off (card ok), {clock}"),
        STATE_ERROR => "SD card error, retrying".into(),
        _ => "No SD card".into(),
    }
}

/// `rec status`, for the client: `state: u8, session: u16, part: u16, bytes: u32,
/// dropped: u32, clock_set: u8`. Not recorded.
pub fn status_message() -> Vec<u8> {
    let mut msg = link::message(link::REC_STATUS, 14);
    msg.push(STATE.load(Ordering::Relaxed));
    msg.put_u16(SESSION.load(Ordering::Relaxed));
    msg.put_u16(PART.load(Ordering::Relaxed));
    msg.put_u32(BYTES.load(Ordering::Relaxed));
    msg.put_u32(DROPPED.load(Ordering::Relaxed));
    msg.push(clock_set() as u8);
    msg
}

type Card = SdCard<ExclusiveDevice<Spi<'static, Blocking>, HeldLow, NoDelay>, Delay>;

/// embedded-sdmmc makes every byte its own SPI transaction, so a real chip select would go high
/// between the bytes of a command and its response, which cards don't answer properly. The
/// card is alone on its bus, so its chip select is just held low and the driver gets this.
struct HeldLow;

impl ErrorType for HeldLow {
    type Error = core::convert::Infallible;
}

impl OutputPin for HeldLow {
    fn set_low(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn set_high(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

type Volumes = embedded_sdmmc::VolumeManager<Card, FatClock, 4, 4, 1>;
type Error = embedded_sdmmc::Error<SdCardError>;
type Dir<'a> = embedded_sdmmc::Directory<'a, Card, FatClock, 4, 4, 1>;
type File<'a> = embedded_sdmmc::File<'a, Card, FatClock, 4, 4, 1>;

/// File times: the real local time once a client has sent it.
struct FatClock;

impl TimeSource for FatClock {
    fn get_timestamp(&self) -> Timestamp {
        let fallback = Timestamp::from_calendar(2026, 1, 1, 0, 0, 0).unwrap();
        let Some(clock) = CLOCK.lock(|c| c.get()) else {
            return fallback;
        };
        let elapsed_ms = Instant::now().as_micros().saturating_sub(clock.instant_us) / 1000;
        let local_ms = clock.unix_ms as i64 + elapsed_ms as i64 + clock.tz_min as i64 * 60_000;
        let secs = local_ms.div_euclid(1000);
        let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
        let tod = secs.rem_euclid(86_400);
        Timestamp::from_calendar(
            y as u16,
            m,
            d,
            (tod / 3600) as u8,
            (tod / 60 % 60) as u8,
            (tod % 60) as u8,
        )
        .unwrap_or(fallback)
    }
}

/// Days since 1970-01-01 → (year, month 1–12, day 1–31). Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

#[embassy_executor::task]
pub async fn run(spi: Spi<'static, Blocking>, mut cs: Output<'static>, mut led: Output<'static>) {
    let device = ExclusiveDevice::new_no_delay(spi, HeldLow).expect("sd device");
    let mut card = Some(SdCard::new(device, Delay::new()));
    let mut booted = false;
    loop {
        let c = card.take().unwrap();
        c.mark_card_uninit();
        cs.set_high();
        c.spi(|dev| {
            let bus = dev.bus_mut();
            let _ = bus.apply_config(&SpiConfig::default().with_frequency(Rate::from_khz(400)));
            // The card wants 74+ clocks with chip select high before the first command.
            let _ = bus.write(&[0xff; 10]);
        });
        cs.set_low();
        let (result, c) = match c.num_bytes() {
            Ok(card_bytes) => {
                c.spi(|dev| {
                    let _ = dev
                        .bus_mut()
                        .apply_config(&SpiConfig::default().with_frequency(Rate::from_mhz(20)));
                });
                let volumes = Volumes::new_with_limits(c, FatClock, 0);
                let result = session(&volumes, card_bytes, &mut booted, &mut led).await;
                (result, volumes.free().0)
            }
            Err(e) => (Err(Error::DeviceError(e)), c),
        };
        ACTIVE.store(false, Ordering::Relaxed);
        QUEUE.clear();
        QUEUED.store(0, Ordering::Relaxed);
        led.set_low();
        let Err(e) = result;
        STATE.store(
            if matches!(e, Error::DeviceError(SdCardError::CardNotFound)) {
                STATE_NO_CARD
            } else {
                STATE_ERROR
            },
            Ordering::Relaxed,
        );
        if !booted {
            info!("No SD card: {e:?}");
            BOOT_CONFIG.signal(None);
            booted = true;
        } else {
            warn!("SD card: {e:?}");
        }
        card = Some(c);
        Timer::after(RETRY).await;
    }
}

async fn session(
    volumes: &Volumes,
    card_bytes: u64,
    booted: &mut bool,
    led: &mut Output<'static>,
) -> Result<core::convert::Infallible, Error> {
    let volume = volumes.open_volume(VolumeIdx(0))?;
    let root = volume.open_root_dir()?;
    info!("SD card: {} MB", card_bytes / 1_000_000);

    if !*booted {
        let config = read_config(&root)?;
        if config.lines().any(|l| l.trim() == "rec off") {
            ENABLED.store(false, Ordering::Relaxed);
        }
        BOOT_CONFIG.signal(Some(config));
        *booted = true;
    }

    let session = SESSION.load(Ordering::Relaxed);
    let session = if session == 0 {
        let s = last_session(&root)? + 1;
        SESSION.store(s, Ordering::Relaxed);
        s
    } else {
        // The card came back mid-session; carry on in a new part.
        PART.fetch_add(1, Ordering::Relaxed);
        session
    };

    let mut buf: Vec<u8> = Vec::with_capacity(CHUNK + 1024);
    loop {
        // Recording off: just keep the config up to date.
        while !ENABLED.load(Ordering::Relaxed) {
            STATE.store(STATE_OFF, Ordering::Relaxed);
            if let Either::First(config) = select(SAVE.wait(), Timer::after(RETRY)).await {
                write_config(&root, &config)?;
            }
        }

        let part = PART.load(Ordering::Relaxed);
        let name = format!("R{session:04}_{part:02}.T3R");
        let file = root.open_file_in_dir(name.as_str(), FileMode::ReadWriteCreateOrTruncate)?;
        info!("Recording to {name}");
        buf.clear();
        buf.extend_from_slice(MAGIC);
        let now = Instant::now().as_micros();
        put_record(&mut buf, now, &session_message(session, part, card_bytes));
        if let Some(mode) = link::CURRENT_MODE.lock().await.clone() {
            put_record(&mut buf, now, &mode);
        }
        if let Some(clock) = CLOCK.lock(|c| c.get()) {
            let mut msg = clock_message(&clock);
            link::finish(&mut msg);
            put_record(&mut buf, now, &msg);
        }
        ACTIVE.store(true, Ordering::Relaxed);
        STATE.store(STATE_RECORDING, Ordering::Relaxed);

        let mut written: u32 = 0;
        let mut next_flush = Instant::now() + FLUSH;
        let mut dropped_seen = DROPPED.load(Ordering::Relaxed);
        loop {
            match select3(QUEUE.receive(), SAVE.wait(), Timer::at(next_flush)).await {
                Either3::First(record) => {
                    QUEUED.fetch_sub(record.msg.len(), Ordering::Relaxed);
                    put_record(&mut buf, record.t_us, &record.msg);
                    if buf.len() >= CHUNK {
                        written += write_out(&file, &mut buf).await?;
                    }
                }
                Either3::Second(config) => write_config(&root, &config)?,
                Either3::Third(()) => {
                    next_flush = Instant::now() + FLUSH;
                    let dropped = DROPPED.load(Ordering::Relaxed);
                    if dropped != dropped_seen {
                        dropped_seen = dropped;
                        let line = format!("recorder: {dropped} records dropped so far");
                        let mut msg = link::message(link::LOG, line.len());
                        msg.extend_from_slice(line.as_bytes());
                        link::finish(&mut msg);
                        put_record(&mut buf, Instant::now().as_micros(), &msg);
                    }
                    written += write_out(&file, &mut buf).await?;
                    stall("flush", || file.flush())?;
                    led.set_high();
                    Timer::after(Duration::from_millis(20)).await;
                    led.set_low();

                    if !ENABLED.load(Ordering::Relaxed) || written >= PART_MAX {
                        break;
                    }
                }
            }
        }
        ACTIVE.store(false, Ordering::Relaxed);
        file.close()?;
        info!("Closed {name}, {written} bytes");
        PART.fetch_add(1, Ordering::Relaxed);
    }
}

/// Writes and empties `buf`, a block at a time with the other tasks running in between.
async fn write_out(file: &File<'_>, buf: &mut Vec<u8>) -> Result<u32, Error> {
    for block in buf.chunks(512) {
        stall("write", || file.write(block))?;
        BYTES.fetch_add(block.len() as u32, Ordering::Relaxed);
        embassy_futures::yield_now().await;
    }
    let len = buf.len() as u32;
    buf.clear();
    Ok(len)
}

/// Runs a blocking card operation, keeping track of the longest and logging slow ones.
fn stall<T>(what: &str, op: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    let start = Instant::now();
    let result = op();
    let us = start.elapsed().as_micros() as u32;
    MAX_STALL_US.fetch_max(us, Ordering::Relaxed);
    if us > SLOW_US {
        warn!("SD {what} took {} ms", us / 1000);
    }
    result
}

fn put_record(buf: &mut Vec<u8>, t_us: u64, msg: &[u8]) {
    buf.extend_from_slice(&t_us.to_le_bytes());
    buf.extend_from_slice(msg);
}

/// `session` (file only): `session: u16, part: u16, card_bytes: u64`, then
/// [`link::FIRMWARE`], UTF-8.
fn session_message(session: u16, part: u16, card_bytes: u64) -> Vec<u8> {
    let firmware = link::FIRMWARE;
    let mut msg = link::message(link::SESSION, 12 + firmware.len());
    msg.put_u16(session);
    msg.put_u16(part);
    msg.put_u64(card_bytes);
    msg.extend_from_slice(firmware.as_bytes());
    link::finish(&mut msg);
    msg
}

/// The highest session number among `R????_??.T3R`, 0 if none.
fn last_session(root: &Dir<'_>) -> Result<u16, Error> {
    let mut last = 0;
    root.iterate_dir(|entry| {
        let base = entry.name.base_name();
        if entry.name.extension() == b"T3R"
            && base.len() == 8
            && base[0] == b'R'
            && base[5] == b'_'
            && let Ok(s) = core::str::from_utf8(&base[1..5])
            && let Ok(n) = s.parse::<u16>()
        {
            last = last.max(n);
        }
    })?;
    Ok(last)
}

fn read_config(root: &Dir<'_>) -> Result<String, Error> {
    let file = match root.open_file_in_dir(CONFIG_FILE, FileMode::ReadOnly) {
        Ok(file) => file,
        Err(Error::NotFound) => return Ok(String::new()),
        Err(e) => return Err(e),
    };
    let mut buf = [0u8; 512];
    let len = file.read(&mut buf)?;
    file.close()?;
    Ok(String::from_utf8_lossy(&buf[..len]).into_owned())
}

fn write_config(root: &Dir<'_>, config: &str) -> Result<(), Error> {
    let file = root.open_file_in_dir(CONFIG_FILE, FileMode::ReadWriteCreateOrTruncate)?;
    file.write(config.as_bytes())?;
    file.close()?;
    info!("Saved {CONFIG_FILE}");
    Ok(())
}
