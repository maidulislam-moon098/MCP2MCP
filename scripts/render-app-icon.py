"""Rasterise the mcp2mcp woven app icon (mirrors desktop/src-tauri/icons/icon.svg) with alpha.

Usage: python3 scripts/render-app-icon.py desktop/src-tauri/icons/icon.png
Then rebuild AgentFabric.icns from it with sips + iconutil.
"""
import sys
import numpy as np
from PIL import Image

N = 1024
out = sys.argv[1]
yy, xx = np.mgrid[0:N, 0:N].astype(np.float64) + 0.5
img = np.zeros((N, N, 4))  # premultiplied RGBA, 0..1


def hexc(h):
    return np.array([int(h[i:i + 2], 16) / 255 for i in (1, 3, 5)])


def paint(cov, rgb, alpha=1.0):
    a = np.clip(cov, 0, 1)[..., None] * alpha
    col = rgb if np.ndim(rgb) == 3 else np.broadcast_to(rgb, (N, N, 3))
    img[..., :3] = col * a + img[..., :3] * (1 - a)
    img[..., 3:] = a + img[..., 3:] * (1 - a)


def rrect_sdf(x0, y0, x1, y1, r):
    cx, cy, hx, hy = (x0 + x1) / 2, (y0 + y1) / 2, (x1 - x0) / 2 - r, (y1 - y0) / 2 - r
    qx, qy = np.abs(xx - cx) - hx, np.abs(yy - cy) - hy
    return np.hypot(np.maximum(qx, 0), np.maximum(qy, 0)) + np.minimum(np.maximum(qx, qy), 0) - r


bg = hexc('#141517')
d = rrect_sdf(72, 72, 952, 952, 206)
paint(0.5 - d, bg)
paint(np.clip(0.5 - np.abs(d + 1) + 0.5, 0, 1) * (d < 0.5), np.ones(3), 0.08)

S, O = 10.0, 512 - 32 * 10.0  # mark units → pixels


def seg(x1, y1, x2, y2, width, cap='round'):
    X1, Y1, X2, Y2 = (v * S + O for v in (x1, y1, x2, y2))
    hw = width * S / 2
    if cap == 'round':
        dx, dy = X2 - X1, Y2 - Y1
        t = np.clip(((xx - X1) * dx + (yy - Y1) * dy) / (dx * dx + dy * dy), 0, 1)
        return np.hypot(xx - (X1 + t * dx), yy - (Y1 + t * dy)) - hw
    # butt: axis-aligned box
    if Y1 == Y2:
        return rrect_sdf(min(X1, X2), Y1 - hw, max(X1, X2), Y1 + hw, 0)
    return rrect_sdf(X1 - hw, min(Y1, Y2), X1 + hw, max(Y1, Y2), 0)


weft = hexc('#f4f4f5')
t = np.clip(((yy - O) / S - 12) / 40, 0, 1)[..., None]
warp = hexc('#99f6e4') * (1 - t) + hexc('#2dd4bf') * t

for (x1, y1, x2, y2), col in [
    ((12, 24, 52, 24), weft),
    ((24, 12, 24, 52), warp),
    ((12, 40, 52, 40), weft),
    ((40, 12, 40, 52), warp),
]:
    paint(0.5 - seg(x1, y1, x2, y2, 13), bg)
    paint(0.5 - seg(x1, y1, x2, y2, 7), col)
paint(0.5 - seg(36, 24, 44, 24, 13, 'butt'), bg)
paint(0.5 - seg(33, 24, 47, 24, 7, 'butt'), weft)

a = img[..., 3:]
rgb = np.where(a > 0, img[..., :3] / np.maximum(a, 1e-9), 0)
Image.fromarray((np.dstack([rgb, a]) * 255 + 0.5).clip(0, 255).astype(np.uint8), 'RGBA').save(out)
print('wrote', out)
