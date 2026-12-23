//! Software compositor for the VANTHEOR desktop.
//!
//! Pixels are written straight into the linear GOP scanout buffer. Every
//! primitive is clipped, and the boot path reads the buffer back afterwards to
//! prove the composition reached MMIO rather than only a scratch buffer.

mod cjk;
pub(crate) mod font;
pub mod pinyin;

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use vantheor_boot_protocol::{Framebuffer, PIXEL_BGRX};

use crate::apps;
use crate::sync::IrqLock;
use crate::wm::{
    self, DOCK_HEIGHT, DOCK_ICON_SIZE, DOCK_ICONS, Kind, PANEL_HEIGHT, TITLE_HEIGHT, Window,
};

/// Colour schemes live in `vantheor-theme`, where the host tests audit their
/// contrast without booting the kernel.
pub use vantheor_theme::Palette;
use vantheor_theme::{DARK, LIGHT};


/// True while the light scheme owns the desktop.
static LIGHT_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Palette the next frame is composed with.
pub fn palette() -> Palette {
    if LIGHT_ACTIVE.load(Ordering::Relaxed) {
        LIGHT
    } else {
        DARK
    }
}

/// Flips the desktop between the two schemes and reports whether the light
/// scheme is now active, so the caller can answer exactly what changed.
pub fn toggle_theme() -> bool {
    let light = !LIGHT_ACTIVE.load(Ordering::Relaxed);
    LIGHT_ACTIVE.store(light, Ordering::Relaxed);
    light
}

/// True when the light scheme is active, for the settings file.
pub fn theme_is_light() -> bool {
    LIGHT_ACTIVE.load(Ordering::Relaxed)
}

/// Applies a scheme read back from the settings file at boot.
pub fn set_theme(light: bool) {
    LIGHT_ACTIVE.store(light, Ordering::Relaxed);
}

/// Name of the active scheme, for terminal replies and the boot log.
pub fn theme_name() -> &'static str {
    if LIGHT_ACTIVE.load(Ordering::Relaxed) {
        "LIGHT"
    } else {
        "DARK"
    }
}

/// macOS-style traffic light colours for the title-bar controls.
const LIGHT_CLOSE: u32 = 0xff5f57;
const LIGHT_MINIMIZE: u32 = 0xfebc2e;
const LIGHT_MAXIMIZE: u32 = 0x28c840;
const LIGHT_IDLE: u32 = 0x4a4f57;

#[derive(Clone, Copy)]
struct Display {
    base: usize,
    width: usize,
    height: usize,
    stride: usize,
    bgr: bool,
}

static DISPLAY: IrqLock<Option<Display>> = IrqLock::new(None);

/// Frame accounting used to prove incremental repaints stay cheap and correct.
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_FRAME_CYCLES: AtomicU64 = AtomicU64::new(0);
static PARTIAL_FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_PARTIAL_CYCLES: AtomicU64 = AtomicU64::new(0);
static LAST_PARTIAL_PIXELS: AtomicU64 = AtomicU64::new(0);

/// Pixels the pointer sprite covers while it is on screen.
///
/// The desktop has no cursor layer and no vertical sync: re-composing the scene
/// for every motion report is what made the pointer lag behind the mouse. The
/// compositor therefore keeps the scene pixels under the sprite, so a move is
/// "restore the old rectangle, capture the new one, draw the arrow" — a few
/// hundred writes instead of walking every window.
const POINTER_WIDTH: i32 = 8;
const POINTER_HEIGHT: i32 = 13;
const POINTER_PIXELS: usize = (POINTER_WIDTH * POINTER_HEIGHT) as usize;

struct Backing {
    /// Top-left corner the saved pixels belong to, or `None` when no sprite is
    /// on screen (locked desktop, or before the first frame).
    at: Option<(i32, i32)>,
    /// Raw scanout words, restored verbatim: the packing never changes, so no
    /// re-encoding is needed.
    pixels: [u32; POINTER_PIXELS],
}

static BACKING: IrqLock<Backing> = IrqLock::new(Backing {
    at: None,
    pixels: [0; POINTER_PIXELS],
});

/// Top-left corner of the sprite's bounding box for a hot spot at `(x, y)`.
fn backing_origin(x: i32, y: i32) -> (i32, i32) {
    (x - 1, y - 1)
}

#[derive(Clone, Copy)]
pub struct FrameStats {
    pub frames: u64,
    pub last_cycles: u64,
    pub partial_frames: u64,
    pub last_partial_cycles: u64,
    pub last_partial_pixels: u64,
}

/// Reads the time-stamp counter; TSC is available on every x86_64 Vantheor
/// target and gives the boot self-test a cheap frame budget measurement.
fn tsc() -> u64 {
    // SAFETY: `_rdtsc` is unconditionally available on x86_64 and has no
    // memory-safety preconditions.
    unsafe { core::arch::x86_64::_rdtsc() }
}

pub fn stats() -> FrameStats {
    FrameStats {
        frames: FRAMES.load(Ordering::Relaxed),
        last_cycles: LAST_FRAME_CYCLES.load(Ordering::Relaxed),
        partial_frames: PARTIAL_FRAMES.load(Ordering::Relaxed),
        last_partial_cycles: LAST_PARTIAL_CYCLES.load(Ordering::Relaxed),
        last_partial_pixels: LAST_PARTIAL_PIXELS.load(Ordering::Relaxed),
    }
}

#[derive(Clone, Copy)]
struct Region {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Region {
    fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    fn intersect(&self, other: Region) -> Region {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        Region::new(x, y, (right - x).max(0), (bottom - y).max(0))
    }
}

impl Display {
    fn pack(&self, rgb: u32) -> u32 {
        let red = (rgb >> 16) & 0xff;
        let green = (rgb >> 8) & 0xff;
        let blue = rgb & 0xff;
        if self.bgr {
            (red << 16) | (green << 8) | blue
        } else {
            (blue << 16) | (green << 8) | red
        }
    }

    /// Inverse of [`Display::pack`], used when fading over existing pixels.
    fn unpack(&self, packed: u32) -> u32 {
        let high = (packed >> 16) & 0xff;
        let middle = (packed >> 8) & 0xff;
        let low = packed & 0xff;
        if self.bgr {
            (high << 16) | (middle << 8) | low
        } else {
            (low << 16) | (middle << 8) | high
        }
    }

    fn write(&self, x: i32, y: i32, rgb: u32) {
        self.write_packed(x, y, self.pack(rgb));
    }

    /// Writes a word that is already in the scanout's own packing, which is what
    /// the cursor backing restores verbatim.
    fn write_packed(&self, x: i32, y: i32, packed: u32) {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return;
        }
        let offset = y as usize * self.stride + x as usize;
        // SAFETY: The framebuffer span was mapped uncached by `memory::init`, and
        // the bounds check keeps the write inside the visible scan lines.
        unsafe {
            core::ptr::write_volatile((self.base as *mut u32).add(offset), packed);
        }
    }

    fn read(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return 0;
        }
        let offset = y as usize * self.stride + x as usize;
        // SAFETY: Same mapped span and bounds as `write`.
        unsafe { core::ptr::read_volatile((self.base as *const u32).add(offset)) }
    }

    /// Writes one pre-packed row span with a single bounds check per span
    /// instead of one per pixel, which is the hot path while scrolling.
    fn fill_span(&self, x: i32, row: i32, width: i32, packed: u32) {
        if width <= 0 || x < 0 || row < 0 || row as usize >= self.height {
            return;
        }
        let start = x as usize;
        let end = (start + width as usize).min(self.width);
        if start >= end {
            return;
        }
        let base = (self.base as *mut u32).wrapping_add(row as usize * self.stride + start);
        // SAFETY: `row` is inside the mapped scanout and `end` is clipped to the
        // visible width, so every write stays in the framebuffer span.
        unsafe {
            for offset in 0..(end - start) {
                core::ptr::write_volatile(base.add(offset), packed);
            }
        }
    }
}

struct Canvas<'a> {
    display: &'a Display,
    clip: Region,
}

