//! What the 128×64 OLED shows. The firmware feeds [`Ui`] events (a mode started, a spectrum,
//! a capture, a LoRa packet, …) and calls [`Ui::draw`] at its own frame rate; everything that
//! moves is animated from the timestamps, so drawing is the same on the board and on the host.
//!
//! Layout, top to bottom:
//!
//! - status bar: mode, then the real time (or uptime), Bluetooth and recording indicators;
//! - the mode's picture: a waterfall of the band (survey, sweep), the last capture as a scope
//!   trace (raw), LoRa chirps (lora), …;
//! - a ticker: the latest catch, between the band's edges where there is a band.
//!
//! Preview on the host: `cargo +nightly run -p screen` (the `term` feature, on by default).

#![no_std]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

#[cfg(feature = "term")]
pub mod term;

mod ui;

pub use ui::{Capture, Event, LoraPacket, ModeInfo, ModeKind, Rec, Status, Ui};

pub const WIDTH: u32 = 128;
pub const HEIGHT: u32 = 64;
