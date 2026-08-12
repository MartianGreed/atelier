//! Expanding a file-mutating tool call into a code block or a diff.
//!
//! Tool rows are collapsed metadata by default. When one is expanded, this
//! turns the call's raw input JSON — captured by the parsers and held only in
//! memory — into timeline lines: whole-file writes render as code, edits render
//! as a unified diff.
//!
//! Dispatch is on the input's *shape*, not the tool's name. The name gate lives
//! in the parsers (which decide what is worth keeping at all); here an unknown
//! backend spelling with a recognizable shape still renders, and an unknown
//! shape renders nothing at all, leaving the row exactly as it was.

use serde_json::Value;

use super::markdown::{
    diff_lines, normalize_newlines, split_diff_lines, MarkdownKind, MarkdownLine,
};
use crate::ui::text::clip_codepoints;

/// The keys each backend spells a replacement's two halves with. An edit needs
/// *both*, which is what keeps `NotebookEdit`'s lone `new_source` a write.
const OLD_KEYS: &[&str] = &["old_string", "oldString", "oldText", "old_str"];
const NEW_KEYS: &[&str] = &["new_string", "newString", "newText", "new_str"];
/// Whole-file content, including `NotebookEdit`'s cell source.
const CONTENT_KEYS: &[&str] = &[
    "content",
    "contents",
    "new_source",
    "newSource",
    "file_text",
];
/// A ready-made patch, which needs no diffing of our own.
const PATCH_KEYS: &[&str] = &["patch", "diff"];

/// Lines above which a body is truncated.
///
/// An overflow guard, not a display limit: timeline rows are measured in `u16`,
/// and `timeline_content_height` saturates, so a body long enough to push the
/// total past 65535 would silently make the bottom of the timeline
/// unreachable. Far above anything anyone scrolls through.
const TOOL_BODY_MAX_LINES: usize = 20_000;

enum ToolBody {
    /// A whole-file write.
    Write { content: String },
    /// One or more replacements, each an (old, new) pair.
    Edit { edits: Vec<(String, String)> },
    /// Text that is already a diff.
    Patch { text: String },
}

/// The body lines for an expanded tool row; empty when there is nothing to show.
///
/// Lines are hard-clipped rather than wrapped. Diffs are not soft-wrapped
/// anywhere else either, and it makes the line count independent of `width`,
/// which is what lets `height_of` agree with the draw loop under scroll
/// clipping no matter how the terminal is resized.
pub fn render_tool_body(payload: &str, width: u16) -> Vec<MarkdownLine> {
    let Some(body) = parse_tool_body(payload) else {
        return Vec::new();
    };
    // `draw_markdown_line` puts the gutter glyph at x and the text at x + 2.
    let w = width.saturating_sub(2).max(1);
    let mut out: Vec<MarkdownLine> = Vec::new();

    match body {
        ToolBody::Write { content } => {
            for line in split_diff_lines(&normalize_newlines(&content)) {
                push(&mut out, MarkdownKind::Code, &line, w);
            }
        }
        ToolBody::Edit { edits } => {
            let multiple = edits.len() > 1;
            for (i, (old, new)) in edits.iter().enumerate() {
                if multiple {
                    push(
                        &mut out,
                        MarkdownKind::DiffHunk,
                        &format!("@@ edit {} @@", i + 1),
                        w,
                    );
                }
                for (kind, text) in diff_lines(old, new) {
                    push(&mut out, kind, &text, w);
                }
            }
        }
        ToolBody::Patch { text } => {
            for line in split_diff_lines(&normalize_newlines(&text)) {
                if line.starts_with("*** ") {
                    continue;
                }
                push(&mut out, patch_line_kind(&line), &line, w);
            }
        }
    }

    out.truncate(TOOL_BODY_MAX_LINES);
    out
}

fn push(out: &mut Vec<MarkdownLine>, kind: MarkdownKind, text: &str, width: u16) {
    if out.len() >= TOOL_BODY_MAX_LINES {
        return;
    }
    out.push(MarkdownLine {
        kind,
        text: clip_codepoints(text, width).to_string(),
    });
}

