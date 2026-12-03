//! LoRa receive: one frequency, spreading factor, bandwidth and sync word at a time (the SX1276
//! can't listen for several). Every packet goes out whole, with its signal quality and CRC
//! status; decoding (Meshtastic and so on) happens in the web page and `tools/rec.py`.
//!
//! The explicit header has only a 5-bit checksum, so now and then noise passes as a header and
//! the chip "receives" junk: random length, SNR far below what the SF can decode, payload CRC
//! bad or (per the junk header) absent. Those are still sent and recorded, marked by their CRC
//! status, but only packets with a good CRC count on the display.

use alloc::{format, string::String};
use core::fmt::Write;

use embassy_time::Instant;
use t3::{
    board::Radio,
    sx1276::{LoraConfig, LoraCrc, LoraPacket, lora_bw_actual},
};

use crate::{
    link::{self, Put},
    sweep::Mhz6,
};

/// Presets for `lora <name>`. Unverified parameters are marked in `docs/protocols.md`.
pub const PRESETS: &[(&str, LoraConfig)] = &[
    // Meshtastic EU_868 default channel, LongFast.
    ("meshtastic", LoraConfig {
        freq_hz: 869_525_000,
        sf: 11,
        bw_hz: 250_000,
        cr: 5,
        sync: 0x2B,
        preamble: 16,
        invert_iq: false,
    }),
    // MeshCore EU/UK narrow.
    ("meshcore", LoraConfig {
        freq_hz: 869_618_000,
        sf: 8,
        bw_hz: 62_500,
        cr: 8,
        sync: 0x12,
        preamble: 16,
        invert_iq: false,
    }),
    // LoRaWAN EU868 uplinks on the first default channel; the SF is up to each device (SF7 is
    // the most common with ADR).
    ("lorawan", LoraConfig {
        freq_hz: 868_100_000,
        sf: 7,
        bw_hz: 125_000,
        cr: 5,
        sync: 0x34,
        preamble: 8,
        invert_iq: false,
    }),
];

/// The command line for `config`: `lora meshtastic` for a preset, otherwise
/// `lora 869.525 11 250 2b`, plus ` inv` for inverted IQ.
pub fn command(config: &LoraConfig) -> String {
    if let Some((name, _)) = PRESETS.iter().find(|(_, preset)| preset == config) {
        return format!("lora {name}");
    }
    let bw = lora_bw_actual(config.bw_hz);
    let mut line = format!("lora {} {} {}", Mhz6(config.freq_hz), config.sf, bw / 1000);
    if !bw.is_multiple_of(1000) {
        let _ = write!(line, ".{}", (bw % 1000) / 100);
    }
    let _ = write!(line, " {:02x}", config.sync);
    if config.invert_iq {
        line += " inv";
    }
    line
}

#[allow(clippy::large_stack_frames, reason = "the packet buffer and the log line")]
pub async fn run(config: LoraConfig, radio: &mut Radio) -> ! {
    radio.init_lora(&config);
    let bw = lora_bw_actual(config.bw_hz);
    crate::say!(
        "LoRa: {} MHz SF{} BW {} Hz sync {:#04x}{}",
        Mhz6(config.freq_hz),
        config.sf,
        bw,
        config.sync,
        if config.invert_iq { " inverted IQ" } else { "" },
    );

    let mut counter = Counter::default();
    loop {
        let mut buf = [0u8; 256];
        let packet = radio.receive_lora(&mut buf).await;
        report(&config, &packet, &buf[..packet.len], &mut counter);
    }
}

/// Packets so far, and how many of them failed their CRC.
#[derive(Default)]
pub struct Counter {
    pub count: u32,
    pub junk: u32,
}

/// Logs a received packet and sends it to the client, the card and the display. True if its
/// CRC was good.
#[allow(clippy::large_stack_frames, reason = "the log line and the messages")]
pub fn report(config: &LoraConfig, packet: &LoraPacket, payload: &[u8], counter: &mut Counter) -> bool {
    let time = Instant::now().as_millis();
    counter.count += 1;
    let count = counter.count;
    let bw = lora_bw_actual(config.bw_hz);
    let crc = match packet.crc {
        LoraCrc::Ok => "ok",
        LoraCrc::Bad => "BAD",
        LoraCrc::None => "none",
    };
    let good = packet.crc == LoraCrc::Ok;
    if !good {
        counter.junk += 1;
    }
    let shown = &payload[..payload.len().min(16)];
    let more = if payload.len() > shown.len() { " …" } else { "" };
    crate::say!(
        "{time:8}ms #{count} LoRa crc {crc} {}B rssi {} snr {}{}.{:02} CR4/{} {}{more}",
        packet.len,
        packet.rssi,
        if packet.snr_q < 0 { "-" } else { "" },
        packet.snr_q.unsigned_abs() / 4,
        (packet.snr_q.unsigned_abs() % 4) * 25,
        packet.cr,
        Hex(shown),
    );

    let mut msg = link::message(link::LORA, 24 + packet.len);
    msg.put_u32(time as u32);
    msg.put_u32(count);
    msg.put_u32(config.freq_hz);
    msg.push(config.sf);
    msg.put_u32(bw);
    msg.push(packet.cr);
    msg.push(config.sync);
    msg.push(config.invert_iq as u8);
    msg.put_i16(packet.rssi);
    msg.push(packet.snr_q as u8);
    msg.push(match packet.crc {
        LoraCrc::Ok => 0,
        LoraCrc::Bad => 1,
        LoraCrc::None => 2,
    });
    msg.extend_from_slice(payload);
    link::send(msg);

    crate::oled::send(screen::Event::Lora(screen::LoraPacket {
        count: count - counter.junk,
        freq_hz: config.freq_hz,
        sf: config.sf,
        rssi: packet.rssi,
        snr_q: packet.snr_q,
        good,
        cr: packet.cr,
        sync: config.sync,
        bytes: payload[..payload.len().min(40)].to_vec(),
        len: packet.len,
    }));
    good
}

struct Hex<'a>(&'a [u8]);

impl core::fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}
