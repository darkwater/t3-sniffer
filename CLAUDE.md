# Notes for Claude

State and working agreements for this repo, written 2026-12-02 so work can resume on another host. README.md covers layout, protocol notes and how to build; this file is what isn't there.

## Working with the user

- **Claude owns this repo's code and git history.** The user won't read the code: commit finished, working steps without asking, with clean messages. Pushing to `origin` (github:darkwater/t3-sniffer) is allowed without asking; ask before creating other remotes.
- **Never install anything on the user's system** (cargo install, espup, pip, packages). Say what's needed and let them run it (`! <cmd>`).
- **Ask before any 868 MHz transmission** (firmware that keys the SX1276 TX), except LoRa: on 2026-12-03 the user said sending a bit on LoRa is "fine as long as you're not being a bad rf citizen" (so: legal power, the sub-band's duty cycle, 1% on 868.0–868.6 and 10% on 869.4–869.65, no flooding shared channels like Meshtastic's). Receive-only firmware can be built and flashed freely. BLE advertising (2.4 GHz) was accepted as part of the phone UI.
- Refer to serial ports by `/dev/serial/by-id/…`, never `/dev/ttyACM*` (numbering is unstable; other serial devices are plugged in).
- Raw capture logs stay local (`captures/` is gitignored); never commit them.
- Report results in terms of what the device does, not code.

## Hardware

- LilyGO T3 LoRa32 V1.6.1 (ESP32 rev v1.1, SX1276 868 MHz), CH9102 USB-serial, 4 GB microSD card in its slot. Its `/dev/serial/by-id/` path and BLE address are in Claude's local memory, not here: **the repo is public, so nothing that identifies the user, their devices or their whereabouts goes into it** (no serial numbers, MAC addresses, locations, routines, home devices).
- The host has a Bluetooth adapter usable with `bluetoothctl` for testing the BLE link without a phone.
- Toolchain: `. ~/export-esp.sh` (espup) before building; `espflash` for flashing.

## Where things stand

