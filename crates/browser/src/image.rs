//! Fixed-capacity bitmap decoding for the browser: binary PPM and a compact RLE.
//!
//! The decoder exists so a document can refer to an image that ships inside the
//! kernel image instead of on the network. Two formats are accepted:
//!
//! * `P6` PPM: ASCII magic, width, height and maxval (255 only), one whitespace
//!   byte, then `width * height * 3` bytes in RGB order.
//! * `VRL1`: the same header as little-endian `u16`s, then runs of
//!   `(count, red, green, blue)` with `count` in `1..=255` and RGB pixels.
//!
//! Everything is allocation-free and bounded by [`MAX_BITMAP_PIXELS`], and the
//! decoder writes into the caller's bitmap so the kernel can decode straight
//! into a static instead of spending its 16 KiB stack on a temporary.
//!
//! PNG, JPEG and GIF headers are recognised so the layout engine reserves the
//! real dimensions and the host painter can decode them; `decode` itself still
//! returns `None` for those formats. Not implemented, stated as the boundary:
//! `P3` ASCII PPM, 16-bit samples, interlacing and any form of scaling at
//! decode time. Callers scale when they draw, nearest-neighbour only.

/// Largest bitmap width the decoder accepts.
pub const MAX_BITMAP_WIDTH: usize = 96;
/// Largest bitmap height the decoder accepts.
pub const MAX_BITMAP_HEIGHT: usize = 96;
/// Largest pixel count one bitmap can hold.
pub const MAX_BITMAP_PIXELS: usize = MAX_BITMAP_WIDTH * MAX_BITMAP_HEIGHT;

/// Wire format a byte slice declared.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    /// Binary PPM, `P6`.
    Ppm,
    /// Vantheor run-length bitmap, `VRL1`.
    Rle,
    /// PNG: header dimensions are read, pixel decoding is done by the host.
    Png,
    /// JPEG: SOF dimensions are read, pixel decoding is done by the host.
    Jpeg,
    /// GIF: header dimensions are read, pixel decoding is done by the host.
    Gif,
}

impl Format {
    /// Stable name used in serial reports and documentation.
    pub fn name(self) -> &'static str {
        match self {
            Format::Ppm => "ppm",
            Format::Rle => "rle",
            Format::Png => "png",
            Format::Jpeg => "jpeg",
            Format::Gif => "gif",
        }
    }
}

/// One decoded image: dimensions plus packed `0x00RRGGBB` pixels.
pub struct Bitmap {
    width: u16,
    height: u16,
    pixels: [u32; MAX_BITMAP_PIXELS],
}

impl Bitmap {
    /// An empty bitmap, usable in a `const` initialiser.
    pub const fn empty() -> Self {
        Bitmap {
            width: 0,
            height: 0,
            pixels: [0; MAX_BITMAP_PIXELS],
        }
    }

    pub fn width(&self) -> u16 {
        self.width
    }

    pub fn height(&self) -> u16 {
        self.height
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Packed colour of one pixel; zero outside the bitmap.
    pub fn pixel(&self, x: u16, y: u16) -> u32 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.pixels[y as usize * self.width as usize + x as usize]
    }

    /// FNV-1a over the dimensions and every RGB triplet, for the boot log.
    pub fn checksum(&self) -> u32 {
        let mut hash: u32 = 0x811c_9dc5;
        for byte in self.width.to_le_bytes().iter().chain(self.height.to_le_bytes().iter()) {
            hash = (hash ^ *byte as u32).wrapping_mul(0x0100_0193);
        }
        let pixels = self.width as usize * self.height as usize;
        for pixel in &self.pixels[..pixels] {
            for byte in [pixel >> 16, pixel >> 8, *pixel] {
                hash = (hash ^ (byte & 0xff)).wrapping_mul(0x0100_0193);
            }
        }
        hash
    }

