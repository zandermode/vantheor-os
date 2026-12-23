//! The Win32 window, its event handling and the offscreen screenshot.
//!
//! Every navigation is synchronous: the window paints a loading line, blocks
//! while the page is fetched and laid out, then paints the result. That is the
//! same trade the kernel makes, and it keeps one code path for the window and
//! for `--shot`.

use core::ffi::c_void;
use core::ptr::null_mut;
use std::io::Write;

use vantheor_browser::{Document, Layout};

use crate::fetch;
use crate::ffi::*;
use crate::painter::{self, Fonts, Scene};
use crate::Page;

const CLASS_NAME: &str = "VantheorBrowseWindow";

pub struct App {
    window: HWND,
    pub address: String,
    pub address_focus: bool,
    pub url: String,
    document: Document,
    layout: Box<Layout>,
    runtime: Option<crate::scripts::Runtime>,
    images: Vec<Option<String>>,
    scroll: i32,
    status: String,
    hover: Option<u8>,
    fields: Vec<String>,
    field_focus: Option<usize>,
    width: i32,
    height: i32,
    history: Vec<String>,
    forward: Vec<String>,
    fonts: Fonts,
    mem_dc: HDC,
    mem_bitmap: HBITMAP,
    mem_old: HGDIOBJ,
    mem_size: (i32, i32),
}

impl App {
    fn new(window: HWND) -> Self {
        Self {
            window,
            address: String::new(),
            address_focus: false,
            url: String::new(),
            document: Document::empty(),
            layout: Box::new(Layout::empty()),
            runtime: None,
            images: Vec::new(),
            scroll: 0,
            status: "输入网址后回车（Ctrl+L 聚焦地址栏）".into(),
            hover: None,
            fields: Vec::new(),
            field_focus: None,
            width: 1120,
            height: 840,
            history: Vec::new(),
            forward: Vec::new(),
            fonts: Fonts::new(),
            mem_dc: null_mut(),
            mem_bitmap: null_mut(),
            mem_old: null_mut(),
            mem_size: (0, 0),
        }
    }

