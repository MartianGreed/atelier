//! Key dispatch for the session screen.
//!
//! Order matters throughout. The app consults [`owns_key_before_global`] first,
//! so that typing in the composer wins over single-letter global shortcuts;
//! only keys the screen disclaims reach the global keymap.

use super::composer::{
    self, cancel_history_recall, is_prompt_newline_key, prompt_cursor_move_down,
    prompt_cursor_move_up, prompt_key_cancels_history_recall, prompt_key_text_needs_normalization,
    HistoryDirection,
};
use super::timeline::timeline_entries;
use super::{Focus, Mode, OverlayKind, PromptMode, State, TIMELINE_SCROLL_STEP};
use crate::config::{Action, Config, Scope};
use crate::key::{Code, Key};
use crate::state::LogEntry;
use crate::ui::widgets::text_input_owns_key;

/// What the app must do in response to a keypress.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    None,
    Back,
    Submit,
    SidebarActivate,
    CreateSubSession,
    DeleteSessionRequested,
    ClearSessionRequested,
    OverlayAttachSelected,
    /// `/model` was typed: the app resolves the backend's model list (pi's is
    /// fetched from the CLI) and opens the picker.
    OpenModelPicker,
}

/// Does the session screen claim this key before the global keymap?
pub fn owns_key_before_global(state: &State, key: &Key) -> bool {
    if state.mode == Mode::Insert {
        if state.overlay.is_some() {
            return key.is(Code::Escape)
                || key.is_ctrl('c')
                || key.is(Code::Enter)
                || key.is(Code::Down)
                || key.is(Code::Up)
                || key.is_shift_tab()
                || text_input_owns_key(key);
        }
        if key.is(Code::Escape)
            || key.is_ctrl('c')
            || key.is(Code::Enter)
            || key.is_ctrl_enter()
            || key.is_shift_tab()
        {
            return true;
        }
        if state.prompt_mode == PromptMode::Plan
            && (key.is(Code::Char('@')) || key.is(Code::Char('#')))
        {
            return true;
        }
        // Away from the composer, typing is not text entry.
        if state.focus != Focus::Prompt {
            return false;
        }
        return is_prompt_newline_key(key)
            || key.is(Code::Up)
            || key.is(Code::Down)
            || text_input_owns_key(key);
    }

    // Normal mode.
    if state.sidebar_search_active {
        return key.is(Code::Escape)
            || key.is(Code::Enter)
            || key.is(Code::Down)
            || key.is(Code::Up)
            || text_input_owns_key(key);
    }
    if state.has_pending_confirmation() && (key.is(Code::Enter) || key.is(Code::Escape)) {
        return true;
    }
    key.is(Code::Char('/'))
        || key.is(Code::Char('j'))
        || key.is(Code::Char('k'))
        || key.is(Code::Char('a'))
        || key.is(Code::Char('d'))
        || key.is(Code::Char('c'))
        || key.is(Code::Char('o'))
        || key.is(Code::Enter)
        || key.is(Code::Down)
        || key.is(Code::Up)
}

pub fn handle_key(state: &mut State, key: &Key, cfg: &Config) -> Outcome {
    handle_key_with_history(state, key, cfg, &[])
}

pub fn handle_key_with_history(
    state: &mut State,
    key: &Key,
    cfg: &Config,
    log: &[LogEntry],
) -> Outcome {
    match state.mode {
        Mode::Insert => handle_insert_key(state, key, cfg, log),
        Mode::Normal => handle_normal_key(state, key, cfg, log),
    }
}

