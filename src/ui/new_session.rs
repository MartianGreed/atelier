//! The new-session form. Ports `screens/new_session.zig`.

use ratatui::text::Span;

use crate::clock::now_ms;
use crate::config::{Action, Config, Scope};
use crate::key::{Code, Key};
use crate::state::{Session, SessionStatus};
use crate::theme::Skin;
use crate::ui::pane::Pane;
use crate::ui::text::{clip_codepoints, trim_ascii_ws, width, width_of_all};
use crate::ui::textbuf::TextBuf;
use crate::ui::widgets::{fill_bg, hline, rounded_border, text_input_owns_key};
use crate::ui::{bg_only, st, stb};

pub struct Model {
    pub id: &'static str,
    pub label: &'static str,
    pub backend: &'static str,
    pub description: &'static str,
}

/// Order matters: this is the picker order and `selected_model` indexes it.
///
/// The claude ids are the CLI's tier aliases ("an alias for the latest model,
/// e.g. 'fable', 'opus', or 'sonnet'" per `claude --help`), so they keep
/// resolving to the newest version of each tier; the labels name the current
/// versions.
pub const MODELS: [Model; 7] = [
    Model {
        id: "fable",
        label: "Claude Fable 5",
        backend: "claude",
        description: "Mythos-tier reasoning above Opus for the hardest work.",
    },
    Model {
        id: "opus",
        label: "Claude Opus 4.8",
        backend: "claude",
        description: "Deep reasoning for complex rewrites and architecture.",
    },
    Model {
        id: "sonnet",
        label: "Claude Sonnet 5",
        backend: "claude",
        description: "Balanced speed and quality for most coding tasks.",
    },
    Model {
        id: "haiku",
        label: "Claude Haiku 4.5",
        backend: "claude",
        description: "Fast and affordable for small tasks and refactors.",
    },
    Model {
        id: "codex",
        label: "Codex",
        backend: "codex",
        description: "OpenAI Codex CLI via `codex exec`.",
    },
    Model {
        id: "opencode",
        label: "OpenCode",
        backend: "opencode",
        description: "OpenCode CLI via `opencode run`.",
    },
    Model {
        id: "pi",
        label: "Pi",
        backend: "pi",
        description: "Pi coding agent via `pi --print`.",
    },
];

/// Form blocks, in tab order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Block {
    Project,
    Model,
    Task,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SubmitOutcome {
    None,
    Cancel,
    Submit,
}

#[derive(Debug)]
pub struct State {
    pub focused: Block,
    pub selected_model: u8,
    pub project: TextBuf,
    pub task: TextBuf,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            focused: Block::Project,
            selected_model: 0,
            project: TextBuf::new(),
            task: TextBuf::new(),
        }
    }

    pub fn reset(&mut self) {
        self.project.clear();
        self.task.clear();
        self.focused = Block::Project;
        self.selected_model = 0;
    }

    pub fn apply_defaults(&mut self, cfg: &Config) {
        self.selected_model = default_model_index(&cfg.agents.default, &cfg.defaults.model);
    }

    pub fn reset_with_defaults(&mut self, cfg: &Config) {
        self.reset();
        self.apply_defaults(cfg);
    }

    /// Seed the form from an existing session, then focus the task field.
    pub fn prefill_from_session(&mut self, session: &Session) {
        self.project.clear();
        self.task.clear();
        self.project.insert_at_cursor(&session.project_id);

        self.selected_model = 0;
        let matches = crate::ui::session::model_matches;
        for (i, m) in MODELS.iter().enumerate() {
            if matches(m.id, &session.model) {
                self.selected_model = i as u8;
                break;
            }
        }
        // Only fall back to a backend match when the model id didn't resolve.
        if !matches(MODELS[self.selected_model as usize].id, &session.model) {
            for (i, m) in MODELS.iter().enumerate() {
                if m.backend == session.backend {
                    self.selected_model = i as u8;
                    break;
                }
            }
        }
        self.focused = Block::Task;
    }
}

/// Prefer a model whose backend is the configured default agent; only then
/// fall back to matching the configured default model id.
pub fn default_model_index(default_agent: &str, default_model: &str) -> u8 {
    let mut first_backend_match: Option<u8> = None;
    for (i, m) in MODELS.iter().enumerate() {
        if m.backend == default_agent {
            if m.id == default_model {
                return i as u8;
            }
            if first_backend_match.is_none() {
                first_backend_match = Some(i as u8);
            }
        }
    }
    if let Some(i) = first_backend_match {
        return i;
    }
    for (i, m) in MODELS.iter().enumerate() {
        if m.id == default_model {
            return i as u8;
        }
    }
    0
}