    fn scene(&self) -> Scene<'_> {
        Scene {
            width: self.width,
            height: self.height,
            address: &self.address,
            address_focus: self.address_focus,
            document: &self.document,
            layout: &self.layout,
            scroll: self.scroll,
            hover: self.hover,
            status: &self.status,
            fields: &self.fields,
            field_focus: self.field_focus,
            images: &self.images,
        }
    }

    fn invalidate(&self) {
        unsafe {
            InvalidateRect(self.window, null_mut(), 0);
        }
    }

    fn paint_now(&self) {
        unsafe {
            let dc = GetDC(self.window);
            if !dc.is_null() {
                self.paint_hdc(dc);
                ReleaseDC(self.window, dc);
            }
        }
    }

    fn resize_buffer(&mut self) {
        if !self.mem_dc.is_null() && self.mem_size == (self.width, self.height) {
            return;
        }
        unsafe {
            let screen = GetDC(self.window);
            if !self.mem_dc.is_null() {
                if !self.mem_old.is_null() {
                    SelectObject(self.mem_dc, self.mem_old);
                }
                DeleteDC(self.mem_dc);
                self.mem_dc = null_mut();
            }
            if !self.mem_bitmap.is_null() {
                DeleteObject(self.mem_bitmap as HGDIOBJ);
                self.mem_bitmap = null_mut();
            }
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, self.width, self.height);
            ReleaseDC(self.window, screen);
            if dc.is_null() || bitmap.is_null() {
                return;
            }
            self.mem_old = SelectObject(dc, bitmap);
            self.mem_dc = dc;
            self.mem_bitmap = bitmap;
            self.mem_size = (self.width, self.height);
        }
    }

    fn paint_hdc(&self, dc: HDC) {
        let scene = self.scene();
        if self.mem_dc.is_null() {
            painter::paint(dc, &self.fonts, &scene);
            return;
        }
        painter::paint(self.mem_dc, &self.fonts, &scene);
        unsafe {
            BitBlt(dc, 0, 0, self.width, self.height, self.mem_dc, 0, 0, SRCCOPY);
        }
    }

    fn relayout(&mut self) {
        self.layout = Box::new(vantheor_browser::layout(
            &self.document,
            painter::page_width(self.width),
        ));
    }

    fn clamp_scroll(&mut self) {
        let visible = painter::page_height(self.height);
        let limit = (self.layout.height() - visible).max(0);
        self.scroll = self.scroll.clamp(0, limit);
    }

    fn scroll_by(&mut self, delta: i32) {
        self.scroll += delta;
        self.clamp_scroll();
        self.invalidate();
    }

    fn on_size(&mut self, width: i32, height: i32) {
        self.width = width.max(320);
        self.height = height.max(240);
        self.resize_buffer();
        self.relayout();
        self.clamp_scroll();
        self.invalidate();
    }

    /// Navigates and records the previous address in the back history.
    fn navigate(&mut self, target: &str) {
        let target = target.trim().to_string();
        if target.is_empty() {
            return;
        }
        if !self.url.is_empty() && self.url != target {
            self.history.push(self.url.clone());
        }
        self.forward.clear();
        self.load(&target);
    }

    /// Fetches and lays `target` out, without touching the history.
    fn load(&mut self, target: &str) {
        self.load_request(target, "GET", "");
    }

    fn load_request(&mut self, target: &str, method: &str, body: &str) {
        self.address = target.to_string();
        self.address_focus = false;
        self.url = target.to_string();
        self.scroll = 0;
        self.hover = None;
        self.field_focus = None;
        self.status = format!("正在加载 {target} …");
        self.paint_now();

        let width = painter::page_width(self.width);
        let result = if target.eq_ignore_ascii_case("about:home") {
            Ok(home_page(width))
        } else if method.eq_ignore_ascii_case("POST") {
            fetch::load_post(&encode_url(target), body, width)
        } else {
            fetch::load(&encode_url(target), width)
        };
        match result {
            Ok(page) => {
                self.document = page.document;
                self.layout = page.layout;
                self.status = page.status;
                self.images = page.images;
                let mut fields = vec![String::new(); self.document.input_count()];
                if let Some(runtime) = &page.runtime {
                    for (slot, value) in runtime.input_values().into_iter().enumerate() {
                        if let Some(field) = fields.get_mut(slot) {
                            *field = value;
                        }
                    }
                }
                self.fields = fields;
                self.runtime = page.runtime;
            }
            Err(error) => {
                self.runtime = None;
                self.images.clear();
                self.show_error(target, &error, width);
            }
        }
        self.field_focus = None;
        self.clamp_scroll();
        self.paint_now();
        self.update_title();
    }

    fn show_error(&mut self, target: &str, error: &str, width: i32) {
        let page = error_page(target, error, width);
        self.document = page.document;
        self.layout = page.layout;
        self.status = page.status;
        self.fields.clear();
    }

    /// Re-renders the current page from its live runtime after a script changed
    /// the DOM.
    fn refresh_from_runtime(&mut self) {
        let width = painter::page_width(self.width);
        if let Some(runtime) = &self.runtime {
            let (document, layout, images) = fetch::render_runtime(runtime, width);
            self.document = document;
            self.layout = layout;
            self.images = images;
            let mut fields = vec![String::new(); self.document.input_count()];
            for (slot, value) in runtime.input_values().into_iter().enumerate() {
                if let Some(field) = fields.get_mut(slot) {
                    *field = value;
                }
            }
            self.fields = fields;
            self.field_focus = None;
            self.clamp_scroll();
            self.paint_now();
            self.update_title();
        }
    }

    fn update_title(&self) {
        let title = self.document.title();
        let text = if title.is_empty() {
            format!("Vantheor 浏览器 — {}", self.url)
        } else {
            format!("{title} — Vantheor 浏览器")
        };
        let wide = wide(&text);
        unsafe {
            SetWindowTextW(self.window, wide.as_ptr());
        }
    }

    fn back(&mut self) {
        if let Some(previous) = self.history.pop() {
            self.forward.push(self.url.clone());
            self.load(&previous);
        }
    }

    fn go_forward(&mut self) {
        if let Some(next) = self.forward.pop() {
            self.history.push(self.url.clone());
            self.load(&next);
        }
    }

    fn on_key(&mut self, key: usize) {
        let control = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        let alt = unsafe { GetKeyState(VK_MENU as i32) } < 0;
        if control && key == VK_L {
            self.address_focus = true;
            self.field_focus = None;
            self.invalidate();
            return;
        }
        if control && key == VK_Q {
            unsafe {
                PostMessageW(self.window, WM_CLOSE, 0, 0);
            }
            return;
        }
        if alt && key == VK_LEFT {
            self.back();
            return;
        }
        if alt && key == VK_RIGHT {
            self.go_forward();
            return;
        }
        match key {
            VK_RETURN => {
                if let Some(index) = self.field_focus {
                    self.submit_field(index);
                } else {
                    let address = self.address.clone();
                    self.navigate(&address);
                }
            }
            VK_ESCAPE => {
                self.address_focus = false;
                self.field_focus = None;
                self.invalidate();
            }
            VK_TAB => {
                if self.address_focus {
                    if self.fields.is_empty() {
                        self.address_focus = false;
                    } else {
                        self.address_focus = false;
                        self.field_focus = Some(0);
                    }
                } else if let Some(index) = self.field_focus {
                    if index + 1 < self.fields.len() {
                        self.field_focus = Some(index + 1);
                    } else {
                        self.field_focus = None;
                        self.address_focus = true;
                    }
                } else {
                    self.address_focus = true;
                }
                self.invalidate();
            }
            VK_BACK => {
                if self.address_focus {
                    self.address.pop();
                    self.invalidate();
                } else if let Some(index) = self.field_focus {
                    if let Some(field) = self.fields.get_mut(index) {
                        field.pop();
                        self.invalidate();
                    }
                }
            }
            VK_PRIOR => self.scroll_by(-(painter::page_height(self.height) - 40)),
            VK_NEXT => self.scroll_by(painter::page_height(self.height) - 40),
            VK_HOME => {
                self.scroll = 0;
                self.invalidate();
            }
            VK_END => {
                self.scroll = self.layout.height();
                self.clamp_scroll();
                self.invalidate();
            }
            VK_UP => self.scroll_by(-60),
            VK_DOWN => self.scroll_by(60),
            VK_F5 => {
                let url = self.url.clone();
                if !url.is_empty() {
                    self.load(&url);
                }
            }
            _ => {}
        }
    }

    fn on_char(&mut self, code: u32) {
        if code < 0x20 || code == 0x7f {
            return;
        }
        let Some(character) = char::from_u32(code) else {
            return;
        };
        if self.address_focus {
            if self.address.chars().count() < 512 {
                self.address.push(character);
                self.invalidate();
            }
        } else if let Some(index) = self.field_focus {
            if let Some(field) = self.fields.get_mut(index) {
                if field.chars().count() < 96 {
                    field.push(character);
                    self.invalidate();
                }
            }
        }
    }

    /// Submits the focused form field. With a live DOM this dispatches a
    /// `submit` event first and then uses the form's action/method and every
    /// named control (GET query or urlencoded POST); without one it falls back
    /// to the kernel browser's `<action>?name=value` GET.
    fn submit_field(&mut self, index: usize) {
        if self.runtime.is_some() {
            let outcome = {
                let runtime = self.runtime.as_mut().unwrap();
                runtime.submit_field(index, &self.fields)
            };
            if outcome.prevented {
                if outcome.dom_changed {
                    self.refresh_from_runtime();
                }
                return;
            }
            if let Some(request) = outcome.request {
                self.navigate_submit(&request.action, &request.method, &request.body);
                return;
            }
            if outcome.dom_changed {
                self.refresh_from_runtime();
            }
        }
        let Some(node) = self.document.input_node(index) else {
            return;
        };
        let name = self.document.node_text(node).to_string();
        let action = self
            .document
            .action(node.action)
            .unwrap_or(self.url.as_str())
            .to_string();
        let value = self.fields.get(index).cloned().unwrap_or_default();
        let target = if action.starts_with("about:") {
            action
        } else {
            fetch::resolve(&self.url, &action)
        };
        let separator = if target.contains('?') { '&' } else { '?' };
        let url = format!(
            "{target}{separator}{}={}",
            encode_component(&name),
            encode_component(&value)
        );
        self.navigate(&url);
    }

    fn navigate_submit(&mut self, action: &str, method: &str, body: &str) {
        let target = if method.eq_ignore_ascii_case("POST") {
            fetch::resolve(&self.url, action)
        } else if body.is_empty() {
            fetch::resolve(&self.url, action)
        } else {
            let base = fetch::resolve(&self.url, action);
            let separator = if base.contains('?') { '&' } else { '?' };
            format!("{base}{separator}{body}")
        };
        if !self.url.is_empty() && self.url != target {
            self.history.push(self.url.clone());
        }
        self.forward.clear();
        self.load_request(&target, method, body);
    }

    fn on_move(&mut self, x: i32, y: i32) {
        let m = painter::metrics(self.width, self.height);
        let layout_x = x - m.page.left;
        let layout_y = y - m.page.top + self.scroll;
        let hover = if layout_x >= 0 && layout_y >= 0 {
            self.layout.link_at(layout_x, layout_y)
        } else {
            None
        };
        if hover != self.hover {
            self.hover = hover;
            self.invalidate();
        }
    }

    fn on_click(&mut self, x: i32, y: i32) {
        let m = painter::metrics(self.width, self.height);
        let inside = |rect: RECT| x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;
        if inside(m.back) {
            self.back();
            return;
        }
        if inside(m.forward) {
            self.go_forward();
            return;
        }
        if inside(m.reload) {
            let url = self.url.clone();
            if !url.is_empty() {
                self.load(&url);
            }
            return;
        }
        if y >= m.address.top && y <= m.address.bottom && x >= m.address.left {
            self.address_focus = true;
            self.invalidate();
            return;
        }
        let layout_x = x - m.page.left;
        let layout_y = y - m.page.top + self.scroll;
        if layout_x < 0 || layout_y < 0 {
            return;
        }
        if let Some(field) = self.layout.input_at(layout_x, layout_y) {
            self.field_focus = Some(field as usize);
            self.address_focus = false;
            self.invalidate();
            return;
        }
        if self.field_focus.is_some() {
            self.field_focus = None;
            self.invalidate();
        }
        let Some(link) = self.layout.link_at(layout_x, layout_y) else {
            return;
        };
        let Some(href) = self.document.href(link as usize) else {
            return;
        };
        let href = href.to_string();
        let target = fetch::resolve(&self.url, &href);
        if self.runtime.is_some() && target != self.url {
            let click = self.runtime.as_mut().unwrap().click_link(&target);
            if let Some(navigation) = click.navigate {
                self.navigate(&navigation);
                return;
            }
            if click.prevented {
                if click.dom_changed {
                    self.refresh_from_runtime();
                }
                return;
            }
            if click.dom_changed {
                self.refresh_from_runtime();
                return;
            }
        }
        if target == self.url {
            self.status = format!("链接未实现：{href}");
            self.invalidate();
        } else {
            self.navigate(&target);
        }
    }

    fn on_wheel(&mut self, delta: i32) {
        self.scroll_by(-delta / 120 * 90);
    }
}