fn handle_insert_key(state: &mut State, key: &Key, cfg: &Config, log: &[LogEntry]) -> Outcome {
    if state.overlay.is_some() {
        return handle_overlay_key(state, key, cfg);
    }

    // Prompt-mode toggle, via the keymap or the literal chord.
    match cfg.lookup(Scope::Session, key) {
        Some(Action::TogglePromptMode) => {
            state.toggle_prompt_mode();
            return Outcome::None;
        }
        None if key.is_shift_tab() => {
            state.toggle_prompt_mode();
            return Outcome::None;
        }
        _ => {}
    }

    if state.prompt_mode == PromptMode::Plan {
        if key.is(Code::Char('@')) {
            state.open_overlay(OverlayKind::SessionPicker);
            return Outcome::None;
        }
        if key.is(Code::Char('#')) {
            state.open_overlay(OverlayKind::FilePicker);
            return Outcome::None;
        }
    }

    if key.is(Code::Escape) || key.is_ctrl('c') {
        state.mode = Mode::Normal;
        if state.focus == Focus::Prompt {
            state.focus = Focus::Timeline;
        }
        return Outcome::None;
    }

    // Ctrl-modified scroll and pane bindings still work while typing.
    if key.mods.ctrl {
        match cfg.lookup(Scope::Session, key) {
            Some(Action::ScrollDown) => {
                state.scroll = state.scroll.saturating_sub(TIMELINE_SCROLL_STEP);
                return Outcome::None;
            }
            Some(Action::ScrollUp) => {
                state.scroll = state.scroll.saturating_add(TIMELINE_SCROLL_STEP);
                return Outcome::None;
            }
            Some(Action::FocusSidebar) => {
                return handle_session_action(state, Action::FocusSidebar);
            }
            _ => {}
        }
    }

    // Backspace on an empty prompt removes the last attachment chip.
    if key.is(Code::Backspace) && state.prompt.is_empty() && !state.attachments.is_empty() {
        state.attachments.pop();
        return Outcome::None;
    }

    if is_prompt_newline_key(key) {
        composer::insert_into_prompt(state, "\n");
        return Outcome::None;
    }

    if key.is(Code::Up) {
        state.focus = Focus::Prompt;
        if !composer::recall_prompt_history(state, log, HistoryDirection::Older) {
            prompt_cursor_move_up(&mut state.prompt);
        }
        return Outcome::None;
    }
    if key.is(Code::Down) {
        state.focus = Focus::Prompt;
        if !composer::recall_prompt_history(state, log, HistoryDirection::Newer) {
            prompt_cursor_move_down(&mut state.prompt);
        }
        return Outcome::None;
    }

    if let Some(text) = prompt_key_text_needs_normalization(key) {
        composer::insert_into_prompt(state, &text);
        return Outcome::None;
    }

    // Both spellings submit, whatever `send_prompt` is bound to: terminals
    // rarely distinguish Ctrl+Enter from Enter.
    if key.is(Code::Enter) || key.is_ctrl_enter() {
        return Outcome::Submit;
    }

    state.focus = Focus::Prompt;
    if prompt_key_cancels_history_recall(key) {
        cancel_history_recall(state);
    }
    state.prompt.handle_key(key);
    // `/model` opens the picker live, as soon as the composer spells it out.
    if crate::agents::model_command(state.prompt.as_str()) {
        state.prompt.clear();
        return Outcome::OpenModelPicker;
    }
    Outcome::None
}

fn handle_overlay_key(state: &mut State, key: &Key, cfg: &Config) -> Outcome {
    let toggles = matches!(
        cfg.lookup(Scope::Session, key),
        Some(Action::TogglePromptMode)
    ) || (cfg.lookup(Scope::Session, key).is_none() && key.is_shift_tab());
    if toggles {
        state.toggle_prompt_mode();
        return Outcome::None;
    }
    if key.is(Code::Escape) || key.is_ctrl('c') {
        state.close_overlay();
        return Outcome::None;
    }
    if key.is(Code::Enter) {
        return Outcome::OverlayAttachSelected;
    }
    let Some(overlay) = state.overlay.as_mut() else {
        return Outcome::None;
    };
    if key.is(Code::Down) {
        overlay.selected = overlay.selected.saturating_add(1);
        return Outcome::None;
    }
    if key.is(Code::Up) {
        overlay.selected = overlay.selected.saturating_sub(1);
        return Outcome::None;
    }
    // Only reset the selection when the query text actually changed, so cursor
    // motion inside the field doesn't jump the highlight.
    let before = overlay.query.byte_len();
    overlay.query.handle_key(key);
    if overlay.query.byte_len() != before {
        overlay.selected = 0;
    }
    Outcome::None
}

fn handle_sidebar_search_key(state: &mut State, key: &Key) -> Outcome {
    if key.is(Code::Escape) {
        state.sidebar_search_active = false;
        state.sidebar_query.clear();
        state.sidebar_selected = 0;
        return Outcome::None;
    }
    if key.is(Code::Enter) {
        return Outcome::SidebarActivate;
    }
    if key.is(Code::Down) {
        state.sidebar_selected = state.sidebar_selected.saturating_add(1);
        return Outcome::None;
    }
    if key.is(Code::Up) {
        state.sidebar_selected = state.sidebar_selected.saturating_sub(1);
        return Outcome::None;
    }
    let before = state.sidebar_query.byte_len();
    state.sidebar_query.handle_key(key);
    if state.sidebar_query.byte_len() != before {
        state.sidebar_selected = 0;
    }
    Outcome::None
}

