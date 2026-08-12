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

pub struct Agent {
    /// Also the backend name, and the model id a session starts on when the
    /// configured default model doesn't belong to this agent.
    pub id: &'static str,
    pub label: &'static str,
    /// The shape of the command a turn runs, sans the model and resume flags.
    pub command: &'static str,
    pub description: &'static str,
}

/// Order matters: this is the picker order and `selected_agent` indexes it.
///
/// This screen picks the *agent* only; the model is a per-session choice made
/// later from that agent's catalog with `/model`.
pub const AGENTS: [Agent; 4] = [
    Agent {
        id: "claude",
        label: "Claude Code",
        command: "claude --print",
        description: "Anthropic's agent",
    },
    Agent {
        id: "codex",
        label: "Codex",
        command: "codex exec",
        description: "OpenAI's agent",
    },
    Agent {
        id: "opencode",
        label: "OpenCode",
        command: "opencode run",
        description: "Open-source agent",
    },
    Agent {
        id: "pi",
        label: "Pi",
        command: "pi --print",
        description: "Pi coding agent",
    },
];

/// Form blocks, in tab order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Block {
    Project,
    Agent,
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
    pub selected_agent: u8,
    /// The model a submitted session starts on, per agent, indexed like
    /// [`AGENTS`]. Models are not portable between backends, so each agent
    /// carries its own; an empty entry means "whatever that CLI defaults to".
    pub agent_models: [String; AGENTS.len()],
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
            selected_agent: 0,
            agent_models: Default::default(),
            project: TextBuf::new(),
            task: TextBuf::new(),
        }
    }

    /// Clears the form fields. The per-agent models survive: they are config
    /// state, not something the user typed here.
    pub fn reset(&mut self) {
        self.project.clear();
        self.task.clear();
        self.focused = Block::Project;
        self.selected_agent = 0;
    }

    pub fn apply_defaults(&mut self, cfg: &Config) {
        self.selected_agent = default_agent_index(&cfg.agents.default);
        // The scalar form of `defaults.model` names one model, so it applies to
        // whichever agent's catalog lists it. An id no catalog knows is assumed
        // to be a custom one for the configured default agent — the only agent
        // it could have been written for.
        let scalar_agent = catalog_agent_index(&cfg.defaults.model).unwrap_or(self.selected_agent);
        for (i, agent) in AGENTS.iter().enumerate() {
            self.agent_models[i] = match cfg.defaults.agent_model(agent.id) {
                Some(model) => model.to_string(),
                None if !cfg.defaults.model.is_empty() && scalar_agent as usize == i => {
                    cfg.defaults.model.clone()
                }
                None => String::new(),
            };
        }
    }

    pub fn reset_with_defaults(&mut self, cfg: &Config) {
        self.reset();
        self.apply_defaults(cfg);
    }

    /// Seed the form from an existing session, then focus the task field. The
    /// sub-session inherits both the agent and the model it was spawned from.
    pub fn prefill_from_session(&mut self, session: &Session) {
        self.project.clear();
        self.task.clear();
        self.project.insert_at_cursor(&session.project_id);

        match agent_index(&session.backend) {
            // The model is only meaningful next to the backend that produced
            // it, so an unrecognized backend carries neither.
            Some(i) => {
                self.selected_agent = i;
                self.agent_models[i as usize] = session.model.clone();
            }
            None => self.selected_agent = 0,
        }
        self.focused = Block::Task;
    }

    /// The model id the submitted session starts on. With nothing configured
    /// for the picked agent the agent id stands in, which every backend's argv
    /// builder reads as "the CLI's own default".
    ///
    /// Canonicalized, so a config still carrying a legacy id names the model
    /// the turn will actually run rather than one that no longer exists.
    fn initial_model(&self) -> String {
        let i = self.selected_agent as usize;
        let agent = AGENTS[i].id;
        if self.agent_models[i].is_empty() {
            return agent.to_string();
        }
        match crate::agents::cli::Kind::from_name(agent) {
            Some(kind) => crate::agents::cli::canonical_model(kind, &self.agent_models[i]).to_string(),
            None => self.agent_models[i].clone(),
        }
    }
}

fn agent_index(id: &str) -> Option<u8> {
    AGENTS.iter().position(|a| a.id == id).map(|i| i as u8)
}

/// The agent named by `agents.default`, or the first one when it names none.
pub fn default_agent_index(default_agent: &str) -> u8 {
    agent_index(default_agent).unwrap_or(0)
}

