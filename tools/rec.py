"""Read the sniffer's SD card recordings (`R<session>_<part>.T3R`, see
firmware/sniffer/src/record.rs for the format).

usage: python3 -I tools/rec.py [options] <file or directory>...

Directories are searched for .T3R files; parts of one session are read in order as one stream.
Times are real (local, with UTC offset) when the session has a clock record, i.e. when a phone
was connected at some point during that power-on; otherwise seconds since boot.

  --summary       per session: time span, clock, modes, message counts (default)
  --text          everything, one line per message (spectra shortened unless --spectra)
  --jsonl         everything as JSON lines, one object per message, all fields decoded
  --log           like the serial console: log lines plus raw capture pulse lines, which
                  tools/buva/decode.py reads
  --spectra       include full spectra in --text
  --session N     only session N
"""

import json
import struct
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import lora  # noqa: E402  (tools/lora.py)

MAGIC = b"T3REC"  # then the format version, 0, 0
END = {0: "signal gone", 1: "buffer full", 2: "timed out"}
KINDS = {
    0x01: "log",
    0x02: "mode",
    0x03: "clock",
    0x04: "rec_status",
    0x05: "session",
    0x06: "version",
    0x07: "position",
    0x10: "spectrum",
    0x11: "capture",
    0x12: "frame",
    0x13: "lora",
}
CRC = {0: "ok", 1: "BAD", 2: "none"}


def version(path):
    """The file format: 1, or 2 since captures carry their frequency."""
    with open(path, "rb") as f:
        head = f.read(8)
    if len(head) < 8:
        raise ValueError("empty")
    if not head.startswith(MAGIC) or head[5] not in (1, 2):
        raise ValueError("not a sniffer recording (or a newer format)")
    return head[5]


def records(path):
    """(t_us, kind, payload) for each record in one file; stops at a truncated end. Captures in
    version 1 files get a 0 frequency inserted, so they decode like version 2."""
    v = version(path)
    data = Path(path).read_bytes()
    pos = 8
    while pos + 11 <= len(data):
        t_us, length = struct.unpack_from("<QH", data, pos)
        if length == 0 or pos + 10 + length > len(data):
            break
        kind = data[pos + 10]
        payload = data[pos + 11 : pos + 10 + length]
        if kind == 0x11 and v == 1:
            payload = payload[:20] + bytes(4) + payload[20:]
        yield t_us, kind, payload
        pos += 10 + length


def decode(kind, p):
    """A message's payload → dict of its fields."""
    name = KINDS.get(kind, f"0x{kind:02x}")
    m = {"type": name}
    if kind == 0x01:
        m["text"] = p.decode(errors="replace")
    elif kind == 0x02:
        m["command"] = p.decode(errors="replace")
    elif kind == 0x03:
        m["unix_ms"], m["tz_min"], m["instant_us"] = struct.unpack_from("<QhQ", p)
    elif kind == 0x05:
        m["session"], m["part"], m["card_bytes"] = struct.unpack_from("<HHQ", p)
        m["firmware"] = p[12:].decode(errors="replace")
    elif kind == 0x10:
        m["from_hz"], m["to_hz"] = struct.unpack_from("<II", p)
        m["dbm"] = list(struct.unpack_from(f"<{len(p) - 8}b", p, 8))
    elif kind == 0x11:
        (m["time_ms"], m["count"], m["rssi"], m["duration_us"], end, first, m["symbol_us"],
         m["freq_hz"]) = struct.unpack_from("<IIhIBBII", p)
        m["end"] = END.get(end, end)
        m["first_level"] = first
        n = (len(p) - 24) // 2
        m["pulses_us"] = list(struct.unpack_from(f"<{n}H", p, 24))
    elif kind == 0x12:
        m["time_ms"], m["count"] = struct.unpack_from("<II", p)
        m["bytes"] = p[8:].hex()
    elif kind == 0x07:
        lat, lon, alt, m["accuracy_m"], m["fix_unix_ms"] = struct.unpack_from("<iihHQ", p)
        m["lat"], m["lon"] = lat / 1e7, lon / 1e7
        m["alt_m"] = None if alt == -32768 else alt
    elif kind == 0x13:
        (m["time_ms"], m["count"], m["freq_hz"], m["sf"], m["bw_hz"], m["cr"], sync, inv,
         m["rssi"], snr_q, crc) = struct.unpack_from("<IIIBIBBBhbB", p)
        m.update(sync=f"{sync:02x}", inverted_iq=bool(inv), snr=snr_q / 4, crc=CRC.get(crc, crc))
        payload = p[24:]
        m["bytes"] = payload.hex()
        if crc != 1:
            decoded = (lora.decode_meshtastic(payload) if sync == 0x2B
                       else lora.decode_lorawan(payload) if sync == 0x34 else None)
            if decoded:
                m["decoded"] = decoded
    else:
        m["raw"] = p.hex()
    return m


