"""Find a CRC-16 polynomial from frames (bit strings). XOR of two same-length frames cancels init
and xorout, so only (poly, bit order) is searched: crc0(d1 ^ d2) == c1 ^ c2 for every pair."""
import itertools
import sys

sys.path.insert(0, "tools/buva")
from frames import all_frames


def to_bytes(bits, reflect):
    out = []
    for i in range(0, len(bits), 8):
        byte = bits[i : i + 8]
        out.append(int(byte[::-1] if reflect else byte, 2))
    return out


def crc0(data, poly, reflect):
    """CRC with init 0, xorout 0. reflect: LSB-first in and out."""
    if reflect:
        rpoly = int(f"{poly:016b}"[::-1], 2)
        crc = 0
        for b in data:
            crc ^= b
            for _ in range(8):
                crc = (crc >> 1) ^ rpoly if crc & 1 else crc >> 1
        return crc
    crc = 0
    for b in data:
        crc ^= b << 8
        for _ in range(8):
            crc = ((crc << 1) ^ poly) & 0xFFFF if crc & 0x8000 else (crc << 1) & 0xFFFF
    return crc


def search(frames, start, nbytes):
    """frames: bit strings; frame = bits[start : start + 8 * nbytes], CRC = last 2 bytes."""
    found = []
    for reflect in (False, True):
        pkts = []
        for f in frames:
            if start < 0:
                f = "0" * -start + f
                s = 0
            else:
                s = start
            seg = f[s : s + 8 * nbytes]
            if len(seg) < 8 * nbytes:
                continue
            b = to_bytes(seg, reflect)
            crc = (b[-2] << 8 | b[-1]) if not reflect else (b[-1] << 8 | b[-2])
            pkts.append((tuple(b[:-2]), crc))
        pkts = list(dict.fromkeys(pkts))
        pairs = [(a, b) for a, b in itertools.combinations(pkts, 2) if a[0] != b[0]][:6]
        if len(pairs) < 3:
            continue
        diffs = [([x ^ y for x, y in zip(a[0], b[0])], a[1] ^ b[1]) for a, b in pairs]
        for poly in range(1, 0x10000, 2):
            if all(crc0(d, poly, reflect) == c for d, c in diffs):
                found.append((poly, reflect, pkts))
    return found


if __name__ == "__main__":
    paths, prefix, length = sys.argv[1:-2], sys.argv[-2], int(sys.argv[-1])
    frames = [b for *_, b in all_frames(paths) if b.startswith(prefix) and len(b) >= length]
    print(f"{len(frames)} frames")
    for start in range(-8, 9):
        for nbytes in range(8, 18):
            if start + 8 * nbytes > length or start + 8 * nbytes < length - 12:
                continue
            for poly, reflect, pkts in search(frames, start, nbytes):
                print(f"start {start:+} bytes {nbytes} poly {poly:04x} reflect {reflect} ({len(pkts)} distinct)")
