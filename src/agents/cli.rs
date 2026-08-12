//! The subprocess adapter that drives `claude` / `codex` / `opencode` / `pi`.
//!
//! One detached worker thread per turn: spawn the CLI, frame its stdout into
//! lines, parse each line into a log entry, and write a terminal status when
//! the process exits.
//!
//! Differences from the Zig adapter, all deliberate (see the migration plan):
//! * **stderr is captured**, not discarded — an auth failure used to surface
//!   only as `"claude exited with code 1"` with no explanation.
//! * **the child gets its own process group** and cancellation signals the
//!   group, then escalates to `SIGKILL`. Signalling just the direct pid left
//!   Node-based agent CLIs with orphaned children.
//! * a failed argv build emits an error line instead of hanging silently.
//! * the Node bin directory search is sorted, so the version picked is stable.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::parse::{parse_stream_json_with_facts, StructuredMode, TurnFact};
use super::{append_agent_line, append_turn_failure, Backend};
use crate::state::{LogKind, StateProvider, INLINE_STREAM_META};
use crate::ui::session::ModelOption;
use crate::ui::text::{trim_ascii_ws, trim_ascii_ws_end};

/// How long a cancelled child gets to exit on SIGTERM before SIGKILL.
const KILL_GRACE: Duration = Duration::from_millis(500);
/// Bytes of stderr kept for the error line.
const STDERR_TAIL_LIMIT: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Claude,
    Codex,
    Opencode,
    Pi,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Claude => "claude",
            Kind::Codex => "codex",
            Kind::Opencode => "opencode",
            Kind::Pi => "pi",
        }
    }

    pub fn from_name(name: &str) -> Option<Kind> {
        Some(match name {
            "claude" => Kind::Claude,
            "codex" => Kind::Codex,
            "opencode" => Kind::Opencode,
            "pi" => Kind::Pi,
            _ => return None,
        })
    }

    pub fn default_bin(self) -> &'static str {
        self.as_str()
    }

    /// Environment variables cleared before the CLI runs, so it authenticates
    /// the way it would when the user runs it themselves.
    ///
    /// `claude` prefers `ANTHROPIC_API_KEY` over the claude.ai login whenever
    /// it is set, which is rarely what someone launching a session wants: the
    /// key is usually left over from something else in the shell that launched
    /// atelier, and its account may have no credit — the turn then dies with a
    /// 400 the user never asked for. Anyone who does want key billing can put
    /// the variable back with an empty `unset_env` in the config.
    pub fn default_unset_env(self) -> &'static [&'static str] {
        match self {
            Kind::Claude => &["ANTHROPIC_API_KEY"],
            _ => &[],
        }
    }

    /// Do partial-line chunks from this backend stream inline (concatenated
    /// with no separator) rather than as discrete lines?
    fn inline_chunks(self) -> bool {
        matches!(self, Kind::Opencode | Kind::Pi)
    }
}

struct ActiveProcess {
    pid: i32,
    cancelled: bool,
}

/// Session id → the child currently serving it.
#[derive(Clone, Default)]
struct ActiveTable(Arc<Mutex<HashMap<String, ActiveProcess>>>);

impl ActiveTable {
    fn register(&self, session_id: &str, pid: i32) {
        self.0.lock().unwrap().insert(
            session_id.to_string(),
            ActiveProcess {
                pid,
                cancelled: false,
            },
        );
    }

    /// Remove the tracking entry, reporting whether the turn was cancelled.
    fn unregister(&self, session_id: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .remove(session_id)
            .map(|a| a.cancelled)
            .unwrap_or(false)
    }

    fn is_cancelled(&self, session_id: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .get(session_id)
            .map(|a| a.cancelled)
            .unwrap_or(false)
    }

    /// Mark the session cancelled and return its pid, if one is running.
    fn mark_cancelled(&self, session_id: &str) -> Option<i32> {
        let mut active = self.0.lock().unwrap();
        let entry = active.get_mut(session_id)?;
        entry.cancelled = true;
        Some(entry.pid)
    }
}

pub struct Adapter {
    kind: Kind,
    bin: String,
    extra_args: Vec<String>,
    unset_env: Vec<String>,
    active: ActiveTable,
}

impl Adapter {
    pub fn new(kind: Kind, bin: impl Into<String>, extra_args: Vec<String>) -> Self {
        Self {
            kind,
            bin: bin.into(),
            extra_args,
            unset_env: kind
                .default_unset_env()
                .iter()
                .map(|s| s.to_string())
                .collect(),
            active: ActiveTable::default(),
        }
    }

    /// Replace the built-in [`Kind::default_unset_env`] policy, including with
    /// an empty list to keep the whole environment.
    pub fn with_unset_env(mut self, unset_env: Vec<String>) -> Self {
        self.unset_env = unset_env;
        self
    }
}

impl Backend for Adapter {
    fn name(&self) -> &str {
        self.kind.as_str()
    }

    fn cancel_session(&self, session_id: &str) -> bool {
        let Some(pid) = self.active.mark_cancelled(session_id) else {
            return false;
        };
        terminate_process_group(pid);
        true
    }

    fn run_turn(
        &self,
        sp: Arc<dyn StateProvider>,
        session_id: &str,
        prompt: &str,
        cwd: Option<&Path>,
    ) -> Result<()> {
        // One read for both: the turn's model and the id that continues the
        // backend's conversation, learned from an earlier turn's stream.
        let stored = sp.get_session(session_id).ok().flatten();
        let (model, resume) = stored
            .map(|s| (s.model, s.backend_session_id))
            .unwrap_or_default();
        let ctx = TurnCtx {
            kind: self.kind,
            bin: self.bin.clone(),
            extra_args: self.extra_args.clone(),
            unset_env: self.unset_env.clone(),
            session_id: session_id.to_string(),
            prompt: prompt.to_string(),
            model,
            resume,
            cwd: cwd.map(Path::to_path_buf),
            sp,
        };
        let tracker = self.active.clone();
        std::thread::Builder::new()
            .name(format!("atelier-{}-turn", self.kind.as_str()))
            .spawn(move || worker_main(ctx, tracker))
            .context("spawning agent worker thread")?;
        Ok(())
    }
}

struct TurnCtx {
    kind: Kind,
    bin: String,
    extra_args: Vec<String>,
    unset_env: Vec<String>,
    session_id: String,
    prompt: String,
    model: String,
    resume: String,
    cwd: Option<PathBuf>,
    sp: Arc<dyn StateProvider>,
}

fn worker_main(ctx: TurnCtx, tracker: ActiveTable) {
    let sp = ctx.sp.as_ref();
    let sid = ctx.session_id.as_str();

    let argv = build_argv(
        ctx.kind,
        &ctx.bin,
        &ctx.extra_args,
        &ctx.model,
        Some(ctx.resume.as_str()),
        &ctx.prompt,
    );
    let argv = maybe_wrap_with_node_path(ctx.kind, argv);

    let mut child = match spawn_child(&argv, ctx.cwd.as_deref(), &ctx.unset_env) {
        Ok(c) => c,
        Err(e) => {
            append_turn_failure(
                sp,
                sid,
                &format!("(failed to spawn {})", ctx.kind.as_str()),
                &e.to_string(),
            );
            return;
        }
    };

    let pid = child.id() as i32;
    tracker.register(sid, pid);

    // Drain stderr concurrently: a full pipe would otherwise block the child,
    // and its contents are the only explanation of a non-zero exit.
    let stderr_handle = child.stderr.take().map(|mut err| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            buf
        })
    });

    let Some(stdout) = child.stdout.take() else {
        append_turn_failure(sp, sid, "(no stdout from child)", "");
        let _ = child.wait();
        tracker.unregister(sid);
        return;
    };

    let mode = structured_mode_for(ctx.kind, &ctx.extra_args);
    if let Err(e) = stream_stdout(stdout, sp, sid, ctx.kind, mode) {
        if !tracker.is_cancelled(sid) {
            append_agent_line(
                sp,
                sid,
                LogKind::Agent,
                "(stdout read failed)",
                &e.to_string(),
            );
        }
    }

    let status = child.wait();
    let cancelled = tracker.unregister(sid);
    let stderr_tail = stderr_handle
        .and_then(|h| h.join().ok())
        .map(|b| tail_text(&b))
        .unwrap_or_default();

    if cancelled {
        append_agent_line(sp, sid, LogKind::Complete, "Turn canceled.", "canceled");
        return;
    }

    match status {
        Err(e) => append_turn_failure(sp, sid, "(wait failed)", &e.to_string()),
        Ok(status) => {
            if status.success() {
                append_agent_line(
                    sp,
                    sid,
                    LogKind::Complete,
                    "Turn complete.",
                    "task complete",
                );
            } else if let Some(code) = status.code() {
                let mut text = format!("{} exited with code {code}", ctx.kind.as_str());
                if !stderr_tail.is_empty() {
                    text.push('\n');
                    text.push_str(&stderr_tail);
                }
                append_turn_failure(sp, sid, &text, "error");
            } else {
                // Meta is "error" (not the backend name the Zig build used) so
                // the entry styles as the failure it is.
                append_turn_failure(sp, sid, "backend terminated abnormally", "error");
            }
        }
    }
}