def sessions(paths):
    """{session: [files in part order]} from files and directories."""
    files = []
    for path in map(Path, paths):
        files += sorted(path.glob("*.[Tt]3[Rr]")) if path.is_dir() else [path]
    out = {}
    for f in files:
        try:
            first = next(records(f), None)
        except ValueError as e:  # empty or cut short before the header (a card error)
            print(f"skipping {f}: {e}", file=sys.stderr)
            continue
        if first and first[1] == 0x05:
            s = decode(0x05, first[2])
            key, part = s["session"], s["part"]
        else:  # fall back to the name, R0007_01.T3R
            key, part = int(f.stem[1:5]), int(f.stem[6:8])
        out.setdefault(key, []).append((part, f))
    return {k: [f for _, f in sorted(v)] for k, v in sorted(out.items())}


class Clock:
    """t_us since boot → real time, from the session's (last) clock record."""

    def __init__(self, files):
        self.ref = None
        for f in files:
            for _, kind, p in records(f):
                if kind == 0x03:
                    self.ref = decode(kind, p)

    def real(self, t_us):
        if not self.ref:
            return None
        tz = timezone(timedelta(minutes=self.ref["tz_min"]))
        ms = self.ref["unix_ms"] + (t_us - self.ref["instant_us"]) / 1000
        return datetime.fromtimestamp(ms / 1000, tz)

    def fmt(self, t_us):
        real = self.real(t_us)
        if real:
            return real.isoformat(timespec="milliseconds")
        return f"+{t_us / 1e6:.3f}s"


def stream(files):
    for f in files:
        yield from records(f)


def summary(key, files, clock):
    counts, modes = {}, []
    first = last = None
    for t_us, kind, p in stream(files):
        first = t_us if first is None else first
        last = t_us
        name = KINDS.get(kind, hex(kind))
        counts[name] = counts.get(name, 0) + 1
        if kind == 0x02:
            modes.append((t_us, p.decode(errors="replace")))
    size = sum(f.stat().st_size for f in files)
    print(f"session {key}: {len(files)} file(s), {size / 1e6:.1f} MB")
    if first is None:
        print("  empty")
        return
    print(f"  from {clock.fmt(first)} to {clock.fmt(last)} ({(last - first) / 3.6e9:.2f} h)")
    if not clock.ref:
        print("  no clock record: times are since boot")
    seen = set()
    for t_us, cmd in modes:
        if (cmd, t_us) not in seen:
            seen.add((cmd, t_us))
            print(f"  {clock.fmt(t_us)} mode {cmd}")
    print("  " + ", ".join(f"{n}: {c}" for n, c in sorted(counts.items())))


def text(files, clock, spectra):
    for t_us, kind, p in stream(files):
        m = decode(kind, p)
        when = clock.fmt(t_us)
        typ = m.pop("type")
        if typ == "log":
            print(f"{when} {m['text']}")
        elif typ == "spectrum" and not spectra:
            dbm = m["dbm"]
            top = max(range(len(dbm)), key=dbm.__getitem__)
            hz = m["from_hz"] + (m["to_hz"] - m["from_hz"]) * (top + 0.5) / len(dbm)
            print(f"{when} spectrum peak {dbm[top]} dBm @ {hz / 1e6:.3f} MHz")
        elif typ == "capture":
            pulses = m.pop("pulses_us")
            print(f"{when} capture {json.dumps(m)} pulses {len(pulses)}")
        elif typ == "lora":
            what = m.get("decoded", {}).get("summary", m["bytes"])
            print(f"{when} lora {m['freq_hz'] / 1e6:.3f} SF{m['sf']} {m['rssi']} dBm "
                  f"SNR {m['snr']} crc {m['crc']}: {what}")
        elif typ == "position":
            print(f"{when} position {m['lat']:.6f}, {m['lon']:.6f} ±{m['accuracy_m']} m")
        else:
            print(f"{when} {typ} {json.dumps(m)}")


def jsonl(files, clock):
    for t_us, kind, p in stream(files):
        m = decode(kind, p)
        real = clock.real(t_us)
        out = {"t_boot_s": t_us / 1e6, "time": real.isoformat() if real else None, **m}
        print(json.dumps(out))


def log(files, clock):
    """Serial console style; captures get their `+26 -52 …` pulse lines after them."""
    for t_us, kind, p in stream(files):
        if kind == 0x01:
            print(p.decode(errors="replace"))
        elif kind == 0x11:
            m = decode(kind, p)
            level = m["first_level"]
            tokens = []
            for pulse in m["pulses_us"]:
                tokens.append(f"{'+' if level else '-'}{pulse}")
                level = not level
            for i in range(0, len(tokens), 20):
                print(" ".join(tokens[i : i + 20]))


def main(argv):
    mode, spectra, only, paths = "summary", False, None, []
    args = iter(argv)
    for a in args:
        if a in ("--summary", "--text", "--jsonl", "--log"):
            mode = a[2:]
        elif a == "--spectra":
            spectra = True
        elif a == "--session":
            only = int(next(args))
        elif a.startswith("-"):
            sys.exit(__doc__)
        else:
            paths.append(a)
    if not paths:
        sys.exit(__doc__)
    for key, files in sessions(paths).items():
        if only is not None and key != only:
            continue
        clock = Clock(files)
        if mode == "summary":
            summary(key, files, clock)
        elif mode == "text":
            text(files, clock, spectra)
        elif mode == "jsonl":
            jsonl(files, clock)
        else:
            log(files, clock)


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except BrokenPipeError:
        pass
