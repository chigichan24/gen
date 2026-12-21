#!/usr/bin/env python3
"""Look at a RAW10 frame dumped from the Pixel 8's camera receive path.

    tools/raw10_view.py DUMP --width 4080 --height 3072 [--stride 5120] -o OUT.png

DUMP is packed MIPI RAW10 (4 pixels in 5 bytes, the low bits in the fifth),
one line every --stride bytes. The picture is a half-size quick look: each
2x2 Bayer cell becomes one pixel (R, mean of the greens, B, assuming RGGB),
with a plain gain so the brightest 1% clips. Lines the DMA never wrote stay
whatever the memory held. Needs numpy and Pillow.
"""

import argparse

import numpy as np
from PIL import Image


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dump")
    ap.add_argument("--width", type=int, default=4080)
    ap.add_argument("--height", type=int, default=3072)
    ap.add_argument("--stride", type=int)
    ap.add_argument("--order", default="RGGB", choices=["RGGB", "GRBG", "GBRG", "BGGR"])
    ap.add_argument("-o", "--out", default="frame.png")
    args = ap.parse_args()
    w, h = args.width, args.height
    stride = args.stride or (w * 10 // 8 + 63) // 64 * 64
    data = np.fromfile(args.dump, dtype=np.uint8)
    h = min(h, len(data) // stride)
    rows = data[: h * stride].reshape(h, stride)[:, : w * 5 // 4].reshape(h, -1, 5).astype(np.uint16)
    px = np.empty((h, rows.shape[1] * 4), np.uint16)
    for i in range(4):
        px[:, i::4] = (rows[:, :, i] << 2) | ((rows[:, :, 4] >> (2 * i)) & 3)
    h2, w2 = h // 2 * 2, px.shape[1] // 2 * 2
    px = px[:h2, :w2].astype(np.float32)
    cell = {k: px[dy::2, dx::2] for k, (dy, dx) in zip(args.order, [(0, 0), (0, 1), (1, 0), (1, 1)])}
    greens = [px[dy::2, dx::2] for c, (dy, dx) in zip(args.order, [(0, 0), (0, 1), (1, 0), (1, 1)]) if c == "G"]
    rgb = np.stack([cell["R"], (greens[0] + greens[1]) / 2, cell["B"]], axis=-1)
    rgb -= 64  # black level, typical for 10-bit sensors
    top = max(np.percentile(rgb, 99), 1)
    out = np.clip(rgb / top * 255, 0, 255).astype(np.uint8)
    Image.fromarray(out).save(args.out)
    print(f"{args.out}: {out.shape[1]}x{out.shape[0]} from {h} lines; raw min {px.min():.0f} max {px.max():.0f} mean {px.mean():.1f}")


if __name__ == "__main__":
    main()