/// Does this screen claim the key before global shortcuts get a look?
pub fn owns_key_before_global(state: &State, key: &Key) -> bool {
    if key.is(Code::Escape) {
        return true;
    }
    if key.is(Code::Enter) || key.is_ctrl_enter() {
        return true;
    }
    if key.is(Code::Tab) || key.is_shift_tab() {
        return true;
    }
    match state.focused {
        Block::Project | Block::Task => text_input_owns_key(key),
        // The picker owns only its own navigation keys.
        Block::Model => {
            key.is(Code::Right) || key.is(Code::Left) || key.is(Code::Char('l')) || key.is(Code::Char('h'))
        }
    }
}

pub fn handle_key(state: &mut State, key: &Key) -> SubmitOutcome {
    if key.is(Code::Escape) {
        return SubmitOutcome::Cancel;
    }
    // Plain Enter submits deliberately: most terminals — including macOS
    // Terminal.app — never deliver Ctrl+Enter distinctly.
    if key.is(Code::Enter) || key.is_ctrl_enter() {
        return SubmitOutcome::Submit;
    }
    if key.is_shift_tab() {
        state.focused = match state.focused {
            Block::Project => Block::Task,
            Block::Model => Block::Project,
            Block::Task => Block::Model,
        };
        return SubmitOutcome::None;
    }
    if key.is(Code::Tab) {
        state.focused = match state.focused {
            Block::Project => Block::Model,
            Block::Model => Block::Task,
            Block::Task => Block::Project,
        };
        return SubmitOutcome::None;
    }

    match state.focused {
        Block::Project => {
            state.project.handle_key(key);
        }
        Block::Task => {
            state.task.handle_key(key);
        }
        Block::Model => {
            let n = MODELS.len() as u8;
            if key.is(Code::Right) || key.is(Code::Char('l')) {
                state.selected_model = (state.selected_model + 1) % n;
            } else if key.is(Code::Left) || key.is(Code::Char('h')) {
                state.selected_model = (state.selected_model + n - 1) % n;
            }
        }
    }
    SubmitOutcome::None
}

pub fn handle_paste(state: &mut State, text: &str) {
    match state.focused {
        Block::Project => state.project.insert_at_cursor(text),
        Block::Task => state.task.insert_at_cursor(text),
        Block::Model => {}
    }
}

pub struct BuildSubmission {
    pub session: Session,
    pub initial_task: String,
}

/// Drain the form into a new session. Note this *empties* both text fields,
/// matching the Zig `toOwnedSlice` behavior.
pub fn build_submission(state: &mut State) -> BuildSubmission {
    build_submission_at(state, now_ms())
}

pub fn build_submission_at(state: &mut State, now: i64) -> BuildSubmission {
    let project_text = state.project.take();
    let task_text = state.task.take();

    // Note the project cutset omits `\r`, matching the original.
    let trimmed_project = project_text.trim_matches(|c| matches!(c, ' ' | '\t' | '\n'));
    let project_id = if trimmed_project.is_empty() {
        "scratch"
    } else {
        trimmed_project
    };
    let trimmed_task = trim_ascii_ws(&task_text);

    let m = &MODELS[state.selected_model as usize];
    let session = Session {
        id: format!("s-{:x}", now as u64),
        project_id: project_id.to_string(),
        title: format!("{project_id} — new session"),
        model: m.id.to_string(),
        backend: m.backend.to_string(),
        branch: "main".to_string(),
        status: SessionStatus::Running,
        status_text: if trimmed_task.is_empty() {
            String::new()
        } else {
            "starting up…".to_string()
        },
        progress: 0.0,
        started_at_ms: now,
        updated_at_ms: now,
        tokens: 0,
        log: Vec::new(),
    };
    BuildSubmission {
        session,
        initial_task: trimmed_task.to_string(),
    }
}

// ─── Render ───────────────────────────────────────────────────────────────