fn spawn_child(argv: &[String], cwd: Option<&Path>, unset_env: &[String]) -> Result<Child> {
    let (program, mut cmd) = build_command(argv, cwd, unset_env)?;
    cmd.spawn()
        .with_context(|| format!("spawning {program}"))
}

/// The turn's `Command`, separated from the spawn so its shape — the pipes and
/// the cleared variables — is assertable without running anything.
fn build_command(
    argv: &[String],
    cwd: Option<&Path>,
    unset_env: &[String],
) -> Result<(String, Command)> {
    let (program, args) = argv.split_first().context("empty argv")?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for var in unset_env {
        cmd.env_remove(var);
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group, so cancellation can reach grandchildren.
        cmd.process_group(0);
    }
    Ok((program.clone(), cmd))
}

/// SIGTERM the child's process group, then SIGKILL it if it lingers.
fn terminate_process_group(pid: i32) {
    #[cfg(unix)]
    {
        unsafe {
            // Negative pid targets the whole group.
            libc::kill(-pid, libc::SIGTERM);
        }
        let deadline = Instant::now() + KILL_GRACE;
        while Instant::now() < deadline {
            // ESRCH means the group is gone.
            let alive = unsafe { libc::kill(-pid, 0) } == 0;
            if !alive {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

fn tail_text(bytes: &[u8]) -> String {
    let start = bytes.len().saturating_sub(STDERR_TAIL_LIMIT);
    // Start from a char boundary where possible.
    let slice = &bytes[start..];
    trim_ascii_ws(&String::from_utf8_lossy(slice)).to_string()
}

// ─── resume ───────────────────────────────────────────────────────────────

/// How a backend is told to continue an existing conversation.
///
/// A chain rather than a `match` so the id-bearing backends stay separable
/// from the fallback: `NoResume` is the terminal link, and a backend that
/// never reports an id simply falls through to it and keeps starting cold
/// instead of being silently handed a flag its CLI does not accept.
trait ResumeStrategy: Sync {
    fn claims(&self, kind: Kind) -> bool;

    /// The argv fragment that continues `id`. Empty means the id rides
    /// elsewhere — see `CodexResume`.
    fn resume_args(&self, id: &str) -> Vec<String>;

    /// Flags that already continue a conversation, so atelier must not add
    /// its own on top.
    fn user_override(&self) -> &'static [&'static str];
}

static RESUME_CHAIN: &[&dyn ResumeStrategy] = &[
    &ClaudeResume,
    &CodexResume,
    &OpencodeResume,
    &PiResume,
    &NoResume,
];

fn resume_strategy(kind: Kind) -> &'static dyn ResumeStrategy {
    RESUME_CHAIN
        .iter()
        .copied()
        .find(|s| s.claims(kind))
        .expect("NoResume terminates the chain")
}

struct ClaudeResume;
impl ResumeStrategy for ClaudeResume {
    fn claims(&self, kind: Kind) -> bool {
        kind == Kind::Claude
    }
    fn resume_args(&self, id: &str) -> Vec<String> {
        vec!["--resume".into(), id.into()]
    }
    fn user_override(&self) -> &'static [&'static str] {
        &["--resume", "-r", "--continue", "-c"]
    }
}

/// Codex is the odd one: resuming replaces the `exec` subcommand with
/// `exec resume <ID>`, so the id is contributed by [`Subcommand`] and this
/// strategy adds nothing of its own.
struct CodexResume;
impl ResumeStrategy for CodexResume {
    fn claims(&self, kind: Kind) -> bool {
        kind == Kind::Codex
    }
    fn resume_args(&self, _id: &str) -> Vec<String> {
        Vec::new()
    }
    fn user_override(&self) -> &'static [&'static str] {
        &["resume"]
    }
}

struct OpencodeResume;
impl ResumeStrategy for OpencodeResume {
    fn claims(&self, kind: Kind) -> bool {
        kind == Kind::Opencode
    }
    fn resume_args(&self, id: &str) -> Vec<String> {
        vec!["--session".into(), id.into()]
    }
    fn user_override(&self) -> &'static [&'static str] {
        &["--session", "-s", "--continue", "-c"]
    }
}

struct PiResume;
impl ResumeStrategy for PiResume {
    fn claims(&self, kind: Kind) -> bool {
        kind == Kind::Pi
    }
    fn resume_args(&self, id: &str) -> Vec<String> {
        vec!["--session".into(), id.into()]
    }
    fn user_override(&self) -> &'static [&'static str] {
        &["--session", "--session-id", "--continue", "-c", "-r"]
    }
}

/// Terminal link: a backend with no continuation mechanism starts every turn
/// cold, which is the pre-existing behavior.
struct NoResume;
impl ResumeStrategy for NoResume {
    fn claims(&self, _kind: Kind) -> bool {
        true
    }
    fn resume_args(&self, _id: &str) -> Vec<String> {
        Vec::new()
    }
    fn user_override(&self) -> &'static [&'static str] {
        &[]
    }
}

// ─── argv ─────────────────────────────────────────────────────────────────

/// Everything the argv chain reads.
struct TurnSpec<'a> {
    kind: Kind,
    extra_args: &'a [String],
    model: &'a str,
    /// The backend's id for this conversation, when a previous turn reported
    /// one and the user has not overridden continuation themselves.
    resume: Option<&'a str>,
    prompt: &'a str,
}

impl TurnSpec<'_> {
    fn has_any(&self, needles: &[&str]) -> bool {
        has_any(self.extra_args, needles)
    }
    fn has_flag(&self, flag: &str) -> bool {
        has_flag_name(self.extra_args, flag)
    }
}

/// A contributor to the command line.
///
/// Unlike the parse chain this is a pipeline, not first-claim-wins: every link
/// runs, in order, and each is responsible for its own "the user already
/// supplied this" guard. Order is behavior — `Prompt` must stay last.
trait ArgvLink: Sync {
    fn contribute(&self, spec: &TurnSpec, argv: &mut Vec<String>);
}

static ARGV_CHAIN: &[&dyn ArgvLink] = &[
    &Subcommand,
    &StreamingFormat,
    &Resume,
    &Model,
    &Prompt,
];

/// Exact argv per backend. Every default is added only when the user's own
/// `args` didn't already supply it.
pub fn build_argv(
    kind: Kind,
    bin: &str,
    extra_args: &[String],
    model: &str,
    resume: Option<&str>,
    prompt: &str,
) -> Vec<String> {
    // A user who drives continuation themselves owns it entirely.
    let resume = resume.filter(|id| {
        !id.is_empty() && !has_any(extra_args, resume_strategy(kind).user_override())
    });
    let spec = TurnSpec {
        kind,
        extra_args,
        model,
        resume,
        prompt,
    };

    let mut argv: Vec<String> = Vec::with_capacity(extra_args.len() + 8);
    argv.push(bin.to_string());
    argv.extend(extra_args.iter().cloned());
    for link in ARGV_CHAIN {
        link.contribute(&spec, &mut argv);
    }
    argv
}

struct Subcommand;
impl ArgvLink for Subcommand {
    fn contribute(&self, spec: &TurnSpec, argv: &mut Vec<String>) {
        match spec.kind {
            Kind::Claude => {
                if !spec.has_any(&["--print", "-p"]) {
                    argv.push("--print".into());
                }
            }
            Kind::Codex => {
                if !spec.has_any(&["exec"]) {
                    argv.push("exec".into());
                }
                // The one cross-link coupling in this chain: codex continues a
                // conversation through its subcommand, not a flag, so the id
                // is emitted here and `Resume` contributes nothing. Moving
                // this after `Resume` would not help — `exec resume` must
                // precede the id positionally.
                if let Some(id) = spec.resume {
                    argv.push("resume".into());
                    argv.push(id.to_string());
                }
            }
            Kind::Opencode => {
                if !spec.has_any(&["run"]) {
                    argv.push("run".into());
                }
            }
            Kind::Pi => {}
        }
    }
}

struct StreamingFormat;
impl ArgvLink for StreamingFormat {
    fn contribute(&self, spec: &TurnSpec, argv: &mut Vec<String>) {
        match spec.kind {
            Kind::Claude => {
                if !spec.has_flag("--output-format") {
                    argv.push("--output-format=stream-json".into());
                    // Nested deliberately: only meaningful alongside stream-json.
                    if !spec.has_flag("--include-partial-messages") {
                        argv.push("--include-partial-messages".into());
                    }
                    // claude >= 2.x refuses `--print --output-format=stream-json`
                    // without it: "requires --verbose".
                    if !spec.has_flag("--verbose") {
                        argv.push("--verbose".into());
                    }
                }
            }
            Kind::Codex => {
                if !spec.has_flag("--json") {
                    argv.push("--json".into());
                }
            }
            Kind::Opencode => {
                if !spec.has_flag("--format") {
                    argv.push("--format".into());
                    argv.push("json".into());
                }
            }
            Kind::Pi => {
                if !spec.has_flag("--mode") {
                    argv.push("--mode".into());
                    argv.push("json".into());
                }
                if !spec.has_any(&["--print", "-p"]) {
                    argv.push("-p".into());
                }
            }
        }
    }
}