impl Canvas<'_> {
    fn pixel(&self, x: i32, y: i32, color: u32) {
        if self.clip.contains(x, y) {
            self.display.write(x, y, color);
        }
    }

    /// Alpha-blends one pixel over the scene already in the scanout. `alpha`
    /// runs from 0 (transparent) to 1024 (opaque).
    fn blend(&self, x: i32, y: i32, color: u32, alpha: i32) {
        if alpha <= 0 || !self.clip.contains(x, y) {
            return;
        }
        if alpha >= 1024 {
            self.display.write(x, y, color);
            return;
        }
        let under = self.display.unpack(self.display.read(x, y));
        self.display
            .write(x, y, mix(under, color, alpha as u32, 1024));
    }

    fn fill_alpha(&self, x: i32, y: i32, width: i32, height: i32, color: u32, alpha: i32) {
        if alpha <= 0 || width <= 0 || height <= 0 {
            return;
        }
        if alpha >= 1024 {
            self.fill(x, y, width, height, color);
            return;
        }
        let area = Region::new(x, y, width, height).intersect(self.clip);
        for row in area.y..area.y + area.height {
            for column in area.x..area.x + area.width {
                self.blend(column, row, color, alpha);
            }
        }
    }

    fn fill(&self, x: i32, y: i32, width: i32, height: i32, color: u32) {
        if width <= 0 || height <= 0 {
            return;
        }
        let area = Region::new(x, y, width, height).intersect(self.clip);
        if area.width <= 0 || area.height <= 0 {
            return;
        }
        let packed = self.display.pack(color);
        for row in area.y..area.y + area.height {
            self.display.fill_span(area.x, row, area.width, packed);
        }
    }

    fn gradient(&self, x: i32, y: i32, width: i32, height: i32, top: u32, bottom: u32) {
        if height <= 0 {
            return;
        }
        for step in 0..height {
            let color = lerp_color(top, bottom, step as u32, (height - 1).max(1) as u32);
            self.fill(x, y + step, width, 1, color);
        }
    }

    /// Draws a decoded bitmap at `width`x`height` with nearest-neighbour
    /// sampling, clipped to the canvas.
    ///
    /// The common case is one source pixel per screen pixel, because the
    /// browser only shrinks an image to fit the page column. No filtering is
    /// implemented, which keeps the output exactly what the decoder produced.
    fn bitmap(
        &self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        bitmap: &vantheor_browser::image::Bitmap,
    ) {
        if width <= 0 || height <= 0 || bitmap.is_empty() {
            return;
        }
        let area = Region::new(x, y, width, height).intersect(self.clip);
        if area.width <= 0 || area.height <= 0 {
            return;
        }
        let source_width = bitmap.width() as i32;
        let source_height = bitmap.height() as i32;
        for row in area.y..area.y + area.height {
            let source_y = ((row - y) * source_height / height).clamp(0, source_height - 1) as u16;
            for column in area.x..area.x + area.width {
                let source_x =
                    ((column - x) * source_width / width).clamp(0, source_width - 1) as u16;
                self.display
                    .write(column, row, self.display.pack(bitmap.pixel(source_x, source_y)));
            }
        }
    }

    fn border(&self, area: Region, color: u32) {
        self.fill(area.x, area.y, area.width, 1, color);
        self.fill(area.x, area.y + area.height - 1, area.width, 1, color);
        self.fill(area.x, area.y, 1, area.height, color);
        self.fill(area.x + area.width - 1, area.y, 1, area.height, color);
    }

    fn border_alpha(&self, area: Region, color: u32, alpha: i32) {
        self.fill_alpha(area.x, area.y, area.width, 1, color, alpha);
        self.fill_alpha(area.x, area.y + area.height - 1, area.width, 1, color, alpha);
        self.fill_alpha(area.x, area.y, 1, area.height, color, alpha);
        self.fill_alpha(area.x + area.width - 1, area.y, 1, area.height, color, alpha);
    }

    /// Filled circle used by the macOS-style title-bar controls.
    fn disc(&self, cx: i32, cy: i32, radius: i32, color: u32) {
        if radius <= 0 {
            return;
        }
        let r2 = radius * radius;
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if dx * dx + dy * dy <= r2 {
                    self.pixel(cx + dx, cy + dy, color);
                }
            }
        }
    }

    fn disc_alpha(&self, cx: i32, cy: i32, radius: i32, color: u32, alpha: i32) {
        if radius <= 0 || alpha <= 0 {
            return;
        }
        let r2 = radius * radius;
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if dx * dx + dy * dy <= r2 {
                    self.blend(cx + dx, cy + dy, color, alpha);
                }
            }
        }
    }

    /// Draws a run with the inline emphasis bits the browser layout carries.
    ///
    /// Bold is a second strike one pixel to the right, which thickens the 5x7
    /// bitmap without a second face; italic shears the lower rows by one pixel.
    /// Both apply to ASCII glyphs only: the CJK table is drawn as it is, which
    /// the documentation states instead of implying a slanted face exists.
    fn text_emphasis(&self, x: i32, y: i32, text: &str, scale: i32, color: u32, emphasis: u8) {
        self.text_emphasis_alpha(x, y, text, scale, color, emphasis, 1024);
    }

    fn text_emphasis_alpha(
        &self,
        x: i32,
        y: i32,
        text: &str,
        scale: i32,
        color: u32,
        emphasis: u8,
        alpha: i32,
    ) {
        let bold = emphasis & vantheor_browser::EMPHASIS_BOLD != 0;
        let italic = emphasis & vantheor_browser::EMPHASIS_ITALIC != 0;
        if !bold && !italic {
            self.text_alpha(x, y, text, scale, color, alpha);
            return;
        }
        let mut cursor = x;
        for character in text.chars() {
            cursor +=
                self.glyph_emphasis(cursor, y, character, scale, color, bold, italic, alpha);
        }
    }

    fn glyph_emphasis(
        &self,
        x: i32,
        y: i32,
        character: char,
        scale: i32,
        color: u32,
        bold: bool,
        italic: bool,
        alpha: i32,
    ) -> i32 {
        if !character.is_ascii() {
            return self.glyph_alpha(x, y, character, scale, color, alpha);
        }
        let bitmap = font::glyph(character as u8);
        let lower = font::GLYPH_HEIGHT / 2;
        for (column, bits) in bitmap.iter().enumerate() {
            for row in 0..font::GLYPH_HEIGHT {
                if bits & (1 << row) == 0 {
                    continue;
                }
                let shear = if italic && row >= lower { 1 } else { 0 };
                let px = x + (column as i32 + shear) * scale;
                let py = y + row as i32 * scale;
                self.fill_alpha(px, py, scale, scale, color, alpha);
                if bold {
                    self.fill_alpha(px + 1, py, scale, scale, color, alpha);
                }
            }
        }
        font::ADVANCE as i32 * scale
    }

    /// Draws one character and returns its advance in pixels.
    ///
    /// ASCII uses the 5x7 bitmap at `scale`; every other character uses the
    /// generated 14-row CJK table at half that scale, so both classes share the
    /// same cap height in a 2x row. A character missing from the table is drawn
    /// as a hollow box instead of disappearing.
    fn glyph(&self, x: i32, y: i32, character: char, scale: i32, color: u32) -> i32 {
        self.glyph_alpha(x, y, character, scale, color, 1024)
    }

    fn glyph_alpha(
        &self,
        x: i32,
        y: i32,
        character: char,
        scale: i32,
        color: u32,
        alpha: i32,
    ) -> i32 {
        if alpha <= 0 {
            return advance(character, scale);
        }
        if character.is_ascii() {
            let bitmap = font::glyph(character as u8);
            for (column, bits) in bitmap.iter().enumerate() {
                for row in 0..font::GLYPH_HEIGHT {
                    if bits & (1 << row) != 0 {
                        self.fill_alpha(
                            x + column as i32 * scale,
                            y + row as i32 * scale,
                            scale,
                            scale,
                            color,
                            alpha,
                        );
                    }
                }
            }
            return font::ADVANCE as i32 * scale;
        }
        let pixel = (scale / 2).max(1);
        match cjk::glyph(character) {
            Some(glyph) => {
                for (row, bits) in glyph.rows.iter().enumerate() {
                    if *bits == 0 {
                        continue;
                    }
                    for column in 0..cjk::WIDTH {
                        if bits & (1 << column) != 0 {
                            self.fill_alpha(
                                x + column as i32 * pixel,
                                y + row as i32 * pixel,
                                pixel,
                                pixel,
                                color,
                                alpha,
                            );
                        }
                    }
                }
            }
            None => {
                let width = cjk::WIDTH as i32 * pixel;
                let height = cjk::HEIGHT as i32 * pixel;
                self.fill_alpha(x, y, width, 1, color, alpha);
                self.fill_alpha(x, y + height - 1, width, 1, color, alpha);
                self.fill_alpha(x, y, 1, height, color, alpha);
                self.fill_alpha(x + width - 1, y, 1, height, color, alpha);
            }
        }
        (cjk::WIDTH as i32 + 1) * pixel
    }

    fn text(&self, x: i32, y: i32, text: &str, scale: i32, color: u32) {
        let mut cursor = x;
        for character in text.chars() {
            cursor += self.glyph(cursor, y, character, scale, color);
        }
    }

    fn text_alpha(&self, x: i32, y: i32, text: &str, scale: i32, color: u32, alpha: i32) {
        let mut cursor = x;
        for character in text.chars() {
            cursor += self.glyph_alpha(cursor, y, character, scale, color, alpha);
        }
    }
}

fn lerp_color(from: u32, to: u32, step: u32, total: u32) -> u32 {
    let channel = |shift: u32| {
        let start = (from >> shift) & 0xff;
        let end = (to >> shift) & 0xff;
        (start * (total - step) + end * step) / total
    };
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

pub struct Summary {
    pub checksum: u64,
    pub colors: usize,
    pub lit: usize,
}

pub fn init(framebuffer: &Framebuffer) -> Result<(), &'static str> {
    if !framebuffer.valid_layout() {
        return Err("framebuffer layout rejected by the kernel");
    }
    let display = Display {
        base: framebuffer.address as usize,
        width: framebuffer.width as usize,
        height: framebuffer.height as usize,
        stride: framebuffer.stride as usize,
        bgr: framebuffer.pixel_format == PIXEL_BGRX,
    };
    *DISPLAY.lock() = Some(display);
    Ok(())
}

pub fn dimensions() -> Option<(i32, i32)> {
    DISPLAY
        .lock()
        .as_ref()
        .map(|display| (display.width as i32, display.height as i32))
}

/// Advance of one character, used to place carets and right-aligned labels
/// without drawing. It mirrors [`Canvas::glyph`] exactly.
fn advance(character: char, scale: i32) -> i32 {
    if character.is_ascii() {
        font::ADVANCE as i32 * scale
    } else {
        (cjk::WIDTH as i32 + 1) * (scale / 2).max(1)
    }
}