    /// Decodes `bytes` into `self`, returning the format that was recognised.
    ///
    /// On failure the bitmap is left empty, so a caller that decodes into a
    /// static never draws half an image.
    pub fn decode(&mut self, bytes: &[u8]) -> Option<Format> {
        self.width = 0;
        self.height = 0;
        let (width, height, format) = inspect(bytes)?;
        match format {
            Format::Ppm => self.decode_ppm(bytes, width, height)?,
            Format::Rle => self.decode_rle(bytes, width, height)?,
            // PNG/JPEG/GIF are sized here and decoded by the host painter.
            Format::Png | Format::Jpeg | Format::Gif => return None,
        }
        self.width = width;
        self.height = height;
        Some(format)
    }

    fn decode_ppm(&mut self, bytes: &[u8], width: u16, height: u16) -> Option<()> {
        let offset = ppm_header(bytes)?.3;
        let pixels = width as usize * height as usize;
        let raster = bytes.get(offset..offset + pixels * 3)?;
        for (index, rgb) in raster.chunks_exact(3).enumerate() {
            self.pixels[index] = (rgb[0] as u32) << 16 | (rgb[1] as u32) << 8 | rgb[2] as u32;
        }
        Some(())
    }

    fn decode_rle(&mut self, bytes: &[u8], width: u16, height: u16) -> Option<()> {
        let total = width as usize * height as usize;
        let mut at = 8usize;
        let mut pixel = 0usize;
        while pixel < total {
            let count = *bytes.get(at)? as usize;
            let red = *bytes.get(at + 1)? as u32;
            let green = *bytes.get(at + 2)? as u32;
            let blue = *bytes.get(at + 3)? as u32;
            at += 4;
            if count == 0 || pixel + count > total {
                return None;
            }
            let color = red << 16 | green << 8 | blue;
            self.pixels[pixel..pixel + count].fill(color);
            pixel += count;
        }
        (at == bytes.len()).then_some(())
    }
}

/// Decodes `bytes` into a new bitmap.
pub fn decode(bytes: &[u8]) -> Option<Bitmap> {
    let mut bitmap = Bitmap::empty();
    bitmap.decode(bytes).map(|_| bitmap)
}

/// Validates the header and payload shape of `bytes`, without decoding pixels.
///
/// The browser parser calls this for every `<img>` so a malformed reference is
/// skipped at parse time rather than reserved as blank space in the layout.
pub fn dimensions(bytes: &[u8]) -> Option<(u16, u16, Format)> {
    inspect(bytes)
}

fn inspect(bytes: &[u8]) -> Option<(u16, u16, Format)> {
    if bytes.starts_with(b"VRL1") {
        return inspect_rle(bytes);
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return inspect_png(bytes);
    }
    if bytes.starts_with(b"\xff\xd8") {
        return inspect_jpeg(bytes);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return inspect_gif(bytes);
    }
    let (width, height, format, offset) = ppm_header(bytes)?;
    let pixels = width as usize * height as usize;
    (bytes.len() >= offset + pixels * 3).then_some((width, height, format))
}

/// Reads width and height from a PNG `IHDR` chunk.
fn inspect_png(bytes: &[u8]) -> Option<(u16, u16, Format)> {
    if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 || width > 65535 || height > 65535 {
        return None;
    }
    Some((width as u16, height as u16, Format::Png))
}

/// Scans JPEG markers for a start-of-frame segment carrying the dimensions.
fn inspect_jpeg(bytes: &[u8]) -> Option<(u16, u16, Format)> {
    let mut at = 2usize;
    while at + 4 <= bytes.len() {
        if bytes[at] != 0xff {
            at += 1;
            continue;
        }
        let marker = bytes[at + 1];
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            at += 2;
            continue;
        }
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        let length = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]) as usize;
        if length < 2 || at + 2 + length > bytes.len() {
            return None;
        }
        let is_sof = (0xc0..=0xcf).contains(&marker)
            && marker != 0xc4
            && marker != 0xc8
            && marker != 0xcc;
        if is_sof {
            if length < 7 {
                return None;
            }
            let height = u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]);
            let width = u16::from_be_bytes([bytes[at + 7], bytes[at + 8]]);
            if width == 0 || height == 0 {
                return None;
            }
            return Some((width, height, Format::Jpeg));
        }
        at += 2 + length;
    }
    None
}

