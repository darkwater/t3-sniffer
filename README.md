# t3-sniffer

A general sub-GHz receiver (868 MHz band, FSK/OOK, LoRa planned) on a LilyGO T3 LoRa32 V1.6.1, with a phone UI over Bluetooth LE and host-side tools for decoding what it captures. Receive only on 868 MHz; BLE is the only transmitter.

Started from the sniffer in `esp-somfy` (as of `e4a3090`).

## Layout

| Path | Contents |
| --- | --- |
| `screen/` | what the OLED shows: `Ui` (state fed by events from the modes) and how it's drawn and animated; previews on the host as PNGs or in the terminal (kitty graphics) |
| `firmware/` | ESP32 firmware workspace |
| `firmware/t3/` | T3 board support: `board` (incl. the microSD slot's SPI bus), `sx1276` (radio, FSK/OOK, io-homecontrol or continuous mode), `display`, `console` (serial line input) |
| `firmware/sniffer/` | the receiver, modes picked on the serial console or over BLE (`ble`, `link`): `survey` (the default: watches the band and captures whatever transmits, with its frequency), `sweep` (RSSI across a range, peak hold on the OLED), `raw` (demodulated pulse timings on an RSSI trigger, symbol rate guess), `iohome` (io-homecontrol 1W frames) |
| `firmware/ld/` | `esp32-bt-rom.x`: ESP32 ROM symbols the BT controller needs that esp-rom-sys 0.1.5 lacks |
| `web/` | the phone UI: `index.html` (Web Bluetooth, for Bluefy on iOS), `protocol.js` (BLE message stream), `buva.js` (Buva decoder, port of `tools/buva`) |
| `docs/protocols.md` | survey of what's on 863–870 MHz in NL and how to receive each |
| `captures/` | local, uncommitted sniffer logs |
| `tools/rec.py` | reads SD card recordings: summary, text, JSON lines, or console-style logs for `tools/buva/decode.py` |
| `tools/console.py` | talk to the serial console without resetting the board, e.g. to log a capture |
| `tools/buva/` | host-side decoding of `raw` captures: `frames.py` (pulses → bits), `decode.py` (frames + CRC check), `crcsearch.py` |

There are two workspaces: the host one at the root (`screen`) and `firmware/`, whose `.cargo/config.toml` forces xtensa + `build-std`, which would break host tests.

## Development

- Toolchain: `espup install`, then `. ~/export-esp.sh` before building.
- Display preview (host): `cargo +nightly run -p screen` (kitty graphics protocol) or `-- --png <dir>` (one PNG per sample scene)
- Flash + monitor: `cd firmware && ESPFLASH_PORT=/dev/serial/by-id/usb-1a86_… cargo run --release -p sniffer`
- The boards are ESP32 rev v1.1; `firmware/.cargo/config.toml` sets `ESP_HAL_CONFIG_MIN_CHIP_REVISION="100"`.
- rust-analyzer: the `esp` toolchain ships none; use nightly's (`rustup which --toolchain nightly rust-analyzer`).
- Opening the serial port normally resets the board (auto-reset circuit); `tools/console.py` avoids that.

## Phone UI (BLE)

The sniffer advertises as `t3-sniffer`. `web/index.html` connects with Web Bluetooth: on iPhone that means the Bluefy browser (Safari has no Web Bluetooth). It shows the sweep as spectrum + waterfall (tap a frequency to zoom or capture there), raw captures with their waveform and live Buva decoding, io-homecontrol frames, and the log.

- GATT service `a523ce9b-1af4-4038-a1af-2c44469fac3e`: `…ac3f` command (write: a console command line), `…ac40` events (notify: the message stream described in `firmware/sniffer/src/link.rs`).
- Version check: on connect the firmware sends its protocol version and git revision (`link::PROTOCOL`, `link::FIRMWARE`); the page warns if the protocol isn't the one it speaks (`PROTOCOL` in `protocol.js`), or if the firmware is too old to say. The page's own revision shows in the log.
- Web Bluetooth needs a secure context, so the page has to be served over HTTPS (or `localhost`).
- Testing without a phone: `bluetoothctl`, `menu gatt`, `select-attribute …ac40`, `notify on`.
- `node web/test-buva.mjs captures/buva/x.log | diff - <(python3 tools/buva/decode.py captures/buva/x.log)` checks the JS decoder against the Python one.

## Survey

The default mode, for carrying the board around and seeing what's there. It watches the range in 500 kHz steps at the receiver's widest bandwidth (a round of 14 steps every ~5 ms, so most bursts of 5 ms and up get noticed), and when a step rises 14 dB above its own noise floor, it locates the signal at 100 kHz resolution and captures it like `raw`, with the frequency. A detailed 128-bin spectrum is taken every 250 ms for the phone and the recording.

- Captures miss the first few ms of a burst. Repeats get captured again (each step rests 50 ms after a capture, 2 s after one that ran into the 500 ms limit).
- Per-step floors rise slowly, so a transmitter that's always on stops triggering after a while.
- FSK demodulation only: OOK signals are recorded with frequency, strength and duration, but their pulses are noise.
- LoRa is recognised by its pattern in the FSK pulses (most longer pulses around half a symbol, from the chirps sweeping across the slicer) and followed: the radio switches to LoRa on the nearest standard channel with a spreading factor and bandwidth that fit the symbol time, LoRaWAN's sync word first, and listens for 3 s (up to 10 s while packets keep coming). Settings that worked are remembered per channel; otherwise each follow tries the next combination (other SF/bandwidth, sync `12`, `2b`), and a channel that never worked rests for a minute. Packets are recorded and shown like in `lora`.

## Display

A status bar (mode, time once the phone has set the clock or else uptime, Bluetooth, a blinking dot while recording), the mode's picture, and a ticker with the latest catch:

- survey: a waterfall of the band, signal strength as dot density relative to the noise floor, every catch a solid mark that scrolls down with it, plus a ring expanding from the frequency when it's caught; MHz ticks with the busy sub-bands (868.0–868.6, 869.4–869.65) underlined.
- sweep: spectrum with peak hold over a waterfall.
- raw: the last capture as a scope trace, and catches per 2 s over the last two minutes.
- lora: a spectrogram of LoRa chirps: a faint preamble while listening; when a packet with a good CRC arrives, its preamble, sync and one chirp per byte scroll past. Count, RSSI and SNR beside it.
- iohome: frame count, the last frame's addresses and command, activity.

The modes only send events (`oled::send`); the display task animates at ~10 fps in thread mode, below the sniffer. Everything shifts by a pixel every 3 minutes against burn-in.

## SD card recording

With a FAT-formatted microSD card in the slot, everything the sniffer would send to the phone (log lines, spectra, raw captures, frames, mode changes) is also written to the card, connected or not. The current mode and `rec on|off` are saved to `CONFIG.TXT` on the card and replayed at boot, so: pick a mode from the phone, then power the board from a battery anywhere and it carries on recording that mode.

- One session per power-on: `R<session>_<part>.T3R`, a new part every 64 MB. About 7 MB/h while sweeping; a 4 GB card holds hundreds of hours.
- Buffered and written every 5 s (the LED flashes on each write); pulling the power loses at most the last 5 s.
- Timestamps are time since boot. Real time comes from the phone: the page sends it on every connect, and it applies to the whole session, also backwards. So connect the phone at least once while it runs (at the start or before switching it off), or that session only has relative times.
- The screen is drawn by a task of its own, so modes don't wait for it. Card writes go out one 512-byte block at a time (~1 ms each at 20 MHz) between the other work; the card occasionally takes longer, which `rec` reports as the longest stall. Everything runs on one core: this ESP32 revision corrupts peripheral reads when both cores are busy (erratum CPU-3.10).
- Reading it: `python3 -I tools/rec.py <card or files>` for a summary per session, `--text` / `--jsonl` for everything, `--log … | python3 tools/buva/decode.py /dev/stdin` for Buva frames. Format: `firmware/sniffer/src/record.rs`.

## Sniffer commands

```
survey [<from MHz> <to MHz>]         watch the range, capture whatever transmits (default 863-870)
sweep [<from MHz> <to MHz>]          RSSI sweep (default 863-870)
raw <MHz> [fsk|ook] [<bw kHz>] [<threshold dBm>]
                                     capture pulses when the RSSI crosses the threshold
                                     (default fsk, 100 kHz, noise floor + 12 dB)
iohome                               io-homecontrol 1W frames on 868.95
<empty line>                         restart the current mode (clears peak hold)
rec [on|off]                         SD card recording status, or switch it
time <unix ms> [<UTC offset min>]    set the clock (the web page does this on connect)
```

## LoRa

`lora` receives LoRa packets on one channel: the SX1276 listens for one spreading factor, bandwidth and sync word at a time (it's not a multi-channel gateway chip). Every packet goes to the phone and the card whole, with RSSI, SNR, the header's coding rate and the CRC status; the page and `tools/rec.py` decode them (`web/lora.js`, `tools/lora.py`, the same logic twice).

- Presets: `lora meshtastic` (869.525, SF11, 250 kHz, sync `2b`: the EU default LongFast channel), `lora meshcore` (869.618, SF8, 62.5 kHz, sync `12`, unverified), `lora lorawan` (868.1, SF7, 125 kHz, sync `34`).
- Meshtastic: the 16-byte header is clear (from, to, packet id, hops, channel hash). Channels using the public default key (all the presets' names) get decrypted (AES-CTR) and their text, position, node info, telemetry and traceroutes decoded. Others show as "own key".
- LoRaWAN: the headers are clear (message type, DevAddr and so which network, frame counter, port; DevEUI in join requests); payloads are encrypted per device. Only one SF at a time for now: a CAD scan across SF7–12 would catch more.
- The header's checksum is only 5 bits, so noise now and then passes as a packet: junk with a random length, an SNR far below what the SF can decode and a bad or absent CRC. Those are recorded with their CRC status, but the display and the page only count packets with a good CRC. (An hour on LoRaWAN SF7 in a quiet spot gave 7 of those, at SNR −12 dB.)
- `survey` sees LoRa as energy (frequency, strength, duration) but can't decode it.

## Location

The page can send the phone's GPS position to the board (`pos …`), which records it with everything else: "Store location" once, or "every 5 min" while connected. Off unless asked for.

## Buva RF (BoxStream ventilation)

Worked out from sniffer `raw` mode captures (kept local, in `captures/buva/`); `python3 tools/buva/decode.py <log>` decodes them.

- 868.455 MHz, FSK, 100 kchip/s Manchester (50 kbit/s); ~5 ms per frame. Captured with 100 kHz RX bandwidth; deviation not measured yet.
- Preamble `1010…` chips, then (Manchester, chip pair `10` = 0, `01` = 1) zeros, then `1011`, then 15 bytes MSB first: 13 data + CRC.
- CRC-16, poly `0x1021`, MSB first, over the 13 data bytes, no final XOR, but the initial value is different per sender (in the captures: panel `24` uses `0x2c81`, unit `3b` `0x8028`). Where it comes from is unknown; frames from one sender always check out with the same one.
- Byte 0 identifies the sender; byte 1 is `fa` in the first frame of a burst and random in the repeat ~180 ms later.
- Panel → unit, setting (1–4): `24 xx 02 01 <setting> 00 …`
- Unit → panel, ~350 ms later: `3b xx 07 04 <setting> <level> 02 06 00 …`, level `0a` / `18` / `22` / `4b` for settings 1–4.
- No counter or rolling code seen: the panel sends byte-identical frames for the same setting minutes apart.
- The panel re-sends its current setting every 60 s on its own (same `set` frame, new byte 1); the unit answers those too. The unit was never seen transmitting unprompted.
- Other senders on the same channel (`ac`→`15`, `d6`→`3c`, `61`, `0e`, `c3`, `77`, `8f`, …) are ~30 dB weaker: probably other installations further away. Many of them transmit on a ~1 s grid.

Open questions: FSK deviation (needed to transmit); the exact sync word (captures start at the RSSI trigger, mid-preamble); where the per-sender CRC seeds come from; what `02 06` and the level byte mean; whether the panel would adopt a setting sent by someone else, given its 60 s refresh. Ideas: send `set 4` as the panel and watch the next refresh and the unit's reply, or send a status frame as the unit and see if the panel follows.

Workflow: flash the sniffer to the board, then `python3 -u tools/console.py <port> <seconds> "raw 868.455 fsk 100 -65" > captures/buva/<name>.log` (`-65` dBm only catches the nearby pair; leave it out for the weaker ones too), then `python3 tools/buva/decode.py captures/buva/<name>.log`.

## Hardware Overview

(summarized by AI)

| Part       | Chip                      | Notes                                  |
| ---        | ---                       | ---                                    |
| MCU        | ESP32 (Xtensa, dual core) | `esp` toolchain via espup              |
| Radio      | SX1276                    | 868 MHz matching, PA_BOOST output      |
| Display    | SSD1306 128×64            | I2C `0x3C`                             |
| USB-serial | CH9102 (`1a86:55d4`)      | `/dev/ttyACM0`, no native USB on ESP32 |

### Pins

| Function    | GPIO |
| ---         | ---  |
| SX1276 SCK  | 5    |
| SX1276 MISO | 19   |
| SX1276 MOSI | 27   |
| SX1276 CS   | 18   |
| SX1276 RST  | 23   |
| SX1276 DIO0 | 26   |
| SX1276 DIO1 | 33   |
| SX1276 DIO2 | 32   |
| OLED SDA    | 21   |
| OLED SCL    | 22   |
| LED         | 25   |
| SD SCK      | 14   |
| SD MOSI     | 15   |
| SD MISO     | 2    |
| SD CS       | 13   |

### io-homecontrol PHY

| Parameter  | Value                                          |
| ---        | ---                                            |
| Modulation | FSK, NRZ, UART 8N1 framing                     |
| Bitrate    | 38.4 kbps                                      |
| Deviation  | 19.2 kHz                                       |
| Channels   | 868.25 / 868.95 / 869.85 MHz (1W: 868.95 only) |
| CRC        | CRC-16/KERMIT                                  |

### SX1276 FSK registers

F<sub>step</sub> = 32 MHz / 2¹⁹ ≈ 61.035 Hz. SPI write: `addr | 0x80`.

| Register          | Addr            | Value                                                                        |
| ---               | ---             | ---                                                                          |
| RegFifo           | `0x00`          |                                                                              |
| RegOpMode         | `0x01`          | bit 7 = 0 (FSK), bit 3 = 0 (HF); mode bits 2–0: 0 sleep, 1 stdby, 3 TX, 5 RX |
| RegBitrate        | `0x02–0x03`     | `03 41`                                                                      |
| RegFdev           | `0x04–0x05`     | `01 3B`                                                                      |
| RegFrf            | `0x06–0x08`     | 868.25 `D9 10 00` · 868.95 `D9 3C CD` · 869.85 `D9 76 66`                    |
| RegPaConfig       | `0x09`          | bit 7 = 1 (PA_BOOST)                                                         |
| RegRssiValue      | `0x11`          |                                                                              |
| RegRxBw           | `0x12`          |                                                                              |
| RegPreambleDetect | `0x1F`          |                                                                              |
| RegSyncConfig     | `0x27`          |                                                                              |
| RegSyncValue1…    | `0x28…`         |                                                                              |
| RegPacketConfig1  | `0x30`          |                                                                              |
| RegPacketConfig2  | `0x31`          | bit 5 IoHomeOn, bit 4 IoHomePowerFrame                                       |
| RegPayloadLength  | `0x32`          |                                                                              |
| RegFifoThresh     | `0x35`          |                                                                              |
| RegIrqFlags1 / 2  | `0x3E` / `0x3F` |                                                                              |
| RegDioMapping1    | `0x40`          |                                                                              |
| RegVersion        | `0x42`          | reads `0x12`                                                                 |

### References

- Semtech SX1276/77/78/79 datasheet (FSK: §4.2, registers: §6.2)
- https://github.com/laberning/home_io_control
- https://github.com/Velocet/iown-homecontrol