fn handle_normal_key(state: &mut State, key: &Key, cfg: &Config, log: &[LogEntry]) -> Outcome {
    if state.sidebar_search_active {
        // Every key is query text. There used to be a ctrl escape hatch here,
        // for a sidebar that could vanish out from under the search box; the
        // sidebar is permanent now, and `esc` already clears the query.
        return handle_sidebar_search_key(state, key);
    }

    if key.is(Code::Enter) {
        if state.pending_delete_session_id.is_some() {
            return Outcome::DeleteSessionRequested;
        }
        if state.pending_clear_session_id.is_some() {
            return Outcome::ClearSessionRequested;
        }
    }
    if key.is(Code::Escape) && state.has_pending_confirmation() {
        state.clear_pending_delete();
        state.clear_pending_clear();
        return Outcome::None;
    }
    if key.is(Code::Escape) {
        return Outcome::Back;
    }

    if key.is(Code::Char('i')) {
        state.mode = Mode::Insert;
        state.focus = Focus::Prompt;
        return Outcome::None;
    }
    if key.is(Code::Char('/')) {
        state.sidebar_search_active = true;
        state.focus = Focus::Sidebar;
        state.sidebar_selected = 0;
        state.clear_pending_delete();
        state.clear_pending_clear();
        return Outcome::None;
    }
    // The timeline claims j/k only while it actually holds the focus; from
    // anywhere else they keep driving the sidebar exactly as before.
    if state.focus == Focus::Timeline {
        let down = key.is(Code::Char('j')) || key.is(Code::Down);
        let up = key.is(Code::Char('k')) || key.is(Code::Up);
        if down || up {
            // Structure only — the count does not depend on expansion or width.
            let len = timeline_entries(log, &[], 0).len();
            state.move_timeline_selection(if down { 1 } else { -1 }, len);
            state.timeline_reveal = true;
            return Outcome::None;
        }
        if cfg.lookup(Scope::Session, key) == Some(Action::ToggleExpand) {
            return toggle_selected_expansion(state, log);
        }
    }
    if key.is(Code::Char('j')) || key.is(Code::Down) {
        move_sidebar(state, 1);
        return Outcome::None;
    }
    if key.is(Code::Char('k')) || key.is(Code::Up) {
        move_sidebar(state, -1);
        return Outcome::None;
    }
    // These letters win over the keymap deliberately.
    if key.is(Code::Char('a')) {
        return Outcome::CreateSubSession;
    }
    if key.is(Code::Char('d')) {
        return Outcome::DeleteSessionRequested;
    }
    if key.is(Code::Char('c')) {
        return Outcome::ClearSessionRequested;
    }

    match cfg.lookup(Scope::Session, key) {
        Some(action) => handle_session_action(state, action),
        None => Outcome::None,
    }
}

/// Open or close the selected row's body, if it has one to show.
///
/// Toggling requests a reveal for the same reason moving does: the viewport is
/// anchored to the bottom, so a row that grows pushes itself up and out of view.
fn toggle_selected_expansion(state: &mut State, log: &[LogEntry]) -> Outcome {
    let Some(selected) = state.timeline_selected else {
        return Outcome::None;
    };
    let entries = timeline_entries(log, &[], 0);
    let Some(entry) = entries.get(selected).filter(|e| e.expandable()) else {
        return Outcome::None;
    };
    debug_assert!(entry.kind == crate::state::LogKind::Tool);
    state.toggle_expanded_tool(entry.log_index);
    state.timeline_reveal = true;
    Outcome::None
}

fn move_sidebar(state: &mut State, delta: i32) {
    state.focus = Focus::Sidebar;
    state.clear_pending_delete();
    state.clear_pending_clear();
    if delta > 0 {
        state.sidebar_selected = state.sidebar_selected.saturating_add(1);
    } else {
        state.sidebar_selected = state.sidebar_selected.saturating_sub(1);
    }
}

