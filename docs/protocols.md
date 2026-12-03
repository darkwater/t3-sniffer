# What there is to sniff (863–870 MHz, Netherlands)

A survey of what this hardware (SX1276, 868 MHz T3 front end) can pick up, with the RF parameters needed for each. Compiled from specs, rtl_433 decoders and community projects (sources at the bottom). **Unverified**: check against the decoder source before relying on a parameter.

Confidence: **H** spec or well-known decoder, **M** community sources, **L** recollection, needs checking.

## Hardware limits

- **OOK tops out at 32.768 kbps** (SX1276 datasheet). Faster ASK (EnOcean, UHF RFID) is RSSI-only.
- **433 and 169 MHz are probably deaf**: the SX1276 has separate LF/HF RF ports and the 868 T3 likely only matches HF to the SMA. Somfy RTS (433.42), KlikAanKlikUit, TPMS, Efergy, wM-Bus N (169 MHz): very short range at best.
- **LoRa: one SF / BW / sync word at a time.** Discovering traffic means a CAD (channel activity detection) scan across SF7–12 on one channel, then locking on.
- RX bandwidth 2.6–250 kHz; no PSK demodulator.

## Metering and LPWAN

| System | Freq | PHY | Sync / framing | Payload | NL | Conf |
|---|---|---|---|---|---|---|
| **wM-Bus T1** | 868.95 (T2 return 868.30) | FSK ±50 kHz, 100 kchip/s, 3-out-of-6 | preamble `55…`, sync `543D` | frame A + block CRCs | **High**: water, heat meters | H |
| **wM-Bus C1** | 868.95 (C2 return 869.525, 50 kbps) | FSK ±45 kHz, 100 kbps NRZ | `543D54CD` (frame A) / `543D543D` (frame B) | CRC-16 | **High**: Kamstrup, Diehl | H |
| wM-Bus S1/S2 | 868.30 | FSK ±50 kHz, 32.768 kchip/s Manchester | sync chips `7696` | block CRC-16 (0x3D65) | Low | H |
| wM-Bus N | 169.4 | GFSK | – | – | not in NL, LF port | H |
| **LoRaWAN uplink** | 868.1 / 868.3 / 868.5, + 867.1–867.9 (TTN, KPN) | SF7–12 BW125 (DR6: SF7 BW250 on 868.3), CR 4/5, 8-sym preamble | sync **0x34** | DevAddr, FCnt, FPort clear; payload AES | **High** (KPN, TTN) | H |
| LoRaWAN DR7 FSK | 868.8 | 50 kbps GFSK ±25 kHz | `C194C1`, CRC-CCITT, whitening | | rare | M |
| **LoRaWAN downlink RX2** | 869.525 | SF12 by spec, **TTN uses SF9**, BW125 | 0x34, **inverted IQ**, no payload CRC | | | H |
| **Meshtastic EU_868** | 869.525 (LongFast default) | LONG_FAST SF11/BW250/CR4/5, MEDIUM_FAST SF9/250, SHORT_FAST SF7/250, LONG_SLOW SF12/125/4/8; 16-sym preamble | **0x2B** | 16-byte clear header; AES-CTR, default key `AQ==` is public | growing | M/H |
| **MeshCore EU/UK Narrow** | 869.618 | SF8 / BW62.5 / CR4/8 | 0x12 (L) | | popular in NL/DE | M |
| Sigfox | 868.130 | UNB DBPSK 100 bps, ~100 Hz wide | – | not demodulable: RSSI blips only | | H |

wM-Bus headers (manufacturer, serial, version, device type) are always in clear even when the application data is AES (OMS mode 5/7): enough to enumerate the meters in a street. DSMR gas meters mostly use **wired** M-Bus.

## Home automation and HVAC

