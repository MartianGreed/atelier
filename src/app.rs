//! The application: terminal setup, routing between screens, and the event
//! loop that ties input, the state store and the agent backends together.

use std::collections::HashMap;
use std::io::Stdout;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyboardEnhancementFlags, MouseButton, MouseEvent, MouseEventKind,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::text::Span;
use ratatui::Terminal;

use crate::agents::{self, cli, mock, Backend};
use crate::clock::now_ms;
use crate::config::{Action, Config, Scope};
use crate::event::{Event, EventStream};
use crate::key::{Code, Key};
use crate::state::{JsonStore, LogKind, Session, StateProvider};
use crate::theme::{Skin, DEFAULT_SKIN};
use crate::ui::pane::Pane;
use crate::ui::session::keys::Outcome;
use crate::ui::session::{self, submission};
use crate::ui::{dashboard, new_session, st, stb};

const TOAST_MS: i64 = 2000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    Dashboard,
    NewSession,
    Session,
}

impl Route {
    fn scope(self) -> Scope {
        match self {
            Route::Dashboard => Scope::Dashboard,
            Route::NewSession => Scope::NewSession,
            Route::Session => Scope::Session,
        }
    }
}

/// One backend's model catalog, as the prefetch thread leaves it.
#[derive(Clone, Debug)]
enum Catalog {
    /// A worker is asking the CLI right now.
    Loading,
    /// What the CLI listed. Never empty.
    Ready(Vec<session::ModelOption>),
    /// There is nothing to list, and nothing went wrong: claude has no listing
    /// command at all, and a CLI with no configured providers lists nothing.
    Unlisted,
    /// The CLI could not be asked. Sticky for the run: a missing binary must
    /// not have a worker spawned at it on every redraw.
    Failed,
}

/// Model catalogs by backend name, shared with the threads that fill them.
type Catalogs = Arc<Mutex<HashMap<String, Catalog>>>;

/// A turn queued at session-creation time, dispatched once the screen is up.
struct PendingTurn {
    session_id: String,
    backend_name: String,
    prompt: String,
}

pub struct App {
    cfg: Config,
    skin: Skin,
    store: Arc<JsonStore>,
    route: Route,
    dashboard_sel: u32,
    ns: new_session::State,
    ss: session::State,
    current_session_id: Option<String>,
    pending_turn: Option<PendingTurn>,
    pending_cancel_esc_ms: Option<i64>,
    toast: Option<(String, i64)>,
    show_help: bool,
    tick_phase: u32,
    user_display: String,
    user_initials: String,
    mock: Arc<mock::Adapter>,
    claude: Arc<cli::Adapter>,
    codex: Arc<cli::Adapter>,
    opencode: Arc<cli::Adapter>,
    pi: Arc<cli::Adapter>,
    /// Live CLI model catalogs by backend, fetched off the UI thread when a
    /// session using that backend is opened and kept for the rest of the run.
    model_catalogs: Catalogs,
    /// Backends whose listing failure has already been reported, so the toast
    /// fires once instead of on every redraw.
    catalog_failures_toasted: Vec<String>,
}

impl App {
    pub fn new(cfg: Config, store: Arc<JsonStore>) -> Self {
        let mk = |kind: cli::Kind, rt: &crate::config::AgentRuntime| {
            Arc::new(
                cli::Adapter::new(kind, rt.bin.clone(), rt.args.clone())
                    .with_unset_env(rt.unset_env_for(kind.default_unset_env())),
            )
        };
        let claude = mk(cli::Kind::Claude, &cfg.agents.claude);
        let codex = mk(cli::Kind::Codex, &cfg.agents.codex);
        let opencode = mk(cli::Kind::Opencode, &cfg.agents.opencode);
        let pi = mk(cli::Kind::Pi, &cfg.agents.pi);

        let user_name = std::env::var("USER").unwrap_or_else(|_| "user".into());
        let user_display = if cfg.defaults.user.display_name.is_empty() {
            capitalize(&user_name)
        } else {
            cfg.defaults.user.display_name.clone()
        };
        let user_initials = if cfg.defaults.user.initials.is_empty() {
            dashboard::initials_of(&user_display)
        } else {
            cfg.defaults.user.initials.clone()
        };

        let mut ns = new_session::State::new();
        ns.apply_defaults(&cfg);

        Self {
            cfg,
            skin: DEFAULT_SKIN,
            store,
            route: Route::Dashboard,
            dashboard_sel: 0,
            ns,
            ss: session::State::new(),
            current_session_id: None,
            pending_turn: None,
            pending_cancel_esc_ms: None,
            toast: None,
            show_help: false,
            tick_phase: 0,
            user_display,
            user_initials,
            mock: Arc::new(mock::Adapter::new()),
            claude,
            codex,
            opencode,
            pi,
            model_catalogs: Catalogs::default(),
            catalog_failures_toasted: Vec::new(),
        }
    }

    fn toast(&mut self, msg: &str) {
        self.toast = Some((msg.to_string(), now_ms() + TOAST_MS));
    }

    fn backend_for(&self, name: &str) -> Arc<dyn Backend> {
        match name {
            "claude" => self.claude.clone(),
            "codex" => self.codex.clone(),
            "opencode" => self.opencode.clone(),
            "pi" => self.pi.clone(),
            _ => self.mock.clone(),
        }
    }

    fn current_session(&self) -> Option<Session> {
        let id = self.current_session_id.as_ref()?;
        self.store.get_session(id).ok().flatten()
    }

    fn session_busy(&self) -> bool {
        let Some(session) = self.current_session() else {
            return false;
        };
        if let Some(p) = &self.pending_turn {
            if p.session_id == session.id {
                return true;
            }
        }
        session::timeline::session_busy(&session.log)
    }

    /// Send a prompt to a session's backend on a worker thread.
    fn dispatch_turn(
        &self,
        session_id: &str,
        display_prompt: &str,
        backend_prompt: &str,
        attachments: Vec<crate::state::LogAttachment>,
    ) {
        let Some(session) = self.store.get_session(session_id).ok().flatten() else {
            return;
        };
        let backend = self.backend_for(&session.backend);
        let store: Arc<dyn StateProvider> = self.store.clone();
        let sid = session_id.to_string();
        let display = display_prompt.to_string();
        let prompt = backend_prompt.to_string();
        let project_id = session.project_id.clone();

        std::thread::Builder::new()
            .name("atelier-dispatch".into())
            .spawn(move || {
                if let Err(e) = agents::append_user_turn(store.as_ref(), &sid, &display, &attachments)
                {
                    tracing::warn!("user log append failed: {e}");
                }
                let cwd = match crate::project_paths::resolve_project_working_dir(&project_id) {
                    Ok(c) => c,
                    Err(e) => {
                        agents::append_turn_failure(
                            store.as_ref(),
                            &sid,
                            "(failed to resolve project directory)",
                            &e.to_string(),
                        );
                        return;
                    }
                };
                if let Err(e) = backend.run_turn(store.clone(), &sid, &prompt, Some(&cwd)) {
                    agents::append_turn_failure(
                        store.as_ref(),
                        &sid,
                        "(failed to start backend)",
                        &e.to_string(),
                    );
                }
            })
            .ok();
    }

