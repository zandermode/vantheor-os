//! Drawing a laid-out page with GDI.
//!
//! The painter mirrors the kernel's `gfx` browser window: an address bar, a
//! terminal-coloured page area, runs positioned by the layout engine, rules,
//! input boxes, image placeholders, a scrollbar and a status line.
//!
//! Glyphs come from Windows fonts, but every character is emitted at the x the
//! layout computed for it (`vantheor_browser::advance`), so wrapping and
//! indentation are the kernel's, not GDI's. The two font classes copy the
//! kernel's metrics: ASCII uses Consolas, whose advance is 0.55 em, at 11, 22
//! and 33 pixels for the layout's 6, 12 and 18 pixel steps; every other
//! character uses Microsoft YaHei at the em that makes an ideograph 15 pixels
//! wide and 14 rows tall at every scale, which is the kernel's CJK table.

use vantheor_browser::{advance, line_height, text_width, Document, Layout, EMPHASIS_BOLD, EMPHASIS_CODE, NO_LINK};

use crate::ffi::*;
use crate::{accent, palette};

/// One frame worth of state: the window and the screenshot mode both build one.
pub struct Scene<'a> {
    pub width: i32,
    pub height: i32,
    pub address: &'a str,
    pub address_focus: bool,
    pub document: &'a Document,
    pub layout: &'a Layout,
    pub scroll: i32,
    pub hover: Option<u8>,
    pub status: &'a str,
    pub fields: &'a [String],
    pub field_focus: Option<usize>,
    /// Temp files of the page's decoded images, indexed like the layout's
    /// asset slots; `None` keeps the placeholder box.
    pub images: &'a [Option<String>],
}

pub struct Fonts {
    /// Consolas at 11/22/33 pixels: the advance is 0.55 em, which is the
    /// layout's 6, 12 and 18 pixel ASCII step.
    ascii: [HFONT; 3],
    ascii_bold: [HFONT; 3],
    /// One CJK face for all three scales: `lfHeight` is the cell height and
    /// Microsoft YaHei's cell is 1.32 em, so 20 is the face whose em, and
    /// therefore whose ideograph advance, is 15 pixels.
    cjk: HFONT,
    cjk_bold: HFONT,
}

impl Fonts {
    pub fn new() -> Self {
        let ascii = wide("Consolas");
        let cjk = wide("Microsoft YaHei UI");
        unsafe {
            let make = |face: &[u16], height: i32, weight: i32, pitch: u32| {
                CreateFontW(
                    height,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    pitch,
                    face.as_ptr(),
                )
            };
            Self {
                ascii: [
                    make(&ascii, 11, FW_NORMAL, FIXED_PITCH),
                    make(&ascii, 22, FW_NORMAL, FIXED_PITCH),
                    make(&ascii, 33, FW_NORMAL, FIXED_PITCH),
                ],
                ascii_bold: [
                    make(&ascii, 11, FW_BOLD, FIXED_PITCH),
                    make(&ascii, 22, FW_BOLD, FIXED_PITCH),
                    make(&ascii, 33, FW_BOLD, FIXED_PITCH),
                ],
                cjk: make(&cjk, 20, FW_NORMAL, DEFAULT_PITCH),
                cjk_bold: make(&cjk, 20, FW_BOLD, DEFAULT_PITCH),
            }
        }
    }

    fn pick(&self, scale: i32, bold: bool, ascii: bool) -> HFONT {
        let index = (scale - 1).clamp(0, 2) as usize;
        if ascii {
            if bold {
                self.ascii_bold[index]
            } else {
                self.ascii[index]
            }
        } else if bold {
            self.cjk_bold
        } else {
            self.cjk
        }
    }
}

/// Where the toolbar buttons, the address bar, the page and the status line
/// sit for one window size.
pub struct Metrics {
    pub back: RECT,
    pub forward: RECT,
    pub reload: RECT,
    pub address: RECT,
    pub page: RECT,
    pub status_y: i32,
}

