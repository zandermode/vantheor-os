//! The Vantheor browser as a Windows program.
//!
//! The kernel's browser is not a Windows executable: the layout engine is a
//! crate, but the window, the glyph blitting and the network stack live inside
//! the kernel. This binary is the host side of the same design — it reuses
//! `vantheor-browser` for parsing and layout, `vantheor-http` for the request
//! and the response head, and `vantheor-tls` with `vantheor-x509::roots::ROOTS`
//! for HTTPS, so a page is laid out and a certificate is judged by exactly the
//! code the kernel runs. What is new here is the shell around it: a Win32
//! window, GDI drawing and `std::net` sockets.
//!
//! Differences from the kernel, stated rather than hidden: glyphs are Windows
//! fonts drawn into GDI cells instead of the framebuffer bitmap font (the run
//! positions and the per-character advances still come from the layout engine,
//! so wrapping is identical); the address bar is ASCII-only because no IME is
//! wired up; images are placeholders because this port does not fetch
//! subresources; index scrolling, links, `Alt+Left`/`Alt+Right` history,
//! `Ctrl+L`, `F5` and `Ctrl+Q` work.
//!
//! `<script>` elements run in `vantheor-js` (the same engine crate the kernel
//! can embed): inline and same-page `src` scripts execute in order, share one
//! engine, and `document.write` output replaces the script element before
//! layout. `document.title`, `document.URL`, `location.href` and `console` are
//! available; there is no DOM tree, so `getElementById` / `querySelector`
//! return `null`.
//!
//! `--shot page.bmp URL` lays a page out offscreen and writes it as a bitmap,
//! which is how the port is checked without a window. `--js file.js` or
//! `--eval "code"` runs a script in the console and prints its output.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{SystemTime, UNIX_EPOCH};

use vantheor_browser::Layout;
use vantheor_js::Engine;
use vantheor_theme::DARK;

