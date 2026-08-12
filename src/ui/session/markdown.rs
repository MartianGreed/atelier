//! Turn agent output into styled, wrapped timeline lines.
//!
//! Handles fenced code, headings, bullet and numbered lists, block quotes,
//! horizontal rules and GFM tables, plus one atelier-specific case: an agent
//! that emits a `{path, edits:[{oldText,newText}]}` payload gets it rendered as
//! a unified diff instead of a wall of JSON.
//!
//! Inline `**bold**` / `*italic*` / `` `code` `` markers are *kept in the line
//! text* and resolved at paint time, so wrapping measures what the user sees.

use crate::ui::text::{clip_codepoints, codepoint_count, trim_ascii_ws};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MarkdownKind {
    Normal,
    Heading1,
    Heading2,
    Heading3,
    List,
    Quote,
    TableHeader,
    TableRule,
    Table,
    Code,
    DiffHeader,
    DiffHunk,
    DiffContext,
    DiffRemoved,
    DiffAdded,
    Rule,
    Blank,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MarkdownLine {
    pub kind: MarkdownKind,
    pub text: String,
}

impl MarkdownLine {
    fn new(kind: MarkdownKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
        }
    }
}

const MIN_WIDTH: u16 = 4;

fn safe_width(width: u16) -> u16 {
    width.max(MIN_WIDTH)
}

/// CRLF collapses to a single newline; a lone CR becomes one too.
pub(super) fn normalize_newlines(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_string();
    }
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// A single collapsed line — tool calls are timeline metadata, not transcript.
pub fn render_tool_lines(content: &str, width: u16) -> Vec<MarkdownLine> {
    let collapsed = crate::ui::text::normalize_single_line(content);
    vec![MarkdownLine::new(
        MarkdownKind::Normal,
        clip_codepoints(&collapsed, width).to_string(),
    )]
}

/// User-authored text: never reinterpreted as markdown, only wrapped. Fences
/// are still honoured so pasted code keeps its shape.
pub fn render_literal_lines(content: &str, width: u16) -> Vec<MarkdownLine> {
    let w = safe_width(width);
    let mut out: Vec<MarkdownLine> = Vec::new();
    let mut in_code = false;

    for raw in normalize_newlines(content).split('\n') {
        if raw.trim_start().starts_with("```") {
            if in_code {
                in_code = false;
                push_blank(&mut out);
            } else {
                push_blank(&mut out);
                in_code = true;
            }
            continue;
        }
        if in_code {
            push_wrapped(&mut out, MarkdownKind::Code, raw, w.saturating_sub(2), 4, true);
        } else if raw.is_empty() {
            push_blank(&mut out);
        } else {
            push_wrapped(&mut out, MarkdownKind::Normal, raw, w, 0, true);
        }
    }

    finish(out)
}

