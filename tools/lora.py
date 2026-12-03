"""Decoders for LoRa packets: Meshtastic (header, default-key decryption, the common message
types) and LoRaWAN (the clear-text headers). A copy of web/lora.js; keep them in step.

Standard library only, so AES-128 (for Meshtastic's AES-CTR) is implemented here.
"""

import struct

# ---------------------------------------------------------------- AES-128 (encryption only)


def _sbox():
    sbox, p, q = [0] * 256, 1, 1
    while True:
        p = p ^ ((p << 1) & 0xFF) ^ (0x1B if p & 0x80 else 0)  # p *= 3 in GF(2^8)
        q ^= q << 1
        q ^= q << 2
        q ^= q << 4
        q &= 0xFF
        if q & 0x80:
            q ^= 0x09  # q /= 3
        x = q ^ (q << 1 | q >> 7) ^ (q << 2 | q >> 6) ^ (q << 3 | q >> 5) ^ (q << 4 | q >> 4)
        sbox[p] = (x ^ 0x63) & 0xFF
        if p == 1:
            break
    sbox[0] = 0x63
    return sbox


SBOX = _sbox()


def _xtime(a):
    return ((a << 1) ^ 0x1B) & 0xFF if a & 0x80 else a << 1


def _expand(key):
    w = [list(key[i : i + 4]) for i in range(0, 16, 4)]
    rcon = 1
    for i in range(4, 44):
        t = list(w[i - 1])
        if i % 4 == 0:
            t = [SBOX[b] for b in t[1:] + t[:1]]
            t[0] ^= rcon
            rcon = _xtime(rcon)
        w.append([a ^ b for a, b in zip(w[i - 4], t)])
    return [sum(w[r * 4 : r * 4 + 4], []) for r in range(11)]


def aes128_encrypt_block(round_keys, block):
    s = [b ^ k for b, k in zip(block, round_keys[0])]
    for r in range(1, 11):
        s = [SBOX[b] for b in s]
        s = [s[(i + 4 * (i % 4)) % 16] for i in range(16)]  # shift rows (column-major state)
        if r != 10:
            out = []
            for c in range(4):
                a = s[c * 4 : c * 4 + 4]
                t = a[0] ^ a[1] ^ a[2] ^ a[3]
                out += [a[i] ^ t ^ _xtime(a[i] ^ a[(i + 1) % 4]) for i in range(4)]
            s = out
        s = [b ^ k for b, k in zip(s, round_keys[r])]
    return bytes(s)


def aes_ctr(key, counter, data, counter_bytes=4):
    """AES-128-CTR; the counter is the last `counter_bytes` of the block, big-endian."""
    rk = _expand(key)
    block = bytearray(counter)
    out = bytearray()
    for i in range(0, len(data), 16):
        ks = aes128_encrypt_block(rk, block)
        out += bytes(a ^ b for a, b in zip(data[i : i + 16], ks))
        n = int.from_bytes(block[-counter_bytes:], "big") + 1
        block[-counter_bytes:] = (n % (1 << (8 * counter_bytes))).to_bytes(counter_bytes, "big")
    return bytes(out)


# ---------------------------------------------------------------- Meshtastic

DEFAULT_KEY = bytes.fromhex("d4f1bb3a20290759f0bcffabcf4e6901")  # "AQ==", public
PRESET_CHANNELS = ["LongFast", "LongSlow", "LongModerate", "MediumFast", "MediumSlow",
                   "ShortFast", "ShortSlow", "ShortTurbo", "VeryLongSlow"]


def channel_hash(name, key=DEFAULT_KEY):
    h = 0
    for b in name.encode() + key:
        h ^= b
    return h


DEFAULT_CHANNELS = {channel_hash(n): n for n in PRESET_CHANNELS}
PORTS = {1: "text", 3: "position", 4: "nodeinfo", 5: "routing", 6: "admin", 8: "waypoint",
         32: "reply", 34: "paxcounter", 67: "telemetry", 70: "traceroute", 71: "neighborinfo",
         72: "atak", 73: "map report"}
ROLES = ["client", "client mute", "router", "router client", "repeater", "tracker", "sensor",
         "TAK", "client hidden", "lost and found", "TAK tracker", "router late"]
HW = {4: "T-Beam", 7: "T-Echo", 9: "RAK4631", 43: "Heltec V3", 50: "T-Deck"}


def node_id(n):
    return f"!{n:08x}"


def protobuf(b):
    """field number → [(wire type, value)]: ints for varints and fixed32, bytes otherwise."""
    out, pos = {}, 0

    def varint():
        nonlocal pos
        x = shift = 0
        while True:
            byte = b[pos]
            pos += 1
            x |= (byte & 0x7F) << shift
            if not byte & 0x80:
                return x
            shift += 7

    while pos < len(b):
        key = varint()
        field, wire = key >> 3, key & 7
        if wire == 0:
            value = varint()
        elif wire == 1:
            value, pos = b[pos : pos + 8], pos + 8
        elif wire == 2:
            n = varint()
            value, pos = b[pos : pos + n], pos + n
        elif wire == 5:
            value, pos = struct.unpack_from("<I", b, pos)[0], pos + 4
        else:
            raise ValueError(f"wire type {wire}")
        if pos > len(b):
            raise ValueError("truncated")
        out.setdefault(field, []).append((wire, value))
    return out


def _first(m, f, wires):
    for wire, value in m.get(f, []):
        if wire in wires:
            return value
    return None


def _num(m, f):
    v = _first(m, f, (0, 5))
    return None if v is None else v & 0xFFFFFFFF


def _s32(v):
    return None if v is None else (v & 0xFFFFFFFF) - (1 << 32) * bool(v & 0x80000000)


