"""Renders the app icon (same artwork as public/icon.svg) to PNGs with only the standard library.
Usage: python3 scripts/make-icons.py   (writes public/icon-192.png, icon-512.png, icon-maskable-512.png, apple-touch-icon.png)"""
import math, struct, zlib, os

BLUE = (0x25, 0x63, 0xEB)
WHITE = (255, 255, 255)
PATH = [(148, 340), (220, 244), (284, 300), (364, 180)]  # polyline from icon.svg (512 units)
DOT = (364, 180, 26)
STROKE = 36

def seg_dist(px, py, a, b):
    ax, ay = a; bx, by = b
    dx, dy = bx - ax, by - ay
    t = max(0, min(1, ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)))
    return math.hypot(px - (ax + t * dx), py - (ay + t * dy))

def rr_inside(x, y, size, r):
    cx = min(max(x, r), size - r); cy = min(max(y, r), size - r)
    return math.hypot(x - cx, y - cy) <= r

def render(px_size, rounded, glyph_scale):
    ss = 3
    rows = []
    s = 512 / px_size
    for j in range(px_size):
        row = bytearray()
        for i in range(px_size):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sj in range(ss):
                for si in range(ss):
                    x = (i + (si + 0.5) / ss) * s; y = (j + (sj + 0.5) / ss) * s
                    if rounded and not rr_inside(x, y, 512, 112):
                        continue
                    # glyph is scaled about the centre (maskable icons keep it inside the safe zone)
                    gx = (x - 256) / glyph_scale + 256; gy = (y - 256) / glyph_scale + 256
                    on = any(seg_dist(gx, gy, PATH[k], PATH[k + 1]) <= STROKE / 2 for k in range(len(PATH) - 1)) or math.hypot(gx - DOT[0], gy - DOT[1]) <= DOT[2]
                    c = WHITE if on else BLUE
                    acc[0] += c[0]; acc[1] += c[1]; acc[2] += c[2]; acc[3] += 255
            n = ss * ss
            a = acc[3] / n
            if a == 0:
                row += bytes((0, 0, 0, 0))
            else:
                row += bytes((round(acc[0] / (a * n / 255)), round(acc[1] / (a * n / 255)), round(acc[2] / (a * n / 255)), round(a)))
        rows.append(bytes(row))
    return rows

def write_png(path, size, rows):
    raw = b"".join(b"\x00" + r for r in rows)
    def chunk(t, d):
        c = struct.pack(">I", len(d)) + t + d
        return c + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    open(path, "wb").write(png)

out = os.path.join(os.path.dirname(__file__), "..", "public")
for name, size, rounded, scale in [("icon-192.png", 192, True, 1.0), ("icon-512.png", 512, True, 1.0), ("icon-maskable-512.png", 512, False, 0.7), ("apple-touch-icon.png", 180, False, 0.85)]:
    write_png(os.path.join(out, name), size, render(size, rounded, scale))
    print("wrote", name)
