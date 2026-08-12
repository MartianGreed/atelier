//! The session screen: sidebar, timeline, composer and inspector.
//!
//! Ports `screens/session.zig`, the largest file in the original tree. Split
//! here by concern; this module owns the shared [`State`] and the layout math
//! every other part depends on.

pub mod attachments;
pub mod composer;
pub mod inspector;
pub mod keys;
pub mod markdown;
pub mod render;
pub mod sidebar;
pub mod submission;
pub mod timeline;
pub mod tool_body;

use crate::ui::textbuf::TextBuf;

/// Vertical rows the composer's input area may grow to.
pub const MAX_PROMPT_INPUT_ROWS: u16 = 10;
/// Rows a single scroll action moves the timeline.
pub const TIMELINE_SCROLL_STEP: u16 = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Prompt,
    Timeline,
    Sidebar,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Normal,
    Insert,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PromptMode {
    Build,
    Plan,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OverlayKind {
    SessionPicker,
    FilePicker,
    ModelPicker,
}

/// One row of the `/model` picker. Owned strings because pi's list is fetched
/// from the CLI at runtime, not hardcoded.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    pub description: String,
}

pub struct CatalogModel {
    pub id: &'static str,
    pub label: &'static str,
    pub backend: &'static str,
    pub description: &'static str,
}

/// The built-in model catalog, keyed by backend. Sessions choose their agent up
/// front and their model from here, in-session, via `/model`.
///
/// Every backend leads with a placeholder whose id is the backend name, which
/// the argv builder reads as "whatever the CLI defaults to" — the same first
/// entry claude's own `/model` offers.
///
/// claude cannot enumerate its models, so its rows are the CLI's tier aliases
/// ("an alias for the latest model, e.g. 'fable', 'opus', or 'sonnet'" per
/// `claude --help`). The aliases keep resolving to the newest model of each
/// tier; only the labels and descriptions here go stale, and they mirror what
/// `claude`'s picker shows.
pub const MODELS: [CatalogModel; 8] = [
    CatalogModel {
        id: "claude",
        label: "Claude default",
        backend: "claude",
        description: "Whatever model the claude CLI is configured to use.",
    },
    CatalogModel {
        id: "opus",
        label: "Claude Opus 5",
        backend: "claude",
        description: "Opus 5 with 1M context · best for everyday, complex tasks.",
    },
    CatalogModel {
        id: "fable",
        label: "Claude Fable 5",
        backend: "claude",
        description: "Most capable for your hardest and longest-running tasks.",
    },
    CatalogModel {
        id: "sonnet",
        label: "Claude Sonnet 5",
        backend: "claude",
        description: "Efficient for routine tasks.",
    },
    CatalogModel {
        id: "haiku",
        label: "Claude Haiku 4.5",
        backend: "claude",
        description: "Fastest for quick answers.",
    },
    CatalogModel {
        id: "codex",
        label: "Codex default",
        backend: "codex",
        description: "Whatever model the codex CLI is configured to use.",
    },
    CatalogModel {
        id: "opencode",
        label: "OpenCode default",
        backend: "opencode",
        description: "Whatever model the opencode CLI is configured to use.",
    },
    CatalogModel {
        id: "pi",
        label: "Pi default",
        backend: "pi",
        description: "Whatever model the pi CLI is configured to use.",
    },
];

/// The built-in catalog entries for one backend, from [`MODELS`].
pub fn builtin_model_options(backend: &str) -> Vec<ModelOption> {
    MODELS
        .iter()
        .filter(|m| m.backend == backend)
        .map(|m| ModelOption {
            id: m.id.to_string(),
            label: m.label.to_string(),
            description: m.description.to_string(),
        })
        .collect()
}

