//! The OLED, in a task of its own: modes hand over what to show with [`show`] and carry on. The
//! ~25 ms I2C flush is interrupt driven, so other tasks run meanwhile; drawing into the buffer
//! is the only CPU time it takes. If screens come faster than they can be drawn, only the
//! latest is shown.

#![allow(clippy::large_stack_frames, reason = "the display driver's futures are large")]

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use screen::Screen;
use t3::{board::DisplayPins, display::Display};

static NEXT: Signal<CriticalSectionRawMutex, Screen> = Signal::new();

pub fn show(screen: Screen) {
    NEXT.signal(screen);
}

#[embassy_executor::task]
pub async fn run(pins: DisplayPins) {
    let mut display = Display::init(pins).await;
    loop {
        let screen = NEXT.wait().await;
        display.show(&screen).await;
    }
}
