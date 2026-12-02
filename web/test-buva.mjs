// Checks web/buva.js against tools/buva/decode.py: prints the same lines for a capture log.
// usage: node web/test-buva.mjs captures/buva/x.log | diff - <(python3 tools/buva/decode.py captures/buva/x.log)
import { readFileSync } from "node:fs";
import { decode, crc16 } from "./buva.js";

function captures(path) {
  const caps = new Map();
  let cur = null;
  for (const line of readFileSync(path, "utf8").split("\n")) {
    const m = line.match(/(\d+)ms #(\d+) rssi (-?\d+)/);
    if (m) {
      cur = { t: +m[1], rssi: +m[3], pulses: [] };
      caps.set(+m[2], cur);
      continue;
    }
    if (cur && /^[+-]\d/.test(line)) {
      for (const t of line.split(/\s+/)) if (/^[+-]\d+$/.test(t)) cur.pulses.push([t[0] === "+", +t.slice(1)]);
    } else if (line.includes("INFO")) cur = null;
  }
  return [...caps.entries()].sort((a, b) => a[0] - b[0]).map((e) => e[1]);
}

const implied = (data, crc) => { for (let i = 0; i < 0x10000; i++) if (crc16(data, i) === crc) return i; };
const hex = (b) => b.map((x) => x.toString(16).padStart(2, "0")).join(" ");

for (const path of process.argv.slice(2)) {
  for (const c of captures(path)) {
    if (!c.pulses.length) continue;
    // The log's levels always alternate, so the first level and the lengths are enough.
    for (const f of decode(c.pulses.map((p) => p[1]), c.pulses[0][0])) {
      const check = f.check === "ok" ? "ok " : f.check === "BAD" ? "BAD" : `seed ${implied(f.data, f.crc).toString(16).padStart(4, "0")}`;
      const t = (c.t / 1000).toFixed(3).padStart(8);
      console.log(`${t}s ${String(c.rssi).padStart(4)}  ${hex(f.data)} | ${f.crc.toString(16).padStart(4, "0")}  ${check}  ${f.kind}`);
    }
  }
}
