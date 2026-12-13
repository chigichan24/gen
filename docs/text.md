# Text and CJK

gen is built by a Japanese speaker, and Chinese, Japanese and Korean (CJK)
are first-class scripts, not an afterthought. Every layer passes text as
UTF-8, and the renderer draws all four CJK locales with the glyphs their
readers expect.

![The same characters drawn as ja, zh-Hans, zh-Hant and ko](images/han-unification.png)

## Han unification and per-locale glyphs

Unicode gives one code point to characters that Japan, mainland China,
Taiwan/Hong Kong and Korea write slightly differently. 直, 骨, 誤 and 今 are
the same code points in all four, but a Japanese reader expects the Japanese
form and a Chinese reader the Chinese one. Drawing Chinese text with Japanese
glyphs (or the reverse) is the classic CJK rendering bug, so the language of
every run of text decides its glyphs.

The language comes from A2UI's extension mechanism, which renderers that do
not know it must ignore:

```json
{"version": "1.0", "createSurface": {
  "surfaceId": "main",
  "metadata": {"extensions": {"gen_locale": "zh-Hans"}},
  "components": [
    {"id": "root", "component": "Column", "children": ["a", "b"]},
    {"id": "a", "component": "Text", "text": "直骨误"},
    {"id": "b", "component": "Text", "text": "直骨誤",
     "@metadata": {"extensions": {"gen_locale": "ja"}}}
  ]}}
```

- `createSurface.metadata.extensions.gen_locale` sets the surface's language.
- A component's `@metadata.extensions.gen_locale` overrides it for that
  component and its children.
- The value is a BCP 47 tag. `ja`, `zh-Hans`, `zh-Hant` and `ko` are
  recognized; `zh-TW`, `zh-HK`, `zh-MO` and `yue` mean Traditional, other `zh`
  tags Simplified. Anything else uses the default.
- With no tag, text is Japanese. The Generator's prompt tells the model to
  tag Chinese and Korean screens.

## Fonts

The kernel embeds Noto Sans CJK Regular (SIL Open Font License 1.1, see
`kernel/fonts/OFL.txt`) and rasterizes outlines itself (`kernel/src/font.rs`,
with `ttf-parser` and `ab_glyph_rasterizer`), anti-aliased, at any pixel
size. Glyphs are rasterized on first use and cached.

`tools/build_fonts.py` builds the four faces from pinned Google Fonts
downloads. `ja.ttf` is complete (Latin, kana, kanji, symbols). The `zh-Hans`,
`zh-Hant` and `ko` faces hold only glyphs that differ from `ja.ttf`, plus the
characters of GB 2312, Big5 and KS X 1001 (and all Hangul) that `ja.ttf`
lacks. A character is looked up in its language's face first and then falls
back to the others, so the four faces cost about 15 MiB instead of 29 MiB.
This is the largest part of the kernel image; the trade is deliberate.

## Line breaking

Latin text breaks at spaces. Between CJK characters a line may break
anywhere, except that closing brackets, `、。`, small kana and `ー` never start
a line and opening brackets never end one (a simplified JIS X 4051 kinsoku).
Korean breaks only at spaces, as Korean text usually does.

## Checking it

`tools/cjk_check.py` boots the kernel with the fake model, opens the screen
above (type `漢字`), and checks character by character that each locale got
its own glyph where its font has one and the Japanese glyph where it does
not. It then compares the whole screen, including the wrapped paragraphs,
with a golden checksum (`tools/golden/han-unification.sha256`).
`--update` accepts a new rendering and refreshes the image above.

## Not yet

- **Input methods.** Text typed on the serial console is UTF-8, so a host
  IME works today, but there is no on-device IME (kana-kanji conversion,
  pinyin, Hangul composition). It is the next step for CJK input.
- Vertical text, ruby (furigana), proportional CJK punctuation spacing, and
  bold weights.
- Locales beyond CJK use the same fonts; scripts Noto Sans CJK does not cover
  (Arabic, Devanagari, Thai, ...) draw as missing-glyph boxes.
