//! Shows the display's screens on the host, fed with made-up data.
//!
//! - `cargo +nightly run -p screen`: in the terminal (kitty graphics protocol)
//! - `cargo +nightly run -p screen -- --png <dir>`: as PNG files, one per scene

use screen::{Capture, Event, LoraPacket, ModeInfo, ModeKind, Rec, Status, Ui, term::TermDisplay};

/// A small deterministic PRNG, so the scenes look the same every time.
struct Rng(u32);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn noise(&mut self, spread: i16) -> i16 {
        (self.next() % (spread as u32 * 2 + 1)) as i16 - spread
    }
}

fn mode(kind: ModeKind, title: &str, detail: &str, band: (u32, u32)) -> Event {
    Event::Mode(ModeInfo {
        kind,
        title: title.into(),
        detail: detail.into(),
        from_hz: band.0,
        to_hz: band.1,
    })
}

/// 128 bins over 863–870 MHz: noise, a steady carrier at 864.0, and bursts where `burst` says.
fn spectrum(rng: &mut Rng, t: u64, bursts: &[(u32, u64, u64, i16)]) -> Vec<i16> {
    (0..128)
        .map(|i| {
            let hz: u32 = 863_000_000 + i * 7_000_000 / 128;
            let mut dbm = -100 + rng.noise(3);
            if (863_950_000..864_050_000).contains(&hz) {
                dbm = -84 + rng.noise(1);
            }
            for &(f, from, to, level) in bursts {
                if (from..to).contains(&t) && hz.abs_diff(f) < 60_000 {
                    dbm = dbm.max(level + rng.noise(2));
                }
            }
            dbm
        })
        .collect()
}

fn manchester(rng: &mut Rng, symbols: usize, symbol_us: u16) -> Vec<u16> {
    // Preamble 1010…, then random data; merged into pulse lengths.
    let mut levels = Vec::new();
    for i in 0..symbols {
        let bit = if i < 24 { i % 2 == 0 } else { rng.next() % 2 == 0 };
        levels.extend([bit, !bit]);
    }
    let mut pulses = Vec::new();
    let mut run = 0;
    for w in levels.windows(2) {
        run += symbol_us;
        if w[0] != w[1] {
            pulses.push(run);
            run = 0;
        }
    }
    pulses
}

