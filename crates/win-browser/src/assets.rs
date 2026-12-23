//! Image cache: downloads each `<img src>` once per session, keeps the encoded
//! bytes for the layout engine and writes a temp file the GDI+ painter opens.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

struct Entry {
    data: &'static [u8],
    file: Option<String>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if let Some(file) = self.file.as_deref() {
            let _ = std::fs::remove_file(Path::new(file));
        }
    }
}

thread_local! {
    static CACHE: RefCell<HashMap<String, Entry>> = RefCell::new(HashMap::new());
}

// Image slices are retained by document layouts. Limit their session-wide budget.
const MAX_CACHE_ENTRIES: usize = 64;
static NEXT_IMAGE: AtomicU64 = AtomicU64::new(0);

fn write_temp(bytes: &[u8], extension: &str) -> Option<String> {
    let image = NEXT_IMAGE.fetch_add(1, Ordering::Relaxed);
    let process = std::process::id();
    let path = std::env::temp_dir().join(format!("vantheor-{process}-{image}.{extension}"));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&path).ok()?;
    if file.write_all(bytes).is_err() {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(path.to_string_lossy().into_owned())
}

/// Returns the encoded bytes and the temp file path (when one could be
/// written) for the image at `url`. Unsupported or failed downloads yield
/// `None`, and the painter keeps its placeholder box.
pub fn load(origin: &str, url: &str) -> Option<(&'static [u8], Option<String>)> {
    let target = vantheor_http::parse_url(url).ok()?;
    if !crate::fetch::same_origin(origin, &target) {
        return None;
    }
    let cached = CACHE.with(|cache| {
        cache
            .borrow()
            .get(url)
            .map(|entry| (entry.data, entry.file.clone()))
    });
    if cached.is_some() {
        return cached;
    }
    if CACHE.with(|cache| cache.borrow().len() >= MAX_CACHE_ENTRIES) {
        return None;
    }
    let bytes = crate::fetch::fetch_resource(origin, url).ok()?;
    let (_width, _height, format) = vantheor_browser::image::dimensions(&bytes)?;
    let leaked: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    let file = write_temp(leaked, format.name());
    CACHE.with(|cache| {
        cache.borrow_mut().insert(
            url.to_string(),
            Entry {
                data: leaked,
                file: file.clone(),
            },
        );
    });
    Some((leaked, file))
}