/// Width of `text` at `scale`, including CJK glyphs.
pub fn text_width(text: &str, scale: i32) -> i32 {
    text.chars().map(|character| advance(character, scale)).sum()
}

/// True when the compositor can draw `character`: ASCII, or a CJK glyph the
/// checked-in table contains. The boot self-check counts the misses.
pub fn supports(character: char) -> bool {
    character.is_ascii() || cjk::has(character)
}

/// Number of characters in the generated glyph table.
pub fn glyph_count() -> usize {
    cjk::COVERED
}

/// Paints wallpaper, windows by z-order, panel, dock and pointer.
pub fn render() -> Result<(), &'static str> {
    let start = tsc();
    let result = paint(None);
    if result.is_ok() {
        FRAMES.fetch_add(1, Ordering::Relaxed);
        LAST_FRAME_CYCLES.store(tsc().saturating_sub(start), Ordering::Relaxed);
    }
    result
}

/// Repaints only `area` while drawing the same scene, so a localised change
/// costs a fraction of a full frame. Damage must cover everything that moved,
/// including shadows; the boot self-test proves equality with a full render.
pub fn repaint(area: wm::Geometry) -> Result<(), &'static str> {
    if area.width <= 0 || area.height <= 0 {
        return Err("empty damage rectangle");
    }
    let start = tsc();
    let result = paint(Some(area));
    if result.is_ok() {
        PARTIAL_FRAMES.fetch_add(1, Ordering::Relaxed);
        LAST_PARTIAL_CYCLES.store(tsc().saturating_sub(start), Ordering::Relaxed);
        LAST_PARTIAL_PIXELS.store(area.width as u64 * area.height as u64, Ordering::Relaxed);
    }
    result
}

/// Repaints only the pixels the pointer sprite covers.
///
/// A motion report must not cost a frame. The sprite is erased from the saved
/// backing, redrawn at the new position, and the pixels underneath are captured
/// again, so a move is a few hundred scanout writes instead of a scene walk.
/// Returns false when the pointer did not move or the lock screen owns the
/// machine, where no cursor is drawn at all.
pub fn repaint_pointer() -> Result<bool, &'static str> {
    if crate::login::locked() {
        return Ok(false);
    }
    let current = crate::input::pointer();
    if BACKING.lock().at == Some(backing_origin(current.0, current.1)) {
        return Ok(false);
    }
    let slot = DISPLAY.lock();
    let Some(display) = slot.as_ref() else {
        return Err("framebuffer not initialised");
    };
    restore_backing(display);
    capture_backing(display, current.0, current.1);
    draw_cursor(display, current.0, current.1);
    Ok(true)
}

/// Saves the scene pixels the sprite will cover at `(x, y)`.
fn capture_backing(display: &Display, x: i32, y: i32) {
    let (origin_x, origin_y) = backing_origin(x, y);
    let mut backing = BACKING.lock();
    for row in 0..POINTER_HEIGHT {
        for column in 0..POINTER_WIDTH {
            let index = (row * POINTER_WIDTH + column) as usize;
            backing.pixels[index] = display.read(origin_x + column, origin_y + row);
        }
    }
    backing.at = Some((origin_x, origin_y));
}

/// Puts the saved pixels back so the scene shows through where the sprite was.
fn restore_backing(display: &Display) {
    let mut backing = BACKING.lock();
    let Some((origin_x, origin_y)) = backing.at.take() else {
        return;
    };
    for row in 0..POINTER_HEIGHT {
        for column in 0..POINTER_WIDTH {
            let index = (row * POINTER_WIDTH + column) as usize;
            display.write_packed(origin_x + column, origin_y + row, backing.pixels[index]);
        }
    }
}

/// Draws the arrow straight into the scanout buffer, without a canvas.
fn draw_cursor(display: &Display, x: i32, y: i32) {
    let p = palette();
    for row in 0..11 {
        let width = (row / 2 + 1).min(6);
        for column in 0..width {
            display.write(x + column, y + row, p.text);
        }
    }
    for column in 1..5 {
        display.write(x + column, y + 1, p.window_bg);
    }
    display.write(x, y, p.text);
}

fn paint(damage: Option<wm::Geometry>) -> Result<(), &'static str> {
    let slot = DISPLAY.lock();
    let Some(display) = slot.as_ref() else {
        return Err("framebuffer not initialised");
    };
    // Uncover the sprite before composing: a damage repaint must not paste over
    // stale sprite pixels, and the saved backing has to stay a copy of the scene
    // rather than a copy of the scene plus an arrow.
    restore_backing(display);
    paint_scene(display, damage)?;
    if crate::login::locked() {
        // The overlay paints over the old sprite and draws none of its own.
        return Ok(());
    }
    let (x, y) = crate::input::pointer();
    capture_backing(display, x, y);
    draw_cursor(display, x, y);
    Ok(())
}

fn paint_scene(display: &Display, damage: Option<wm::Geometry>) -> Result<(), &'static str> {
    let screen = Region::new(0, 0, display.width as i32, display.height as i32);
    let clip = match damage {
        Some(area) => Region::new(area.x, area.y, area.width, area.height).intersect(screen),
        None => screen,
    };
    if clip.width <= 0 || clip.height <= 0 {
        return Ok(());
    }
    let canvas = Canvas { display, clip };
    let p = palette();

    canvas.gradient(
        0,
        0,
        screen.width,
        screen.height,
        p.wallpaper_top,
        p.wallpaper_bottom,
    );
    // Horizon band with the accent colour to give the wallpaper structure.
    let horizon = screen.height * 58 / 100;
    canvas.gradient(
        0,
        horizon,
        screen.width,
        screen.height / 4,
        mix(p.wallpaper_bottom, p.accent_soft, 1, 3),
        p.wallpaper_bottom,
    );
    let accent = apps::accent();
    // While the lock screen owns the machine, the desktop is replaced rather
    // than drawn under an overlay: no window content is visible or clickable.
    if crate::login::locked() {
        draw_lock(&canvas, screen, p, accent);
        return Ok(());
    }
    draw_brand(&canvas, screen, accent);

    let (order, count) = wm::z_order();
    let windows = wm::windows();
    for id in &order[..count] {
        if let Some(window) = windows.iter().flatten().find(|window| window.id == *id) {
            // Closed or minimised applications keep their state but stay off
            // screen until the dock revives them.
            if wm::is_visible(window.id) {
                draw_window(&canvas, window, accent);
            }
        }
    }

    draw_panel(&canvas, screen, accent);
    draw_dock(&canvas, screen, accent);
    Ok(())
}

fn mix(from: u32, to: u32, step: u32, total: u32) -> u32 {
    lerp_color(from, to, step, total.max(1))
}

/// Paints the lock screen: a centred panel with the user, the masked password
/// or the entered one-time code, the last message and the key hints.
fn draw_lock(canvas: &Canvas, screen: Region, p: Palette, accent: u32) {
    canvas.fill(
        0,
        0,
        screen.width,
        screen.height,
        mix(p.terminal_bg, accent, 1, 24),
    );
    let panel_width = 460.min(screen.width - 40);
    let panel_height = 210.min(screen.height - 40);
    let x = (screen.width - panel_width) / 2;
    let y = (screen.height - panel_height) / 2;
    canvas.fill(x, y, panel_width, panel_height, p.terminal_bg);
    canvas.border(Region::new(x, y, panel_width, panel_height), accent);
    canvas.text(x + 20, y + 18, "VANTHEOR LOCKED", 3, p.text);
    canvas.text(x + 20, y + 52, "USER admin", 2, p.text_green);
    let mut mask = [0u8; 32];
    if crate::login::stage() == crate::login::STAGE_PASSWORD {
        canvas.text(x + 20, y + 88, "PASSWORD", 2, p.text_green);
        let len = crate::login::masked(&mut mask);
        let text = core::str::from_utf8(&mask[..len]).unwrap_or("");
        canvas.text(x + 140, y + 88, text, 2, p.text);
        if len > 0 {
            let caret = vantheor_browser::text_width(text, 2);
            canvas.fill(x + 141 + caret, y + 84, 1, 14, accent);
        }
    } else {
        canvas.text(x + 20, y + 88, "ONE-TIME CODE", 2, p.text_green);
        let mut digits = [0u8; 6];
        let len = crate::login::code_digits(&mut digits);
        let text = core::str::from_utf8(&digits[..len]).unwrap_or("");
        canvas.text(x + 190, y + 88, text, 2, p.text);
        let caret = vantheor_browser::text_width(text, 2);
        canvas.fill(x + 191 + caret, y + 84, 1, 14, accent);
    }
    canvas.text(x + 20, y + 126, crate::login::message(), 2, accent);
    canvas.text(
        x + 20,
        y + 164,
        "ENTER SUBMIT   BACKSPACE EDIT",
        2,
        mix(p.text, p.terminal_bg, 3, 5),
    );
}

/// Centred wordmark painted behind every window so the wallpaper reads as the
/// VANTHEOR identity rather than an empty gradient.
fn draw_brand(canvas: &Canvas, screen: Region, accent: u32) {
    let p = palette();
    let word = "VANTHEOR";
    let scale: i32 = 6;
    let width = font::text_width(word, scale as usize) as i32;
    let x = (screen.width - width) / 2;
    let y = screen.height * 20 / 100;
    canvas.text(x, y, word, scale, mix(p.wallpaper_bottom, accent, 1, 3));
    let underline_y = y + font::GLYPH_HEIGHT as i32 * scale + 10;
    canvas.gradient(x, underline_y, width, 3, accent, p.wallpaper_bottom);
    let subtitle = "SELF-HOSTED DESKTOP";
    let subtitle_width = font::text_width(subtitle, 2) as i32;
    canvas.text(
        (screen.width - subtitle_width) / 2,
        underline_y + 12,
        subtitle,
        2,
        mix(p.wallpaper_bottom, p.text, 1, 3),
    );
}

