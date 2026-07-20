//! A `vaxis.Window`-alike over a ratatui [`Buffer`].
//!
//! The Zig screens are ~5k lines of imperative cell painting against
//! `vaxis.Window`: carve a child region, fill it, write cells and non-wrapping
//! runs of styled text into it, and let anything out of bounds silently vanish.
//! Reproducing that contract exactly lets the screen code port constant for
//! constant instead of being redesigned into ratatui `Widget` impls.
//!
//! Semantics deliberately mirrored from vaxis:
//! * a child is clamped to its parent; it can never paint outside it
//! * every coordinate is parent-relative
//! * out-of-bounds writes are no-ops, never panics
//! * `print` does not wrap and clips at the right edge

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;

use super::text::width;

pub struct Pane<'a> {
    buf: &'a mut Buffer,
    area: Rect,
}

impl<'a> Pane<'a> {
    pub fn new(buf: &'a mut Buffer, area: Rect) -> Self {
        Self { buf, area }
    }

    pub fn width(&self) -> u16 {
        self.area.width
    }

    pub fn height(&self) -> u16 {
        self.area.height
    }

    pub fn area(&self) -> Rect {
        self.area
    }

    /// Carve a sub-region, clamped to this pane. Offsets are pane-relative.
    pub fn child(&mut self, x: u16, y: u16, w: u16, h: u16) -> Pane<'_> {
        let area = self.child_area(x, y, w, h);
        Pane {
            buf: self.buf,
            area,
        }
    }

    /// A child spanning the full remaining width/height from `(x, y)`.
    pub fn child_rest(&mut self, x: u16, y: u16) -> Pane<'_> {
        let w = self.area.width.saturating_sub(x);
        let h = self.area.height.saturating_sub(y);
        self.child(x, y, w, h)
    }

    fn child_area(&self, x: u16, y: u16, w: u16, h: u16) -> Rect {
        if x >= self.area.width || y >= self.area.height {
            return Rect::new(self.area.x, self.area.y, 0, 0);
        }
        let avail_w = self.area.width - x;
        let avail_h = self.area.height - y;
        Rect::new(
            self.area.x + x,
            self.area.y + y,
            w.min(avail_w),
            h.min(avail_h),
        )
    }

    /// Fill the whole pane with blank cells in `style`.
    pub fn fill(&mut self, style: Style) {
        for y in 0..self.area.height {
            for x in 0..self.area.width {
                self.write_cell(x, y, " ", style);
            }
        }
    }

    /// Fill a single row with blank cells in `style`.
    pub fn fill_row(&mut self, row: u16, style: Style) {
        for x in 0..self.area.width {
            self.write_cell(x, row, " ", style);
        }
    }

    /// Fill a row between `[from_x, to_x)` with blank cells.
    pub fn fill_row_range(&mut self, row: u16, from_x: u16, to_x: u16, style: Style) {
        let mut x = from_x;
        while x < to_x.min(self.area.width) {
            self.write_cell(x, row, " ", style);
            x += 1;
        }
    }

    /// Write one grapheme. Out-of-bounds is a no-op.
    pub fn write_cell(&mut self, x: u16, y: u16, symbol: &str, style: Style) {
        if x >= self.area.width || y >= self.area.height {
            return;
        }
        let abs = (self.area.x + x, self.area.y + y);
        if let Some(cell) = self.buf.cell_mut(abs) {
            cell.set_symbol(symbol);
            cell.set_style(style);
        }
        // A wide grapheme owns the following cells; blank them so the terminal
        // does not render stale content underneath it.
        let w = width(symbol);
        for extra in 1..w {
            let nx = match x.checked_add(extra) {
                Some(nx) if nx < self.area.width => nx,
                _ => break,
            };
            if let Some(cell) = self.buf.cell_mut((self.area.x + nx, self.area.y + y)) {
                cell.set_symbol("");
                cell.set_style(style);
            }
        }
    }

    /// Draw styled runs back to back starting at `(col, row)`. No wrapping;
    /// anything past the right edge is dropped. Returns the column just past
    /// the last cell written.
    pub fn print(&mut self, spans: &[Span<'_>], col: u16, row: u16) -> u16 {
        let mut x = col;
        if row >= self.area.height {
            return x;
        }
        for span in spans {
            let style = span.style;
            for g in span.content.as_ref().graphemes(true) {
                if x >= self.area.width {
                    return x;
                }
                self.write_cell(x, row, g, style);
                x = x.saturating_add(width(g).max(1));
            }
        }
        x
    }

    /// Right-align a run whose total display width is `total_w`.
    ///
    /// The Zig callers passed a byte length here; every caller in this port
    /// passes a real display width (see `ui::text`).
    pub fn print_right(&mut self, spans: &[Span<'_>], row: u16, total_w: u16) {
        let x = self.area.width.saturating_sub(total_w);
        let x = if self.area.width > total_w { x } else { 0 };
        self.print(spans, x, row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    fn buffer(w: u16, h: u16) -> Buffer {
        Buffer::empty(Rect::new(0, 0, w, h))
    }

    fn row_text(buf: &Buffer, row: u16) -> String {
        (0..buf.area.width)
            .map(|x| buf.cell((x, row)).unwrap().symbol().to_string())
            .collect()
    }

    #[test]
    fn child_is_clamped_to_parent() {
        let mut buf = buffer(10, 4);
        let mut root = Pane::new(&mut buf, Rect::new(0, 0, 10, 4));
        let child = root.child(8, 3, 10, 10);
        assert_eq!(child.width(), 2);
        assert_eq!(child.height(), 1);
    }

    #[test]
    fn child_beyond_parent_is_empty_not_panicking() {
        let mut buf = buffer(10, 4);
        let mut root = Pane::new(&mut buf, Rect::new(0, 0, 10, 4));
        let child = root.child(20, 20, 5, 5);
        assert_eq!(child.width(), 0);
        assert_eq!(child.height(), 0);
    }

    #[test]
    fn writes_outside_the_pane_are_dropped() {
        let mut buf = buffer(6, 2);
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, 6, 2));
            root.write_cell(99, 0, "x", Style::default());
            root.write_cell(0, 99, "y", Style::default());
            root.write_cell(1, 1, "z", Style::default());
        }
        assert_eq!(row_text(&buf, 1), " z    ");
    }

    #[test]
    fn print_clips_at_the_right_edge() {
        let mut buf = buffer(6, 1);
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, 6, 1));
            root.print(&[Span::raw("abcdefghij")], 2, 0);
        }
        assert_eq!(row_text(&buf, 0), "  abcd");
    }

    #[test]
    fn print_applies_per_span_styles() {
        let mut buf = buffer(4, 1);
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, 4, 1));
            root.print(
                &[
                    Span::styled("ab", Style::default().fg(Color::Red)),
                    Span::styled("cd", Style::default().fg(Color::Blue)),
                ],
                0,
                0,
            );
        }
        assert_eq!(buf.cell((0, 0)).unwrap().fg, Color::Red);
        assert_eq!(buf.cell((2, 0)).unwrap().fg, Color::Blue);
    }

    #[test]
    fn child_coordinates_are_parent_relative() {
        let mut buf = buffer(8, 3);
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, 8, 3));
            let mut child = root.child(3, 1, 4, 2);
            child.write_cell(0, 0, "#", Style::default());
        }
        assert_eq!(row_text(&buf, 1), "   #    ");
    }

    #[test]
    fn print_right_aligns_by_total_width() {
        let mut buf = buffer(10, 1);
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, 10, 1));
            root.print_right(&[Span::raw("abc")], 0, 3);
        }
        assert_eq!(row_text(&buf, 0), "       abc");
    }

    #[test]
    fn print_right_clamps_when_wider_than_the_pane() {
        let mut buf = buffer(4, 1);
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, 4, 1));
            root.print_right(&[Span::raw("abcdef")], 0, 6);
        }
        assert_eq!(row_text(&buf, 0), "abcd");
    }

    #[test]
    fn fill_paints_the_whole_pane() {
        let mut buf = buffer(3, 2);
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, 3, 2));
            let mut child = root.child(1, 0, 2, 2);
            child.fill(Style::default().bg(Color::Red));
        }
        assert_eq!(buf.cell((0, 0)).unwrap().bg, Color::Reset);
        assert_eq!(buf.cell((1, 0)).unwrap().bg, Color::Red);
        assert_eq!(buf.cell((2, 1)).unwrap().bg, Color::Red);
    }
}