    fn cancel_active_turn(&mut self) -> bool {
        let Some(id) = self.current_session_id.clone() else {
            return false;
        };
        if let Some(p) = &self.pending_turn {
            if p.session_id == id {
                self.pending_turn = None;
                agents::append_agent_line(
                    self.store.as_ref(),
                    &id,
                    LogKind::Complete,
                    "Turn canceled.",
                    "canceled",
                );
                return true;
            }
        }
        let mut canceled = false;
        for b in [
            self.claude.clone(),
            self.codex.clone(),
            self.opencode.clone(),
            self.pi.clone(),
        ] {
            canceled |= b.cancel_session(&id);
        }
        canceled
    }

    fn clear_session_log(&self, session_id: &str) -> Result<()> {
        let mut session = self
            .store
            .get_session(session_id)?
            .context("session not found")?;
        session.log.clear();
        session.tokens = 0;
        // Drop the backend's conversation too. Clearing only atelier's view
        // would leave the agent still remembering every prior turn, so the
        // next prompt would answer from a transcript the user just erased.
        session.backend_session_id.clear();
        session.status_text.clear();
        session.progress = 0.0;
        session.updated_at_ms = now_ms();
        self.store.create_session(session)
    }

    fn project_root(&self) -> Option<PathBuf> {
        let session = self.current_session()?;
        crate::project_paths::resolve_project_working_dir(&session.project_id).ok()
    }
}

