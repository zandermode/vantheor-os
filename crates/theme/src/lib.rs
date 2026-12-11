//! Colour schemes and contrast auditing for the VANTHEOR desktop.
//!
//! The compositor paints every surface from a [`Palette`], so both schemes are
//! complete role tables rather than deltas. This crate keeps the values and the
//! WCAG contrast maths together, which lets the host tests prove readability
//! instead of relying on visual inspection. It is `no_std` for the kernel and
//! unit-testable on the host.

#![cfg_attr(not(test), no_std)]

/// Semantic colour roles the desktop is composed from (`0xRRGGBB`).
///
/// Both schemes are complete palettes, so switching themes changes pixels
/// without touching geometry. [`DARK`] keeps the exact values the desktop
/// shipped with, which is what makes the default frame byte-identical to the
/// pre-theme compositor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Palette {
    pub wallpaper_top: u32,
    pub wallpaper_bottom: u32,
    pub accent_soft: u32,
    pub panel: u32,
    pub panel_border: u32,
    pub dock: u32,
    pub window_bg: u32,
    pub window_border: u32,
    pub title_bg: u32,
    pub text: u32,
    pub text_dim: u32,
    pub text_green: u32,
    pub sidebar: u32,
    pub shadow: u32,
    /// Terminal body, one step darker than a window body.
    pub terminal_bg: u32,
    /// Full-bleed pane behind the monitor, settings and installer text.
    pub pane_bg: u32,
    /// Editor body.
    pub editor_bg: u32,
    pub editor_keyword: u32,
    pub editor_name: u32,
    pub editor_numeral: u32,
    pub editor_string: u32,
    pub editor_remark: u32,
    pub editor_punctuation: u32,
    pub editor_error: u32,
    pub editor_gutter: u32,
    pub editor_current_line: u32,
}

/// The scheme the desktop boots with.
pub static DARK: Palette = Palette {
    wallpaper_top: 0x0a1120,
    wallpaper_bottom: 0x123a5c,
    accent_soft: 0x1b4f9c,
    panel: 0x0c1726,
    panel_border: 0x1b2a41,
    dock: 0x0e1b2c,
    window_bg: 0x0b0f16,
    window_border: 0x24344c,
    title_bg: 0x141f31,
    text: 0xe6edf5,
    text_dim: 0x8b9bb0,
    text_green: 0x7ee787,
    sidebar: 0x0e1a2b,
    shadow: 0x05080d,
    terminal_bg: 0x070b10,
    pane_bg: 0x091019,
    editor_bg: 0x0a0d14,
    editor_keyword: 0xcf8e6d,
    editor_name: 0xbcbec4,
    editor_numeral: 0x2aacb8,
    editor_string: 0x6aab73,
    editor_remark: 0x7a7e85,
    editor_punctuation: 0x9aa4b2,
    editor_error: 0xff5f57,
    editor_gutter: 0x4b5563,
    editor_current_line: 0x121b2a,
};

/// The light scheme: every role is re-picked so contrast survives the flip
/// instead of being obtained by inverting channel values.
pub static LIGHT: Palette = Palette {
    wallpaper_top: 0xdbe7f4,
    wallpaper_bottom: 0x9cc4ea,
    accent_soft: 0x9dc3ef,
    panel: 0xf3f7fc,
    panel_border: 0xc4d3e4,
    dock: 0xe7eff9,
    window_bg: 0xfcfdff,
    window_border: 0xccd9e8,
    title_bg: 0xe4ecf7,
    text: 0x16202c,
    text_dim: 0x5b6a7c,
    text_green: 0x1d7a44,
    sidebar: 0xeaf1fa,
    shadow: 0x9aa8ba,
    terminal_bg: 0xf7fafc,
    pane_bg: 0xf8fafd,
    editor_bg: 0xfbfcfe,
    editor_keyword: 0x9a4a1f,
    editor_name: 0x24292f,
    editor_numeral: 0x0b6f82,
    editor_string: 0x2f7d32,
    editor_remark: 0x6b7280,
    editor_punctuation: 0x55606e,
    editor_error: 0xc62828,
    editor_gutter: 0x9aa4b2,
    editor_current_line: 0xe8eff8,
};