/// Continue the backend's own conversation instead of starting a new one.
struct Resume;
impl ArgvLink for Resume {
    fn contribute(&self, spec: &TurnSpec, argv: &mut Vec<String>) {
        let Some(id) = spec.resume else { return };
        argv.extend(resume_strategy(spec.kind).resume_args(id));
    }
}

struct Model;
impl ArgvLink for Model {
    fn contribute(&self, spec: &TurnSpec, argv: &mut Vec<String>) {
        // Only when the session stores a real choice: the single-entry
        // backends' placeholder ids ("codex", "opencode", "pi") equal the
        // backend name and mean "the CLI's default".
        let model = spec.model;
        if model.is_empty() || model == spec.kind.as_str() || spec.has_flag("--model") {
            return;
        }
        match spec.kind {
            Kind::Claude => argv.push(format!("--model={}", claude_model_arg(model))),
            // Both spell it `-m`/`--model`, and opencode documents its value as
            // `provider/model` — exactly what `opencode models` prints.
            Kind::Codex | Kind::Opencode => {
                if !spec.has_any(&["-m"]) {
                    argv.push("--model".into());
                    argv.push(model.to_string());
                }
            }
            // pi accepts `--model provider/id`, which is exactly what the
            // picker stores from `pi --list-models`.
            Kind::Pi => {
                argv.push("--model".into());
                argv.push(model.to_string());
            }
        }
    }
}

/// Terminal link: the prompt is always the final positional argument.
struct Prompt;
impl ArgvLink for Prompt {
    fn contribute(&self, spec: &TurnSpec, argv: &mut Vec<String>) {
        argv.push(spec.prompt.to_string());
    }
}

/// The id a backend should both store and send for `model`.
///
/// Sessions used to be created with versioned ids like "opus-4.6" — the shipped
/// config said so — and the argv builder quietly collapsed them onto the tier
/// alias. That left the UI naming a model that no longer exists while the turn
/// ran a different one, so the collapse now applies to the stored id too and
/// the two can't drift.
pub fn canonical_model(kind: Kind, model: &str) -> &str {
    match kind {
        Kind::Claude => claude_model_arg(model),
        // The other backends' ids come from their own catalogs verbatim.
        _ => model,
    }
}

/// Map atelier's stored model ids to what the claude CLI accepts. The tier
/// aliases float to the latest version of each tier, which is what the picker
/// promises; versioned legacy ids ("opus-4.6") collapse onto their alias, and
/// unknown ids pass through untouched so user-customized values still work.
fn claude_model_arg(model: &str) -> &str {
    match model {
        m if m.starts_with("fable") => "fable",
        m if m.starts_with("opus") => "opus",
        m if m.starts_with("sonnet") => "sonnet",
        m if m.starts_with("haiku") => "haiku",
        other => other,
    }
}

// ─── model catalog ────────────────────────────────────────────────────────

/// Where a backend's `/model` rows come from.
///
/// First-claim-wins like [`ResumeStrategy`], and for the same reason: the CLIs
/// that can enumerate their models stay separable from the ones that cannot.
/// `NoCatalog` is the terminal link, so a backend with no listing command falls
/// through to the built-in table instead of being handed a subcommand its CLI
/// would reject.
trait ModelCatalog: Sync {
    fn claims(&self, kind: Kind) -> bool;

    /// The arguments after the bin. Empty means this CLI cannot list its
    /// models, and no subprocess is spawned at all.
    fn list_args(&self) -> &'static [&'static str] {
        &[]
    }

    /// Rows from the listing command's stdout. Never called when `list_args`
    /// is empty. Output we cannot read yields no rows rather than an error:
    /// to the user that is the same state as a backend with no catalog.
    fn parse(&self, _stdout: &str) -> Vec<ModelOption> {
        Vec::new()
    }
}

static CATALOG_CHAIN: &[&dyn ModelCatalog] = &[
    &ClaudeCatalog,
    &CodexCatalog,
    &OpencodeCatalog,
    &PiCatalog,
    &NoCatalog,
];

fn model_catalog(kind: Kind) -> &'static dyn ModelCatalog {
    CATALOG_CHAIN
        .iter()
        .copied()
        .find(|c| c.claims(kind))
        .expect("NoCatalog terminates the chain")
}

/// claude cannot enumerate its models: `--list-models` is an unknown option and
/// there is no `models` subcommand. `--model` takes the tier aliases, which is
/// exactly what the built-in table stores, so that curated list stands in.
struct ClaudeCatalog;
impl ModelCatalog for ClaudeCatalog {
    fn claims(&self, kind: Kind) -> bool {
        kind == Kind::Claude
    }
}

/// `codex debug models` prints `{"models":[…]}`.
struct CodexCatalog;
impl ModelCatalog for CodexCatalog {
    fn claims(&self, kind: Kind) -> bool {
        kind == Kind::Codex
    }
    fn list_args(&self) -> &'static [&'static str] {
        &["debug", "models"]
    }
    fn parse(&self, stdout: &str) -> Vec<ModelOption> {
        parse_codex_models(stdout)
    }
}

/// `opencode models` prints one `provider/model` per line.
struct OpencodeCatalog;
impl ModelCatalog for OpencodeCatalog {
    fn claims(&self, kind: Kind) -> bool {
        kind == Kind::Opencode
    }
    fn list_args(&self) -> &'static [&'static str] {
        &["models"]
    }
    fn parse(&self, stdout: &str) -> Vec<ModelOption> {
        parse_opencode_models(stdout)
    }
}

/// `pi --list-models` prints a table with a header row.
struct PiCatalog;
impl ModelCatalog for PiCatalog {
    fn claims(&self, kind: Kind) -> bool {
        kind == Kind::Pi
    }
    fn list_args(&self) -> &'static [&'static str] {
        &["--list-models"]
    }
    fn parse(&self, stdout: &str) -> Vec<ModelOption> {
        parse_pi_models(stdout)
    }
}

/// Terminal link: a backend with no catalog, which the picker already renders
/// as "No models for backend 'x'".
struct NoCatalog;
impl ModelCatalog for NoCatalog {
    fn claims(&self, _kind: Kind) -> bool {
        true
    }
}

/// Ask a backend's CLI for its model catalog.
///
/// Blocking (~0.3s codex, ~0.7s opencode and pi), so callers fetch off the UI
/// thread and cache. `Ok(vec![])` means there is no live catalog — either the
/// CLI has no listing command or it listed nothing — and the caller falls back
/// to the built-in table.
///
/// Only the bin is used: the configured per-agent `args` are turn flags, and a
/// listing subcommand would reject them.
pub fn list_models(kind: Kind, bin: &str) -> Result<Vec<ModelOption>> {
    let catalog = model_catalog(kind);
    let list_args = catalog.list_args();
    if list_args.is_empty() {
        return Ok(Vec::new());
    }
    let mut argv = vec![bin.to_string()];
    argv.extend(list_args.iter().map(|s| s.to_string()));
    let argv = maybe_wrap_with_node_path(kind, argv);
    let (program, args) = argv.split_first().context("empty argv")?;
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {bin} {}", list_args.join(" ")))?;
    if !output.status.success() {
        anyhow::bail!(
            "{bin} {} failed: {}",
            list_args.join(" "),
            tail_text(&output.stderr)
        );
    }
    Ok(catalog.parse(&String::from_utf8_lossy(&output.stdout)))
}

/// codex's catalog, in the order its own UI offers it.
fn parse_codex_models(stdout: &str) -> Vec<ModelOption> {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return Vec::new();
    };
    let Some(list) = root.get("models").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut rows: Vec<(i64, ModelOption)> = list
        .iter()
        // Absent visibility counts as listed; only an explicit "hide" drops a
        // model, so a new visibility value never empties the picker.
        .filter(|m| m.get("visibility").and_then(|v| v.as_str()).unwrap_or("list") != "hide")
        .filter_map(|m| {
            let slug = m.get("slug")?.as_str()?;
            if slug.is_empty() {
                return None;
            }
            let label = m
                .get("display_name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(slug);
            let description = m
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            // Unprioritized entries sort last rather than first.
            let priority = m.get("priority").and_then(|v| v.as_i64()).unwrap_or(i64::MAX);
            Some((
                priority,
                ModelOption {
                    id: slug.to_string(),
                    label: label.to_string(),
                    description: description.to_string(),
                },
            ))
        })
        .collect();
    // Stable, so equal priorities keep the order the CLI printed them in.
    rows.sort_by_key(|(priority, _)| *priority);
    rows.into_iter().map(|(_, m)| m).collect()
}

