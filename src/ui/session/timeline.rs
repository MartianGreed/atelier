//! Turning a session log into renderable timeline blocks.
//!
//! The stored log is raw backend output; the timeline is an edited view of it:
//! bookkeeping entries are hidden, streamed agent chunks are re-joined into
//! messages, and a burst of tool lifecycle events collapses to a single row.

use crate::state::{LogEntry, LogKind, INLINE_STREAM_META};
use crate::ui::session::markdown::{
    render_literal_lines, render_markdown_lines, render_tool_lines, MarkdownLine,
};
use crate::ui::session::tool_body::{render_tool_body, tool_change_badge};
use crate::ui::text::normalize_single_line;

/// Gutter geometry shared by the timeline's rows.
pub const TIME_COL: u16 = 2;
pub const TIME_W: u16 = 5;
pub const RAIL_COL: u16 = 11;
pub const CONTENT_X: u16 = 15;

/// Separator between a tool's name and its detail, as emitted by the parsers.
const TOOL_DETAIL_SEPARATOR: &str = " — ";

// The gutter columns must not overlap.
const _: () = assert!(TIME_COL + TIME_W < RAIL_COL);
const _: () = assert!(RAIL_COL + 2 < CONTENT_X);

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TimelineEntry {
    /// Index of the first [`LogEntry`] folded into this row.
    ///
    /// The row's stable identity, and the key expansion is remembered by.
    /// Timeline indices shift as the tail merges and argument echoes are
    /// retroactively dropped; log indices never do, because appending to the
    /// log cannot renumber what came before it.
    pub log_index: usize,
    pub timestamp_ms: i64,
    pub kind: LogKind,
    pub content: String,
    pub meta: String,
    /// A file-mutating tool call's raw input JSON; empty for every other row.
    pub payload: String,
    pub attachments: Vec<crate::state::LogAttachment>,
    /// Is this row's body currently shown? Only ever true for an expandable
    /// tool row, so a stale expansion can never claim height nothing paints.
    pub expanded: bool,
    /// Body lines, built once per frame at the width the timeline will draw
    /// them. Empty unless `expanded`.
    pub body: Vec<MarkdownLine>,
    /// `24 lines` / `+3 -1`. Empty means the row has nothing to expand, which
    /// is the single predicate [`TimelineEntry::expandable`] reads.
    pub change_badge: String,
}

impl TimelineEntry {
    fn from_log(e: &LogEntry, log_index: usize) -> Self {
        Self {
            log_index,
            timestamp_ms: e.timestamp_ms,
            kind: e.kind,
            content: e.content.clone(),
            meta: e.meta.clone(),
            payload: String::new(),
            attachments: e.attachments.clone(),
            expanded: false,
            body: Vec::new(),
            change_badge: String::new(),
        }
    }

    /// Does this row have a body worth opening?
    pub fn expandable(&self) -> bool {
        !self.change_badge.is_empty()
    }
}

/// Does this line describe a backend failure?
///
/// Shared by [`session_busy`] (a failure terminates the turn) and the timeline
/// visuals (a failure renders red). Matches both the structured `meta ==
/// "error"` form and the literal error strings — the latter matters for logs
/// already on disk, written before failures carried a terminal entry.
pub fn is_error_line(kind: LogKind, content: &str, meta: &str) -> bool {
    if kind != LogKind::Agent {
        return false;
    }
    if meta == "error" {
        return true;
    }
    content.starts_with("(failed")
        || content.starts_with("(stdout read failed)")
        || content.starts_with("(wait failed)")
        || content.starts_with("(no stdout from child)")
        || content.contains(" exited with code ")
        || content == "backend terminated abnormally"
        || content.ends_with("terminated abnormally")
}

/// Is a turn currently in flight?
///
/// True when the log has a user entry not yet followed by a *terminal* entry.
/// A turn terminates with a `Complete` entry (success, cancel, or failure) —
/// but an error line also counts, tolerating logs written by builds that ended
/// failed turns without one. Those would otherwise animate as "working" forever
/// and refuse `/clear`.
pub fn session_busy(log: &[LogEntry]) -> bool {
    let Some(last_user) = log.iter().rposition(|e| e.kind == LogKind::User) else {
        return false;
    };
    let last_terminal = log.iter().rposition(|e| {
        e.kind == LogKind::Complete || is_error_line(e.kind, &e.content, &e.meta)
    });
    match last_terminal {
        Some(t) => last_user > t,
        None => true,
    }
}

/// The animated "working…" label, cycling with the tick counter.
pub fn busy_status_label(busy: bool, tick: u32) -> &'static str {
    if !busy {
        return "running";
    }
    match tick % 4 {
        0 => "working",
        1 => "working.",
        2 => "working..",
        _ => "working...",
    }
}

/// Bookkeeping entries never shown in the transcript.
fn is_hidden_timeline_entry(e: &LogEntry) -> bool {
    if e.kind == LogKind::Complete {
        return true;
    }
    let t = e.content.trim();
    t == "Turn complete." || t == "Turn complete"
}