fn main() {
    let png_dir = match std::env::args().collect::<Vec<_>>().as_slice() {
        [_, flag, dir] if flag == "--png" => Some(std::path::PathBuf::from(dir)),
        _ => None,
    };
    let status = Status {
        ble: true,
        rec: Rec::Recording,
        clock: Some((17, 42)),
        uptime_s: 1234,
    };
    let mut scenes: Vec<(&str, Ui, u64, Status)> = Vec::new();
    let mut rng = Rng(0x1234_5678);

    scenes.push(("splash", Ui::new(), 400, status));

    // Survey: half a minute of spectra with a few bursts, the last catch 200 ms ago.
    let band = (863_000_000, 870_000_000);
    let bursts = [
        (868_300_000, 6_000, 6_300, -62),
        (868_950_000, 14_000, 14_400, -70),
        (869_525_000, 18_000, 19_500, -88),
        (868_455_000, 24_000, 24_250, -55),
        (868_455_000, 24_500, 24_700, -58),
        (865_800_000, 28_700, 29_100, -74),
    ];
    let mut ui = Ui::new();
    ui.apply(mode(ModeKind::Survey, "SURVEY", "863-870", band), 0);
    let mut count = 0;
    for t in (0..30_000).step_by(250) {
        ui.apply(Event::Spectrum(spectrum(&mut rng, t, &bursts)), t);
        for &(f, from, _, level) in &bursts {
            if (from..from + 250).contains(&t) {
                count += 1;
                ui.apply(
                    Event::Capture(Capture {
                        count,
                        freq_hz: f,
                        rssi: level,
                        symbol_us: 10,
                        duration_us: 5_000,
                        first_level: true,
                        pulses: manchester(&mut rng, 120, 10),
                        pulse_count: 400,
                    }),
                    t,
                );
            }
        }
    }
    scenes.push(("survey", ui, 29_100, status));

    // Sweep.
    let mut ui = Ui::new();
    ui.apply(mode(ModeKind::Sweep, "SWEEP", "863-870", band), 0);
    for t in (0..12_000).step_by(250) {
        ui.apply(Event::Spectrum(spectrum(&mut rng, t, &bursts[..2])), t);
    }
    scenes.push(("sweep", ui, 12_000, Status { ble: false, clock: None, ..status }));

    // Raw: a Buva-like capture.
    let mut ui = Ui::new();
    ui.apply(mode(ModeKind::Raw, "RAW 868.455", "868.455 FSK 100k thr -82", (0, 0)), 0);
    for (i, t) in [3_000u64, 9_000, 9_200, 40_000, 70_000, 70_180, 70_350, 100_000].iter().enumerate() {
        ui.apply(
            Event::Capture(Capture {
                count: i as u32 + 1,
                freq_hz: 868_455_000,
                rssi: -57,
                symbol_us: 10,
                duration_us: 5_100,
                first_level: false,
                pulses: manchester(&mut rng, 160, 10),
                pulse_count: 431,
            }),
            *t,
        );
    }
    scenes.push(("raw", ui, 103_000, status));

    // LoRa: a Meshtastic packet arriving, mid-animation, then after it has passed.
    for (name, at) in [("lora", 900u64), ("lora-after", 9_000)] {
        let mut ui = Ui::new();
        ui.apply(mode(ModeKind::Lora, "MESHTASTIC", "869.525 SF11 BW250 2b", (0, 0)), 0);
        for i in 0..3 {
            ui.apply(
                Event::Lora(LoraPacket {
                    count: i,
                    freq_hz: 869_525_000,
                    sf: 11,
                    rssi: -120,
                    snr_q: -48,
                    good: false,
                    cr: 5,
                    sync: 0x2b,
                    bytes: vec![],
                    len: 200,
                }),
                1000 * i as u64,
            );
        }
        let bytes: Vec<u8> = (0..34).map(|_| rng.next() as u8).collect();
        ui.apply(
            Event::Lora(LoraPacket {
                count: 4,
                freq_hz: 869_525_000,
                sf: 11,
                rssi: -97,
                snr_q: 21,
                good: true,
                cr: 5,
                sync: 0x2b,
                bytes,
                len: 34,
            }),
            5_000,
        );
        scenes.push((name, ui, 5_000 + at, status));
    }
    let mut ui = Ui::new();
    ui.apply(mode(ModeKind::Lora, "LORAWAN", "868.1 SF7 BW125 34", (0, 0)), 0);
    scenes.push(("lora-idle", ui, 4_000, Status { rec: Rec::Off, ..status }));

    // io-homecontrol.
    let mut ui = Ui::new();
    ui.apply(mode(ModeKind::IoHome, "IO-HOME", "868.95 1W", (0, 0)), 0);
    for (i, t) in [2_000u64, 30_000, 31_000, 90_000].iter().enumerate() {
        ui.apply(
            Event::Frame {
                count: i as u32 + 1,
                bytes: vec![
                    0xf8, 0x00, 0x00, 0x01, 0xbf, 0x1d, 0xe7, 0xfe, 0x00, 0x01, 0x43, 0xc8, 0x00,
                    0x80, 0xd3, 0x00, 0x10, 0xd8, 0x60, 0x6f, 0x8d, 0x76, 0x32, 0x38,
                ],
            },
            *t,
        );
    }
    scenes.push(("iohome", ui, 95_000, Status { rec: Rec::Error, ..status }));

    for (name, ui, now, status) in scenes {
        let mut display = TermDisplay::new();
        ui.draw(&status, now, &mut display).unwrap();
        match &png_dir {
            Some(dir) => std::fs::write(dir.join(format!("{name}.png")), display.png()).unwrap(),
            None => println!("{name}\n{display}"),
        }
    }
}
