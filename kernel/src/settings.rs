//! Desktop settings that outlive a boot: the colour scheme and the accent slot.
//!
//! One small text file on the data volume. The volume commits its metadata block
//! alternately and reads back the highest valid sequence, so an interrupted
//! write leaves the previous settings addressable instead of a half-written
//! file. Both values are applied before the session starts, so the first frame
//! already uses the scheme the user chose last time.

use core::fmt::{self, Write};

use vantheor_serial::SerialPort;

use crate::sync::IrqLock;

/// File on the data volume holding the settings.
const PATH: &[u8] = b"/home/settings";
/// `theme=light\naccent=2\n` needs far less, but a fixed size keeps the file a
/// single small read and lets a future key be added without another buffer.
const MAX_BYTES: usize = 128;

/// What the last load or save left in effect, for the boot log and tests.
struct Loaded {
    theme_light: bool,
    accent: usize,
    bytes: usize,
}

static LOADED: IrqLock<Loaded> = IrqLock::new(Loaded {
    theme_light: false,
    accent: 0,
    bytes: 0,
});

/// Reads the settings file, applies both values and logs what was used.
///
/// A missing file is not an error: the compiled defaults stay in effect, which
/// is the state a first boot should start from.
pub fn init(serial: &mut SerialPort) {
    let mut buffer = [0u8; MAX_BYTES];
    let read = crate::persist::volume_read(PATH, &mut buffer).unwrap_or(0);
    let text = core::str::from_utf8(&buffer[..read]).unwrap_or("");
    let mut theme_light = crate::gfx::theme_is_light();
    let mut accent = crate::apps::accent_index();
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("theme=") {
            theme_light = value.trim().eq_ignore_ascii_case("light");
        } else if let Some(value) = line.strip_prefix("accent=") {
            if let Ok(index) = value.trim().parse::<usize>() {
                accent = index;
            }
        }
    }
    crate::gfx::set_theme(theme_light);
    crate::apps::set_accent_index(accent);
    {
        let mut loaded = LOADED.lock();
        loaded.theme_light = theme_light;
        loaded.accent = accent;
        loaded.bytes = read;
    }
    let _ = writeln!(
        serial,
        "VANTHEOR settings: loaded theme={} accent={} bytes={} path=/home/settings",
        if theme_light { "light" } else { "dark" },
        accent,
        read
    );
}

/// Writes the active scheme and accent back to the volume after a change.
///
/// Both values are read from statics rather than the application state lock:
/// the callers already hold that lock, and taking it again would deadlock.
pub fn persist(reason: &str) -> bool {
    // The boot self-test presses the same keys; its probes must not replace the
    // settings the next boot should load.
    if crate::apps::selftest_active() {
        return true;
    }
    let theme_light = crate::gfx::theme_is_light();
    let accent = crate::apps::accent_index();
    let mut bytes = [0u8; MAX_BYTES];
    let (len, formatted) = {
        let mut out = Buffer {
            bytes: &mut bytes,
            len: 0,
        };
        let formatted = write!(
            out,
            "theme={}\naccent={}\n",
            if theme_light { "light" } else { "dark" },
            accent
        );
        (out.len, formatted)
    };
    let saved = formatted.is_ok() && crate::persist::volume_write(PATH, &bytes[..len]).is_ok();
    {
        let mut loaded = LOADED.lock();
        loaded.theme_light = theme_light;
        loaded.accent = accent;
        if saved {
            loaded.bytes = len;
        }
    }
    {
        let _guard = crate::sync::SERIAL_LOCK.lock();
        let mut serial = unsafe { SerialPort::com1() };
        let _ = writeln!(
            serial,
            "VANTHEOR settings: saved theme={} accent={} bytes={} reason={reason} status={}",
            if theme_light { "light" } else { "dark" },
            accent,
            len,
            if saved { "ok" } else { "failed" }
        );
    }
    saved
}

/// Fixed-size writer so formatting a few keys does not need an allocator.
struct Buffer<'a> {
    bytes: &'a mut [u8],
    len: usize,
}

impl fmt::Write for Buffer<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let bytes = text.as_bytes();
        let len = bytes.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + len].copy_from_slice(&bytes[..len]);
        self.len += len;
        Ok(())
    }
}