/// A streamed JSON blob echoing a tool's arguments, immediately before the tool
/// entry itself — noise, not transcript.
fn is_tool_argument_echo(e: &LogEntry) -> bool {
    if e.kind != LogKind::Agent || e.meta != INLINE_STREAM_META {
        return false;
    }
    let t = e.content.trim();
    t.starts_with('{')
        && t.ends_with('}')
        && (t.contains("command") || t.contains("path") || t.contains("edits"))
}

fn is_tool_start_meta(meta: &str) -> bool {
    meta.contains("start") || meta == "tool_use"
}

fn is_tool_lifecycle_meta(meta: &str) -> bool {
    meta.contains("tool_") || meta.contains("toolExecution")
}

/// The tool's name, when the meta carries one rather than a lifecycle marker.
fn tool_name_from_meta(meta: &str) -> Option<&str> {
    if let Some(rest) = meta.strip_prefix("tool:") {
        return Some(rest);
    }
    if is_tool_lifecycle_meta(meta) || meta.is_empty() {
        return None;
    }
    Some(meta)
}

/// Build the renderable timeline from a session log.
///
/// `expanded` holds the log indices of tool rows whose body is open, and
/// `width` is the column count those bodies will be drawn at — the body is
/// built here, once per frame, rather than in `height_of`, which runs for every
/// entry on every frame and would otherwise rebuild a whole file's worth of
/// lines several times per frame.
///
/// Callers that only want the row *structure* — how many rows there are, or
/// which log entry a row belongs to — may pass `&[]` and `0`: neither the entry
/// count nor `log_index` depends on expansion or width.
pub fn timeline_entries(log: &[LogEntry], expanded: &[usize], width: u16) -> Vec<TimelineEntry> {
    let visible: Vec<usize> = (0..log.len())
        .filter(|&i| !is_hidden_timeline_entry(&log[i]))
        .collect();

    let mut out: Vec<TimelineEntry> = Vec::new();
    let mut vi = 0usize;

    while vi < visible.len() {
        let log_index = visible[vi];
        let entry = &log[log_index];

        // Drop an argument echo when a tool entry follows it.
        if is_tool_argument_echo(entry) {
            let next_is_tool = visible
                .get(vi + 1)
                .map(|&j| log[j].kind == LogKind::Tool)
                .unwrap_or(false);
            if next_is_tool {
                vi += 1;
                continue;
            }
        }

        if entry.kind == LogKind::Tool {
            // Consume the run of tool entries belonging to this one call.
            let mut run: Vec<&LogEntry> = Vec::new();
            let mut seen_start = false;
            while vi < visible.len() {
                let e = &log[visible[vi]];
                if e.kind != LogKind::Tool {
                    break;
                }
                if is_tool_start_meta(&e.meta) {
                    if seen_start {
                        break;
                    }
                    seen_start = true;
                }
                run.push(e);
                vi += 1;
            }
            out.push(compact_tool_run(&run, log_index, expanded, width));
            continue;
        }

        if entry.kind == LogKind::Agent {
            if let Some(last) = out.last_mut() {
                if last.kind == LogKind::Agent {
                    let inline =
                        last.meta == INLINE_STREAM_META || entry.meta == INLINE_STREAM_META;
                    if !inline {
                        last.content.push('\n');
                    }
                    last.content.push_str(&entry.content);
                    if !entry.meta.is_empty() {
                        last.meta = entry.meta.clone();
                    }
                    vi += 1;
                    continue;
                }
            }
        }

        out.push(TimelineEntry::from_log(entry, log_index));
        vi += 1;
    }

    out
}

/// Fold a run of tool lifecycle events into one row.
fn compact_tool_run(
    run: &[&LogEntry],
    log_index: usize,
    expanded: &[usize],
    width: u16,
) -> TimelineEntry {
    let mut name: Option<String> = None;
    let mut args: Option<String> = None;
    let mut outputs: Vec<String> = Vec::new();

    for e in run {
        let (this_name, detail) = match e.content.split_once(TOOL_DETAIL_SEPARATOR) {
            Some((n, d)) => (n.trim().to_string(), Some(d.trim().to_string())),
            None => (e.content.trim().to_string(), None),
        };
        if name.is_none() && !this_name.is_empty() {
            name = Some(this_name);
        }
        if name.is_none() {
            if let Some(n) = tool_name_from_meta(&e.meta) {
                name = Some(n.to_string());
            }
        }
        let Some(d) = detail else { continue };
        if d.is_empty() {
            continue;
        }
        if args.is_none() {
            args = Some(d);
        } else if args.as_deref() != Some(d.as_str()) && !outputs.contains(&d) {
            outputs.push(d);
        }
    }

    let mut content = args.unwrap_or_default();
    for o in outputs {
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&o);
    }

    // The payload rides on whichever lifecycle event carried the tool's input:
    // claude puts it on the `tool_use`, pi on `tool_execution_start`, and the
    // closing event has none.
    let payload = run
        .iter()
        .map(|e| e.payload.as_str())
        .find(|p| !p.is_empty())
        .unwrap_or_default()
        .to_string();
    let change_badge = tool_change_badge(&payload);
    // An unexpandable row can never be expanded, however stale the set is.
    let expanded = !change_badge.is_empty() && expanded.contains(&log_index);
    let body = if expanded {
        render_tool_body(&payload, width)
    } else {
        Vec::new()
    };

    let first = run.first();
    TimelineEntry {
        log_index,
        timestamp_ms: first.map(|e| e.timestamp_ms).unwrap_or(0),
        kind: LogKind::Tool,
        content,
        meta: name.unwrap_or_default(),
        payload,
        attachments: first.map(|e| e.attachments.clone()).unwrap_or_default(),
        expanded,
        body,
        change_badge,
    }
}