/// Percent-encodes one query component the way the kernel browser does: ASCII
/// unreserved characters pass through and every other UTF-8 byte becomes
/// `%XX`.
fn encode_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Encodes a URL the user typed: keeps URL punctuation and ASCII, and
/// percent-encodes spaces and non-ASCII characters so Chinese search terms in
/// the address bar survive `parse_url`.
fn encode_url(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_graphic() {
            out.push(byte as char);
        } else if byte == b' ' {
            out.push_str("%20");
        } else if byte >= 0x80 {
            out.push_str(&format!("%{byte:02X}"));
        } else if byte == b'\t' || byte == b'\r' || byte == b'\n' {
            // trimmed by the caller
        } else {
            out.push(byte as char);
        }
    }
    out
}

/// The page shown when a navigation fails, so the window and `--shot` report
/// the same thing.
fn error_page(target: &str, error: &str, width: i32) -> Page {
    let html = format!(
        "<h1>无法打开页面</h1>\
         <p>{}</p>\
         <p>地址：{}</p>\
         <p>只支持 http:// 与 https://；HTTPS 需要 TLS 1.3 和能链到 Mozilla 根的证书。\
         试试 <code>https://www.qq.com/</code> 或 <code>https://news.ycombinator.com/</code>。</p>",
        escape(error),
        escape(target)
    );
    let document = Document::parse(&html);
    let layout = Box::new(vantheor_browser::layout(&document, width));
    Page {
        document,
        layout,
        status: format!("打开失败：{error}"),
        runtime: None,
        images: Vec::new(),
    }
}