pub fn metrics(width: i32, height: i32) -> Metrics {
    Metrics {
        back: RECT::new(12, 11, 40, 39),
        forward: RECT::new(44, 11, 72, 39),
        reload: RECT::new(76, 11, 104, 39),
        address: RECT::new(112, 11, (width - 12).max(113), 39),
        // The bottom edge already accounts for the page's top offset, so only
        // the status strip has to be subtracted here.
        page: RECT::new(12, 50, (width - 20).max(13), (height - 32).max(51)),
        status_y: height - 24,
    }
}

/// GDI+ entry points resolved from `gdiplus.dll` at runtime (the mingw
/// sysroot ships no import library for it).
struct Gdiplus {
    create_bitmap: unsafe extern "system" fn(*const u16, *mut *mut core::ffi::c_void) -> i32,
    create_from_hdc: unsafe extern "system" fn(HDC, *mut *mut core::ffi::c_void) -> i32,
    draw_image_rect: unsafe extern "system" fn(
        *mut core::ffi::c_void,
        *mut core::ffi::c_void,
        i32,
        i32,
        i32,
        i32,
    ) -> i32,
    delete_graphics: unsafe extern "system" fn(*mut core::ffi::c_void) -> i32,
    dispose_image: unsafe extern "system" fn(*mut core::ffi::c_void) -> i32,
}

fn gdiplus() -> Option<&'static Gdiplus> {
    use std::sync::OnceLock;
    static LOADED: OnceLock<Option<Gdiplus>> = OnceLock::new();
    LOADED
        .get_or_init(|| unsafe {
            let module = LoadLibraryA(b"gdiplus.dll\0".as_ptr());
            if module.is_null() {
                return None;
            }
            let resolve = |name: &[u8]| -> *mut core::ffi::c_void {
                GetProcAddress(module, name.as_ptr())
            };
            let startup_ptr = resolve(b"GdiplusStartup\0");
            let create_bitmap_ptr = resolve(b"GdipCreateBitmapFromFile\0");
            let create_from_hdc_ptr = resolve(b"GdipCreateFromHDC\0");
            let draw_ptr = resolve(b"GdipDrawImageRectI\0");
            let delete_graphics_ptr = resolve(b"GdipDeleteGraphics\0");
            let dispose_image_ptr = resolve(b"GdipDisposeImage\0");
            if startup_ptr.is_null()
                || create_bitmap_ptr.is_null()
                || create_from_hdc_ptr.is_null()
                || draw_ptr.is_null()
                || delete_graphics_ptr.is_null()
                || dispose_image_ptr.is_null()
            {
                return None;
            }
            let startup: unsafe extern "system" fn(
                *mut usize,
                *const GdiplusStartupInput,
                *mut core::ffi::c_void,
            ) -> i32 = core::mem::transmute(startup_ptr);
            let create_bitmap = core::mem::transmute(create_bitmap_ptr);
            let create_from_hdc = core::mem::transmute(create_from_hdc_ptr);
            let draw_image_rect = core::mem::transmute(draw_ptr);
            let delete_graphics = core::mem::transmute(delete_graphics_ptr);
            let dispose_image = core::mem::transmute(dispose_image_ptr);
            let input = GdiplusStartupInput {
                version: 1,
                debug_event_callback: core::ptr::null(),
                suppress_background_thread: 0,
                suppress_external_codecs: 0,
            };
            let mut token = 0usize;
            if startup(&mut token, &input, core::ptr::null_mut()) != 0 {
                return None;
            }
            Some(Gdiplus {
                create_bitmap,
                create_from_hdc,
                draw_image_rect,
                delete_graphics,
                dispose_image,
            })
        })
        .as_ref()
}

/// Draws an image file scaled into the target rectangle with GDI+; returns
/// false when the file cannot be decoded so the caller keeps its placeholder.
fn draw_image_file(dc: HDC, path: &str, x: i32, y: i32, width: i32, height: i32) -> bool {
    if width <= 0 || height <= 0 {
        return false;
    }
    let Some(api) = gdiplus() else {
        return false;
    };
    let filename = wide(path);
    unsafe {
        let mut bitmap: *mut core::ffi::c_void = core::ptr::null_mut();
        if (api.create_bitmap)(filename.as_ptr(), &mut bitmap) != 0 || bitmap.is_null() {
            return false;
        }
        let mut graphics: *mut core::ffi::c_void = core::ptr::null_mut();
        if (api.create_from_hdc)(dc, &mut graphics) != 0 || graphics.is_null() {
            (api.dispose_image)(bitmap);
            return false;
        }
        let status = (api.draw_image_rect)(graphics, bitmap, x, y, width, height);
        (api.delete_graphics)(graphics);
        (api.dispose_image)(bitmap);
        status == 0
    }
}