fn patch_line_kind(line: &str) -> MarkdownKind {
    match line.as_bytes().first() {
        Some(b'+') => MarkdownKind::DiffAdded,
        Some(b'-') => MarkdownKind::DiffRemoved,
        Some(b'@') => MarkdownKind::DiffHunk,
        _ => MarkdownKind::DiffContext,
    }
}

/// Recognize what a tool's input describes, by shape.
fn parse_tool_body(payload: &str) -> Option<ToolBody> {
    if payload.is_empty() {
        return None;
    }
    let value: Value = serde_json::from_str(payload).ok()?;
    let obj = value.as_object()?;

    // An array of replacements: MultiEdit and its equivalents.
    for key in ["edits", "replacements"] {
        if let Some(items) = obj.get(key).and_then(Value::as_array) {
            let edits: Vec<(String, String)> = items.iter().filter_map(replacement_pair).collect();
            if !edits.is_empty() {
                return Some(ToolBody::Edit { edits });
            }
        }
    }
    // A single replacement stated inline.
    if let Some(pair) = replacement_pair(&value) {
        return Some(ToolBody::Edit { edits: vec![pair] });
    }
    // A whole-file write.
    for key in CONTENT_KEYS {
        if let Some(text) = obj.get(*key).and_then(Value::as_str) {
            return Some(ToolBody::Write {
                content: text.to_string(),
            });
        }
    }
    // Text that is already a diff.
    for key in PATCH_KEYS {
        if let Some(text) = obj.get(*key).and_then(Value::as_str) {
            if text.starts_with("*** Begin Patch") || text.contains("\n@@") {
                return Some(ToolBody::Patch {
                    text: text.to_string(),
                });
            }
        }
    }
    None
}

fn replacement_pair(value: &Value) -> Option<(String, String)> {
    let obj = value.as_object()?;
    let find = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_str))
            .map(str::to_string)
    };
    Some((find(OLD_KEYS)?, find(NEW_KEYS)?))
}

// ─── The collapsed row's badge ────────────────────────────────────────────

/// `24 lines` / `+3 -1` for a file-mutating tool, from its raw input JSON.
/// Empty when the row has nothing to expand.
///
/// A scan, never a diff. This runs for every tool row on every frame, and
/// `diff_lines` is an O(n·m) LCS that degrades to a plain replace past its cell
/// limit — so it would be both slow *and* wrong here. The numbers are lines
/// *touched*: `+3 -1` means three lines in the replacement and one in the
/// original, which differs from git's minimal diff when a hunk contains
/// unchanged lines. Deliberate: a count that shifted when you expanded the row
/// would be worse than one that is consistently approximate.
pub fn tool_change_badge(payload: &str) -> String {
    if payload.is_empty() {
        return String::new();
    }

    let olds = json_string_values(payload, OLD_KEYS);
    let news = json_string_values(payload, NEW_KEYS);
    if !olds.is_empty() && !news.is_empty() {
        let removed: usize = olds.iter().map(|s| escaped_line_count(s)).sum();
        let added: usize = news.iter().map(|s| escaped_line_count(s)).sum();
        return format!("+{added} -{removed}");
    }

    if let Some(content) = json_string_values(payload, CONTENT_KEYS).first() {
        let n = escaped_line_count(content);
        return if n == 0 {
            String::new()
        } else if n == 1 {
            "1 line".to_string()
        } else {
            format!("{n} lines")
        };
    }

    if let Some(patch) = json_string_values(payload, PATCH_KEYS).first() {
        let (added, removed) = escaped_patch_counts(patch);
        if added + removed > 0 {
            return format!("+{added} -{removed}");
        }
    }
    String::new()
}