fn handle_session_action(state: &mut State, action: Action) -> Outcome {
    match action {
        Action::EnterInsert => {
            state.mode = Mode::Insert;
            state.focus = Focus::Prompt;
        }
        Action::TogglePromptMode => state.toggle_prompt_mode(),
        Action::SendPrompt => {
            if state.mode == Mode::Insert {
                return Outcome::Submit;
            }
        }
        Action::OpenItem => {
            if state.focus == Focus::Sidebar {
                return Outcome::SidebarActivate;
            }
        }
        Action::SearchSessions => {
            state.sidebar_search_active = true;
            state.focus = Focus::Sidebar;
            state.sidebar_selected = 0;
        }
        Action::CreateSubSession => return Outcome::CreateSubSession,
        Action::DeleteSession => return Outcome::DeleteSessionRequested,
        Action::ClearSession => return Outcome::ClearSessionRequested,
        Action::NextSession => move_sidebar(state, 1),
        Action::PrevSession => move_sidebar(state, -1),
        Action::ToggleInspector => state.inspector_open = !state.inspector_open,
        Action::FocusPrompt => state.focus = Focus::Prompt,
        Action::FocusTimeline => state.focus = Focus::Timeline,
        Action::FocusSidebar => {
            // Lands you *in* the agent list, ready to pick one: `j`/`k` and
            // `enter` have to work without an intervening `esc`, so this leaves
            // Insert mode rather than focusing a pane that cannot be driven.
            state.mode = Mode::Normal;
            state.focus = Focus::Sidebar;
        }
        // `scroll` counts rows from the bottom, so scrolling *down* (towards
        // the latest entry) decreases it.
        Action::ScrollDown => state.scroll = state.scroll.saturating_sub(TIMELINE_SCROLL_STEP),
        Action::ScrollUp => state.scroll = state.scroll.saturating_add(TIMELINE_SCROLL_STEP),
        _ => {}
    }
    Outcome::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Mods;
    use crate::state::LogKind;

    fn cfg() -> Config {
        crate::config::parse(crate::config::DEFAULT_YAML).unwrap()
    }

    fn write_log() -> Vec<LogEntry> {
        vec![
            LogEntry::new(0, LogKind::User, "go"),
            LogEntry::new(1, LogKind::Tool, "Write — a.rs")
                .with_meta("tool_use")
                .with_payload(r#"{"file_path":"a.rs","content":"one\ntwo"}"#),
        ]
    }

    /// Ctrl+H as the kitty keyboard protocol reports it: the Backspace key with
    /// Ctrl held, rather than the legacy 0x08 byte.
    fn kitty_ctrl_h() -> Key {
        Key::from_crossterm(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Backspace,
            crossterm::event::KeyModifiers::CONTROL,
        ))
        .unwrap()
    }

    #[test]
    fn ctrl_h_jumps_to_agent_selection_in_both_modes_and_encodings() {
        let cfg = cfg();
        for key in [Key::new(Code::Char('h'), Mods::ctrl()), kitty_ctrl_h()] {
            // Normal mode.
            let mut s = State::new();
            s.mode = Mode::Normal;
            handle_key(&mut s, &key, &cfg);
            assert_eq!(s.focus, Focus::Sidebar, "normal mode, {key:?}");

            // And while typing, where the ctrl allowlist has to claim it —
            // the whole reason a chord survives alongside the plain letters.
            let mut s = State::new();
            assert_eq!(s.mode, Mode::Insert);
            handle_key(&mut s, &key, &cfg);
            assert_eq!(s.focus, Focus::Sidebar, "insert mode, {key:?}");
            assert_eq!(s.mode, Mode::Normal, "and `j`/`k` work immediately");
            assert!(s.prompt.is_empty(), "and it never reaches the composer");
        }
    }

    #[test]
    fn plain_backspace_still_edits_the_prompt() {
        let cfg = cfg();
        let mut s = State::new();
        type_ascii(&mut s, &cfg, "hi");
        handle_key(&mut s, &Key::new(Code::Backspace, Mods::NONE), &cfg);
        assert_eq!(s.prompt.as_str(), "h");
        assert_eq!(s.focus, Focus::Prompt, "and does not jump to the sidebar");
        assert_eq!(s.mode, Mode::Insert);
    }

    #[test]
    fn h_jumps_to_agent_selection_from_normal_mode() {
        let cfg = cfg();
        let log = write_log();
        let mut s = State::new();
        s.mode = Mode::Normal;
        s.focus = Focus::Timeline;

        handle_key_with_history(&mut s, &Key::ch('h'), &cfg, &log);
        assert_eq!(s.focus, Focus::Sidebar);

        // `j`/`k` drive the list straight away, with no intervening `esc`.
        handle_key_with_history(&mut s, &Key::ch('j'), &cfg, &log);
        handle_key_with_history(&mut s, &Key::ch('j'), &cfg, &log);
        assert_eq!(s.sidebar_selected, 2);
        assert_eq!(
            handle_key_with_history(&mut s, &Key::new(Code::Enter, Mods::NONE), &cfg, &log),
            Outcome::SidebarActivate
        );
    }

    #[test]
    fn h_still_types_in_the_composer() {
        // The one regression a single-letter binding can cause.
        let cfg = cfg();
        let mut s = State::new();
        type_ascii(&mut s, &cfg, "hush");
        assert_eq!(s.prompt.as_str(), "hush");
        assert_eq!(s.focus, Focus::Prompt);
    }

    #[test]
    fn jk_move_the_timeline_selection_only_while_it_holds_the_focus() {
        let cfg = cfg();
        let log = write_log();
        let mut state = State::new();
        state.mode = Mode::Normal;

        // From the prompt, j still drives the sidebar and takes the focus.
        handle_key_with_history(&mut state, &Key::ch('j'), &cfg, &log);
        assert_eq!(state.focus, Focus::Sidebar);
        assert_eq!(state.timeline_selected, None);

        state.focus = Focus::Timeline;
        handle_key_with_history(&mut state, &Key::ch('j'), &cfg, &log);
        assert_eq!(state.focus, Focus::Timeline, "the timeline keeps the focus");
        assert_eq!(state.timeline_selected, Some(1), "from the last entry");
        assert!(state.timeline_reveal);

        handle_key_with_history(&mut state, &Key::ch('k'), &cfg, &log);
        assert_eq!(state.timeline_selected, Some(0));
    }

    #[test]
    fn o_toggles_the_selected_rows_body_by_log_index() {
        let cfg = cfg();
        let log = write_log();
        let mut state = State::new();
        state.mode = Mode::Normal;
        state.focus = Focus::Timeline;
        state.timeline_selected = Some(1);

        handle_key_with_history(&mut state, &Key::ch('o'), &cfg, &log);
        assert_eq!(state.expanded_tools, vec![1], "the tool's log index");
        assert!(state.timeline_reveal, "growing a row must reveal it");

        handle_key_with_history(&mut state, &Key::ch('o'), &cfg, &log);
        assert!(state.expanded_tools.is_empty(), "and toggles back shut");
    }

    #[test]
    fn o_on_a_row_with_nothing_to_expand_does_nothing() {
        let cfg = cfg();
        let log = write_log();
        let mut state = State::new();
        state.mode = Mode::Normal;
        state.focus = Focus::Timeline;
        state.timeline_selected = Some(0); // the user entry

        handle_key_with_history(&mut state, &Key::ch('o'), &cfg, &log);
        assert!(state.expanded_tools.is_empty());
    }

    fn type_ascii(state: &mut State, cfg: &Config, text: &str) {
        for c in text.chars() {
            assert_eq!(handle_key(state, &Key::ch(c), cfg), Outcome::None);
        }
    }

    #[test]
    fn the_prompt_types_normal_text_despite_session_shortcuts() {
        let cfg = cfg();
        let mut s = State::new();
        type_ascii(&mut s, &cfg, "/@#ijkpst");
        assert_eq!(s.prompt.as_str(), "/@#ijkpst");
        assert!(s.inspector_open);
        assert_eq!(s.scroll, 0);
        assert_eq!(s.focus, Focus::Prompt);
        assert_eq!(s.mode, Mode::Insert);
    }

    #[test]
    fn ctrl_u_and_ctrl_d_scroll_from_the_prompt() {
        let cfg = cfg();
        let mut s = State::new();
        handle_key(&mut s, &Key::new(Code::Char('u'), Mods::ctrl()), &cfg);
        assert_eq!(s.scroll, 5);
        handle_key(&mut s, &Key::new(Code::Char('d'), Mods::ctrl()), &cfg);
        assert_eq!(s.scroll, 0);
        // The unmodified letters still type.
        type_ascii(&mut s, &cfg, "ud");
        assert_eq!(s.prompt.as_str(), "ud");
    }

    fn ctrl_h() -> Key {
        Key::new(Code::Char('h'), Mods::ctrl())
    }

    #[test]
    fn ctrl_h_from_the_composer_lands_in_the_agent_list() {
        let cfg = cfg();
        let mut s = State::new();
        type_ascii(&mut s, &cfg, "draft");

        assert_eq!(handle_key(&mut s, &ctrl_h(), &cfg), Outcome::None);
        assert_eq!(s.mode, Mode::Normal);
        assert_eq!(s.focus, Focus::Sidebar);
        assert_eq!(s.prompt.as_str(), "draft", "the draft is left alone");

        // And `enter` opens the selection without an intervening `s`.
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Enter, Mods::NONE), &cfg),
            Outcome::SidebarActivate
        );
    }

    #[test]
    fn ctrl_h_is_not_claimed_before_the_global_keymap() {
        // The composer must disclaim it, or `Config::lookup` never sees it.
        let mut s = State::new();
        assert_eq!(s.mode, Mode::Insert);
        assert_eq!(s.focus, Focus::Prompt);
        assert!(!owns_key_before_global(&s, &ctrl_h()));

        s.mode = Mode::Normal;
        assert!(!owns_key_before_global(&s, &ctrl_h()));
    }

    #[test]
    fn enter_submits_and_escape_walks_back_out() {
        let cfg = cfg();
        let mut s = State::new();
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Enter, Mods::NONE), &cfg),
            Outcome::Submit
        );
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Escape, Mods::NONE), &cfg),
            Outcome::None
        );
        assert_eq!(s.mode, Mode::Normal);
        assert_eq!(s.focus, Focus::Timeline);
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Escape, Mods::NONE), &cfg),
            Outcome::Back
        );
    }

    #[test]
    fn ctrl_c_leaves_insert_mode_without_quitting_or_losing_the_draft() {
        let cfg = cfg();
        let mut s = State::new();
        type_ascii(&mut s, &cfg, "draft");
        handle_key(&mut s, &Key::new(Code::Char('c'), Mods::ctrl()), &cfg);
        assert_eq!(s.mode, Mode::Normal);
        assert_eq!(s.prompt.as_str(), "draft");
    }

    #[test]
    fn shift_tab_toggles_prompt_mode_and_keeps_the_draft() {
        let cfg = cfg();
        let mut s = State::new();
        type_ascii(&mut s, &cfg, "draft");
        handle_key(&mut s, &Key::new(Code::BackTab, Mods::NONE), &cfg);
        assert_eq!(s.prompt_mode, PromptMode::Plan);
        assert_eq!(s.prompt.as_str(), "draft");
        handle_key(&mut s, &Key::new(Code::BackTab, Mods::NONE), &cfg);
        assert_eq!(s.prompt_mode, PromptMode::Build);
        assert_eq!(s.prompt.as_str(), "draft");
    }

    #[test]
    fn at_and_hash_open_pickers_only_in_plan_mode() {
        let cfg = cfg();
        let mut s = State::new();
        // Build mode: they are literal text.
        type_ascii(&mut s, &cfg, "@");
        assert!(s.overlay.is_none());
        s.prompt.clear();

        s.prompt_mode = PromptMode::Plan;
        handle_key(&mut s, &Key::ch('@'), &cfg);
        assert_eq!(s.overlay.as_ref().unwrap().kind, OverlayKind::SessionPicker);
        handle_key(&mut s, &Key::new(Code::Escape, Mods::NONE), &cfg);
        assert!(s.overlay.is_none());

        handle_key(&mut s, &Key::ch('#'), &cfg);
        assert_eq!(s.overlay.as_ref().unwrap().kind, OverlayKind::FilePicker);
    }

    #[test]
    fn typing_slash_model_requests_the_picker_and_clears_the_prompt() {
        let cfg = cfg();
        let mut s = State::new();
        type_ascii(&mut s, &cfg, "/mode");
        assert_eq!(
            handle_key(&mut s, &Key::ch('l'), &cfg),
            Outcome::OpenModelPicker
        );
        assert!(s.prompt.is_empty());

        // Once the app opens the overlay, further typing lands in its filter
        // query, not the composer.
        s.open_overlay(OverlayKind::ModelPicker);
        handle_key(&mut s, &Key::ch('x'), &cfg);
        assert_eq!(s.overlay.as_ref().unwrap().query.as_str(), "x");
        assert!(s.prompt.is_empty());

        // Esc discards the command entirely.
        handle_key(&mut s, &Key::new(Code::Escape, Mods::NONE), &cfg);
        assert!(s.overlay.is_none());
        assert!(s.prompt.is_empty());

        // Backspacing a pasted longer command down to `/model` also triggers.
        s.prompt.insert_at_cursor("/modelz");
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Backspace, Mods::NONE), &cfg),
            Outcome::OpenModelPicker
        );
        assert!(s.prompt.is_empty());
    }

    #[test]
    fn overlay_navigation_and_query_editing() {
        let cfg = cfg();
        let mut s = State::new();
        s.prompt_mode = PromptMode::Plan;
        handle_key(&mut s, &Key::ch('#'), &cfg);

        handle_key(&mut s, &Key::new(Code::Down, Mods::NONE), &cfg);
        handle_key(&mut s, &Key::new(Code::Down, Mods::NONE), &cfg);
        assert_eq!(s.overlay.as_ref().unwrap().selected, 2);

        // Typing resets the selection...
        handle_key(&mut s, &Key::ch('m'), &cfg);
        assert_eq!(s.overlay.as_ref().unwrap().selected, 0);
        assert_eq!(s.overlay.as_ref().unwrap().query.as_str(), "m");

        // ...but plain cursor motion does not.
        handle_key(&mut s, &Key::new(Code::Down, Mods::NONE), &cfg);
        handle_key(&mut s, &Key::new(Code::Left, Mods::NONE), &cfg);
        assert_eq!(s.overlay.as_ref().unwrap().selected, 1);

        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Enter, Mods::NONE), &cfg),
            Outcome::OverlayAttachSelected
        );
    }

    #[test]
    fn backspace_on_an_empty_prompt_pops_the_last_attachment() {
        let cfg = cfg();
        let mut s = State::new();
        s.append_attachment(super::super::Attachment::File {
            relative_path: "a.rs".into(),
            label: "a.rs".into(),
        });
        handle_key(&mut s, &Key::new(Code::Backspace, Mods::NONE), &cfg);
        assert!(s.attachments.is_empty());
    }

    #[test]
    fn normal_mode_ignores_plain_text_and_i_returns_to_insert() {
        let cfg = cfg();
        let mut s = State::new();
        s.mode = Mode::Normal;
        s.focus = Focus::Timeline;
        handle_key(&mut s, &Key::ch('x'), &cfg);
        assert!(s.prompt.is_empty());

        handle_key(&mut s, &Key::ch('i'), &cfg);
        assert_eq!(s.mode, Mode::Insert);
        assert_eq!(s.focus, Focus::Prompt);
    }

    #[test]
    fn slash_starts_sidebar_search_and_escape_clears_it() {
        let cfg = cfg();
        let mut s = State::new();
        s.mode = Mode::Normal;
        handle_key(&mut s, &Key::ch('/'), &cfg);
        assert!(s.sidebar_search_active);
        assert_eq!(s.focus, Focus::Sidebar);

        handle_key(&mut s, &Key::new(Code::Escape, Mods::NONE), &cfg);
        assert!(!s.sidebar_search_active);
        assert!(s.sidebar_query.is_empty());
    }

    #[test]
    fn sidebar_search_takes_every_letter_as_query_text() {
        let cfg = cfg();
        let mut s = State::new();
        s.mode = Mode::Normal;
        handle_key(&mut s, &Key::ch('/'), &cfg);
        // `h` included: it is a shortcut outside the box, query text inside.
        type_ascii(&mut s, &cfg, "jkadch?q/");
        assert_eq!(s.sidebar_query.as_str(), "jkadch?q/");
        assert_eq!(s.sidebar_selected, 0);

        // Arrows still navigate.
        handle_key(&mut s, &Key::new(Code::Down, Mods::NONE), &cfg);
        assert_eq!(s.sidebar_selected, 1);
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Enter, Mods::NONE), &cfg),
            Outcome::SidebarActivate
        );
    }

    #[test]
    fn normal_mode_letters_map_to_session_actions() {
        let cfg = cfg();
        let mut s = State::new();
        s.mode = Mode::Normal;
        assert_eq!(handle_key(&mut s, &Key::ch('a'), &cfg), Outcome::CreateSubSession);
        assert_eq!(
            handle_key(&mut s, &Key::ch('d'), &cfg),
            Outcome::DeleteSessionRequested
        );
        assert_eq!(
            handle_key(&mut s, &Key::ch('c'), &cfg),
            Outcome::ClearSessionRequested
        );
    }

    #[test]
    fn sidebar_navigation_then_enter_activates() {
        let cfg = cfg();
        let mut s = State::new();
        s.mode = Mode::Normal;
        handle_key(&mut s, &Key::ch('j'), &cfg);
        handle_key(&mut s, &Key::new(Code::Down, Mods::NONE), &cfg);
        handle_key(&mut s, &Key::ch('k'), &cfg);
        assert_eq!(s.sidebar_selected, 1);
        assert_eq!(s.focus, Focus::Sidebar);
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Enter, Mods::NONE), &cfg),
            Outcome::SidebarActivate
        );
    }

    #[test]
    fn pending_confirmations_capture_enter_and_escape() {
        let cfg = cfg();
        let mut s = State::new();
        s.mode = Mode::Normal;
        s.request_delete("s1");
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Enter, Mods::NONE), &cfg),
            Outcome::DeleteSessionRequested
        );
        // Escape disarms rather than leaving the screen.
        assert_eq!(
            handle_key(&mut s, &Key::new(Code::Escape, Mods::NONE), &cfg),
            Outcome::None
        );
        assert!(!s.has_pending_confirmation());
    }

    #[test]
    fn configured_shortcuts_work_away_from_the_prompt() {
        let cfg = cfg();
        let mut s = State::new();
        s.mode = Mode::Normal;

        handle_key(&mut s, &Key::new(Code::Char('I'), Mods::shift()), &cfg);
        assert!(!s.inspector_open, "I toggles the inspector");

        handle_key(&mut s, &Key::ch('p'), &cfg);
        assert_eq!(s.focus, Focus::Prompt);
        assert_eq!(s.mode, Mode::Normal, "p focuses without entering insert");

        handle_key(&mut s, &Key::ch('t'), &cfg);
        assert_eq!(s.focus, Focus::Timeline);
    }

    #[test]
    fn up_arrow_recalls_history_only_from_an_empty_prompt() {
        let cfg = cfg();
        let log = vec![
            LogEntry::new(1, LogKind::User, "older prompt"),
            LogEntry::new(2, LogKind::User, "latest prompt"),
        ];
        let mut s = State::new();
        handle_key_with_history(&mut s, &Key::new(Code::Up, Mods::NONE), &cfg, &log);
        assert_eq!(s.prompt.as_str(), "latest prompt");

        // Typing ends recall; a further Up now just moves the cursor.
        handle_key_with_history(&mut s, &Key::ch('!'), &cfg, &log);
        assert_eq!(s.prompt.as_str(), "latest prompt!");
        handle_key_with_history(&mut s, &Key::new(Code::Up, Mods::NONE), &cfg, &log);
        assert_eq!(s.prompt.as_str(), "latest prompt!");
    }

    #[test]
    fn owns_key_keeps_typing_ahead_of_global_shortcuts() {
        let mut s = State::new();
        // Insert mode: everything printable is ours.
        assert!(owns_key_before_global(&s, &Key::ch('q')));
        assert!(owns_key_before_global(&s, &Key::ch('?')));
        assert!(owns_key_before_global(&s, &Key::new(Code::Escape, Mods::NONE)));
        assert!(owns_key_before_global(
            &s,
            &Key::new(Code::Char('c'), Mods::ctrl())
        ));
        // ...but Ctrl+N is the app's.
        assert!(!owns_key_before_global(
            &s,
            &Key::new(Code::Char('n'), Mods::ctrl())
        ));

        s.mode = Mode::Normal;
        for c in ['/', 'j', 'a', 'd', 'c'] {
            assert!(owns_key_before_global(&s, &Key::ch(c)), "normal mode owns {c}");
        }
        assert!(owns_key_before_global(&s, &Key::new(Code::Enter, Mods::NONE)));
        assert!(!owns_key_before_global(&s, &Key::ch('q')), "q quits");
        // `h` is keymap-driven, like `p`/`t`/`s`, so it must reach the session
        // keymap rather than being claimed early. Global binds no `h`, so this
        // is exactly what makes it work in Normal mode and type in Insert.
        assert!(
            !owns_key_before_global(&s, &Key::ch('h')),
            "h reaches the session keymap"
        );
        assert!(!owns_key_before_global(
            &s,
            &Key::new(Code::Char('c'), Mods::ctrl())
        ));
    }

    #[test]
    fn away_from_the_composer_insert_mode_disclaims_plain_text() {
        let mut s = State::new();
        s.focus = Focus::Timeline;
        assert!(!owns_key_before_global(&s, &Key::ch('q')));
        // Control chords are still handled by the screen.
        assert!(owns_key_before_global(&s, &Key::new(Code::Escape, Mods::NONE)));
    }
}
