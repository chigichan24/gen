#!/usr/bin/env python3
"""Build the CJK fonts the kernel embeds (kernel/fonts/*.ttf).

gen draws every script with Noto Sans CJK (SIL Open Font License 1.1, see
kernel/fonts/OFL.txt). Han unification puts Japanese, Simplified Chinese,
Traditional Chinese and Korean forms of a character on one code point, so the
right glyph depends on the text's language (直, 骨 and 誤 differ between
Japanese and Chinese, for example). Each language gets its own face:

  ja.ttf       Noto Sans JP: Latin, kana, kanji, symbols. The base face.
  zh-Hans.ttf  Noto Sans SC, only what differs from ja.ttf: code points whose
               glyph is drawn differently, plus GB 2312 characters ja.ttf lacks.
  zh-Hant.ttf  Noto Sans TC, the same way, with Big5 as the extra set.
  ko.ttf       Noto Sans KR, the same way, with all Hangul syllables and
               KS X 1001 as the extra set.

The kernel looks a character up in the face for the text's language first and
falls back to ja.ttf, then the others. Storing only the differences keeps the
four faces at about 15 MiB instead of about 29 MiB.

Sources are the static Regular instances Google Fonts serves, pinned by
SHA-256. Hinting and OpenType layout tables are dropped: the kernel rasterizes
outlines itself and does not shape text.

Usage: pip install fonttools && tools/build_fonts.py
"""

import hashlib
import os
import sys
import tempfile
import urllib.request

from fontTools import subset
from fontTools.ttLib import TTFont

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "kernel", "fonts")

SOURCES = {
    "ja": ("https://fonts.gstatic.com/s/notosansjp/v57/-F6jfjtqLzI2JPCgQBnw7HFyzSD-AsregP8VFBEj75s.ttf",
           "f037d714109f22d57ce75fd9a6b9d23439c903061fb11106c070b2dcc03f2021"),
    "zh-Hans": ("https://fonts.gstatic.com/s/notosanssc/v41/k3kCo84MPvpLmixcA63oeAL7Iqp5IZJF9bmaG9_FnYw.ttf",
                "450625c8d46ab3df97b7904ded955ec2746d17ec76740cb1e91d1ba63a0f89af"),
    "zh-Hant": ("https://fonts.gstatic.com/s/notosanstc/v40/-nFuOG829Oofr2wohFbTp9ifNAn722rq0MXz76Cy_Co.ttf",
                "619662a0583f38311e92666927e5edbfd30f2a1fbe8593685660bd11bdd46a10"),
    "ko": ("https://fonts.gstatic.com/s/notosanskr/v40/PbyxFmXiEBPT4ITbgNA5Cgms3VYcOA-vvnIzzuoyeLQ.ttf",
           "84e2b8acadd0a01af9f0de6b0a2d29117fb5b0eabd7c2f8353d9d2da0461d5fa"),
}

# Characters a face must carry even when ja.ttf lacks them.
EXTRA_CODEC = {"zh-Hans": "gb2312", "zh-Hant": "big5", "ko": "euc_kr"}


def fetch(lang, cache):
    url, digest = SOURCES[lang]
    path = os.path.join(cache, lang + ".ttf")
    if not os.path.exists(path):
        print(f"fetching {lang}: {url}")
        urllib.request.urlretrieve(url, path)
    with open(path, "rb") as f:
        got = hashlib.sha256(f.read()).hexdigest()
    if got != digest:
        sys.exit(f"{lang}: SHA-256 {got} does not match the pinned {digest}")
    return path


def outline(font, glyph_name):
    glyph = font["glyf"][glyph_name]
    advance = font["hmtx"][glyph_name][0]
    if glyph.numberOfContours == 0:
        return (advance,)
    coords, ends, _ = glyph.getCoordinates(font["glyf"])
    return (advance, tuple(coords), tuple(ends))


def wanted(lang, font, base):
    if lang == "ja":
        return set(base.getBestCmap())
    base_cmap = base.getBestCmap()
    codec = EXTRA_CODEC[lang]
    keep = set()
    for cp, name in font.getBestCmap().items():
        if cp in base_cmap:
            if outline(font, name) != outline(base, base_cmap[cp]):
                keep.add(cp)
            continue
        if lang == "ko" and 0xAC00 <= cp <= 0xD7A3:
            keep.add(cp)
            continue
        try:
            chr(cp).encode(codec)
            keep.add(cp)
        except UnicodeEncodeError:
            pass
    return keep


def write_subset(src, unicodes, dest):
    options = subset.Options()
    options.hinting = False
    options.layout_features = []
    options.name_IDs = ["*"]
    options.notdef_outline = True
    options.drop_tables += ["GSUB", "GPOS", "GDEF", "BASE", "STAT", "vhea", "vmtx", "gasp"]
    font = TTFont(src)
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=sorted(unicodes))
    subsetter.subset(font)
    font.save(dest)


def main():
    os.makedirs(OUT, exist_ok=True)
    cache = os.path.join(ROOT, "tmp", "font-sources")
    os.makedirs(cache, exist_ok=True)
    base = TTFont(fetch("ja", cache))
    for lang in SOURCES:
        src = fetch(lang, cache)
        keep = wanted(lang, TTFont(src), base)
        dest = os.path.join(OUT, lang + ".ttf")
        write_subset(src, keep, dest)
        print(f"{dest}: {len(keep)} code points, {os.path.getsize(dest)} bytes")


if __name__ == "__main__":
    main()