/// Agent output, rendered as markdown.
pub fn render_markdown_lines(content: &str, width: u16) -> Vec<MarkdownLine> {
    let w = safe_width(width);

    // A whole-message edit payload short-circuits everything else.
    if let Some(json) = code_edit_payload_json(content) {
        if let Some(lines) = render_edit_payload(&json, w) {
            return finish(lines);
        }
    }

    let normalized = normalize_newlines(content);
    let src: Vec<&str> = normalized.split('\n').collect();
    let mut out: Vec<MarkdownLine> = Vec::new();
    let mut in_code = false;
    let mut i = 0usize;

    while i < src.len() {
        let raw = src[i];
        let trimmed = raw.trim_start();

        if trimmed.starts_with("```") {
            if in_code {
                in_code = false;
                push_blank(&mut out);
            } else {
                push_blank(&mut out);
                in_code = true;
            }
            i += 1;
            continue;
        }
        if in_code {
            push_wrapped(&mut out, MarkdownKind::Code, raw, w.saturating_sub(2), 4, true);
            i += 1;
            continue;
        }

        // Tables consume several source lines at once.
        if let Some((table, consumed)) = try_render_table(&src[i..], w) {
            close_run(&mut out);
            push_blank(&mut out);
            out.extend(table);
            push_blank(&mut out);
            i += consumed;
            continue;
        }

        if raw.trim().is_empty() {
            close_run(&mut out);
            push_blank(&mut out);
            i += 1;
            continue;
        }

        if is_markdown_rule(trimmed) {
            close_run(&mut out);
            push_blank(&mut out);
            out.push(MarkdownLine::new(
                MarkdownKind::Rule,
                "─".repeat(w as usize),
            ));
            push_blank(&mut out);
            i += 1;
            continue;
        }

        if let Some((kind, body)) = heading_of(trimmed) {
            close_run(&mut out);
            push_blank(&mut out);
            push_wrapped(&mut out, kind, body, w, 0, false);
            push_blank(&mut out);
            i += 1;
            continue;
        }

        if let Some(body) = trimmed.strip_prefix('>') {
            if !matches!(out.last().map(|l| l.kind), Some(MarkdownKind::Quote)) {
                push_blank(&mut out);
            }
            push_wrapped(
                &mut out,
                MarkdownKind::Quote,
                body.trim_start(),
                w.saturating_sub(3),
                2,
                false,
            );
            i += 1;
            continue;
        }

        if let Some(body) = bullet_body(trimmed) {
            if !matches!(out.last().map(|l| l.kind), Some(MarkdownKind::List)) {
                push_blank(&mut out);
            }
            push_wrapped(
                &mut out,
                MarkdownKind::List,
                &format!("• {body}"),
                w,
                2,
                false,
            );
            i += 1;
            continue;
        }

        if is_numbered_item(trimmed) {
            if !matches!(out.last().map(|l| l.kind), Some(MarkdownKind::List)) {
                push_blank(&mut out);
            }
            push_wrapped(&mut out, MarkdownKind::List, trimmed, w, 3, false);
            i += 1;
            continue;
        }

        close_run(&mut out);
        push_wrapped(&mut out, MarkdownKind::Normal, trimmed, w, 0, false);
        i += 1;
    }

    finish(out)
}

/// Close a list/quote run with a blank line.
fn close_run(out: &mut Vec<MarkdownLine>) {
    if matches!(
        out.last().map(|l| l.kind),
        Some(MarkdownKind::List) | Some(MarkdownKind::Quote)
    ) {
        push_blank(out);
    }
}

fn finish(mut out: Vec<MarkdownLine>) -> Vec<MarkdownLine> {
    close_run(&mut out);
    while out.len() > 1 && out.last().map(|l| l.kind) == Some(MarkdownKind::Blank) {
        out.pop();
    }
    if out.is_empty() {
        out.push(MarkdownLine::new(MarkdownKind::Blank, ""));
    }
    out
}

/// Never two blanks in a row, and never a leading blank.
fn push_blank(out: &mut Vec<MarkdownLine>) {
    if out.is_empty() || out.last().map(|l| l.kind) == Some(MarkdownKind::Blank) {
        return;
    }
    out.push(MarkdownLine::new(MarkdownKind::Blank, ""));
}

fn heading_of(line: &str) -> Option<(MarkdownKind, &str)> {
    for (prefix, kind) in [
        ("### ", MarkdownKind::Heading3),
        ("## ", MarkdownKind::Heading2),
        ("# ", MarkdownKind::Heading1),
    ] {
        if let Some(body) = line.strip_prefix(prefix) {
            return Some((kind, body));
        }
    }
    None
}

fn bullet_body(line: &str) -> Option<&str> {
    for prefix in ["- ", "* ", "+ "] {
        if let Some(body) = line.strip_prefix(prefix) {
            return Some(body);
        }
    }
    None
}

fn is_numbered_item(line: &str) -> bool {
    let digits: String = line.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return false;
    }
    let rest = &line[digits.len()..];
    rest.starts_with(". ") || rest.starts_with(") ")
}

fn is_markdown_rule(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 3 && t.chars().all(|c| c == '-')
}

// ─── Wrapping ─────────────────────────────────────────────────────────────