/// The picker rows for the current overlay query. Shared by render and
/// selection so the drawn list and the applied index can never diverge.
pub fn filter_model_options<'a>(options: &'a [ModelOption], query: &str) -> Vec<&'a ModelOption> {
    let q = query.trim().to_ascii_lowercase();
    options
        .iter()
        .filter(|m| {
            q.is_empty()
                || m.id.to_ascii_lowercase().contains(&q)
                || m.label.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

/// Is this catalog entry the session's stored model? Also matches versioned
/// legacy ids against today's tier aliases ("opus-4.6" ↔ "opus").
///
/// The suffix rule is scoped to the claude aliases on purpose. The live
/// catalogs contain genuine prefix pairs — codex lists both `gpt-5.4` and
/// `gpt-5.4-mini` — and folding the longer into the shorter would check the
/// wrong row and make switching between the two a silent no-op.
pub fn model_matches(candidate_id: &str, session_model: &str) -> bool {
    if session_model == candidate_id {
        return true;
    }
    is_claude_alias(candidate_id)
        && session_model.starts_with(candidate_id)
        && session_model.as_bytes().get(candidate_id.len()) == Some(&b'-')
}

/// A claude tier alias — the entries the suffix rule is allowed to widen.
///
/// The placeholder is excluded: its id is the backend name, so letting it
/// absorb a suffix would make "claude-fable-5" read as the CLI's default.
fn is_claude_alias(id: &str) -> bool {
    MODELS
        .iter()
        .any(|m| m.backend == "claude" && m.id != m.backend && m.id == id)
}

/// Make sure the session's own model is representable in the picker.
///
/// A model an older atelier stored, or one the CLI has since dropped, would
/// otherwise be invisible: no row would carry the check and the user could not
/// tell what the session actually runs. The row is informational — selecting it
/// matches the stored model, so `apply_model_selection` writes nothing back.
pub fn ensure_current_model_row(options: &mut Vec<ModelOption>, session_model: &str, backend: &str) {
    if session_model.is_empty() || options.iter().any(|m| model_matches(&m.id, session_model)) {
        return;
    }
    options.push(ModelOption {
        id: session_model.to_string(),
        label: session_model.to_string(),
        description: format!("current session model · not listed by {backend}"),
    });
}

#[derive(Debug)]
pub struct PromptOverlay {
    pub kind: OverlayKind,
    pub query: TextBuf,
    pub selected: u32,
}

impl PromptOverlay {
    pub fn new(kind: OverlayKind) -> Self {
        Self {
            kind,
            query: TextBuf::new(),
            selected: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageFormat {
    Png,
    Jpg,
    Jpeg,
    Webp,
    Gif,
}

impl ImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            ImageFormat::Png => "PNG",
            ImageFormat::Jpg => "JPG",
            ImageFormat::Jpeg => "JPEG",
            ImageFormat::Webp => "WEBP",
            ImageFormat::Gif => "GIF",
        }
    }

    pub fn from_extension(ext: &str) -> Option<ImageFormat> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "png" => ImageFormat::Png,
            "jpg" => ImageFormat::Jpg,
            "jpeg" => ImageFormat::Jpeg,
            "webp" => ImageFormat::Webp,
            "gif" => ImageFormat::Gif,
            _ => return None,
        })
    }
}

/// A context chip attached to the next prompt.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Attachment {
    File {
        relative_path: String,
        label: String,
    },
    Image {
        absolute_path: String,
        label: String,
        format: ImageFormat,
        width: u32,
        height: u32,
        size_bytes: u64,
    },
    Session {
        session_id: String,
        label: String,
    },
}

impl Attachment {
    pub fn label(&self) -> &str {
        match self {
            Attachment::File { label, .. }
            | Attachment::Image { label, .. }
            | Attachment::Session { label, .. } => label,
        }
    }

    /// Images are chipped by basename, everything else by its label.
    pub fn display_label(&self) -> &str {
        match self {
            Attachment::Image {
                label,
                absolute_path,
                ..
            } => {
                let source = if label.is_empty() { absolute_path } else { label };
                source.rsplit('/').next().unwrap_or(source)
            }
            other => other.label(),
        }
    }
}