fn capitalize(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Two presses of Escape within the window cancel a running turn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EscCancel {
    None,
    Arm,
    Cancel,
}

pub fn esc_cancel_action(
    last_ms: &mut Option<i64>,
    now_ms: i64,
    window_ms: u32,
    busy: bool,
    insert_mode: bool,
) -> EscCancel {
    if !busy {
        *last_ms = None;
        return EscCancel::None;
    }
    if let Some(last) = *last_ms {
        let elapsed = now_ms - last;
        *last_ms = None;
        if (0..=window_ms as i64).contains(&elapsed) {
            return EscCancel::Cancel;
        }
    }
    if insert_mode {
        *last_ms = Some(now_ms);
        return EscCancel::Arm;
    }
    EscCancel::None
}

// ─── Terminal lifecycle ───────────────────────────────────────────────────

struct TerminalGuard {
    enhanced_keys: bool,
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut out = std::io::stdout();
        execute!(out, EnterAlternateScreen, EnableBracketedPaste, EnableMouseCapture)?;
        // Disambiguated keys let us tell Ctrl+J from Enter and see
        // Shift+Enter — without them the composer loses its newline chord.
        let enhanced_keys = execute!(
            out,
            PushKeyboardEnhancementFlags(
                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                    | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                    | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
            )
        )
        .is_ok();
        Ok(Self { enhanced_keys })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut out = std::io::stdout();
        if self.enhanced_keys {
            let _ = execute!(out, PopKeyboardEnhancementFlags);
        }
        let _ = execute!(out, DisableMouseCapture, DisableBracketedPaste, LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}

pub fn run(cfg: Config, store: Arc<JsonStore>) -> Result<()> {
    let guard = TerminalGuard::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    terminal.clear()?;

    let events = EventStream::spawn();
    // Any store mutation — including from agent worker threads — wakes the loop.
    let tx = events.sender();
    store.set_notifier(Box::new(move || {
        let _ = tx.send(Event::StateChanged);
    }));

    let mut app = App::new(cfg, store);
    normalize_stored_models(&mut app);
    if !app.skin_supports_enhanced_keys(guard.enhanced_keys) {
        app.toast("warning: enhanced keyboard not negotiated");
    }

    let result = event_loop(&mut app, &mut terminal, &events);

    drop(guard);
    app.store.flush_now().ok();
    result
}

impl App {
    fn skin_supports_enhanced_keys(&self, ok: bool) -> bool {
        ok
    }
}

type Term = Terminal<CrosstermBackend<Stdout>>;

fn event_loop(app: &mut App, terminal: &mut Term, events: &EventStream) -> Result<()> {
    draw(app, terminal)?;

    while let Some(first) = events.next() {
        let mut batch = vec![first];
        batch.extend(events.drain_pending());

        for event in batch {
            match event {
                Event::Key(key) => {
                    if handle_key(app, &key) {
                        return Ok(());
                    }
                }
                Event::Mouse(m) => handle_mouse(app, &m),
                Event::Paste(text) => handle_paste(app, &text),
                Event::Tick => app.tick_phase = app.tick_phase.wrapping_add(1),
                Event::Resize | Event::StateChanged => {}
                Event::StartPendingTurn => start_pending_turn(app),
            }
        }

        sync_model_catalog(app);
        if let Some((_, until)) = &app.toast {
            if now_ms() > *until {
                app.toast = None;
            }
        }
        draw(app, terminal)?;
    }
    Ok(())
}

fn handle_mouse(app: &mut App, m: &MouseEvent) {
    if app.route != Route::Session || app.show_help || app.ss.overlay.is_some() {
        return;
    }
    let Some(hit) = app.ss.timeline_hits else {
        return;
    };
    let b = hit.body;
    let inside =
        m.column >= b.x && m.column < b.x + b.width && m.row >= b.y && m.row < b.y + b.height;
    if !inside {
        return;
    }
    match m.kind {
        MouseEventKind::ScrollUp => {
            app.ss.scroll = app.ss.scroll.saturating_add(session::TIMELINE_SCROLL_STEP);
        }
        MouseEventKind::ScrollDown => {
            app.ss.scroll = app.ss.scroll.saturating_sub(session::TIMELINE_SCROLL_STEP);
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let Some(sess) = app.current_session() else {
                return;
            };
            // The geometry recorded by the frame that was drawn, so the hit
            // test measures exactly the rows the user clicked on.
            let entries = session::timeline::timeline_entries(
                &sess.log,
                &app.ss.expanded_tools,
                hit.content_w,
            );
            let content_row = hit.vp.top.saturating_add(m.row - b.y);
            let Some(i) = session::timeline::entry_at_row(&entries, hit.content_w, content_row)
            else {
                return;
            };
            // Select without stealing focus, so clicking while typing does not
            // pull the user out of the composer.
            app.ss.timeline_selected = Some(i);
            // A row with a body to show toggles it; every other row still copies.
            if entries[i].expandable() {
                app.ss.toggle_expanded_tool(entries[i].log_index);
                app.ss.timeline_reveal = true;
                return;
            }
            let text = session::timeline::entry_copy_text(&entries[i]);
            if text.is_empty() {
                return;
            }
            if crate::ui::clipboard::copy(&text) {
                app.toast("copied to clipboard");
            } else {
                app.toast("copy failed");
            }
        }
        _ => {}
    }
}

/// Returns true when the app should quit.
fn handle_key(app: &mut App, key: &Key) -> bool {
    if app.toast.is_some() {
        app.toast = None;
    }
    if app.show_help {
        app.show_help = false;
        return false;
    }

    // Screens get first refusal so typing beats single-letter shortcuts.
    let screen_owns = match app.route {
        Route::Dashboard => false,
        Route::NewSession => new_session::owns_key_before_global(&app.ns, key),
        Route::Session => session::keys::owns_key_before_global(&app.ss, key),
    };
    if !screen_owns {
        if let Some(action) = app.cfg.lookup(Scope::Global, key) {
            match action {
                Action::Quit => return true,
                Action::NewSession => {
                    app.ns.reset_with_defaults(&app.cfg);
                    app.route = Route::NewSession;
                    return false;
                }
                Action::CommandPalette => {
                    app.toast("Command palette — coming soon");
                    return false;
                }
                Action::OpenSettings => {
                    app.toast("Settings — coming soon");
                    return false;
                }
                Action::Help => {
                    app.show_help = true;
                    return false;
                }
                _ => {}
            }
        }
    }

    match app.route {
        Route::Dashboard => handle_dashboard_key(app, key),
        Route::NewSession => handle_new_session_key(app, key),
        Route::Session => handle_session_key(app, key),
    }
    false
}

fn running_sessions(app: &App) -> Vec<Session> {
    app.store
        .list_sessions(None)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.status == crate::state::SessionStatus::Running)
        .collect()
}

fn handle_dashboard_key(app: &mut App, key: &Key) {
    let Some(action) = app.cfg.lookup(Scope::Dashboard, key) else {
        return;
    };
    match action {
        Action::NewSession => {
            app.ns.reset_with_defaults(&app.cfg);
            app.route = Route::NewSession;
        }
        Action::CommandPalette => app.toast("Command palette — coming soon"),
        Action::OpenSettings => app.toast("Settings — coming soon"),
        Action::Help => app.show_help = true,
        Action::NextItem => {
            let n = running_sessions(app).len() as u32;
            if n > 0 {
                app.dashboard_sel = (app.dashboard_sel + 1) % n;
            }
        }
        Action::PrevItem => {
            let n = running_sessions(app).len() as u32;
            if n > 0 {
                app.dashboard_sel = (app.dashboard_sel + n - 1) % n;
            }
        }
        Action::OpenItem => {
            let running = running_sessions(app);
            if let Some(s) = running.get(app.dashboard_sel as usize) {
                app.current_session_id = Some(s.id.clone());
                app.ss.reset();
                app.route = Route::Session;
            }
        }
        _ => {}
    }
}

fn handle_new_session_key(app: &mut App, key: &Key) {
    match new_session::handle_key(&mut app.ns, key) {
        new_session::SubmitOutcome::None => {}
        new_session::SubmitOutcome::Cancel => app.route = Route::Dashboard,
        new_session::SubmitOutcome::Submit => {
            let built = new_session::build_submission(&mut app.ns);
            let id = built.session.id.clone();
            let backend_name = built.session.backend.clone();
            if app.store.create_session(built.session).is_err() {
                app.route = Route::Dashboard;
                return;
            }
            app.current_session_id = Some(id.clone());
            app.pending_turn = if built.initial_task.is_empty() {
                None
            } else {
                Some(PendingTurn {
                    session_id: id,
                    backend_name,
                    prompt: built.initial_task,
                })
            };
            app.ss.reset();
            app.route = Route::Session;
            if app.pending_turn.is_some() {
                start_pending_turn(app);
            }
        }
    }
}

fn start_pending_turn(app: &mut App) {
    let Some(turn) = app.pending_turn.take() else {
        return;
    };
    let _ = turn.backend_name;

    if agents::clear_command(&turn.prompt) {
        let _ = app.clear_session_log(&turn.session_id);
        return;
    }
    let plan_body = agents::plan_command_body(&turn.prompt);
    let display = plan_body.unwrap_or(&turn.prompt).to_string();
    if display.trim().is_empty() {
        return;
    }
    let backend_prompt = if plan_body.is_some() {
        agents::compose_planning_prompt(&display)
    } else {
        display.clone()
    };
    app.dispatch_turn(&turn.session_id, &display, &backend_prompt, Vec::new());
}

fn handle_session_key(app: &mut App, key: &Key) {
    // Escape twice cancels an in-flight request.
    if key.is(Code::Escape) {
        let busy = app.session_busy();
        let insert = app.ss.mode == session::Mode::Insert;
        let action = esc_cancel_action(
            &mut app.pending_cancel_esc_ms,
            now_ms(),
            app.cfg.agents.cancel_double_press_ms,
            busy,
            insert,
        );
        match action {
            EscCancel::None => {}
            EscCancel::Arm => app.toast("Press Esc again to cancel request"),
            EscCancel::Cancel => {
                if app.cancel_active_turn() {
                    app.toast("Agent request canceled");
                } else {
                    app.toast("No active request to cancel");
                }
                return;
            }
        }
    } else {
        app.pending_cancel_esc_ms = None;
    }

    let session = app.current_session();
    let log = session.as_ref().map(|s| s.log.clone()).unwrap_or_default();
    let outcome = session::keys::handle_key_with_history(&mut app.ss, key, &app.cfg, &log);

    match outcome {
        Outcome::None => {}
        Outcome::Back => app.route = Route::Dashboard,
        Outcome::Submit => submit_session_prompt(app),
        Outcome::SidebarActivate => activate_sidebar(app),
        Outcome::CreateSubSession => {
            if let Some(selected) = selected_sidebar_session(app) {
                app.ns.reset();
                app.ns.prefill_from_session(&selected);
                app.route = Route::NewSession;
            }
        }
        Outcome::DeleteSessionRequested => delete_selected(app),
        Outcome::ClearSessionRequested => clear_selected(app),
        Outcome::OverlayAttachSelected => match app.ss.overlay.as_ref().map(|o| o.kind) {
            Some(session::OverlayKind::ModelPicker) => apply_model_selection(app),
            _ => {
                // Candidate gathering for the @/# pickers is not wired up yet.
                app.ss.close_overlay();
                app.toast("No matching context");
            }
        },
        Outcome::OpenModelPicker => open_model_picker(app),
    }
}

fn sidebar_rows(app: &App) -> Vec<session::sidebar::SidebarRow> {
    let sessions = app.store.list_sessions(None).unwrap_or_default();
    let projects = app.store.list_projects().unwrap_or_default();
    let query = if app.ss.sidebar_search_active {
        app.ss.sidebar_query.as_str().trim().to_string()
    } else {
        String::new()
    };
    session::sidebar::build_sidebar_rows(&projects, &sessions, &query, &app.ss.collapsed_projects)
}

fn selected_sidebar_session(app: &App) -> Option<Session> {
    let rows = sidebar_rows(app);
    let id = session::sidebar::selected_sidebar_session_id(&rows, app.ss.sidebar_selected)?;
    app.store.get_session(id).ok().flatten()
}

fn activate_sidebar(app: &mut App) {
    let Some(next) = selected_sidebar_session(app) else {
        return;
    };
    if Some(&next.id) != app.current_session_id.as_ref() {
        app.current_session_id = Some(next.id);
        app.ss.reset_for_session_switch();
    }
}

fn delete_selected(app: &mut App) {
    let Some(selected) = selected_sidebar_session(app) else {
        return;
    };
    if !app.ss.request_delete(&selected.id) {
        app.toast("Press d again or Enter to delete selected session");
        return;
    }
    if app.store.delete_session(&selected.id).is_err() {
        return;
    }
    app.ss.clear_pending_delete();
    app.toast("Session deleted");

    if app.current_session_id.as_deref() == Some(selected.id.as_str()) {
        let remaining = app.store.list_sessions(None).unwrap_or_default();
        let replacement = remaining
            .iter()
            .find(|s| s.project_id == selected.project_id)
            .or_else(|| remaining.first())
            .map(|s| s.id.clone());
        match replacement {
            Some(id) => {
                app.current_session_id = Some(id);
                app.ss.reset_for_session_switch();
            }
            None => {
                app.current_session_id = None;
                app.ss.reset();
                app.route = Route::Dashboard;
            }
        }
    }
}

/// Resolve the current backend's model list and open the picker overlay.
fn open_model_picker(app: &mut App) {
    let Some(session) = app.current_session() else {
        return;
    };
    app.ss.model_options = model_options_for(app, &session.backend, &session.model);
    app.ss.open_overlay(session::OverlayKind::ModelPicker);
}

/// The picker rows for a backend: its CLI's live catalog once the prefetch has
/// landed, and the built-in table until then or when the CLI can't be asked.
///
/// The built-in placeholder always leads, because it is the model a fresh
/// session of that backend actually runs and so has to stay pickable.
fn model_options_for(app: &App, backend: &str, session_model: &str) -> Vec<session::ModelOption> {
    let mut options = session::builtin_model_options(backend);
    match app.catalog(backend) {
        Some(Catalog::Ready(models)) => options.extend(models),
        Some(Catalog::Loading) => options.push(session::ModelOption {
            id: String::new(),
            label: "Loading models…".to_string(),
            description: format!("asking {backend}"),
        }),
        Some(Catalog::Unlisted) | Some(Catalog::Failed) | None => {}
    }
    session::ensure_current_model_row(&mut options, session_model, backend);
    options
}

impl App {
    fn catalog(&self, backend: &str) -> Option<Catalog> {
        self.model_catalogs.lock().unwrap().get(backend).cloned()
    }
}

/// Keep the visible session's model catalog fetched and honoured.
///
/// Runs once per loop pass rather than at the handful of places that open a
/// session, so every route in — the dashboard, a new session, the sidebar, a
/// deletion falling through to the next one — is covered by one hook.
fn sync_model_catalog(app: &mut App) {
    if app.route != Route::Session {
        return;
    }
    let Some(session) = app.current_session() else {
        return;
    };
    let backend = session.backend.clone();
    normalize_session_model(app, &session);
    match app.catalog(&backend) {
        None => start_catalog_fetch(app, &backend),
        Some(Catalog::Ready(models)) => apply_catalog(app, &session, &models),
        Some(Catalog::Loading) | Some(Catalog::Unlisted) => {}
        Some(Catalog::Failed) => {
            if !app.catalog_failures_toasted.contains(&backend) {
                app.catalog_failures_toasted.push(backend.clone());
                app.toast(&format!(
                    "Could not list {backend} models; showing the CLI default"
                ));
            }
        }
    }

    // A picker opened while the fetch was still out swaps in the real rows as
    // soon as they land, on the next tick.
    if app.ss.overlay.as_ref().map(|o| o.kind) == Some(session::OverlayKind::ModelPicker) {
        let fresh = model_options_for(app, &backend, &session.model);
        if fresh != app.ss.model_options {
            app.ss.model_options = fresh;
        }
    }
}

/// Rename every stored legacy model id at startup, so the dashboard and the
/// sidebar name real models too — not just whichever session gets opened.
fn normalize_stored_models(app: &mut App) {
    let Ok(sessions) = app.store.list_sessions(None) else {
        return;
    };
    for session in sessions {
        normalize_session_model(app, &session);
    }
}

/// Store the id the turn will actually run.
///
/// Sessions created by older builds — and by any config still carrying the
/// versioned ids the shipped example once used — hold names like "opus-4.6",
/// which the argv builder collapses to "opus" before the CLI ever sees them.
/// The session then advertised a model that no longer exists. Rewriting the
/// stored id changes nothing about the turn; it just stops the two disagreeing.
fn normalize_session_model(app: &mut App, session: &Session) {
    let Some(kind) = cli::Kind::from_name(&session.backend) else {
        return;
    };
    let canonical = cli::canonical_model(kind, &session.model);
    if canonical == session.model {
        return;
    }
    let canonical = canonical.to_string();
    if let Err(e) = app.store.set_session_model(&session.id, &canonical) {
        tracing::warn!("normalizing {}'s model failed: {e}", session.id);
    }
}

/// Ask a backend's CLI for its catalog on a worker thread.
fn start_catalog_fetch(app: &mut App, backend: &str) {
    let Some(kind) = cli::Kind::from_name(backend) else {
        // "mock", and anything a future session file might name.
        return;
    };
    let bin = app
        .cfg
        .agents
        .runtime(backend)
        .map(|rt| rt.bin.clone())
        .unwrap_or_else(|| kind.default_bin().to_string());
    app.model_catalogs
        .lock()
        .unwrap()
        .insert(backend.to_string(), Catalog::Loading);

    let catalogs = app.model_catalogs.clone();
    let name = backend.to_string();
    // Detached: the result is picked up from the shared map, and the 150ms
    // tick redraws often enough that no extra wakeup is needed.
    let spawned = std::thread::Builder::new()
        .name(format!("atelier-{name}-models"))
        .spawn(move || {
            let outcome = match cli::list_models(kind, &bin) {
                Ok(models) if !models.is_empty() => Catalog::Ready(models),
                // claude has no listing command, so it lands here every time
                // and keeps its curated rows, silently.
                Ok(_) => Catalog::Unlisted,
                Err(e) => {
                    tracing::warn!("listing {name} models failed: {e}");
                    Catalog::Failed
                }
            };
            catalogs.lock().unwrap().insert(name, outcome);
        });
    if let Err(e) = spawned {
        tracing::warn!("spawning the {backend} model listing failed: {e}");
        app.model_catalogs
            .lock()
            .unwrap()
            .insert(backend.to_string(), Catalog::Failed);
    }
}

/// Reconcile the session's stored model with what its CLI actually offers.
///
/// A model an older atelier stored, a `defaults.model` typo, or one the CLI has
/// since dropped would fail the turn with an obscure CLI error; fall back to the
/// backend's own default instead and say so. Only backends with a live catalog
/// are policed — claude cannot enumerate its models, so its curated list is not
/// evidence that a model is wrong.
fn apply_catalog(app: &mut App, session: &Session, models: &[session::ModelOption]) {
    let backend = session.backend.as_str();
    let stored = session.model.as_str();
    // The placeholder id is the backend's own name and already means "the
    // CLI's default", so it is always valid.
    if stored.is_empty()
        || stored == backend
        || models
            .iter()
            .any(|m| session::model_matches(&m.id, stored))
    {
        return;
    }
    if app.store.set_session_model(&session.id, backend).is_ok() {
        app.toast(&format!(
            "{backend} has no model '{stored}'; using its default"
        ));
    }
}

fn apply_model_selection(app: &mut App) {
    let Some(session) = app.current_session() else {
        app.ss.close_overlay();
        return;
    };
    let Some(overlay) = app.ss.overlay.as_ref() else {
        return;
    };
    let candidates =
        session::filter_model_options(&app.ss.model_options, overlay.query.as_str());
    let selected = (overlay.selected as usize).min(candidates.len().saturating_sub(1));
    let choice = candidates.get(selected).map(|m| (*m).clone());
    app.ss.close_overlay();
    let Some(model) = choice else {
        app.toast("No models available for this backend");
        return;
    };
    // The "Loading models…" placeholder row carries no id.
    if model.id.is_empty() {
        app.toast("Still asking the CLI for its models");
        return;
    }
    if session::model_matches(&model.id, &session.model) {
        app.toast(&format!("Model already {}", model.label));
        return;
    }
    if app.store.set_session_model(&session.id, &model.id).is_ok() {
        app.toast(&format!("Model set to {}", model.label));
    }
}

fn clear_selected(app: &mut App) {
    let Some(selected) = selected_sidebar_session(app) else {
        return;
    };
    let busy_pending = app
        .pending_turn
        .as_ref()
        .is_some_and(|p| p.session_id == selected.id);
    if busy_pending || session::timeline::session_busy(&selected.log) {
        app.ss.clear_pending_clear();
        app.toast("Cannot clear while a request is running");
        return;
    }
    if !app.ss.request_clear(&selected.id) {
        app.toast("Press c again or Enter to clear selected session");
        return;
    }
    if app.clear_session_log(&selected.id).is_err() {
        return;
    }
    app.toast("Session cleared");
    if app.current_session_id.as_deref() == Some(selected.id.as_str()) {
        app.ss.reset_for_session_switch();
    } else {
        app.ss.clear_pending_clear();
    }
}

fn submit_session_prompt(app: &mut App) {
    let Some(id) = app.current_session_id.clone() else {
        return;
    };
    // `/model` + Enter (or paste) before the live trigger saw it: open the
    // picker instead of submitting.
    if agents::model_command(app.ss.prompt.as_str()) {
        app.ss.prompt.clear();
        open_model_picker(app);
        return;
    }
    let root = app.project_root();
    let out = submission::take_submission(&mut app.ss, app.store.as_ref(), root.as_deref());

    // `/clear` is an app-level command and never reaches a backend.
    if agents::clear_command(&out.display_prompt) {
        if app.session_busy() {
            app.toast("Cannot clear while a request is running");
            return;
        }
        if app.clear_session_log(&id).is_ok() {
            app.ss.reset_for_session_switch();
            app.toast("Session cleared");
        }
        return;
    }

    if !submission::is_dispatchable(&out.display_prompt, &out.attachments) {
        return;
    }
    app.dispatch_turn(&id, &out.display_prompt, &out.backend_prompt, out.attachments);
}

fn handle_paste(app: &mut App, text: &str) {
    match app.route {
        Route::NewSession => new_session::handle_paste(&mut app.ns, text),
        Route::Session => {
            if app.ss.sidebar_search_active {
                app.ss.sidebar_query.insert_at_cursor(text);
            } else if let Some(overlay) = app.ss.overlay.as_mut() {
                overlay.query.insert_at_cursor(text);
                overlay.selected = 0;
            } else if app.ss.mode == session::Mode::Insert {
                session::composer::insert_into_prompt(&mut app.ss, text);
            }
        }
        Route::Dashboard => {}
    }
}

// ─── Drawing ──────────────────────────────────────────────────────────────

fn draw(app: &mut App, terminal: &mut Term) -> Result<()> {
    let mut cursor = None;
    terminal.draw(|frame| {
        let area = frame.area();
        let buf = frame.buffer_mut();
        let mut root = Pane::new(buf, area);
        cursor = draw_route(app, &mut root, area);

        if let Some((text, _)) = &app.toast {
            draw_toast(&mut root, &app.skin, text);
            cursor = None;
        }
        if app.show_help {
            draw_help(&mut root, app, area);
            cursor = None;
        }
    })?;
    match cursor {
        Some((x, y)) => {
            terminal.show_cursor()?;
            terminal.set_cursor_position((x, y))?;
        }
        None => terminal.hide_cursor()?,
    }
    Ok(())
}

fn draw_route(app: &mut App, root: &mut Pane<'_>, _area: Rect) -> Option<(u16, u16)> {
    match app.route {
        Route::Dashboard => {
            let sessions = app.store.list_sessions(None).unwrap_or_default();
            let projects = app.store.list_projects().unwrap_or_default();
            let running = dashboard::count_running(&sessions);
            if running == 0 {
                app.dashboard_sel = 0;
            } else if app.dashboard_sel >= running {
                app.dashboard_sel = running - 1;
            }
            let data = dashboard::compute(
                &projects,
                &sessions,
                &app.user_display,
                &app.user_initials,
                now_ms(),
            );
            dashboard::render(root, &app.cfg, &app.skin, &data, app.dashboard_sel, now_ms());
            None
        }
        Route::NewSession => {
            new_session::render(root, &app.cfg, &app.skin, &app.ns);
            None
        }
        Route::Session => {
            let Some(session) = app.current_session() else {
                app.route = Route::Dashboard;
                return None;
            };
            let sessions = app.store.list_sessions(None).unwrap_or_default();
            let projects = app.store.list_projects().unwrap_or_default();
            let busy = app.session_busy();
            session::render::render(
                root,
                &app.cfg,
                &app.skin,
                &mut app.ss,
                &session,
                &projects,
                &sessions,
                busy,
                app.tick_phase,
            )
        }
    }
}

fn draw_toast(root: &mut Pane<'_>, skin: &Skin, text: &str) {
    if root.height() < 2 {
        return;
    }
    let p = &skin.p;
    let y = root.height() - 2;
    let mut bar = root.child(0, y, root.width(), 1);
    crate::ui::widgets::fill_bg(&mut bar, p.bg);
    bar.print(
        &[
            Span::styled("› ", stb(p.accent_purple, p.bg)),
            Span::styled(text, st(p.text, p.bg)),
        ],
        2,
        0,
    );
}

fn draw_help(root: &mut Pane<'_>, app: &App, area: Rect) {
    let p = &app.skin.p;
    // Dim everything behind the modal.
    for y in 0..area.height {
        for x in 0..area.width {
            root.write_cell(x, y, " ", crate::ui::bg_only(p.bg));
        }
    }
    let w = 72.min(area.width.saturating_sub(4));
    let h = 22.min(area.height.saturating_sub(2));
    if w < 20 || h < 6 {
        return;
    }
    let x = (area.width - w) / 2;
    let y = (area.height - h) / 2;
    let mut modal = root.child(x, y, w, h);
    crate::ui::widgets::fill_bg(&mut modal, p.surface);
    crate::ui::widgets::rounded_border(&mut modal, p.border, p.surface);

    modal.print(&[Span::styled("Keymap", stb(p.text, p.surface))], 2, 1);
    let scope = app.route.scope();
    let scope_name = match scope {
        Scope::Global => "global",
        Scope::Dashboard => "dashboard",
        Scope::NewSession => "new session",
        Scope::Session => "session",
    };
    modal.print(
        &[Span::styled(
            format!("scope: {scope_name}"),
            st(p.dim, p.surface),
        )],
        2,
        2,
    );

    let mut row = 4;
    row = draw_bindings(&mut modal, p, row, "Global", &app.cfg.global);
    if row + 1 < modal.height() {
        row += 1;
    }
    let (header, bindings) = match scope {
        Scope::Dashboard => ("Dashboard", &app.cfg.dashboard),
        Scope::NewSession => ("New session", &app.cfg.new_session),
        Scope::Session => ("Session", &app.cfg.session),
        Scope::Global => ("Global", &app.cfg.global),
    };
    if scope != Scope::Global {
        draw_bindings(&mut modal, p, row, header, bindings);
    }

    if modal.height() >= 2 {
        let last = modal.height() - 2;
        modal.print(
            &[Span::styled(
                "press any key to dismiss",
                st(p.label, p.surface),
            )],
            2,
            last,
        );
    }
}

fn draw_bindings(
    modal: &mut Pane<'_>,
    p: &crate::theme::Palette,
    start_row: u16,
    header: &str,
    bindings: &[crate::config::Binding],
) -> u16 {
    let mut row = start_row;
    if row >= modal.height().saturating_sub(2) {
        return row;
    }
    modal.print(&[Span::styled(header, stb(p.muted, p.surface))], 2, row);
    row += 1;
    for b in bindings {
        if row >= modal.height().saturating_sub(2) {
            break;
        }
        let line = format!("  {:<12}  {}", b.display, b.action.as_tag());
        modal.print(&[Span::styled(line, st(p.text, p.surface))], 2, row);
        row += 1;
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Mods;

    struct Fixture {
        app: App,
        dir: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture() -> Fixture {
        let dir = std::env::temp_dir().join(format!(
            "atelier-app-{}-{}",
            std::process::id(),
            crate::clock::test_nonce()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(JsonStore::open(&dir).unwrap());
        let cfg = crate::config::parse(crate::config::DEFAULT_YAML).unwrap();
        Fixture {
            app: App::new(cfg, store),
            dir,
        }
    }

    impl Fixture {
        /// A fake agent CLI, so no test ever shells out to a real one.
        fn script(&self, name: &str, body: &str) -> String {
            let path = self.dir.join(format!("{name}.sh"));
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            path.to_string_lossy().into_owned()
        }

        /// Open a session on this backend, the way every route into the screen
        /// leaves the app.
        fn open_session(&mut self, backend: &str, model: &str) {
            self.app
                .store
                .create_session(Session {
                    id: "s1".into(),
                    project_id: "scratch".into(),
                    title: "t".into(),
                    model: model.into(),
                    backend: backend.into(),
                    branch: "main".into(),
                    status: crate::state::SessionStatus::Running,
                    status_text: String::new(),
                    progress: 0.0,
                    started_at_ms: 1,
                    updated_at_ms: 1,
                    tokens: 0,
                    backend_session_id: String::new(),
                    log: vec![],
                })
                .unwrap();
            self.app.current_session_id = Some("s1".into());
            self.app.route = Route::Session;
        }

        /// Drive the loop's catalog hook until the prefetch thread has landed.
        fn settle_catalog(&mut self, backend: &str) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                sync_model_catalog(&mut self.app);
                if !matches!(self.app.catalog(backend), None | Some(Catalog::Loading)) {
                    // One more pass, so the landed catalog is acted on.
                    sync_model_catalog(&mut self.app);
                    return;
                }
                assert!(std::time::Instant::now() < deadline, "catalog never landed");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    fn type_str(app: &mut App, text: &str) {
        for c in text.chars() {
            assert!(!handle_key(app, &Key::ch(c)), "typing should not quit");
        }
    }

    #[test]
    fn q_quits_from_the_dashboard() {
        let mut f = fixture();
        assert!(handle_key(&mut f.app, &Key::ch('q')));
    }

    #[test]
    fn ctrl_c_quits_too() {
        let mut f = fixture();
        assert!(handle_key(
            &mut f.app,
            &Key::new(Code::Char('c'), Mods::ctrl())
        ));
    }

    #[test]
    fn ctrl_n_opens_the_new_session_form_from_anywhere() {
        let mut f = fixture();
        handle_key(&mut f.app, &Key::new(Code::Char('n'), Mods::ctrl()));
        assert_eq!(f.app.route, Route::NewSession);
    }

    #[test]
    fn the_help_overlay_swallows_exactly_one_key() {
        let mut f = fixture();
        handle_key(&mut f.app, &Key::ch('?'));
        assert!(f.app.show_help);
        // The next key dismisses and is consumed — `q` must not quit here.
        assert!(!handle_key(&mut f.app, &Key::ch('q')));
        assert!(!f.app.show_help);
        // Now it quits.
        assert!(handle_key(&mut f.app, &Key::ch('q')));
    }

    #[test]
    fn a_toast_is_dismissed_without_swallowing_the_key() {
        let mut f = fixture();
        f.app.toast("something happened");
        // Unlike the help overlay, a toast must not eat the keystroke.
        assert!(handle_key(&mut f.app, &Key::ch('q')));
    }

    #[test]
    fn submitting_the_form_creates_a_session_and_opens_it() {
        let mut f = fixture();
        handle_key(&mut f.app, &Key::new(Code::Char('n'), Mods::ctrl()));
        assert_eq!(f.app.route, Route::NewSession);

        type_str(&mut f.app, "scratch");
        // Tab to the task field (project -> model -> task).
        handle_key(&mut f.app, &Key::new(Code::Tab, Mods::NONE));
        handle_key(&mut f.app, &Key::new(Code::Tab, Mods::NONE));
        type_str(&mut f.app, "hello");
        handle_key(&mut f.app, &Key::new(Code::Enter, Mods::NONE));

        assert_eq!(f.app.route, Route::Session);
        let id = f.app.current_session_id.clone().expect("a session is open");
        let session = f.app.store.get_session(&id).unwrap().unwrap();
        assert_eq!(session.project_id, "scratch");
        assert_eq!(session.status_text, "starting up…");
    }

    #[test]
    fn escape_from_the_form_returns_to_the_dashboard() {
        let mut f = fixture();
        handle_key(&mut f.app, &Key::new(Code::Char('n'), Mods::ctrl()));
        handle_key(&mut f.app, &Key::new(Code::Escape, Mods::NONE));
        assert_eq!(f.app.route, Route::Dashboard);
    }

    #[test]
    fn typing_in_the_form_does_not_trigger_global_shortcuts() {
        let mut f = fixture();
        handle_key(&mut f.app, &Key::new(Code::Char('n'), Mods::ctrl()));
        // `q` and `?` are global bindings, but the project field owns them.
        type_str(&mut f.app, "q?");
        assert_eq!(f.app.route, Route::NewSession);
        assert!(!f.app.show_help);
        assert_eq!(f.app.ns.project.as_str(), "q?");
    }

    #[test]
    fn the_dashboard_opens_a_running_session_with_enter() {
        let mut f = fixture();
        f.app
            .store
            .create_session(Session {
                id: "s1".into(),
                project_id: "scratch".into(),
                title: "t".into(),
                model: "opus-4.6".into(),
                backend: "mock".into(),
                branch: "main".into(),
                status: crate::state::SessionStatus::Running,
                status_text: String::new(),
                progress: 0.0,
                started_at_ms: 1,
                updated_at_ms: 1,
                tokens: 0,
                backend_session_id: String::new(),
                log: vec![],
            })
            .unwrap();

        handle_key(&mut f.app, &Key::new(Code::Enter, Mods::NONE));
        assert_eq!(f.app.route, Route::Session);
        assert_eq!(f.app.current_session_id.as_deref(), Some("s1"));
    }

    #[test]
    fn a_slash_clear_submission_empties_the_log_without_a_backend() {
        let mut f = fixture();
        f.app
            .store
            .create_session(Session {
                id: "s1".into(),
                project_id: "scratch".into(),
                title: "t".into(),
                model: "opus-4.6".into(),
                backend: "mock".into(),
                branch: "main".into(),
                status: crate::state::SessionStatus::Running,
                status_text: "busy".into(),
                progress: 0.5,
                started_at_ms: 1,
                updated_at_ms: 1,
                tokens: 123,
                backend_session_id: "sess-abc".into(),
                log: vec![
                    crate::state::LogEntry::new(1, LogKind::User, "hello"),
                    crate::state::LogEntry::new(2, LogKind::Complete, "Turn complete.")
                        .with_meta("task complete"),
                ],
            })
            .unwrap();
        f.app.current_session_id = Some("s1".into());
        f.app.route = Route::Session;

        f.app.ss.prompt.insert_at_cursor("/clear");
        submit_session_prompt(&mut f.app);

        let session = f.app.store.get_session("s1").unwrap().unwrap();
        assert!(session.log.is_empty());
        assert_eq!(session.tokens, 0);
        assert_eq!(session.status_text, "");
        // The agent's own conversation goes too: keeping it would answer the
        // next prompt from a transcript the user just erased.
        assert_eq!(session.backend_session_id, "");
    }

    #[test]
    fn slash_model_opens_the_picker_and_enter_switches_the_model() {
        let mut f = fixture();
        f.app
            .store
            .create_session(Session {
                id: "s1".into(),
                project_id: "scratch".into(),
                title: "t".into(),
                model: "opus-4.6".into(),
                backend: "claude".into(),
                branch: "main".into(),
                status: crate::state::SessionStatus::Running,
                status_text: String::new(),
                progress: 0.0,
                started_at_ms: 1,
                updated_at_ms: 1,
                tokens: 0,
                backend_session_id: String::new(),
                log: vec![],
            })
            .unwrap();
        f.app.current_session_id = Some("s1".into());
        f.app.route = Route::Session;

        // Typed live: the picker opens on the final char, before any Enter.
        type_str(&mut f.app, "/model");
        assert_eq!(
            f.app.ss.overlay.as_ref().map(|o| o.kind),
            Some(session::OverlayKind::ModelPicker)
        );
        assert!(f.app.ss.prompt.is_empty());

        // The claude catalog was resolved when the picker opened.
        let ids: Vec<&str> = f.app.ss.model_options.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["claude", "opus", "fable", "sonnet", "haiku"]);

        // Down×3 + Enter selects the fourth row.
        handle_key(&mut f.app, &Key::new(Code::Down, Mods::NONE));
        handle_key(&mut f.app, &Key::new(Code::Down, Mods::NONE));
        handle_key(&mut f.app, &Key::new(Code::Down, Mods::NONE));
        handle_key(&mut f.app, &Key::new(Code::Enter, Mods::NONE));
        assert!(f.app.ss.overlay.is_none());
        let session = f.app.store.get_session("s1").unwrap().unwrap();
        assert_eq!(session.model, "sonnet");
        assert!(session.log.is_empty(), "no turn was dispatched");
    }

    const CODEX_JSON: &str = r#"{"models":[
        {"slug":"gpt-5.6-sol","display_name":"GPT-5.6-Sol","visibility":"list","priority":1},
        {"slug":"gpt-5.4-mini","display_name":"GPT-5.4-Mini","visibility":"list","priority":23}
    ]}"#;

    #[test]
    fn a_codex_picker_lists_the_cli_catalog_and_asks_only_once() {
        let mut f = fixture();
        let calls = f.dir.join("calls.log");
        let bin = f.script(
            "codex",
            &format!("echo call >> {}\ncat <<'EOF'\n{CODEX_JSON}\nEOF", calls.display()),
        );
        f.app.cfg.agents.codex.bin = bin;
        f.open_session("codex", "codex");
        f.settle_catalog("codex");

        type_str(&mut f.app, "/model");
        let ids: Vec<&str> = f.app.ss.model_options.iter().map(|m| m.id.as_str()).collect();
        // The placeholder leads — it is what this session actually runs — and
        // the live rows follow in the CLI's own priority order.
        assert_eq!(ids, ["codex", "gpt-5.6-sol", "gpt-5.4-mini"]);

        // Reopening reuses the cache rather than shelling out again.
        handle_key(&mut f.app, &Key::new(Code::Escape, Mods::NONE));
        f.settle_catalog("codex");
        type_str(&mut f.app, "/model");
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);

        // And picking a live row writes it through.
        handle_key(&mut f.app, &Key::new(Code::Down, Mods::NONE));
        handle_key(&mut f.app, &Key::new(Code::Enter, Mods::NONE));
        assert_eq!(
            f.app.store.get_session("s1").unwrap().unwrap().model,
            "gpt-5.6-sol"
        );
    }

    #[test]
    fn a_failing_listing_falls_back_to_the_builtin_row_and_toasts_once() {
        let mut f = fixture();
        f.app.cfg.agents.codex.bin = f.script("codex", "echo boom >&2\nexit 2");
        f.open_session("codex", "codex");
        f.settle_catalog("codex");
        assert!(f.app.toast.is_some(), "the failure is reported");

        f.app.toast = None;
        sync_model_catalog(&mut f.app);
        assert!(f.app.toast.is_none(), "and reported only once");

        type_str(&mut f.app, "/model");
        let ids: Vec<&str> = f.app.ss.model_options.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["codex"]);
    }

    #[test]
    fn a_model_the_cli_does_not_list_falls_back_to_the_backend_default() {
        let mut f = fixture();
        f.app.cfg.agents.codex.bin = f.script("codex", &format!("cat <<'EOF'\n{CODEX_JSON}\nEOF"));
        // A model an older atelier stored, or a `defaults.model` typo.
        f.open_session("codex", "gpt-4o-imaginary");
        f.settle_catalog("codex");

        let session = f.app.store.get_session("s1").unwrap().unwrap();
        assert_eq!(session.model, "codex", "rewritten to the CLI's default");
        let toast = f.app.toast.as_ref().expect("the rewrite is announced").0.clone();
        assert!(toast.contains("gpt-4o-imaginary"), "{toast}");
    }

    #[test]
    fn a_legacy_model_id_is_renamed_to_the_one_the_turn_runs() {
        let mut f = fixture();
        f.app.cfg.agents.claude.bin = "/definitely/not/a/binary".into();
        // What the shipped config used to seed, and what every session created
        // from it still carries.
        f.open_session("claude", "opus-4.6");
        f.settle_catalog("claude");

        let session = f.app.store.get_session("s1").unwrap().unwrap();
        assert_eq!(session.model, "opus", "the id the argv already used");
        // A rename, not a model change, so it is not announced.
        assert!(f.app.toast.is_none());

        // The picker then marks it without needing an extra row.
        type_str(&mut f.app, "/model");
        let ids: Vec<&str> = f.app.ss.model_options.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["claude", "opus", "fable", "sonnet", "haiku"]);
    }

    #[test]
    fn a_claude_model_is_never_rewritten_because_its_list_is_not_authoritative() {
        let mut f = fixture();
        // claude has no listing command, so nothing here can prove the model
        // wrong — `--model` also takes full names and third-party ids.
        f.app.cfg.agents.claude.bin = "/definitely/not/a/binary".into();
        f.open_session("claude", "claude-fable-5");
        f.settle_catalog("claude");

        assert_eq!(
            f.app.store.get_session("s1").unwrap().unwrap().model,
            "claude-fable-5"
        );
        assert!(f.app.toast.is_none(), "and nothing is reported");

        // The picker still shows what the session runs, alongside the aliases.
        type_str(&mut f.app, "/model");
        let ids: Vec<&str> = f.app.ss.model_options.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            ["claude", "opus", "fable", "sonnet", "haiku", "claude-fable-5"]
        );
    }

    #[test]
    fn a_pasted_slash_model_submission_opens_the_picker_instead_of_dispatching() {
        let mut f = fixture();
        f.app
            .store
            .create_session(Session {
                id: "s1".into(),
                project_id: "scratch".into(),
                title: "t".into(),
                model: "opus-4.6".into(),
                backend: "claude".into(),
                branch: "main".into(),
                status: crate::state::SessionStatus::Running,
                status_text: String::new(),
                progress: 0.0,
                started_at_ms: 1,
                updated_at_ms: 1,
                tokens: 0,
                backend_session_id: String::new(),
                log: vec![],
            })
            .unwrap();
        f.app.current_session_id = Some("s1".into());
        f.app.route = Route::Session;

        // Pasted text bypasses the per-keystroke trigger; submission catches it.
        f.app.ss.prompt.insert_at_cursor("/model");
        submit_session_prompt(&mut f.app);
        assert_eq!(
            f.app.ss.overlay.as_ref().map(|o| o.kind),
            Some(session::OverlayKind::ModelPicker)
        );
        assert!(f.app.ss.prompt.is_empty());
        let session = f.app.store.get_session("s1").unwrap().unwrap();
        assert!(session.log.is_empty(), "no turn was dispatched");

        // Enter on the current model is a no-op close: the stored "opus-4.6"
        // is a legacy spelling of the "opus" entry, so nothing is rewritten.
        handle_key(&mut f.app, &Key::new(Code::Down, Mods::NONE));
        handle_key(&mut f.app, &Key::new(Code::Enter, Mods::NONE));
        assert!(f.app.ss.overlay.is_none());
        let session = f.app.store.get_session("s1").unwrap().unwrap();
        assert_eq!(session.model, "opus-4.6");
    }

    #[test]
    fn a_failed_turn_no_longer_blocks_clearing_the_session() {
        // The user-visible half of the stuck-spinner bug: with the turn never
        // marked terminal, /clear answered "Cannot clear while a request is
        // running" forever.
        let failed_log = vec![
            crate::state::LogEntry::new(1, LogKind::User, "go"),
            crate::state::LogEntry::new(2, LogKind::Agent, "claude exited with code 1")
                .with_meta("error"),
            crate::state::LogEntry::new(3, LogKind::Complete, "Turn failed.").with_meta("error"),
        ];
        // Legacy shape: the log just stops at the error line.
        let legacy_log = vec![
            crate::state::LogEntry::new(1, LogKind::User, "go"),
            crate::state::LogEntry::new(2, LogKind::Agent, "claude exited with code 1")
                .with_meta("error"),
        ];

        for (name, log) in [("terminal", failed_log), ("legacy", legacy_log)] {
            let mut f = fixture();
            f.app
                .store
                .create_session(Session {
                    id: "s1".into(),
                    project_id: "scratch".into(),
                    title: "t".into(),
                    model: "opus-4.6".into(),
                    backend: "mock".into(),
                    branch: "main".into(),
                    status: crate::state::SessionStatus::Running,
                    status_text: String::new(),
                    progress: 0.0,
                    started_at_ms: 1,
                    updated_at_ms: 1,
                    tokens: 9,
                    backend_session_id: String::new(),
                    log,
                })
                .unwrap();
            f.app.current_session_id = Some("s1".into());
            f.app.route = Route::Session;

            assert!(!f.app.session_busy(), "{name}: failed turn must not read busy");

            f.app.ss.prompt.insert_at_cursor("/clear");
            submit_session_prompt(&mut f.app);
            let session = f.app.store.get_session("s1").unwrap().unwrap();
            assert!(session.log.is_empty(), "{name}: /clear should have emptied the log");
        }
    }

    #[test]
    fn cancel_needs_two_escapes_inside_the_window() {
        let mut last = None;
        assert_eq!(
            esc_cancel_action(&mut last, 1_000, 200, true, true),
            EscCancel::Arm
        );
        assert_eq!(last, Some(1_000));
        assert_eq!(
            esc_cancel_action(&mut last, 1_150, 200, true, true),
            EscCancel::Cancel
        );
        assert_eq!(last, None);
    }

    #[test]
    fn a_slow_second_escape_re_arms_instead_of_cancelling() {
        let mut last = None;
        esc_cancel_action(&mut last, 2_000, 200, true, true);
        assert_eq!(
            esc_cancel_action(&mut last, 2_250, 200, true, true),
            EscCancel::Arm
        );
        assert_eq!(last, Some(2_250));
    }

    #[test]
    fn an_armed_escape_still_cancels_from_normal_mode() {
        let mut last = None;
        assert_eq!(
            esc_cancel_action(&mut last, 1_000, 200, true, true),
            EscCancel::Arm
        );
        assert_eq!(
            esc_cancel_action(&mut last, 1_150, 200, true, false),
            EscCancel::Cancel
        );

        // But normal mode never arms on its own — Escape there means "back".
        let mut last = None;
        assert_eq!(
            esc_cancel_action(&mut last, 1_000, 200, true, false),
            EscCancel::None
        );
        assert_eq!(last, None);
    }

    #[test]
    fn an_idle_session_never_arms_cancellation() {
        let mut last = Some(500);
        assert_eq!(
            esc_cancel_action(&mut last, 600, 200, false, true),
            EscCancel::None
        );
        assert_eq!(last, None, "the armed state is dropped when not busy");
    }

    #[test]
    fn capitalize_handles_empty_and_unicode() {
        assert_eq!(capitalize("valentin"), "Valentin");
        assert_eq!(capitalize(""), "");
        assert_eq!(capitalize("étienne"), "Étienne");
    }
}
