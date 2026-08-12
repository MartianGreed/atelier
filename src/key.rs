//! Key events, decoupled from both crossterm and the config parser.
//!
//! Mirrors `vaxis.Key`: a code, a modifier set, and the text the keypress
//! produced (`None` for pure control keys). `text` is what lets a screen decide
//! "this keystroke is typing, not a shortcut".

use crossterm::event::{KeyCode as CtCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Code {
    Char(char),
    Enter,
    Escape,
    Tab,
    BackTab,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Mods {
    pub const NONE: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: false,
    };

    pub const fn ctrl() -> Mods {
        Mods {
            ctrl: true,
            alt: false,
            shift: false,
        }
    }

    pub const fn alt() -> Mods {
        Mods {
            ctrl: false,
            alt: true,
            shift: false,
        }
    }

    pub const fn shift() -> Mods {
        Mods {
            ctrl: false,
            alt: false,
            shift: true,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Key {
    pub code: Code,
    pub mods: Mods,
    /// The text this keypress produced, if any.
    pub text: Option<String>,
}

impl Key {
    pub fn new(code: Code, mods: Mods) -> Self {
        let text = default_text_for(code, mods);
        Self { code, mods, text }
    }

    /// A plain character keypress (no modifiers).
    pub fn ch(c: char) -> Self {
        Key::new(Code::Char(c), Mods::NONE)
    }

    /// Build from a crossterm event. Returns `None` for key *release* and
    /// *repeat* bookkeeping events that the app does not act on.
    pub fn from_crossterm(ev: KeyEvent) -> Option<Self> {
        if ev.kind == KeyEventKind::Release {
            return None;
        }
        let mods = Mods {
            ctrl: ev.modifiers.contains(KeyModifiers::CONTROL),
            alt: ev.modifiers.contains(KeyModifiers::ALT),
            shift: ev.modifiers.contains(KeyModifiers::SHIFT),
        };
        let code = match ev.code {
            CtCode::Char(c) => Code::Char(c),
            CtCode::Enter => Code::Enter,
            CtCode::Esc => Code::Escape,
            CtCode::Tab => Code::Tab,
            CtCode::BackTab => Code::BackTab,
            CtCode::Backspace => Code::Backspace,
            CtCode::Delete => Code::Delete,
            CtCode::Left => Code::Left,
            CtCode::Right => Code::Right,
            CtCode::Up => Code::Up,
            CtCode::Down => Code::Down,
            CtCode::Home => Code::Home,
            CtCode::End => Code::End,
            CtCode::PageUp => Code::PageUp,
            CtCode::PageDown => Code::PageDown,
            _ => return None,
        };
        let code = canonical_code(code, mods);
        Some(Key {
            code,
            mods,
            text: default_text_for(code, mods),
        })
    }

    /// Does this keypress satisfy a binding of `(code, mods)`?
    ///
    /// Ports `vaxis.Key.matches`: exact match, plus the shifted-letter case —
    /// a binding written `"I"` in YAML carries no shift flag, but the terminal
    /// reports `Shift+i` as `Char('I')` *with* shift set.
    pub fn matches(&self, code: Code, mods: Mods) -> bool {
        if self.code == code && self.mods == mods {
            return true;
        }
        if let (Code::Char(want), Code::Char(got)) = (code, self.code) {
            if want == got
                && want.is_uppercase()
                && self.mods.shift
                && !mods.shift
                && self.mods.ctrl == mods.ctrl
                && self.mods.alt == mods.alt
            {
                return true;
            }
        }
        false
    }

    pub fn is(&self, code: Code) -> bool {
        self.matches(code, Mods::NONE)
    }

    pub fn is_ctrl(&self, c: char) -> bool {
        self.matches(Code::Char(c), Mods::ctrl())
    }

    pub fn is_alt(&self, c: char) -> bool {
        self.matches(Code::Char(c), Mods::alt())
    }

    pub fn is_ctrl_enter(&self) -> bool {
        self.matches(Code::Enter, Mods::ctrl())
    }

    /// Shift+Tab, however the terminal chose to encode it.
    pub fn is_shift_tab(&self) -> bool {
        self.code == Code::BackTab
            || (self.code == Code::Tab && self.mods.shift && !self.mods.ctrl && !self.mods.alt)
    }
}

/// Fold a terminal's chosen encoding onto one spelling.
///
/// Ctrl+H and Backspace have shared the byte `0x08` since teletypes, and the
/// two input protocols disagree about how to report it. A legacy terminal sends
/// the raw byte, which crossterm decodes as `Ctrl+H`. The kitty protocol this
/// app negotiates (`PushKeyboardEnhancementFlags`) instead names the *key*,
/// reporting Backspace with Ctrl held — so a `ctrl+h` binding silently stopped
/// resolving on exactly the terminals whose protocol we asked for.
///
/// Canonicalizing here rather than at each call site means the config keymap
/// sees one spelling, so a user's own `ctrl+h` binding works too. Only the
/// *modified* form is folded: plain Backspace stays Backspace, so the composer
/// still deletes. The cost is that Ctrl+Backspace can no longer be bound
/// separately — it is unbound today, and the collision is the terminal's, not
/// something we can decode our way out of.
fn canonical_code(code: Code, mods: Mods) -> Code {
    if code == Code::Backspace && mods.ctrl {
        return Code::Char('h');
    }
    code
}

fn default_text_for(code: Code, mods: Mods) -> Option<String> {
    match code {
        // vaxis leaves `text` set when only alt/shift are held; ctrl produces a
        // control code, not text.
        Code::Char(c) if !mods.ctrl => Some(c.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uppercase_binding_matches_shifted_keypress() {
        let shift_i = Key {
            code: Code::Char('I'),
            mods: Mods::shift(),
            text: Some("I".into()),
        };
        assert!(shift_i.matches(Code::Char('I'), Mods::NONE));
        assert!(!shift_i.matches(Code::Char('i'), Mods::NONE));
    }

    #[test]
    fn lowercase_and_uppercase_bindings_stay_distinct() {
        // config.example.yaml binds `i` -> enter_insert and `I` -> toggle_inspector.
        let i = Key::ch('i');
        assert!(i.matches(Code::Char('i'), Mods::NONE));
        assert!(!i.matches(Code::Char('I'), Mods::NONE));
    }

    #[test]
    fn ctrl_keys_carry_no_text() {
        let k = Key::new(Code::Char('c'), Mods::ctrl());
        assert!(k.text.is_none());
        assert!(k.is_ctrl('c'));
    }

    #[test]
    fn alt_keys_still_carry_text() {
        let k = Key::new(Code::Char('d'), Mods::alt());
        assert_eq!(k.text.as_deref(), Some("d"));
        assert!(k.is_alt('d'));
    }

    #[test]
    fn shift_tab_accepts_both_encodings() {
        assert!(Key::new(Code::BackTab, Mods::NONE).is_shift_tab());
        assert!(Key::new(Code::Tab, Mods::shift()).is_shift_tab());
        assert!(!Key::new(Code::Tab, Mods::NONE).is_shift_tab());
    }

    fn from_ct(code: CtCode, mods: KeyModifiers) -> Key {
        Key::from_crossterm(KeyEvent::new(code, mods)).unwrap()
    }

    #[test]
    fn ctrl_h_resolves_under_both_terminal_encodings() {
        // Legacy terminals send the raw 0x08 byte, which crossterm decodes as
        // Ctrl+H...
        let legacy = from_ct(CtCode::Char('h'), KeyModifiers::CONTROL);
        assert!(legacy.is_ctrl('h'));

        // ...while the kitty protocol this app negotiates names the key
        // instead, reporting Backspace with Ctrl held. Both must match a
        // `ctrl+h` binding, or reaching the agent list from the composer dies
        // on exactly the terminals whose protocol we asked for.
        let kitty = from_ct(CtCode::Backspace, KeyModifiers::CONTROL);
        assert!(kitty.is_ctrl('h'), "got {kitty:?}");
        assert_eq!(legacy, kitty, "one spelling reaches the keymap");
    }

    #[test]
    fn plain_backspace_still_deletes() {
        // The fold is limited to the ctrl-modified form: unmodified and
        // alt-modified Backspace are what the composer edits with.
        let bare = from_ct(CtCode::Backspace, KeyModifiers::NONE);
        assert!(bare.is(Code::Backspace));
        assert!(!bare.is_ctrl('h'));

        let alt = from_ct(CtCode::Backspace, KeyModifiers::ALT);
        assert!(alt.matches(Code::Backspace, Mods::alt()));
    }
}
