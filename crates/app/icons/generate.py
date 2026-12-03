#!/usr/bin/env python3
"""Draws Aurion's app icon (icon-1024.png) and menu-bar template icon (tray.png).

Usage: python3 generate.py <out-dir>; then resize with sips and build icon.icns with iconutil
(see the commands in crates/app/icons/README.md)."""
import zlib, struct, math, sys
def png(path, w, h, px):
    raw = b''.join(b'\x00' + bytes(px[y*w*4:(y+1)*w*4]) for y in range(h))
    def chunk(t, d): return struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d) & 0xffffffff)
    open(path, 'wb').write(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', w, h, 8, 6, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw, 9)) + chunk(b'IEND', b''))
def clamp(x): return max(0.0, min(1.0, x))

# Mark geometry as fractions of the canvas: a dot and three arcs on each side,
# drawn as strokes with round caps.
DOT = 0.062
HALF_WIDTH = 0.026
ARCS = [(0.135, 38), (0.215, 40), (0.295, 42)]  # (radius, half-angle in degrees)

def arc_distance(dx, dy, radius, half_angle):
    """Distance from (dx, dy) to an arc centred on the +x axis (mirrored for -x)."""
    x, y = abs(dx), dy
    ang = math.atan2(y, x)
    if abs(ang) <= half_angle:
        return abs(math.hypot(x, y) - radius)
    # Outside the span: distance to the nearer round end cap.
    ex, ey = radius * math.cos(half_angle), radius * math.sin(half_angle) * (1 if y > 0 else -1)
    return math.hypot(x - ex, y - ey)

# Menu-bar version: fewer, bolder strokes so it reads at 22 pt.
TRAY = dict(dot=0.10, half_width=0.055, arcs=[(0.245, 40), (0.395, 42)])

def coverage(px, py, s, aa, dot=DOT, half_width=HALF_WIDTH, arcs=ARCS):
    cx = cy = s / 2
    dx, dy = px - cx, py - cy
    d = math.hypot(dx, dy) - dot * s
    for r, a in arcs:
        d = min(d, arc_distance(dx, dy, r * s, math.radians(a)) - half_width * s)
    return clamp(0.5 - d / aa)

def app_icon(s):
    px = bytearray(s * s * 4)
    rad, m = s * 0.225, s * 0.1
    for y in range(s):
        for x in range(s):
            qx = max(abs(x + 0.5 - s / 2) - (s / 2 - m - rad), 0)
            qy = max(abs(y + 0.5 - s / 2) - (s / 2 - m - rad), 0)
            bg = clamp(rad - math.hypot(qx, qy) + 0.5)
            t = clamp(((x + y) / (2 * s) - 0.1) / 0.8)
            r0, g0, b0 = (0.22 * (1 - t) + 0.06 * t, 0.20 * (1 - t) + 0.58 * t, 0.52 * (1 - t) + 0.62 * t)
            fg = coverage(x + 0.5, y + 0.5, s, 1.2)
            r, g, b = (r0 * (1 - fg) + fg, g0 * (1 - fg) + fg, b0 * (1 - fg) + fg)
            i = (y * s + x) * 4
            px[i:i + 4] = bytes((int(r * 255 + 0.5), int(g * 255 + 0.5), int(b * 255 + 0.5), int(bg * 255 + 0.5)))
    return px

def tray_icon(s):
    # The mark fills more of the small menu-bar canvas.
    px = bytearray(s * s * 4)
    scale = 0.92
    for y in range(s):
        for x in range(s):
            u = (x + 0.5 - s / 2) / scale + s / 2
            v = (y + 0.5 - s / 2) / scale + s / 2
            a = coverage(u, v, s, 1.0 / scale, **TRAY)
            i = (y * s + x) * 4
            px[i:i + 4] = bytes((0, 0, 0, int(a * 255 + 0.5)))
    return px

out = sys.argv[1]
png(f'{out}/icon-1024.png', 1024, 1024, app_icon(1024))
png(f'{out}/tray.png', 44, 44, tray_icon(44))
