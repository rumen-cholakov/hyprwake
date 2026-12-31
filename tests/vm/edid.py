"""edid.py DIR: the monitors of the suite, as the EDID blobs they would report.

Dell and AOC differ in everything. The two HPs are one model with a serial
each, as on many desks. The Eizo is smaller and square-ish. The twin has no serial but a dummy number that every
one of its kind reports.
"""
import sys

MONITORS = {
    "dell": ("DEL", 0xD0B5, 0x30315956, "DELL P2419H", "7WL3QQ2", 1920, 1080),
    "aoc": ("AOC", 0x2490, 0x00012D7A, "24G2W1G4", "ATNL81A011221", 1920, 1080),
    "hp1": ("HPN", 0x3469, 0x01010101, "HP E243", "CNK9130XZL", 1920, 1080),
    "hp2": ("HPN", 0x3469, 0x01010101, "HP E243", "CNK9130Y0B", 1920, 1080),
    "eizo": ("ENC", 0x2106, 0x01C2A6F1, "EV1932", "41752109", 1280, 1024),
    "twin": ("SAM", 0x0F39, 0x01010101, "S24F350", None, 1920, 1080),
}


def text(tag, value):
    return bytes([0, 0, 0, tag, 0]) + (value + "\n").ljust(13)[:13].encode()


# 60 Hz as CEA-861 and VESA DMT have it: the clock in 10 kHz, then blanking,
# front porch and sync width, across and down.
TIMINGS = {(1920, 1080): (14850, 280, 88, 44, 45, 4, 5), (1280, 1024): (10800, 408, 48, 112, 42, 1, 3)}


def timing(w, h):
    clock, hb, hf, hs, vb, vf, vs = TIMINGS[w, h]
    return bytes([
        clock & 255, clock >> 8, w & 255, hb & 255, (w >> 8) << 4 | hb >> 8,
        h & 255, vb & 255, (h >> 8) << 4 | vb >> 8, hf, hs, vf << 4 | vs, 0,
        527 & 255, 296 & 255, (527 >> 8) << 4 | 296 >> 8, 0, 0, 0x1E])


def edid(make, product, number, model, serial, w, h):
    letters = [ord(c) - 64 for c in make]
    vendor = letters[0] << 10 | letters[1] << 5 | letters[2]
    blob = bytes([0, 255, 255, 255, 255, 255, 255, 0]) + vendor.to_bytes(2, "big")
    blob += product.to_bytes(2, "little") + number.to_bytes(4, "little")
    blob += bytes([12, 2019 - 1990, 1, 4, 0xA5, 53, 30, 120, 0x3A])  # week, year, 1.4, DP, size
    blob += bytes.fromhex("ee95a3544c99260f5054")  # sRGB
    blob += bytes([0x21, 8, 0]) + b"\x01\x01" * 8
    blob += timing(w, h) + (text(0xFF, serial) if serial else bytes([0, 0, 0, 0x10] + [0] * 14))
    blob += text(0xFC, model) + bytes([0, 0, 0, 0xFD, 0, 50, 75, 30, 83, 17, 1]) + b"\n" + b" " * 6
    blob += b"\0"
    return blob + bytes([-sum(blob) & 255])


if __name__ == "__main__":
    for name, monitor in MONITORS.items():
        with open(f"{sys.argv[1]}/{name}.bin", "wb") as f:
            f.write(edid(*monitor))
