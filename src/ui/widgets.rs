//! Reusable drawing helpers. Ports `widgets.zig`.

use ratatui::style::{Color, Style};
use ratatui::text::Span;

use super::pane::Pane;
use crate::key::{Code, Key};

/// TL, H, TR, V, BR, BL — the rounded box drawing set.
pub const BOX_ROUNDED: [&str; 6] = ["╭", "─", "╮", "│", "╯", "╰"];

pub fn fill_bg(pane: &mut Pane<'_>, bg: Color) {
    pane.fill(Style::default().bg(bg));
}

/// A rounded border around the pane edge. The interior is left untouched —
/// callers `fill_bg` first, then border, then content.
pub fn rounded_border(pane: &mut Pane<'_>, fg: Color, bg: Color) {
    let (w, h) = (pane.width(), pane.height());
    if w < 2 || h < 2 {
        return;
    }
    let style = Style::default().fg(fg).bg(bg);
    pane.write_cell(0, 0, BOX_ROUNDED[0], style);
    pane.write_cell(w - 1, 0, BOX_ROUNDED[2], style);
    pane.write_cell(0, h - 1, BOX_ROUNDED[5], style);
    pane.write_cell(w - 1, h - 1, BOX_ROUNDED[4], style);
    let mut i = 1;
    while i + 1 < w {
        pane.write_cell(i, 0, BOX_ROUNDED[1], style);
        pane.write_cell(i, h - 1, BOX_ROUNDED[1], style);
        i += 1;
    }
    let mut i = 1;
    while i + 1 < h {
        pane.write_cell(0, i, BOX_ROUNDED[3], style);
        pane.write_cell(w - 1, i, BOX_ROUNDED[3], style);
        i += 1;
    }
}

/// A horizontal rule spanning the full pane width at `row`.
pub fn hline(pane: &mut Pane<'_>, row: u16, fg: Color, bg: Color) {
    if row >= pane.height() {
        return;
    }
    let style = Style::default().fg(fg).bg(bg);
    for x in 0..pane.width() {
        pane.write_cell(x, row, BOX_ROUNDED[1], style);
    }
}

/// The `"● "` status dot used across every screen.
pub fn dot_span<'a>(glyph: &'a str, color: Color, bg: Color) -> Span<'a> {
    Span::styled(glyph, Style::default().fg(color).bg(bg))
}

/// Does the composer/text input consume this key?
///
/// Screens call this before global shortcuts so that typing wins over
/// single-letter bindings. Ports `widgets.textInputOwnsKey` (`widgets.zig:98`).
pub fn text_input_owns_key(key: &Key) -> bool {
    // Editing and motion keys the input widget handles.
    let editing = key.is(Code::Backspace)
        || key.is(Code::Delete)
        || key.is_ctrl('d')
        || key.is(Code::Left)
        || key.is_ctrl('b')
        || key.is(Code::Right)
        || key.is_ctrl('f')
        || key.is_ctrl('a')
        || key.is(Code::Home)
        || key.is_ctrl('e')
        || key.is(Code::End)
        || key.is_ctrl('k')
        || key.is_ctrl('u')
        || key.is_alt('b')
        || key.matches(Code::Left, crate::key::Mods::alt())
        || key.is_alt('f')
        || key.matches(Code::Right, crate::key::Mods::alt())
        || key.matches(Code::Backspace, crate::key::Mods::alt())
        || key.is_ctrl('w')
        || key.is_alt('d');
    if editing {
        return true;
    }
    // Any plain printable keystroke. Note alt is *not* disqualifying here,
    // matching the Zig predicate.
    key.text.is_some() && !key.mods.ctrl
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Mods;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    fn row_text(buf: &Buffer, row: u16) -> String {
        (0..buf.area.width)
            .map(|x| buf.cell((x, row)).unwrap().symbol().to_string())
            .collect()
    }

    #[test]
    fn rounded_border_draws_corners_and_edges() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 3));
        {
            let mut p = Pane::new(&mut buf, Rect::new(0, 0, 4, 3));
            rounded_border(&mut p, Color::White, Color::Black);
        }
        assert_eq!(row_text(&buf, 0), "╭──╮");
        assert_eq!(row_text(&buf, 1), "│  │");
        assert_eq!(row_text(&buf, 2), "╰──╯");
    }

    #[test]
    fn rounded_border_is_a_noop_when_too_small() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 1));
        {
            let mut p = Pane::new(&mut buf, Rect::new(0, 0, 1, 1));
            rounded_border(&mut p, Color::White, Color::Black);
        }
        assert_eq!(row_text(&buf, 0), " ");
    }

    #[test]
    fn hline_spans_the_full_width() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 3, 2));
        {
            let mut p = Pane::new(&mut buf, Rect::new(0, 0, 3, 2));
            hline(&mut p, 1, Color::White, Color::Black);
        }
        assert_eq!(row_text(&buf, 1), "───");
    }

    #[test]
    fn text_input_claims_typing_and_editing_keys() {
        assert!(text_input_owns_key(&Key::ch('q')));
        assert!(text_input_owns_key(&Key::ch('?')));
        assert!(text_input_owns_key(&Key::new(Code::Backspace, Mods::NONE)));
        assert!(text_input_owns_key(&Key::new(Code::Char('w'), Mods::ctrl())));
        assert!(text_input_owns_key(&Key::new(Code::Char('d'), Mods::alt())));
    }

    #[test]
    fn text_input_does_not_claim_app_shortcuts() {
        assert!(!text_input_owns_key(&Key::new(Code::Char('n'), Mods::ctrl())));
        assert!(!text_input_owns_key(&Key::new(Code::Escape, Mods::NONE)));
        assert!(!text_input_owns_key(&Key::new(Code::Enter, Mods::NONE)));
        assert!(!text_input_owns_key(&Key::new(Code::Tab, Mods::NONE)));
    }
}
