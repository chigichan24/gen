#!/usr/bin/env python3
"""Make smaller copies of the kernel's fonts (kernel/fonts/*.ttf) for the web.

The kernel embeds about 15 MiB of Noto Sans CJK. The page loads the fonts
as separate files instead, cut down to the characters in common use: ASCII
and Latin-1, punctuation and symbols, kana, JIS X 0208 (Japanese), GB 2312
(Simplified Chinese), Big5 level 1 (Traditional Chinese) and KS X 1001
(Korean, with its Hangul). Glyph shapes are untouched, so each language
still gets its own forms of unified Han characters. Each face keeps only its
own language's set; the kernel's fallback between faces covers the rest.

Usage: pip install fonttools && site/tools/subset_fonts.py
"""

import os

from fontTools import subset
from fontTools.ttLib import TTFont

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
SRC = os.path.join(ROOT, "kernel", "fonts")
OUT = os.path.join(ROOT, "site", "web", "demo", "fonts")


def codec_chars(codec, lead, trail):
    out = set()
    for a in lead:
        for b in trail:
            try:
                out.update(ord(c) for c in bytes([a, b]).decode(codec))
            except UnicodeDecodeError:
                pass
    return out


def wanted(lang):
    """Each face keeps its own language's common set; lookups fall back
    across faces as in the kernel."""
    keep = set(range(0x20, 0x7F)) | set(range(0xA0, 0x180))
    keep |= set(range(0x2000, 0x2070)) | set(range(0x2190, 0x2200)) | set(range(0x2460, 0x2500))
    keep |= set(range(0x3000, 0x3100)) | set(range(0xFF00, 0xFFF0))
    if lang == "ja":
        keep |= codec_chars("euc_jp", range(0xA1, 0xFF), range(0xA1, 0xFF))  # JIS X 0208
    elif lang == "zh-Hans":
        keep |= codec_chars("gb2312", range(0xA1, 0xF8), range(0xA1, 0xFF))  # GB 2312
    elif lang == "zh-Hant":
        keep |= codec_chars("big5", range(0xA4, 0xC7), list(range(0x40, 0x7F)) + list(range(0xA1, 0xFF)))  # Big5 level 1
    else:
        keep |= codec_chars("euc_kr", range(0xA1, 0xFF), range(0xA1, 0xFF))  # KS X 1001
    return keep


def main():
    os.makedirs(OUT, exist_ok=True)
    for lang in ("ja", "zh-Hans", "zh-Hant", "ko"):
        src = os.path.join(SRC, lang + ".ttf")
        font = TTFont(src, recalcTimestamp=False)  # reproducible output
        unicodes = sorted(wanted(lang) & set(font.getBestCmap()))
        options = subset.Options()
        options.hinting = False
        options.layout_features = []
        options.notdef_outline = True
        options.name_IDs = ["*"]
        subsetter = subset.Subsetter(options)
        subsetter.populate(unicodes=unicodes)
        subsetter.subset(font)
        dest = os.path.join(OUT, lang + ".ttf")
        font.save(dest)
        print(f"{dest}: {len(unicodes)} code points, {os.path.getsize(dest) // 1024} KiB")


if __name__ == "__main__":
    main()