Done:
- Sniffer modes `sweep`, `raw`, `iohome`, also controllable over BLE.
- BLE link (`firmware/sniffer/src/ble.rs`, `link.rs`): tested end to end with bluetoothctl (connect, MTU 251, subscribe, commands, mode/spectrum/log messages). Capture messages over BLE were only verified with synthetic data.
- Phone UI `web/index.html` for Bluefy (iOS browser with Web Bluetooth): spectrum + waterfall, raw captures with waveform and live Buva decoding, iohome frames, log. Parser checked against recorded notifications; **not yet run in a real browser or on the phone.**
- Web page tested on the iPhone in Bluefy (2026-12-02): works.
- SD card recording (`record.rs`, `oled.rs`, `tools/rec.py`): works on the board (4 GB card, 20 MHz, 10 min runs without errors, clock sync from the phone, `CONFIG.TXT` replay). Not yet tested: card pulled mid-run, `tools/rec.py` on a real card.
- The sniffer task runs in an `InterruptExecutor` (priority 1), so it preempts the SD writer, which blocks for up to ~280 ms when the card is busy. Verified: the sweep wasn't held up during those.
- `lora` mode with Meshtastic/MeshCore/LoRaWAN presets, Meshtastic decoding (default key) and LoRaWAN headers in `web/lora.js` and `tools/lora.py` (pure-Python AES, checked against the FIPS-197 vector; LongFast's channel hash comes out as 8, the known value). Decoders only tested on packets built by the test itself: no real Meshtastic or LoRaWAN packet received yet (60 min Meshtastic: nothing; ~50 min LoRaWAN SF7: 7 noise packets at SNR −12 dB, which is why only good-CRC packets count now).
- Phone location: page buttons send `pos`, recorded as a position message; manual or every 5 min, off by default (the user asked for that). `pos` tested over serial.
- First real-world use pending. Where it was developed there was almost no traffic: no LoRa packets in 5 min on Meshtastic, very little in survey.
- Survey follows LoRa (2026-12-03): chirp detection in FSK captures, then LoRa RX with guessed settings. Prompted by a real burst at the desk: 28 transmissions in ~26 s around 868.25–868.45 MHz, -66 to -81 dBm, 5–66 ms each, long pulses clustered at 225–375 µs, which suggests LoRa with a ~512 µs symbol (SF7/250 kHz = LoRaWAN DR6 on 868.3?). The follow logic hasn't seen real LoRa yet.
- When the user mounts the card on the host, copy the recordings off it right away (e.g. into `captures/`): it goes back into the board soon after.
- Display redesign (2026-12-03, `screen/src/ui.rs`): event-driven `Ui`, animated in the display task. Checked as host-rendered PNGs (`cargo +nightly run -p screen -- --png <dir>`, which the Read tool can view); on the real OLED only by the user.
- `survey` mode (2026-12-03), the default: the user's goal is passively exploring what's on 868 wherever they go, storing as much as practical. Tested only where almost nothing transmitted, so the capture side has barely been exercised on real traffic.
- `docs/protocols.md`: survey of what's receivable on 863–870 MHz in NL, with preset ideas.

Hosting: `web/` is deployed to GitHub Pages at https://darkwater.github.io/t3-sniffer/ by `.github/workflows/pages.yml` on every push to master touching `web/` (repo `darkwater/t3-sniffer` is public). `test-buva.mjs` is not deployed.

Next steps:
1. Survey on real traffic: are bursts caught, are the frequencies right, is the floor/margin tuning OK. Then `tools/rec.py` on the card. Long runs: SD space is fine (~7–15 MB/h).
2. LoRa: check the decoders against real packets; LoRaWAN CAD scanning across SF7–12 (and the other channels); MeshCore packet decoding.
3. FSK packet-mode presets (wM-Bus T1/C1 on 868.95, weather stations on 868.3 sync 2DD4, Itho, Z-Wave), with decoders in the page.
4. Buva (paused, see README "Buva RF"): measure FSK deviation from the panel's 60 s refresh; transmitting `set 4` needs the user's permission first.

## Gotchas learned the hard way

- **trouble-host is pinned to 0.7**: it's the last release on bt-hci 0.9, which esp-radio 1.0.0-beta.1 implements (0.8 uses bt-hci 0.10). Bump together with esp-radio.
- **`firmware/ld/esp32-bt-rom.x`**: esp-rom-sys 0.1.5 lacks `ld_{page,pscan,iscan}_evt_start_cbk`; addresses come from ESP-IDF master `components/esp_rom/esp32/ld/esp32.rom.ld`. Without it the link fails with undefined references from libbtdm_app.
- The BLE stack needs more heap: `t3::board` adds the bootloader's DRAM (`.dram2_uninit`, 98 767 bytes) as a second heap region.
- `#[gatt_service]` expands to `static_cell` uses, so the sniffer crate depends on `static_cell` directly.
- A build with `ESP_LOG=…,trouble_host=debug` **hung the board** mid-log after the host initialized; info level works fine.
- `espflash monitor --non-interactive` sometimes shows nothing; `python3 -I tools/bootlog.py <port> <seconds>` resets the board via RTS and prints its boot log reliably. `tools/console.py` talks to it without resetting.
- bluetoothctl output is full of `\r`, `\x1b[K` and other escapes; strip them before grepping. Recipe: `scan le`, `connect <address>`, `menu gatt`, `select-attribute a523ce9b-1af4-4038-a1af-2c44469fac40`, `notify on`, then select `…ac3f` and `write "0x.. 0x.."` with the command's ASCII bytes.
- Raw capture disables interrupts for up to 500 ms per capture; BLE survived this in testing (captures are usually ~5 ms).
- embedded-sdmmc 0.9's `VolumeManager::device()` returns the time source type, not the closure's: unusable. Initialize the card (`num_bytes()`) and set the SPI clock on the `SdCard` before building the `VolumeManager`.
- **Don't use the second core.** The board is ESP32 rev v1.1, which has erratum CPU-3.10: a peripheral read on one core can return garbage while the other core reads DPORT registers (0x3FF0_0000–0x3FF1_EFFF, e.g. interrupt status). esp-hal has no workaround. With the SD writer on core 1 this showed up as SD CRC errors and esp-hal `Delay` panicking ("Sub failed", the timer read going backwards); on core 0 it would silently corrupt radio reads.
- embedded-sdmmc 0.9 makes every byte its own `SpiDevice` transaction, so chip select toggled between command and response and the card answered CMD0 with garbage (`Got response: 5`). The card's CS is held low by hand; the driver gets a dummy pin.
- Long serial log lines lose characters in the middle (seen with 14-element arrays); log short lines when debugging.
- Survey tuning: RSSI noise readings at fixed gain reach ~12 dB above the per-step floor (which tracks the quietest readings), so the trigger margin is 14 dB. The noise floor reads ~-96 dBm at 27, 100 and 250 kHz alike.
- Opening the serial port can reset the board too: wait ~4 s before sending commands, or they're lost in the boot.
- `tools/bootlog.py` closing the port resets the board, so a following `console.py` sees a fresh boot. To run and then send a command, do both in one session.
- The capture message header is 20 bytes; the web page used 25 as the pulse offset until 2026-12-03.
- Any incompatible change to link messages or commands: bump `PROTOCOL` in `link.rs` and `web/protocol.js` together (the page warns on mismatch). The page is deployed on push, the firmware only when flashed, so they drift.
- The repo has two Cargo workspaces: host (`screen`) at the root, xtensa (`firmware/`). Host checks: `cargo +nightly build -p screen`; JS: `node web/test-buva.mjs …` (see README).
