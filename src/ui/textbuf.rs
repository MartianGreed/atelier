//! An editable text buffer with a cursor.
//!
//! Replaces `vaxis.TextInput`'s gap buffer. The Zig code reads the two halves
//! either side of the cursor (`firstHalf()` / `secondHalf()`) all over the
//! rendering paths, so that shape is preserved: [`TextBuf::before`] and
//! [`TextBuf::after`] are the direct equivalents.
//!
//! The editing key set matches `widgets.textInputOwnsKey` exactly — anything
//! that predicate claims must be handled here, or the key would be swallowed
//! with no effect.

use unicode_segmentation::UnicodeSegmentation;

use crate::key::{Code, Key, Mods};

#[derive(Clone, Debug, Default)]
pub struct TextBuf {
    text: String,
    /// Byte offset of the cursor; always on a grapheme boundary.
    cursor: usize,
}

impl TextBuf {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_str(s: &str) -> Self {
        Self {
            cursor: s.len(),
            text: s.to_string(),
        }
    }

    /// Text before the cursor (vaxis `firstHalf`).
    pub fn before(&self) -> &str {
        &self.text[..self.cursor]
    }

    /// Text at and after the cursor (vaxis `secondHalf`).
    pub fn after(&self) -> &str {
        &self.text[self.cursor..]
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn byte_len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    /// Drain the buffer, returning its contents.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    pub fn insert_at_cursor(&mut self, s: &str) {
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    pub fn set_text(&mut self, s: &str) {
        self.text.clear();
        self.text.push_str(s);
        self.cursor = self.text.len();
    }

    // ── cursor motion ──

    fn prev_boundary(&self, from: usize) -> usize {
        self.text[..from]
            .grapheme_indices(true)
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    fn next_boundary(&self, from: usize) -> usize {
        match self.text[from..].graphemes(true).next() {
            Some(g) => from + g.len(),
            None => from,
        }
    }

    pub fn move_left(&mut self) {
        self.cursor = self.prev_boundary(self.cursor);
    }

    pub fn move_right(&mut self) {
        self.cursor = self.next_boundary(self.cursor);
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.text.len();
    }

    /// Skip whitespace leftwards, then the word before it.
    fn word_start_before(&self, from: usize) -> usize {
        let bytes = self.text.as_bytes();
        let mut i = from;
        while i > 0 && bytes[i - 1].is_ascii_whitespace() {
            i = self.prev_boundary(i);
        }
        while i > 0 && !bytes[i - 1].is_ascii_whitespace() {
            i = self.prev_boundary(i);
        }
        i
    }

    fn word_end_after(&self, from: usize) -> usize {
        let bytes = self.text.as_bytes();
        let len = self.text.len();
        let mut i = from;
        while i < len && bytes[i].is_ascii_whitespace() {
            i = self.next_boundary(i);
        }
        while i < len && !bytes[i].is_ascii_whitespace() {
            i = self.next_boundary(i);
        }
        i
    }

    pub fn move_word_left(&mut self) {
        self.cursor = self.word_start_before(self.cursor);
    }

    pub fn move_word_right(&mut self) {
        self.cursor = self.word_end_after(self.cursor);
    }

    // ── deletion ──

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.prev_boundary(self.cursor);
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    pub fn delete_forward(&mut self) {
        if self.cursor >= self.text.len() {
            return;
        }
        let end = self.next_boundary(self.cursor);
        self.text.replace_range(self.cursor..end, "");
    }

    pub fn delete_word_back(&mut self) {
        let start = self.word_start_before(self.cursor);
        if start < self.cursor {
            self.text.replace_range(start..self.cursor, "");
            self.cursor = start;
        }
    }

    pub fn delete_word_forward(&mut self) {
        let end = self.word_end_after(self.cursor);
        if end > self.cursor {
            self.text.replace_range(self.cursor..end, "");
        }
    }

    /// Ctrl+K — kill from the cursor to the end of the buffer.
    pub fn kill_to_end(&mut self) {
        self.text.truncate(self.cursor);
    }

    /// Ctrl+U — kill from the start of the buffer to the cursor.
    pub fn kill_to_start(&mut self) {
        self.text.replace_range(..self.cursor, "");
        self.cursor = 0;
    }

    /// Apply a keypress. Returns `true` if the key was consumed.
    ///
    /// The accepted set mirrors `widgets::text_input_owns_key`.
    pub fn handle_key(&mut self, key: &Key) -> bool {
        if key.is(Code::Backspace) {
            self.backspace();
        } else if key.is(Code::Delete) || key.is_ctrl('d') {
            self.delete_forward();
        } else if key.is(Code::Left) || key.is_ctrl('b') {
            self.move_left();
        } else if key.is(Code::Right) || key.is_ctrl('f') {
            self.move_right();
        } else if key.is_ctrl('a') || key.is(Code::Home) {
            self.move_home();
        } else if key.is_ctrl('e') || key.is(Code::End) {
            self.move_end();
        } else if key.is_ctrl('k') {
            self.kill_to_end();
        } else if key.is_ctrl('u') {
            self.kill_to_start();
        } else if key.is_alt('b') || key.matches(Code::Left, Mods::alt()) {
            self.move_word_left();
        } else if key.is_alt('f') || key.matches(Code::Right, Mods::alt()) {
            self.move_word_right();
        } else if key.matches(Code::Backspace, Mods::alt()) || key.is_ctrl('w') {
            self.delete_word_back();
        } else if key.is_alt('d') {
            self.delete_word_forward();
        } else if let Some(text) = key.text.as_deref() {
            if key.mods.ctrl {
                return false;
            }
            self.insert_at_cursor(text);
        } else {
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(s: &str) -> TextBuf {
        TextBuf::from_str(s)
    }

    #[test]
    fn halves_split_at_the_cursor() {
        let mut b = buf("hello");
        b.move_left();
        b.move_left();
        assert_eq!(b.before(), "hel");
        assert_eq!(b.after(), "lo");
    }

    #[test]
    fn insert_lands_at_the_cursor() {
        let mut b = buf("ac");
        b.move_left();
        b.insert_at_cursor("b");
        assert_eq!(b.as_str(), "abc");
        assert_eq!(b.before(), "ab");
    }

    #[test]
    fn take_drains_and_resets() {
        let mut b = buf("draft");
        assert_eq!(b.take(), "draft");
        assert!(b.is_empty());
        assert_eq!(b.cursor(), 0);
    }

    #[test]
    fn motion_respects_grapheme_boundaries() {
        let mut b = buf("a→c");
        b.move_home();
        b.move_right();
        assert_eq!(b.before(), "a");
        b.move_right();
        assert_eq!(b.before(), "a→");
        b.move_left();
        assert_eq!(b.before(), "a");
    }

    #[test]
    fn backspace_removes_a_whole_grapheme() {
        let mut b = buf("a→");
        b.backspace();
        assert_eq!(b.as_str(), "a");
    }

    #[test]
    fn word_motion_and_deletion() {
        let mut b = buf("alpha beta gamma");
        b.move_word_left();
        assert_eq!(b.before(), "alpha beta ");
        b.delete_word_back();
        assert_eq!(b.as_str(), "alpha gamma");

        let mut b = buf("alpha beta");
        b.move_home();
        b.delete_word_forward();
        assert_eq!(b.as_str(), " beta");
    }

    #[test]
    fn kill_line_variants() {
        let mut b = buf("alpha beta");
        b.move_home();
        b.move_word_right();
        b.kill_to_end();
        assert_eq!(b.as_str(), "alpha");

        let mut b = buf("alpha beta");
        b.move_word_left();
        b.kill_to_start();
        assert_eq!(b.as_str(), "beta");
    }

    #[test]
    fn handle_key_covers_the_owned_key_set() {
        let mut b = TextBuf::new();
        for c in "hi".chars() {
            assert!(b.handle_key(&Key::ch(c)));
        }
        assert_eq!(b.as_str(), "hi");
        assert!(b.handle_key(&Key::new(Code::Backspace, Mods::NONE)));
        assert_eq!(b.as_str(), "h");
        assert!(b.handle_key(&Key::new(Code::Char('a'), Mods::ctrl())));
        assert_eq!(b.cursor(), 0);
        assert!(b.handle_key(&Key::new(Code::Char('e'), Mods::ctrl())));
        assert_eq!(b.cursor(), 1);
    }

    #[test]
    fn handle_key_rejects_unowned_keys() {
        let mut b = TextBuf::new();
        assert!(!b.handle_key(&Key::new(Code::Enter, Mods::NONE)));
        assert!(!b.handle_key(&Key::new(Code::Escape, Mods::NONE)));
        assert!(!b.handle_key(&Key::new(Code::Char('n'), Mods::ctrl())));
        assert!(b.is_empty());
    }

    #[test]
    fn every_key_the_predicate_claims_is_handled() {
        // Guards against the two lists drifting apart.
        let keys = [
            Key::new(Code::Backspace, Mods::NONE),
            Key::new(Code::Delete, Mods::NONE),
            Key::new(Code::Char('d'), Mods::ctrl()),
            Key::new(Code::Left, Mods::NONE),
            Key::new(Code::Char('b'), Mods::ctrl()),
            Key::new(Code::Right, Mods::NONE),
            Key::new(Code::Char('f'), Mods::ctrl()),
            Key::new(Code::Char('a'), Mods::ctrl()),
            Key::new(Code::Home, Mods::NONE),
            Key::new(Code::Char('e'), Mods::ctrl()),
            Key::new(Code::End, Mods::NONE),
            Key::new(Code::Char('k'), Mods::ctrl()),
            Key::new(Code::Char('u'), Mods::ctrl()),
            Key::new(Code::Char('b'), Mods::alt()),
            Key::new(Code::Left, Mods::alt()),
            Key::new(Code::Char('f'), Mods::alt()),
            Key::new(Code::Right, Mods::alt()),
            Key::new(Code::Backspace, Mods::alt()),
            Key::new(Code::Char('w'), Mods::ctrl()),
            Key::new(Code::Char('d'), Mods::alt()),
            Key::ch('x'),
        ];
        for k in keys {
            let mut b = buf("alpha beta");
            assert!(
                crate::ui::widgets::text_input_owns_key(&k),
                "predicate should claim {k:?}"
            );
            assert!(b.handle_key(&k), "buffer should handle {k:?}");
        }
    }
}