fn draw_window(canvas: &Canvas, window: &Window, accent: u32) {
    let p = palette();
    let area = Region::new(window.x, window.y, window.width, window.height);
    // Two-layer shadow: a soft ambient pass plus a tighter contact pass keeps
    // both focused and idle windows readable against the wallpaper.
    canvas.fill(
        area.x + 9,
        area.y + 11,
        area.width,
        area.height,
        mix(p.shadow, p.window_bg, 1, 3),
    );
    canvas.fill(area.x + 5, area.y + 6, area.width, area.height, p.shadow);
    let border = if window.focused {
        accent
    } else {
        p.window_border
    };
    // Focused windows get a one-pixel halo outside the frame before the body
    // paints over the centre, leaving a visible accent glow ring.
    if window.focused {
        canvas.border(
            Region::new(area.x - 2, area.y - 2, area.width + 4, area.height + 4),
            mix(p.window_bg, accent, 1, 3),
        );
    }
    canvas.fill(area.x, area.y, area.width, area.height, p.window_bg);
    canvas.border(area, border);

    let title = Region::new(area.x + 1, area.y + 1, area.width - 2, TITLE_HEIGHT);
    // Focused titles lift towards the accent; idle titles stay slate.
    let title_top = if window.focused {
        mix(p.title_bg, accent, 1, 4)
    } else {
        mix(p.title_bg, p.accent_soft, 1, 6)
    };
    canvas.gradient(
        title.x,
        title.y,
        title.width,
        title.height,
        title_top,
        p.title_bg,
    );
    canvas.fill(title.x, title.y, title.width, 1, border);
    canvas.fill(
        title.x,
        title.y + title.height - 1,
        title.width,
        1,
        mix(p.title_bg, border, 1, 3),
    );
    canvas.text(
        title.x + 66,
        title.y + 6,
        window.title.as_str(),
        2,
        if window.focused { accent } else { p.text_dim },
    );
    // macOS-style traffic lights: close, minimise, maximise from left to
    // right. Idle windows keep the dots neutral until they are focused.
    let lights = [
        (wm::Control::Close, LIGHT_CLOSE),
        (wm::Control::Minimize, LIGHT_MINIMIZE),
        (wm::Control::Maximize, LIGHT_MAXIMIZE),
    ];
    for (control, active) in lights {
        let (cx, cy) = wm::control_center(window, control);
        let color = if window.focused { active } else { LIGHT_IDLE };
        let alpha = wm::hover_alpha(wm::Hover::Control(window.id, control));
        if alpha > 0 {
            // Soft halo fades in around the control under the pointer.
            canvas.disc_alpha(
                cx,
                cy,
                wm::CONTROL_RADIUS + 2,
                mix(p.window_bg, color, 1, 3),
                alpha,
            );
        }
        let lifted = mix(color, 0xffffff, 1, 5);
        let dot = mix(color, lifted, alpha as u32, 1024);
        canvas.disc(cx, cy, wm::CONTROL_RADIUS, dot);
        if window.focused || alpha > 0 {
            // Specular highlight so the dots read as glossy controls.
            canvas.pixel(cx - 2, cy - 2, mix(dot, 0xffffff, 1, 2));
        }
        if alpha > 0 {
            // Glyphs fade in to spell out what each light does.
            let ink = mix(color, 0x000000, 1, 2);
            let mark = |x: i32, y: i32| canvas.blend(x, y, ink, alpha);
            match control {
                wm::Control::Close => {
                    for step in -2..=2 {
                        mark(cx + step, cy + step);
                        mark(cx + step, cy - step);
                    }
                }
                wm::Control::Minimize => {
                    for step in -2..=2 {
                        mark(cx + step, cy);
                    }
                }
                wm::Control::Maximize => {
                    for step in -2..=2 {
                        mark(cx + step, cy);
                        mark(cx, cy + step);
                    }
                }
            }
        }
    }
    if window.focused {
        canvas.fill(area.x + 1, area.y + 1, area.width - 2, 2, accent);
    }

    let body = Region::new(
        area.x + 1,
        area.y + TITLE_HEIGHT + 1,
        area.width - 2,
        area.height - TITLE_HEIGHT - 2,
    );
    // Window content is clipped to the body. A resized window keeps more rows in
    // its buffer than fit, and drawing them unclipped spilled text and
    // backgrounds past the frame — pixels no damage rectangle accounted for, so
    // they survived as ghosts when the window moved.
    let body_canvas = Canvas {
        display: canvas.display,
        clip: body.intersect(canvas.clip),
    };
    match window.kind {
        Kind::Terminal => draw_terminal(&body_canvas, body),
        Kind::Files => draw_files(&body_canvas, body, accent),
        Kind::Monitor => draw_monitor(&body_canvas, body),
        Kind::Settings => draw_settings(&body_canvas, body, accent),
        Kind::Installer => draw_installer(&body_canvas, body, accent),
        Kind::Editor => draw_editor(&body_canvas, body, accent),
        Kind::Browser => draw_browser(&body_canvas, body, accent),
    }
}

fn draw_terminal(canvas: &Canvas, body: Region) {
    let p = palette();
    canvas.fill(body.x, body.y, body.width, body.height, p.terminal_bg);
    let (lines, count, input, cursor) = apps::terminal_snapshot();
    let mut y = body.y + 10;
    for (index, line) in lines[..count].iter().enumerate() {
        let color = if index == 0 { p.text_green } else { p.text };
        canvas.text(body.x + 12, y, line.as_str(), 2, color);
        y += 18;
    }
    // The live input line is drawn in two halves around a solid block cursor,
    // so the caret also shows up mid-line after Left/Home editing. The
    // compositor paints one static frame, so the cursor does not blink yet.
    let prompt = "$ ";
    canvas.text(body.x + 12, y, prompt, 2, p.text_green);
    let input_x = body.x + 12 + font::text_width(prompt, 2) as i32;
    let text = input.as_str();
    let head = text.get(..cursor).unwrap_or(text);
    let tail = text.get(cursor..).unwrap_or("");
    canvas.text(input_x, y, head, 2, p.text);
    let cursor_x = input_x + font::text_width(head, 2) as i32 + 2;
    canvas.fill(
        cursor_x,
        y,
        6,
        font::GLYPH_HEIGHT as i32 * 2,
        mix(p.text, p.text_green, 1, 3),
    );
    canvas.text(cursor_x + 9, y, tail, 2, p.text);

    // Pinyin input method: the composition and the current candidate page are
    // drawn under the input line while composition is active.
    let ime = apps::ime_snapshot();
    if ime.active {
        let bar = y + 22;
        if bar + 18 < body.y + body.height {
            canvas.fill(body.x + 6, bar - 4, body.width - 12, 24, mix(p.terminal_bg, p.text_green, 1, 8));
            canvas.text(body.x + 12, bar, "IME", 1, p.text_green);
            canvas.text(body.x + 44, bar, ime.composition.as_str(), 2, p.text);
            let mut x = body.x + 44 + font::text_width(ime.composition.as_str(), 2) as i32 + 14;
            for index in 0..ime.count {
                let mut label = [0u8; 8];
                let mut length = 0;
                label[length] = b'1' + index as u8;
                length += 1;
                label[length] = b'.';
                length += 1;
                let mut utf8 = [0u8; 4];
                let encoded = ime.candidates[index].encode_utf8(&mut utf8);
                label[length..length + encoded.len()].copy_from_slice(encoded.as_bytes());
                length += encoded.len();
                let text = core::str::from_utf8(&label[..length]).unwrap_or("?");
                canvas.text(x, bar, text, 2, p.text);
                x += font::text_width(text, 2) as i32 + 10;
            }
            if ime.pages > 1 {
                let mut page = [0u8; 8];
                let page_text = page_label(&mut page, ime.page + 1, ime.pages);
                canvas.text(x + 6, bar, page_text, 1, p.text_dim);
            }
        }
    }
}

/// Formats `page/total` into `out` without allocating.
fn page_label(out: &mut [u8; 8], page: usize, pages: usize) -> &str {
    let mut length = 0;
    out[length] = b'0' + (page.min(9)) as u8;
    length += 1;
    out[length] = b'/';
    length += 1;
    out[length] = b'0' + (pages.min(9)) as u8;
    length += 1;
    core::str::from_utf8(&out[..length]).unwrap_or("?")
}