/// A page built from the program's own HTML, used at start-up and for
/// `about:home`.
pub fn home_page(width: i32) -> Page {
    let document = Document::parse(crate::HOME_PAGE);
    let layout = vantheor_browser::layout(&document, width);
    Page {
        document,
        layout: Box::new(layout),
        status: "Vantheor 起始页 · 输入网址，或点下面的示例".into(),
        runtime: None,
        images: Vec::new(),
    }
}

/// Escapes the characters that would change the shape of a generated page.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            _ => out.push(character),
        }
    }
    out
}

fn low(value: isize) -> i32 {
    (value as u32 & 0xffff) as u16 as i16 as i32
}

fn high(value: isize) -> i32 {
    ((value as u32 >> 16) & 0xffff) as u16 as i16 as i32
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CREATE => {
            crate::set_app(Box::new(App::new(window)));
            0
        }
        WM_SIZE => {
            crate::with_app(|app| app.on_size(low(lparam), high(lparam)));
            0
        }
        WM_PAINT => {
            let mut paint: PAINTSTRUCT = unsafe { core::mem::zeroed() };
            let dc = unsafe { BeginPaint(window, &mut paint) };
            crate::with_app(|app| app.paint_hdc(dc));
            unsafe {
                EndPaint(window, &paint);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_KEYDOWN => {
            crate::with_app(|app| app.on_key(wparam));
            0
        }
        WM_CHAR => {
            crate::with_app(|app| app.on_char(wparam as u32));
            0
        }
        WM_MOUSEMOVE => {
            crate::with_app(|app| app.on_move(low(lparam), high(lparam)));
            0
        }
        WM_LBUTTONDOWN => {
            crate::with_app(|app| app.on_click(low(lparam), high(lparam)));
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) & 0xffff) as u16 as i16 as i32;
            crate::with_app(|app| app.on_wheel(delta));
            0
        }
        WM_CLOSE => {
            unsafe {
                DestroyWindow(window);
            }
            0
        }
        WM_DESTROY => {
            crate::clear_app();
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Opens the window and runs the message loop until it closes.
pub fn run(start: &str) -> Result<(), String> {
    unsafe {
        let instance = GetModuleHandleW(null_mut());
        let class = wide(CLASS_NAME);
        let description = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW as *const u16),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: class.as_ptr(),
        };
        if RegisterClassW(&description) == 0 {
            return Err("注册窗口类失败".into());
        }
        let title = wide("Vantheor 浏览器");
        let window = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1120,
            840,
            null_mut(),
            null_mut(),
            instance,
            null_mut(),
        );
        if window.is_null() {
            return Err("创建窗口失败".into());
        }
        ShowWindow(window, SW_SHOW);
        UpdateWindow(window);
        let _ = crate::with_app(|app| {
            app.address = start.to_string();
            app.load(start);
        });
        let mut message: MSG = core::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}

