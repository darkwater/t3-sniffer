"""Decode Buva RF frames from sniffer `raw` mode logs (see README, "Buva RF").

usage: python3 tools/buva/decode.py captures/buva/04-*.log

Prints one line per frame: time, RSSI, the 13 data bytes, the CRC, and whether it checks out
against the sender's known seed (or, for unknown senders, the seed it implies).
"""

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from frames import all_frames  # noqa: E402

# CRC-16, poly 0x1021, MSB first, over the 13 data bytes; the initial value differs per sender.
SEEDS = {
    0x24: 0x2C81,  # the panel in the captures
    0x3B: 0x8028,  # the BoxStream unit in the captures
}


def crc16(data, init):
    crc = init
    for byte in data:
        crc ^= byte << 8
        for _ in range(8):
            crc = ((crc << 1) ^ 0x1021) & 0xFFFF if crc & 0x8000 else (crc << 1) & 0xFFFF
    return crc


def implied_seed(data, crc):
    """The initial value that makes `crc` correct for `data` (brute force; fine for a few)."""
    return next(i for i in range(0x10000) if crc16(data, i) == crc)


KINDS = {(0x02, 0x01): "set", (0x07, 0x04): "status", (0x04, 0x02): "?"}


def main(paths):
    for _, _, t, rssi, bits in all_frames(paths):
        if len(bits) < 120:
            continue
        frame = bytes(int(bits[i : i + 8], 2) for i in range(len(bits) - 120, len(bits), 8))
        data, crc = frame[:13], frame[13] << 8 | frame[14]
        if frame[0] in SEEDS:
            check = "ok " if crc16(data, SEEDS[frame[0]]) == crc else "BAD"
        else:
            check = f"seed {implied_seed(data, crc):04x}"
        kind = KINDS.get((frame[2], frame[3]), "")
        print(f"{t / 1000:8.3f}s {rssi:4}  {data.hex(' ')} | {crc:04x}  {check}  {kind}")


if __name__ == "__main__":
    main(sys.argv[1:])