/// opencode's catalog: one bare `provider/model` token per line.
fn parse_opencode_models(stdout: &str) -> Vec<ModelOption> {
    stdout
        .lines()
        .filter_map(|line| {
            let line = trim_ascii_ws(line);
            // Every catalog row is a single token; anything carrying whitespace
            // is a banner or a warning, not a model.
            if line.is_empty() || line.contains(char::is_whitespace) {
                return None;
            }
            // First slash only: a few ids nest a second one.
            let (provider, model) = line.split_once('/')?;
            if provider.is_empty() || model.is_empty() {
                return None;
            }
            Some(ModelOption {
                id: line.to_string(),
                label: model.to_string(),
                description: provider.to_string(),
            })
        })
        .collect()
}

/// pi's catalog: `provider  model  context  max-out  thinking  images`.
fn parse_pi_models(stdout: &str) -> Vec<ModelOption> {
    let mut models = Vec::new();
    for line in stdout.lines() {
        let mut cols = line.split_whitespace();
        let (Some(provider), Some(model)) = (cols.next(), cols.next()) else {
            continue;
        };
        // Header row.
        if provider == "provider" {
            continue;
        }
        let context = cols.next().unwrap_or("");
        let max_out = cols.next().unwrap_or("");
        let description = if context.is_empty() {
            provider.to_string()
        } else {
            format!("{provider} · {context} ctx · {max_out} out")
        };
        models.push(ModelOption {
            id: format!("{provider}/{model}"),
            label: model.to_string(),
            description,
        });
    }
    models
}

fn has_any(args: &[String], needles: &[&str]) -> bool {
    args.iter().any(|a| needles.contains(&a.as_str()))
}

/// Does `args` contain `flag`, either standalone or as `flag=value`?
fn has_flag_name(args: &[String], flag: &str) -> bool {
    args.iter()
        .any(|a| a == flag || (a.starts_with(flag) && a.as_bytes().get(flag.len()) == Some(&b'=')))
}

/// Is `flag` set to `value`, as either `--flag value` or `--flag=value`?
fn has_flag_value(args: &[String], flag: &str, value: &str) -> bool {
    let joined = format!("{flag}={value}");
    args.windows(2).any(|w| w[0] == flag && w[1] == value) || args.contains(&joined)
}

pub fn structured_mode_for(kind: Kind, extra_args: &[String]) -> StructuredMode {
    match kind {
        Kind::Claude => {
            if !has_flag_name(extra_args, "--output-format")
                || has_flag_value(extra_args, "--output-format", "stream-json")
            {
                StructuredMode::Claude
            } else {
                StructuredMode::None
            }
        }
        Kind::Codex => StructuredMode::Codex,
        Kind::Opencode => {
            if !has_flag_name(extra_args, "--format")
                || has_flag_value(extra_args, "--format", "json")
            {
                StructuredMode::Generic
            } else {
                StructuredMode::None
            }
        }
        Kind::Pi => {
            if !has_flag_name(extra_args, "--mode") || has_flag_value(extra_args, "--mode", "json") {
                StructuredMode::Generic
            } else {
                StructuredMode::None
            }
        }
    }
}

// ─── node PATH wrapping (pi) ──────────────────────────────────────────────

/// `pi` ships as a Node script, so it needs `node` on PATH. Re-exec through
/// `/usr/bin/env` with a PATH that includes a Node bin directory.
fn maybe_wrap_with_node_path(kind: Kind, argv: Vec<String>) -> Vec<String> {
    if kind != Kind::Pi {
        return argv;
    }
    let Some(node_dir) = find_node_bin_dir() else {
        return argv;
    };
    let current = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
    let mut wrapped = vec![
        "/usr/bin/env".to_string(),
        format!("PATH={}:{}", node_dir.display(), current),
    ];
    wrapped.extend(argv);
    wrapped
}

fn find_node_bin_dir() -> Option<PathBuf> {
    for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let p = Path::new(dir);
        if is_executable(&p.join("node")) {
            return Some(p.to_path_buf());
        }
    }
    let home = crate::config::home_dir()?;
    let candidates = [
        (
            home.join(".local/share/fnm/node-versions"),
            Some("installation/bin"),
        ),
        (home.join(".nvm/versions/node"), Some("bin")),
        (home.join(".local/share/nvm"), Some("bin")),
    ];
    for (root, suffix) in candidates {
        if let Some(dir) = first_child_node_dir(&root, suffix) {
            return Some(dir);
        }
    }
    None
}