/// One-line summary drawn beside a collapsed tool row.
pub fn tool_inline_summary(entry: &TimelineEntry) -> String {
    let compacted = normalize_single_line(&entry.content);
    match (entry.meta.is_empty(), compacted.is_empty()) {
        (false, false) => format!("{} - {}", entry.meta, compacted),
        (false, true) => entry.meta.clone(),
        (true, false) => compacted,
        (true, true) => String::new(),
    }
}

/// Does this entry look like a backend failure rather than transcript?
pub fn is_error_timeline_entry(e: &TimelineEntry) -> bool {
    is_error_line(e.kind, &e.content, &e.meta)
}

/// The gutter label for an entry.
pub fn timeline_label(kind: LogKind, backend: &str) -> &str {
    match kind {
        LogKind::User => "YOU",
        LogKind::Agent => {
            if backend.is_empty() {
                "agent"
            } else {
                backend
            }
        }
        LogKind::Reasoning => "REASONING",
        LogKind::Tool => "TOOL",
        LogKind::Complete => "COMPLETE",
    }
}

/// `HH:MM` in UTC — the Zig version applied no timezone offset either.
pub fn format_time_of_day(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let hours = secs.div_euclid(3600).rem_euclid(24);
    let minutes = secs.div_euclid(60).rem_euclid(60);
    format!("{hours:02}:{minutes:02}")
}

/// Wrapped display lines for an entry's body.
pub fn entry_display_lines(entry: &TimelineEntry, width: u16) -> Vec<MarkdownLine> {
    match entry.kind {
        LogKind::User => render_literal_lines(&entry.content, width),
        // Already built at the drawing width by `timeline_entries`.
        LogKind::Tool if entry.expanded => entry.body.clone(),
        LogKind::Tool => render_tool_lines(&entry.content, width),
        _ => render_markdown_lines(&entry.content, width),
    }
}

/// Rows the attachment chips occupy above an entry's text.
pub fn measure_attachment_rows(attachments: &[crate::state::LogAttachment], width: u16) -> u16 {
    if attachments.is_empty() || width == 0 {
        return 0;
    }
    let mut rows: u16 = 1;
    let mut x: u16 = 0;
    for a in attachments {
        let chip_w = crate::ui::text::width(&a.label) + 2;
        let needed = if x == 0 { chip_w } else { chip_w + 1 };
        if x + needed > width && x > 0 {
            rows += 1;
            x = chip_w;
        } else {
            x += needed;
        }
    }
    rows
}

/// Does this kind render inside a card, or bare against the timeline?
///
/// The single source of truth for both the measuring side ([`height_of`]) and
/// the painting side (`visual_for`). They previously each decided it, and
/// disagreed about tools — invisible only because tool rows returned early
/// before either branch ran. A divergence here is silent geometry corruption:
/// measured height stops matching drawn height and every row below drifts.
pub fn entry_is_boxed(kind: LogKind) -> bool {
    match kind {
        LogKind::User | LogKind::Agent | LogKind::Complete => true,
        LogKind::Tool | LogKind::Reasoning => false,
    }
}

/// Total rows an entry's block occupies, including its label row.
pub fn height_of(entry: &TimelineEntry, width: u16) -> u16 {
    // Tool calls are timeline metadata, not transcript content — until one is
    // expanded, when the label row is followed by the body, unboxed. O(1): the
    // body was built once, in `timeline_entries`.
    if entry.kind == LogKind::Tool {
        if !entry.expanded {
            return 1;
        }
        return 1u16.saturating_add(entry.body.len() as u16);
    }
    let boxed = entry_is_boxed(entry.kind);
    let body_w = if boxed { width.saturating_sub(6) } else { width };
    let wrapped = entry_display_lines(entry, body_w).len() as u16;

    if !boxed {
        return 1 + wrapped;
    }
    let attachment_rows = if entry.kind == LogKind::User {
        measure_attachment_rows(&entry.attachments, body_w)
    } else {
        0
    };
    let attachment_pad = u16::from(attachment_rows > 0);
    let body_h = (attachment_rows + attachment_pad + wrapped + 2).max(4);
    1 + body_h
}