/// Reads the logical screen size from a GIF header.
fn inspect_gif(bytes: &[u8]) -> Option<(u16, u16, Format)> {
    if bytes.len() < 10 {
        return None;
    }
    let width = u16::from_le_bytes([bytes[6], bytes[7]]);
    let height = u16::from_le_bytes([bytes[8], bytes[9]]);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height, Format::Gif))
}

fn inspect_rle(bytes: &[u8]) -> Option<(u16, u16, Format)> {
    let width = u16::from_le_bytes([*bytes.get(4)?, *bytes.get(5)?]);
    let height = u16::from_le_bytes([*bytes.get(6)?, *bytes.get(7)?]);
    if width == 0 || height == 0 {
        return None;
    }
    let total = width as usize * height as usize;
    if total > MAX_BITMAP_PIXELS {
        return None;
    }
    let mut at = 8usize;
    let mut pixels = 0usize;
    while pixels < total {
        let count = *bytes.get(at)? as usize;
        bytes.get(at + 1..at + 4)?;
        at += 4;
        if count == 0 || pixels + count > total {
            return None;
        }
        pixels += count;
    }
    (at == bytes.len()).then_some((width, height, Format::Rle))
}

/// Parses a binary PPM header, returning `(width, height, format, raster)`.
fn ppm_header(bytes: &[u8]) -> Option<(u16, u16, Format, usize)> {
    let mut cursor = Cursor { bytes, at: 0 };
    if cursor.token()? != b"P6" {
        return None;
    }
    let width = numeral(cursor.token()?)?;
    let height = numeral(cursor.token()?)?;
    if width == 0 || height == 0 {
        return None;
    }
    if width > MAX_BITMAP_WIDTH as u32 || height > MAX_BITMAP_HEIGHT as u32 {
        return None;
    }
    if cursor.token()? != b"255" {
        return None;
    }
    // Exactly one whitespace byte separates the header from the raster, so the
    // first pixel is never mistaken for header whitespace.
    let separator = *bytes.get(cursor.at)?;
    if !separator.is_ascii_whitespace() {
        return None;
    }
    Some((width as u16, height as u16, Format::Ppm, cursor.at + 1))
}

fn numeral(token: &[u8]) -> Option<u32> {
    if token.is_empty() {
        return None;
    }
    let mut value = 0u32;
    for byte in token {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((byte - b'0') as u32)?;
    }
    Some(value)
}