fn draw_files(canvas: &Canvas, body: Region, accent: u32) {
    let p = palette();
    let view = apps::files_snapshot();
    let sidebar_width = 116.min(body.width / 3);
    canvas.fill(body.x, body.y, sidebar_width, body.height, p.sidebar);
    canvas.text(body.x + 10, body.y + 12, "PLACES", 1, p.text_dim);
    for (index, label) in ["ROOT", "HOME", "TMP"].iter().enumerate() {
        canvas.text(
            body.x + 10,
            body.y + 30 + index as i32 * 14,
            label,
            2,
            if index == 0 { accent } else { p.text },
        );
    }
    let list_x = body.x + sidebar_width + 12;
    canvas.text(list_x, body.y + 12, "/", 2, p.text_dim);
    for (index, entry) in view.entries[..view.count].iter().enumerate() {
        let row = body.y + 36 + index as i32 * 26;
        if index == view.selected {
            canvas.fill(
                list_x - 6,
                row - 5,
                (body.x + body.width - 8) - (list_x - 6),
                22,
                mix(p.sidebar, accent, 1, 4),
            );
        }
        let icon = if entry.is_dir { 0xd9a441 } else { 0x58a6ff };
        canvas.fill(list_x, row, 14, 14, icon);
        if entry.is_dir {
            canvas.fill(list_x + 2, row + 3, 10, 8, p.window_bg);
        }
        let name = core::str::from_utf8(&entry.name[..entry.name_len]).unwrap_or("?");
        canvas.text(
            list_x + 24,
            row + 4,
            name,
            2,
            if entry.is_dir { p.text } else { p.text_dim },
        );
    }
    if view.opened {
        let preview_y = body.y + 36 + view.count as i32 * 26 + 10;
        canvas.text(list_x, preview_y, view.preview.as_str(), 1, p.text_green);
    }
}

fn draw_monitor(canvas: &Canvas, body: Region) {
    let p = palette();
    canvas.fill(body.x, body.y, body.width, body.height, p.pane_bg);
    let (lines, count) = apps::monitor_snapshot();
    let mut y = body.y + 14;
    for (index, line) in lines[..count].iter().enumerate() {
        canvas.text(
            body.x + 14,
            y,
            line.as_str(),
            2,
            if index == 0 { p.text_green } else { p.text },
        );
        y += 24;
    }
}

fn draw_settings(canvas: &Canvas, body: Region, accent: u32) {
    let p = palette();
    canvas.fill(body.x, body.y, body.width, body.height, p.pane_bg);
    let view = apps::settings_snapshot();
    let mut y = body.y + 14;
    for (index, line) in view.lines[..view.count].iter().enumerate() {
        canvas.text(
            body.x + 14,
            y,
            line.as_str(),
            2,
            if index == 0 { accent } else { p.text },
        );
        y += 22;
    }
    let mut swatch_x = body.x + 16;
    let swatch_y = body.y + 14 + view.count as i32 * 22 + 16;
    for (index, color) in apps::ACCENTS.iter().enumerate() {
        canvas.fill(swatch_x, swatch_y, 24, 24, *color);
        if index == view.index {
            canvas.border(Region::new(swatch_x - 2, swatch_y - 2, 28, 28), p.text);
        }
        swatch_x += 34;
    }
}

fn draw_installer(canvas: &Canvas, body: Region, accent: u32) {
    let p = palette();
    canvas.fill(body.x, body.y, body.width, body.height, p.pane_bg);
    let view = apps::installer_snapshot();
    canvas.text(body.x + 14, body.y + 14, "VANTHEOR STORE LITE", 2, accent);
    canvas.text(body.x + 14, body.y + 42, "PACKAGE HELLO.NAP", 2, p.text);
    canvas.text(
        body.x + 14,
        body.y + 70,
        view.status.as_str(),
        2,
        p.text_green,
    );
    if view.installed > 0 {
        canvas.text(body.x + 14, body.y + 98, "CHECKSUM VERIFIED", 2, p.text);
    }
}

// PyCharm-like syntax roles live in `Palette`: keywords warm, numerals teal,
// names and remarks muted, so the light scheme re-picks them for a pale body.

fn draw_editor(canvas: &Canvas, body: Region, accent: u32) {
    let p = palette();
    canvas.fill(body.x, body.y, body.width, body.height, p.editor_bg);
    let rows = apps::EDITOR_ROWS;
    let line_height = 15;
    let top = body.y + 30;
    let gutter = body.x + 8;
    let text_x = body.x + 40;

    let _ = apps::editor_with(|view| {
        // Header: the file being edited plus a dirty dot, like an IDE tab.
        canvas.text(body.x + 10, body.y + 8, view.path, 2, p.text_dim);
        if view.buffer.modified() {
            let width = text_width(view.path, 2);
            canvas.fill(body.x + 18 + width, body.y + 10, 7, 7, accent);
        }

        let cursor = view.buffer.cursor();
        let scroll = view.buffer.scroll();
        for row in 0..rows {
            let index = scroll + row;
            if index >= view.buffer.line_count() {
                break;
            }
            let y = top + row as i32 * line_height;
            if index == cursor.line {
                canvas.fill(
                    gutter,
                    y - 2,
                    body.x + body.width - gutter - 6,
                    line_height,
                    p.editor_current_line,
                );
            }
            if view.diagnostic_line == index + 1 {
                canvas.fill(gutter, y - 2, 3, line_height, p.editor_error);
            }
            let (digits, start) = decimal(index + 1);
            let number = core::str::from_utf8(&digits[start..]).unwrap_or("?");
            canvas.text(gutter + 6, y, number, 2, p.editor_gutter);
            let line = view.buffer.line(index);
            draw_source_line(canvas, text_x, y, line);
            if index == cursor.line {
                let offset: i32 = line
                    .chars()
                    .take(cursor.column)
                    .map(|character| advance(character, 2))
                    .sum();
                canvas.fill(text_x + offset, y - 1, 2, 16, accent);
            }
        }

        let status_y = top + rows as i32 * line_height + 8;
        canvas.fill(body.x + 8, status_y - 4, body.width - 16, 1, p.panel_border);
        let status_color = if view.diagnostic_line > 0 {
            p.editor_error
        } else {
            p.text_green
        };
        canvas.text(body.x + 10, status_y, view.status, 2, status_color);
        let output_y = status_y + 18;
        for row in 0..view.output_count.min(view.output.len()) {
            canvas.text(
                body.x + 10,
                output_y + row as i32 * 14,
                view.output[row].as_str(),
                2,
                p.text,
            );
        }
    });
}

/// Browser window: address bar, the laid-out page and a scroll indicator.
///
/// The page is borrowed from `crate::browser`, which owns the parsed document
/// and re-lays it out when the window width changes. Only runs, rules and images
/// fully inside the page area are drawn, so a scrolled element can never paint
/// over the window frame or a neighbouring window.
fn draw_browser(canvas: &Canvas, body: Region, accent: u32) {
    let p = palette();
    canvas.fill(body.x, body.y, body.width, body.height, p.window_bg);
    let bar = Region::new(body.x + 8, body.y + 8, body.width - 16, 22);
    canvas.fill(bar.x, bar.y, bar.width, bar.height, p.terminal_bg);
    canvas.border(bar, p.panel_border);

    let page = Region::new(body.x + 14, body.y + 38, body.width - 28, body.height - 52);
    if page.width > 8 && page.height > 8 {
        canvas.fill(page.x, page.y, page.width, page.height, p.terminal_bg);
        let (total, scroll) = crate::browser::visit(page.width, page.height, |view| {
            // Address bar: the address on the left, the document title on the
            // right when both fit without touching. The bar takes the accent
            // colour while it owns the keyboard and shows a caret.
            if view.address_focused {
                canvas.border(bar, accent);
            }
            canvas.text(bar.x + 8, bar.y + 6, view.page, 2, p.text_green);
            let address = vantheor_browser::text_width(view.page, 2);
            if view.address_focused {
                canvas.fill(bar.x + 8 + address + 1, bar.y + 5, 1, 14, accent);
            }
            let title = view.title();
            let title_width = vantheor_browser::text_width(title, 2);
            let title_x = bar.x + bar.width - 8 - title_width;
            if title_width > 0 && title_x > bar.x + 8 + address + 8 {
                canvas.text(title_x, bar.y + 6, title, 2, p.text_dim);
            }
            for index in 0..view.run_count() {
                let Some(run) = view.run(index) else {
                    continue;
                };
                let scale = if run.style == 1 { 3 } else { 2 };
                let line = vantheor_browser::line_height(scale);
                let y = page.y + run.y - view.scroll;
                if y < page.y || y + line > page.y + page.height {
                    continue;
                }
                let x = page.x + run.x;
                let text = view.text(&run);
                let hovered = run.link != vantheor_browser::NO_LINK
                    && view.hovered == Some(run.link);
                let code = run.emphasis & vantheor_browser::EMPHASIS_CODE != 0;
                // An explicit `style="color:#rrggbb"` wins over the kind-based
                // default but not over the link accent, so a link stays a link.
                let color = if run.link != vantheor_browser::NO_LINK {
                    accent
                } else if let Some(rgb) = view.color(run.color) {
                    rgb
                } else if code || run.style == 1 {
                    p.text_green
                } else {
                    p.text
                };
                if code {
                    let width = vantheor_browser::text_width(text, scale);
                    canvas.fill(x - 1, y - 1, width + 2, line - 2, p.panel);
                }
                if hovered {
                    canvas.fill(x, y - 1, vantheor_browser::text_width(text, scale), line - 3, p.panel_border);
                }
                if code {
                    let width = vantheor_browser::text_width(text, scale);
                    canvas.fill(x - 1, y - 1, width + 2, 1, p.panel_border);
                    canvas.fill(x - 1, y + line - 3, width + 2, 1, p.panel_border);
                }
                canvas.text_emphasis(x, y, text, scale, color, run.emphasis);
                if run.link != vantheor_browser::NO_LINK {
                    let width = vantheor_browser::text_width(text, scale);
                    let thickness = if hovered { 2 } else { 1 };
                    canvas.fill(x, y + line - 6, width, thickness, accent);
                }
                if run.style == 3 {
                    canvas.fill(page.x - 9, y + 5, 4, 4, accent);
                }
            }
            // Horizontal rules carry their own thickness and colour, so they are
            // drawn from the layout instead of one fixed line per divider.
            for index in 0..view.rule_count() {
                let Some((rect, slot)) = view.rule(index) else {
                    continue;
                };
                let y = page.y + rect.y - view.scroll;
                if y < page.y || y + rect.height > page.y + page.height {
                    continue;
                }
                let color = view.color(slot).unwrap_or(p.panel_border);
                canvas.fill(page.x + rect.x, y, rect.width, rect.height, color);
            }
            // Input fields are block elements drawn from the layout; the focused
            // one takes the accent border and shows the caret after its text.
            for index in 0..view.input_count() {
                let Some((rect, ordinal)) = view.input(index) else {
                    continue;
                };
                let y = page.y + rect.y - view.scroll;
                if y < page.y || y + rect.height > page.y + page.height {
                    continue;
                }
                let x = page.x + rect.x;
                let focused = view.focused_input == Some(ordinal as usize);
                canvas.fill(x, y, rect.width, rect.height, p.terminal_bg);
                canvas.border(
                    Region::new(x, y, rect.width, rect.height),
                    if focused { accent } else { p.panel_border },
                );
                let text = view.input_text(ordinal);
                canvas.text(x + 6, y + 7, text, 2, p.text);
                if focused {
                    let caret = vantheor_browser::text_width(text, 2);
                    canvas.fill(x + 7 + caret, y + 5, 1, 14, accent);
                }
            }
            // Images are block elements, so they never overlap the runs above.
            // Like a run, an image is drawn only when it is fully inside the
            // page area; a half-scrolled bitmap is skipped rather than painted
            // over the window frame.
            for index in 0..view.image_count() {
                let Some((rect, asset)) = view.image(index) else {
                    continue;
                };
                let y = page.y + rect.y - view.scroll;
                if y < page.y || y + rect.height > page.y + page.height {
                    continue;
                }
                crate::browser::with_image(asset as usize, |bitmap| {
                    canvas.bitmap(page.x + rect.x, y, rect.width, rect.height, bitmap)
                });
            }
            (view.height(), view.scroll)
        });
        if total > page.height {
            let track = Region::new(page.x + page.width + 5, page.y, 3, page.height);
            canvas.fill(track.x, track.y, track.width, track.height, p.panel_border);
            let thumb = (page.height * page.height / total).max(12);
            let travel = (page.height - thumb).max(1);
            let offset = travel * scroll / (total - page.height).max(1);
            canvas.fill(track.x, track.y + offset, track.width, thumb, accent);
        }
    }
}