mod ffi;
mod fetch;
mod painter;
mod scripts;
mod window;

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let Some(position) = arguments
        .iter()
        .position(|value| value == "--js" || value == "--eval")
    {
        let is_file = arguments[position] == "--js";
        let argument = arguments.get(position + 1).cloned().unwrap_or_default();
        let source = if is_file {
            match std::fs::read_to_string(&argument) {
                Ok(text) => text,
                Err(error) => {
                    eprintln!("vantheor-browse: 无法读取 {}：{error}", argument);
                    std::process::exit(1);
                }
            }
        } else {
            argument.clone()
        };
        let label = if is_file { argument.as_str() } else { "<eval>" };
        let mut engine = Engine::new();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as f64)
            .unwrap_or(0.0);
        engine.set_clock(Box::new(move || now));
        match engine.eval_named(&source, label) {
            Ok(value) => {
                for line in engine.take_output() {
                    println!("{line}");
                }
                if let Ok(text) = engine.vm_mut().to_string(&value) {
                    if text != "undefined" {
                        println!("=> {text}");
                    }
                }
            }
            Err(error) => {
                for line in engine.take_output() {
                    println!("{line}");
                }
                eprintln!("vantheor-browse: {}", error.message());
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(position) = arguments.iter().position(|value| value == "--shot") {
        let path = arguments.get(position + 1).cloned().unwrap_or_else(|| "page.bmp".into());
        let url = arguments.get(position + 2).cloned().unwrap_or_else(|| "about:home".into());
        match window::shot(&path, &url) {
            Ok(note) => println!("{note}"),
            Err(error) => {
                eprintln!("vantheor-browse: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    let url = arguments
        .iter()
        .find(|value| !value.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| "about:home".into());
    if let Err(error) = window::run(&url) {
        ffi::error_box("Vantheor", &error);
    }
}

/// Everything one navigation produced: the parsed document, its layout and the
/// status line shown under it.
pub struct Page {
    pub document: vantheor_browser::Document,
    pub layout: Box<Layout>,
    pub status: String,
}

/// The address bar's own `about:` pages, so the program is useful before the
/// network is up and so the key bindings are discoverable.
pub const HOME_PAGE: &str = "<h1>Vantheor 浏览器</h1>\
<p>这是内核里那套浏览器引擎的 Windows 外壳：同一份 HTML 解析、同一套布局、\
同一套 TLS 1.3 与 Mozilla 根库验链，只是窗口和字体换成了 Win32/GDI。</p>\
<h2>用法</h2>\
<p>地址栏输入网址后回车。示例：</p>\
<p><code>https://www.qq.com/</code></p>\
<p><code>https://www.wikipedia.org/</code></p>\
<p><code>https://news.ycombinator.com/</code></p>\
<h2>快捷键</h2>\
<p>Ctrl+L 聚焦地址栏，Enter 打开，Esc 取消；Alt+Left / Alt+Right 后退前进；\
F5 重新加载；PgUp / PgDn / Home / End 滚动；鼠标点链接；Ctrl+Q 退出。</p>\
<h2>JavaScript</h2>\
<p>页面里的 &lt;script&gt; 由内置的 vantheor-js 引擎执行：支持闭包、原型、类、\
异常、模板字符串、正则、JSON、Map/Set 与常用内建方法；document.write 会把\
输出写回脚本所在位置，document.title 可以改窗口标题，console 输出显示在页面末尾。</p>\
<h2>边界</h2>\
<p>只支持 TLS 1.3（baidu.com 只开 1.2，会失败）；没有 DOM 树（getElementById 返回 null）；\
没有 CSS 动画、Web 字体与图片子资源；正文截到 2 KiB、图片是占位框。\
命令行用 <code>--eval '1+2'</code> 或 <code>--js 文件.js</code> 可以直接跑脚本。</p>";

/// The time the certificate windows are judged against.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Thirty-two bytes for the ClientHello.
///
/// The kernel fills this from its entropy pool; here the operating system's hash
/// randomizer is the seed, mixed with the clock and the process id. It is as
/// unpredictable as the OS keeps that seed, and the code says so rather than
/// pretending to be a CSPRNG.
pub fn random_bytes() -> [u8; 32] {
    let mut out = [0u8; 32];
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    for (index, chunk) in out.chunks_mut(8).enumerate() {
        let state = RandomState::new();
        let mut hasher = state.build_hasher();
        hasher.write_usize(index);
        hasher.write_u128(nanos);
        hasher.write_u32(std::process::id());
        chunk.copy_from_slice(&hasher.finish().to_le_bytes()[..chunk.len()]);
    }
    out
}

/// A `vantheor_tls::Stream` on top of `std::net::TcpStream`.
pub struct HostStream {
    pub socket: TcpStream,
}

impl vantheor_tls::Stream for HostStream {
    fn send(&mut self, bytes: &[u8]) -> bool {
        self.socket.write_all(bytes).is_ok() && self.socket.flush().is_ok()
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        match self.socket.read(out) {
            Ok(0) => None,
            Ok(count) => Some(count),
            // A timeout or a reset ends the record loop; the caller decides
            // whether the bytes it already has are enough.
            Err(_) => None,
        }
    }
}

thread_local! {
    /// The window's state. Only the window thread touches it, and no handler
    /// re-enters through the message pump while borrowing, so `RefCell` is
    /// enough; it keeps the handlers ordinary safe Rust.
    static WINDOW: RefCell<Option<Box<window::App>>> = const { RefCell::new(None) };
}

/// Runs `body` with the window state.
pub fn with_app<R>(body: impl FnOnce(&mut window::App) -> R) -> Option<R> {
    WINDOW.with(|cell| cell.borrow_mut().as_mut().map(|app| body(app)))
}

/// Installs the window state; called once from the window procedure's create.
pub fn set_app(app: Box<window::App>) {
    WINDOW.with(|cell| *cell.borrow_mut() = Some(app));
}

/// Drops the window state when the window is destroyed.
pub fn clear_app() {
    WINDOW.with(|cell| *cell.borrow_mut() = None);
}

/// The palette the page is painted with, matching the kernel's dark desktop.
pub fn palette() -> vantheor_theme::Palette {
    DARK
}

/// Link, caret and bullet colour: the kernel's first accent slot
/// (`apps::ACCENTS[0]`), which is what its browser window passes to the
/// painter. The palette's `accent_soft` is a panel tint, not a text colour.
pub fn accent() -> u32 {
    0x2f81f7
}