/// Lays a page out offscreen, paints it with the window's painter and writes a
/// 32-bit BMP, which is how the port is checked without a display.
pub fn shot(path: &str, url: &str) -> Result<String, String> {
    let width = 1000;
    let page_width = painter::page_width(width);
    let page = if url.eq_ignore_ascii_case("about:home") {
        home_page(page_width)
    } else {
        match fetch::load(url, page_width) {
            Ok(page) => page,
            Err(error) => error_page(url, &error, page_width),
        }
    };
    let height = (page.layout.height() + 50 + 32 + 8).clamp(240, 8000);
    unsafe {
        let screen = GetDC(null_mut());
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: core::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 2835,
                biYPelsPerMeter: 2835,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [0],
        };
        let mut bits: *mut c_void = null_mut();
        let bitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if bitmap.is_null() || bits.is_null() {
            ReleaseDC(null_mut(), screen);
            return Err("无法创建离屏位图".into());
        }
        let dc = CreateCompatibleDC(screen);
        let old = SelectObject(dc, bitmap);
        let fonts = Fonts::new();
        painter::paint_screenshot(
            dc,
            &fonts,
            &page.document,
            &page.layout,
            &page.images,
            width,
            height,
            url,
            &page.status,
        );
        let bytes = (width as usize) * (height as usize) * 4;
        let mut file = std::fs::File::create(path).map_err(|error| format!("无法写入 {path}：{error}"))?;
        let mut header = Vec::with_capacity(54);
        header.extend_from_slice(b"BM");
        header.extend_from_slice(&((54 + bytes) as u32).to_le_bytes());
        header.extend_from_slice(&[0, 0, 0, 0]);
        header.extend_from_slice(&54u32.to_le_bytes());
        header.extend_from_slice(&40u32.to_le_bytes());
        header.extend_from_slice(&width.to_le_bytes());
        header.extend_from_slice(&height.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&32u16.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&(bytes as u32).to_le_bytes());
        header.extend_from_slice(&2835i32.to_le_bytes());
        header.extend_from_slice(&2835i32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(&0u32.to_le_bytes());
        file.write_all(&header)
            .map_err(|error| format!("无法写入 {path}：{error}"))?;
        let pixels = core::slice::from_raw_parts(bits as *const u8, bytes);
        file.write_all(pixels)
            .map_err(|error| format!("无法写入 {path}：{error}"))?;
        SelectObject(dc, old);
        DeleteDC(dc);
        DeleteObject(bitmap as HGDIOBJ);
        ReleaseDC(null_mut(), screen);
    }
    Ok(format!(
        "saved {path} {width}x{height} status={} runs={} truncated={}",
        page.status,
        page.layout.run_count(),
        page.layout.truncated()
    ))
}
