//! The prompt composer: multi-line editing, soft-wrap geometry, and recall of
//! previously sent prompts.
//!
//! The composer is a single [`TextBuf`] that may contain newlines. Vertical
//! motion and the wrapped-height calculation are done here rather than in the
//! buffer because both depend on the rendered width.

use unicode_segmentation::UnicodeSegmentation;

use super::{Focus, State};
use crate::key::{Code, Key, Mods};
use crate::state::{LogEntry, LogKind};
use crate::ui::text::width;
use crate::ui::textbuf::TextBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HistoryDirection {
    Older,
    Newer,
}

/// Hard line count — one more than the number of line breaks.
pub fn prompt_line_count(buf: &TextBuf) -> u16 {
    1 + buf
        .as_str()
        .chars()
        .filter(|c| matches!(c, '\n' | '\r'))
        .count() as u16
}

/// Which hard line the cursor sits on.
pub fn prompt_cursor_row(buf: &TextBuf) -> u16 {
    buf.before()
        .chars()
        .filter(|c| matches!(c, '\n' | '\r'))
        .count() as u16
}

/// Display column of the cursor within its hard line.
pub fn prompt_cursor_display_col(buf: &TextBuf) -> u16 {
    let before = buf.before();
    let start = line_start(before);
    width(&before[start..])
}

fn line_start(text: &str) -> usize {
    match text.rfind(['\n', '\r']) {
        Some(i) => i + 1,
        None => 0,
    }
}

fn line_end(text: &str, from: usize) -> usize {
    match text[from..].find(['\n', '\r']) {
        Some(i) => from + i,
        None => text.len(),
    }
}

/// Byte offset in `line` at the given display column, clamped to its end.
fn byte_offset_for_column(line: &str, target_col: u16) -> usize {
    let mut col = 0u16;
    for (idx, g) in line.grapheme_indices(true) {
        if col >= target_col {
            return idx;
        }
        col += width(g).max(1);
    }
    line.len()
}

/// Move the cursor up one hard line, keeping the display column where possible.
pub fn prompt_cursor_move_up(buf: &mut TextBuf) {
    let before = buf.before().to_string();
    let current_start = line_start(&before);
    if current_start == 0 {
        return;
    }
    let target_col = width(&before[current_start..]);
    // The previous line runs from its own start up to the break we sit after.
    let prev_end = current_start - 1;
    let prev_start = line_start(&before[..prev_end]);
    let prev_line = &before[prev_start..prev_end];
    let new_offset = prev_start + byte_offset_for_column(prev_line, target_col);
    let delta = before.len() - new_offset;
    for _ in 0..delta {
        // Move by bytes, but only stop on boundaries the buffer accepts.
        if buf.cursor() == new_offset {
            break;
        }
        buf.move_left();
    }
}

/// Move the cursor down one hard line, keeping the display column.
pub fn prompt_cursor_move_down(buf: &mut TextBuf) {
    let before = buf.before().to_string();
    let after = buf.after().to_string();
    let Some(break_idx) = after.find(['\n', '\r']) else {
        return;
    };
    let target_col = width(&before[line_start(&before)..]);
    let next_start = break_idx + 1;
    let next_line_end = line_end(&after, next_start);
    let next_line = &after[next_start..next_line_end];
    let target = buf.cursor() + next_start + byte_offset_for_column(next_line, target_col);
    while buf.cursor() < target {
        let prev = buf.cursor();
        buf.move_right();
        if buf.cursor() == prev {
            break;
        }
    }
}

/// CRLF and lone CR both become a single LF.
pub fn normalize_prompt_line_endings(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_string();
    }
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn insert_normalized_prompt_text(buf: &mut TextBuf, text: &str) {
    if text.contains('\r') {
        buf.insert_at_cursor(&normalize_prompt_line_endings(text));
    } else {
        buf.insert_at_cursor(text);
    }
}

/// One step of the soft-wrap simulation shared by the height and cursor maths.
fn advance_visual(row: &mut u16, col: &mut u16, grapheme: &str, wrap_width: u16) {
    if matches!(grapheme, "\n" | "\r") {
        *row += 1;
        *col = 0;
        return;
    }
    let w = width(grapheme);
    if w == 0 {
        return;
    }
    if *col > 0 && *col + w > wrap_width {
        *row += 1;
        *col = w;
    } else {
        *col += w;
    }
}