/// Draws one source line with the compiler's colour classes.
fn draw_source_line(canvas: &Canvas, x: i32, y: i32, line: &str) {
    let p = palette();
    let spans = vantheor_editor::spans(line);
    let mut cursor = x;
    let mut column = 0usize;
    let mut index = 0usize;
    for character in line.chars() {
        while let Some(span) = spans.get(index) {
            if column >= span.start + span.len {
                index += 1;
            } else {
                break;
            }
        }
        let color = match spans.get(index) {
            Some(span) if column >= span.start => match span.class {
                vantheor_editor::Class::Keyword => p.editor_keyword,
                vantheor_editor::Class::Numeral => p.editor_numeral,
                vantheor_editor::Class::Text => p.editor_string,
                vantheor_editor::Class::Remark => p.editor_remark,
                vantheor_editor::Class::Punctuation => p.editor_punctuation,
                vantheor_editor::Class::Name => p.editor_name,
            },
            _ => p.editor_name,
        };
        cursor += canvas.glyph(cursor, y, character, 2, color);
        column += 1;
    }
}

/// Decimal digits for a gutter number, returned as a buffer plus its start.
fn decimal(value: usize) -> ([u8; 4], usize) {
    let mut digits = [b'0'; 4];
    let mut index = digits.len();
    let mut remaining = value;
    loop {
        index -= 1;
        digits[index] = b'0' + (remaining % 10) as u8;
        remaining /= 10;
        if remaining == 0 || index == 0 {
            break;
        }
    }
    (digits, index)
}

fn draw_panel(canvas: &Canvas, screen: Region, accent: u32) {
    let p = palette();
    canvas.gradient(
        0,
        0,
        screen.width,
        PANEL_HEIGHT,
        mix(p.panel, p.accent_soft, 1, 12),
        p.panel,
    );
    canvas.fill(0, PANEL_HEIGHT - 1, screen.width, 1, accent);
    canvas.fill(12, 7, 4, 18, accent);
    canvas.fill(16, 7, 40, 18, mix(p.panel, accent, 1, 8));
    canvas.text(24, 9, "VANTHEOR", 2, p.text);
    canvas.text(24 + 49 * 2 + 14, 9, "DESKTOP", 2, p.text_dim);

    // Centred workspace pill with a live status dot and clock on the right.
    let workspace = "WORKSPACE 1";
    let label_width = font::text_width(workspace, 2) as i32;
    let label_x = screen.width / 2 - label_width / 2;
    canvas.fill(
        label_x - 8,
        6,
        label_width + 16,
        20,
        mix(p.panel, accent, 1, 10),
    );
    canvas.fill(
        label_x - 8,
        25,
        label_width + 16,
        1,
        mix(p.panel, accent, 1, 4),
    );
    canvas.text(label_x, 9, workspace, 2, p.text);

    // Power source pill and a live clock on the right. Both come from the
    // boot-time CMOS reading plus the 100 Hz tick, so the panel shows wall time
    // instead of a placeholder.
    let source = panel_source();
    let clock = panel_clock();
    let clock = core::str::from_utf8(&clock).unwrap_or("--:--");
    let clock_width = font::text_width(clock, 2) as i32;
    let clock_x = screen.width - clock_width - 14;
    let source_width = font::text_width(source, 2) as i32;
    let source_x = clock_x - source_width - 22;
    canvas.text(source_x, 9, source, 2, p.text_dim);
    canvas.fill(source_x - 10, 13, 4, 4, p.text_green);
    canvas.text(clock_x, 9, clock, 2, p.text);
}

/// Clock text the panel paints: UTC hours and minutes, or dashes without a
/// CMOS clock. Exposed so the boot log can quote the string that was drawn.
pub fn panel_clock() -> [u8; 5] {
    let mut text = [b'-'; 5];
    text[2] = b':';
    if let Some((hour, minute)) = crate::hw::rtc::hour_minute() {
        text[0] = b'0' + hour / 10;
        text[1] = b'0' + hour % 10;
        text[3] = b'0' + minute / 10;
        text[4] = b'0' + minute % 10;
    }
    text
}

/// Power-source label the panel paints next to the clock.
pub fn panel_source() -> &'static str {
    if crate::hw::power::battery_present() {
        "BAT"
    } else {
        "AC"
    }
}

/// Inline emphasis bits shared with the browser layout: bold is a second
/// strike and italic shears the lower ASCII rows.
const EMPHASIS_BOLD: u8 = vantheor_browser::EMPHASIS_BOLD;
const EMPHASIS_ITALIC: u8 = vantheor_browser::EMPHASIS_ITALIC;

#[derive(Clone, Copy)]
enum Ink {
    Accent,
    Text,
    Dim,
    Green,
}

/// One styled run inside a tooltip line. Spans carry their own colour role and
/// emphasis bits, so a line can mix CJK, bold titles and italic accents.
#[derive(Clone, Copy)]
struct RichSpan {
    text: &'static str,
    ink: Ink,
    emphasis: u8,
}

struct TooltipSpec {
    lines: &'static [&'static [RichSpan]],
}

impl TooltipSpec {
    fn width(&self, scale: i32) -> i32 {
        self.lines
            .iter()
            .map(|line| {
                line.iter()
                    .map(|span| text_width(span.text, scale))
                    .sum::<i32>()
            })
            .max()
            .unwrap_or(0)
    }
}

const TOOLTIP_TERMINAL: TooltipSpec = TooltipSpec {
    lines: &[
        &[
            RichSpan {
                text: "命令行",
                ink: Ink::Accent,
                emphasis: EMPHASIS_BOLD,
            },
            RichSpan {
                text: "  TERMINAL",
                ink: Ink::Text,
                emphasis: EMPHASIS_BOLD,
            },
        ],
        &[
            RichSpan {
                text: "命令与文件",
                ink: Ink::Dim,
                emphasis: 0,
            },
            RichSpan {
                text: "  VANTHEOR",
                ink: Ink::Green,
                emphasis: EMPHASIS_ITALIC,
            },
        ],
    ],
};

const TOOLTIP_FILES: TooltipSpec = TooltipSpec {
    lines: &[
        &[
            RichSpan {
                text: "文件",
                ink: Ink::Accent,
                emphasis: EMPHASIS_BOLD,
            },
            RichSpan {
                text: "  FILES",
                ink: Ink::Text,
                emphasis: EMPHASIS_BOLD,
            },
        ],
        &[
            RichSpan {
                text: "文件与目录",
                ink: Ink::Dim,
                emphasis: 0,
            },
            RichSpan {
                text: "  VANTHEOR",
                ink: Ink::Green,
                emphasis: EMPHASIS_ITALIC,
            },
        ],
    ],
};

