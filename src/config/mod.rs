//! User config: `~/.atelier/config.yaml`.
//!
//! Parsing walks the YAML tree by hand rather than deriving `Deserialize`,
//! because the original loader is deliberately lenient in ways a derive cannot
//! express: unknown action names warn and are skipped, an agent runtime is
//! either a scalar bin name or a map, and a binding is either a string or a
//! list of strings. Those affordances are load-bearing for existing configs.

pub mod keymap;

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use saphyr::{LoadableYamlNode, Scalar, Yaml};

use crate::key::Key;
pub use keymap::{Action, Binding, Scope};

/// Shipped defaults, written to `~/.atelier/config.yaml` on first run.
pub const DEFAULT_YAML: &str = include_str!("default.yaml");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Terminal {
    pub min_cols: u16,
    pub min_rows: u16,
    pub fps: u16,
}

impl Default for Terminal {
    fn default() -> Self {
        Self {
            min_cols: 120,
            min_rows: 40,
            fps: 30,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserInfo {
    pub display_name: String,
    pub initials: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Defaults {
    /// The scalar form of `defaults.model`. Empty when the map form was used.
    pub model: String,
    /// The map form of `defaults.model`: a starting model per agent. Every
    /// agent has its own catalog, so one scalar cannot speak for all four.
    pub agent_models: Vec<(String, String)>,
    pub project_dir: String,
    pub user: UserInfo,
}

impl Defaults {
    /// The configured starting model for `agent`, from the map form only.
    /// The scalar form is resolved against the model catalogs by the caller.
    pub fn agent_model(&self, agent: &str) -> Option<&str> {
        self.agent_models
            .iter()
            .find(|(name, _)| name == agent)
            .map(|(_, model)| model.as_str())
    }
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            model: "opus".into(),
            agent_models: Vec::new(),
            project_dir: "~/code".into(),
            user: UserInfo::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRuntime {
    pub bin: String,
    pub args: Vec<String>,
}

impl AgentRuntime {
    fn named(bin: &str) -> Self {
        Self {
            bin: bin.into(),
            args: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agents {
    pub default: String,
    pub cancel_double_press_ms: u32,
    pub claude: AgentRuntime,
    pub codex: AgentRuntime,
    pub opencode: AgentRuntime,
    pub pi: AgentRuntime,
}

/// Every agent's name, in picker order. The one place the set is spelled out.
pub const AGENT_NAMES: [&str; 4] = ["claude", "codex", "opencode", "pi"];

impl Agents {
    /// The runtime for an agent by name, or `None` for anything that isn't one.
    pub fn runtime(&self, name: &str) -> Option<&AgentRuntime> {
        Some(match name {
            "claude" => &self.claude,
            "codex" => &self.codex,
            "opencode" => &self.opencode,
            "pi" => &self.pi,
            _ => return None,
        })
    }
}

impl Default for Agents {
    fn default() -> Self {
        Self {
            default: "claude".into(),
            cancel_double_press_ms: 200,
            claude: AgentRuntime::named("claude"),
            codex: AgentRuntime::named("codex"),
            opencode: AgentRuntime::named("opencode"),
            pi: AgentRuntime::named("pi"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Config {
    pub defaults: Defaults,
    pub terminal: Terminal,
    pub agents: Agents,
    pub global: Vec<Binding>,
    pub dashboard: Vec<Binding>,
    pub new_session: Vec<Binding>,
    pub session: Vec<Binding>,
}

impl Config {
    /// The first action bound to this key in `scope`, falling back to `global`,
    /// then to the built-in essentials for that scope.
    pub fn lookup(&self, scope: Scope, key: &Key) -> Option<Action> {
        if let Some(a) = keymap::match_in(self.scope_bindings(scope), key) {
            return Some(a);
        }
        if scope != Scope::Global {
            if let Some(a) = keymap::match_in(&self.global, key) {
                return Some(a);
            }
        }
        keymap::match_in_static(keymap::fallback_bindings(scope), key)
    }

    pub fn scope_bindings(&self, scope: Scope) -> &[Binding] {
        match scope {
            Scope::Global => &self.global,
            Scope::Dashboard => &self.dashboard,
            Scope::NewSession => &self.new_session,
            Scope::Session => &self.session,
        }
    }

    /// Display text of the first binding for `action` in `scope`, else in
    /// `global`. Used for contextual key hints.
    pub fn first_display_scoped(&self, scope: Scope, action: Action) -> Option<&str> {
        keymap::first_display(self.scope_bindings(scope), action)
            .or_else(|| keymap::first_display(&self.global, action))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config: YAML parse failure: {0}")]
    ParseFailure(String),
    #[error("config: invalid key binding")]
    InvalidKeyBinding,
    #[error("config: duplicate binding for {0} and {1}")]
    DuplicateBinding(&'static str, &'static str),
    #[error("config: $HOME is not set")]
    HomeUnavailable,
    #[error("config: {0}")]
    Io(#[from] std::io::Error),
}

impl From<keymap::KeyParseError> for ConfigError {
    fn from(_: keymap::KeyParseError) -> Self {
        ConfigError::InvalidKeyBinding
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedPath {
    pub full: PathBuf,
    pub dir: PathBuf,
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

pub fn resolve_config_path() -> Result<ResolvedPath, ConfigError> {
    let home = home_dir().ok_or(ConfigError::HomeUnavailable)?;
    let dir = home.join(".atelier");
    let full = dir.join("config.yaml");
    Ok(ResolvedPath { full, dir })
}

/// Resolve, create-on-first-run, read and parse the user config.
pub fn load() -> Result<Config, ConfigError> {
    let paths = resolve_config_path()?;
    load_from(&paths)
}

pub fn load_from(paths: &ResolvedPath) -> Result<Config, ConfigError> {
    if !paths.full.exists() {
        std::fs::create_dir_all(&paths.dir)?;
        std::fs::write(&paths.full, DEFAULT_YAML)?;
    }
    let source = std::fs::read_to_string(&paths.full)?;
    parse(&source)
}

pub fn parse(source: &str) -> Result<Config, ConfigError> {
    let mut cfg = Config::default();

    let docs = Yaml::load_from_str(source)
        .map_err(|e| ConfigError::ParseFailure(e.to_string()))?;
    let Some(root) = docs.first() else {
        return Ok(cfg);
    };
    if root.as_mapping().is_none() {
        return Ok(cfg);
    }

    if let Some(v) = root.as_mapping_get("defaults") {
        apply_defaults(&mut cfg.defaults, v);
    }
    if let Some(v) = root.as_mapping_get("terminal") {
        apply_terminal(&mut cfg.terminal, v);
    }
    if let Some(v) = root.as_mapping_get("agents") {
        apply_agents(&mut cfg.agents, v);
    }

    if let Some(km) = root.as_mapping_get("keymap") {
        if km.as_mapping().is_some() {
            if let Some(v) = km.as_mapping_get("global") {
                cfg.global = parse_scope(v)?;
            }
            if let Some(v) = km.as_mapping_get("dashboard") {
                cfg.dashboard = parse_scope(v)?;
            }
            if let Some(v) = km.as_mapping_get("new_session") {
                cfg.new_session = parse_scope(v)?;
            }
            if let Some(v) = km.as_mapping_get("session") {
                cfg.session = parse_scope(v)?;
            }
        }
    }

    check_dupes(&cfg.global)?;
    check_dupes(&cfg.dashboard)?;
    check_dupes(&cfg.new_session)?;
    check_dupes(&cfg.session)?;

    Ok(cfg)
}

/// The raw text of a scalar node, whatever type YAML resolved it to.
///
/// The Zig loader used `asScalar()`, which handed back the source text for
/// every scalar, so `min_cols: 120` and `bin: claude` were both strings.
fn scalar_text<'a>(y: &'a Yaml<'a>) -> Option<Cow<'a, str>> {
    match y {
        Yaml::Value(Scalar::String(s)) => Some(Cow::Borrowed(s.as_ref())),
        Yaml::Value(Scalar::Integer(i)) => Some(Cow::Owned(i.to_string())),
        Yaml::Value(Scalar::FloatingPoint(f)) => Some(Cow::Owned(f.to_string())),
        Yaml::Value(Scalar::Boolean(b)) => Some(Cow::Owned(b.to_string())),
        Yaml::Representation(raw, ..) => Some(Cow::Borrowed(raw.as_ref())),
        _ => None,
    }
}

fn get_str<'a>(map: &'a Yaml<'a>, key: &str) -> Option<Cow<'a, str>> {
    map.as_mapping_get(key).and_then(scalar_text)
}

fn apply_defaults(d: &mut Defaults, v: &Yaml<'_>) {
    if v.as_mapping().is_none() {
        return;
    }
    // `model` is either a scalar — the model for whichever agent's catalog
    // lists it — or a map of one starting model per agent.
    if let Some(node) = v.as_mapping_get("model") {
        if let Some(s) = scalar_text(node) {
            d.model = s.into_owned();
            d.agent_models.clear();
        } else if node.as_mapping().is_some() {
            d.model.clear();
            d.agent_models = AGENT_NAMES
                .iter()
                .filter_map(|name| {
                    let model = get_str(node, name)?;
                    Some((name.to_string(), model.into_owned()))
                })
                .collect();
        }
    }
    if let Some(s) = get_str(v, "project_dir") {
        d.project_dir = s.into_owned();
    }
    if let Some(user) = v.as_mapping_get("user") {
        if user.as_mapping().is_none() {
            return;
        }
        if let Some(s) = get_str(user, "display_name") {
            d.user.display_name = s.into_owned();
        }
        if let Some(s) = get_str(user, "initials") {
            d.user.initials = s.into_owned();
        }
    }
}

fn apply_terminal(t: &mut Terminal, v: &Yaml<'_>) {
    if v.as_mapping().is_none() {
        return;
    }
    if let Some(s) = get_str(v, "min_cols") {
        t.min_cols = s.parse().unwrap_or(t.min_cols);
    }
    if let Some(s) = get_str(v, "min_rows") {
        t.min_rows = s.parse().unwrap_or(t.min_rows);
    }
    if let Some(s) = get_str(v, "fps") {
        t.fps = s.parse().unwrap_or(t.fps);
    }
}

fn apply_agents(agents: &mut Agents, v: &Yaml<'_>) {
    if v.as_mapping().is_none() {
        return;
    }
    if let Some(s) = get_str(v, "default") {
        agents.default = s.into_owned();
    }
    if let Some(s) = get_str(v, "cancel_double_press_ms") {
        agents.cancel_double_press_ms = s.parse().unwrap_or(agents.cancel_double_press_ms);
    }
    if let Some(node) = v.as_mapping_get("claude") {
        apply_agent_runtime(&mut agents.claude, node);
    }
    if let Some(node) = v.as_mapping_get("codex") {
        apply_agent_runtime(&mut agents.codex, node);
    }
    if let Some(node) = v.as_mapping_get("opencode") {
        apply_agent_runtime(&mut agents.opencode, node);
    }
    if let Some(node) = v.as_mapping_get("pi") {
        apply_agent_runtime(&mut agents.pi, node);
    }
}

fn apply_agent_runtime(runtime: &mut AgentRuntime, v: &Yaml<'_>) {
    // A runtime is either a bare bin name or a `{bin, args}` map.
    if let Some(s) = scalar_text(v) {
        runtime.bin = expand_home(&s);
        return;
    }
    if v.as_mapping().is_none() {
        return;
    }
    if let Some(s) = get_str(v, "bin") {
        runtime.bin = expand_home(&s);
    }
    if let Some(args) = v.as_mapping_get("args") {
        if let Some(list) = parse_string_list(args) {
            runtime.args = list;
        }
    }
}

fn parse_string_list(v: &Yaml<'_>) -> Option<Vec<String>> {
    if let Some(s) = scalar_text(v) {
        return Some(vec![s.into_owned()]);
    }
    let seq = v.as_sequence()?;
    let mut out = Vec::with_capacity(seq.len());
    for item in seq {
        out.push(scalar_text(item)?.into_owned());
    }
    Some(out)
}

fn expand_home(s: &str) -> String {
    if s != "~" && !s.starts_with("~/") {
        return s.to_string();
    }
    let Some(home) = home_dir() else {
        return s.to_string();
    };
    if s == "~" {
        return home.to_string_lossy().into_owned();
    }
    home.join(&s[2..]).to_string_lossy().into_owned()
}

fn parse_scope(v: &Yaml<'_>) -> Result<Vec<Binding>, ConfigError> {
    let Some(map) = v.as_mapping() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (key, value) in map.iter() {
        let Some(name) = scalar_text(key) else {
            continue;
        };
        let Some(action) = Action::from_tag(&name) else {
            tracing::warn!("config: unknown action '{name}' (ignored)");
            continue;
        };
        if let Some(s) = scalar_text(value) {
            push_binding(&mut out, action, &s)?;
        } else if let Some(list) = value.as_sequence() {
            for item in list {
                if let Some(s) = scalar_text(item) {
                    push_binding(&mut out, action, &s)?;
                }
            }
        } else {
            return Err(ConfigError::InvalidKeyBinding);
        }
    }
    Ok(out)
}

fn push_binding(out: &mut Vec<Binding>, action: Action, text: &str) -> Result<(), ConfigError> {
    let parsed = keymap::parse_key(text)?;
    out.push(Binding {
        code: parsed.code,
        mods: parsed.mods,
        action,
        display: text.to_string(),
    });
    Ok(())
}

fn check_dupes(bindings: &[Binding]) -> Result<(), ConfigError> {
    for (i, a) in bindings.iter().enumerate() {
        for b in &bindings[i + 1..] {
            if a.code == b.code && a.mods == b.mods {
                tracing::warn!(
                    "config: duplicate binding '{}' for actions {} and {}",
                    a.display,
                    a.action.as_tag(),
                    b.action.as_tag()
                );
                return Err(ConfigError::DuplicateBinding(
                    a.action.as_tag(),
                    b.action.as_tag(),
                ));
            }
        }
    }
    Ok(())
}

/// Does `path` look like it points inside a real home directory? Used by the
/// `config path` subcommand only.
pub fn display_path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::{Code, Mods};

    fn key(c: char) -> Key {
        Key::ch(c)
    }

    fn special(code: Code) -> Key {
        Key::new(code, Mods::NONE)
    }

    #[test]
    fn parses_agent_defaults_and_runtime_overrides() {
        let src = r#"
agents:
  default: pi
  cancel_double_press_ms: 350
  codex:
    bin: codex-nightly
    args: ["exec", "--skip-git-repo-check"]
  opencode: oc
"#;
        let cfg = parse(src).unwrap();
        assert_eq!(cfg.agents.default, "pi");
        assert_eq!(cfg.agents.cancel_double_press_ms, 350);
        assert_eq!(cfg.agents.codex.bin, "codex-nightly");
        assert_eq!(cfg.agents.codex.args.len(), 2);
        assert_eq!(cfg.agents.codex.args[1], "--skip-git-repo-check");
        assert_eq!(cfg.agents.opencode.bin, "oc");
    }

    #[test]
    fn parses_minimal_keymap() {
        let src = r#"
keymap:
  global:
    quit: "q"
    new_session: "ctrl+n"
  session:
    toggle_inspector: "I"
"#;
        let cfg = parse(src).unwrap();
        assert_eq!(cfg.global.len(), 2);
        assert_eq!(cfg.session.len(), 1);
    }

    #[test]
    fn parses_multi_binding_list() {
        let src = r#"
keymap:
  global:
    quit: ["ctrl+c", "q"]
"#;
        let cfg = parse(src).unwrap();
        assert_eq!(cfg.global.len(), 2);
    }

    #[test]
    fn rejects_duplicate_binding_in_scope() {
        let src = r#"
keymap:
  global:
    quit: "q"
    help: "q"
"#;
        assert!(matches!(
            parse(src),
            Err(ConfigError::DuplicateBinding(..))
        ));
    }

    #[test]
    fn lookup_prefers_scope_over_global() {
        let src = r#"
keymap:
  global:
    help: "?"
  session:
    focus_prompt: "p"
"#;
        let cfg = parse(src).unwrap();
        assert_eq!(cfg.lookup(Scope::Session, &key('p')), Some(Action::FocusPrompt));
        assert_eq!(cfg.lookup(Scope::Dashboard, &key('?')), Some(Action::Help));
    }

    #[test]
    fn dashboard_supports_vi_and_arrow_navigation() {
        let src = r#"
keymap:
  dashboard:
    next_item: ["j", "down"]
    prev_item: ["k", "up"]
"#;
        let cfg = parse(src).unwrap();
        assert_eq!(cfg.dashboard.len(), 4);
        assert_eq!(cfg.lookup(Scope::Dashboard, &key('j')), Some(Action::NextItem));
        assert_eq!(
            cfg.lookup(Scope::Dashboard, &special(Code::Down)),
            Some(Action::NextItem)
        );
        assert_eq!(cfg.lookup(Scope::Dashboard, &key('k')), Some(Action::PrevItem));
        assert_eq!(
            cfg.lookup(Scope::Dashboard, &special(Code::Up)),
            Some(Action::PrevItem)
        );
    }

    #[test]
    fn dashboard_falls_back_to_built_in_essentials() {
        let cfg = parse("keymap:\n  global:\n    quit: \"q\"\n").unwrap();
        let d = Scope::Dashboard;
        assert_eq!(cfg.lookup(d, &key('j')), Some(Action::NextItem));
        assert_eq!(cfg.lookup(d, &special(Code::Down)), Some(Action::NextItem));
        assert_eq!(cfg.lookup(d, &key('k')), Some(Action::PrevItem));
        assert_eq!(cfg.lookup(d, &special(Code::Up)), Some(Action::PrevItem));
        assert_eq!(cfg.lookup(d, &special(Code::Enter)), Some(Action::OpenItem));
        assert_eq!(cfg.lookup(d, &key('n')), Some(Action::NewSession));
        assert_eq!(cfg.lookup(d, &key('/')), Some(Action::CommandPalette));
        assert_eq!(cfg.lookup(d, &key('?')), Some(Action::Help));
    }

    #[test]
    fn session_falls_back_to_vi_and_scroll_bindings() {
        let cfg = parse("keymap:\n  global:\n    quit: \"q\"\n").unwrap();
        let s = Scope::Session;
        assert_eq!(cfg.lookup(s, &key('i')), Some(Action::EnterInsert));
        assert_eq!(cfg.lookup(s, &key('/')), Some(Action::SearchSessions));
        assert_eq!(cfg.lookup(s, &key('a')), Some(Action::CreateSubSession));
        assert_eq!(cfg.lookup(s, &key('d')), Some(Action::DeleteSession));
        assert_eq!(cfg.lookup(s, &key('c')), Some(Action::ClearSession));
        assert_eq!(cfg.lookup(s, &key('j')), Some(Action::NextSession));
        assert_eq!(cfg.lookup(s, &special(Code::Down)), Some(Action::NextSession));
        assert_eq!(
            cfg.lookup(s, &Key::new(Code::Char('d'), Mods::ctrl())),
            Some(Action::ScrollDown)
        );
        assert_eq!(cfg.lookup(s, &key('k')), Some(Action::PrevSession));
        assert_eq!(cfg.lookup(s, &special(Code::Up)), Some(Action::PrevSession));
        assert_eq!(
            cfg.lookup(s, &Key::new(Code::Char('u'), Mods::ctrl())),
            Some(Action::ScrollUp)
        );
        assert_eq!(cfg.lookup(s, &special(Code::Enter)), Some(Action::OpenItem));
    }

    #[test]
    fn user_bindings_override_built_in_essentials() {
        let cfg = parse("keymap:\n  dashboard:\n    open_item: \"n\"\n").unwrap();
        assert_eq!(cfg.lookup(Scope::Dashboard, &key('n')), Some(Action::OpenItem));
    }

    #[test]
    fn shipped_default_config_parses_with_expected_counts() {
        // Pins the `atelier config check` output against a pristine HOME:
        // "6 global, 8 dashboard, 6 new_session, 21 session bindings".
        // (A customized ~/.atelier/config.yaml naturally reports other counts.)
        let cfg = parse(DEFAULT_YAML).unwrap();
        assert_eq!(cfg.global.len(), 6);
        assert_eq!(cfg.dashboard.len(), 8);
        assert_eq!(cfg.new_session.len(), 6);
        assert_eq!(cfg.session.len(), 21);
    }

    #[test]
    fn parses_a_customized_config_with_single_key_lists() {
        // Shape of a real user config: scalar bindings where the shipped
        // default uses lists, and a trimmed session scope.
        let src = r#"
keymap:
  global:
    quit: ["ctrl+c", "q"]
    new_session: "ctrl+n"
    command_palette: "ctrl+k"
    open_settings: "ctrl+,"
    help: "?"
  dashboard:
    next_item: "j"
    prev_item: "k"
    open_item: "enter"
    new_session: "n"
    command_palette: "/"
    open_settings: "s"
  session:
    toggle_inspector: "i"
    focus_prompt: "p"
    scroll_down: "j"
    scroll_up: "k"
"#;
        let cfg = parse(src).unwrap();
        assert_eq!(cfg.global.len(), 6);
        assert_eq!(cfg.dashboard.len(), 6);
        assert_eq!(cfg.session.len(), 4);
        // A user rebinding `i` to toggle_inspector shadows the built-in
        // enter_insert fallback.
        assert_eq!(
            cfg.lookup(Scope::Session, &key('i')),
            Some(Action::ToggleInspector)
        );
        // Configs written before `toggle_sidebar` existed still get ctrl+h from
        // the built-in fallbacks — the upgrade path for existing users.
        assert_eq!(
            cfg.lookup(Scope::Session, &Key::new(Code::Char('h'), Mods::ctrl())),
            Some(Action::ToggleSidebar)
        );
    }

    #[test]
    fn defaults_model_takes_a_scalar_or_a_map_per_agent() {
        let scalar = parse("defaults:\n  model: sonnet\n").unwrap();
        assert_eq!(scalar.defaults.model, "sonnet");
        assert!(scalar.defaults.agent_models.is_empty());
        assert_eq!(scalar.defaults.agent_model("claude"), None);

        // Each agent has its own catalog, so the map form gives each a model.
        let mapped = parse(
            "defaults:\n  model:\n    claude: fable\n    codex: gpt-5.6-terra\n    nope: x\n",
        )
        .unwrap();
        assert_eq!(mapped.defaults.agent_model("claude"), Some("fable"));
        assert_eq!(mapped.defaults.agent_model("codex"), Some("gpt-5.6-terra"));
        assert_eq!(mapped.defaults.agent_model("pi"), None);
        // Unknown keys are not agents and are dropped.
        assert_eq!(mapped.defaults.agent_model("nope"), None);
        // The map replaces the built-in scalar rather than stacking on it.
        assert_eq!(mapped.defaults.model, "");
    }

    #[test]
    fn agent_runtimes_resolve_by_name() {
        let cfg = parse(DEFAULT_YAML).unwrap();
        for name in AGENT_NAMES {
            assert_eq!(cfg.agents.runtime(name).map(|r| r.bin.as_str()), Some(name));
        }
        assert!(cfg.agents.runtime("mock").is_none());
    }

    #[test]
    fn shipped_defaults_carry_expected_values() {
        let cfg = parse(DEFAULT_YAML).unwrap();
        assert_eq!(cfg.defaults.model, "opus");
        assert_eq!(cfg.defaults.project_dir, "~/code");
        assert_eq!(cfg.terminal.min_cols, 120);
        assert_eq!(cfg.terminal.min_rows, 40);
        assert_eq!(cfg.terminal.fps, 30);
        assert_eq!(cfg.agents.default, "claude");
        assert_eq!(cfg.agents.cancel_double_press_ms, 200);
        assert_eq!(cfg.agents.claude.bin, "claude");
        assert!(cfg.agents.claude.args.is_empty());
    }

    #[test]
    fn unknown_actions_are_skipped_not_fatal() {
        let cfg = parse("keymap:\n  global:\n    frobnicate: \"z\"\n    quit: \"q\"\n").unwrap();
        assert_eq!(cfg.global.len(), 1);
        assert_eq!(cfg.global[0].action, Action::Quit);
    }

    #[test]
    fn empty_and_non_map_documents_yield_defaults() {
        assert_eq!(parse("").unwrap().terminal, Terminal::default());
        assert_eq!(parse("- a\n- b\n").unwrap().agents, Agents::default());
    }
}