#[derive(Debug)]
pub struct State {
    pub focus: Focus,
    pub mode: Mode,
    pub prompt_mode: PromptMode,
    /// Rows scrolled **from the bottom**: 0 is pinned to the latest entry.
    pub scroll: u16,
    /// Index among *selectable* (session-kind) sidebar rows.
    pub sidebar_selected: u32,
    pub collapsed_projects: Vec<String>,
    pub sidebar_search_active: bool,
    pub sidebar_query: TextBuf,
    pub pending_delete_session_id: Option<String>,
    pub pending_clear_session_id: Option<String>,
    pub inspector_open: bool,
    pub prompt: TextBuf,
    pub prompt_history_active: bool,
    /// 0 is the most recent user prompt; larger is older.
    pub prompt_history_index: usize,
    pub attachments: Vec<Attachment>,
    pub overlay: Option<PromptOverlay>,
    /// Rows the model picker offers; refreshed each time the overlay opens.
    pub model_options: Vec<ModelOption>,
    /// Timeline geometry from the last frame, for mouse hit-testing.
    pub timeline_hits: Option<timeline::TimelineHit>,
    /// Index into the current frame's timeline entries, when one is selected.
    pub timeline_selected: Option<usize>,
    /// One-shot request to scroll the selection into view, honoured by the next
    /// frame — the only place row geometry exists.
    pub timeline_reveal: bool,
    /// Log indices of the tool rows whose body is expanded.
    ///
    /// Keyed by log index rather than timeline index or timestamp: timeline
    /// indices shift as the tail merges, and timestamps are wall-clock
    /// milliseconds that two tool calls in the same millisecond would share.
    pub expanded_tools: Vec<usize>,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            focus: Focus::Prompt,
            mode: Mode::Insert,
            prompt_mode: PromptMode::Build,
            scroll: 0,
            sidebar_selected: 0,
            collapsed_projects: Vec::new(),
            sidebar_search_active: false,
            sidebar_query: TextBuf::new(),
            pending_delete_session_id: None,
            pending_clear_session_id: None,
            inspector_open: true,
            prompt: TextBuf::new(),
            prompt_history_active: false,
            prompt_history_index: 0,
            attachments: Vec::new(),
            overlay: None,
            model_options: Vec::new(),
            timeline_hits: None,
            timeline_selected: None,
            timeline_reveal: false,
            expanded_tools: Vec::new(),
        }
    }

    /// Full reset. Deliberately preserves `inspector_open` — it is a user
    /// preference, not per-session state.
    pub fn reset(&mut self) {
        self.reset_common();
        self.sidebar_selected = 0;
        self.collapsed_projects.clear();
    }

    /// Reset when switching to another session. Additionally preserves the
    /// sidebar selection and which projects are collapsed, so the sidebar does
    /// not jump under the user.
    pub fn reset_for_session_switch(&mut self) {
        self.reset_common();
    }

    fn reset_common(&mut self) {
        self.prompt.clear();
        self.prompt_history_active = false;
        self.prompt_history_index = 0;
        self.focus = Focus::Prompt;
        self.mode = Mode::Insert;
        self.prompt_mode = PromptMode::Build;
        self.scroll = 0;
        self.sidebar_search_active = false;
        self.sidebar_query.clear();
        self.pending_delete_session_id = None;
        self.pending_clear_session_id = None;
        self.attachments.clear();
        self.overlay = None;
        // Required, not merely tidy: `State` is a single global instance, so a
        // log index left over from another session would mark an unrelated row.
        self.timeline_selected = None;
        self.timeline_reveal = false;
        self.expanded_tools.clear();
    }

    pub fn is_tool_expanded(&self, log_index: usize) -> bool {
        self.expanded_tools.contains(&log_index)
    }

    pub fn toggle_expanded_tool(&mut self, log_index: usize) {
        match self.expanded_tools.iter().position(|i| *i == log_index) {
            Some(i) => {
                self.expanded_tools.remove(i);
            }
            None => self.expanded_tools.push(log_index),
        }
    }

    /// Move the timeline selection, establishing it at the last entry when
    /// nothing is selected yet.
    pub fn move_timeline_selection(&mut self, delta: i32, len: usize) {
        if len == 0 {
            self.timeline_selected = None;
            return;
        }
        let last = len - 1;
        let current = self.timeline_selected.unwrap_or(last).min(last);
        self.timeline_selected = Some(if delta > 0 {
            (current + 1).min(last)
        } else {
            current.saturating_sub(1)
        });
    }

    pub fn clear_pending_delete(&mut self) {
        self.pending_delete_session_id = None;
    }

    pub fn clear_pending_clear(&mut self) {
        self.pending_clear_session_id = None;
    }

    /// Two-step confirmation: the first call arms, a repeat for the same id
    /// confirms. Arming one clears the other.
    pub fn request_delete(&mut self, session_id: &str) -> bool {
        if self.pending_delete_session_id.as_deref() == Some(session_id) {
            return true;
        }
        self.pending_delete_session_id = Some(session_id.to_string());
        self.pending_clear_session_id = None;
        false
    }

    pub fn request_clear(&mut self, session_id: &str) -> bool {
        if self.pending_clear_session_id.as_deref() == Some(session_id) {
            return true;
        }
        self.pending_clear_session_id = Some(session_id.to_string());
        self.pending_delete_session_id = None;
        false
    }

    pub fn has_pending_confirmation(&self) -> bool {
        self.pending_delete_session_id.is_some() || self.pending_clear_session_id.is_some()
    }

    pub fn is_project_collapsed(&self, project_id: &str) -> bool {
        self.collapsed_projects.iter().any(|p| p == project_id)
    }

    pub fn toggle_collapsed_project(&mut self, project_id: &str) {
        match self.collapsed_projects.iter().position(|p| p == project_id) {
            Some(i) => {
                self.collapsed_projects.remove(i);
            }
            None => self.collapsed_projects.push(project_id.to_string()),
        }
    }

    /// Does the composer need its context row? Drives both the extra prompt
    /// height and whether chips are drawn.
    pub fn wants_prompt_context(&self) -> bool {
        self.prompt_mode == PromptMode::Plan
            || !self.attachments.is_empty()
            || self.overlay.is_some()
    }

    pub fn toggle_prompt_mode(&mut self) {
        self.prompt_mode = match self.prompt_mode {
            PromptMode::Build => PromptMode::Plan,
            PromptMode::Plan => PromptMode::Build,
        };
        self.overlay = None;
        self.focus = Focus::Prompt;
    }

    pub fn open_overlay(&mut self, kind: OverlayKind) {
        self.overlay = Some(PromptOverlay::new(kind));
        self.focus = Focus::Prompt;
    }

    pub fn close_overlay(&mut self) {
        self.overlay = None;
    }

    /// Add an attachment unless an equivalent one is already present.
    pub fn append_attachment(&mut self, candidate: Attachment) -> bool {
        let duplicate = self.attachments.iter().any(|existing| {
            match (existing, &candidate) {
                (
                    Attachment::File { relative_path: a, .. },
                    Attachment::File { relative_path: b, .. },
                ) => a == b,
                (
                    Attachment::Image { absolute_path: a, .. },
                    Attachment::Image { absolute_path: b, .. },
                ) => a == b,
                (
                    Attachment::Session { session_id: a, .. },
                    Attachment::Session { session_id: b, .. },
                ) => a == b,
                _ => false,
            }
        });
        if duplicate {
            return false;
        }
        self.attachments.push(candidate);
        true
    }
}