fn push_wrapped(
    out: &mut Vec<MarkdownLine>,
    kind: MarkdownKind,
    text: &str,
    width: u16,
    continuation_indent: u16,
    preserve_space: bool,
) {
    let w = width.max(1);
    let mut rest = text;
    let mut first = true;

    loop {
        let indent = if first { 0 } else { continuation_indent };
        // Only indent continuations when there is room to be worth it.
        let indent = if indent + 4 < w { indent } else { 0 };
        let avail = w.saturating_sub(indent).max(1);
        let (chunk, remainder) = next_wrap_chunk(rest, avail, preserve_space);

        let mut line = String::new();
        for _ in 0..indent {
            line.push(' ');
        }
        line.push_str(chunk);
        out.push(MarkdownLine::new(kind, line));

        if remainder.is_empty() {
            return;
        }
        rest = remainder;
        first = false;
        if chunk.is_empty() {
            // No progress possible; avoid spinning.
            return;
        }
    }
}

/// Split off at most `width` columns, breaking on a space when allowed.
fn next_wrap_chunk(text: &str, width: u16, preserve_space: bool) -> (&str, &str) {
    if codepoint_count(text) <= width {
        return (text, "");
    }
    let hard = clip_codepoints(text, width);
    if preserve_space {
        return (hard, &text[hard.len()..]);
    }
    match hard.rfind([' ', '\t']) {
        Some(idx) if idx > 0 => {
            let head = trim_ascii_ws(&hard[..idx]);
            let rest = text[idx..].trim_start_matches([' ', '\t']);
            (head, rest)
        }
        _ => (hard, text[hard.len()..].trim_start_matches([' ', '\t'])),
    }
}

// ─── Tables ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Align {
    Left,
    Center,
    Right,
}

/// Recognize a GFM table at `src[0]` and render it. Returns the rendered lines
/// and how many source lines were consumed.
fn try_render_table(src: &[&str], width: u16) -> Option<(Vec<MarkdownLine>, usize)> {
    if src.len() < 3 {
        return None;
    }
    let header = src[0].trim();
    if !header.contains('|') {
        return None;
    }
    let aligns = parse_delimiter_row(src[1])?;
    let header_cells = split_row(header);
    if header_cells.len() != aligns.len() {
        return None;
    }

    let mut rows: Vec<Vec<String>> = vec![header_cells];
    let mut consumed = 2;
    while consumed < src.len() {
        let line = src[consumed].trim();
        if line.is_empty() || !line.contains('|') || line.starts_with("```") {
            break;
        }
        rows.push(split_row(line));
        consumed += 1;
    }
    if consumed < 3 {
        return None;
    }

    let cols = aligns.len();
    let mut widths: Vec<u16> = (0..cols)
        .map(|c| {
            rows.iter()
                .map(|r| r.get(c).map(|s| crate::ui::text::width(s)).unwrap_or(0))
                .max()
                .unwrap_or(1)
                .max(1)
        })
        .collect();

    // Shrink the widest column until the whole table fits.
    let separators = 3 * (cols.saturating_sub(1)) as u16;
    let budget = width.saturating_sub(separators).max(cols as u16);
    while widths.iter().sum::<u16>() > budget {
        let Some(idx) = widths
            .iter()
            .enumerate()
            .max_by_key(|(i, w)| (**w, std::cmp::Reverse(*i)))
            .map(|(i, _)| i)
        else {
            break;
        };
        if widths[idx] <= 1 {
            break;
        }
        widths[idx] -= 1;
    }

    let mut out = Vec::with_capacity(rows.len() + 1);
    for (i, row) in rows.iter().enumerate() {
        let cells: Vec<String> = (0..cols)
            .map(|c| {
                let text = row.get(c).map(String::as_str).unwrap_or("");
                pad_cell(clip_codepoints(text, widths[c]), widths[c], aligns[c])
            })
            .collect();
        let kind = if i == 0 {
            MarkdownKind::TableHeader
        } else {
            MarkdownKind::Table
        };
        out.push(MarkdownLine::new(kind, cells.join(" │ ")));
        if i == 0 {
            let rule: Vec<String> = widths
                .iter()
                .map(|w| "─".repeat(*w as usize))
                .collect();
            out.push(MarkdownLine::new(MarkdownKind::TableRule, rule.join("─┼─")));
        }
    }
    Some((out, consumed))
}

