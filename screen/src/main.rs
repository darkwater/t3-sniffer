//! Shows screens in the terminal as the OLED would (needs kitty graphics protocol support).
//!
//! - `cargo +nightly run -p screen`: a few sample screens
//! - `cargo +nightly run -p screen -- 'some\ntext'`: that text

use screen::{Screen, term::TermDisplay};

fn main() {
    let screens = match std::env::args().nth(1) {
        Some(text) => vec![Screen::text(text.replace("\\n", "\n"))],
        None => vec![
            Screen::text("Listening on\n868.95 MHz"),
            Screen::frame(12, &[
                0xf8, 0x00, 0x00, 0x01, 0xbf, 0x1d, 0xe7, 0xfe, 0x00, 0x01, 0x43, 0xc8, 0x00, 0x80,
                0xd3, 0x00, 0x10, 0xd8, 0x60, 0x6f, 0x8d, 0x76, 0x32, 0x38,
            ]),
            Screen::frame(3, &[0x01, 0x02, 0x03]),
            Screen::Spectrum {
                title: "868.30 -54dBm fl-112".into(),
                live: (0..128)
                    .map(|x| {
                        if (78..81).contains(&x) {
                            -70
                        } else {
                            -112 - (x % 3)
                        }
                    })
                    .collect(),
                peak: (0..128)
                    .map(|x| if (77..82).contains(&x) { -54 } else { -106 })
                    .collect(),
            },
        ],
    };

    for screen in screens {
        let mut display = TermDisplay::new();
        screen.draw(&mut display).unwrap();
        println!("{display}");
    }
}