/// The lexicographically first child of `root` containing `node`.
///
/// The Zig version took whatever the filesystem yielded first, so which Node
/// version `pi` ran under could change between launches; sorting makes it
/// deterministic.
fn first_child_node_dir(root: &Path, suffix: Option<&str>) -> Option<PathBuf> {
    let mut names: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|e| {
            e.file_type()
                .map(|t| t.is_dir() || t.is_symlink())
                .unwrap_or(false)
        })
        .map(|e| e.path())
        .collect();
    names.sort();
    for base in names {
        let bin = match suffix {
            Some(s) => base.join(s),
            None => base,
        };
        if is_executable(&bin.join("node")) {
            return Some(bin);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

// ─── stdout streaming ─────────────────────────────────────────────────────

/// Frame stdout into lines and emit each one.
///
/// Raw reads rather than `read_until`, because unstructured backends stream a
/// partial trailing line that must reach the UI before its newline arrives.
fn stream_stdout(
    mut stdout: std::process::ChildStdout,
    sp: &dyn StateProvider,
    session_id: &str,
    kind: Kind,
    mode: StructuredMode,
) -> Result<()> {
    let mut read_buf = [0u8; 4096];
    let mut pending: Vec<u8> = Vec::with_capacity(8192);

    loop {
        let n = match stdout.read(&mut read_buf) {
            Ok(0) => {
                flush_pending(&pending, sp, session_id, kind, mode);
                return Ok(());
            }
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        pending.extend_from_slice(&read_buf[..n]);

        while let Some(idx) = pending.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = pending.drain(..=idx).collect();
            let line = String::from_utf8_lossy(&line_bytes[..line_bytes.len() - 1]).into_owned();
            if mode == StructuredMode::None {
                let line = trim_ascii_ws_end(&line);
                if !line.is_empty() {
                    emit_raw_chunk(sp, session_id, line, false);
                }
            } else {
                let line = trim_ascii_ws(&line);
                if !line.is_empty() {
                    emit_structured_line(sp, session_id, kind, mode, line);
                }
            }
        }

        // Unstructured backends pass a partial tail through immediately.
        if mode == StructuredMode::None && !pending.is_empty() {
            let tail = String::from_utf8_lossy(&pending).into_owned();
            emit_raw_chunk(sp, session_id, &tail, kind.inline_chunks());
            pending.clear();
        }
    }
}

fn flush_pending(
    pending: &[u8],
    sp: &dyn StateProvider,
    session_id: &str,
    kind: Kind,
    mode: StructuredMode,
) {
    if pending.is_empty() {
        return;
    }
    let text = String::from_utf8_lossy(pending).into_owned();
    if mode == StructuredMode::None {
        emit_raw_chunk(
            sp,
            session_id,
            trim_ascii_ws_end(&text),
            kind.inline_chunks(),
        );
    } else {
        let line = trim_ascii_ws(&text);
        if !line.is_empty() {
            emit_structured_line(sp, session_id, kind, mode, line);
        }
    }
}

fn emit_structured_line(
    sp: &dyn StateProvider,
    session_id: &str,
    _kind: Kind,
    mode: StructuredMode,
    line: &str,
) {
    // Recognized: emit every event it carried (an `assistant` message can hold
    // several tool calls); recognized-but-empty lines are deliberately
    // swallowed. Unparseable: fall through and show the raw line.
    if line.starts_with('{') {
        if let Ok(outcome) = parse_stream_json_with_facts(mode, line) {
            for event in outcome.events {
                if !event.text.is_empty() {
                    append_agent_line(sp, session_id, event.kind, &event.text, &event.meta);
                }
            }
            record_facts(sp, session_id, &outcome.facts);
            return;
        }
    }
    emit_raw_chunk(sp, session_id, line, false);
}

/// Fold a line's non-textual facts into the session.
///
/// Infallible for the same reason as `append_agent_line`: a store write that
/// fails must not abort a turn that is already streaming.
fn record_facts(sp: &dyn StateProvider, session_id: &str, facts: &[TurnFact]) {
    for fact in facts {
        let written = match fact {
            TurnFact::SessionId(id) => sp.set_backend_session(session_id, id),
            TurnFact::Usage { tokens, cumulative } => {
                sp.add_tokens(session_id, *tokens, *cumulative)
            }
        };
        if let Err(e) = written {
            tracing::warn!("agent: recording {fact:?} failed: {e}");
        }
    }
}

fn emit_raw_chunk(sp: &dyn StateProvider, session_id: &str, chunk: &str, inline: bool) {
    if chunk.is_empty() {
        return;
    }
    let meta = if inline { INLINE_STREAM_META } else { "" };
    append_agent_line(sp, session_id, LogKind::Agent, chunk, meta);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn claude_default_argv() {
        let argv = build_argv(Kind::Claude, "claude", &[], "", None, "do it");
        assert_eq!(
            argv,
            args(&[
                "claude",
                "--print",
                "--output-format=stream-json",
                "--include-partial-messages",
                "--verbose",
                "do it"
            ])
        );
    }

    #[test]
    fn a_user_supplied_verbose_flag_is_not_duplicated() {
        let argv = build_argv(Kind::Claude, "claude", &args(&["--verbose"]), "", None, "x");
        assert_eq!(argv.iter().filter(|a| *a == "--verbose").count(), 1);
    }

    #[test]
    fn a_user_supplied_output_format_suppresses_verbose_too() {
        // If the user forces a non-stream format, we must not force --verbose
        // on them either — the whole nested block is theirs to manage.
        let argv = build_argv(Kind::Claude, "claude", &args(&["--output-format=text"]), "", None, "x");
        assert!(!argv.iter().any(|a| a == "--verbose"));
    }

    #[test]
    fn codex_default_argv() {
        let argv = build_argv(Kind::Codex, "codex", &[], "codex", None, "do it");
        assert_eq!(argv, args(&["codex", "exec", "--json", "do it"]));
    }

    #[test]
    fn opencode_default_argv() {
        let argv = build_argv(Kind::Opencode, "opencode", &[], "opencode", None, "do it");
        assert_eq!(
            argv,
            args(&["opencode", "run", "--format", "json", "do it"])
        );
    }

    #[test]
    fn pi_default_argv() {
        let argv = build_argv(Kind::Pi, "pi", &[], "pi", None, "do it");
        assert_eq!(argv, args(&["pi", "--mode", "json", "-p", "do it"]));
    }

    #[test]
    fn user_supplied_flags_suppress_the_defaults() {
        let argv = build_argv(Kind::Claude, "claude", &args(&["-p"]), "", None, "x");
        assert_eq!(argv.iter().filter(|a| *a == "--print").count(), 0);

        let argv = build_argv(
            Kind::Claude,
            "claude",
            &args(&["--output-format=json"]),
            "",
            None,
            "x",
        );
        assert!(!argv.iter().any(|a| a == "--output-format=stream-json"));
        assert!(!argv.iter().any(|a| a == "--include-partial-messages"));

        let argv = build_argv(Kind::Codex, "codex", &args(&["exec", "--json"]), "", None, "x");
        assert_eq!(argv, args(&["codex", "exec", "--json", "x"]));

        let argv = build_argv(Kind::Pi, "pi", &args(&["--mode", "text", "-p"]), "", None, "x");
        assert_eq!(argv, args(&["pi", "--mode", "text", "-p", "x"]));
    }

    #[test]
    fn the_prompt_is_always_the_final_argument() {
        for kind in [Kind::Claude, Kind::Codex, Kind::Opencode, Kind::Pi] {
            let argv = build_argv(kind, kind.default_bin(), &[], "opus-4.6", None, "the prompt");
            assert_eq!(argv.last().unwrap(), "the prompt");
        }
    }

    #[test]
    fn the_stored_model_is_the_one_the_turn_runs() {
        // A legacy id names a model that no longer exists; storing the alias
        // the argv already used keeps the UI honest about what ran.
        assert_eq!(canonical_model(Kind::Claude, "opus-4.6"), "opus");
        assert_eq!(canonical_model(Kind::Claude, "sonnet-4.6"), "sonnet");
        assert_eq!(canonical_model(Kind::Claude, "haiku-4.5"), "haiku");
        // Already canonical, the placeholder, and pinned full names are left be.
        assert_eq!(canonical_model(Kind::Claude, "opus"), "opus");
        assert_eq!(canonical_model(Kind::Claude, "claude"), "claude");
        assert_eq!(canonical_model(Kind::Claude, "claude-opus-5"), "claude-opus-5");
        // Other backends take their catalogs' ids verbatim.
        for kind in [Kind::Codex, Kind::Opencode, Kind::Pi] {
            assert_eq!(canonical_model(kind, "opus-4.6"), "opus-4.6", "{kind:?}");
            assert_eq!(
                canonical_model(kind, "anthropic/claude-opus-4-8"),
                "anthropic/claude-opus-4-8"
            );
        }
    }

    #[test]
    fn the_session_model_reaches_the_claude_argv_as_a_tier_alias() {
        let argv = build_argv(Kind::Claude, "claude", &[], "fable", None, "x");
        assert!(argv.iter().any(|a| a == "--model=fable"), "{argv:?}");
        // Versioned legacy ids collapse onto their alias.
        let argv = build_argv(Kind::Claude, "claude", &[], "opus-4.6", None, "x");
        assert!(argv.iter().any(|a| a == "--model=opus"), "{argv:?}");
        let argv = build_argv(Kind::Claude, "claude", &[], "haiku-4.5", None, "x");
        assert!(argv.iter().any(|a| a == "--model=haiku"), "{argv:?}");
        // Ids we don't recognize pass through untouched.
        let argv = build_argv(Kind::Claude, "claude", &[], "claude-custom-1", None, "x");
        assert!(argv.iter().any(|a| a == "--model=claude-custom-1"));
    }

    #[test]
    fn a_picked_opencode_model_is_passed_as_provider_slash_id() {
        let argv = build_argv(Kind::Opencode, "opencode", &[], "anthropic/claude-opus-4-8", None, "x");
        let pos = argv.iter().position(|a| a == "--model").expect("--model");
        assert_eq!(argv[pos + 1], "anthropic/claude-opus-4-8");
        assert_eq!(argv.last().unwrap(), "x");
    }

    #[test]
    fn a_picked_pi_model_is_passed_as_provider_slash_id() {
        let argv = build_argv(Kind::Pi, "pi", &[], "anthropic/claude-fable-5", None, "x");
        let pos = argv.iter().position(|a| a == "--model").expect("--model");
        assert_eq!(argv[pos + 1], "anthropic/claude-fable-5");
        assert_eq!(argv.last().unwrap(), "x");
    }

    // ── model catalogs ────────────────────────────────────────────────────

    const PI_TABLE: &str = "\
provider      model                       context  max-out  thinking  images
anthropic     claude-fable-5              1M       128K     yes       yes
openai        gpt-5-codex                 400K     128K     yes       yes
";

    /// Trimmed to the fields the parser reads; the real payload is ~350KB.
    const CODEX_JSON: &str = r#"{"models":[
        {"slug":"gpt-5.4","display_name":"GPT-5.4","description":"Everyday coding.","visibility":"list","priority":16},
        {"slug":"gpt-5.6-sol","display_name":"GPT-5.6-Sol","description":"Frontier.","visibility":"list","priority":1},
        {"slug":"gpt-5.6-sol-wm","display_name":"Work Mode","visibility":"hide","priority":1},
        {"slug":"gpt-5.4-mini","priority":23},
        {"slug":"gpt-legacy"}
    ]}"#;

    #[test]
    fn codex_json_keeps_listed_models_in_priority_order() {
        let models = parse_codex_models(CODEX_JSON);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        // Sorted by priority, the hidden entry dropped, and the unprioritized
        // one last rather than first.
        assert_eq!(
            ids,
            ["gpt-5.6-sol", "gpt-5.4", "gpt-5.4-mini", "gpt-legacy"]
        );
        assert_eq!(models[0].label, "GPT-5.6-Sol");
        assert_eq!(models[0].description, "Frontier.");
        // No display_name: the slug stands in, and a missing description is empty.
        assert_eq!(models[2].label, "gpt-5.4-mini");
        assert_eq!(models[2].description, "");
    }

    #[test]
    fn malformed_codex_json_yields_no_models_rather_than_panicking() {
        for junk in [
            "",
            "not json",
            "{}",
            r#"{"models":{}}"#,
            r#"{"models":[{},{"slug":""},{"slug":5}]}"#,
        ] {
            assert!(parse_codex_models(junk).is_empty(), "{junk:?}");
        }
    }

    #[test]
    fn opencode_lines_split_the_provider_from_the_model() {
        let models = parse_opencode_models(
            "\nopencode/claude-fable-5\n  anthropic/claude-opus-4-8  \nopenrouter/anthropic/x\n\
             a banner line with spaces\nnoslash\n/leading\ntrailing/\n",
        );
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "opencode/claude-fable-5",
                "anthropic/claude-opus-4-8",
                "openrouter/anthropic/x"
            ]
        );
        assert_eq!(models[0].label, "claude-fable-5");
        assert_eq!(models[0].description, "opencode");
        // Only the first slash splits, so a nested id keeps its tail.
        assert_eq!(models[2].label, "anthropic/x");
    }

    #[test]
    fn pi_table_parses_and_skips_the_header() {
        let models = parse_pi_models(PI_TABLE);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "anthropic/claude-fable-5");
        assert_eq!(models[0].label, "claude-fable-5");
        assert_eq!(models[0].description, "anthropic · 1M ctx · 128K out");
        assert_eq!(models[1].id, "openai/gpt-5-codex");
    }

    #[test]
    fn list_models_runs_each_backends_listing_command() {
        let fx = Fixture::new("list-codex");
        let bin = fx.script(&format!("cat <<'EOF'\n{CODEX_JSON}\nEOF"));
        let ids: Vec<String> = list_models(Kind::Codex, &bin)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids[0], "gpt-5.6-sol");

        let fx = Fixture::new("list-opencode");
        let bin = fx.script("printf '%s\\n' 'opencode/big-pickle' 'anthropic/claude-opus-4-8'");
        let ids: Vec<String> = list_models(Kind::Opencode, &bin)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, ["opencode/big-pickle", "anthropic/claude-opus-4-8"]);

        let fx = Fixture::new("list-pi");
        let bin = fx.script(&format!("cat <<'EOF'\n{PI_TABLE}EOF"));
        let ids: Vec<String> = list_models(Kind::Pi, &bin)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, ["anthropic/claude-fable-5", "openai/gpt-5-codex"]);
    }

    #[test]
    fn a_failing_listing_command_is_an_error_carrying_its_stderr() {
        let fx = Fixture::new("list-fails");
        let bin = fx.script("echo 'error: unrecognized subcommand' >&2\nexit 2");
        let err = list_models(Kind::Codex, &bin).unwrap_err().to_string();
        assert!(err.contains("unrecognized subcommand"), "{err}");
    }

    #[test]
    fn an_empty_listing_is_an_empty_catalog_not_an_error() {
        let fx = Fixture::new("list-empty");
        let bin = fx.script("exit 0");
        for kind in [Kind::Codex, Kind::Opencode, Kind::Pi] {
            assert!(list_models(kind, &bin).unwrap().is_empty(), "{kind:?}");
        }
    }

    #[test]
    fn claude_lists_no_models_without_spawning_anything() {
        // No listing command exists, so the bin is never reached — proving the
        // short-circuit runs before the spawn.
        assert!(list_models(Kind::Claude, "/definitely/not/a/binary")
            .unwrap()
            .is_empty());
    }

    #[test]
    #[ignore = "needs the real CLIs installed"]
    fn the_real_clis_list_models_we_can_parse() {
        // Spends no API call — every listing is local — but it is the only
        // check that the three parsers still match the real output formats.
        for kind in [Kind::Codex, Kind::Opencode, Kind::Pi] {
            let models = list_models(kind, kind.default_bin())
                .unwrap_or_else(|e| panic!("{}: {e}", kind.as_str()));
            assert!(!models.is_empty(), "{} listed nothing", kind.as_str());
            for m in &models {
                assert!(!m.id.is_empty(), "{}: id-less row {m:?}", kind.as_str());
                assert!(!m.label.is_empty(), "{}: label-less {m:?}", kind.as_str());
            }
            println!(
                "{}: {} models, first {:?}",
                kind.as_str(),
                models.len(),
                models[0]
            );
        }
    }

    #[test]
    fn the_model_catalog_chain_is_terminated() {
        for kind in [Kind::Claude, Kind::Codex, Kind::Opencode, Kind::Pi] {
            let _ = model_catalog(kind);
        }
        assert!(
            NoCatalog.claims(Kind::Claude),
            "the terminal link must be total"
        );
    }

    #[test]
    fn a_user_supplied_model_flag_is_not_duplicated() {
        let argv = build_argv(
            Kind::Claude,
            "claude",
            &args(&["--model=claude-x"]),
            "opus-4.6",
            None,
            "x",
        );
        assert_eq!(
            argv.iter().filter(|a| a.starts_with("--model")).count(),
            1
        );

        let argv = build_argv(Kind::Codex, "codex", &args(&["-m", "gpt-x"]), "o3", None, "x");
        assert!(!argv.iter().any(|a| a == "--model"));

        let argv = build_argv(
            Kind::Opencode,
            "opencode",
            &args(&["-m", "anthropic/x"]),
            "opencode/y",
            None,
            "p",
        );
        assert!(!argv.iter().any(|a| a == "--model"), "{argv:?}");
    }

    #[test]
    fn placeholder_and_empty_models_add_no_flag() {
        // Single-entry backends store their backend name as the model id.
        for (kind, id) in [
            (Kind::Codex, "codex"),
            (Kind::Opencode, "opencode"),
            (Kind::Pi, "pi"),
        ] {
            let argv = build_argv(kind, kind.default_bin(), &[], id, None, "x");
            assert!(!argv.iter().any(|a| a.contains("--model")), "{argv:?}");
        }
        // Legacy/mock sessions may have an empty model.
        let argv = build_argv(Kind::Claude, "claude", &[], "", None, "x");
        assert!(!argv.iter().any(|a| a.starts_with("--model")));
    }

    #[test]
    fn structured_mode_follows_the_output_flags() {
        assert_eq!(
            structured_mode_for(Kind::Claude, &[]),
            StructuredMode::Claude
        );
        assert_eq!(
            structured_mode_for(Kind::Claude, &args(&["--output-format=stream-json"])),
            StructuredMode::Claude
        );
        assert_eq!(
            structured_mode_for(Kind::Claude, &args(&["--output-format=text"])),
            StructuredMode::None
        );
        assert_eq!(structured_mode_for(Kind::Codex, &[]), StructuredMode::Codex);
        assert_eq!(
            structured_mode_for(Kind::Opencode, &args(&["--format", "json"])),
            StructuredMode::Generic
        );
        assert_eq!(
            structured_mode_for(Kind::Opencode, &args(&["--format", "text"])),
            StructuredMode::None
        );
        assert_eq!(
            structured_mode_for(Kind::Pi, &args(&["--mode", "text"])),
            StructuredMode::None
        );
    }

    #[test]
    fn has_flag_name_matches_both_spellings() {
        assert!(has_flag_name(&args(&["--format"]), "--format"));
        assert!(has_flag_name(&args(&["--format=json"]), "--format"));
        assert!(!has_flag_name(&args(&["--formatting"]), "--format"));
    }

    // ── resume ────────────────────────────────────────────────────────────

    #[test]
    fn each_backend_continues_its_conversation_its_own_way() {
        // Every flag below was verified against the real CLI: a second turn
        // carrying it recalled the first turn's prompt verbatim.
        let claude = build_argv(Kind::Claude, "claude", &[], "", Some("sess-1"), "x");
        assert!(
            claude.windows(2).any(|w| w == ["--resume", "sess-1"]),
            "{claude:?}"
        );

        let opencode = build_argv(Kind::Opencode, "opencode", &[], "", Some("ses_1"), "x");
        assert!(
            opencode.windows(2).any(|w| w == ["--session", "ses_1"]),
            "{opencode:?}"
        );

        let pi = build_argv(Kind::Pi, "pi", &[], "", Some("019f-aab5"), "x");
        assert!(
            pi.windows(2).any(|w| w == ["--session", "019f-aab5"]),
            "{pi:?}"
        );
    }

    #[test]
    fn codex_resumes_through_its_subcommand_not_a_flag() {
        let argv = build_argv(Kind::Codex, "codex", &[], "", Some("019ff05e"), "do it");
        // `exec resume <ID>` — the id is positional and must directly follow
        // the subcommand, which is why Subcommand emits it rather than Resume.
        assert_eq!(
            argv,
            args(&[
                "codex",
                "exec",
                "resume",
                "019ff05e",
                "--json",
                "do it"
            ])
        );
    }

    #[test]
    fn no_resume_id_reproduces_the_original_argv() {
        // The first turn of a session, and every turn before this feature
        // existed, must produce byte-identical command lines.
        for (kind, bin) in [
            (Kind::Claude, "claude"),
            (Kind::Codex, "codex"),
            (Kind::Opencode, "opencode"),
            (Kind::Pi, "pi"),
        ] {
            for resume in [None, Some("")] {
                assert_eq!(
                    build_argv(kind, bin, &[], "", resume, "x"),
                    build_argv(kind, bin, &[], "", None, "x"),
                    "{kind:?} with {resume:?}"
                );
                assert!(!build_argv(kind, bin, &[], "", resume, "x")
                    .iter()
                    .any(|a| a == "resume" || a.starts_with("--resume")));
            }
        }
    }

    #[test]
    fn a_user_driving_continuation_themselves_keeps_control() {
        // If the user's own args already continue a conversation, atelier must
        // not stack its own id on top — the two would fight over which
        // conversation the turn belongs to.
        for (kind, bin, user) in [
            (Kind::Claude, "claude", "--continue"),
            (Kind::Claude, "claude", "-r"),
            (Kind::Opencode, "opencode", "--continue"),
            (Kind::Opencode, "opencode", "-s"),
            (Kind::Pi, "pi", "--session-id"),
            (Kind::Codex, "codex", "resume"),
        ] {
            let argv = build_argv(kind, bin, &args(&[user]), "", Some("mine"), "x");
            assert!(
                !argv.iter().any(|a| a == "mine"),
                "{kind:?} {user}: {argv:?}"
            );
        }
    }

    #[test]
    fn the_resume_chain_is_terminated() {
        // Every backend resolves, so `resume_strategy` never falls off the end.
        for kind in [Kind::Claude, Kind::Codex, Kind::Opencode, Kind::Pi] {
            let _ = resume_strategy(kind);
        }
        assert!(NoResume.claims(Kind::Claude), "the terminal link must be total");
    }

    #[test]
    fn inline_chunking_is_per_backend() {
        assert!(!Kind::Claude.inline_chunks());
        assert!(!Kind::Codex.inline_chunks());
        assert!(Kind::Opencode.inline_chunks());
        assert!(Kind::Pi.inline_chunks());
    }

    // ── end-to-end worker tests against real subprocesses ──

    use crate::state::{JsonStore, Session, SessionStatus};
    use std::path::PathBuf;

    struct Fixture {
        dir: PathBuf,
        store: Arc<JsonStore>,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "atelier-cli-{name}-{}-{}",
                std::process::id(),
                crate::clock::test_nonce()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let store = Arc::new(JsonStore::open(&dir).unwrap());
            store
                .create_session(Session {
                    id: "s1".into(),
                    project_id: "x".into(),
                    title: "t".into(),
                    model: "m".into(),
                    backend: "claude".into(),
                    branch: "main".into(),
                    status: SessionStatus::Running,
                    status_text: String::new(),
                    progress: 0.0,
                    started_at_ms: 0,
                    updated_at_ms: 0,
                    tokens: 0,
                    backend_session_id: String::new(),
                    log: Vec::new(),
                })
                .unwrap();
            Fixture { dir, store }
        }

        /// A fake agent CLI that ignores its arguments.
        fn script(&self, body: &str) -> String {
            let path = self.dir.join("fake-agent.sh");
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            path.to_string_lossy().into_owned()
        }

        /// Poll until `pred` holds or the deadline passes.
        fn wait_for(&self, pred: impl Fn(&Session) -> bool) -> Session {
            self.wait_for_secs(10, pred)
        }

        /// `wait_for` with a longer budget, for turns that hit a real API.
        fn wait_for_secs(&self, secs: u64, pred: impl Fn(&Session) -> bool) -> Session {
            let deadline = Instant::now() + Duration::from_secs(secs);
            loop {
                let s = self.store.get_session("s1").unwrap().unwrap();
                if pred(&s) {
                    return s;
                }
                if Instant::now() > deadline {
                    panic!("timed out; log was {:#?}", s.log);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn has_complete(s: &Session) -> bool {
        s.log.iter().any(|e| e.kind == LogKind::Complete)
    }

    fn completed_turns(s: &Session) -> usize {
        s.log.iter().filter(|e| e.kind == LogKind::Complete).count()
    }

    #[test]
    fn a_second_turn_resumes_the_conversation_the_first_one_opened() {
        let fx = Fixture::new("resume");
        // A fake claude that records its own argv and reports a session id and
        // usage the way the real CLI does.
        let argv_log = fx.dir.join("argv.log");
        let bin = fx.script(&format!(
            r#"echo "$@" >> {}
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"sess-abc"}}'
printf '%s\n' '{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"hi"}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","session_id":"sess-abc","usage":{{"input_tokens":10,"output_tokens":5}}}}'
exit 0"#,
            argv_log.display()
        ));
        let adapter = Adapter::new(Kind::Claude, bin, vec![]);

        adapter
            .run_turn(fx.store.clone(), "s1", "first", None)
            .unwrap();
        let s = fx.wait_for(has_complete);
        // The id the stream reported is now the session's.
        assert_eq!(s.backend_session_id, "sess-abc");
        assert_eq!(s.tokens, 15);

        adapter
            .run_turn(fx.store.clone(), "s1", "second", None)
            .unwrap();
        let s = fx.wait_for(|s| completed_turns(s) == 2);
        // Usage accumulates across turns rather than overwriting.
        assert_eq!(s.tokens, 30);

        let recorded = std::fs::read_to_string(&argv_log).unwrap();
        let turns: Vec<&str> = recorded.lines().collect();
        assert_eq!(turns.len(), 2, "{recorded}");
        // Turn 1 had no id to resume; turn 2 replays the one it learned.
        assert!(!turns[0].contains("--resume"), "turn 1: {}", turns[0]);
        assert!(
            turns[1].contains("--resume sess-abc"),
            "turn 2: {}",
            turns[1]
        );
    }

    #[test]
    fn a_cancelled_first_turn_leaves_nothing_to_resume() {
        // The id arrives mid-stream, so a turn killed before it lands must not
        // leave a half-learned id behind for the next turn to replay.
        let fx = Fixture::new("resume-cancel");
        let bin = fx.script("sleep 30\nexit 0");
        let adapter = Adapter::new(Kind::Claude, bin, vec![]);
        adapter
            .run_turn(fx.store.clone(), "s1", "first", None)
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while !adapter.cancel_session("s1") {
            assert!(Instant::now() < deadline, "child never registered");
            std::thread::sleep(Duration::from_millis(10));
        }

        let s = fx.wait_for(has_complete);
        assert_eq!(s.backend_session_id, "");
        assert_eq!(s.tokens, 0);
    }

    #[test]
    fn streams_claude_deltas_and_writes_a_terminal_status() {
        let fx = Fixture::new("stream");
        let bin = fx.script(
            r#"printf '%s\n' '{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello "}}'
printf '%s\n' '{"type":"content_block_delta","delta":{"type":"text_delta","text":"world"}}'
printf '%s\n' '{"type":"assistant","message":{"content":"Hello world"}}'
exit 0"#,
        );
        let adapter = Adapter::new(Kind::Claude, bin, vec![]);
        adapter
            .run_turn(fx.store.clone(), "s1", "prompt", None)
            .unwrap();

        let s = fx.wait_for(has_complete);
        // The two deltas coalesce; the duplicate `assistant` envelope is dropped.
        let agent: Vec<&str> = s
            .log
            .iter()
            .filter(|e| e.kind == LogKind::Agent)
            .map(|e| e.content.as_str())
            .collect();
        assert_eq!(agent, vec!["Hello world"]);
        let last = s.log.last().unwrap();
        assert_eq!(last.kind, LogKind::Complete);
        assert_eq!(last.content, "Turn complete.");
        assert_eq!(last.meta, "task complete");
    }

    #[test]
    fn a_nonzero_exit_surfaces_stderr() {
        // The Zig adapter discarded stderr, so this read only as
        // "claude exited with code 3" with no explanation.
        let fx = Fixture::new("stderr");
        let bin = fx.script("echo 'Invalid API key · Please run /login' >&2\nexit 3");
        let adapter = Adapter::new(Kind::Claude, bin, vec![]);
        adapter
            .run_turn(fx.store.clone(), "s1", "prompt", None)
            .unwrap();

        let s = fx.wait_for(has_complete);
        let err = s
            .log
            .iter()
            .find(|e| e.kind == LogKind::Agent && e.meta == "error")
            .unwrap();
        assert!(err.content.contains("claude exited with code 3"), "{err:?}");
        assert!(err.content.contains("Invalid API key"), "{err:?}");

        // The failure must terminate the turn: an explicit Complete entry, so
        // the spinner stops and /clear works.
        let last = s.log.last().unwrap();
        assert_eq!(last.kind, LogKind::Complete);
        assert_eq!(last.content, "Turn failed.");
        assert_eq!(last.meta, "error");
        assert!(!crate::ui::session::timeline::session_busy(&s.log));
    }

    #[test]
    fn a_missing_binary_reports_a_spawn_failure() {
        let fx = Fixture::new("nospawn");
        let adapter = Adapter::new(Kind::Claude, "definitely-not-a-real-agent-bin", vec![]);
        adapter
            .run_turn(fx.store.clone(), "s1", "prompt", None)
            .unwrap();

        let s = fx.wait_for(has_complete);
        assert!(s.log[0].content.contains("failed to spawn claude"), "{:?}", s.log[0]);
        assert_eq!(s.log.last().unwrap().content, "Turn failed.");
        assert!(!crate::ui::session::timeline::session_busy(&s.log));
    }

    #[test]
    fn cancelling_kills_the_child_and_logs_a_canceled_turn() {
        let fx = Fixture::new("cancel");
        // Emit one line, then hang in a *grandchild*.
        //
        // This is the regression test for signalling the process group rather
        // than the direct pid: `sleep` inherits the stdout pipe, so if only the
        // shell were killed the write end would stay open, our read loop would
        // never see EOF, and this test would block until `sleep` exits.
        let bin = fx.script(
            r#"printf '%s\n' '{"type":"content_block_delta","delta":{"type":"text_delta","text":"working"}}'
sleep 60"#,
        );
        let adapter = Adapter::new(Kind::Claude, bin, vec![]);
        adapter
            .run_turn(fx.store.clone(), "s1", "prompt", None)
            .unwrap();

        // Wait until the child is actually streaming before cancelling.
        fx.wait_for(|s| s.log.iter().any(|e| e.content == "working"));
        assert!(adapter.cancel_session("s1"), "cancel should find the child");

        let s = fx.wait_for(has_complete);
        let last = s.log.last().unwrap();
        assert_eq!(last.content, "Turn canceled.");
        assert_eq!(last.meta, "canceled");
    }

    #[test]
    fn cancelling_an_idle_session_reports_nothing_to_cancel() {
        let adapter = Adapter::new(Kind::Claude, "true", vec![]);
        assert!(!adapter.cancel_session("s1"));
    }

    #[test]
    fn unparseable_stdout_lines_pass_through_as_agent_text() {
        let fx = Fixture::new("passthrough");
        let bin = fx.script("echo 'plain text, not json'\nexit 0");
        let adapter = Adapter::new(Kind::Claude, bin, vec![]);
        adapter
            .run_turn(fx.store.clone(), "s1", "prompt", None)
            .unwrap();

        let s = fx.wait_for(has_complete);
        assert!(s
            .log
            .iter()
            .any(|e| e.kind == LogKind::Agent && e.content == "plain text, not json"));
    }

    /// Drive a real backend through two turns and prove the second one
    /// continued the first. A cold agent cannot answer the recall question, so
    /// this is the definitive check that continuity works — argv shape,
    /// id capture and replay all together.
    fn real_backend_remembers_across_turns(kind: Kind, bin: &str) {
        let fx = Fixture::new(&format!("real-resume-{}", kind.as_str()));
        // The fixture's placeholder model would reach the CLI as `--model m`
        // and be rejected. Storing the backend's own name is the id the picker
        // uses for "whatever the CLI defaults to", so no flag is emitted.
        fx.store.set_session_model("s1", kind.as_str()).unwrap();
        let cwd = std::env::current_dir().unwrap();
        let adapter = Adapter::new(kind, bin, vec![]);

        adapter
            .run_turn(
                fx.store.clone(),
                "s1",
                "Remember this word: zanzibar. Reply with exactly: ok",
                Some(&cwd),
            )
            .unwrap();
        let first = fx.wait_for_secs(180, has_complete);
        assert!(
            !first.backend_session_id.is_empty(),
            "{} reported no session id; log: {:#?}",
            kind.as_str(),
            first.log
        );
        assert!(
            first.tokens > 0,
            "{} reported no usage; log: {:#?}",
            kind.as_str(),
            first.log
        );

        adapter
            .run_turn(
                fx.store.clone(),
                "s1",
                "What word did I ask you to remember? Reply with only that word.",
                Some(&cwd),
            )
            .unwrap();
        let second = fx.wait_for_secs(180, |s| completed_turns(s) == 2);

        let replies: String = second
            .log
            .iter()
            .filter(|e| e.kind == LogKind::Agent)
            .map(|e| e.content.to_lowercase())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            replies.contains("zanzibar"),
            "{} did not carry the conversation across turns; replies were:\n{replies}",
            kind.as_str()
        );
        assert_eq!(
            second.backend_session_id, first.backend_session_id,
            "the conversation id must be stable across turns"
        );
        assert!(
            second.tokens > first.tokens,
            "usage must accumulate: {} then {}",
            first.tokens,
            second.tokens
        );
    }

    #[test]
    #[ignore = "spends a real API call"]
    fn real_codex_remembers_across_turns() {
        real_backend_remembers_across_turns(Kind::Codex, "codex");
    }

    #[test]
    #[ignore = "spends a real API call"]
    fn real_opencode_remembers_across_turns() {
        real_backend_remembers_across_turns(Kind::Opencode, "opencode");
    }

    #[test]
    #[ignore = "spends a real API call"]
    fn real_pi_remembers_across_turns() {
        real_backend_remembers_across_turns(Kind::Pi, "pi");
    }

    #[test]
    #[ignore = "spends a real API call"]
    fn real_claude_remembers_across_turns() {
        // The child inherits atelier's environment, so a stale
        // `ANTHROPIC_API_KEY` takes precedence over the claude.ai login and
        // this fails with an auth error rather than a continuity one. Run as
        // `env -u ANTHROPIC_API_KEY cargo test ... -- --ignored` if so.
        real_backend_remembers_across_turns(Kind::Claude, "claude");
    }

    #[test]
    #[ignore = "spends a real API call"]
    fn drives_the_real_claude_binary_end_to_end() {
        // The exact path that failed in the field: default argv against the
        // installed claude CLI. Requires `claude` on PATH with working auth.
        let fx = Fixture::new("real-claude");
        let adapter = Adapter::new(Kind::Claude, "claude", vec![]);
        adapter
            .run_turn(fx.store.clone(), "s1", "reply with exactly: ok", None)
            .unwrap();

        let s = fx.wait_for(has_complete);
        let errors: Vec<&crate::state::LogEntry> =
            s.log.iter().filter(|e| e.meta == "error").collect();
        assert!(errors.is_empty(), "backend errored: {errors:?}");
        let agent_text: String = s
            .log
            .iter()
            .filter(|e| e.kind == LogKind::Agent)
            .map(|e| e.content.as_str())
            .collect();
        assert!(
            agent_text.to_lowercase().contains("ok"),
            "no reply text surfaced: {agent_text:?}"
        );
        assert_eq!(s.log.last().unwrap().content, "Turn complete.");
    }

    #[test]
    #[ignore = "needs a captured stream at /tmp/claude-stream.jsonl"]
    fn replays_a_real_captured_claude_stream_end_to_end() {
        // Regression for two real-world failures with claude 2.x:
        //  * `--print --output-format=stream-json` refusing to run without
        //    `--verbose` (argv fix), and
        //  * every event arriving wrapped in `{"type":"stream_event",...}`
        //    (parser fix), which previously rendered as *nothing*.
        // Capture a stream with:
        //   claude --print --output-format=stream-json \
        //     --include-partial-messages --verbose "reply with exactly: ok" \
        //     > /tmp/claude-stream.jsonl
        let capture = "/tmp/claude-stream.jsonl";
        if !Path::new(capture).exists() {
            panic!("capture missing; see the test comment");
        }
        let fx = Fixture::new("replay");
        let bin = fx.script(&format!("cat {capture}\nexit 0"));
        let adapter = Adapter::new(Kind::Claude, bin, vec![]);
        adapter
            .run_turn(fx.store.clone(), "s1", "prompt", None)
            .unwrap();

        let s = fx.wait_for(has_complete);
        let agent_text: String = s
            .log
            .iter()
            .filter(|e| e.kind == LogKind::Agent)
            .map(|e| e.content.as_str())
            .collect();
        // The streamed deltas must surface as text...
        assert!(!agent_text.trim().is_empty(), "stream rendered as nothing");
        // ...without the raw JSON envelopes leaking through.
        assert!(
            !agent_text.contains("stream_event"),
            "raw envelopes leaked: {agent_text:?}"
        );
        assert!(!agent_text.contains("message_start"));
        // Any tool call in the capture must render with its arguments — a
        // bare tool name means the inputless `content_block_start` leaked
        // through instead of the detailed `assistant` event.
        for e in s.log.iter().filter(|e| e.kind == LogKind::Tool) {
            assert!(
                e.content.contains(" — "),
                "bare tool line: {:?}",
                e.content
            );
        }
        assert_eq!(s.log.last().unwrap().content, "Turn complete.");
    }

    #[test]
    fn the_child_runs_in_the_requested_directory() {
        let fx = Fixture::new("cwd");
        let bin = fx.script("pwd");
        let adapter = Adapter::new(Kind::Claude, bin, vec![]);
        let target = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        adapter
            .run_turn(fx.store.clone(), "s1", "prompt", Some(&target))
            .unwrap();

        let s = fx.wait_for(has_complete);
        let printed = s
            .log
            .iter()
            .find(|e| e.kind == LogKind::Agent)
            .expect("pwd output");
        assert_eq!(printed.content.trim(), target.to_string_lossy());
    }

    /// The variables a command clears, as `get_envs` reports them (a removal
    /// is a `None` value). Read rather than mutating the process environment,
    /// which would race with every other subprocess test in this suite.
    fn cleared_by(unset_env: &[String]) -> Vec<String> {
        let (_, cmd) = build_command(&args(&["agent", "x"]), None, unset_env).unwrap();
        cmd.get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_claude_turn_runs_without_an_inherited_api_key() {
        // `claude` prefers ANTHROPIC_API_KEY over the claude.ai login whenever
        // it is set, so a key left in the shell that launched atelier silently
        // rebills every turn — and dies with a 400 when that account is empty.
        let claude = Adapter::new(Kind::Claude, "claude", vec![]);
        assert_eq!(cleared_by(&claude.unset_env), ["ANTHROPIC_API_KEY"]);

        // Other backends are left alone: their CLIs do not have this problem,
        // and a key may be exactly how the user authenticates them.
        for kind in [Kind::Codex, Kind::Opencode, Kind::Pi] {
            let adapter = Adapter::new(kind, kind.default_bin(), vec![]);
            assert!(cleared_by(&adapter.unset_env).is_empty(), "{kind:?}");
        }

        // And a user who wants key billing back can clear the policy.
        let opted_in = Adapter::new(Kind::Claude, "claude", vec![]).with_unset_env(vec![]);
        assert!(cleared_by(&opted_in.unset_env).is_empty());
    }

    #[test]
    fn kind_names_round_trip() {
        for k in [Kind::Claude, Kind::Codex, Kind::Opencode, Kind::Pi] {
            assert_eq!(Kind::from_name(k.as_str()), Some(k));
            assert_eq!(k.default_bin(), k.as_str());
        }
        assert_eq!(Kind::from_name("nope"), None);
    }
}
