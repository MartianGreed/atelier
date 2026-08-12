//! Actions, scopes, bindings and key-string parsing. Ports the keymap half of
//! `config.zig`.

use crate::key::{Code, Key, Mods};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Action {
    // global
    Quit,
    NewSession,
    CommandPalette,
    OpenSettings,
    Help,
    // dashboard
    NextItem,
    PrevItem,
    OpenItem,
    // new_session
    NextBlock,
    PrevBlock,
    CycleAgent,
    CycleAgentBack,
    Submit,
    Cancel,
    // session
    EnterInsert,
    SearchSessions,
    CreateSubSession,
    DeleteSession,
    ClearSession,
    NextSession,
    PrevSession,
    ToggleInspector,
    ToggleExpand,
    FocusPrompt,
    FocusTimeline,
    FocusSidebar,
    ScrollDown,
    ScrollUp,
    PauseAgent,
    StopAgent,
    SendPrompt,
    TogglePromptMode,
}

impl Action {
    /// The YAML spelling — the Zig enum tag name.
    pub fn as_tag(self) -> &'static str {
        use Action::*;
        match self {
            Quit => "quit",
            NewSession => "new_session",
            CommandPalette => "command_palette",
            OpenSettings => "open_settings",
            Help => "help",
            NextItem => "next_item",
            PrevItem => "prev_item",
            OpenItem => "open_item",
            NextBlock => "next_block",
            PrevBlock => "prev_block",
            CycleAgent => "cycle_agent",
            CycleAgentBack => "cycle_agent_back",
            Submit => "submit",
            Cancel => "cancel",
            EnterInsert => "enter_insert",
            SearchSessions => "search_sessions",
            CreateSubSession => "create_sub_session",
            DeleteSession => "delete_session",
            ClearSession => "clear_session",
            NextSession => "next_session",
            PrevSession => "prev_session",
            ToggleInspector => "toggle_inspector",
            ToggleExpand => "toggle_expand",
            FocusPrompt => "focus_prompt",
            FocusTimeline => "focus_timeline",
            FocusSidebar => "focus_sidebar",
            ScrollDown => "scroll_down",
            ScrollUp => "scroll_up",
            PauseAgent => "pause_agent",
            StopAgent => "stop_agent",
            SendPrompt => "send_prompt",
            TogglePromptMode => "toggle_prompt_mode",
        }
    }

    pub fn from_tag(name: &str) -> Option<Action> {
        use Action::*;
        Some(match name {
            "quit" => Quit,
            "new_session" => NewSession,
            "command_palette" => CommandPalette,
            "open_settings" => OpenSettings,
            "help" => Help,
            "next_item" => NextItem,
            "prev_item" => PrevItem,
            "open_item" => OpenItem,
            "next_block" => NextBlock,
            "prev_block" => PrevBlock,
            "cycle_agent" => CycleAgent,
            "cycle_agent_back" => CycleAgentBack,
            // The new-session picker chose a model before it chose an agent;
            // configs written against that name keep working.
            "cycle_model" => CycleAgent,
            "cycle_model_back" => CycleAgentBack,
            // The sidebar used to be hideable. Configs binding the old toggle
            // now jump to agent selection instead — which is what pressing it
            // on a hidden sidebar was for anyway.
            "toggle_sidebar" => FocusSidebar,
            "submit" => Submit,
            "cancel" => Cancel,
            "enter_insert" => EnterInsert,
            "search_sessions" => SearchSessions,
            "create_sub_session" => CreateSubSession,
            "delete_session" => DeleteSession,
            "clear_session" => ClearSession,
            "next_session" => NextSession,
            "prev_session" => PrevSession,
            "toggle_inspector" => ToggleInspector,
            "toggle_expand" => ToggleExpand,
            "focus_prompt" => FocusPrompt,
            "focus_timeline" => FocusTimeline,
            "focus_sidebar" => FocusSidebar,
            "scroll_down" => ScrollDown,
            "scroll_up" => ScrollUp,
            "pause_agent" => PauseAgent,
            "stop_agent" => StopAgent,
            "send_prompt" => SendPrompt,
            "toggle_prompt_mode" => TogglePromptMode,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Global,
    Dashboard,
    NewSession,
    Session,
}

#[derive(Clone, Debug)]
pub struct Binding {
    pub code: Code,
    pub mods: Mods,
    pub action: Action,
    /// Original YAML text, kept for diagnostics and for the key hints the UI
    /// renders in footers and the help overlay.
    pub display: String,
}

impl Binding {
    const fn stat(code: Code, mods: Mods, action: Action, display: &'static str) -> StaticBinding {
        StaticBinding {
            code,
            mods,
            action,
            display,
        }
    }
}

/// A compile-time fallback binding.
#[derive(Clone, Copy, Debug)]
pub struct StaticBinding {
    pub code: Code,
    pub mods: Mods,
    pub action: Action,
    pub display: &'static str,
}

/// Built-in essentials the dashboard keeps even when the user's config omits
/// them. Ports `dashboard_fallback_bindings` (`config.zig:135`).
pub const DASHBOARD_FALLBACK: &[StaticBinding] = &[
    Binding::stat(Code::Char('j'), Mods::NONE, Action::NextItem, "j"),
    Binding::stat(Code::Down, Mods::NONE, Action::NextItem, "down"),
    Binding::stat(Code::Char('k'), Mods::NONE, Action::PrevItem, "k"),
    Binding::stat(Code::Up, Mods::NONE, Action::PrevItem, "up"),
    Binding::stat(Code::Enter, Mods::NONE, Action::OpenItem, "enter"),
    Binding::stat(Code::Char('n'), Mods::NONE, Action::NewSession, "n"),
    Binding::stat(Code::Char('/'), Mods::NONE, Action::CommandPalette, "/"),
    Binding::stat(Code::Char('s'), Mods::NONE, Action::OpenSettings, "s"),
    Binding::stat(Code::Char('?'), Mods::NONE, Action::Help, "?"),
];

/// Ports `session_fallback_bindings` (`config.zig:147`).
pub const SESSION_FALLBACK: &[StaticBinding] = &[
    Binding::stat(Code::Char('i'), Mods::NONE, Action::EnterInsert, "i"),
    Binding::stat(
        Code::Tab,
        Mods::shift(),
        Action::TogglePromptMode,
        "shift+tab",
    ),
    Binding::stat(Code::Char('/'), Mods::NONE, Action::SearchSessions, "/"),
    Binding::stat(Code::Char('a'), Mods::NONE, Action::CreateSubSession, "a"),
    Binding::stat(Code::Char('d'), Mods::NONE, Action::DeleteSession, "d"),
    Binding::stat(Code::Char('c'), Mods::NONE, Action::ClearSession, "c"),
    Binding::stat(Code::Char('j'), Mods::NONE, Action::NextSession, "j"),
    Binding::stat(Code::Down, Mods::NONE, Action::NextSession, "down"),
    Binding::stat(Code::Char('d'), Mods::ctrl(), Action::ScrollDown, "ctrl+d"),
    Binding::stat(Code::Char('k'), Mods::NONE, Action::PrevSession, "k"),
    Binding::stat(Code::Up, Mods::NONE, Action::PrevSession, "up"),
    Binding::stat(Code::Char('u'), Mods::ctrl(), Action::ScrollUp, "ctrl+u"),
    Binding::stat(Code::Enter, Mods::NONE, Action::OpenItem, "enter"),
    Binding::stat(Code::Char('o'), Mods::NONE, Action::ToggleExpand, "o"),
    // All three reach agent selection. These fallbacks are what actually ship
    // the change: `config.yaml` is written once on first run and never
    // migrated, so an existing user's file still says `focus_sidebar: "s"` and
    // knows nothing about `h`. Fallbacks are consulted last, so a user who
    // binds these keys themselves still wins.
    Binding::stat(Code::Char('h'), Mods::NONE, Action::FocusSidebar, "h"),
    Binding::stat(Code::Char('s'), Mods::NONE, Action::FocusSidebar, "s"),
    Binding::stat(Code::Char('h'), Mods::ctrl(), Action::FocusSidebar, "ctrl+h"),
];

pub fn fallback_bindings(scope: Scope) -> &'static [StaticBinding] {
    match scope {
        Scope::Dashboard => DASHBOARD_FALLBACK,
        Scope::Session => SESSION_FALLBACK,
        _ => &[],
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum KeyParseError {
    #[error("invalid key binding")]
    InvalidKeyBinding,
}

pub struct ParsedKey {
    pub code: Code,
    pub mods: Mods,
}

/// Parse a binding string like `"ctrl+n"`, `"shift+tab"`, `"?"`.
///
/// Everything before the final `+`-separated segment is a modifier.
pub fn parse_key(text: &str) -> Result<ParsedKey, KeyParseError> {
    let mut mods = Mods::default();
    let parts: Vec<&str> = text.split('+').collect();
    let (last, modifiers) = parts
        .split_last()
        .ok_or(KeyParseError::InvalidKeyBinding)?;
    for m in modifiers {
        apply_modifier(&mut mods, m)?;
    }
    Ok(ParsedKey {
        code: code_for(last)?,
        mods,
    })
}

fn apply_modifier(mods: &mut Mods, name: &str) -> Result<(), KeyParseError> {
    if name.eq_ignore_ascii_case("ctrl") {
        mods.ctrl = true;
    } else if name.eq_ignore_ascii_case("alt") {
        mods.alt = true;
    } else if name.eq_ignore_ascii_case("shift") {
        mods.shift = true;
    } else if name.eq_ignore_ascii_case("cmd")
        || name.eq_ignore_ascii_case("meta")
        || name.eq_ignore_ascii_case("super")
    {
        // On a TTY these carry no practical distinction for our purposes;
        // collapse to ctrl so terminals without kitty-keyboard still resolve
        // the binding.
        mods.ctrl = true;
    } else {
        return Err(KeyParseError::InvalidKeyBinding);
    }
    Ok(())
}

fn code_for(name: &str) -> Result<Code, KeyParseError> {
    if name.is_empty() {
        return Err(KeyParseError::InvalidKeyBinding);
    }
    let named = [
        ("enter", Code::Enter),
        ("return", Code::Enter),
        ("esc", Code::Escape),
        ("escape", Code::Escape),
        ("space", Code::Char(' ')),
        ("tab", Code::Tab),
        ("backspace", Code::Backspace),
        ("left", Code::Left),
        ("right", Code::Right),
        ("up", Code::Up),
        ("down", Code::Down),
        ("home", Code::Home),
        ("end", Code::End),
        ("page_up", Code::PageUp),
        ("pageup", Code::PageUp),
        ("page_down", Code::PageDown),
        ("pagedown", Code::PageDown),
        ("delete", Code::Delete),
        ("del", Code::Delete),
    ];
    for (n, code) in named {
        if name.eq_ignore_ascii_case(n) {
            return Ok(code);
        }
    }
    // Single-character literal (ascii or multibyte).
    let mut chars = name.chars();
    let first = chars.next().ok_or(KeyParseError::InvalidKeyBinding)?;
    if chars.next().is_some() {
        return Err(KeyParseError::InvalidKeyBinding);
    }
    Ok(Code::Char(first))
}

pub fn match_in(bindings: &[Binding], key: &Key) -> Option<Action> {
    bindings
        .iter()
        .find(|b| key.matches(b.code, b.mods))
        .map(|b| b.action)
}

pub fn match_in_static(bindings: &[StaticBinding], key: &Key) -> Option<Action> {
    bindings
        .iter()
        .find(|b| key.matches(b.code, b.mods))
        .map(|b| b.action)
}

/// The first binding for `action`, for rendering key hints.
pub fn first_display(bindings: &[Binding], action: Action) -> Option<&str> {
    bindings
        .iter()
        .find(|b| b.action == action)
        .map(|b| b.display.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_tags_round_trip() {
        for tag in [
            "quit",
            "toggle_prompt_mode",
            "scroll_up",
            "cycle_agent_back",
            "focus_sidebar",
        ] {
            let a = Action::from_tag(tag).expect("known tag");
            assert_eq!(a.as_tag(), tag);
        }
        // Legacy spellings still resolve, onto today's action.
        assert_eq!(Action::from_tag("cycle_model"), Some(Action::CycleAgent));
        assert_eq!(
            Action::from_tag("cycle_model_back"),
            Some(Action::CycleAgentBack)
        );
        // The sidebar stopped being hideable; the old tag now lands on the
        // action that took its place. One-way, like `cycle_model`.
        assert_eq!(
            Action::from_tag("toggle_sidebar"),
            Some(Action::FocusSidebar)
        );
        assert!(Action::from_tag("nope").is_none());
    }

    #[test]
    fn the_session_fallbacks_carry_every_agent_selection_key() {
        // `config.yaml` is written once and never migrated, so an existing
        // user's file has no `h`. These fallbacks are the only thing that
        // reaches them — without this the feature ships to nobody.
        for key in [
            Key::ch('h'),
            Key::ch('s'),
            Key::new(Code::Char('h'), Mods::ctrl()),
        ] {
            assert_eq!(
                match_in_static(SESSION_FALLBACK, &key),
                Some(Action::FocusSidebar),
                "for {key:?}"
            );
        }
    }

    #[test]
    fn parse_key_handles_modifiers_and_named_keys() {
        let k = parse_key("ctrl+n").unwrap();
        assert_eq!(k.code, Code::Char('n'));
        assert_eq!(k.mods, Mods::ctrl());

        let k = parse_key("shift+tab").unwrap();
        assert_eq!(k.code, Code::Tab);
        assert_eq!(k.mods, Mods::shift());

        let k = parse_key("enter").unwrap();
        assert_eq!(k.code, Code::Enter);
        assert_eq!(k.mods, Mods::NONE);

        let k = parse_key("ctrl+,").unwrap();
        assert_eq!(k.code, Code::Char(','));
        assert_eq!(k.mods, Mods::ctrl());
    }

    #[test]
    fn cmd_meta_super_collapse_to_ctrl() {
        for spelling in ["cmd+k", "meta+k", "super+k"] {
            let k = parse_key(spelling).unwrap();
            assert_eq!(k.mods, Mods::ctrl(), "{spelling}");
        }
    }

    #[test]
    fn parse_key_rejects_multi_char_and_unknown_modifiers() {
        assert!(parse_key("abc").is_err());
        assert!(parse_key("hyper+k").is_err());
        assert!(parse_key("").is_err());
    }
}