/// The agent whose built-in catalog lists `model`, if any.
fn catalog_agent_index(model: &str) -> Option<u8> {
    let backend = crate::ui::session::MODELS
        .iter()
        .find(|m| crate::ui::session::model_matches(m.id, model))?
        .backend;
    agent_index(backend)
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
        Block::Agent => {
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
            Block::Agent => Block::Project,
            Block::Task => Block::Agent,
        };
        return SubmitOutcome::None;
    }
    if key.is(Code::Tab) {
        state.focused = match state.focused {
            Block::Project => Block::Agent,
            Block::Agent => Block::Task,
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
        Block::Agent => {
            let n = AGENTS.len() as u8;
            if key.is(Code::Right) || key.is(Code::Char('l')) {
                state.selected_agent = (state.selected_agent + 1) % n;
            } else if key.is(Code::Left) || key.is(Code::Char('h')) {
                state.selected_agent = (state.selected_agent + n - 1) % n;
            }
        }
    }
    SubmitOutcome::None
}

pub fn handle_paste(state: &mut State, text: &str) {
    match state.focused {
        Block::Project => state.project.insert_at_cursor(text),
        Block::Task => state.task.insert_at_cursor(text),
        Block::Agent => {}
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

    let agent = AGENTS[state.selected_agent as usize].id;
    let session = Session {
        id: format!("s-{:x}", now as u64),
        project_id: project_id.to_string(),
        title: format!("{project_id} — new session"),
        model: state.initial_model(),
        backend: agent.to_string(),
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
        // Learned from the backend's own stream on the first turn.
        backend_session_id: String::new(),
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
            "Pick a project, choose an agent, and describe what you need done.",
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
        "model is per-session, via /model",
        s.focused == Block::Agent,
    );
    draw_agent_cards(body, skin, form_x, form_w, y, s);
    y += AGENT_CARD_H + 1;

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

/// The agents fit on one row, so the block is a single card tall.
const AGENT_CARD_H: u16 = 5;
/// Columns between adjacent cards.
const AGENT_CARD_GAP: u16 = 2;

fn draw_agent_cards(body: &mut Pane<'_>, skin: &Skin, x: u16, w: u16, y: u16, s: &State) {
    if y + AGENT_CARD_H > body.height() {
        return;
    }
    let p = &skin.p;
    let cols = AGENTS.len() as u16;
    let gaps = (cols - 1) * AGENT_CARD_GAP;
    let card_w = w.saturating_sub(gaps) / cols;
    if card_w == 0 {
        return;
    }

    for (i, a) in AGENTS.iter().enumerate() {
        let i = i as u16;
        let cx = x + i * (card_w + AGENT_CARD_GAP);
        if cx + card_w > body.width() {
            continue;
        }
        let selected = s.selected_agent == i as u8;
        let focused_sel = selected && s.focused == Block::Agent;
        let fill = if selected { p.surface_select } else { p.surface };
        let border_fg = if focused_sel {
            p.text
        } else if selected {
            p.muted
        } else {
            p.border
        };

        let mut card = body.child(cx, y, card_w, AGENT_CARD_H);
        fill_bg(&mut card, fill);
        rounded_border(&mut card, border_fg, fill);
        let label_w = card.width().saturating_sub(4);
        card.print(
            &[Span::styled(
                clip_codepoints(a.label, label_w),
                stb(p.text, fill),
            )],
            2,
            1,
        );
        card.print(
            &[Span::styled(
                clip_codepoints(a.description, label_w),
                st(p.dim, fill),
            )],
            2,
            2,
        );
        card.print(
            &[Span::styled(
                clip_codepoints(a.command, label_w),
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

    fn session_with(backend: &str, model: &str) -> Session {
        Session {
            id: "s1".into(),
            project_id: "dojo".into(),
            title: "t".into(),
            model: model.into(),
            backend: backend.into(),
            branch: "main".into(),
            status: SessionStatus::Running,
            status_text: String::new(),
            progress: 0.0,
            started_at_ms: 0,
            updated_at_ms: 0,
            tokens: 0,
            backend_session_id: String::new(),
            log: Vec::new(),
        }
    }

    #[test]
    fn the_default_agent_is_preselected() {
        let cfg = cfg_with("pi", "opus");
        let mut s = State::new();
        s.apply_defaults(&cfg);
        assert_eq!(AGENTS[s.selected_agent as usize].id, "pi");
    }

    #[test]
    fn an_unknown_default_agent_falls_back_to_the_first() {
        let cfg = cfg_with("nope", "opus");
        let mut s = State::new();
        s.apply_defaults(&cfg);
        assert_eq!(s.selected_agent, 0);
    }

    #[test]
    fn the_default_model_applies_only_to_its_own_agent() {
        let cfg = cfg_with("claude", "sonnet");
        let mut s = State::new();
        s.apply_defaults(&cfg);
        assert_eq!(s.initial_model(), "sonnet");

        // Switching to another agent drops it: codex has no "sonnet". The
        // agent's own id is the placeholder that means "the CLI's default".
        s.selected_agent = default_agent_index("codex");
        assert_eq!(s.initial_model(), "codex");
    }

    #[test]
    fn a_default_model_for_another_agent_is_not_applied() {
        // `defaults.model` naming a claude tier while the default agent is pi
        // must not reach pi's CLI as its model.
        let cfg = cfg_with("pi", "opus");
        let mut s = State::new();
        s.apply_defaults(&cfg);
        assert_eq!(s.initial_model(), "pi");
    }

    #[test]
    fn an_unrecognized_default_model_belongs_to_the_default_agent() {
        let cfg = cfg_with("claude", "claude-custom-1");
        let mut s = State::new();
        s.apply_defaults(&cfg);
        assert_eq!(s.initial_model(), "claude-custom-1");
    }

    #[test]
    fn a_per_agent_default_map_gives_every_agent_its_own_model() {
        let cfg = crate::config::parse(
            "defaults:\n  model:\n    claude: fable\n    codex: gpt-5.6-terra\n\
             agents:\n  default: codex\n",
        )
        .unwrap();
        let mut s = State::new();
        s.apply_defaults(&cfg);
        assert_eq!(AGENTS[s.selected_agent as usize].id, "codex");
        assert_eq!(s.initial_model(), "gpt-5.6-terra");

        s.selected_agent = default_agent_index("claude");
        assert_eq!(s.initial_model(), "fable");
        // Agents the map skips keep their CLI's own default.
        s.selected_agent = default_agent_index("pi");
        assert_eq!(s.initial_model(), "pi");
    }

    #[test]
    fn prefill_from_session_copies_project_and_agent_then_focuses_task() {
        let mut s = State::new();
        s.prefill_from_session(&session_with("claude", "sonnet-4.6"));
        assert_eq!(s.project.as_str(), "dojo");
        assert_eq!(AGENTS[s.selected_agent as usize].id, "claude");
        // A sub-session keeps the model it was spawned from — under the name
        // the turn actually runs, not the legacy id the parent recorded.
        assert_eq!(s.initial_model(), "sonnet");
        assert_eq!(s.focused, Block::Task);
        assert!(s.task.is_empty());
    }

    #[test]
    fn a_prefilled_model_survives_only_while_its_agent_is_picked() {
        // pi's ids come from its own runtime catalog, so they must be carried
        // verbatim rather than validated against the built-in list.
        let mut s = State::new();
        s.prefill_from_session(&session_with("pi", "anthropic/claude-fable-5"));
        assert_eq!(s.initial_model(), "anthropic/claude-fable-5");

        s.selected_agent = default_agent_index("opencode");
        assert_eq!(s.initial_model(), "opencode");
    }

    #[test]
    fn prefilling_from_an_unknown_backend_falls_back_to_the_first_agent() {
        let mut s = State::new();
        s.prefill_from_session(&session_with("mock", "m"));
        assert_eq!(s.selected_agent, 0);
        // "m" belonged to the mock backend; it must not reach claude's argv.
        assert_eq!(s.initial_model(), "claude");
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
    fn agent_picker_owns_only_its_navigation_keys() {
        let mut s = State::new();
        s.focused = Block::Agent;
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
        assert_eq!(s.focused, Block::Agent);
        handle_key(&mut s, &tab);
        assert_eq!(s.focused, Block::Task);
        handle_key(&mut s, &tab);
        assert_eq!(s.focused, Block::Project);
        handle_key(&mut s, &shift_tab);
        assert_eq!(s.focused, Block::Task);
        handle_key(&mut s, &shift_tab);
        assert_eq!(s.focused, Block::Agent);
    }

    #[test]
    fn agent_picker_wraps_in_both_directions() {
        let last = (AGENTS.len() - 1) as u8;
        let mut s = State::new();
        s.focused = Block::Agent;
        s.selected_agent = last;
        handle_key(&mut s, &Key::new(Code::Right, Mods::NONE));
        assert_eq!(s.selected_agent, 0);
        handle_key(&mut s, &Key::new(Code::Left, Mods::NONE));
        assert_eq!(s.selected_agent, last);
    }

    #[test]
    fn build_submission_returns_empty_log_and_trimmed_initial_task() {
        let mut s = State::new();
        type_str(&mut s, "dojo");
        s.focused = Block::Task;
        type_str(&mut s, "  explain this project  ");
        s.selected_agent = default_agent_index("opencode");

        let out = build_submission_at(&mut s, 0x1938a2c4f01);
        assert_eq!(out.session.project_id, "dojo");
        // No model was chosen, so the backend's own default stands in.
        assert_eq!(out.session.model, "opencode");
        assert_eq!(out.session.backend, "opencode");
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

        s.focused = Block::Agent;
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
    fn every_agent_is_offered_and_no_model_is() {
        let lines = render_lines(120, 40, &State::new());
        let all = lines.join("\n");
        for a in AGENTS.iter() {
            assert!(all.contains(a.label), "missing agent card {}", a.label);
        }
        // The model belongs to the session screen's `/model` picker now.
        for m in crate::ui::session::MODELS.iter().filter(|m| m.backend == "claude") {
            assert!(!all.contains(m.label), "model card {} leaked in", m.label);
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
