// Decoders for LoRa packets: Meshtastic (header, default-key decryption, the common message
// types) and LoRaWAN (the clear-text headers). Works in browsers and Node (WebCrypto).
// Field layouts from the Meshtastic protobufs (mesh.proto, portnums.proto, telemetry.proto)
// and the LoRaWAN 1.0 spec; tools/rec.py has a Python copy.

// ---------------------------------------------------------------- Meshtastic

/** The default channel key ("AQ==", PSK index 1), public. */
const DEFAULT_KEY = new Uint8Array([
  0xd4, 0xf1, 0xbb, 0x3a, 0x20, 0x29, 0x07, 0x59, 0xf0, 0xbc, 0xff, 0xab, 0xcf, 0x4e, 0x69, 0x01,
]);

/** Channel names of the modem presets, which use the default key unless changed. */
const PRESET_CHANNELS = [
  "LongFast", "LongSlow", "LongModerate", "MediumFast", "MediumSlow", "ShortFast", "ShortSlow",
  "ShortTurbo", "VeryLongSlow",
];

/** Meshtastic's channel hash: the XOR of the name's bytes and the key's bytes. */
export function channelHash(name, key = DEFAULT_KEY) {
  let h = 0;
  for (const b of new TextEncoder().encode(name)) h ^= b;
  for (const b of key) h ^= b;
  return h;
}

const DEFAULT_CHANNELS = new Map(PRESET_CHANNELS.map((n) => [channelHash(n), n]));

const PORTS = {
  1: "text", 3: "position", 4: "nodeinfo", 5: "routing", 6: "admin", 8: "waypoint",
  32: "reply", 34: "paxcounter", 67: "telemetry", 70: "traceroute", 71: "neighborinfo",
  72: "atak", 73: "map report",
};

const ROLES = [
  "client", "client mute", "router", "router client", "repeater", "tracker", "sensor", "TAK",
  "client hidden", "lost and found", "TAK tracker", "router late",
];

const HW = { 4: "T-Beam", 7: "T-Echo", 9: "RAK4631", 43: "Heltec V3", 50: "T-Deck" };

const nodeId = (n) => "!" + (n >>> 0).toString(16).padStart(8, "0");

/** Decodes a Meshtastic packet; `null` if it's too short to be one. */
export async function decodeMeshtastic(bytes) {
  if (bytes.length < 16) return null;
  const v = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const flags = bytes[12];
  const p = {
    to: v.getUint32(0, true),
    from: v.getUint32(4, true),
    id: v.getUint32(8, true),
    hopLimit: flags & 7,
    hopStart: (flags >> 5) & 7,
    wantAck: (flags & 8) !== 0,
    viaMqtt: (flags & 16) !== 0,
    channelHash: bytes[13],
    nextHop: bytes[14],
    relayNode: bytes[15],
  };
  p.toId = p.to === 0xffffffff ? "everyone" : nodeId(p.to);
  p.fromId = nodeId(p.from);
  p.channel = DEFAULT_CHANNELS.get(p.channelHash) ?? null;
  if (p.channel) {
    try {
      const plain = await aesCtr(DEFAULT_KEY, nonce(p.id, p.from), bytes.subarray(16));
      Object.assign(p, decodeData(plain));
    } catch (e) {
      p.error = `decrypt: ${e.message}`;
    }
  }
  p.summary = summarize(p);
  return p;
}

function nonce(id, from) {
  const n = new Uint8Array(16);
  const v = new DataView(n.buffer);
  v.setUint32(0, id, true); // packet id as a u64, little-endian
  v.setUint32(8, from, true);
  return n;
}

async function aesCtr(key, counter, data) {
  const k = await crypto.subtle.importKey("raw", key, "AES-CTR", false, ["decrypt"]);
  // The firmware counts in the last 4 bytes of the block.
  return new Uint8Array(await crypto.subtle.decrypt({ name: "AES-CTR", counter, length: 32 }, k, data));
}