/// WCAG 2.1 relative luminance of an `0xRRGGBB` colour.
///
/// Only the host tests need the maths (`core` has no `powf`), so the kernel
/// build carries the palette without the floating-point code.
#[cfg(test)]
pub fn relative_luminance(rgb: u32) -> f32 {
    fn channel(value: u32) -> f32 {
        let value = value as f32 / 255.0;
        if value <= 0.039_28 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }
    let red = channel((rgb >> 16) & 0xff);
    let green = channel((rgb >> 8) & 0xff);
    let blue = channel(rgb & 0xff);
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

/// WCAG 2.1 contrast ratio between two `0xRRGGBB` colours, from 1.0 to 21.0.
#[cfg(test)]
pub fn contrast_ratio(first: u32, second: u32) -> f32 {
    let a = relative_luminance(first);
    let b = relative_luminance(second);
    let (high, low) = if a >= b { (a, b) } else { (b, a) };
    (high + 0.05) / (low + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Surfaces that carry primary text.
    const SURFACES: [(&str, fn(&Palette) -> u32); 8] = [
        ("window_bg", |p| p.window_bg),
        ("pane_bg", |p| p.pane_bg),
        ("terminal_bg", |p| p.terminal_bg),
        ("editor_bg", |p| p.editor_bg),
        ("sidebar", |p| p.sidebar),
        ("panel", |p| p.panel),
        ("dock", |p| p.dock),
        ("title_bg", |p| p.title_bg),
    ];

    fn ratio(field: fn(&Palette) -> u32, surface: fn(&Palette) -> u32, palette: &Palette) -> f32 {
        contrast_ratio(field(palette), surface(palette))
    }

    #[test]
    fn contrast_extremes_match_the_wcag_formula() {
        assert!((contrast_ratio(0x000000, 0xffffff) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(0x123456, 0x123456) - 1.0).abs() < 0.0001);
        // Order must not matter.
        assert_eq!(
            contrast_ratio(0x0a1120, 0xe6edf5),
            contrast_ratio(0xe6edf5, 0x0a1120)
        );
    }

    #[test]
    fn body_text_meets_aa_on_every_surface() {
        for (scheme, palette) in [("dark", &DARK), ("light", &LIGHT)] {
            for (name, surface) in SURFACES {
                let value = ratio(|p| p.text, surface, palette);
                assert!(
                    value >= 4.5,
                    "{scheme}: text on {name} is {value:.2}, below the AA threshold"
                );
            }
        }
    }

    #[test]
    fn secondary_text_and_status_green_stay_readable() {
        for (scheme, palette) in [("dark", &DARK), ("light", &LIGHT)] {
            for (name, surface) in SURFACES {
                let dim = ratio(|p| p.text_dim, surface, palette);
                assert!(
                    dim >= 4.5,
                    "{scheme}: text_dim on {name} is {dim:.2}, below the AA threshold"
                );
            }
            for (name, surface) in [
                ("terminal_bg", (|p: &Palette| p.terminal_bg) as fn(&Palette) -> u32),
                ("pane_bg", |p| p.pane_bg),
                ("editor_bg", |p| p.editor_bg),
                ("panel", |p| p.panel),
                ("dock", |p| p.dock),
            ] {
                let green = ratio(|p| p.text_green, surface, palette);
                assert!(
                    green >= 4.5,
                    "{scheme}: text_green on {name} is {green:.2}, below the AA threshold"
                );
            }
        }
    }

    #[test]
    fn syntax_roles_stay_readable_on_the_editor_body() {
        for (scheme, palette) in [("dark", &DARK), ("light", &LIGHT)] {
            for (name, field) in [
                ("keyword", (|p: &Palette| p.editor_keyword) as fn(&Palette) -> u32),
                ("name", |p| p.editor_name),
                ("numeral", |p| p.editor_numeral),
                ("string", |p| p.editor_string),
                ("remark", |p| p.editor_remark),
                ("punctuation", |p| p.editor_punctuation),
                ("error", |p| p.editor_error),
            ] {
                let value = ratio(field, |p| p.editor_bg, palette);
                assert!(
                    value >= 4.5,
                    "{scheme}: {name} on the editor body is {value:.2}, below the AA threshold"
                );
            }
            // Line numbers are deliberately quiet, so they only have to stay
            // distinguishable from the body rather than readable prose.
            let gutter = ratio(|p| p.editor_gutter, |p| p.editor_bg, palette);
            assert!(
                gutter >= 2.0,
                "{scheme}: gutter on the editor body is {gutter:.2}, too faint to see"
            );
        }
    }

    #[test]
    fn the_two_schemes_are_complete_and_actually_differ() {
        assert_ne!(DARK, LIGHT);
        // The dark scheme really is the darker one, which also guards against a
        // future edit that swaps the two statics by accident.
        assert!(relative_luminance(DARK.window_bg) < relative_luminance(LIGHT.window_bg));
        assert!(relative_luminance(DARK.text) > relative_luminance(LIGHT.text));
        // Every role must move: a role equal in both schemes would silently
        // ignore the theme switch.
        for (name, dark, light) in [
            ("wallpaper_top", DARK.wallpaper_top, LIGHT.wallpaper_top),
            ("wallpaper_bottom", DARK.wallpaper_bottom, LIGHT.wallpaper_bottom),
            ("accent_soft", DARK.accent_soft, LIGHT.accent_soft),
            ("panel", DARK.panel, LIGHT.panel),
            ("panel_border", DARK.panel_border, LIGHT.panel_border),
            ("dock", DARK.dock, LIGHT.dock),
            ("window_bg", DARK.window_bg, LIGHT.window_bg),
            ("window_border", DARK.window_border, LIGHT.window_border),
            ("title_bg", DARK.title_bg, LIGHT.title_bg),
            ("text", DARK.text, LIGHT.text),
            ("text_dim", DARK.text_dim, LIGHT.text_dim),
            ("text_green", DARK.text_green, LIGHT.text_green),
            ("sidebar", DARK.sidebar, LIGHT.sidebar),
            ("shadow", DARK.shadow, LIGHT.shadow),
            ("terminal_bg", DARK.terminal_bg, LIGHT.terminal_bg),
            ("pane_bg", DARK.pane_bg, LIGHT.pane_bg),
            ("editor_bg", DARK.editor_bg, LIGHT.editor_bg),
            ("editor_keyword", DARK.editor_keyword, LIGHT.editor_keyword),
            ("editor_name", DARK.editor_name, LIGHT.editor_name),
            ("editor_numeral", DARK.editor_numeral, LIGHT.editor_numeral),
            ("editor_string", DARK.editor_string, LIGHT.editor_string),
            ("editor_remark", DARK.editor_remark, LIGHT.editor_remark),
            ("editor_punctuation", DARK.editor_punctuation, LIGHT.editor_punctuation),
            ("editor_error", DARK.editor_error, LIGHT.editor_error),
            ("editor_gutter", DARK.editor_gutter, LIGHT.editor_gutter),
            ("editor_current_line", DARK.editor_current_line, LIGHT.editor_current_line),
        ] {
            assert_ne!(dark, light, "{name} is the same in both schemes");
        }
    }
}
