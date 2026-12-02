//! What the 128×64 OLED shows: [`Screen`] is the whole state, [`Screen::draw`] turns it into
//! pixels on any `embedded-graphics` target (the SSD1306 on the board, a terminal on the host).
//!
//! Preview on the host: `cargo +nightly run -p screen` (the `term` feature, on by default).

#![no_std]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

#[cfg(feature = "term")]
pub mod term;

use alloc::{string::String, vec::Vec};
use core::fmt::Write;

use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10},
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle, StyledDrawable},
    text::{Baseline, Text},
};

pub const WIDTH: u32 = 128;
pub const HEIGHT: u32 = 64;

/// Everything that ends up on the display.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Screen {
    #[default]
    Empty,

    /// Drawn from the top left in a 6×10 font: 21 columns × 6 lines fit.
    Text(String),

    /// RSSI (dBm) per frequency bin, one pixel column each, under a line of text: `live` as
    /// bars, `peak` as dots. The vertical scale is [`SPECTRUM_DBM`].
    Spectrum {
        title: String,
        live: Vec<i16>,
        peak: Vec<i16>,
    },
}

/// The dBm range a [`Screen::Spectrum`] covers, bottom to top.
pub const SPECTRUM_DBM: (i16, i16) = (-125, -35);

impl Screen {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(text.into())
    }

    /// A received 1W frame split into its fields (21 columns × 6 lines):
    ///
    /// ```text
    /// #12 ctl f800 seq 10d8
    /// src 1de7fe dst 0001bf
    /// cmd 00 0143c80080d300
    /// <data, continued>
    /// <data, continued>
    /// mac 606f8d763238
    /// ```
    ///
    /// Frames too short for that layout are shown as plain hex.
    pub fn frame(count: u32, frame: &[u8]) -> Self {
        let mut text = String::new();

        // ctrl(2) dst(3) src(3) cmd(1) seq(2) mac(6)
        if frame.len() < 17 {
            let _ = write!(text, "#{count} len={}", frame.len());
            write_hex_lines(&mut text, frame, 0, 10);
        } else {
            let (data, tail) = frame[9..].split_at(frame.len() - 17);
            let (seq, mac) = tail.split_at(2);
            let _ = write!(text, "#{count} ctl ");
            write_hex(&mut text, &frame[0..2]);
            let _ = write!(text, " seq ");
            write_hex(&mut text, seq);
            let _ = write!(text, "\nsrc ");
            write_hex(&mut text, &frame[5..8]);
            let _ = write!(text, " dst ");
            write_hex(&mut text, &frame[2..5]);
            let _ = write!(text, "\ncmd {:02x} ", frame[8]);
            write_hex_lines(&mut text, data, 7, 10);
            // Pad to line 6 so the MAC always sits at the bottom.
            let lines = text.matches('\n').count();
            for _ in lines..4 {
                text.push('\n');
            }
            let _ = write!(text, "\nmac ");
            write_hex(&mut text, mac);
        }

        Self::Text(text)
    }

    /// Clears `target` and draws the whole screen onto it.
    pub fn draw<D: DrawTarget<Color = BinaryColor>>(&self, target: &mut D) -> Result<(), D::Error> {
        let text_style = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
        let fill_style = PrimitiveStyle::with_fill(BinaryColor::On);

        target.clear(BinaryColor::Off)?;

        match self {
            Self::Empty => {}
            Self::Text(text) => {
                Text::with_baseline(text, Point::zero(), text_style, Baseline::Top).draw(target)?;
            }
            Self::Spectrum { title, live, peak } => {
                Text::with_baseline(title, Point::zero(), text_style, Baseline::Top)
                    .draw(target)?;

                let bottom = HEIGHT as i32 - 1;
                let top = 11;
                let y = |dbm: i16| {
                    let (lo, hi) = SPECTRUM_DBM;
                    let dbm = dbm.clamp(lo, hi) as i32;
                    bottom - (dbm - lo as i32) * (bottom - top) / (hi - lo) as i32
                };

                for (x, &dbm) in live.iter().enumerate().take(WIDTH as usize) {
                    let y = y(dbm);
                    Rectangle::new(Point::new(x as i32, y), Size::new(1, (bottom - y + 1) as u32))
                        .draw_styled(&fill_style, target)?;
                }
                for (x, &dbm) in peak.iter().enumerate().take(WIDTH as usize) {
                    Pixel(Point::new(x as i32, y(dbm)), BinaryColor::On).draw(target)?;
                }
            }
        }

        Ok(())
    }
}

fn write_hex(out: &mut impl Write, bytes: &[u8]) {
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
}

/// Writes `bytes` as hex: `first` bytes on the current line, then `per_line` bytes per new line.
fn write_hex_lines(out: &mut impl Write, bytes: &[u8], first: usize, per_line: usize) {
    let (head, rest) = bytes.split_at(first.min(bytes.len()));
    write_hex(out, head);
    for chunk in rest.chunks(per_line) {
        let _ = out.write_char('\n');
        write_hex(out, chunk);
    }
}