def _float(m, f):
    v = _first(m, f, (5,))
    return None if v is None else struct.unpack("<f", struct.pack("<I", v))[0]


def _str(m, f):
    v = _first(m, f, (2,))
    return None if v is None else v.decode(errors="replace")


def decode_meshtastic(b):
    """A dict describing the packet, with a `summary`; None if too short to be one."""
    if len(b) < 16:
        return None
    to, frm, pid = struct.unpack_from("<III", b)
    flags = b[12]
    p = {"to": "everyone" if to == 0xFFFFFFFF else node_id(to), "from": node_id(frm), "id": pid,
         "hop_limit": flags & 7, "hop_start": flags >> 5 & 7, "channel_hash": b[13]}
    p["channel"] = DEFAULT_CHANNELS.get(b[13])
    if p["channel"]:
        nonce = struct.pack("<QI", pid, frm) + bytes(4)
        try:
            data = protobuf(aes_ctr(DEFAULT_KEY, nonce, b[16:]))
            port, payload = _num(data, 1), _first(data, 2, (2,))
            p["port"] = PORTS.get(port, f"port {port}")
            if port is None or payload is None:
                p["error"] = "not a Data message (wrong key?)"
            else:
                p["message"] = _decode_port(port, payload)
        except (ValueError, IndexError, struct.error) as e:
            p["error"] = f"decode: {e}"
    p["summary"] = _summary(p)
    return p


def _decode_port(port, b):
    if port == 1:
        return {"text": b.decode(errors="replace")}
    m = protobuf(b)
    if port == 3:
        lat, lon = _s32(_first(m, 1, (5,))), _s32(_first(m, 2, (5,)))
        alt = _num(m, 3)
        return {"lat": lat / 1e7 if lat is not None else None,
                "lon": lon / 1e7 if lon is not None else None,
                "alt": _s32(alt), "time": _num(m, 4)}
    if port == 4:
        hw = _num(m, 5)
        role = _num(m, 7) or 0
        return {"id": _str(m, 1), "long_name": _str(m, 2), "short_name": _str(m, 3),
                "hw": HW.get(hw, None if hw is None else f"hw {hw}"),
                "role": ROLES[role] if role < len(ROLES) else f"role {role}"}
    if port == 67:
        out = {}
        dev, env = _first(m, 2, (2,)), _first(m, 3, (2,))
        if dev is not None:
            d = protobuf(dev)
            out.update(battery=_num(d, 1), voltage=_float(d, 2), channel_util=_float(d, 3),
                       air_util_tx=_float(d, 4), uptime=_num(d, 5))
        if env is not None:
            e = protobuf(env)
            out.update(temperature=_float(e, 1), humidity=_float(e, 2), pressure=_float(e, 3))
        return out
    if port == 70:
        return {"route": [node_id(v) for w, v in m.get(1, []) if w == 5]}
    return {}


def _summary(p):
    hops = p["hop_start"] - p["hop_limit"]
    head = f"{p['from']} → {p['to']}" + (f", {hops} hop{'s' * (hops != 1)}" if p["hop_start"] else "")
    if not p["channel"]:
        return f"{head}, channel {p['channel_hash']} (own key)"
    if "error" in p:
        return f"{head}, {p['error']}"
    m = p.get("message", {})

    def f(x, d=1):
        return "?" if x is None else f"{x:.{d}f}"

    port = p["port"]
    if port == "text":
        what = f"“{m['text']}”"
    elif port == "position":
        what = f"at {f(m['lat'], 5)}, {f(m['lon'], 5)}" if m["lat"] is not None else "(none)"
    elif port == "nodeinfo":
        what = f"{m['long_name']} ({m['short_name']}), {m['hw']}, {m['role']}"
    elif port == "telemetry":
        what = (f"{f(m.get('temperature'))} °C, {f(m.get('humidity'), 0)}%"
                if m.get("temperature") is not None else
                f"battery {m.get('battery')}%, {f(m.get('voltage'), 2)} V, "
                f"channel {f(m.get('channel_util'))}%")
    elif port == "traceroute":
        what = "route " + (" → ".join(m["route"]) or "(direct)")
    else:
        what = ""
    return f"{head}, {port}" + (f": {what}" if what else "")


# ---------------------------------------------------------------- LoRaWAN

MTYPES = ["join request", "join accept", "unconfirmed up", "unconfirmed down", "confirmed up",
          "confirmed down", "rejoin request", "proprietary"]


def decode_lorawan(b):
    if not b:
        return None
    mtype = b[0] >> 5
    p = {"mtype": MTYPES[mtype]}
    if mtype == 0 and len(b) == 23:
        p.update(join_eui=b[1:9][::-1].hex(), dev_eui=b[9:17][::-1].hex())
        p["summary"] = f"join request from DevEUI {p['dev_eui']} (JoinEUI {p['join_eui']})"
    elif 2 <= mtype <= 5 and len(b) >= 12:
        addr = int.from_bytes(b[1:5], "little")
        fctrl = b[5]
        port_at = 8 + (fctrl & 15)
        p.update(dev_addr=f"{addr:08x}", fcnt=struct.unpack_from("<H", b, 6)[0],
                 adr=bool(fctrl & 0x80),
                 fport=b[port_at] if port_at < len(b) - 4 else None,
                 payload_len=max(0, len(b) - 4 - port_at - 1),
                 network="The Things Network" if addr >> 25 == 0x13
                 else "private/test" if addr >> 26 == 0 else "other")
        p["summary"] = (f"{p['mtype']} {p['dev_addr']} ({p['network']}) #{p['fcnt']}"
                        + (f" port {p['fport']}, {p['payload_len']} bytes"
                           if p["fport"] is not None else "") + (", ADR" if p["adr"] else ""))
    else:
        p["summary"] = f"{p['mtype']}, {len(b)} bytes"
    return p