| System | Freq | PHY | Sync / encoding | Crypto | NL | Conf |
|---|---|---|---|---|---|---|
| **io-homecontrol** (Velux, Somfy io) | 868.25 / **868.95** (1W) / 869.85 | FSK ±19.2 kHz, 38.4 kbps, UART 8N1 bytes | preamble `55`, sync `FF33` (UART domain), CRC-16/KERMIT | MAC, commands clear | **High** | M/H |
| **Itho Daalderop** (CVE RFT remotes) | 868.2999 | 2-FSK 38.38 kBd, ±50.8 kHz, RX BW ~203 kHz | CC1101 sync `B32A`, 63 bytes fixed, no CRC/whitening; even bits of each 10-bit group | clear | **High** | M |
| Honeywell evohome / RAMSES-II | 868.30 | FSK ~38.4 kbps | Manchester bytes in 8N1, header `FF 00 33 55 53`, trailer `35` | clear | Medium | M |
| Orcon / Nuaire / newer Itho | 868.3 | RAMSES-II (ramses_rf) | | clear | Medium | M |
| Zehnder ComfoFan RF | ~868 | nRF905 GFSK 50 kbps Manchester | 4-byte address as sync, CRC-16 | clear | Low/Med | M |
| Buva BoxStream | 868.455 | see README "Buva RF" | | clear | seen | H |
| **Z-Wave** R1 / R2 | 868.42 | FSK ±20 kHz, 9.6 kbps Manchester / 40 kbps NRZ | `55…` + SOF `F0`, XOR checksum | S0/S2 on secure classes | Medium | H |
| Z-Wave R3 | 869.85 | GFSK ±29 kHz, 100 kbps | `55…F0`, CRC-16 | | | H |
| Homematic (BidCoS) / MAX! | 868.30 | 2-FSK ±19 kHz, 10 kbps | `AA`, sync `E9CAE9CA` (MAX! `C626C626`), PN9 whitening, CRC-16 | XOR scramble, optional AES signing | Low/Med | M |
| Homematic IP | 868.3 / 869.525 | FSK | not public | AES | Low/Med | L |
| KNX-RF 1.1 | 868.30 | as wM-Bus S | `7696`, block CRCs | optional | rare | H |
| FS20 / FHT (ELV) | 868.35 | OOK PWM 400/600 µs | pulse capture | clear | rare | H |
| EnOcean | 868.30 | ASK 125 kbps | over the OOK limit | | rare | H |
| tado° / Netatmo valves | 868 | proprietary FSK | | encrypted | tado° very common | L |

## Sensors, safety, access

| Device | Freq | PHY | Sync | Conf |
|---|---|---|---|---|
| **Fine Offset / Ecowitt / Alecto** WH24, WH65B, WH25, WH31, WH32 | 868.3 | FSK 17.24 kbps (58 µs) | `AA… 2DD4`, CRC-8 (0x31) + checksum | H |
| Fine Offset WH1080 (Alecto WS-4000 class) | 868.3 | OOK PWM (FSK variant exists) | pulse capture | M |
| **LaCrosse / TFA IT+** TX29, TX27, TX35 | 868.3 | FSK 17.241 kbps (TX35 9.579) | `2DD4`, CRC-8 | H |
| **Bresser** 5-in-1 / 6-in-1 / 7-in-1 | 868.3 | FSK 8.21 kbps (122 µs) | `AA… 2DD4`; 7-in-1 XOR 0xAA | H |
| Cavius smoke/heat/water | 869.67 | FSK 4.8 kbps (RF69) | in rtl_433 | M |
| Ei Electronics RadioLINK+ | 868.499 | unknown | no public decoder | M freq / L rest |
| Honeywell ActivLink doorbell / PIR | 868.3 | FSK (rtl_433 honeywell_wdb_fsk) | | M |
| Hörmann BiSecur | 868.3 | FSK, bidirectional, AES | IDs and timing only | M |
| Ajax Jeweller, Visonic PowerG, Jablotron | 868–869 | hopping GFSK, encrypted | RSSI / IDs only. Legally sensitive: log only | M/L |

Weather stations are the easiest plaintext target and very common: all on `2DD4` sync, only the bitrate differs. Most Dutch doorbells, gates, TPMS and energy monitors are on 433 MHz.

## Spectrum only

- 863–865: analog wireless audio (Sennheiser RS headphones, in-ears): constant carriers, good sweep test.
- 865.6–867.6: UHF RFID readers (shop doors), channels 865.7 / 866.3 / 866.9 / 867.5; over the OOK limit.
- SRD sub-bands: alarms 868.6–868.7, 869.25–869.3, 869.65–869.7; **social alarms 869.20–869.25**; 869.4–869.65 is 500 mW / 10 % duty (Meshtastic, LoRaWAN RX2).
- Adjacent: LTE band 20 uplink 832–862 (phones), GSM-R 876–880 / 921–925, 900 MHz band downlinks **925–960** (KPN, Odido, VodafoneZiggo base stations, strong and steady).