/// Every string value in `payload` stored under any of `keys`, unescaped.
///
/// A scan over the raw text rather than a parsed tree: the badge is needed for
/// every collapsed row every frame, and payloads run to hundreds of kilobytes.
/// It reads keys positionally, so a `"content":` appearing *inside* another
/// string value could be mistaken for a key — harmless for a cosmetic count.
fn json_string_values<'a>(payload: &'a str, keys: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    for key in keys {
        let needle = format!("\"{key}\"");
        let mut from = 0usize;
        while let Some(pos) = payload[from..].find(needle.as_str()) {
            let after = from + pos + needle.len();
            from = after;
            let rest = payload[after..].trim_start();
            let Some(rest) = rest.strip_prefix(':') else {
                continue;
            };
            let rest = rest.trim_start();
            if !rest.starts_with('"') {
                continue;
            }
            // `rest` is a suffix of `payload`, so its length locates the quote.
            let start = payload.len() - rest.len() + 1;
            let Some(len) = string_value_len(&payload[start..]) else {
                continue;
            };
            out.push(&payload[start..start + len]);
            from = start + len;
        }
    }
    out
}

/// Bytes until the closing quote of a JSON string whose opening quote has
/// already been consumed, honouring backslash escapes.
fn string_value_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// Lines in a still-escaped JSON string value.
///
/// Counts `\n` *escape sequences*, so an escaped backslash followed by a
/// literal `n` (`\\n`) is correctly not a newline. A trailing newline does not
/// open a further line, matching `split_diff_lines`.
fn escaped_line_count(span: &str) -> usize {
    if span.is_empty() {
        return 0;
    }
    let b = span.as_bytes();
    let (mut i, mut newlines, mut trailing) = (0usize, 0usize, false);
    while i < b.len() {
        if b[i] == b'\\' {
            let is_newline = i + 1 < b.len() && b[i + 1] == b'n';
            if is_newline {
                newlines += 1;
            }
            trailing = is_newline && i + 2 >= b.len();
            i += 2;
        } else {
            trailing = false;
            i += 1;
        }
    }
    if trailing {
        newlines
    } else {
        newlines + 1
    }
}