/// Rows the prompt occupies once soft-wrapped to `wrap_width`.
pub fn prompt_visual_line_count(buf: &TextBuf, wrap_width: u16) -> u16 {
    let w = wrap_width.max(1);
    let (mut row, mut col) = (0u16, 0u16);
    for g in buf.as_str().graphemes(true) {
        advance_visual(&mut row, &mut col, g, w);
    }
    row + 1
}

/// Cursor position in wrapped rows/columns.
pub fn prompt_cursor_visual_position(buf: &TextBuf, wrap_width: u16) -> (u16, u16) {
    let w = wrap_width.max(1);
    let (mut row, mut col) = (0u16, 0u16);
    for g in buf.before().graphemes(true) {
        advance_visual(&mut row, &mut col, g, w);
    }
    (row, col)
}

/// Ctrl+J (or Ctrl+Shift+J) — insert a newline instead of submitting.
///
/// Under the kitty protocol's alternate-keys reporting, crossterm folds shift
/// into the shifted codepoint and clears the modifier, so the shifted chord
/// arrives as ctrl+`J` *without* shift; legacy encodings keep shift set on
/// `j`. Both spellings, shifted or not, mean "newline".
pub fn is_prompt_newline_key(key: &Key) -> bool {
    if key.mods.alt || !key.mods.ctrl {
        return false;
    }
    matches!(key.code, Code::Char('j') | Code::Char('J'))
}

/// Should this keypress insert text after newline normalization?
///
/// Plain Enter and Ctrl+Enter fall through to submit; Shift+Enter and a bare
/// `"\r"` text event insert a line break.
pub fn prompt_key_text_needs_normalization(key: &Key) -> Option<String> {
    if is_prompt_newline_key(key) {
        return Some("\n".to_string());
    }
    let text = key.text.as_deref()?;
    if !text.contains('\r') && !text.contains('\n') {
        return None;
    }
    if key.code == Code::Enter && !key.mods.shift && !key.mods.alt {
        return None;
    }
    Some(normalize_prompt_line_endings(text))
}

/// Does this keypress end history browsing?
pub fn prompt_key_cancels_history_recall(key: &Key) -> bool {
    key.is(Code::Left)
        || key.is(Code::Right)
        || key.is_ctrl('b')
        || key.is_ctrl('f')
        || key.is_alt('b')
        || key.is_alt('f')
        || key.is(Code::Backspace)
        || key.matches(Code::Backspace, Mods::alt())
        || key.is(Code::Delete)
        || key.is_ctrl('d')
        || key.is_alt('d')
        || key.is_ctrl('k')
        || key.is_ctrl('u')
        || key.is_ctrl('w')
        || key.text.is_some()
}

/// The `n`-th most recent non-blank user prompt (0 is the latest).
pub fn user_prompt_at_history_index(log: &[LogEntry], n: usize) -> Option<&str> {
    log.iter()
        .rev()
        .filter(|e| e.kind == LogKind::User && !e.content.trim().is_empty())
        .nth(n)
        .map(|e| e.content.as_str())
}

/// Browse previously sent prompts. Returns whether the key was consumed.
///
/// Recall only *starts* from an empty prompt, so an in-progress draft is never
/// clobbered by a stray arrow key.
pub fn recall_prompt_history(
    state: &mut State,
    log: &[LogEntry],
    direction: HistoryDirection,
) -> bool {
    if !state.prompt_history_active {
        if direction != HistoryDirection::Older || !state.prompt.is_empty() {
            return false;
        }
        let Some(text) = user_prompt_at_history_index(log, 0) else {
            return false;
        };
        state.prompt_history_active = true;
        state.prompt_history_index = 0;
        state.prompt.set_text(text);
        return true;
    }

    match direction {
        HistoryDirection::Older => {
            let next = state.prompt_history_index + 1;
            if let Some(text) = user_prompt_at_history_index(log, next) {
                state.prompt_history_index = next;
                state.prompt.set_text(text);
            }
            // Consumed either way: at the oldest entry the prompt just stays.
            true
        }
        HistoryDirection::Newer => {
            if state.prompt_history_index == 0 {
                state.prompt.clear();
                state.prompt_history_active = false;
                return true;
            }
            state.prompt_history_index -= 1;
            if let Some(text) = user_prompt_at_history_index(log, state.prompt_history_index) {
                state.prompt.set_text(text);
            }
            true
        }
    }
}

