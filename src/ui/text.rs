//! Text measurement and clipping.
//!
//! The Zig sources mix three notions of "width" and the difference is
//! load-bearing:
//!
//! * [`clip_codepoints`] — one column per codepoint, regardless of the real
//!   display width. `session.zig:1107` works this way and its behavior is
//!   pinned by tests (`"sqlv — SQLite viewer"` at 6 → `"sqlv —"`). The
//!   dashboard's same-named helper sliced raw *bytes*, which is identical for
//!   ASCII and would panic in Rust on a char boundary, so both callers share
//!   this implementation.
//! * [`width`] — true display columns via `unicode-width`. Used for the
//!   right-aligned clusters that the Zig version measured with `.len()`
//!   (byte length), which pushed them 2–4 columns off whenever a multibyte
//!   glyph like `●`, `→` or `↵` was involved.
//! * [`truncate_to_width`] — display-column-aware truncation.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Display width in terminal columns.
pub fn width(text: &str) -> u16 {
    UnicodeWidthStr::width(text).min(u16::MAX as usize) as u16
}

/// Display width of a slice of pieces.
pub fn width_of_all<'a>(parts: impl IntoIterator<Item = &'a str>) -> u16 {
    parts.into_iter().map(width).fold(0u16, u16::saturating_add)
}

/// Clip to at most `max` codepoints (one column per codepoint).
///
/// This is deliberately *not* display-width aware — see the module docs.
pub fn clip_codepoints(text: &str, max: u16) -> &str {
    let max = max as usize;
    match text.char_indices().nth(max) {
        Some((idx, _)) => &text[..idx],
        None => text,
    }
}

/// Number of codepoints, saturating at `u16::MAX`.
pub fn codepoint_count(text: &str) -> u16 {
    text.chars().count().min(u16::MAX as usize) as u16
}

/// Truncate to at most `max` display columns, never splitting a grapheme.
pub fn truncate_to_width(text: &str, max: u16) -> &str {
    if width(text) <= max {
        return text;
    }
    let mut used = 0u16;
    let mut end = 0usize;
    for (idx, g) in text.grapheme_indices(true) {
        let w = width(g);
        if used + w > max {
            end = idx;
            return &text[..end];
        }
        used += w;
        end = idx + g.len();
    }
    &text[..end]
}

/// Collapse every run of whitespace into a single space and trim the result.
///
/// Ports `normalizeSingleLine` (`session.zig:1379`).
pub fn normalize_single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

/// Trim the ASCII whitespace set the Zig code used as a cutset: `" \t\r\n"`.
///
/// Note this is *narrower* than Rust's `str::trim` (no vertical tab, form feed,
/// or unicode whitespace), matching `std.mem.trim(u8, s, " \t\r\n")`.
pub fn trim_ascii_ws(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\r', '\n'])
}

pub fn trim_ascii_ws_start(text: &str) -> &str {
    text.trim_start_matches([' ', '\t', '\r', '\n'])
}

pub fn trim_ascii_ws_end(text: &str) -> &str {
    text.trim_end_matches([' ', '\t', '\r', '\n'])
}

/// Humanize a token count: `999`, `12k`, `1.2M`.
///
/// Shared by the dashboard's stat card and the session header so a count reads
/// the same on both screens.
pub fn tokens_format(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}k", n / 1000)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_codepoints_counts_codepoints_not_bytes() {
        // Pinned by session.zig:6269.
        assert_eq!(clip_codepoints("sqlv — SQLite viewer", 6), "sqlv —");
        // Pinned by dashboard.zig:6269-equivalent.
        assert_eq!(clip_codepoints("abcdef", 3), "abc");
        assert_eq!(clip_codepoints("abc", 8), "abc");
        assert_eq!(clip_codepoints("", 4), "");
    }

    #[test]
    fn width_uses_display_columns() {
        assert_eq!(width("abc"), 3);
        assert_eq!(width("●"), 1);
        assert_eq!(width("→"), 1);
        // The Zig version measured these as 3 bytes each, hence the 2-column drift.
        assert_eq!(width("● "), 2);
        assert_eq!(width("View all → "), 11);
    }

    #[test]
    fn truncate_to_width_never_splits_a_grapheme() {
        assert_eq!(truncate_to_width("abcdef", 3), "abc");
        assert_eq!(truncate_to_width("a→c", 2), "a→");
        assert_eq!(truncate_to_width("abc", 9), "abc");
    }

    #[test]
    fn normalize_single_line_collapses_runs() {
        assert_eq!(normalize_single_line("  a\n\n b\tc  "), "a b c");
        assert_eq!(normalize_single_line("   "), "");
    }

    #[test]
    fn trim_uses_the_zig_cutset() {
        assert_eq!(trim_ascii_ws("  /clear\n"), "/clear");
        // Vertical tab is *not* in the cutset.
        assert_eq!(trim_ascii_ws("\x0bx\x0b"), "\x0bx\x0b");
    }
}