/** The decrypted `Data` message, and what its payload says. */
function decodeData(plain) {
  const data = protobuf(plain);
  const port = num(data, 1);
  const payload = bytesOf(data, 2);
  const out = { port, portName: PORTS[port] ?? `port ${port}` };
  if (port === undefined || !payload) {
    out.error = "not a Data message (wrong key?)";
    return out;
  }
  try {
    out.message = decodePort(port, payload);
  } catch (e) {
    out.error = `${out.portName}: ${e.message}`;
  }
  return out;
}

function decodePort(port, b) {
  const m = protobuf(b);
  switch (port) {
    case 1:
      return { text: new TextDecoder().decode(b) };
    case 3: {
      const lat = sfixed(m, 1), lon = sfixed(m, 2);
      return {
        lat: lat !== undefined ? lat / 1e7 : undefined,
        lon: lon !== undefined ? lon / 1e7 : undefined,
        alt: signed(num(m, 3)),
        time: num(m, 4),
      };
    }
    case 4:
      return {
        id: str(m, 1), longName: str(m, 2), shortName: str(m, 3),
        hw: HW[num(m, 5)] ?? (num(m, 5) !== undefined ? `hw ${num(m, 5)}` : undefined),
        role: ROLES[num(m, 7) ?? 0],
      };
    case 67: {
      const out = {};
      const dev = bytesOf(m, 2), env = bytesOf(m, 3);
      if (dev) {
        const d = protobuf(dev);
        Object.assign(out, {
          battery: num(d, 1), voltage: float(d, 2), channelUtil: float(d, 3),
          airUtilTx: float(d, 4), uptime: num(d, 5),
        });
      }
      if (env) {
        const e = protobuf(env);
        Object.assign(out, { temperature: float(e, 1), humidity: float(e, 2), pressure: float(e, 3) });
      }
      return out;
    }
    case 70:
      return { route: (m.get(1) ?? []).map((f) => nodeId(f.value)) };
    default:
      return {};
  }
}

function summarize(p) {
  const hops = p.hopStart ? ` · ${p.hopStart - p.hopLimit} hop${p.hopStart - p.hopLimit === 1 ? "" : "s"}` : "";
  const head = `${p.fromId} → ${p.toId}${hops}`;
  if (!p.channel) return `${head} · channel ${p.channelHash} (own key)`;
  if (p.error) return `${head} · ${p.error}`;
  const m = p.message ?? {};
  const f = (x, d = 1) => (x === undefined ? "?" : x.toFixed(d));
  let what;
  switch (p.port) {
    case 1: what = `“${m.text}”`; break;
    case 3: what = m.lat !== undefined ? `at ${f(m.lat, 5)}, ${f(m.lon, 5)}` + (m.alt ? ` ${m.alt} m` : "") : "position (none)"; break;
    case 4: what = `${m.longName ?? "?"} (${m.shortName ?? "?"})` + (m.hw ? `, ${m.hw}` : "") + (m.role ? `, ${m.role}` : ""); break;
    case 67:
      what = m.temperature !== undefined ? `${f(m.temperature)} °C, ${f(m.humidity, 0)}%`
        : `battery ${m.battery ?? "?"}%, ${f(m.voltage, 2)} V, channel ${f(m.channelUtil)}%`;
      break;
    case 70: what = `route ${m.route.join(" → ") || "(direct)"}`; break;
    default: what = "";
  }
  return `${head} · ${p.portName}${what ? ": " + what : ""}`;
}