/// Total height of every entry plus a blank row between them.
pub fn timeline_content_height(entries: &[TimelineEntry], width: u16) -> u16 {
    let mut total: u16 = 0;
    for (i, e) in entries.iter().enumerate() {
        total = total.saturating_add(height_of(e, width));
        if i + 1 < entries.len() {
            total = total.saturating_add(1);
        }
    }
    total
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Viewport {
    pub top: u16,
    pub bottom: u16,
}

/// The visible row range, anchored to the bottom.
///
/// `scroll_from_bottom` of 0 pins the view to the latest entry; larger values
/// move *back* through history.
pub fn timeline_viewport(total_h: u16, viewport_h: u16, scroll_from_bottom: u16) -> Viewport {
    if total_h == 0 || viewport_h == 0 {
        return Viewport { top: 0, bottom: 0 };
    }
    let max_scroll = total_h.saturating_sub(viewport_h);
    let scroll = scroll_from_bottom.min(max_scroll);
    let top = max_scroll - scroll;
    let bottom = total_h.min(top + viewport_h);
    Viewport { top, bottom }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Visibility {
    /// Row within the viewport where drawing starts.
    pub draw_y: u16,
    /// Rows of the block scrolled off the top.
    pub clip_top: u16,
    pub height: u16,
}

pub fn timeline_entry_visibility(
    block_start: u16,
    block_h: u16,
    vp: Viewport,
) -> Option<Visibility> {
    let block_end = block_start.saturating_add(block_h);
    let visible_top = block_start.max(vp.top);
    let visible_bottom = block_end.min(vp.bottom);
    if visible_top >= visible_bottom {
        return None;
    }
    Some(Visibility {
        draw_y: visible_top - vp.top,
        clip_top: visible_top - block_start,
        height: visible_bottom - visible_top,
    })
}

/// Keep the scroll offset within the scrollable range.
pub fn clamp_timeline_scroll_rows(scroll: &mut u16, total_h: u16, viewport_h: u16) {
    *scroll = (*scroll).min(total_h.saturating_sub(viewport_h));
}

/// Geometry of the timeline body, recorded each frame for mouse hit-testing.
///
/// `body` is in absolute screen coordinates, matching crossterm mouse events.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TimelineHit {
    pub body: ratatui::layout::Rect,
    pub vp: Viewport,
    pub content_w: u16,
}

/// The entry whose block contains `content_row`, mirroring the render loop's
/// row accumulation. The blank gap row between entries belongs to no one.
pub fn entry_at_row(entries: &[TimelineEntry], width: u16, content_row: u16) -> Option<usize> {
    let mut row: u16 = 0;
    for (i, entry) in entries.iter().enumerate() {
        let block_h = height_of(entry, width);
        if content_row < row.saturating_add(block_h) {
            return (content_row >= row).then_some(i);
        }
        row = row.saturating_add(block_h);
        if i + 1 < entries.len() {
            row = row.saturating_add(1);
        }
    }
    None
}

/// The content row an entry's block starts at, and how tall it is. Mirrors the
/// render loop's accumulation exactly, like [`entry_at_row`].
pub fn entry_span(entries: &[TimelineEntry], width: u16, index: usize) -> Option<(u16, u16)> {
    let mut row: u16 = 0;
    for (i, entry) in entries.iter().enumerate() {
        let block_h = height_of(entry, width);
        if i == index {
            return Some((row, block_h));
        }
        row = row.saturating_add(block_h);
        if i + 1 < entries.len() {
            row = row.saturating_add(1);
        }
    }
    None
}

/// The bottom-anchored scroll offset that brings content rows `[start,
/// start + h)` into view, moving as little as possible.
///
/// Inverts [`timeline_viewport`]: that reads `top = max_scroll - scroll`, so
/// choosing a desired `top` and solving back for `scroll` keeps the two in
/// agreement. Inverting rather than tracking `top` directly is what preserves
/// auto-follow — revealing the last entry lands on `scroll == 0`, which is the
/// pinned-to-latest state streamed output keeps writing into.
pub fn scroll_to_reveal(
    total_h: u16,
    viewport_h: u16,
    scroll_from_bottom: u16,
    start: u16,
    h: u16,
) -> u16 {
    if total_h == 0 || viewport_h == 0 {
        return scroll_from_bottom;
    }
    let max_scroll = total_h.saturating_sub(viewport_h);
    let current = scroll_from_bottom.min(max_scroll);
    let top = max_scroll - current;

    let desired_top = if h >= viewport_h || start < top {
        // Taller than the viewport, or scrolled off the top: pin its head.
        start
    } else if start.saturating_add(h) > top.saturating_add(viewport_h) {
        // Off the bottom: pull up just enough to land its last row.
        (start + h) - viewport_h
    } else {
        return current;
    };
    max_scroll.saturating_sub(desired_top.min(max_scroll))
}

/// The text a click on this entry places on the clipboard.
pub fn entry_copy_text(entry: &TimelineEntry) -> String {
    if entry.kind != LogKind::Tool {
        return entry.content.clone();
    }
    match (entry.meta.is_empty(), entry.content.is_empty()) {
        (false, false) => format!("{}{}{}", entry.meta, TOOL_DETAIL_SEPARATOR, entry.content),
        (false, true) => entry.meta.clone(),
        (true, _) => entry.content.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::LogAttachment;

    /// Test-only so production code never gets a meaningless default kind.
    impl Default for TimelineEntry {
        fn default() -> Self {
            Self {
                log_index: 0,
                timestamp_ms: 0,
                kind: LogKind::Agent,
                content: String::new(),
                meta: String::new(),
                payload: String::new(),
                attachments: Vec::new(),
                expanded: false,
                body: Vec::new(),
                change_badge: String::new(),
            }
        }
    }

    fn entry(kind: LogKind, content: &str, meta: &str) -> LogEntry {
        LogEntry::new(0, kind, content).with_meta(meta)
    }

    /// The common case: structure only, no expansion, no geometry.
    fn entries(log: &[LogEntry]) -> Vec<TimelineEntry> {
        timeline_entries(log, &[], 80)
    }

    #[test]
    fn session_busy_tracks_user_versus_completion_order() {
        assert!(!session_busy(&[]));
        assert!(session_busy(&[entry(LogKind::User, "go", "")]));
        assert!(!session_busy(&[
            entry(LogKind::User, "go", ""),
            entry(LogKind::Complete, "Turn complete.", ""),
        ]));
        assert!(session_busy(&[
            entry(LogKind::User, "go", ""),
            entry(LogKind::Complete, "Turn complete.", ""),
            entry(LogKind::User, "again", ""),
        ]));
    }

    #[test]
    fn a_failed_turn_reads_as_terminated_not_busy() {
        // The turn now ends with an explicit Complete entry.
        assert!(!session_busy(&[
            entry(LogKind::User, "go", ""),
            entry(LogKind::Agent, "claude exited with code 1\nInvalid API key", "error"),
            entry(LogKind::Complete, "Turn failed.", "error"),
        ]));
        // A new user prompt after the failure starts a fresh busy turn.
        assert!(session_busy(&[
            entry(LogKind::User, "go", ""),
            entry(LogKind::Complete, "Turn failed.", "error"),
            entry(LogKind::User, "retry", ""),
        ]));
    }

    #[test]
    fn legacy_logs_ending_in_a_bare_error_line_are_not_busy() {
        // Sessions written before failures carried a terminal Complete entry:
        // the log just stops at the error line. Each recognized variant must
        // read as terminated, or the spinner runs forever and /clear refuses.
        let legacy_tails: &[(&str, &str)] = &[
            ("claude exited with code 1", "error"),
            ("(failed to spawn claude)", "No such file or directory"),
            ("(wait failed)", "EPIPE"),
            ("(stdout read failed)", "broken pipe"),
            ("(no stdout from child)", ""),
            ("(failed to resolve project directory)", "not found"),
            ("(failed to start backend)", "spawn error"),
            ("backend terminated abnormally", "pi"),
        ];
        for (content, meta) in legacy_tails {
            assert!(
                !session_busy(&[
                    entry(LogKind::User, "go", ""),
                    entry(LogKind::Agent, content, meta),
                ]),
                "should be terminal: ({content:?}, {meta:?})"
            );
        }
    }

    #[test]
    fn ordinary_agent_output_does_not_terminate_a_turn() {
        // The heuristics must not overreach: mid-turn agent text keeps busy on.
        for content in [
            "Here is the plan.",
            "The command failed with an error, retrying.",
            "I ran (failed tests are listed below) the suite",
        ] {
            // Only the first two should stay busy — the third *starts with*
            // a normal word, not "(failed".
            assert!(
                session_busy(&[
                    entry(LogKind::User, "go", ""),
                    entry(LogKind::Agent, content, ""),
                ]),
                "should still be busy: {content:?}"
            );
        }
    }

    #[test]
    fn busy_label_cycles_through_four_phases() {
        assert_eq!(busy_status_label(false, 0), "running");
        assert_eq!(busy_status_label(true, 0), "working");
        assert_eq!(busy_status_label(true, 1), "working.");
        assert_eq!(busy_status_label(true, 2), "working..");
        assert_eq!(busy_status_label(true, 3), "working...");
        assert_eq!(busy_status_label(true, 4), "working");
    }

    #[test]
    fn completion_noise_is_hidden_from_the_transcript() {
        let log = vec![
            entry(LogKind::User, "go", ""),
            entry(LogKind::Complete, "Turn complete.", "task complete"),
            entry(LogKind::Agent, "Turn complete.", ""),
        ];
        let t = entries(&log);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].kind, LogKind::User);
    }

    #[test]
    fn consecutive_agent_entries_merge_with_a_newline() {
        let log = vec![
            LogEntry::new(10, LogKind::Agent, "first"),
            LogEntry::new(20, LogKind::Agent, "second"),
        ];
        let t = entries(&log);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].content, "first\nsecond");
        assert_eq!(t[0].timestamp_ms, 10, "the group keeps the first timestamp");
    }

    #[test]
    fn streamed_chunks_join_without_a_separator() {
        let log = vec![
            entry(LogKind::Agent, "hel", INLINE_STREAM_META),
            entry(LogKind::Agent, "lo", INLINE_STREAM_META),
            entry(LogKind::Agent, " there", INLINE_STREAM_META),
        ];
        let t = entries(&log);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].content, "hello there");
    }

    #[test]
    fn a_user_message_splits_agent_groups() {
        let log = vec![
            LogEntry::new(1, LogKind::Agent, "a"),
            LogEntry::new(2, LogKind::User, "ask"),
            LogEntry::new(3, LogKind::Agent, "b"),
        ];
        let t = entries(&log);
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].content, "a");
        assert_eq!(t[2].content, "b");
    }

    #[test]
    fn completion_noise_does_not_break_agent_grouping() {
        let log = vec![
            LogEntry::new(1, LogKind::Agent, "a"),
            entry(LogKind::Complete, "Turn complete.", "task complete"),
            LogEntry::new(3, LogKind::Agent, "b"),
        ];
        let t = entries(&log);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].content, "a\nb");
    }

    #[test]
    fn a_pi_tool_lifecycle_collapses_to_one_row() {
        let log = vec![
            entry(LogKind::Agent, "{\"command\":\"pwd\"}", INLINE_STREAM_META),
            entry(LogKind::Tool, "bash — pwd", "tool_execution_start"),
            entry(LogKind::Tool, "bash — pwd", "tool_execution_update"),
            entry(LogKind::Tool, "bash — /home/me", "tool_execution_end"),
        ];
        let t = entries(&log);
        assert_eq!(t.len(), 1, "the JSON echo and all three events collapse");
        assert_eq!(t[0].kind, LogKind::Tool);
        assert_eq!(t[0].meta, "bash");
        assert_eq!(t[0].content, "pwd\n/home/me");
    }

    #[test]
    fn two_separate_tool_calls_stay_separate() {
        let log = vec![
            entry(LogKind::Tool, "read — a.rs", "tool_execution_start"),
            entry(LogKind::Tool, "read — ok", "tool_execution_end"),
            entry(LogKind::Tool, "bash — pwd", "tool_execution_start"),
        ];
        let t = entries(&log);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].meta, "read");
        assert_eq!(t[1].meta, "bash");
    }

    #[test]
    fn a_json_echo_with_no_following_tool_is_kept() {
        let log = vec![entry(
            LogKind::Agent,
            "{\"command\":\"pwd\"}",
            INLINE_STREAM_META,
        )];
        let t = entries(&log);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].kind, LogKind::Agent);
    }

    #[test]
    fn tool_rows_are_one_line_tall_with_an_inline_summary() {
        let log = vec![entry(
            LogKind::Tool,
            "read — line one\n line two\n\nline three",
            "tool_execution_start",
        )];
        let t = entries(&log);
        assert_eq!(height_of(&t[0], 80), 1);
        assert_eq!(
            tool_inline_summary(&t[0]),
            "read - line one line two line three"
        );
    }

    /// A `Write` of three lines, the shape the timeline can expand.
    fn tool_write() -> LogEntry {
        entry(LogKind::Tool, "Write — a.rs", "tool_use")
            .with_payload(r#"{"file_path":"a.rs","content":"one\ntwo\nthree"}"#)
    }

    #[test]
    fn a_payloadless_tool_row_is_still_one_line() {
        // The guarantee for sessions reopened from disk, whose payloads are
        // gone: they must render exactly as they always did.
        let log = vec![entry(LogKind::Tool, "Bash — pwd", "tool_use")];
        let t = entries(&log);
        assert!(!t[0].expandable());
        assert!(t[0].change_badge.is_empty());
        assert_eq!(height_of(&t[0], 80), 1);
    }

    #[test]
    fn an_expanded_tool_row_is_as_tall_as_its_body() {
        let log = vec![tool_write()];

        let collapsed = &entries(&log)[0];
        assert!(collapsed.expandable());
        assert_eq!(collapsed.change_badge, "3 lines");
        assert_eq!(height_of(collapsed, 80), 1, "collapsed by default");

        let expanded = &timeline_entries(&log, &[0], 80)[0];
        assert!(expanded.expanded);
        assert_eq!(height_of(expanded, 80), 1 + 3, "label row plus the body");
    }

    #[test]
    fn a_stale_expansion_cannot_claim_height_nothing_paints() {
        // The log index is expanded, but the row has no body to show.
        let log = vec![entry(LogKind::Tool, "Bash — pwd", "tool_use")];
        let t = timeline_entries(&log, &[0], 80);
        assert!(!t[0].expanded);
        assert_eq!(height_of(&t[0], 80), 1);
    }

    #[test]
    fn tool_row_height_is_independent_of_width() {
        // Bodies clip rather than wrap, so a resize cannot desync the measuring
        // side from the drawing side mid-scroll.
        let log = vec![tool_write()];
        let narrow = timeline_entries(&log, &[0], 20);
        let wide = timeline_entries(&log, &[0], 200);
        assert_eq!(height_of(&narrow[0], 20), height_of(&wide[0], 200));
    }

    #[test]
    fn a_tool_run_carries_the_first_payload_forward() {
        // pi reports the input on the opening event; the closing one has none.
        let log = vec![
            tool_write().with_meta("tool_execution_start"),
            entry(LogKind::Tool, "Write — ok", "tool_execution_end"),
        ];
        let t = entries(&log);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].change_badge, "3 lines");
        assert_eq!(t[0].log_index, 0);
    }

    #[test]
    fn entry_span_agrees_with_entry_at_row_including_expanded_rows() {
        // The four places that accumulate rows must land on the same answer, or
        // clicks hit the wrong entry and the scroll drifts.
        let log = vec![
            entry(LogKind::User, "go", ""),
            tool_write(),
            entry(LogKind::Agent, "done", ""),
        ];
        let t = timeline_entries(&log, &[1], 80);
        assert!(t[1].expanded, "the tool row is at log index 1");

        // Sweep every content row: each must resolve to the entry whose span
        // contains it, and the gap rows between blocks to nothing.
        let total = timeline_content_height(&t, 80);
        let spans: Vec<(u16, u16)> = (0..t.len())
            .map(|i| entry_span(&t, 80, i).unwrap())
            .collect();
        for row in 0..total {
            let owner = spans
                .iter()
                .position(|(start, h)| row >= *start && row < start + h);
            assert_eq!(entry_at_row(&t, 80, row), owner, "row {row}");
        }
        assert_eq!(entry_span(&t, 80, t.len()), None);
    }

    #[test]
    fn revealing_moves_only_when_the_row_is_out_of_view() {
        // 100 rows of content in a 10-row viewport: max_scroll is 90.
        assert_eq!(scroll_to_reveal(100, 10, 0, 92, 3), 0, "already visible");
        assert_eq!(scroll_to_reveal(100, 10, 0, 50, 3), 40, "off the top");
        assert_eq!(scroll_to_reveal(100, 10, 60, 40, 5), 55, "off the bottom");
        assert_eq!(
            scroll_to_reveal(100, 10, 0, 20, 40),
            70,
            "taller than the viewport pins its head"
        );
        assert_eq!(
            scroll_to_reveal(100, 10, 50, 95, 5),
            0,
            "revealing the last entry restores auto-follow"
        );
        assert_eq!(scroll_to_reveal(0, 10, 5, 0, 1), 5, "nothing to scroll");
        assert_eq!(scroll_to_reveal(100, 0, 5, 0, 1), 5);
    }

    #[test]
    fn boxed_entries_have_a_minimum_height() {
        let t = TimelineEntry {
            timestamp_ms: 0,
            kind: LogKind::Agent,
            content: "short".into(),
            meta: String::new(),
            attachments: vec![],
            ..Default::default()
        };
        assert!(height_of(&t, 80) >= 4);

        let reasoning = TimelineEntry {
            kind: LogKind::Reasoning,
            ..t.clone()
        };
        assert_eq!(height_of(&reasoning, 80), 2, "reasoning is unboxed");
    }

    #[test]
    fn attachments_make_a_user_entry_taller() {
        let base = TimelineEntry {
            timestamp_ms: 0,
            kind: LogKind::User,
            content: "count these".into(),
            meta: String::new(),
            attachments: vec![],
            ..Default::default()
        };
        let with = TimelineEntry {
            attachments: vec![LogAttachment {
                kind: crate::state::LogAttachmentKind::Image,
                label: "shot.png".into(),
            }],
            ..base.clone()
        };
        assert!(height_of(&with, 80) > height_of(&base, 80));
    }

    #[test]
    fn multiline_entries_are_taller_than_single_line_ones() {
        let one = TimelineEntry {
            timestamp_ms: 0,
            kind: LogKind::Agent,
            content: "one".into(),
            meta: String::new(),
            attachments: vec![],
            ..Default::default()
        };
        let many = TimelineEntry {
            content: "one\n\ntwo\n\nthree".into(),
            ..one.clone()
        };
        assert!(height_of(&many, 80) > height_of(&one, 80));
    }

    #[test]
    fn viewport_is_anchored_to_the_bottom() {
        let vp = timeline_viewport(30, 10, 0);
        assert_eq!(vp.bottom, 30, "scroll 0 shows the latest rows");
        assert_eq!(vp.top, 20);

        let vp = timeline_viewport(30, 10, 5);
        assert_eq!(vp.top, 15);
        assert_eq!(vp.bottom, 25);

        // Scrolling past the start clamps.
        let vp = timeline_viewport(30, 10, 999);
        assert_eq!(vp.top, 0);
        assert_eq!(vp.bottom, 10);
    }

    #[test]
    fn viewport_handles_degenerate_sizes() {
        assert_eq!(timeline_viewport(0, 10, 0), Viewport { top: 0, bottom: 0 });
        assert_eq!(timeline_viewport(10, 0, 0), Viewport { top: 0, bottom: 0 });
        // Content shorter than the viewport starts at the top.
        assert_eq!(timeline_viewport(4, 10, 0), Viewport { top: 0, bottom: 4 });
    }

    #[test]
    fn entry_visibility_clips_at_both_edges() {
        let vp = Viewport { top: 10, bottom: 20 };

        assert_eq!(
            timeline_entry_visibility(12, 4, vp),
            Some(Visibility {
                draw_y: 2,
                clip_top: 0,
                height: 4
            })
        );
        assert_eq!(
            timeline_entry_visibility(8, 5, vp),
            Some(Visibility {
                draw_y: 0,
                clip_top: 2,
                height: 3
            })
        );
        assert_eq!(
            timeline_entry_visibility(18, 5, vp),
            Some(Visibility {
                draw_y: 8,
                clip_top: 0,
                height: 2
            })
        );
        assert_eq!(
            timeline_entry_visibility(5, 30, vp),
            Some(Visibility {
                draw_y: 0,
                clip_top: 5,
                height: 10
            })
        );
        assert_eq!(timeline_entry_visibility(0, 5, vp), None);
        assert_eq!(timeline_entry_visibility(25, 5, vp), None);
    }

    #[test]
    fn scroll_is_clamped_to_the_scrollable_range() {
        let mut scroll = 50;
        clamp_timeline_scroll_rows(&mut scroll, 30, 10);
        assert_eq!(scroll, 20);

        let mut scroll = 50;
        clamp_timeline_scroll_rows(&mut scroll, 5, 10);
        assert_eq!(scroll, 0, "nothing to scroll when it all fits");
    }

    #[test]
    fn content_height_inserts_a_gap_between_entries() {
        let e = |c: &str| TimelineEntry {
            timestamp_ms: 0,
            kind: LogKind::Reasoning,
            content: c.into(),
            meta: String::new(),
            attachments: vec![],
            ..Default::default()
        };
        let one = timeline_content_height(&[e("a")], 80);
        let two = timeline_content_height(&[e("a"), e("b")], 80);
        assert_eq!(two, one * 2 + 1);
    }

    #[test]
    fn labels_follow_the_entry_kind() {
        assert_eq!(timeline_label(LogKind::User, "claude"), "YOU");
        assert_eq!(timeline_label(LogKind::Agent, "claude"), "claude");
        assert_eq!(timeline_label(LogKind::Agent, ""), "agent");
        assert_eq!(timeline_label(LogKind::Tool, "claude"), "TOOL");
        assert_eq!(timeline_label(LogKind::Reasoning, ""), "REASONING");
    }

    #[test]
    fn time_of_day_is_zero_padded_and_unsigned() {
        assert_eq!(format_time_of_day(68_160_000), "18:56");
        assert_eq!(format_time_of_day(29_100_000), "08:05");
        assert_eq!(format_time_of_day(0), "00:00");
        assert!(!format_time_of_day(-1000).contains('+'));
    }

    #[test]
    fn backend_failures_are_recognized_as_errors() {
        let e = |content: &str, meta: &str| TimelineEntry {
            timestamp_ms: 0,
            kind: LogKind::Agent,
            content: content.into(),
            meta: meta.into(),
            attachments: vec![],
            ..Default::default()
        };
        assert!(is_error_timeline_entry(&e("anything", "error")));
        assert!(is_error_timeline_entry(&e("(failed to spawn claude)", "")));
        assert!(is_error_timeline_entry(&e("claude exited with code 1", "")));
        assert!(is_error_timeline_entry(&e(
            "backend terminated abnormally",
            ""
        )));
        assert!(!is_error_timeline_entry(&e("all good", "")));
    }

    #[test]
    fn entry_at_row_maps_rows_to_entries_and_gaps_to_none() {
        let e = |kind: LogKind, content: &str| TimelineEntry {
            timestamp_ms: 0,
            kind,
            content: content.into(),
            meta: String::new(),
            attachments: vec![],
            ..Default::default()
        };
        let entries = vec![e(LogKind::User, "hello"), e(LogKind::Agent, "hi\nthere")];
        let w = 80;
        let h0 = height_of(&entries[0], w);
        let h1 = height_of(&entries[1], w);

        assert_eq!(entry_at_row(&entries, w, 0), Some(0));
        assert_eq!(entry_at_row(&entries, w, h0 - 1), Some(0));
        assert_eq!(entry_at_row(&entries, w, h0), None, "gap row owns nothing");
        assert_eq!(entry_at_row(&entries, w, h0 + 1), Some(1));
        assert_eq!(entry_at_row(&entries, w, h0 + h1), Some(1));
        assert_eq!(entry_at_row(&entries, w, h0 + 1 + h1), None, "past the end");
        assert_eq!(entry_at_row(&[], w, 0), None);
    }

    #[test]
    fn copy_text_is_verbatim_except_tools_which_prepend_their_name() {
        let e = |kind: LogKind, content: &str, meta: &str| TimelineEntry {
            timestamp_ms: 0,
            kind,
            content: content.into(),
            meta: meta.into(),
            attachments: vec![],
            ..Default::default()
        };
        assert_eq!(
            entry_copy_text(&e(LogKind::Agent, "first\nsecond", "")),
            "first\nsecond"
        );
        assert_eq!(
            entry_copy_text(&e(LogKind::Tool, "pwd\n/home/me", "bash")),
            "bash — pwd\n/home/me"
        );
        assert_eq!(entry_copy_text(&e(LogKind::Tool, "", "bash")), "bash");
        assert_eq!(entry_copy_text(&e(LogKind::Tool, "pwd", "")), "pwd");
    }
}