const TOOLTIP_MONITOR: TooltipSpec = TooltipSpec {
    lines: &[
        &[
            RichSpan {
                text: "进程",
                ink: Ink::Accent,
                emphasis: EMPHASIS_BOLD,
            },
            RichSpan {
                text: "  MONITOR",
                ink: Ink::Text,
                emphasis: EMPHASIS_BOLD,
            },
        ],
        &[
            RichSpan {
                text: "进程与系统",
                ink: Ink::Dim,
                emphasis: 0,
            },
            RichSpan {
                text: "  VANTHEOR",
                ink: Ink::Green,
                emphasis: EMPHASIS_ITALIC,
            },
        ],
    ],
};

const TOOLTIP_SETTINGS: TooltipSpec = TooltipSpec {
    lines: &[
        &[
            RichSpan {
                text: "设置",
                ink: Ink::Accent,
                emphasis: EMPHASIS_BOLD,
            },
            RichSpan {
                text: "  SETTINGS",
                ink: Ink::Text,
                emphasis: EMPHASIS_BOLD,
            },
        ],
        &[
            RichSpan {
                text: "系统配置",
                ink: Ink::Dim,
                emphasis: 0,
            },
            RichSpan {
                text: "  VANTHEOR",
                ink: Ink::Green,
                emphasis: EMPHASIS_ITALIC,
            },
        ],
    ],
};

const TOOLTIP_INSTALLER: TooltipSpec = TooltipSpec {
    lines: &[
        &[
            RichSpan {
                text: "载入程序",
                ink: Ink::Accent,
                emphasis: EMPHASIS_BOLD,
            },
            RichSpan {
                text: "  INSTALLER",
                ink: Ink::Text,
                emphasis: EMPHASIS_BOLD,
            },
        ],
        &[
            RichSpan {
                text: "本地程序",
                ink: Ink::Dim,
                emphasis: 0,
            },
            RichSpan {
                text: "  VANTHEOR",
                ink: Ink::Green,
                emphasis: EMPHASIS_ITALIC,
            },
        ],
    ],
};

const TOOLTIP_EDITOR: TooltipSpec = TooltipSpec {
    lines: &[
        &[
            RichSpan {
                text: "编辑器",
                ink: Ink::Accent,
                emphasis: EMPHASIS_BOLD,
            },
            RichSpan {
                text: "  EDITOR",
                ink: Ink::Text,
                emphasis: EMPHASIS_BOLD,
            },
        ],
        &[
            RichSpan {
                text: "爻文与程序",
                ink: Ink::Dim,
                emphasis: 0,
            },
            RichSpan {
                text: "  VANTHEOR",
                ink: Ink::Green,
                emphasis: EMPHASIS_ITALIC,
            },
        ],
    ],
};

const TOOLTIP_BROWSER: TooltipSpec = TooltipSpec {
    lines: &[
        &[
            RichSpan {
                text: "内容访问",
                ink: Ink::Accent,
                emphasis: EMPHASIS_BOLD,
            },
            RichSpan {
                text: "  BROWSER",
                ink: Ink::Text,
                emphasis: EMPHASIS_BOLD,
            },
        ],
        &[
            RichSpan {
                text: "本地内容",
                ink: Ink::Dim,
                emphasis: 0,
            },
            RichSpan {
                text: "  VANTHEOR",
                ink: Ink::Green,
                emphasis: EMPHASIS_ITALIC,
            },
        ],
    ],
};

const TOOLTIPS: [TooltipSpec; DOCK_ICONS] = [
    TOOLTIP_TERMINAL,
    TOOLTIP_FILES,
    TOOLTIP_MONITOR,
    TOOLTIP_SETTINGS,
    TOOLTIP_INSTALLER,
    TOOLTIP_EDITOR,
    TOOLTIP_BROWSER,
];

/// Facts about the rich dock tooltips, so the boot self-check can prove every
/// line, span and CJK glyph is present.
pub struct TooltipReport {
    pub lines: usize,
    pub spans: usize,
    pub glyphs: usize,
    pub missing: usize,
}

pub fn tooltip_report() -> TooltipReport {
    let mut report = TooltipReport {
        lines: 0,
        spans: 0,
        glyphs: 0,
        missing: 0,
    };
    for spec in TOOLTIPS.iter() {
        report.lines += spec.lines.len();
        for line in spec.lines {
            report.spans += line.len();
            for span in line.iter() {
                for character in span.text.chars() {
                    report.glyphs += 1;
                    if !supports(character) {
                        report.missing += 1;
                    }
                }
            }
        }
    }
    report
}

fn ink_color(ink: Ink, accent: u32, p: &Palette) -> u32 {
    match ink {
        Ink::Accent => accent,
        Ink::Text => p.text,
        Ink::Dim => p.text_dim,
        Ink::Green => p.text_green,
    }
}

fn draw_rich_line(
    canvas: &Canvas,
    x: i32,
    y: i32,
    line: &[RichSpan],
    scale: i32,
    alpha: i32,
    accent: u32,
    p: &Palette,
) {
    let mut cursor = x;
    for span in line {
        let color = ink_color(span.ink, accent, p);
        canvas.text_emphasis_alpha(cursor, y, span.text, scale, color, span.emphasis, alpha);
        cursor += text_width(span.text, scale);
    }
}

/// Paints the two-line rich tooltip above a dock tile. The panel fades and
/// slides up with `alpha`, while each span keeps its own colour and emphasis.
fn draw_tooltip(
    canvas: &Canvas,
    screen: Region,
    rect: wm::DockRect,
    spec: &TooltipSpec,
    accent: u32,
    p: &Palette,
    alpha: i32,
) {
    if alpha <= 0 {
        return;
    }
    let scale = 2;
    let line_height = font::GLYPH_HEIGHT as i32 * scale;
    let gap = 4;
    let pad_x = 10;
    let pad_y = 7;
    let bar = 3;
    let lines = spec.lines.len() as i32;
    let content_width = spec.width(scale);
    let pill_width = content_width + pad_x * 2 + bar + 4;
    let pill_height = pad_y * 2 + line_height * lines + gap * (lines - 1).max(0);
    let center = rect.x + rect.width / 2;
    let pill_x = (center - pill_width / 2).clamp(8, (screen.width - pill_width - 8).max(8));
    let slide = (1024 - alpha) * 6 / 1024;
    let pill_y = rect.y - 16 - pill_height + slide;
    // Soft shadow, tinted glass, accent edge and a left rule group the lines.
    canvas.fill_alpha(
        pill_x + 2,
        pill_y + 3,
        pill_width,
        pill_height,
        p.shadow,
        alpha / 2,
    );
    canvas.fill_alpha(pill_x, pill_y, pill_width, pill_height, p.panel, alpha);
    canvas.border_alpha(
        Region::new(pill_x, pill_y, pill_width, pill_height),
        mix(p.panel, accent, 1, 2),
        alpha,
    );
    canvas.fill_alpha(
        pill_x + 1,
        pill_y + 1,
        pill_width - 2,
        1,
        mix(p.panel, accent, 1, 3),
        alpha,
    );
    canvas.fill_alpha(
        pill_x + 6,
        pill_y + pad_y,
        bar,
        pill_height - pad_y * 2,
        accent,
        alpha,
    );
    let mut y = pill_y + pad_y;
    for line in spec.lines {
        draw_rich_line(
            canvas,
            pill_x + pad_x + bar + 4,
            y,
            line,
            scale,
            alpha,
            accent,
            p,
        );
        y += line_height + gap;
    }
}

fn draw_dock(canvas: &Canvas, screen: Region, accent: u32) {
    let p = palette();
    let rects = wm::dock_rects();
    let left = rects[0].x - 18;
    let right = rects[DOCK_ICONS - 1].x + DOCK_ICON_SIZE + 18;
    let dock_width = right - left;
    let y = screen.height - DOCK_HEIGHT - 18;
    canvas.fill(left + 3, y + 4, dock_width, DOCK_HEIGHT, p.shadow);
    // Glass panel: a lit top edge fades into the dock base colour.
    canvas.gradient(
        left,
        y,
        dock_width,
        DOCK_HEIGHT,
        mix(p.dock, p.accent_soft, 1, 5),
        p.dock,
    );
    canvas.fill(left, y, dock_width, 1, mix(p.dock, p.text, 1, 10));
    canvas.border(Region::new(left, y, dock_width, DOCK_HEIGHT), p.panel_border);
    let icons = [
        ("T", accent),
        ("F", 0xd9a441),
        ("M", 0xbc8cff),
        ("S", 0x7ee787),
        ("I", 0xf0a35e),
        ("Y", 0x79c0ff),
        ("B", 0x58a6ff),
    ];
    let kinds = [
        Kind::Terminal,
        Kind::Files,
        Kind::Monitor,
        Kind::Settings,
        Kind::Installer,
        Kind::Editor,
        Kind::Browser,
    ];
    for (index, (letter, color)) in icons.iter().enumerate() {
        let rect = rects[index];
        let window = wm::find(kinds[index]);
        let alpha = wm::hover_alpha(wm::Hover::Dock(index));
        if alpha > 0 {
            // Hovered tiles lift on a bright rim and a tinted glass body.
            canvas.fill_alpha(
                rect.x - 2,
                rect.y - 2,
                rect.width + 4,
                rect.height + 4,
                mix(p.dock, *color, 1, 2),
                alpha,
            );
        }
        let hovered_base = mix(p.dock, *color, 1, 5);
        let tile_base = mix(p.dock, hovered_base, alpha as u32, 1024);
        canvas.fill(rect.x, rect.y, rect.width, rect.height, *color);
        canvas.fill(
            rect.x + 2,
            rect.y + 2,
            rect.width - 4,
            rect.height - 4,
            tile_base,
        );
        canvas.fill(
            rect.x + 2,
            rect.y + 2,
            rect.width - 4,
            6,
            mix(tile_base, *color, 1, 5),
        );
        canvas.text(rect.x + 13, rect.y + 11, letter, 3, *color);
        if window.map(|window| window.focused).unwrap_or(false) {
            // Accent ring marks the dock tile owning the focused window.
            canvas.border(
                Region::new(rect.x - 3, rect.y - 3, rect.width + 6, rect.height + 6),
                accent,
            );
        }
        if window.is_some() {
            canvas.fill(
                rect.x + rect.width / 2 - 4,
                rect.y + rect.height + 4,
                8,
                3,
                *color,
            );
        }
        if alpha > 0 {
            draw_tooltip(canvas, screen, rect, &TOOLTIPS[index], accent, &p, alpha);
        }
    }
}

