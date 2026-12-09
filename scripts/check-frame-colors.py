import struct
import sys
import zlib
from pathlib import Path

PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
CHANNELS = {2: 3, 6: 4}


def main():
    if len(sys.argv) < 3:
        print("usage: check-frame-colors.py <png> <RRGGBB>...")
        return 2
    width, height, channels, rows = read_png(Path(sys.argv[1]))
    colors = {bytes.fromhex(color) for color in sys.argv[2:]}
    found = set()
    for row in rows:
        for x in range(width):
            pixel = bytes(row[x * channels : x * channels + 3])
            if pixel in colors:
                found.add(pixel)
    missing = colors - found
    for color in sorted(missing):
        print(f"{sys.argv[1]}: no pixel of #{color.hex().upper()} in {width}x{height}")
    if missing:
        return 1
    print(f"{sys.argv[1]}: all {len(colors)} colors found")
    return 0


def read_png(path):
    data = path.read_bytes()
    if not data.startswith(PNG_SIGNATURE):
        raise SystemExit(f"{path}: not a PNG")
    at = len(PNG_SIGNATURE)
    compressed = bytearray()
    width = height = channels = 0
    while at < len(data):
        (length,) = struct.unpack(">I", data[at : at + 4])
        kind = data[at + 4 : at + 8]
        body = data[at + 8 : at + 8 + length]
        at += 12 + length
        if kind == b"IHDR":
            width, height, depth, color_type, _, _, interlace = struct.unpack(">IIBBBBB", body)
            if depth != 8 or color_type not in CHANNELS or interlace != 0:
                raise SystemExit(f"{path}: depth {depth}, color type {color_type}, interlace {interlace}")
            channels = CHANNELS[color_type]
        elif kind == b"IDAT":
            compressed += body
        elif kind == b"IEND":
            break
    return width, height, channels, unfilter(zlib.decompress(compressed), width, height, channels)


def unfilter(raw, width, height, channels):
    stride = width * channels
    rows = []
    previous = bytearray(stride)
    at = 0
    for _ in range(height):
        kind = raw[at]
        line = bytearray(raw[at + 1 : at + 1 + stride])
        at += 1 + stride
        for i in range(stride):
            left = line[i - channels] if i >= channels else 0
            up = previous[i]
            upper_left = previous[i - channels] if i >= channels else 0
            if kind == 1:
                line[i] = (line[i] + left) & 0xFF
            elif kind == 2:
                line[i] = (line[i] + up) & 0xFF
            elif kind == 3:
                line[i] = (line[i] + (left + up) // 2) & 0xFF
            elif kind == 4:
                line[i] = (line[i] + paeth(left, up, upper_left)) & 0xFF
        rows.append(line)
        previous = line
    return rows


def paeth(left, up, upper_left):
    estimate = left + up - upper_left
    distance_left = abs(estimate - left)
    distance_up = abs(estimate - up)
    distance_upper_left = abs(estimate - upper_left)
    if distance_left <= distance_up and distance_left <= distance_upper_left:
        return left
    if distance_up <= distance_upper_left:
        return up
    return upper_left


if __name__ == "__main__":
    sys.exit(main())
