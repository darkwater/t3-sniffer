// The sniffer's BLE protocol; see firmware/sniffer/src/link.rs for the authoritative description.

export const SERVICE = "a523ce9b-1af4-4038-a1af-2c44469fac3e";
export const COMMAND = "a523ce9b-1af4-4038-a1af-2c44469fac3f";
export const EVENTS = "a523ce9b-1af4-4038-a1af-2c44469fac40";

/** The firmware's `link::PROTOCOL` this page speaks. */
export const PROTOCOL = 4;

const END = ["", "buffer full", "timed out"];
const REC_STATES = ["no card", "recording", "off", "card error"];

/** Reassembles messages from notifications: each message is `len: u16 | kind: u8 | payload` and
 * starts at a notification boundary, possibly spanning several. */
export class Reassembler {
  constructor() {
    this.reset();
  }

  reset() {
    this.buf = null;
    this.have = 0;
  }

  /** Feeds one notification's bytes; returns the messages it completed. */
  push(bytes) {
    const out = [];
    let pos = 0;
    while (pos < bytes.length) {
      if (!this.buf) {
        if (bytes.length - pos < 3) break; // can't happen with a sane MTU; drop
        const len = bytes[pos] | (bytes[pos + 1] << 8);
        this.buf = new Uint8Array(len);
        this.have = 0;
        pos += 2;
      }
      const take = Math.min(this.buf.length - this.have, bytes.length - pos);
      this.buf.set(bytes.subarray(pos, pos + take), this.have);
      this.have += take;
      pos += take;
      if (this.have === this.buf.length) {
        const msg = parse(this.buf);
        if (msg) out.push(msg);
        this.buf = null;
      }
    }
    return out;
  }
}

const text = new TextDecoder();

/** One message (kind byte + payload) → an object, or null for unknown kinds. */
export function parse(m) {
  const v = new DataView(m.buffer, m.byteOffset, m.byteLength);
  const body = m.subarray(1);
  switch (m[0]) {
    case 0x01:
      return { type: "log", text: text.decode(body) };
    case 0x02:
      return { type: "mode", command: text.decode(body) };
    case 0x03:
      return {
        type: "clock",
        unixMs: Number(v.getBigUint64(1, true)),
        tzMin: v.getInt16(9, true),
        instantUs: Number(v.getBigUint64(11, true)),
      };
    case 0x04:
      return {
        type: "rec",
        state: REC_STATES[m[1]] ?? `state ${m[1]}`,
        session: v.getUint16(2, true),
        part: v.getUint16(4, true),
        bytes: v.getUint32(6, true),
        dropped: v.getUint32(10, true),
        clockSet: m[14] !== 0,
      };
    case 0x06:
      return { type: "version", protocol: v.getUint16(1, true), firmware: text.decode(m.subarray(3)) };
    case 0x07: {
      const alt = v.getInt16(9, true);
      return {
        type: "position",
        lat: v.getInt32(1, true) / 1e7,
        lon: v.getInt32(5, true) / 1e7,
        alt: alt === -32768 ? null : alt,
        accuracy: v.getUint16(11, true),
        fixMs: Number(v.getBigUint64(13, true)),
      };
    }
    case 0x13:
      return {
        type: "lora",
        timeMs: v.getUint32(1, true),
        count: v.getUint32(5, true),
        freqHz: v.getUint32(9, true),
        sf: m[13],
        bwHz: v.getUint32(14, true),
        cr: m[18],
        sync: m[19],
        invertedIq: m[20] !== 0,
        rssi: v.getInt16(21, true),
        snr: v.getInt8(23) / 4,
        crc: ["ok", "BAD", "none"][m[24]] ?? `crc ${m[24]}`,
        bytes: m.slice(25),
      };
    case 0x10: {
      const fromHz = v.getUint32(1, true);
      const toHz = v.getUint32(5, true);
      const live = new Int8Array(m.buffer, m.byteOffset + 9, m.byteLength - 9).slice();
      return { type: "spectrum", fromHz, toHz, live };
    }
    case 0x11: {
      const n = (m.byteLength - 25) >> 1;
      const pulses = new Uint16Array(n);
      for (let i = 0; i < n; i++) pulses[i] = v.getUint16(25 + 2 * i, true);
      return {
        type: "capture",
        timeMs: v.getUint32(1, true),
        count: v.getUint32(5, true),
        rssi: v.getInt16(9, true),
        durationUs: v.getUint32(11, true),
        end: END[m[15]] ?? `end ${m[15]}`,
        firstLevel: m[16] !== 0,
        symbolUs: v.getUint32(17, true),
        freqHz: v.getUint32(21, true),
        pulses,
      };
    }
    case 0x12:
      return {
        type: "frame",
        timeMs: v.getUint32(1, true),
        count: v.getUint32(5, true),
        bytes: m.slice(9),
      };
    default:
      return null;
  }
}
