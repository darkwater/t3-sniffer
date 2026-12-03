//! The OLED, in a task of its own: modes send it [`Event`]s (spectra, captures, packets) and
//! carry on; the task keeps a [`Ui`] and draws it ~10 times a second, animations included. It
//! runs in thread mode, below the sniffer, so drawing never holds up the radio; while the SD
//! card driver blocks, the picture just pauses.

#![allow(clippy::large_stack_frames, reason = "the display driver's futures are large")]

use core::sync::atomic::Ordering;

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embassy_time::{Duration, Instant, Timer};
use screen::{Event, Rec, Status, Ui};
use t3::{board::DisplayPins, display::Display};

use crate::{link, record};

const FRAME: Duration = Duration::from_millis(100);

/// Full means the display is behind; then new events are dropped.
static EVENTS: Channel<CriticalSectionRawMutex, Event, 16> = Channel::new();

pub fn send(event: Event) {
    let _ = EVENTS.try_send(event);
}

#[embassy_executor::task]
pub async fn run(pins: DisplayPins) {
    let mut display = Display::init(pins).await;
    let mut ui = Ui::new();
    loop {
        let now = Instant::now();
        while let Ok(event) = EVENTS.try_receive() {
            ui.apply(event, now.as_millis());
        }
        let status = Status {
            ble: link::CONNECTED.load(Ordering::Relaxed),
            rec: match record::STATE.load(Ordering::Relaxed) {
                record::STATE_RECORDING => Rec::Recording,
                record::STATE_OFF => Rec::Off,
                record::STATE_ERROR => Rec::Error,
                _ => Rec::NoCard,
            },
            clock: record::local_hm(),
            uptime_s: now.as_secs() as u32,
        };
        display.render(&ui, &status, now.as_millis()).await;
        Timer::at(now + FRAME).await;
    }
}
