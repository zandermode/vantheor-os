# Third-party notices · 第三方声明

## Vantheor CJK Bitmap

The bitmap glyph table at `kernel/src/gfx/cjk.rs` is a rasterized subset of Noto Serif SC. The bitmap table is distributed under the SIL Open Font License 1.1. The original scalable font is a regeneration input. [License and copyright](licenses/OFL-1.1-Vantheor-CJK-Bitmap.txt) · [Noto Serif SC upstream](https://github.com/notofonts/noto-cjk/tree/main/Serif)

位于 `kernel/src/gfx/cjk.rs` 的 Vantheor CJK Bitmap 是 Noto Serif SC 的点阵子集，按 SIL 开放字体许可证 1.1 分发。重新生成点阵时需要原始矢量字体。

Run `python tools/gen_cjk.py path/to/NotoSerifSC.ttf` with Pillow and fontTools. The preview bitmap used Noto Serif SC version 2.002 with SHA-256 `edce23f3e008ec9dbe0f44ec28fffe3d00c83ab0cb0f8097522465de8aa802eb`.

## Pinyin pronunciation data · 拼音数据

The table in `kernel/src/gfx/pinyin.rs` was generated with `pypinyin` 0.55.0. The original tool and pinyin data are distributed under the MIT License. [pypinyin license](licenses/MIT-pypinyin.txt) · [pinyin-data license](licenses/MIT-pinyin-data.txt)

生成 CJK 点阵后，可安装 `pypinyin==0.55.0`，再运行 `python tools/gen_pinyin.py` 重新生成拼音表。

## Classic ASCII glyphs · 经典 ASCII 字形

The 5×7 glyph table in `kernel/src/gfx/font.rs` shares bitmap patterns with the classic glyphs distributed in the Adafruit GFX Library. The classic glyphs are covered by the upstream BSD notice. [BSD license](licenses/BSD-2-Clause-Adafruit-GFX.txt) · [Classic font source](https://github.com/adafruit/Adafruit-GFX-Library/blob/1.11.9/glcdfont.c)

位于 `kernel/src/gfx/font.rs` 的 5×7 字形表含有与 Adafruit GFX Library 经典字库相同的点阵。经典字形适用上游 BSD 许可证。

## Mozilla root certificate data · Mozilla 根证书数据

The public trust anchors in `crates/x509/src/roots.rs` were generated from the Mozilla CA bundle shipped with certifi 2026.11.20. The generated trust-anchor data is available under MPL-2.0. The CA bundle SHA-256 is `bb92c6ac31c92f4f553bffd6bf093db02c858c23e111b0b4df9bafa3fdbe00d1`. [MPL-2.0 license](licenses/MPL-2.0.txt) · [Upstream notice](licenses/MPL-2.0-certifi.txt) · [certifi source](https://github.com/certifi/python-certifi/tree/2026.11.20) · [Mozilla source](https://searchfox.org/mozilla-central/source/security/nss/lib/ckfw/builtins/certdata.txt)

`crates/x509/src/roots.rs` 从 certifi 2026.11.20 所附 Mozilla CA 数据生成，适用 MPL-2.0。使用该版本的 certifi 和 cryptography 运行 `python tools/gen_roots.py` 可重新生成根证书数据。

## Runtime of the Linux compatibility example · Linux 兼容性示例的运行时

The bundled external Linux example links the Rust standard library and musl libc. [Rust standard-library notices](licenses/Rust-COPYRIGHT-library.html) · [Rust MIT license](licenses/MIT-Rust.txt) · [musl notices](licenses/MIT-musl.txt)

随镜像分发的 Linux 兼容性示例链接了 Rust 标准库与 musl libc，其许可及版权声明见上方链接。
