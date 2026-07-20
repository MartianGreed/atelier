pub mod clipboard;
pub mod dashboard;
pub mod new_session;
pub mod pane;
pub mod session;
pub mod text;
pub mod textbuf;
pub mod widgets;

use ratatui::style::{Color, Modifier, Style};

/// `fg` on `bg`.
pub fn st(fg: Color, bg: Color) -> Style {
    Style::default().fg(fg).bg(bg)
}

/// `fg` on `bg`, bold.
pub fn stb(fg: Color, bg: Color) -> Style {
    st(fg, bg).add_modifier(Modifier::BOLD)
}

/// Just a background, no foreground — used for padding cells.
pub fn bg_only(bg: Color) -> Style {
    Style::default().bg(bg)
}
