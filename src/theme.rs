//! Palette and glyph set. Values ported verbatim from the Zig `theme.zig`.

use ratatui::style::Color;

const fn rgb(hex: u32) -> Color {
    Color::Rgb(
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
    )
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub bg: Color,
    pub surface: Color,
    pub surface_select: Color,
    pub border: Color,
    pub text: Color,
    pub muted: Color,
    pub dim: Color,
    pub label: Color,
    pub inactive: Color,
    pub live: Color,
    pub warn: Color,
    pub err: Color,
    pub accent_purple: Color,
    pub diff_add: Color,
    pub new_badge: Color,
    pub terminal_bg: Color,
    pub terminal_border: Color,
    pub code_bg: Color,
    pub inline_code_bg: Color,
    pub quote_bg: Color,
    pub quote_border: Color,
}

pub const DEFAULT: Palette = Palette {
    bg: rgb(0x0E0E12),
    surface: rgb(0x17171C),
    surface_select: rgb(0x1C1C22),
    border: rgb(0x26262C),
    text: rgb(0xF5F2EC),
    muted: rgb(0xA29D90),
    dim: rgb(0x8A8578),
    label: rgb(0x605C54),
    inactive: rgb(0x444147),
    live: rgb(0x2ED07B),
    warn: rgb(0xF59E0B),
    err: rgb(0xEF4444),
    accent_purple: rgb(0xB14DFF),
    diff_add: rgb(0x4ADE80),
    new_badge: rgb(0xFBBF24),
    terminal_bg: rgb(0x050508),
    terminal_border: rgb(0x1A1A22),
    code_bg: rgb(0x0B0C11),
    inline_code_bg: rgb(0x22252E),
    quote_bg: rgb(0x121418),
    quote_border: rgb(0x4B5563),
};

/// Glyph set. The Zig version defined an ASCII fallback but never consulted it —
/// screens hardcoded the unicode literals. Here every screen goes through
/// [`Glyphs`] so the fallback actually works.
#[derive(Clone, Copy, Debug)]
pub struct Glyphs {
    pub dot_filled: &'static str,
    pub dot_outline: &'static str,
    pub check: &'static str,
    pub chevron_down: &'static str,
    pub chevron_right: &'static str,
    pub arrow_right: &'static str,
    pub enter_key: &'static str,
    pub cmd_key: &'static str,
    pub bullet: &'static str,
}

pub const UNICODE_GLYPHS: Glyphs = Glyphs {
    dot_filled: "●",
    dot_outline: "○",
    check: "✓",
    chevron_down: "▾",
    chevron_right: "›",
    arrow_right: "→",
    enter_key: "↵",
    cmd_key: "⌘",
    bullet: "·",
};

/// Palette + glyph set, threaded through every draw call.
#[derive(Clone, Copy, Debug)]
pub struct Skin {
    pub p: Palette,
    pub g: Glyphs,
}

pub const DEFAULT_SKIN: Skin = Skin {
    p: DEFAULT,
    g: UNICODE_GLYPHS,
};

pub const ASCII_GLYPHS: Glyphs = Glyphs {
    dot_filled: "*",
    dot_outline: "o",
    check: "v",
    chevron_down: "v",
    chevron_right: ">",
    arrow_right: "->",
    enter_key: "<CR>",
    cmd_key: "Ctrl",
    bullet: ".",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_values_match_zig() {
        assert_eq!(DEFAULT.bg, Color::Rgb(14, 14, 18));
        assert_eq!(DEFAULT.text, Color::Rgb(245, 242, 236));
        assert_eq!(DEFAULT.live, Color::Rgb(46, 208, 123));
        assert_eq!(DEFAULT.warn, Color::Rgb(245, 158, 11));
        assert_eq!(DEFAULT.err, Color::Rgb(239, 68, 68));
        assert_eq!(DEFAULT.accent_purple, Color::Rgb(177, 77, 255));
        assert_eq!(DEFAULT.diff_add, Color::Rgb(74, 222, 128));
    }
}