## How to receive each

- **SX1276 FSK packet mode** (sync word + fixed bitrate): weather stations (`2DD4`), Homematic/MAX!, Z-Wave, LoRaWAN DR7, Cavius, wM-Bus C1, Itho (`B32A`), Zehnder, KNX-RF / wM-Bus S (Manchester or raw chips).
- **Packet mode + software decoding**: wM-Bus T1 (3-out-of-6, so fixed max length or unlimited mode), io-homecontrol and RAMSES-II (UART-framed: sync on raw bits, grab 64–128 bytes), Bresser 7-in-1 (de-whitening).
- **LoRa modem**: LoRaWAN, Meshtastic, MeshCore; one preset per SF/BW/sync, CAD scan to discover.
- **Continuous-mode pulse capture** (`raw`): FS20/FHT, WH1080 OOK, older Hörmann, unknown remotes; estimate the bitrate here first, then promote to a packet preset.
- **RSSI only** (`sweep`): Sigfox, EnOcean, UHF RFID, hopping alarms, cellular, wireless audio.

## Preset ideas

| Name | Config |
|---|---|
| `wmbus-t1c1` | 868.95, FSK 100 kbps ±50 kHz, RX BW ~200 kHz, sync `543D`, unlimited length |
| `wmbus-s` | 868.30, 32.768 kchip/s raw chips ±50 kHz, sync `7696` (also KNX-RF) |
| `weather-17k` | 868.30, FSK 17.24 kbps ±40 kHz, sync `2DD4`, 16–20 bytes |
| `weather-bresser` | 868.30, FSK 8.21 kbps, sync `2DD4`, ~26 bytes |
| `lorawan-up` | 868.1 / .3 / .5, sync 0x34, CAD scan SF7–12 BW125 |
| `lorawan-rx2` | 869.525, SF9 (TTN) / SF12, BW125, IQ inverted |
| `meshtastic-longfast` | 869.525, SF11 / BW250 / CR4/5, sync 0x2B, preamble 16 |
| `meshcore-narrow` | 869.618, SF8 / BW62.5 / CR4/8 |
| `zwave-r1` / `-r2` / `-r3` | 868.42 9.6k Manchester / 868.42 40k / 869.85 100k, sync `55…F0` |
| `iohc` | 868.95 (ch2), 38.4 kbps ±19.2 kHz |
| `ramses` | 868.30, 38.4 kbps |
| `itho` | 868.2999, 38.38 kbps ±50 kHz, sync `B32A`, 63 bytes |
| `homematic` | 868.30, 10 kbps ±19 kHz, sync `E9CAE9CA`, PN9 |
| `cavius` | 869.67, 4.8 kbps FSK |
| `fs20` | 868.35 OOK, pulse capture |
| `sweep-srd` / `sweep-wide` | 863–870 / 830–960 |

## Sources

- rtl_433 decoders, github.com/merbanan/rtl_433/tree/master/src/devices (m_bus.c, fineoffset_wh24.c, fineoffset_wh31l.c, lacrosse_tx29.c, bresser_5in1/6in1/7in1.c, cavius.c, honeywell_wdb_fsk.c, fs20.c)
- wmbusmeters (github.com/wmbusmeters/wmbusmeters); EN 13757-4
- TTN EU868 regional parameters, thethingsnetwork.org/docs/lorawan/regional-parameters/eu868; LoRa Alliance RP002
- Meshtastic radio settings, meshtastic.org/docs/overview/radio-settings and /docs/configuration/radio/lora
- MeshCore Narrow preset: wiki.k-space.ee/projects/radio/MeshCore
- Itho CC1101: community.home-assistant.io/t/guide-controlling-itho-daalderop-fan-with-esp8266-and-cc1101/446808; ESPEasy IthoCC1101
- Ei650RF datasheet (868.499 MHz)
- iown-homecontrol (github.com/Velocet/iown-homecontrol); ramses_rf (github.com/zxdavb/ramses_rf), evofw3; culfw; esphome-zehnder-rf
- Semtech SX1276 datasheet; ETSI EN 300 220 / ERC REC 70-03 Annex 1