pub fn render(root: &mut Pane<'_>, cfg: &Config, skin: &Skin, state: &State) {
    fill_bg(root, skin.p.bg);

    {
        let mut bar = root.child(0, 0, root.width(), 2);
        draw_topbar(&mut bar, skin);
    }
    let bar_y = if root.height() > 4 { root.height() - 4 } else { 0 };
    {
        let mut bar = root.child(0, bar_y, root.width(), 3);
        draw_action_bar(&mut bar, skin);
    }
    if root.height() > 0 {
        let mut foot = root.child(0, root.height() - 1, root.width(), 1);
        draw_footer(&mut foot, cfg, skin);
    }

    let body_h = root.height().saturating_sub(6);
    let mut body = root.child(0, 2, root.width(), body_h);
    draw_form(&mut body, skin, state);
}

fn draw_topbar(bar: &mut Pane<'_>, skin: &Skin) {
    fill_bg(bar, skin.p.bg);
    let p = &skin.p;
    let dot = format!("{} ", skin.g.dot_filled);
    let sep = format!("  {}  ", skin.g.bullet);
    let spans = [
        Span::styled(dot, st(p.text, p.bg)),
        Span::styled("atelier", stb(p.text, p.bg)),
        Span::styled(sep, st(p.border, p.bg)),
        Span::styled("agents", st(p.muted, p.bg)),
        Span::styled("   ", bg_only(p.bg)),
        Span::styled("Workspace", st(p.muted, p.bg)),
        Span::styled("   ", bg_only(p.bg)),
        Span::styled("New session", stb(p.text, p.bg)),
    ];
    bar.print(&spans, 2, 0);
    hline(bar, 1, p.border, p.bg);
}

fn draw_action_bar(bar: &mut Pane<'_>, skin: &Skin) {
    fill_bg(bar, skin.p.bg);
    let p = &skin.p;
    hline(bar, 0, p.border, p.bg);
    if bar.height() < 2 {
        return;
    }

    let dot = format!("{} ", skin.g.dot_filled);
    let sep = format!("  {}  ", skin.g.bullet);
    let status = [
        Span::styled(dot, st(p.live, p.bg)),
        Span::styled("Ready to launch", st(p.muted, p.bg)),
        Span::styled(sep, st(p.border, p.bg)),
        Span::styled("a new worktree will be created", st(p.label, p.bg)),
    ];
    bar.print(&status, 4, 1);

    let launch = format!(" Launch {} ", skin.g.enter_key);
    let buttons = [
        Span::styled("[Cancel esc]", st(p.muted, p.bg)),
        Span::styled("  ", bg_only(p.bg)),
        Span::styled(launch, stb(p.bg, p.text)),
    ];
    // The Zig version measured a `" Launch ⌃↵ "` string it no longer drew, in
    // bytes; measure what is actually rendered instead.
    let w = width_of_all(buttons.iter().map(|s| s.content.as_ref()));
    bar.print_right(&buttons, 1, w + 4);
}

fn draw_footer(foot: &mut Pane<'_>, cfg: &Config, skin: &Skin) {
    fill_bg(foot, skin.p.bg);
    // Hardcoded: the handler accepts plain Enter and Ctrl+Enter regardless of
    // what `submit` is bound to.
    let submit = "enter";
    let cancel = cfg
        .first_display_scoped(Scope::NewSession, Action::Cancel)
        .unwrap_or("esc");
    let tab_next = cfg
        .first_display_scoped(Scope::NewSession, Action::NextBlock)
        .unwrap_or("tab");
    let text = format!("{submit} launch · {cancel} cancel · {tab_next} next field");
    foot.print(&[Span::styled(text, st(skin.p.dim, skin.p.bg))], 2, 0);
}

fn draw_form(body: &mut Pane<'_>, skin: &Skin, s: &State) {
    fill_bg(body, skin.p.bg);
    let p = &skin.p;

    let form_w = body.width().saturating_sub(4).min(92);
    let form_x = if body.width() > form_w {
        (body.width() - form_w) / 2
    } else {
        0
    };

    let mut y: u16 = 1;
    body.print(&[Span::styled("NEW SESSION", stb(p.label, p.bg))], form_x, y);
    y += 1;
    body.print(
        &[Span::styled("Spawn a coding agent", stb(p.text, p.bg))],
        form_x,
        y,
    );
    y += 1;
    body.print(
        &[Span::styled(
            "Pick a project, choose a model, and describe what you need done.",
            st(p.muted, p.bg),
        )],
        form_x,
        y,
    );
    y += 2;

    y = draw_block(
        body,
        skin,
        form_x,
        form_w,
        y,
        "01",
        "Project",
        "required",
        s.focused == Block::Project,
    );
    draw_project_input(body, skin, form_x, form_w, y, s);
    y += 3;

    y = draw_block(
        body,
        skin,
        form_x,
        form_w,
        y,
        "02",
        "Agent",
        "default from config",
        s.focused == Block::Model,
    );
    draw_model_cards(body, skin, form_x, form_w, y, s);
    y += model_cards_height() + 1;

    y = draw_block(
        body,
        skin,
        form_x,
        form_w,
        y,
        "03",
        "Initial task",
        "markdown supported",
        s.focused == Block::Task,
    );
    draw_task_input(body, skin, form_x, form_w, y, s);
}