/// Token reader for the ASCII part of the PPM header.
struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn token(&mut self) -> Option<&[u8]> {
        loop {
            match self.bytes.get(self.at) {
                Some(byte) if byte.is_ascii_whitespace() => self.at += 1,
                Some(b'#') => {
                    while let Some(byte) = self.bytes.get(self.at) {
                        self.at += 1;
                        if *byte == b'\n' {
                            break;
                        }
                    }
                }
                Some(_) => break,
                None => return None,
            }
        }
        let start = self.at;
        while let Some(byte) = self.bytes.get(self.at) {
            if byte.is_ascii_whitespace() {
                break;
            }
            self.at += 1;
        }
        (self.at > start).then(|| &self.bytes[start..self.at])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    const RED: u32 = 0x00ff_0000;
    const GREEN: u32 = 0x0000_ff00;
    const BLUE: u32 = 0x0000_00ff;

    fn ppm() -> Vec<u8> {
        let mut bytes = b"P6\n# a comment\n2 1\n255\n".to_vec();
        bytes.extend_from_slice(&[0xff, 0x00, 0x00, 0x00, 0xff, 0x00]);
        bytes
    }

    fn rle() -> Vec<u8> {
        let mut bytes = b"VRL1".to_vec();
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&[1, 0x00, 0xff, 0x00, 1, 0x00, 0x00, 0xff]);
        bytes
    }

    #[test]
    fn decodes_binary_ppm_with_comments() {
        let bitmap = decode(&ppm()).expect("PPM decodes");
        assert_eq!((bitmap.width(), bitmap.height()), (2, 1));
        assert_eq!(bitmap.pixel(0, 0), RED);
        assert_eq!(bitmap.pixel(1, 0), GREEN);
        assert_eq!(dimensions(&ppm()), Some((2, 1, Format::Ppm)));
    }

    #[test]
    fn decodes_run_length_bitmap() {
        let bitmap = decode(&rle()).expect("RLE decodes");
        assert_eq!((bitmap.width(), bitmap.height()), (2, 1));
        assert_eq!(bitmap.pixel(0, 0), GREEN);
        assert_eq!(bitmap.pixel(1, 0), BLUE);
        assert_eq!(dimensions(&rle()), Some((2, 1, Format::Rle)));
        assert_eq!(Format::Rle.name(), "rle");
    }

    #[test]
    fn rejects_truncated_payloads() {
        assert!(decode(&ppm()[..ppm().len() - 1]).is_none());
        assert!(decode(&rle()[..rle().len() - 2]).is_none());
        assert!(dimensions(&ppm()[..ppm().len() - 1]).is_none());
    }

    #[test]
    fn rejects_bad_headers_and_overruns() {
        assert!(decode(b"").is_none());
        assert!(decode(b"P3\n1 1\n255\n0 0 0\n").is_none());
        assert!(decode(b"P6\n0 1\n255\n").is_none());
        assert!(decode(b"P6\n2 1\n65535\n\0\0\0\0\0\0").is_none());
        // A run that overflows the declared size must be refused, not clipped.
        let mut overrun = b"VRL1".to_vec();
        overrun.extend_from_slice(&1u16.to_le_bytes());
        overrun.extend_from_slice(&1u16.to_le_bytes());
        overrun.extend_from_slice(&[2, 1, 2, 3]);
        assert!(decode(&overrun).is_none());
        // Trailing bytes after the last run are a malformed file too.
        let mut trailing = rle();
        trailing.push(0);
        assert!(decode(&trailing).is_none());
    }

    #[test]
    fn refuses_bitmaps_over_the_capacity() {
        let mut wide = b"P6\n97 1\n255\n".to_vec();
        wide.extend(std::iter::repeat_n(0u8, 97 * 3));
        assert!(decode(&wide).is_none());
        let mut tall = b"P6\n1 97\n255\n".to_vec();
        tall.extend(std::iter::repeat_n(0u8, 97 * 3));
        assert!(decode(&tall).is_none());
    }

    #[test]
    fn failed_decode_clears_the_bitmap() {
        let mut bitmap = decode(&ppm()).expect("PPM decodes");
        assert!(!bitmap.is_empty());
        assert!(bitmap.decode(b"nonsense").is_none());
        assert!(bitmap.is_empty());
        assert_eq!(bitmap.pixel(0, 0), 0);
    }

    #[test]
    fn sniffs_png_jpeg_and_gif_dimensions() {
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        png.extend_from_slice(&320u32.to_be_bytes());
        png.extend_from_slice(&200u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]);
        assert_eq!(dimensions(&png), Some((320, 200, Format::Png)));
        assert_eq!(Format::Png.name(), "png");
        // The host decodes PNG pixels, so the built-in decoder declines it.
        assert!(decode(&png).is_none());

        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08];
        jpeg.extend_from_slice(&240u16.to_be_bytes());
        jpeg.extend_from_slice(&480u16.to_be_bytes());
        jpeg.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        assert_eq!(dimensions(&jpeg), Some((480, 240, Format::Jpeg)));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&64u16.to_le_bytes());
        gif.extend_from_slice(&32u16.to_le_bytes());
        assert_eq!(dimensions(&gif), Some((64, 32, Format::Gif)));

        assert!(dimensions(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x00").is_none());
    }

    #[test]
    fn checksum_is_stable_and_content_sensitive() {
        let bitmap = decode(&ppm()).expect("PPM decodes");
        assert_eq!(bitmap.checksum(), decode(&ppm()).unwrap().checksum());
        assert_ne!(bitmap.checksum(), decode(&rle()).unwrap().checksum());
    }
}