fn parse_delimiter_row(line: &str) -> Option<Vec<Align>> {
    let cells = split_row(line.trim());
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in &cells {
        let c = cell.trim();
        if c.len() < 3 {
            return None;
        }
        let left = c.starts_with(':');
        let right = c.ends_with(':');
        let core = c.trim_matches(':');
        if core.len() < 3 || !core.chars().all(|ch| ch == '-') {
            return None;
        }
        aligns.push(match (left, right) {
            (true, true) => Align::Center,
            (false, true) => Align::Right,
            _ => Align::Left,
        });
    }
    Some(aligns)
}

fn split_row(line: &str) -> Vec<String> {
    let trimmed = line.trim().trim_start_matches('|').trim_end_matches('|');
    trimmed
        .split('|')
        .map(|c| clean_inline_markdown(c.trim()))
        .collect()
}

/// Strip bold markers; backticks are kept and resolved at paint time.
fn clean_inline_markdown(text: &str) -> String {
    text.replace("**", "").replace("__", "")
}

fn pad_cell(text: &str, width: u16, align: Align) -> String {
    let w = width as usize;
    let used = crate::ui::text::width(text) as usize;
    let pad = w.saturating_sub(used);
    match align {
        Align::Left => format!("{text}{}", " ".repeat(pad)),
        Align::Right => format!("{}{text}", " ".repeat(pad)),
        Align::Center => {
            let left = pad / 2;
            format!("{}{text}{}", " ".repeat(left), " ".repeat(pad - left))
        }
    }
}

// ─── Edit payloads rendered as diffs ──────────────────────────────────────

/// The JSON body of an edit payload, whether raw or inside a fence.
fn code_edit_payload_json(content: &str) -> Option<String> {
    let trimmed = trim_ascii_ws(content);
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed.to_string());
    }
    if trimmed.starts_with("```") {
        let body = trimmed.strip_prefix("```")?;
        let body = body.split_once('\n').map(|(_, rest)| rest).unwrap_or("");
        let body = body.trim_end_matches("```");
        let body = trim_ascii_ws(body);
        if body.starts_with('{') && body.ends_with('}') {
            return Some(body.to_string());
        }
    }
    None
}

fn render_edit_payload(json: &str, width: u16) -> Option<Vec<MarkdownLine>> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let obj = value.as_object()?;
    let path = obj.get("path")?.as_str()?;
    let edits = obj.get("edits")?.as_array()?;

    let mut out = vec![MarkdownLine::new(
        MarkdownKind::DiffHeader,
        format!("edit {path}"),
    )];

    for (i, edit) in edits.iter().enumerate() {
        let e = edit.as_object()?;
        let old_text = e.get("oldText")?.as_str()?;
        let new_text = e.get("newText")?.as_str()?;
        if i > 0 {
            push_blank(&mut out);
        }
        out.push(MarkdownLine::new(
            MarkdownKind::DiffHunk,
            format!("@@ edit {} @@", i + 1),
        ));
        for (kind, text) in diff_lines(old_text, new_text) {
            push_wrapped(&mut out, kind, &text, width, 2, true);
        }
    }
    Some(out)
}

/// Split into lines, tolerating payloads whose newlines are still escaped.
pub(super) fn split_diff_lines(text: &str) -> Vec<String> {
    let normalized = if !text.contains('\n') && text.contains("\\n") {
        text.replace("\\n", "\n")
    } else {
        text.to_string()
    };
    let mut lines: Vec<String> = normalized.split('\n').map(str::to_string).collect();
    if lines.last().map(String::is_empty).unwrap_or(false) {
        lines.pop();
    }
    lines
}

/// Cells above which the LCS table is abandoned for a plain replace.
const LCS_CELL_LIMIT: usize = 2500;

