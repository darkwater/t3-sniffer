"""Buva RF captures (sniffer `raw` mode logs) → bit strings, one per packet.

Chain: pulse lengths → chips (10 µs, bias-tracking slicer, since a frequency offset skews highs vs
lows but not their sum) → Manchester (chip pair 10 → 0, 01 → 1) → bits from the first 1 after the
all-zero preamble.
"""
import re
import sys

CHIP_US = 10.0


def captures(path):
    """{capture number: (time ms, rssi, [(level, µs), ...])}"""
    caps, cur = {}, None
    for line in open(path):
        m = re.search(r"(\d+)ms #(\d+) rssi (-?\d+)", line)
        if m:
            cur = int(m.group(2))
            caps[cur] = (int(m.group(1)), int(m.group(3)), [])
            continue
        if cur is not None and re.match(r"^[+-]\d", line):
            # Serial output occasionally drops or mangles characters; skip what doesn't parse.
            caps[cur][2].extend(
                (t[0] == "+", int(t[1:])) for t in line.split() if re.fullmatch(r"[+-]\d+", t)
            )
        elif "INFO" in line:
            cur = None
    return caps


def chips(pulses):
    pulses = pulses[1:-1]  # the first started before the capture, the last was cut off
    if pulses and not pulses[0][0]:
        pulses = pulses[1:]
    out, bias = [], 0.0
    for (_, high), (_, low) in zip(pulses[::2], pulses[1::2]):
        n = max(2, round((high + low) / CHIP_US))
        h = min(n - 1, max(1, round((high + bias) / CHIP_US)))
        if n == 2:
            bias = 0.8 * bias + 0.2 * (low - high) / 2
        out.append("1" * h + "0" * (n - h))
    return "".join(out)


def frames(c, min_bits=40):
    """Manchester runs that start with a preamble, from their first 1 bit."""
    pos = 0
    while m := re.compile(r"(10){8,}").search(c, pos):
        best, end = "", m.end()
        for phase in (0, 1):
            bits, i = [], m.start() + phase
            while i + 1 < len(c) and c[i : i + 2] in ("10", "01"):
                bits.append("0" if c[i] == "1" else "1")
                i += 2
            if len(bits) > len(best):
                best, end = "".join(bits), i
        first = best.find("1")
        if first >= 8 and len(best) - first >= min_bits:
            yield best[first:]
        pos = max(end, m.end())


def all_frames(paths):
    for path in paths:
        for n, (t, rssi, pulses) in sorted(captures(path).items()):
            for bits in frames(chips(pulses)):
                yield path, n, t, rssi, bits


if __name__ == "__main__":
    for path, n, t, rssi, bits in all_frames(sys.argv[1:]):
        print(f"{t / 1000:8.3f}s {rssi:4} #{n:<3} {len(bits):3} {bits}")