// ─── Layout ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionLayout {
    pub top_h: u16,
    pub footer_y: u16,
    pub footer_h: u16,
    pub workspace_y: u16,
    pub workspace_h: u16,
    pub sidebar_w: u16,
    pub main_x: u16,
    pub main_w: u16,
    pub inspector_x: u16,
    pub inspector_w: u16,
    pub main_content_h: u16,
    pub prompt_y: u16,
    pub prompt_h: u16,
}

pub fn compute_session_layout(
    width: u16,
    height: u16,
    inspector_open: bool,
    wants_prompt_context: bool,
    prompt_line_count: u16,
) -> SessionLayout {
    let top_h: u16 = if height >= 16 { 3 } else { 2 };
    let footer_h: u16 = if height >= 20 { 2 } else { 1 };
    let footer_y = height.saturating_sub(footer_h);
    let workspace_y = top_h;
    let workspace_h = if height > top_h + footer_h {
        height - top_h - footer_h
    } else {
        0
    };

    let base_prompt_h: u16 = if wants_prompt_context && workspace_h >= 13 {
        6
    } else if workspace_h >= 12 {
        5
    } else if workspace_h >= 8 {
        4
    } else {
        0
    };
    let extra_input_rows = prompt_line_count
        .saturating_sub(1)
        .min(MAX_PROMPT_INPUT_ROWS - 1);
    let prompt_cap = if workspace_h > 8 {
        workspace_h / 2
    } else {
        workspace_h
    };
    let prompt_h = if base_prompt_h == 0 {
        0
    } else {
        (base_prompt_h + extra_input_rows).min(prompt_cap)
    };

    // The sidebar is permanent, so the narrow case has to stay livable: below
    // the last breakpoint it takes half the width rather than a fixed 30, which
    // would leave nothing for the transcript on an 80-column terminal.
    let sidebar_w: u16 = if width >= 150 {
        40
    } else if width >= 116 {
        34
    } else if width >= 84 {
        30
    } else {
        30.min(width / 2)
    };
    let inspector_w: u16 = if !inspector_open || width < 116 {
        0
    } else if width >= 150 {
        42
    } else {
        34
    };
    let main_w = width.saturating_sub(sidebar_w + inspector_w);
    let main_x = sidebar_w;
    let inspector_x = sidebar_w + main_w;
    let main_content_h = workspace_h.saturating_sub(prompt_h);
    let prompt_y = workspace_y + main_content_h;

    SessionLayout {
        top_h,
        footer_y,
        footer_h,
        workspace_y,
        workspace_h,
        sidebar_w,
        main_x,
        main_w,
        inspector_x,
        inspector_w,
        main_content_h,
        prompt_y,
        prompt_h,
    }
}