/// Added and removed lines of a still-escaped unified patch, by leading sign.
fn escaped_patch_counts(span: &str) -> (usize, usize) {
    let (mut added, mut removed) = (0usize, 0usize);
    let b = span.as_bytes();
    let mut i = 0usize;
    let mut at_line_start = true;
    while i < b.len() {
        if b[i] == b'\\' {
            at_line_start = i + 1 < b.len() && b[i + 1] == b'n';
            i += 2;
            continue;
        }
        if at_line_start {
            match b[i] {
                b'+' => added += 1,
                b'-' => removed += 1,
                _ => {}
            }
        }
        at_line_start = false;
        i += 1;
    }
    (added, removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(lines: &[MarkdownLine]) -> Vec<MarkdownKind> {
        lines.iter().map(|l| l.kind).collect()
    }
    fn texts(lines: &[MarkdownLine]) -> Vec<&str> {
        lines.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn a_write_payload_renders_as_a_code_block() {
        let body = render_tool_body(r#"{"file_path":"a.rs","content":"one\ntwo\n"}"#, 40);
        assert_eq!(kinds(&body), vec![MarkdownKind::Code; 2]);
        assert_eq!(texts(&body), vec!["one", "two"]);
    }

    #[test]
    fn an_edit_payload_renders_as_a_diff() {
        let body = render_tool_body(
            r#"{"file_path":"a.rs","old_string":"keep\nold","new_string":"keep\nnew"}"#,
            40,
        );
        assert_eq!(
            kinds(&body),
            vec![
                MarkdownKind::DiffContext,
                MarkdownKind::DiffRemoved,
                MarkdownKind::DiffAdded
            ]
        );
        assert_eq!(texts(&body), vec!["  keep", "- old", "+ new"]);
    }

    #[test]
    fn a_multiedit_separates_its_replacements_with_hunk_headers() {
        let body = render_tool_body(
            r#"{"edits":[{"old_string":"a","new_string":"b"},{"old_string":"c","new_string":"d"}]}"#,
            40,
        );
        assert_eq!(texts(&body)[0], "@@ edit 1 @@");
        assert!(texts(&body).contains(&"@@ edit 2 @@"));
        assert_eq!(kinds(&body)[0], MarkdownKind::DiffHunk);
    }

    #[test]
    fn camel_case_backend_spellings_are_accepted() {
        // opencode and pi spell the same shape differently; the name gate lives
        // in the parsers, so here only the shape may decide.
        let body = render_tool_body(r#"{"oldText":"a","newText":"b"}"#, 40);
        assert_eq!(texts(&body), vec!["- a", "+ b"]);
    }

    #[test]
    fn a_notebook_edit_is_a_write_not_a_one_sided_diff() {
        // `new_source` has no `old_` counterpart, so it must not read as an
        // edit with an empty original.
        let body = render_tool_body(r#"{"notebook_path":"n.ipynb","new_source":"x = 1"}"#, 40);
        assert_eq!(kinds(&body), vec![MarkdownKind::Code]);
    }

    #[test]
    fn an_unrecognized_shape_renders_no_body() {
        for payload in [
            "",
            "not json",
            r#"{"command":"cargo test"}"#,
            r#"{"file_path":"a.rs"}"#,
            "[1,2,3]",
        ] {
            assert!(render_tool_body(payload, 40).is_empty(), "for {payload:?}");
            assert!(tool_change_badge(payload).is_empty(), "for {payload:?}");
        }
    }

    #[test]
    fn a_long_line_clips_instead_of_wrapping() {
        // Width independence is what keeps `height_of` honest under resizing.
        let payload = format!(r#"{{"content":"{}"}}"#, "x".repeat(500));
        let narrow = render_tool_body(&payload, 20);
        let wide = render_tool_body(&payload, 200);
        assert_eq!(narrow.len(), 1);
        assert_eq!(wide.len(), narrow.len(), "line count must not vary");
        assert!(narrow[0].text.len() < wide[0].text.len());
    }

    #[test]
    fn a_patch_payload_is_classified_by_leading_sign() {
        let body = render_tool_body(
            r#"{"patch":"*** Begin Patch\n@@ -1 +1 @@\n-old\n+new\n*** End Patch"}"#,
            40,
        );
        assert_eq!(
            kinds(&body),
            vec![
                MarkdownKind::DiffHunk,
                MarkdownKind::DiffRemoved,
                MarkdownKind::DiffAdded
            ]
        );
    }

    #[test]
    fn the_badge_counts_written_lines() {
        assert_eq!(tool_change_badge(r#"{"content":"a\nb\nc"}"#), "3 lines");
        assert_eq!(
            tool_change_badge(r#"{"content":"a\nb\n"}"#),
            "2 lines",
            "a trailing newline does not open a further line"
        );
        assert_eq!(tool_change_badge(r#"{"content":"only"}"#), "1 line");
        assert_eq!(tool_change_badge(r#"{"content":""}"#), "");
    }

    #[test]
    fn the_badge_counts_both_sides_of_an_edit() {
        assert_eq!(
            tool_change_badge(r#"{"old_string":"a","new_string":"x\ny\nz"}"#),
            "+3 -1"
        );
    }

    #[test]
    fn the_badge_sums_every_edit_of_a_multiedit() {
        assert_eq!(
            tool_change_badge(
                r#"{"edits":[{"old_string":"a","new_string":"b\nc"},{"old_string":"d","new_string":"e"}]}"#
            ),
            "+3 -2"
        );
    }

    #[test]
    fn an_escaped_backslash_is_not_a_newline() {
        // `\\n` is a backslash followed by a literal n, not a line break —
        // the one place a naive scan for `\n` gets the count wrong.
        assert_eq!(escaped_line_count(r"a\\nb"), 1);
        assert_eq!(escaped_line_count(r"a\nb"), 2);
        assert_eq!(escaped_line_count(r"a\n"), 1);
        assert_eq!(escaped_line_count(""), 0);
    }

    #[test]
    fn a_quote_inside_a_value_does_not_end_the_scan() {
        assert_eq!(
            tool_change_badge(r#"{"content":"say \"hi\"\nthen go"}"#),
            "2 lines"
        );
    }

    #[test]
    fn the_body_is_capped_so_row_heights_cannot_overflow() {
        let payload = format!(r#"{{"content":"{}"}}"#, r"x\n".repeat(25_000));
        assert_eq!(render_tool_body(&payload, 40).len(), TOOL_BODY_MAX_LINES);
    }
}