// A minimal protobuf reader: field number → [{ wire, value }], value a Number/BigInt for
// varints, bytes for the rest.
function protobuf(b) {
  const out = new Map();
  let pos = 0;
  const varint = () => {
    let x = 0n, shift = 0n;
    for (;;) {
      if (pos >= b.length) throw new Error("truncated");
      const byte = b[pos++];
      x |= BigInt(byte & 0x7f) << shift;
      if (!(byte & 0x80)) return x;
      shift += 7n;
    }
  };
  while (pos < b.length) {
    const key = Number(varint());
    const field = key >> 3, wire = key & 7;
    let value;
    if (wire === 0) value = varint();
    else if (wire === 1) { value = b.subarray(pos, pos + 8); pos += 8; }
    else if (wire === 2) { const len = Number(varint()); value = b.subarray(pos, pos + len); pos += len; }
    else if (wire === 5) { value = b.subarray(pos, pos + 4); pos += 4; }
    else throw new Error(`wire type ${wire}`);
    if (pos > b.length) throw new Error("truncated");
    if (wire === 5) value = new DataView(value.buffer, value.byteOffset, 4).getUint32(0, true);
    if (!out.has(field)) out.set(field, []);
    out.get(field).push({ wire, value });
  }
  return out;
}

const first = (m, f) => m.get(f)?.[0];
const num = (m, f) => { const x = first(m, f); return x && (x.wire === 0 || x.wire === 5) ? Number(BigInt.asUintN(32, BigInt(x.value))) : undefined; };
const signed = (x) => (x === undefined ? undefined : x | 0);
const sfixed = (m, f) => { const x = first(m, f); return x?.wire === 5 ? x.value | 0 : undefined; };
const bytesOf = (m, f) => { const x = first(m, f); return x?.wire === 2 ? x.value : undefined; };
const str = (m, f) => { const b = bytesOf(m, f); return b ? new TextDecoder().decode(b) : undefined; };
const float = (m, f) => {
  const x = first(m, f);
  if (x?.wire !== 5) return undefined;
  const v = new DataView(new ArrayBuffer(4));
  v.setUint32(0, x.value, true);
  return v.getFloat32(0, true);
};

// ---------------------------------------------------------------- LoRaWAN

const MTYPES = [
  "join request", "join accept", "unconfirmed up", "unconfirmed down", "confirmed up",
  "confirmed down", "rejoin request", "proprietary",
];

/** The clear-text parts of a LoRaWAN packet; payloads are encrypted per device. */
export function decodeLorawan(b) {
  if (b.length < 1) return null;
  const v = new DataView(b.buffer, b.byteOffset, b.byteLength);
  const mtype = b[0] >> 5;
  const p = { mtype: MTYPES[mtype], major: b[0] & 3 };
  const hex = (o, n) => Array.from(b.subarray(o, o + n)).reverse().map((x) => x.toString(16).padStart(2, "0")).join("");
  if (mtype === 0 && b.length === 23) {
    Object.assign(p, { joinEui: hex(1, 8), devEui: hex(9, 8), devNonce: v.getUint16(17, true) });
    p.summary = `join request from DevEUI ${p.devEui} (JoinEUI ${p.joinEui})`;
  } else if (mtype >= 2 && mtype <= 5 && b.length >= 12) {
    const fctrl = b[5];
    const foptsLen = fctrl & 15;
    p.devAddr = hex(1, 4);
    p.fcnt = v.getUint16(6, true);
    p.adr = (fctrl & 0x80) !== 0;
    p.ack = (fctrl & 0x20) !== 0;
    const portAt = 8 + foptsLen;
    p.fport = portAt < b.length - 4 ? b[portAt] : undefined;
    p.payloadLen = Math.max(0, b.length - 4 - portAt - 1);
    p.network = netId(parseInt(p.devAddr, 16));
    p.summary = `${p.mtype} ${p.devAddr} (${p.network}) #${p.fcnt}` +
      (p.fport !== undefined ? ` port ${p.fport}, ${p.payloadLen} bytes` : "") + (p.adr ? ", ADR" : "");
  } else {
    p.summary = `${p.mtype}, ${b.length} bytes`;
  }
  return p;
}

/** Which network a DevAddr belongs to, for the ones worth knowing. */
function netId(addr) {
  const top7 = addr >>> 25;
  if (top7 === 0x13) return "The Things Network"; // NetID 0x000013: 26xxxxxx / 27xxxxxx
  if (addr >>> 26 === 0) return "private/test"; // NetID 0x000000: 00–03
  return "other";
}