/// Geometry of the composer card within the prompt band.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromptMetrics {
    pub card_y: u16,
    pub card_h: u16,
    pub inner_y: u16,
    pub inner_h: u16,
    pub input_row: u16,
    pub input_h: u16,
    pub show_context_row: bool,
}

pub fn prompt_layout_metrics(
    win_height: u16,
    wants_context: bool,
    requested_input_rows: u16,
) -> Option<PromptMetrics> {
    let card_y: u16 = 1;
    let remaining = win_height.checked_sub(1)?;
    if remaining < 2 {
        return None;
    }
    let max_inner_h = remaining - 2;
    let show_context_row = wants_context && remaining >= 4;
    let context_rows: u16 = if show_context_row { 1 } else { 0 };
    // A lone input line gets a breathing row under the context chips.
    let top_pad: u16 = if show_context_row && requested_input_rows <= 1 && remaining >= 5 {
        1
    } else {
        0
    };
    let inner_h = (context_rows + top_pad + requested_input_rows.max(1)).min(max_inner_h);
    let input_h = inner_h.checked_sub(context_rows + top_pad)?;
    if input_h == 0 {
        return None;
    }
    let card_h = 2 + inner_h;
    if card_y + card_h > win_height {
        return None;
    }
    Some(PromptMetrics {
        card_y,
        card_h,
        inner_y: 1,
        inner_h,
        input_row: context_rows + top_pad,
        input_h,
        show_context_row,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_layout_gives_sidebar_and_inspector_their_full_width() {
        let l = compute_session_layout(180, 48, true, false, 1);
        assert_eq!(l.sidebar_w, 40);
        assert_eq!(l.inspector_w, 42);
        assert_eq!(l.main_x, l.sidebar_w);
        assert_eq!(l.sidebar_w + l.main_w + l.inspector_w, 180);
        assert_eq!(l.inspector_x, l.sidebar_w + l.main_w);
        // The prompt sits inside the workspace band.
        assert!(l.prompt_y >= l.workspace_y);
        assert!(l.prompt_y + l.prompt_h <= l.workspace_y + l.workspace_h);
    }

    #[test]
    fn narrow_terminals_collapse_the_inspector() {
        let l = compute_session_layout(100, 40, true, false, 1);
        assert_eq!(l.inspector_w, 0);
        assert_eq!(l.main_x, l.sidebar_w);
        assert_eq!(l.sidebar_w, 30);
    }

    #[test]
    fn the_sidebar_stays_usable_on_a_very_narrow_terminal() {
        // The sidebar is permanent, so it must never swallow a narrow terminal:
        // below the last breakpoint it takes half the width rather than a fixed
        // 30, leaving the transcript something to live in.
        let l = compute_session_layout(70, 40, true, false, 1);
        assert_eq!(l.sidebar_w, 30);
        assert_eq!(l.inspector_w, 0);
        assert_eq!(l.main_w, 40);

        // Narrower still: never more than half the terminal.
        let tiny = compute_session_layout(20, 40, true, false, 1);
        assert_eq!(tiny.sidebar_w, 10);
        assert!(tiny.main_w > 0);
    }

    #[test]
    fn closing_the_inspector_gives_its_width_to_the_main_pane() {
        let open = compute_session_layout(180, 48, true, false, 1);
        let closed = compute_session_layout(180, 48, false, false, 1);
        assert_eq!(closed.inspector_w, 0);
        assert_eq!(closed.main_w, open.main_w + open.inspector_w);
    }

    #[test]
    fn the_context_row_adds_exactly_one_prompt_row() {
        let without = compute_session_layout(180, 48, true, false, 1);
        let with = compute_session_layout(180, 48, true, true, 1);
        assert_eq!(with.prompt_h, without.prompt_h + 1);
    }

    #[test]
    fn multiline_prompts_grow_the_composer_up_to_the_cap() {
        let one = compute_session_layout(180, 48, true, false, 1);
        let three = compute_session_layout(180, 48, true, false, 3);
        assert_eq!(three.prompt_h, one.prompt_h + 2);

        // Capped at half the workspace.
        let many = compute_session_layout(180, 48, true, false, 40);
        assert!(many.prompt_h <= many.workspace_h / 2);
    }

    #[test]
    fn prompt_metrics_insert_a_padding_row_for_a_single_line_with_context() {
        let m = prompt_layout_metrics(6, true, 1).unwrap();
        assert_eq!(m.card_h, 5);
        assert_eq!(m.inner_h, 3);
        assert_eq!(m.input_row, 2);
        assert!(m.show_context_row);
    }

    #[test]
    fn prompt_metrics_without_context_start_the_input_at_row_zero() {
        let m = prompt_layout_metrics(8, false, 3).unwrap();
        assert_eq!(m.input_h, 3);
        assert_eq!(m.card_h, 5);
        assert_eq!(m.input_row, 0);
        assert!(!m.show_context_row);
    }

    #[test]
    fn prompt_metrics_bail_when_there_is_no_room() {
        assert!(prompt_layout_metrics(0, false, 1).is_none());
        assert!(prompt_layout_metrics(2, false, 1).is_none());
    }

    #[test]
    fn layout_maths_survive_pathological_sizes() {
        for w in [0u16, 1, 2, 3, 8, 20, 70, 84, 100, 116, 150, 240] {
            for h in [0u16, 1, 2, 3, 8, 12, 16, 20, 24, 48] {
                for inspector in [true, false] {
                    for context in [true, false] {
                        for lines in [0u16, 1, 3, 40] {
                            let l = compute_session_layout(w, h, inspector, context, lines);
                            // Panes must tile the width exactly and stay inside
                            // the terminal.
                            assert_eq!(l.sidebar_w + l.main_w + l.inspector_w, w);
                            assert!(l.prompt_y + l.prompt_h <= h.max(l.prompt_y));
                            assert!(l.workspace_y + l.workspace_h <= h.max(l.workspace_y));
                            let _ = prompt_layout_metrics(l.prompt_h, context, lines);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn reset_preserves_the_inspector_visibility_preference() {
        let mut s = State::new();
        s.inspector_open = false;
        s.scroll = 12;
        s.reset();
        assert!(!s.inspector_open, "inspector visibility is a user preference");
        assert_eq!(s.scroll, 0);
        assert_eq!(s.mode, Mode::Insert);
        assert_eq!(s.focus, Focus::Prompt);
    }

    #[test]
    fn session_switch_preserves_sidebar_selection_and_collapse_state() {
        let mut s = State::new();
        s.sidebar_selected = 3;
        s.toggle_collapsed_project("dojo");
        s.prompt.insert_at_cursor("draft");

        s.reset_for_session_switch();
        assert_eq!(s.sidebar_selected, 3);
        assert!(s.is_project_collapsed("dojo"));
        assert!(s.prompt.is_empty());

        s.reset();
        assert_eq!(s.sidebar_selected, 0);
        assert!(!s.is_project_collapsed("dojo"));
    }

    #[test]
    fn switching_sessions_drops_every_timeline_expansion() {
        // Not tidiness but correctness: `State` is one global instance, so a log
        // index held over from another session would mark an unrelated row.
        let mut s = State::new();
        s.toggle_expanded_tool(4);
        s.timeline_selected = Some(2);
        s.timeline_reveal = true;
        assert!(s.is_tool_expanded(4));

        s.reset_for_session_switch();
        assert!(s.expanded_tools.is_empty());
        assert_eq!(s.timeline_selected, None);
        assert!(!s.timeline_reveal);
    }

    #[test]
    fn expanding_a_row_twice_closes_it_again() {
        let mut s = State::new();
        s.toggle_expanded_tool(7);
        s.toggle_expanded_tool(9);
        assert!(s.is_tool_expanded(7) && s.is_tool_expanded(9));
        s.toggle_expanded_tool(7);
        assert!(!s.is_tool_expanded(7), "closed");
        assert!(s.is_tool_expanded(9), "its neighbour is untouched");
    }

    #[test]
    fn the_timeline_selection_saturates_at_both_ends() {
        let mut s = State::new();
        s.move_timeline_selection(1, 3);
        assert_eq!(s.timeline_selected, Some(2), "starts from the last entry");
        s.move_timeline_selection(-1, 3);
        s.move_timeline_selection(-1, 3);
        s.move_timeline_selection(-1, 3);
        assert_eq!(s.timeline_selected, Some(0));
        s.move_timeline_selection(1, 3);
        s.move_timeline_selection(1, 3);
        s.move_timeline_selection(1, 3);
        assert_eq!(s.timeline_selected, Some(2));

        // A selection held past a shrinking timeline is pulled back in range.
        s.move_timeline_selection(1, 1);
        assert_eq!(s.timeline_selected, Some(0));
        s.move_timeline_selection(1, 0);
        assert_eq!(s.timeline_selected, None);
    }

    #[test]
    fn reset_clears_plan_mode_attachments_and_overlay() {
        let mut s = State::new();
        s.prompt_mode = PromptMode::Plan;
        s.append_attachment(Attachment::File {
            relative_path: "a.rs".into(),
            label: "a.rs".into(),
        });
        s.open_overlay(OverlayKind::FilePicker);
        s.reset();
        assert_eq!(s.prompt_mode, PromptMode::Build);
        assert!(s.attachments.is_empty());
        assert!(s.overlay.is_none());
    }

    #[test]
    fn delete_and_clear_confirmations_are_two_step_and_mutually_exclusive() {
        let mut s = State::new();
        // First press arms, second confirms. Confirming does not disarm — the
        // caller clears once the deletion actually succeeds.
        assert!(!s.request_delete("a"));
        assert!(s.request_delete("a"));
        s.clear_pending_delete();
        assert!(!s.request_delete("a"), "cleared, so this re-arms");

        // Arming a different id restarts the confirmation.
        assert!(!s.request_delete("b"));
        assert!(s.request_delete("b"));

        // Arming clear disarms delete, and vice versa.
        assert!(!s.request_clear("a"));
        assert!(s.pending_delete_session_id.is_none());
        assert!(s.request_clear("a"));
        assert!(!s.request_delete("a"));
        assert!(s.pending_clear_session_id.is_none());
    }

    #[test]
    fn attachments_dedupe_by_identity() {
        let mut s = State::new();
        let f = || Attachment::File {
            relative_path: "src/main.rs".into(),
            label: "src/main.rs".into(),
        };
        assert!(s.append_attachment(f()));
        assert!(!s.append_attachment(f()));
        assert_eq!(s.attachments.len(), 1);

        assert!(s.append_attachment(Attachment::Session {
            session_id: "s1".into(),
            label: "one".into()
        }));
        assert!(!s.append_attachment(Attachment::Session {
            session_id: "s1".into(),
            label: "different label".into()
        }));
        assert_eq!(s.attachments.len(), 2);
    }

    #[test]
    fn image_chips_display_their_basename() {
        let a = Attachment::Image {
            absolute_path: "/tmp/shots/Screenshot 2026-05-12.png".into(),
            label: "shots/Screenshot 2026-05-12.png".into(),
            format: ImageFormat::Png,
            width: 10,
            height: 10,
            size_bytes: 100,
        };
        assert_eq!(a.display_label(), "Screenshot 2026-05-12.png");
    }

    #[test]
    fn wants_prompt_context_tracks_plan_mode_attachments_and_overlays() {
        let mut s = State::new();
        assert!(!s.wants_prompt_context());
        s.prompt_mode = PromptMode::Plan;
        assert!(s.wants_prompt_context());
        s.prompt_mode = PromptMode::Build;
        s.open_overlay(OverlayKind::SessionPicker);
        assert!(s.wants_prompt_context());
        s.close_overlay();
        assert!(!s.wants_prompt_context());
    }

    #[test]
    fn builtin_model_options_scope_to_the_backend() {
        let claude: Vec<String> = builtin_model_options("claude")
            .into_iter()
            .map(|m| m.id)
            .collect();
        // The CLI's own default leads, then the tier aliases in the order
        // claude's picker offers them.
        assert_eq!(claude, ["claude", "opus", "fable", "sonnet", "haiku"]);
        assert_eq!(builtin_model_options("codex").len(), 1);
        assert!(builtin_model_options("mock").is_empty());
    }

    #[test]
    fn filter_model_options_narrows_by_id_and_label() {
        let options = builtin_model_options("claude");
        let all = filter_model_options(&options, "");
        assert_eq!(all.len(), 5);
        let narrowed: Vec<&str> = filter_model_options(&options, " Ha ")
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(narrowed, ["haiku"]);
        assert!(filter_model_options(&options, "codex").is_empty());
    }

    #[test]
    fn model_matches_accepts_exact_and_versioned_legacy_ids() {
        assert!(model_matches("opus", "opus"));
        assert!(model_matches("opus", "opus-4.6"));
        assert!(model_matches("sonnet", "sonnet-4.6"));
        assert!(!model_matches("opus", "opusx"));
        assert!(!model_matches("opus", "sonnet"));
        assert!(model_matches("anthropic/claude-fable-5", "anthropic/claude-fable-5"));
    }

    #[test]
    fn the_version_suffix_rule_does_not_reach_the_live_catalogs() {
        // codex lists both of these, and pi lists dated pairs like
        // "claude-opus-4-5" / "claude-opus-4-5-20251101". Folding the longer
        // into the shorter would check the wrong row and make switching
        // between the two a silent no-op.
        assert!(!model_matches("gpt-5.4", "gpt-5.4-mini"));
        assert!(!model_matches(
            "anthropic/claude-opus-4-5",
            "anthropic/claude-opus-4-5-20251101"
        ));
        // Nor does claude's own placeholder swallow a full model name.
        assert!(!model_matches("claude", "claude-fable-5"));
        assert!(model_matches("claude", "claude"));
    }

    #[test]
    fn ensure_current_model_row_surfaces_an_unlisted_session_model() {
        let mut options = builtin_model_options("claude");
        let listed = options.len();

        // Already offered, in either spelling: nothing is added.
        ensure_current_model_row(&mut options, "sonnet", "claude");
        ensure_current_model_row(&mut options, "opus-4.6", "claude");
        ensure_current_model_row(&mut options, "", "claude");
        assert_eq!(options.len(), listed);

        ensure_current_model_row(&mut options, "claude-fable-5", "claude");
        assert_eq!(options.len(), listed + 1);
        let row = options.last().unwrap();
        assert_eq!(row.id, "claude-fable-5");
        assert_eq!(row.label, "claude-fable-5");
        assert!(row.description.contains("not listed by claude"));

        // And it is idempotent — the row it added now matches.
        ensure_current_model_row(&mut options, "claude-fable-5", "claude");
        assert_eq!(options.len(), listed + 1);
    }

    #[test]
    fn toggling_prompt_mode_closes_any_overlay() {
        let mut s = State::new();
        s.open_overlay(OverlayKind::FilePicker);
        s.toggle_prompt_mode();
        assert_eq!(s.prompt_mode, PromptMode::Plan);
        assert!(s.overlay.is_none());
        assert_eq!(s.focus, Focus::Prompt);
    }
}