#[allow(clippy::too_many_arguments)]
fn draw_block(
    body: &mut Pane<'_>,
    skin: &Skin,
    x: u16,
    w: u16,
    y: u16,
    number: &str,
    label: &str,
    hint: &str,
    focused: bool,
) -> u16 {
    let p = &skin.p;
    let label_fg = if focused { p.text } else { p.muted };
    body.print(
        &[
            Span::styled(number, stb(p.label, p.bg)),
            Span::styled("  ", bg_only(p.bg)),
            Span::styled(label, stb(label_fg, p.bg)),
        ],
        x,
        y,
    );
    let hw = width(hint);
    let hint_x = if w > hw { x + w - hw } else { x };
    body.print(&[Span::styled(hint, st(p.label, p.bg))], hint_x, y);
    y + 1
}

fn draw_project_input(body: &mut Pane<'_>, skin: &Skin, x: u16, w: u16, y: u16, s: &State) {
    let h: u16 = 2;
    if y + h > body.height() {
        return;
    }
    let p = &skin.p;
    let border_fg = if s.focused == Block::Project {
        p.text
    } else {
        p.border
    };
    let mut card = body.child(x, y, w, h);
    fill_bg(&mut card, p.surface);
    rounded_border(&mut card, border_fg, p.surface);

    let prompt = format!("{} ", skin.g.chevron_right);
    card.print(&[Span::styled(prompt, st(p.muted, p.surface))], 2, 0);

    let inner_w = if card.width() > 6 { card.width() - 6 } else { 1 };
    let mut input = card.child(4, 0, inner_w, 1);
    draw_text_field(
        &mut input,
        skin,
        &s.project,
        "Project path or name…",
        s.focused == Block::Project,
    );
}

fn draw_task_input(body: &mut Pane<'_>, skin: &Skin, x: u16, w: u16, y: u16, s: &State) {
    let h = if body.height() > y + 4 {
        4
    } else {
        body.height().saturating_sub(y)
    };
    if h < 2 {
        return;
    }
    let p = &skin.p;
    let border_fg = if s.focused == Block::Task {
        p.text
    } else {
        p.border
    };
    let mut card = body.child(x, y, w, h);
    fill_bg(&mut card, p.surface);
    rounded_border(&mut card, border_fg, p.surface);

    let inner_w = if card.width() > 4 { card.width() - 4 } else { 1 };
    let mut input = card.child(2, 1, inner_w, 1);
    draw_text_field(
        &mut input,
        skin,
        &s.task,
        "Describe what the agent should do…",
        s.focused == Block::Task,
    );
}

/// Draw a single-line field: placeholder when empty and unfocused, otherwise
/// the two halves either side of the cursor.
///
/// The strip is filled first because the project card is only two rows tall,
/// so its input window sits *on* the card's top border row and must erase it.
fn draw_text_field(
    input: &mut Pane<'_>,
    skin: &Skin,
    buf: &TextBuf,
    placeholder: &str,
    focused: bool,
) {
    let p = &skin.p;
    fill_bg(input, p.surface);
    if buf.is_empty() && !focused {
        input.print(&[Span::styled(placeholder, st(p.label, p.surface))], 0, 0);
        return;
    }
    let spans = [
        Span::styled(buf.before(), st(p.text, p.surface)),
        Span::styled(buf.after(), st(p.text, p.surface)),
    ];
    input.print(&spans, 0, 0);
}

/// Where the cursor sits inside the focused field, in pane-local columns.
pub fn cursor_col(buf: &TextBuf) -> u16 {
    width(buf.before())
}