fn fill(dc: HDC, left: i32, top: i32, width: i32, height: i32, rgb: u32) {
    if width <= 0 || height <= 0 {
        return;
    }
    unsafe {
        let brush = CreateSolidBrush(colorref(rgb));
        let rect = RECT::new(left, top, left + width, top + height);
        FillRect(dc, &rect, brush);
        DeleteObject(brush as HGDIOBJ);
    }
}

fn frame(dc: HDC, rect: RECT, rgb: u32) {
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    fill(dc, rect.left, rect.top, width, 1, rgb);
    fill(dc, rect.left, rect.bottom - 1, width, 1, rgb);
    fill(dc, rect.left, rect.top, 1, height, rgb);
    fill(dc, rect.right - 1, rect.top, 1, height, rgb);
}

/// Baseline offset the kernel's bitmap font gives a character of each class.
///
/// ASCII ink ends at `7 * scale` below the top of the line box, the 14-row CJK
/// table at 14 pixels at every scale, so a heading's Latin letters are taller
/// than its ideographs.
fn baseline(scale: i32, ascii: bool) -> i32 {
    if ascii { 7 * scale } else { 14 }
}

/// Draws `text` at `(x, top)` with the kernel's per-character advance, keeping
/// only the characters between `clip_left` and `clip_right`.
pub fn draw_run(
    dc: HDC,
    fonts: &Fonts,
    x: i32,
    top: i32,
    text: &str,
    scale: i32,
    bold: bool,
    colour: u32,
    clip_left: i32,
    clip_right: i32,
) {
    if text.is_empty() {
        return;
    }
    unsafe {
        SetTextColor(dc, colorref(colour));
        SetBkMode(dc, TRANSPARENT);
        SetTextAlign(dc, TA_LEFT | TA_BASELINE);
    }
    let mut cursor = x;
    let mut current: HFONT = core::ptr::null_mut();
    for character in text.chars() {
        let step = advance(character, scale);
        if cursor + step > clip_left && cursor < clip_right {
            let ascii = character.is_ascii();
            let face = fonts.pick(scale, bold, ascii);
            if face != current {
                unsafe {
                    SelectObject(dc, face as HGDIOBJ);
                }
                current = face;
            }
            let mut buffer = [0u16; 2];
            let slice = character.encode_utf16(&mut buffer);
            unsafe {
                TextOutW(
                    dc,
                    cursor,
                    top + baseline(scale, ascii),
                    slice.as_ptr(),
                    slice.len() as i32,
                );
            }
        }
        cursor += step;
    }
}

