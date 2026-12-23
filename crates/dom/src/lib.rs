//! A `no_std` live DOM tree for `vantheor-js`.
//!
//! The Windows shell (`crates/win-browser`) and the kernel browser
//! (`kernel/src/browser_script.rs`) both build a DOM from fetched HTML, run
//! page scripts against it and serialize the tree back to HTML for layout.
//!
//! * [`dom`] holds tree operations, the tolerant HTML parser, the serializer,
//!   the CSS-subset selector matcher, event dispatch and URL resolution.
//! * [`api`] exposes nodes to JavaScript (`document`, element methods,
//!   `document.write`, events, queries).
//! * [`props`] holds property accessors (`id`, `className`, `value`,
//!   `textContent`, `innerHTML`, `children`, `document.cookie`, ...).
//!
//! Cookie access is injected by the host through [`set_cookie_hooks`], so the
//! kernel (no cookie jar) and the Windows shell (session jar) share the same
//! DOM code without either depending on the other.

#![no_std]

extern crate alloc;

pub mod api;
pub mod dom;
pub mod props;

pub use dom::resolve;

use alloc::string::String;
use core::sync::atomic::{AtomicUsize, Ordering};

static COOKIE_GET: AtomicUsize = AtomicUsize::new(0);
static COOKIE_SET: AtomicUsize = AtomicUsize::new(0);

/// Installs the host's `document.cookie` reader/writer.
pub fn set_cookie_hooks(get: fn(&str) -> String, set: fn(&str, &str)) {
    COOKIE_GET.store(get as usize, Ordering::Relaxed);
    COOKIE_SET.store(set as usize, Ordering::Relaxed);
}

pub fn cookie_for(url: &str) -> String {
    let pointer = COOKIE_GET.load(Ordering::Relaxed);
    if pointer == 0 {
        return String::new();
    }
    // SAFETY: only function pointers installed by `set_cookie_hooks` are stored.
    let function: fn(&str) -> String = unsafe { core::mem::transmute(pointer) };
    function(url)
}

pub fn store_cookie(url: &str, text: &str) {
    let pointer = COOKIE_SET.load(Ordering::Relaxed);
    if pointer == 0 {
        return;
    }
    // SAFETY: only function pointers installed by `set_cookie_hooks` are stored.
    let function: fn(&str, &str) = unsafe { core::mem::transmute(pointer) };
    function(url, text);
}