fn model_cards_height() -> u16 {
    let card_h: u16 = 5;
    let row_gap: u16 = 1;
    let cols: u16 = 3;
    let rows = (MODELS.len() as u16).div_ceil(cols);
    rows * card_h + (rows - 1) * row_gap
}

fn draw_model_cards(body: &mut Pane<'_>, skin: &Skin, x: u16, w: u16, y: u16, s: &State) {
    let h: u16 = 5;
    if y + h > body.height() {
        return;
    }
    let p = &skin.p;
    let cols: u16 = 3;
    let card_w = if w >= 3 * 12 + 2 * 2 {
        (w - 4) / 3
    } else {
        w / 3
    };

    for (i, m) in MODELS.iter().enumerate() {
        let i = i as u16;
        let col = i % cols;
        let row = i / cols;
        let cx = x + col * (card_w + 2);
        let cy = y + row * 6;
        if cx + card_w > body.width() || cy + 5 > body.height() {
            continue;
        }
        let selected = s.selected_model == i as u8;
        let focused_sel = selected && s.focused == Block::Model;
        let fill = if selected { p.surface_select } else { p.surface };
        let border_fg = if focused_sel {
            p.text
        } else if selected {
            p.muted
        } else {
            p.border
        };

        let mut card = body.child(cx, cy, card_w, 5);
        fill_bg(&mut card, fill);
        rounded_border(&mut card, border_fg, fill);
        card.print(&[Span::styled(m.label, stb(p.text, fill))], 2, 1);
        card.print(&[Span::styled(m.backend, st(p.dim, fill))], 2, 2);
        let desc_w = card.width().saturating_sub(4);
        card.print(
            &[Span::styled(
                clip_codepoints(m.description, desc_w),
                st(p.label, fill),
            )],
            2,
            3,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Mods;

    fn cfg_with(default_agent: &str, default_model: &str) -> Config {
        let src = format!(
            "defaults:\n  model: {default_model}\nagents:\n  default: {default_agent}\n"
        );
        crate::config::parse(&src).unwrap()
    }

    fn type_str(state: &mut State, s: &str) {
        for c in s.chars() {
            assert_eq!(handle_key(state, &Key::ch(c)), SubmitOutcome::None);
        }
    }

    #[test]
    fn default_agent_selects_matching_model() {
        let cfg = cfg_with("pi", "opus");
        let mut s = State::new();
        s.apply_defaults(&cfg);
        assert_eq!(MODELS[s.selected_model as usize].backend, "pi");
    }

    #[test]
    fn default_agent_and_model_together_pick_the_exact_entry() {
        let cfg = cfg_with("claude", "sonnet");
        let mut s = State::new();
        s.apply_defaults(&cfg);
        assert_eq!(MODELS[s.selected_model as usize].id, "sonnet");
    }

    #[test]
    fn prefill_from_session_copies_project_and_model_then_focuses_task() {
        let session = Session {
            id: "s1".into(),
            project_id: "dojo".into(),
            title: "t".into(),
            model: "sonnet-4.6".into(),
            backend: "claude".into(),
            branch: "main".into(),
            status: SessionStatus::Running,
            status_text: String::new(),
            progress: 0.0,
            started_at_ms: 0,
            updated_at_ms: 0,
            tokens: 0,
            log: Vec::new(),
        };
        let mut s = State::new();
        s.prefill_from_session(&session);
        assert_eq!(s.project.as_str(), "dojo");
        // The legacy "sonnet-4.6" id resolves onto today's "sonnet" entry.
        assert_eq!(MODELS[s.selected_model as usize].id, "sonnet");
        assert_eq!(s.focused, Block::Task);
        assert!(s.task.is_empty());
    }

    #[test]
    fn text_inputs_own_typing_keys_before_globals() {
        let s = State::new();
        assert!(owns_key_before_global(&s, &Key::ch('q')));
        assert!(owns_key_before_global(&s, &Key::ch('?')));
        assert!(owns_key_before_global(
            &s,
            &Key::new(Code::Backspace, Mods::NONE)
        ));
        assert!(owns_key_before_global(&s, &Key::new(Code::Tab, Mods::NONE)));
        assert!(!owns_key_before_global(
            &s,
            &Key::new(Code::Char('n'), Mods::ctrl())
        ));

        let mut s = State::new();
        s.focused = Block::Task;
        assert!(owns_key_before_global(&s, &Key::ch('/')));
        assert!(owns_key_before_global(
            &s,
            &Key::new(Code::Char('d'), Mods::alt())
        ));
    }

    #[test]
    fn model_picker_owns_only_its_navigation_keys() {
        let mut s = State::new();
        s.focused = Block::Model;
        assert!(owns_key_before_global(&s, &Key::new(Code::Right, Mods::NONE)));
        assert!(owns_key_before_global(&s, &Key::ch('h')));
        assert!(!owns_key_before_global(&s, &Key::ch('q')));
    }

    #[test]
    fn tab_cycles_blocks_in_both_directions() {
        let mut s = State::new();
        let tab = Key::new(Code::Tab, Mods::NONE);
        let shift_tab = Key::new(Code::BackTab, Mods::NONE);
        handle_key(&mut s, &tab);
        assert_eq!(s.focused, Block::Model);
        handle_key(&mut s, &tab);
        assert_eq!(s.focused, Block::Task);
        handle_key(&mut s, &tab);
        assert_eq!(s.focused, Block::Project);
        handle_key(&mut s, &shift_tab);
        assert_eq!(s.focused, Block::Task);
        handle_key(&mut s, &shift_tab);
        assert_eq!(s.focused, Block::Model);
    }

    #[test]
    fn model_picker_wraps_in_both_directions() {
        let last = (MODELS.len() - 1) as u8;
        let mut s = State::new();
        s.focused = Block::Model;
        s.selected_model = last;
        handle_key(&mut s, &Key::new(Code::Right, Mods::NONE));
        assert_eq!(s.selected_model, 0);
        handle_key(&mut s, &Key::new(Code::Left, Mods::NONE));
        assert_eq!(s.selected_model, last);
    }

    #[test]
    fn build_submission_returns_empty_log_and_trimmed_initial_task() {
        let mut s = State::new();
        type_str(&mut s, "dojo");
        s.focused = Block::Task;
        type_str(&mut s, "  explain this project  ");
        s.selected_model = 2;

        let out = build_submission_at(&mut s, 0x1938a2c4f01);
        assert_eq!(out.session.project_id, "dojo");
        assert_eq!(out.session.model, "sonnet");
        assert_eq!(out.session.backend, "claude");
        assert_eq!(out.session.status_text, "starting up…");
        assert_eq!(out.session.title, "dojo — new session");
        assert_eq!(out.session.branch, "main");
        assert_eq!(out.session.id, "s-1938a2c4f01");
        assert!(out.session.log.is_empty());
        assert_eq!(out.initial_task, "explain this project");
    }

    #[test]
    fn build_submission_leaves_blank_initial_task_unsent() {
        let mut s = State::new();
        type_str(&mut s, "dojo");
        s.focused = Block::Task;
        s.task.insert_at_cursor("   \n\t  ");

        let out = build_submission_at(&mut s, 1);
        assert_eq!(out.initial_task, "");
        assert_eq!(out.session.status_text, "");
        assert!(out.session.log.is_empty());
    }

    #[test]
    fn blank_project_falls_back_to_scratch() {
        let mut s = State::new();
        let out = build_submission_at(&mut s, 1);
        assert_eq!(out.session.project_id, "scratch");
        assert_eq!(out.session.title, "scratch — new session");
    }

    #[test]
    fn submitting_drains_the_form_fields() {
        let mut s = State::new();
        type_str(&mut s, "dojo");
        let _ = build_submission_at(&mut s, 1);
        assert!(s.project.is_empty());
        assert!(s.task.is_empty());
    }

    #[test]
    fn enter_and_escape_map_to_submit_and_cancel() {
        let mut s = State::new();
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Enter, Mods::NONE)),
            SubmitOutcome::Submit
        );
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Enter, Mods::ctrl())),
            SubmitOutcome::Submit
        );
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Escape, Mods::NONE)),
            SubmitOutcome::Cancel
        );
    }

    #[test]
    fn paste_targets_the_focused_field_and_skips_the_picker() {
        let mut s = State::new();
        handle_paste(&mut s, "~/code/x");
        assert_eq!(s.project.as_str(), "~/code/x");

        s.focused = Block::Model;
        handle_paste(&mut s, "ignored");
        assert_eq!(s.project.as_str(), "~/code/x");
        assert!(s.task.is_empty());
    }
}

