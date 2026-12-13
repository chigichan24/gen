#!/usr/bin/env python3
"""Check that CJK text is drawn with the right glyphs for its language.

Boots the kernel with the fake model, opens its Han unification screen (the
same six characters, 直骨誤今化海, drawn as ja, zh-Hans, zh-Hant and ko) and
checks, character by character, that each locale got its own glyph where
its font draws one, and the Japanese glyph where it does not. Then the whole
screen is compared with a golden checksum, which also covers CJK line
breaking in the paragraphs below.

  tools/cjk_check.py            # check
  tools/cjk_check.py --update   # accept the current rendering as golden;
                                # also refreshes docs/images/han-unification.png
"""

import argparse
import hashlib
import os
import struct
import subprocess
import sys
import zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GOLDEN = os.path.join(ROOT, "tools", "golden", "han-unification.sha256")
IMAGE = os.path.join(ROOT, "docs", "images", "han-unification.png")
SAMPLE = "直骨誤今化海"
LOCALES = ["ja", "zh-Hans", "zh-Hant", "ko"]
# Which characters each locale's font draws differently from Japanese
# (see tools/build_fonts.py). Korean shares 直, 骨 and 今 with Japanese.
DIFFERS = {"zh-Hans": "直骨誤今化海", "zh-Hant": "直骨誤今化海", "ko": "誤化海"}
LEFT, CELL = 16, 24  # the screen's margin, and the 24px heading size
BACKGROUND = (0xF7, 0xF7, 0xF5)


def read_ppm(path):
    with open(path, "rb") as f:
        data = f.read()
    parts = data.split(maxsplit=4)
    assert parts[0] == b"P6" and parts[3] == b"255", "expected a binary PPM"
    width, height = int(parts[1]), int(parts[2])
    pixels = parts[4]
    rows = [[tuple(pixels[(y * width + x) * 3:(y * width + x) * 3 + 3]) for x in range(width)]
            for y in range(height)]
    return width, height, rows, pixels


def bands(rows):
    """Vertical extents of the horizontal strips that contain ink."""
    out, start = [], None
    for y, row in enumerate(rows):
        inked = any(p != BACKGROUND for p in row)
        if inked and start is None:
            start = y
        if not inked and start is not None:
            out.append((start, y))
            start = None
    return out


def cell(rows, band, i):
    x = LEFT + i * CELL
    return [row[x:x + CELL] for row in rows[band[0]:band[1]]]


def write_png(path, width, height, pixels):
    raw = b"".join(b"\0" + pixels[y * width * 3:(y + 1) * width * 3] for y in range(height))

    def chunk(kind, body):
        return (struct.pack(">I", len(body)) + kind + body
                + struct.pack(">I", zlib.crc32(kind + body) & 0xFFFFFFFF))

    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n")
        f.write(chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)))
        f.write(chunk(b"IDAT", zlib.compress(raw, 9)))
        f.write(chunk(b"IEND", b""))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--update", action="store_true")
    args = ap.parse_args()

    shot = os.path.join(ROOT, "tmp", "cjk.ppm")
    os.makedirs(os.path.dirname(shot), exist_ok=True)
    if os.path.exists(shot):
        os.remove(shot)
    subprocess.run([sys.executable, os.path.join(ROOT, "tools", "qemu.py"), "--model", "fake",
                    "--type", "漢字", "--wait", "4", "--screenshot", shot],
                   cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
    width, height, rows, pixels = read_ppm(shot)

    # Strips: title, then a caption and a sample line per locale.
    strips = bands(rows)
    samples = dict(zip(LOCALES, strips[2:10:2]))
    failures = []
    for lang in LOCALES[1:]:
        for i, ch in enumerate(SAMPLE):
            same = cell(rows, samples[lang], i) == cell(rows, samples["ja"], i)
            if same == (ch in DIFFERS[lang]):
                want = "its own" if ch in DIFFERS[lang] else "the Japanese"
                failures.append(f"{ch} in {lang}: expected {want} glyph")
    for lang in LOCALES:
        if cell(rows, samples[lang], 0) == [[BACKGROUND] * CELL] * len(cell(rows, samples[lang], 0)):
            failures.append(f"{lang}: nothing drawn")

    digest = hashlib.sha256(pixels).hexdigest()
    if args.update:
        os.makedirs(os.path.dirname(GOLDEN), exist_ok=True)
        with open(GOLDEN, "w") as f:
            f.write(digest + "\n")
        write_png(IMAGE, width, height, pixels)
        print(f"golden updated: {digest}")
    else:
        with open(GOLDEN) as f:
            golden = f.read().strip()
        if digest != golden:
            failures.append(f"screen differs from the golden rendering ({digest} != {golden}); "
                            f"see {shot}, and run with --update if the change is intended")

    for failure in failures:
        print("FAIL", failure)
    if failures:
        sys.exit(1)
    print(f"ok: {len(LOCALES)} locales, {len(SAMPLE)} characters each, glyphs as expected")


if __name__ == "__main__":
    main()