pub fn paint(dc: HDC, fonts: &Fonts, scene: &Scene<'_>) {
    let p = palette();
    let accent = accent();
    let m = metrics(scene.width, scene.height);
    fill(dc, 0, 0, scene.width, scene.height, p.window_bg);

    // Toolbar: back / forward / reload buttons.
    for (rect, glyph) in [
        (m.back, "‹"),
        (m.forward, "›"),
        (m.reload, "↻"),
    ] {
        fill(
            dc,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            p.panel,
        );
        frame(dc, rect, p.panel_border);
        let width = text_width(glyph, 2);
        draw_run(
            dc,
            fonts,
            (rect.left + rect.right - width) / 2,
            rect.top + 5,
            glyph,
            2,
            true,
            p.text,
            rect.left,
            rect.right,
        );
    }

    // Address bar: a security dot, the address, then the document title.
    fill(
        dc,
        m.address.left,
        m.address.top,
        m.address.right - m.address.left,
        m.address.bottom - m.address.top,
        p.terminal_bg,
    );
    frame(dc, m.address, if scene.address_focus { accent } else { p.panel_border });
    let secure = scene.address.starts_with("https://");
    let dot_colour = if secure { p.text_green } else { accent };
    fill(dc, m.address.left + 10, m.address.top + 10, 8, 8, dot_colour);
    draw_run(
        dc,
        fonts,
        m.address.left + 26,
        m.address.top + 6,
        scene.address,
        2,
        false,
        p.text_green,
        m.address.left + 24,
        m.address.right,
    );
    let address_width = text_width(scene.address, 2);
    if scene.address_focus {
        fill(
            dc,
            m.address.left + 27 + address_width,
            m.address.top + 5,
            1,
            14,
            accent,
        );
    }
    let title = scene.document.title();
    if !title.is_empty() {
        let title_width = text_width(title, 2);
        let x = m.address.right - 8 - title_width;
        if x > m.address.left + 34 + address_width + 12 {
            draw_run(
                dc,
                fonts,
                x,
                m.address.top + 6,
                title,
                2,
                false,
                p.text_dim,
                m.address.left,
                m.address.right,
            );
        }
    }

    // Page area.
    let page_width = m.page.right - m.page.left;
    let page_height = m.page.bottom - m.page.top;
    fill(dc, m.page.left, m.page.top, page_width, page_height, p.terminal_bg);

    unsafe {
        let saved = SaveDC(dc);
        IntersectClipRect(dc, m.page.left, m.page.top, m.page.right, m.page.bottom);

        for index in 0..scene.layout.run_count() {
            let Some(run) = scene.layout.run(index) else {
                continue;
            };
            let scale = if run.style == 1 { 3 } else { 2 };
            let line = line_height(scale);
            let y = m.page.top + run.y - scene.scroll;
            if y + line <= m.page.top || y >= m.page.bottom {
                continue;
            }
            let start = run.start as usize;
            let text = scene
                .document
                .text()
                .get(start..start + run.len as usize)
                .unwrap_or("");
            let code = run.emphasis & EMPHASIS_CODE != 0;
            let bold = run.emphasis & EMPHASIS_BOLD != 0 || run.style == 1;
            let colour = if run.link != NO_LINK {
                accent
            } else if let Some(rgb) = scene.document.palette(run.color) {
                rgb
            } else if code || run.style == 1 {
                p.text_green
            } else {
                p.text
            };
            let width = text_width(text, scale);
            let hovered = run.link != NO_LINK && scene.hover == Some(run.link);
            if code {
                fill(dc, m.page.left + run.x - 1, y - 1, width + 2, line - 2, p.panel);
            }
            if hovered {
                fill(dc, m.page.left + run.x, y - 1, width, line - 3, p.panel_border);
            }
            draw_run(
                dc,
                fonts,
                m.page.left + run.x,
                y,
                text,
                scale,
                bold,
                colour,
                m.page.left,
                m.page.right,
            );
            if run.link != NO_LINK {
                fill(
                    dc,
                    m.page.left + run.x,
                    y + line - 6,
                    width,
                    if hovered { 2 } else { 1 },
                    accent,
                );
            }
            if run.style == 3 {
                fill(
                    dc,
                    (m.page.left + run.x - 9).max(m.page.left + 2),
                    y + 5,
                    4,
                    4,
                    accent,
                );
            }
        }

        for index in 0..scene.layout.rule_count() {
            let Some((rect, slot)) = scene.layout.rule(index) else {
                continue;
            };
            let y = m.page.top + rect.y - scene.scroll;
            if y < m.page.top || y + rect.height > m.page.bottom {
                continue;
            }
            let colour = scene.document.palette(slot).unwrap_or(p.panel_border);
            fill(dc, m.page.left + rect.x, y, rect.width, rect.height, colour);
        }

        for index in 0..scene.layout.image_count() {
            let Some((rect, slot)) = scene.layout.image(index) else {
                continue;
            };
            let y = m.page.top + rect.y - scene.scroll;
            if y < m.page.top || y + rect.height > m.page.bottom {
                continue;
            }
            let x = m.page.left + rect.x;
            let drawn = scene
                .images
                .get(slot as usize)
                .and_then(|entry| entry.as_deref())
                .map(|path| draw_image_file(dc, path, x, y, rect.width, rect.height))
                .unwrap_or(false);
            if drawn {
                frame(dc, RECT::new(x, y, x + rect.width, y + rect.height), p.panel_border);
                continue;
            }
            fill(dc, x, y, rect.width, rect.height, p.panel);
            frame(dc, RECT::new(x, y, x + rect.width, y + rect.height), p.panel_border);
            draw_run(
                dc,
                fonts,
                x + 6,
                y + 4,
                "图片（无法下载或解码）",
                2,
                false,
                p.text_dim,
                x,
                x + rect.width,
            );
        }

        for index in 0..scene.layout.input_count() {
            let Some((rect, _)) = scene.layout.input(index) else {
                continue;
            };
            let y = m.page.top + rect.y - scene.scroll;
            if y < m.page.top || y + rect.height > m.page.bottom {
                continue;
            }
            let x = m.page.left + rect.x;
            fill(dc, x, y, rect.width, rect.height, p.terminal_bg);
            let focused = scene.field_focus == Some(index);
            frame(
                dc,
                RECT::new(x, y, x + rect.width, y + rect.height),
                if focused { accent } else { p.panel_border },
            );
            let value = scene
                .fields
                .get(index)
                .map(|text| text.as_str())
                .unwrap_or("");
            if !value.is_empty() {
                draw_run(
                    dc,
                    fonts,
                    x + 6,
                    y + 4,
                    value,
                    2,
                    false,
                    p.text,
                    x,
                    x + rect.width,
                );
            }
            if focused {
                let caret = text_width(value, 2);
                fill(dc, x + 7 + caret, y + 4, 1, 14, accent);
            }
        }

        if scene.layout.truncated() {
            draw_run(
                dc,
                fonts,
                m.page.left + 6,
                m.page.bottom - 22,
                "（页面在此截断：布局只保留 2 KiB 文本）",
                2,
                false,
                p.text_dim,
                m.page.left,
                m.page.right,
            );
        }
        RestoreDC(dc, saved);
    }

    // Scrollbar.
    let total = scene.layout.height();
    if total > page_height {
        let track_x = scene.width - 10;
        fill(dc, track_x, m.page.top, 4, page_height, p.panel);
        let thumb = (page_height as i64 * page_height as i64 / total.max(1) as i64) as i32;
        let thumb = thumb.clamp(24, page_height);
        let travel = (page_height - thumb).max(0);
        let offset = if total > page_height {
            (travel as i64 * scene.scroll as i64 / (total - page_height) as i64) as i32
        } else {
            0
        };
        fill(dc, track_x, m.page.top + offset, 4, thumb, p.panel_border);
    }

    // Status strip with a separating rule.
    let strip_top = scene.height - 30;
    fill(dc, 0, strip_top, scene.width, 30, p.panel);
    fill(dc, 0, strip_top, scene.width, 1, p.panel_border);
    draw_run(
        dc,
        fonts,
        14,
        m.status_y,
        scene.status,
        2,
        false,
        p.text_dim,
        0,
        scene.width,
    );
    let hint = "Ctrl+L 地址栏 · Tab 切换 · Enter 提交 · Alt+←/→ 历史 · F5 刷新 · Ctrl+Q 退出";
    let hint_width = text_width(hint, 2);
    let hint_x = (scene.width - 14 - hint_width).max(14);
    if hint_x > 14 + text_width(scene.status, 2) + 16 {
        draw_run(
            dc,
            fonts,
            hint_x,
            m.status_y,
            hint,
            2,
            false,
            p.text_dim,
            0,
            scene.width,
        );
    }
}

/// The horizontal size the layout should use for a window of `width`.
pub fn page_width(width: i32) -> i32 {
    let m = metrics(width, 600);
    (m.page.right - m.page.left).max(120)
}

/// The visible height of the page area, used to clamp scrolling.
pub fn page_height(height: i32) -> i32 {
    let m = metrics(600, height);
    (m.page.bottom - m.page.top).max(40)
}

/// Frame the offscreen screenshot uses, painted with the same code the window
/// uses.
pub fn paint_screenshot(
    dc: HDC,
    fonts: &Fonts,
    document: &Document,
    layout: &Layout,
    images: &[Option<String>],
    width: i32,
    height: i32,
    address: &str,
    status: &str,
) {
    let scene = Scene {
        width,
        height,
        address,
        address_focus: false,
        document,
        layout,
        scroll: 0,
        hover: None,
        status,
        fields: &[],
        field_focus: None,
        images,
    };
    paint(dc, fonts, &scene);
}