pub(super) fn diff_lines(old_text: &str, new_text: &str) -> Vec<(MarkdownKind, String)> {
    let old = split_diff_lines(old_text);
    let new = split_diff_lines(new_text);

    if (old.len() + 1) * (new.len() + 1) > LCS_CELL_LIMIT {
        let mut out = Vec::with_capacity(old.len() + new.len());
        out.extend(old.iter().map(|l| (MarkdownKind::DiffRemoved, format!("- {l}"))));
        out.extend(new.iter().map(|l| (MarkdownKind::DiffAdded, format!("+ {l}"))));
        return out;
    }

    // Longest common subsequence over lines.
    let (n, m) = (old.len(), new.len());
    let mut table = vec![0usize; (n + 1) * (m + 1)];
    let idx = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[idx(i, j)] = if old[i] == new[j] {
                table[idx(i + 1, j + 1)] + 1
            } else {
                table[idx(i + 1, j)].max(table[idx(i, j + 1)])
            };
        }
    }

    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if old[i] == new[j] {
            out.push((MarkdownKind::DiffContext, format!("  {}", old[i])));
            i += 1;
            j += 1;
        } else if table[idx(i + 1, j)] >= table[idx(i, j + 1)] {
            out.push((MarkdownKind::DiffRemoved, format!("- {}", old[i])));
            i += 1;
        } else {
            out.push((MarkdownKind::DiffAdded, format!("+ {}", new[j])));
            j += 1;
        }
    }
    while i < n {
        out.push((MarkdownKind::DiffRemoved, format!("- {}", old[i])));
        i += 1;
    }
    while j < m {
        out.push((MarkdownKind::DiffAdded, format!("+ {}", new[j])));
        j += 1;
    }
    out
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
    fn user_text_stays_literal() {
        let lines = render_literal_lines("first\nsecond\nthird", 40);
        assert_eq!(lines.len(), 3);
        assert_eq!(texts(&lines), vec!["first", "second", "third"]);
    }

    #[test]
    fn user_fenced_code_keeps_indentation_and_gains_blank_lines() {
        let lines = render_literal_lines("before\n```\n    indented\nplain\n```\nafter", 40);
        assert_eq!(
            kinds(&lines),
            vec![
                MarkdownKind::Normal,
                MarkdownKind::Blank,
                MarkdownKind::Code,
                MarkdownKind::Code,
                MarkdownKind::Blank,
                MarkdownKind::Normal,
            ]
        );
        assert_eq!(lines[2].text, "    indented");
    }

    #[test]
    fn user_text_normalizes_carriage_returns() {
        let lines = render_literal_lines("first\rsecond\r\nthird", 40);
        assert_eq!(texts(&lines), vec!["first", "second", "third"]);
    }

    #[test]
    fn headings_and_lists_render_with_spacing() {
        let lines = render_markdown_lines("## Atelier\n- **3 screens**: `Dashboard` and Session", 60);
        assert_eq!(
            kinds(&lines),
            vec![MarkdownKind::Heading2, MarkdownKind::Blank, MarkdownKind::List]
        );
        assert_eq!(lines[0].text, "Atelier");
        // Inline markers survive to paint time.
        assert_eq!(lines[2].text, "• **3 screens**: `Dashboard` and Session");
    }

    #[test]
    fn headings_get_blank_lines_on_both_sides() {
        let lines = render_markdown_lines("intro\n# Title\nbody", 60);
        assert_eq!(
            kinds(&lines),
            vec![
                MarkdownKind::Normal,
                MarkdownKind::Blank,
                MarkdownKind::Heading1,
                MarkdownKind::Blank,
                MarkdownKind::Normal,
            ]
        );
    }

    #[test]
    fn all_three_heading_levels_are_recognized() {
        assert_eq!(render_markdown_lines("# a", 40)[0].kind, MarkdownKind::Heading1);
        assert_eq!(render_markdown_lines("## a", 40)[0].kind, MarkdownKind::Heading2);
        assert_eq!(render_markdown_lines("### a", 40)[0].kind, MarkdownKind::Heading3);
    }

    #[test]
    fn bullets_and_numbered_items_both_become_list_lines() {
        for src in ["- one", "* one", "+ one"] {
            let l = render_markdown_lines(src, 40);
            assert_eq!(l[0].kind, MarkdownKind::List, "{src}");
            assert_eq!(l[0].text, "• one");
        }
        let l = render_markdown_lines("1. one", 40);
        assert_eq!(l[0].kind, MarkdownKind::List);
        assert_eq!(l[0].text, "1. one", "numbered items keep their marker");
    }

    #[test]
    fn block_quotes_drop_the_marker_and_keep_inline_code() {
        let lines = render_markdown_lines("> first `code`\n> second", 60);
        let quotes: Vec<&str> = lines
            .iter()
            .filter(|l| l.kind == MarkdownKind::Quote)
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(quotes, vec!["first `code`", "second"]);
    }

    #[test]
    fn horizontal_rules_span_the_width() {
        let lines = render_markdown_lines("a\n---\nb", 12);
        let rule = lines.iter().find(|l| l.kind == MarkdownKind::Rule).unwrap();
        assert_eq!(rule.text.chars().count(), 12);
    }

    #[test]
    fn fenced_code_in_agent_output_preserves_indentation() {
        let lines = render_markdown_lines("text\n```rust\n    fn main() {}\n```\nafter", 60);
        let code: Vec<&str> = lines
            .iter()
            .filter(|l| l.kind == MarkdownKind::Code)
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(code, vec!["    fn main() {}"]);
    }

    #[test]
    fn tables_render_with_separators_and_a_rule() {
        let src = "| Name | Role |\n| --- | --- |\n| sqlv | viewer |";
        let lines = render_markdown_lines(src, 60);
        let header = lines.iter().find(|l| l.kind == MarkdownKind::TableHeader).unwrap();
        assert!(header.text.contains(" │ "), "{header:?}");
        assert!(lines.iter().any(|l| l.kind == MarkdownKind::TableRule));
        let row = lines.iter().find(|l| l.kind == MarkdownKind::Table).unwrap();
        assert!(row.text.contains("sqlv"));
        assert!(row.text.contains("viewer"));
    }

    #[test]
    fn table_alignment_markers_are_honoured() {
        let src = "| l | c | r |\n| :--- | :---: | ---: |\n| a | b | c |";
        let lines = render_markdown_lines(src, 60);
        let row = lines.iter().find(|l| l.kind == MarkdownKind::Table).unwrap();
        let cells: Vec<&str> = row.text.split(" │ ").collect();
        assert_eq!(cells.len(), 3);
        assert!(cells[0].starts_with('a'), "left aligned: {:?}", cells[0]);
        assert!(cells[2].ends_with('c'), "right aligned: {:?}", cells[2]);
    }

    #[test]
    fn table_cells_strip_bold_but_keep_backticks() {
        let src = "| **Name** | `code` |\n| --- | --- |\n| a | b |";
        let lines = render_markdown_lines(src, 60);
        let header = lines.iter().find(|l| l.kind == MarkdownKind::TableHeader).unwrap();
        assert!(header.text.contains("Name"));
        assert!(!header.text.contains("**"));
        assert!(header.text.contains("`code`"));
    }

    #[test]
    fn narrow_tables_are_clipped_to_the_available_width() {
        let src = "| a very long header | another long one |\n| --- | --- |\n| x | y |";
        let lines = render_markdown_lines(src, 18);
        for l in lines
            .iter()
            .filter(|l| matches!(l.kind, MarkdownKind::TableHeader | MarkdownKind::Table | MarkdownKind::TableRule))
        {
            assert!(l.text.chars().count() <= 18, "too wide: {:?}", l.text);
        }
    }

    #[test]
    fn malformed_tables_fall_back_to_plain_text() {
        // Delimiter row with too few dashes is not a table.
        let src = "| a | b |\n| - | - |\n| c | d |";
        let lines = render_markdown_lines(src, 60);
        assert!(lines.iter().all(|l| l.kind != MarkdownKind::TableHeader));
    }

    #[test]
    fn pipes_inside_a_fence_are_not_a_table() {
        let src = "```\n| a | b |\n| --- | --- |\n| c | d |\n```";
        let lines = render_markdown_lines(src, 60);
        assert!(lines.iter().all(|l| l.kind != MarkdownKind::TableHeader));
        assert!(lines.iter().any(|l| l.kind == MarkdownKind::Code));
    }

    #[test]
    fn edit_payloads_render_as_a_unified_diff() {
        let src = r#"{"path":"src/main.zig","edits":[{"oldText":"const a = 1;\nconst b = 2;","newText":"const a = 1;\nconst b = 3;"}]}"#;
        let lines = render_markdown_lines(src, 60);
        assert_eq!(lines[0].kind, MarkdownKind::DiffHeader);
        assert_eq!(lines[0].text, "edit src/main.zig");
        let body: Vec<&str> = lines
            .iter()
            .filter(|l| {
                matches!(
                    l.kind,
                    MarkdownKind::DiffContext | MarkdownKind::DiffRemoved | MarkdownKind::DiffAdded
                )
            })
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(
            body,
            vec!["  const a = 1;", "- const b = 2;", "+ const b = 3;"]
        );
    }

    #[test]
    fn fenced_edit_payloads_are_also_detected() {
        let src = "```json\n{\"path\":\"a.rs\",\"edits\":[{\"oldText\":\"x\",\"newText\":\"y\"}]}\n```";
        let lines = render_markdown_lines(src, 60);
        assert_eq!(lines[0].kind, MarkdownKind::DiffHeader);
        assert_eq!(lines[0].text, "edit a.rs");
    }

    #[test]
    fn large_edits_degrade_to_removals_then_additions() {
        let old: String = (0..80).map(|i| format!("old {i}\n")).collect();
        let new: String = (0..80).map(|i| format!("new {i}\n")).collect();
        let out = diff_lines(&old, &new);
        let removed = out.iter().filter(|(k, _)| *k == MarkdownKind::DiffRemoved).count();
        let added = out.iter().filter(|(k, _)| *k == MarkdownKind::DiffAdded).count();
        assert_eq!(removed, 80);
        assert_eq!(added, 80);
        assert!(out.iter().all(|(k, _)| *k != MarkdownKind::DiffContext));
    }

    #[test]
    fn diff_lines_tolerate_escaped_newlines() {
        assert_eq!(split_diff_lines("a\\nb"), vec!["a", "b"]);
        assert_eq!(split_diff_lines("a\nb\n"), vec!["a", "b"]);
    }

    #[test]
    fn long_lines_wrap_at_word_boundaries() {
        let lines = render_markdown_lines("alpha beta gamma delta epsilon", 12);
        assert!(lines.len() > 1);
        for l in &lines {
            assert!(l.text.chars().count() <= 12, "{:?}", l.text);
        }
        assert!(lines[0].text.ends_with("beta") || lines[0].text.ends_with("alpha"));
    }

    #[test]
    fn code_lines_wrap_without_losing_leading_space() {
        let lines = render_literal_lines("```\n        deeply indented code line here\n```", 20);
        let code: Vec<&str> = lines
            .iter()
            .filter(|l| l.kind == MarkdownKind::Code)
            .map(|l| l.text.as_str())
            .collect();
        assert!(code[0].starts_with("        "), "{code:?}");
    }

    #[test]
    fn empty_content_yields_a_single_blank_line() {
        let lines = render_markdown_lines("", 40);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].kind, MarkdownKind::Blank);
    }

    #[test]
    fn trailing_blank_lines_are_trimmed() {
        let lines = render_markdown_lines("text\n\n\n\n", 40);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].kind, MarkdownKind::Normal);
    }

    #[test]
    fn tool_lines_collapse_to_a_single_clipped_line() {
        let lines = render_tool_lines("read   src/main.rs\n\n  extra", 20);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "read src/main.rs ext");
    }
}
