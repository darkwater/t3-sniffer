// Buva RF decoding, ported from tools/buva/frames.py and decode.py (README, "Buva RF").
//
// Pulses → chips (10 µs, bias-tracking slicer) → Manchester bits after the preamble → the last
// 15 bytes: 13 data + CRC-16/0x1021 with a per-sender seed.

const CHIP_US = 10;

export const SEEDS = { 0x24: 0x2c81, 0x3b: 0x8028 };
const NAMES = { 0x24: "panel", 0x3b: "unit" };
const KINDS = { "2,1": "set", "7,4": "status", "4,2": "?" };

/** pulses: µs, alternating levels starting with firstLevel (true = high). */
export function chips(pulses, firstLevel) {
  let p = Array.from(pulses).map((us, i) => [(i % 2 === 0) === firstLevel, us]);
  p = p.slice(1, -1); // the first started before the capture, the last was cut off
  if (p.length && !p[0][0]) p = p.slice(1);
  let out = "";
  let bias = 0;
  for (let i = 0; i + 1 < p.length; i += 2) {
    const high = p[i][1];
    const low = p[i + 1][1];
    const n = Math.max(2, pyRound((high + low) / CHIP_US));
    const h = Math.min(n - 1, Math.max(1, pyRound((high + bias) / CHIP_US)));
    if (n === 2) bias = 0.8 * bias + (0.2 * (low - high)) / 2;
    out += "1".repeat(h) + "0".repeat(n - h);
  }
  return out;
}

/** Python's round(): halves to even, so the port matches the reference decoder exactly. */
function pyRound(x) {
  const r = Math.round(x);
  return Math.abs(x % 1) === 0.5 && r % 2 !== 0 ? r - 1 : r;
}

/** Manchester runs that start with a preamble, from their first 1 bit. */
export function frames(c, minBits = 40) {
  const out = [];
  const re = /(10){8,}/g;
  let pos = 0;
  for (;;) {
    re.lastIndex = pos;
    const m = re.exec(c);
    if (!m) break;
    const mEnd = m.index + m[0].length;
    let best = "";
    let end = mEnd;
    for (const phase of [0, 1]) {
      let bits = "";
      let i = m.index + phase;
      while (i + 1 < c.length && (c.substr(i, 2) === "10" || c.substr(i, 2) === "01")) {
        bits += c[i] === "1" ? "0" : "1";
        i += 2;
      }
      if (bits.length > best.length) {
        best = bits;
        end = i;
      }
    }
    const first = best.indexOf("1");
    if (first >= 8 && best.length - first >= minBits) out.push(best.slice(first));
    pos = Math.max(end, mEnd);
  }
  return out;
}

export function crc16(data, init) {
  let crc = init;
  for (const byte of data) {
    crc ^= byte << 8;
    for (let k = 0; k < 8; k++) {
      crc = crc & 0x8000 ? ((crc << 1) ^ 0x1021) & 0xffff : (crc << 1) & 0xffff;
    }
  }
  return crc;
}

/** Decoded frames in a capture: [{data, crc, check, kind, sender}]. */
export function decode(pulses, firstLevel) {
  const out = [];
  for (const bits of frames(chips(pulses, firstLevel))) {
    if (bits.length < 120) continue;
    const frame = [];
    for (let i = bits.length - 120; i < bits.length; i += 8) {
      frame.push(parseInt(bits.slice(i, i + 8), 2));
    }
    const data = frame.slice(0, 13);
    const crc = (frame[13] << 8) | frame[14];
    let check;
    if (frame[0] in SEEDS) {
      check = crc16(data, SEEDS[frame[0]]) === crc ? "ok" : "BAD";
    } else {
      check = "?";
    }
    out.push({
      data,
      crc,
      check,
      kind: KINDS[`${frame[2]},${frame[3]}`] ?? "",
      sender: NAMES[frame[0]] ?? "",
    });
  }
  return out;
}

/** A human summary of a decoded frame, e.g. "panel set 3" or "unit status 3 (level 22)". */
export function describe(f) {
  if (f.check !== "ok") return "";
  if (f.kind === "set") return `${f.sender} set ${f.data[4]}`;
  if (f.kind === "status") {
    return `${f.sender} status ${f.data[4]} (level ${f.data[5].toString(16)})`;
  }
  return f.sender;
}
