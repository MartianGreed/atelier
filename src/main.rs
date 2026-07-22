mod agents;
mod app;
mod clock;
mod event;
mod config;
mod key;
mod project_paths;
mod state;
mod theme;
mod ui;

use std::process::ExitCode;

use crate::state::StateProvider;

const VERSION: &str = "atelier 0.1.0";

const HELP: &str = "\
atelier — a studio for coding agents

USAGE
  atelier                       Launch the TUI (dashboard).
  atelier <command> [args…]     Run a non-interactive command.
  atelier --help | -h           Show this help.
  atelier --version | -V        Print the version.

COMMANDS
  config path                   Print the resolved config path
                                (~/.atelier/config.yaml).
  config check                  Validate the YAML config and report
                                how many keybindings parsed per scope.
  state check                   Inspect ~/.atelier, clean known demo
                                data, and report project / session counts.
  agents [names…]               Probe installed coding-agent CLIs
                                (default: claude, codex, opencode, pi).

FILES
  ~/.atelier/config.yaml        User config (keymap, terminal, defaults).
  ~/.atelier/projects.json      Optional legacy metadata (ignored for UI).
  ~/.atelier/sessions/*.json    One file per session, log appended live.

KEYS IN THE TUI
  Ctrl+N         new session        Ctrl+K     command palette (todo)
  Enter          open first session Esc        back to dashboard
  i              toggle inspector   Shift+Tab  build/plan mode
  /plan <task>   app-level plan     /clear     clear current session
  Enter          send prompt/launch Ctrl+J     newline in prompt
  j / k          scroll timeline    Tab        next form field
  q | Ctrl+C     quit
  All keys are rebindable in ~/.atelier/config.yaml.
";

const CONFIG_HELP: &str = "\
atelier config — inspect and validate the user config

USAGE
  atelier config path    Print the resolved config file path
                         (~/.atelier/config.yaml).
  atelier config check   Load + validate the config; report the
                         number of keybindings per scope.
";

const STATE_HELP: &str = "\
atelier state — inspect the on-disk state

USAGE
  atelier state check    Inspect ~/.atelier, remove known demo
                         seed data if present, and report the
                         counts found on disk.
";

const AGENTS_HELP: &str = "\
atelier agents — probe installed coding-agent CLIs via `--version`

USAGE
  atelier agents                 Probe the default set
                                 (claude, codex, opencode, pi).
  atelier agents <name>…         Probe specific binaries by name.
";

const DEFAULT_AGENT_BINS: &[&str] = &["claude", "codex", "opencode", "pi"];

fn is_help(arg: &str) -> bool {
    arg == "--help" || arg == "-h" || arg == "help"
}

fn is_version(arg: &str) -> bool {
    arg == "--version" || arg == "-V"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if let Some(cmd) = args.first() {
        if is_help(cmd) {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        if is_version(cmd) {
            println!("{VERSION}");
            return ExitCode::SUCCESS;
        }
        let rest = &args[1..];
        return match cmd.as_str() {
            "config" => run_config(rest),
            "state" => run_state(rest),
            "agents" => run_agents(rest),
            other => {
                print!("atelier: unknown command '{other}'\n\n");
                print!("{HELP}");
                ExitCode::from(2)
            }
        };
    }

    run_tui()
}

fn run_config(args: &[String]) -> ExitCode {
    let Some(sub) = args.first() else {
        print!("{CONFIG_HELP}");
        return ExitCode::SUCCESS;
    };
    if is_help(sub) {
        print!("{CONFIG_HELP}");
        return ExitCode::SUCCESS;
    }
    match sub.as_str() {
        "path" => match config::resolve_config_path() {
            Ok(p) => {
                println!("{}", p.full.display());
                ExitCode::SUCCESS
            }
            Err(e) => {
                println!("{e}");
                ExitCode::FAILURE
            }
        },
        "check" => match config::load() {
            Ok(cfg) => {
                println!(
                    "ok: {} global, {} dashboard, {} new_session, {} session bindings",
                    cfg.global.len(),
                    cfg.dashboard.len(),
                    cfg.new_session.len(),
                    cfg.session.len()
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                println!("invalid: {e}");
                ExitCode::FAILURE
            }
        },
        other => {
            println!("unknown subcommand: {other}");
            ExitCode::SUCCESS
        }
    }
}

fn run_state(args: &[String]) -> ExitCode {
    let Some(sub) = args.first() else {
        print!("{STATE_HELP}");
        return ExitCode::SUCCESS;
    };
    if is_help(sub) {
        print!("{STATE_HELP}");
        return ExitCode::SUCCESS;
    }
    if sub != "check" {
        println!("atelier: unknown state subcommand '{sub}'. Try `atelier state --help`.");
        return ExitCode::from(2);
    }

    let paths = match config::resolve_config_path() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("atelier: {e}");
            return ExitCode::FAILURE;
        }
    };
    let store = match state::JsonStore::open(&paths.dir) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("atelier: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = store.cleanup_seed_data() {
        eprintln!("atelier: {e}");
        return ExitCode::FAILURE;
    }
    let projects = store.list_projects().unwrap_or_default();
    let sessions = store.list_sessions(None).unwrap_or_default();
    println!("ok: {} projects, {} sessions", projects.len(), sessions.len());
    ExitCode::SUCCESS
}

fn run_agents(args: &[String]) -> ExitCode {
    if args.first().is_some_and(|a| is_help(a)) {
        print!("{AGENTS_HELP}");
        return ExitCode::SUCCESS;
    }
    let reg = agents::registry::Registry::new();
    let bins: Vec<&str> = if args.is_empty() {
        DEFAULT_AGENT_BINS.to_vec()
    } else {
        args.iter().map(String::as_str).collect()
    };

    for bin in bins {
        let availability = reg.probe(bin).unwrap_or(agents::registry::Availability {
            installed: false,
            version: String::new(),
            checked_at_ms: 0,
        });
        let marker = if availability.installed { "✓" } else { "✗" };
        if availability.installed {
            println!("{marker}  {bin:<10}  {}", availability.version);
        } else {
            println!("{marker}  {bin:<10}  not found");
        }
    }
    ExitCode::SUCCESS
}

fn run_tui() -> ExitCode {
    let cfg = match config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("atelier: failed to load config: {e}");
            return ExitCode::FAILURE;
        }
    };
    let paths = match config::resolve_config_path() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("atelier: {e}");
            return ExitCode::FAILURE;
        }
    };
    let store = match state::JsonStore::open(&paths.dir) {
        Ok(s) => std::sync::Arc::new(s),
        Err(e) => {
            eprintln!("atelier: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = store.cleanup_seed_data() {
        eprintln!("atelier: {e}");
    }

    match app::run(cfg, store) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("atelier: {e}");
            ExitCode::FAILURE
        }
    }
}