/// Reads the scanout buffer back to prove composition landed in MMIO.
pub fn verify() -> Result<Summary, &'static str> {
    let slot = DISPLAY.lock();
    let display = slot.as_ref().ok_or("framebuffer not initialised")?;
    let mut checksum = 0xcbf2_9ce4_8422_2325u64;
    let mut lit = 0usize;
    for y in 0..display.height {
        for x in 0..display.width {
            let pixel = display.read(x as i32, y as i32);
            if pixel != 0 {
                lit += 1;
            }
            checksum ^= pixel as u64;
            checksum = checksum.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    let mut colors = 0usize;
    let mut samples = [0u32; 64];
    'sampling: for y in (0..display.height).step_by(display.height / 32 + 1) {
        for x in (0..display.width).step_by(display.width / 32 + 1) {
            let pixel = display.read(x as i32, y as i32);
            if !samples[..colors].contains(&pixel) {
                if colors == samples.len() {
                    // Capacity reached: stop collecting and report the cap.
                    break 'sampling;
                }
                samples[colors] = pixel;
                colors += 1;
            }
        }
    }
    let lit_percent = lit * 100 / (display.width * display.height).max(1);
    if checksum == 0 || colors < 8 || lit_percent < 40 {
        return Err("desktop readback did not match a composed frame");
    }
    Ok(Summary {
        checksum,
        colors,
        lit,
    })
}

/// Reads the pixel at a screen coordinate (used for focused-title evidence).
pub fn pixel(x: i32, y: i32) -> Option<u32> {
    DISPLAY.lock().as_ref().map(|display| display.read(x, y))
}

/// Copies a non-premultiplied BGRA surface into the scanout buffer at `(x, y)`.
///
/// This is how compositor output reaches the display: the alpha channel is
/// assumed already resolved by the compositor, so each pixel is written as its
/// RGB colour in the framebuffer's native packing.
pub fn blit_bgra(x: i32, y: i32, width: u16, height: u16, bgra: &[u8]) -> Result<(), &'static str> {
    if width == 0 || height == 0 {
        return Err("empty blit rectangle");
    }
    if bgra.len() != usize::from(width) * usize::from(height) * 4 {
        return Err("blit buffer size does not match its dimensions");
    }
    let slot = DISPLAY.lock();
    let display = slot.as_ref().ok_or("framebuffer not initialised")?;
    for row in 0..i32::from(height) {
        for column in 0..i32::from(width) {
            let offset = (row as usize * usize::from(width) + column as usize) * 4;
            let rgb = (u32::from(bgra[offset + 2]) << 16)
                | (u32::from(bgra[offset + 1]) << 8)
                | u32::from(bgra[offset]);
            display.write(x + column, y + row, rgb);
        }
    }
    Ok(())
}

/// Packs an `0x00RRGGBB` colour exactly as the display does, so callers can
/// compare [`pixel`] read-backs against the colour they wrote.
pub fn pack_rgb(rgb: u32) -> Option<u32> {
    DISPLAY.lock().as_ref().map(|display| display.pack(rgb))
}

/// Colour scheme a window body and its chrome are painted with.
///
/// The compositor ships two complete schemes and switches between them without
/// touching the geometry, so a scene keeps its layout while its pixels change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    /// True when the surface is dark.
    pub is_dark: bool,
    /// Accent colour in `0x00RRGGBB`.
    pub accent: u32,
    /// Window body colour.
    pub surface: u32,
    /// Primary text colour.
    pub text: u32,
}

impl Theme {
    /// The dark scheme the desktop boots with.
    pub const fn dark(accent: u32) -> Self {
        Self {
            is_dark: true,
            accent,
            surface: 0x1c1f24,
            text: 0xf2f4f8,
        }
    }

    /// The light scheme, which flips surface and text together so contrast is
    /// preserved rather than inverted by accident.
    pub const fn light(accent: u32) -> Self {
        Self {
            is_dark: false,
            accent,
            surface: 0xf4f6fa,
            text: 0x1c1f24,
        }
    }

    /// A raised panel `level` sixteenths of the way from the surface to the accent.
    pub fn raised(&self, level: u8) -> u32 {
        mix(self.surface, self.accent, u32::from(level), 16)
    }

    /// Body text colour for this surface.
    pub fn foreground(&self) -> u32 {
        self.text
    }

    /// Title-bar colour: one step above the surface.
    pub fn title(&self) -> u32 {
        self.raised(2)
    }
}

/// Device scale for a scanout.
///
/// A panel with a side of 2560/1600 pixels or at least five megapixels is a
/// HiDPI panel and gets 2×; every other scanout, including the QEMU desktop,
/// stays at 1×. Callers multiply glyph advances and window metrics by this
/// factor instead of hard-coding pixel sizes.
pub fn scale_for(width: i32, height: i32) -> i32 {
    if width >= 2560 || height >= 1600 || i64::from(width) * i64::from(height) >= 5_000_000 {
        2
    } else {
        1
    }
}

/// Eased motion of one coordinate: a smoothstep from `from` to `to` over
/// `millis` milliseconds, clamped at both ends.
///
/// The curve starts and ends at zero velocity, which is what makes a window
/// slide read as deliberate instead of linear.
#[derive(Clone, Copy, Debug)]
pub struct Motion {
    pub from: i32,
    pub to: i32,
    pub millis: u32,
}

impl Motion {
    /// Position at `elapsed` milliseconds after the motion started.
    pub fn sample(&self, elapsed: u32) -> i32 {
        if self.millis == 0 || elapsed >= self.millis {
            return self.to;
        }
        let t = i64::from(elapsed) * 1024 / i64::from(self.millis);
        let eased = t * t * (3 * 1024 - 2 * t) / (1024 * 1024);
        self.from + ((i64::from(self.to) - i64::from(self.from)) * eased / 1024) as i32
    }
}

/// What [`aesthetics_selftest`] observed, for the boot log.
pub struct AestheticReport {
    /// Checksum of a tile painted with the dark scheme.
    pub dark: u64,
    /// Checksum of the same tile painted with the light scheme.
    pub light: u64,
    /// Scale of the current scanout.
    pub scale: i32,
    /// Scale a 2560×1600 panel asks for.
    pub hidpi: i32,
    /// Motion samples at 0, half, and full duration.
    pub motion: [i32; 3],
}

/// Proves the theme, HiDPI and motion layers against the real scanout.
///
/// Both schemes paint the same 16×16 tile, the tile is read back from MMIO, and
/// the composed scene is restored afterwards, so the check leaves the desktop
/// exactly as it found it.
pub fn aesthetics_selftest() -> Result<AestheticReport, &'static str> {
    let (width, height) = dimensions().ok_or("framebuffer not initialised")?;
    let dark_theme = Theme::dark(apps::accent());
    let light_theme = Theme::light(apps::accent());
    if dark_theme.surface == light_theme.surface || dark_theme.foreground() == light_theme.foreground()
    {
        return Err("themes do not differ in surface or text colour");
    }
    if dark_theme.title() == dark_theme.surface {
        return Err("raised chrome does not move away from the surface");
    }
    let (dark, light) = {
        let slot = DISPLAY.lock();
        let display = slot.as_ref().ok_or("framebuffer not initialised")?;
        let canvas = Canvas {
            display,
            clip: Region::new(0, 0, width, height),
        };
        let tile = |display: &Display| -> u64 {
            let mut sum = 0xcbf2_9ce4_8422_2325u64;
            for row in 4..20 {
                for column in 4..20 {
                    sum ^= u64::from(display.read(column, row));
                    sum = sum.wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
            sum
        };
        canvas.fill(4, 4, 16, 16, dark_theme.raised(1));
        let dark_sum = tile(display);
        canvas.fill(4, 4, 16, 16, light_theme.raised(1));
        let light_sum = tile(display);
        (dark_sum, light_sum)
    };
    if dark == light || dark == 0 || light == 0 {
        return Err("switching themes did not change the read-back tile");
    }
    // The tile overwrote the composed scene, so paint it again.
    render()?;
    let scale = scale_for(width, height);
    let hidpi = scale_for(2560, 1600);
    if hidpi != 2 || text_width("Vantheor", hidpi) != text_width("Vantheor", 1) * hidpi {
        return Err("HiDPI scale did not double the glyph advance");
    }
    let motion = Motion {
        from: 0,
        to: 100,
        millis: 200,
    };
    let samples = [motion.sample(0), motion.sample(100), motion.sample(200)];
    if samples[0] != 0 || samples[2] != 100 || samples[1] <= 0 || samples[1] >= 100 {
        return Err("motion curve did not start, ease, and finish");
    }
    Ok(AestheticReport {
        dark,
        light,
        scale,
        hidpi,
        motion: samples,
    })
}
