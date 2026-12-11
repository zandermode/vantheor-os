"""Render the Vantheor CJK Bitmap table from an OFL font using Pillow."""

import argparse
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont
from fontTools.ttLib import TTFont


ROOT = Path(__file__).resolve().parent.parent
DESTINATION = ROOT / "kernel" / "src" / "gfx" / "cjk.rs"
WIDTH = HEIGHT = 14

HEADER = """\
//! Generated Vantheor CJK Bitmap glyph table for the desktop compositor.
//!
//! Rasterized from Noto Serif SC at 14 px with tools/gen_cjk.py.
//! SPDX-License-Identifier: OFL-1.1
//! See licenses/OFL-1.1-Vantheor-CJK-Bitmap.txt.
//!
//! Each glyph is one bit per pixel: bit n of row r is column n.

/// Cell width in bitmap pixels.
pub const WIDTH: usize = 14;
/// Cell height in bitmap pixels.
pub const HEIGHT: usize = 14;

/// One rendered character.
pub struct Glyph {
    pub codepoint: u32,
    /// Row bitmaps, top row first.
    pub rows: [u16; HEIGHT],
}

/// Every drawn character, ordered by codepoint for binary search.
"""
FOOTER = """\
];

/// Looks up a drawn glyph; None means the table has no bitmap for it.
pub fn glyph(character: char) -> Option<&'static Glyph> {
    let codepoint = character as u32;
    GLYPHS
        .binary_search_by_key(&codepoint, |glyph| glyph.codepoint)
        .ok()
        .map(|index| &GLYPHS[index])
}

/// True when the table can draw character.
pub fn has(character: char) -> bool {
    glyph(character).is_some()
}

/// Number of characters in the table, reported by the boot self-check.
pub const COVERED: usize = GLYPHS.len();
"""


def source_codepoints() -> set[int]:
    sources = [
        *(ROOT / "kernel" / "src").rglob("*.rs"),
        *(ROOT / "kernel" / "userland" / "samples").glob("*.yao"),
        *(ROOT / "crates" / "yaoyan" / "src").rglob("*.rs"),
        *(ROOT / "crates" / "editor" / "src").rglob("*.rs"),
    ]
    return {
        ord(character)
        for source in sources
        if source != DESTINATION and source.name != "pinyin.rs"
        for character in source.read_text(encoding="utf-8")
        if ord(character) >= 0x80
    }


def rasterize(codepoint: int, font: ImageFont.FreeTypeFont) -> list[int]:
    character = chr(codepoint)
    left, top, right, bottom = font.getbbox(character)
    if right <= left or bottom <= top:
        return [0] * HEIGHT

    tile = Image.new("L", (right - left, bottom - top))
    ImageDraw.Draw(tile).text((-left, -top), character, font=font, fill=255)
    tile = tile.point(lambda pixel: 255 if pixel >= 96 else 0)
    ink = tile.getbbox()
    if ink is None:
        return [0] * HEIGHT
    tile = tile.crop(ink)
    canvas = Image.new("L", (WIDTH, HEIGHT))
    canvas.paste(tile, ((WIDTH - tile.width) // 2, HEIGHT - 1 - tile.height))
    return [
        sum(1 << x for x in range(WIDTH) if canvas.getpixel((x, y)))
        for y in range(HEIGHT)
    ]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("font", type=Path, help="Noto Serif SC OTF or TTF")
    args = parser.parse_args()
    with TTFont(args.font, lazy=True) as source_font:
        covered = source_font.getBestCmap().keys()
        codepoints = sorted(source_codepoints() & covered)
    font = ImageFont.truetype(str(args.font), size=14)
    entries = []
    for codepoint in codepoints:
        rows = ", ".join(f"0x{row:04X}" for row in rasterize(codepoint, font))
        entries.append(f"    Glyph {{ codepoint: 0x{codepoint:04X}, rows: [{rows}] }},\n")
    declaration = f"pub static GLYPHS: [Glyph; {len(entries)}] = [\n"
    DESTINATION.write_text(HEADER + declaration + "".join(entries) + FOOTER,
                           encoding="utf-8", newline="\n")
    print(f"Rendered {len(entries)} glyphs into {DESTINATION.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