pub fn cancel_history_recall(state: &mut State) {
    state.prompt_history_active = false;
    state.prompt_history_index = 0;
}

/// Drain the composer, normalizing line endings.
pub fn take_prompt(state: &mut State) -> String {
    cancel_history_recall(state);
    let raw = state.prompt.take();
    normalize_prompt_line_endings(&raw)
}

/// Insert text at the cursor, focusing the prompt and ending recall.
pub fn insert_into_prompt(state: &mut State, text: &str) {
    state.focus = Focus::Prompt;
    cancel_history_recall(state);
    insert_normalized_prompt_text(&mut state.prompt, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(content: &str) -> LogEntry {
        LogEntry::new(0, LogKind::User, content)
    }

    #[test]
    fn line_count_and_cursor_position_track_hard_newlines() {
        let mut b = TextBuf::new();
        b.insert_at_cursor("alpha\nbeta\ngamma");
        assert_eq!(prompt_line_count(&b), 3);
        assert_eq!(prompt_cursor_row(&b), 2);
        assert_eq!(prompt_cursor_display_col(&b), 5);
    }

    #[test]
    fn visual_line_count_accounts_for_soft_wrapping() {
        let mut b = TextBuf::new();
        b.insert_at_cursor("abcdefghij");
        assert_eq!(prompt_visual_line_count(&b, 4), 3);
        assert_eq!(prompt_cursor_visual_position(&b, 4), (2, 2));
        assert_eq!(b.as_str(), "abcdefghij", "measuring must not mutate");
    }

    #[test]
    fn visual_wrapping_resets_at_hard_newlines() {
        let mut b = TextBuf::new();
        b.insert_at_cursor("ab\ncd");
        assert_eq!(prompt_visual_line_count(&b, 10), 2);
        assert_eq!(prompt_cursor_visual_position(&b, 10), (1, 2));
    }

    #[test]
    fn up_and_down_move_between_lines_clamping_the_column() {
        let mut b = TextBuf::new();
        b.insert_at_cursor("alpha\nhi\ngamma");
        // Cursor is at the end of "gamma", column 5.
        prompt_cursor_move_up(&mut b);
        // "hi" is shorter, so the column clamps to its end.
        assert_eq!(prompt_cursor_row(&b), 1);
        assert_eq!(prompt_cursor_display_col(&b), 2);

        prompt_cursor_move_up(&mut b);
        assert_eq!(prompt_cursor_row(&b), 0);

        // Already on the first line: a no-op.
        let before = b.cursor();
        prompt_cursor_move_up(&mut b);
        assert_eq!(b.cursor(), before);

        prompt_cursor_move_down(&mut b);
        assert_eq!(prompt_cursor_row(&b), 1);
    }

    #[test]
    fn move_down_on_the_last_line_is_a_noop() {
        let mut b = TextBuf::new();
        b.insert_at_cursor("only line");
        let before = b.cursor();
        prompt_cursor_move_down(&mut b);
        assert_eq!(b.cursor(), before);
    }

    #[test]
    fn line_endings_normalize_to_lf() {
        assert_eq!(normalize_prompt_line_endings("a\r\nb"), "a\nb");
        assert_eq!(normalize_prompt_line_endings("a\rb"), "a\nb");
        assert_eq!(normalize_prompt_line_endings("a\nb"), "a\nb");
    }

    #[test]
    fn ctrl_j_inserts_a_newline_in_either_encoding() {
        let lower = Key {
            code: Code::Char('j'),
            mods: Mods {
                ctrl: true,
                shift: true,
                alt: false,
            },
            text: None,
        };
        let upper = Key {
            code: Code::Char('J'),
            mods: Mods {
                ctrl: true,
                shift: true,
                alt: false,
            },
            text: None,
        };
        // crossterm's kitty parser reports ctrl+shift+j as ctrl+'J', shift
        // already folded into the uppercase codepoint.
        let folded = Key {
            code: Code::Char('J'),
            mods: Mods::ctrl(),
            text: None,
        };
        assert!(is_prompt_newline_key(&lower));
        assert!(is_prompt_newline_key(&upper));
        assert!(is_prompt_newline_key(&folded));
        assert_eq!(
            prompt_key_text_needs_normalization(&lower).as_deref(),
            Some("\n")
        );
        assert!(!is_prompt_newline_key(&Key::ch('j')));
        // Plain Ctrl+J (no shift) is a newline too.
        assert!(is_prompt_newline_key(&Key::new(Code::Char('j'), Mods::ctrl())));
    }

    #[test]
    fn a_bare_carriage_return_event_inserts_a_newline() {
        let key = Key {
            code: Code::Char('\0'),
            mods: Mods::ctrl(),
            text: Some("\r".into()),
        };
        assert_eq!(
            prompt_key_text_needs_normalization(&key).as_deref(),
            Some("\n")
        );
    }

    #[test]
    fn plain_enter_is_left_for_submit() {
        let enter = Key {
            code: Code::Enter,
            mods: Mods::NONE,
            text: Some("\r".into()),
        };
        assert!(prompt_key_text_needs_normalization(&enter).is_none());
    }

    #[test]
    fn history_recall_walks_backwards_and_returns() {
        let log = vec![user("oldest prompt"), user("latest prompt")];
        let mut s = State::new();

        assert!(recall_prompt_history(&mut s, &log, HistoryDirection::Older));
        assert_eq!(s.prompt.as_str(), "latest prompt");

        assert!(recall_prompt_history(&mut s, &log, HistoryDirection::Older));
        assert_eq!(s.prompt.as_str(), "oldest prompt");

        // Already at the oldest: stays put but is still consumed.
        assert!(recall_prompt_history(&mut s, &log, HistoryDirection::Older));
        assert_eq!(s.prompt.as_str(), "oldest prompt");

        assert!(recall_prompt_history(&mut s, &log, HistoryDirection::Newer));
        assert_eq!(s.prompt.as_str(), "latest prompt");

        assert!(recall_prompt_history(&mut s, &log, HistoryDirection::Newer));
        assert_eq!(s.prompt.as_str(), "");
        assert!(!s.prompt_history_active);
    }

    #[test]
    fn recall_never_clobbers_an_in_progress_draft() {
        let log = vec![user("previous")];
        let mut s = State::new();
        s.prompt.insert_at_cursor("my draft");
        assert!(!recall_prompt_history(&mut s, &log, HistoryDirection::Older));
        assert_eq!(s.prompt.as_str(), "my draft");
    }

    #[test]
    fn recall_skips_blank_and_non_user_entries() {
        let log = vec![
            user("real one"),
            user("   \n "),
            LogEntry::new(0, LogKind::Agent, "agent reply"),
        ];
        let mut s = State::new();
        assert!(recall_prompt_history(&mut s, &log, HistoryDirection::Older));
        assert_eq!(s.prompt.as_str(), "real one");
    }

    #[test]
    fn recall_with_no_history_is_not_consumed() {
        let mut s = State::new();
        assert!(!recall_prompt_history(&mut s, &[], HistoryDirection::Older));
        assert!(!recall_prompt_history(&mut s, &[], HistoryDirection::Newer));
    }

    #[test]
    fn editing_keys_cancel_recall() {
        for key in [
            Key::ch('x'),
            Key::new(Code::Left, Mods::NONE),
            Key::new(Code::Right, Mods::NONE),
            Key::new(Code::Backspace, Mods::NONE),
            Key::new(Code::Delete, Mods::NONE),
            Key::new(Code::Char('w'), Mods::ctrl()),
            Key::new(Code::Char('k'), Mods::ctrl()),
            Key::new(Code::Char('d'), Mods::alt()),
        ] {
            assert!(
                prompt_key_cancels_history_recall(&key),
                "should cancel on {key:?}"
            );
        }
        assert!(!prompt_key_cancels_history_recall(&Key::new(
            Code::Up,
            Mods::NONE
        )));
    }

    #[test]
    fn take_prompt_drains_and_normalizes() {
        let mut s = State::new();
        s.prompt.insert_at_cursor("a\r\nb");
        s.prompt_history_active = true;
        assert_eq!(take_prompt(&mut s), "a\nb");
        assert!(s.prompt.is_empty());
        assert!(!s.prompt_history_active);
    }
}