#[cfg(test)]
mod render_tests {
    use super::*;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    fn render_buffer(w: u16, h: u16, state: &State) -> Buffer {
        let cfg = crate::config::parse(crate::config::DEFAULT_YAML).unwrap();
        let skin = crate::theme::DEFAULT_SKIN;
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        {
            let mut root = Pane::new(&mut buf, Rect::new(0, 0, w, h));
            render(&mut root, &cfg, &skin, state);
        }
        buf
    }

    fn lines_of(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf.cell((x, y)).unwrap().symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    fn render_lines(w: u16, h: u16, state: &State) -> Vec<String> {
        lines_of(&render_buffer(w, h, state))
    }

    #[test]
    fn renders_at_three_sizes_without_panicking() {
        let s = State::new();
        for (w, h) in [(180u16, 48u16), (120, 40), (100, 24)] {
            let lines = render_lines(w, h, &s);
            assert_eq!(lines.len(), h as usize);
        }
    }

    #[test]
    #[ignore]
    fn print_frame() {
        for l in render_lines(120, 40, &State::new()) {
            println!("|{l}|");
        }
    }

    #[test]
    fn renders_at_pathological_sizes_without_overflowing() {
        let mut typed = State::new();
        typed.project.insert_at_cursor("~/code/a-fairly-long-project-path");
        typed.focused = Block::Task;
        typed.task.insert_at_cursor("a task description that will not fit");

        for w in [0u16, 1, 2, 3, 4, 6, 9, 14, 20, 40, 92, 120, 240] {
            for h in [0u16, 1, 2, 3, 4, 6, 9, 16, 24, 40, 48] {
                for state in [&State::new(), &typed] {
                    let _ = render_lines(w, h, state);
                }
            }
        }
    }

    #[test]
    fn renders_the_form_landmarks() {
        let lines = render_lines(120, 40, &State::new());
        let all = lines.join("\n");
        assert!(all.contains("NEW SESSION"));
        assert!(all.contains("Spawn a coding agent"));
        assert!(all.contains("01"));
        assert!(all.contains("Project"));
        assert!(all.contains("required"));
        assert!(all.contains("02"));
        assert!(all.contains("Agent"));
        assert!(all.contains("03"));
        assert!(all.contains("Initial task"));
        assert!(all.contains("Ready to launch"));
        assert!(all.contains("[Cancel esc]"));
        assert!(all.contains("Launch"));
        assert!(all.contains("enter launch · esc cancel · tab next field"));
    }

    #[test]
    fn all_six_models_are_offered() {
        let lines = render_lines(120, 40, &State::new());
        let all = lines.join("\n");
        for m in MODELS.iter() {
            assert!(all.contains(m.label), "missing model card {}", m.label);
        }
    }

    #[test]
    fn placeholders_show_only_while_unfocused_and_empty() {
        let s = State::new();
        let all = render_lines(120, 40, &s).join("\n");
        // Project is focused by default, so its placeholder is hidden.
        assert!(!all.contains("Project path or name…"));
        assert!(all.contains("Describe what the agent should do…"));

        let mut s = State::new();
        s.focused = Block::Task;
        let all = render_lines(120, 40, &s).join("\n");
        assert!(all.contains("Project path or name…"));
        assert!(!all.contains("Describe what the agent should do…"));
    }

    #[test]
    fn typed_text_replaces_the_placeholder() {
        let mut s = State::new();
        s.project.insert_at_cursor("~/code/sqlv");
        let all = render_lines(120, 40, &s).join("\n");
        assert!(all.contains("~/code/sqlv"));
    }

    #[test]
    fn action_bar_buttons_are_flush_to_their_margin() {
        // The Zig version sized this cluster from a `" Launch ⌃↵ "` string it
        // no longer drew, measured in bytes — so the pill sat several columns
        // off its intended 4-column margin.
        let w = 120u16;
        let buf = render_buffer(w, 40, &State::new());
        let row = lines_of(&buf)
            .iter()
            .position(|l| l.contains("[Cancel esc]"))
            .expect("action bar present") as u16;
        // The launch pill is the only inverted run on this row; find where it
        // ends by background, since it deliberately ends in a padded space.
        let page_bg = crate::theme::DEFAULT.bg;
        let last_styled = (0..w)
            .rev()
            .find(|&x| buf.cell((x, row)).unwrap().bg != page_bg)
            .expect("launch pill present");
        assert_eq!(last_styled, w - 5, "launch pill should end 4 columns in");
    }
}
