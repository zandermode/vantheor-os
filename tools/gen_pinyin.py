"""Generates the pinyin index the VANTHEOR input method searches.

The kernel draws Chinese from the checked-in bitmap table `kernel/src/gfx/cjk.rs`
and has no notion of how a character is pronounced. This script reads every
`codepoint: 0x....` out of that table, asks `pypinyin` for the toneless reading of
each character and writes `kernel/src/gfx/pinyin.rs`.

Only the first (most common) reading is kept, lowercased, and only syllables made
of pure ASCII letters survive: punctuation, symbols and readings carrying digits
or non-ASCII letters are dropped rather than guessed at.

Run it after regenerating the glyph table:

    python tools/gen_pinyin.py

The output is sorted by `(syllable, codepoint)` and contains no timestamps, so
re-running on an unchanged glyph table reproduces the file byte for byte.
"""

import re
import sys
from pathlib import Path

from pypinyin import lazy_pinyin

ROOT = Path(__file__).resolve().parent.parent
GLYPHS = ROOT / "kernel" / "src" / "gfx" / "cjk.rs"
OUTPUT = ROOT / "kernel" / "src" / "gfx" / "pinyin.rs"

CODEPOINT = re.compile(r"codepoint:\s*0x([0-9A-Fa-f]{2,6})")
SYLLABLE = re.compile(r"[a-z]+\Z")

HEADER = """\
//! Generated pinyin index for the input method.
//!
//! Produced by `tools/gen_pinyin.py` from the codepoints in `kernel/src/gfx/cjk.rs`
//! and the build host's `pypinyin` package. Every drawn character that has a
//! toneless reading of one purely ASCII syllable appears exactly once, sorted by
//! `(syllable, codepoint)`, so a prefix is a contiguous run and the composer can
//! walk it in table order. Characters without such a reading (punctuation,
//! symbols, unreadable glyphs) are absent; the input method simply offers fewer
//! candidates for them.
//!
//! Do not edit by hand: re-run the script instead.

/// Every covered character as `(syllable, codepoint)`, ordered by syllable then
/// codepoint. The input method takes a table of exactly this shape, so the
/// generated data is passed straight through.
pub static ENTRIES: [(&str, u32); {count}] = [
"""

FOOTER = """\
];

/// Number of characters the index covers.
pub const COVERED: usize = {count};
"""


def codepoints(path):
    """Every distinct codepoint named in the glyph table, in source order."""
    text = path.read_text(encoding="utf-8")
    seen = []
    distinct = set()
    for match in CODEPOINT.finditer(text):
        value = int(match.group(1), 16)
        if value not in distinct:
            distinct.add(value)
            seen.append(value)
    return seen


def syllable(character):
    """The toneless reading of `character`, or None when it has no plain one."""
    reading = lazy_pinyin(character)
    if len(reading) != 1:
        return None
    value = reading[0].lower()
    if not SYLLABLE.match(value):
        return None
    return value


def entries(values):
    """`(syllable, codepoint)` pairs, each codepoint at most once."""
    pairs = []
    for value in values:
        reading = syllable(chr(value))
        if reading is not None:
            pairs.append((reading, value))
    pairs.sort()
    return pairs


def render(pairs):
    """The whole generated file."""
    lines = [HEADER.format(count=len(pairs))]
    for reading, value in pairs:
        lines.append('    ("{0}", 0x{1:04X}),\n'.format(reading, value))
    lines.append(FOOTER.format(count=len(pairs)))
    return "".join(lines)


def main():
    values = codepoints(GLYPHS)
    if not values:
        print("gen_pinyin: no codepoints found in {0}".format(GLYPHS), file=sys.stderr)
        return 1
    pairs = entries(values)
    text = render(pairs)
    # `newline=""` keeps the LF line endings the header asks for on every host.
    with OUTPUT.open("w", encoding="utf-8", newline="") as handle:
        handle.write(text)
    missing = sorted(set(values) - {value for _, value in pairs})
    print(
        "pinyin: entries={0} glyphs={1} without-reading={2} -> {3}".format(
            len(pairs), len(values), len(missing), OUTPUT
        )
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
