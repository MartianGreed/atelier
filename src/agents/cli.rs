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

use super::parse::{parse_stream_json, StructuredMode};
use super::{append_agent_line, append_turn_failure, Backend};
use crate::state::{LogKind, StateProvider, INLINE_STREAM_META};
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
    active: ActiveTable,
}

impl Adapter {
    pub fn new(kind: Kind, bin: impl Into<String>, extra_args: Vec<String>) -> Self {
        Self {
            kind,
            bin: bin.into(),
            extra_args,
            active: ActiveTable::default(),
        }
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
        let model = sp
            .get_session(session_id)
            .ok()
            .flatten()
            .map(|s| s.model)
            .unwrap_or_default();
        let ctx = TurnCtx {
            kind: self.kind,
            bin: self.bin.clone(),
            extra_args: self.extra_args.clone(),
            session_id: session_id.to_string(),
            prompt: prompt.to_string(),
            model,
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
    session_id: String,
    prompt: String,
    model: String,
    cwd: Option<PathBuf>,
    sp: Arc<dyn StateProvider>,
}

fn worker_main(ctx: TurnCtx, tracker: ActiveTable) {
    let sp = ctx.sp.as_ref();
    let sid = ctx.session_id.as_str();

    let argv = build_argv(ctx.kind, &ctx.bin, &ctx.extra_args, &ctx.model, &ctx.prompt);
    let argv = maybe_wrap_with_node_path(ctx.kind, argv);

    let mut child = match spawn_child(&argv, ctx.cwd.as_deref()) {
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

fn spawn_child(argv: &[String], cwd: Option<&Path>) -> Result<Child> {
    let (program, args) = argv.split_first().context("empty argv")?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group, so cancellation can reach grandchildren.
        cmd.process_group(0);
    }
    cmd.spawn()
        .with_context(|| format!("spawning {program}"))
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

// ─── argv ─────────────────────────────────────────────────────────────────

/// Exact argv per backend. Every default is added only when the user's own
/// `args` didn't already supply it.
pub fn build_argv(
    kind: Kind,
    bin: &str,
    extra_args: &[String],
    model: &str,
    prompt: &str,
) -> Vec<String> {
    let mut argv: Vec<String> = Vec::with_capacity(extra_args.len() + 6);
    argv.push(bin.to_string());
    argv.extend(extra_args.iter().cloned());

    // Subcommand.
    match kind {
        Kind::Claude => {
            if !has_any(extra_args, &["--print", "-p"]) {
                argv.push("--print".into());
            }
        }
        Kind::Codex => {
            if !has_any(extra_args, &["exec"]) {
                argv.push("exec".into());
            }
        }
        Kind::Opencode => {
            if !has_any(extra_args, &["run"]) {
                argv.push("run".into());
            }
        }
        Kind::Pi => {}
    }

    // Streaming defaults.
    match kind {
        Kind::Claude => {
            if !has_flag_name(extra_args, "--output-format") {
                argv.push("--output-format=stream-json".into());
                // Nested deliberately: only meaningful alongside stream-json.
                if !has_flag_name(extra_args, "--include-partial-messages") {
                    argv.push("--include-partial-messages".into());
                }
                // claude >= 2.x refuses `--print --output-format=stream-json`
                // without it: "requires --verbose".
                if !has_flag_name(extra_args, "--verbose") {
                    argv.push("--verbose".into());
                }
            }
        }
        Kind::Codex => {
            if !has_flag_name(extra_args, "--json") {
                argv.push("--json".into());
            }
        }
        Kind::Opencode => {
            if !has_flag_name(extra_args, "--format") {
                argv.push("--format".into());
                argv.push("json".into());
            }
        }
        Kind::Pi => {
            if !has_flag_name(extra_args, "--mode") {
                argv.push("--mode".into());
                argv.push("json".into());
            }
        }
    }

    if kind == Kind::Pi && !has_any(extra_args, &["--print", "-p"]) {
        argv.push("-p".into());
    }

    // Model. Only when the session stores a real choice: the single-entry
    // backends' placeholder ids ("codex", "opencode", "pi") equal the backend
    // name and mean "the CLI's default".
    if !model.is_empty() && model != kind.as_str() && !has_flag_name(extra_args, "--model") {
        match kind {
            Kind::Claude => argv.push(format!("--model={}", claude_model_arg(model))),
            Kind::Codex => {
                if !has_any(extra_args, &["-m"]) {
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
            // opencode wants `--model provider/model`; no catalog is wired
            // for it yet, so its placeholder id never reaches this branch.
            Kind::Opencode => {}
        }
    }

    argv.push(prompt.to_string());
    argv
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

/// Ask the pi CLI for its model catalog. Blocking, so callers should cache;
/// the table looks like `provider  model  context  max-out  thinking  images`.
pub fn list_pi_models(bin: &str) -> Result<Vec<crate::ui::session::ModelOption>> {
    let argv = maybe_wrap_with_node_path(
        Kind::Pi,
        vec![bin.to_string(), "--list-models".to_string()],
    );
    let (program, args) = argv.split_first().context("empty argv")?;
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {bin} --list-models"))?;
    if !output.status.success() {
        anyhow::bail!(
            "{bin} --list-models failed: {}",
            tail_text(&output.stderr)
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut models = Vec::new();
    for line in text.lines() {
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
        models.push(crate::ui::session::ModelOption {
            id: format!("{provider}/{model}"),
            label: model.to_string(),
            description,
        });
    }
    Ok(models)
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
    if line.starts_with('{') {
        match parse_stream_json(mode, line) {
            // Recognized: emit every event it carried (an `assistant` message
            // can hold several tool calls); recognized-but-empty lines are
            // deliberately swallowed.
            Ok(events) => {
                for event in events {
                    if !event.text.is_empty() {
                        append_agent_line(sp, session_id, event.kind, &event.text, &event.meta);
                    }
                }
                return;
            }
            // Unparseable: fall through and show the raw line.
            Err(_) => {}
        }
    }
    emit_raw_chunk(sp, session_id, line, false);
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
        let argv = build_argv(Kind::Claude, "claude", &[], "", "do it");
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
        let argv = build_argv(Kind::Claude, "claude", &args(&["--verbose"]), "", "x");
        assert_eq!(argv.iter().filter(|a| *a == "--verbose").count(), 1);
    }

    #[test]
    fn a_user_supplied_output_format_suppresses_verbose_too() {
        // If the user forces a non-stream format, we must not force --verbose
        // on them either — the whole nested block is theirs to manage.
        let argv = build_argv(Kind::Claude, "claude", &args(&["--output-format=text"]), "", "x");
        assert!(!argv.iter().any(|a| a == "--verbose"));
    }

    #[test]
    fn codex_default_argv() {
        let argv = build_argv(Kind::Codex, "codex", &[], "codex", "do it");
        assert_eq!(argv, args(&["codex", "exec", "--json", "do it"]));
    }

    #[test]
    fn opencode_default_argv() {
        let argv = build_argv(Kind::Opencode, "opencode", &[], "opencode", "do it");
        assert_eq!(
            argv,
            args(&["opencode", "run", "--format", "json", "do it"])
        );
    }

    #[test]
    fn pi_default_argv() {
        let argv = build_argv(Kind::Pi, "pi", &[], "pi", "do it");
        assert_eq!(argv, args(&["pi", "--mode", "json", "-p", "do it"]));
    }

    #[test]
    fn user_supplied_flags_suppress_the_defaults() {
        let argv = build_argv(Kind::Claude, "claude", &args(&["-p"]), "", "x");
        assert_eq!(argv.iter().filter(|a| *a == "--print").count(), 0);

        let argv = build_argv(
            Kind::Claude,
            "claude",
            &args(&["--output-format=json"]),
            "",
            "x",
        );
        assert!(!argv.iter().any(|a| a == "--output-format=stream-json"));
        assert!(!argv.iter().any(|a| a == "--include-partial-messages"));

        let argv = build_argv(Kind::Codex, "codex", &args(&["exec", "--json"]), "", "x");
        assert_eq!(argv, args(&["codex", "exec", "--json", "x"]));

        let argv = build_argv(Kind::Pi, "pi", &args(&["--mode", "text", "-p"]), "", "x");
        assert_eq!(argv, args(&["pi", "--mode", "text", "-p", "x"]));
    }

    #[test]
    fn the_prompt_is_always_the_final_argument() {
        for kind in [Kind::Claude, Kind::Codex, Kind::Opencode, Kind::Pi] {
            let argv = build_argv(kind, kind.default_bin(), &[], "opus-4.6", "the prompt");
            assert_eq!(argv.last().unwrap(), "the prompt");
        }
    }

    #[test]
    fn the_session_model_reaches_the_claude_argv_as_a_tier_alias() {
        let argv = build_argv(Kind::Claude, "claude", &[], "fable", "x");
        assert!(argv.iter().any(|a| a == "--model=fable"), "{argv:?}");
        // Versioned legacy ids collapse onto their alias.
        let argv = build_argv(Kind::Claude, "claude", &[], "opus-4.6", "x");
        assert!(argv.iter().any(|a| a == "--model=opus"), "{argv:?}");
        let argv = build_argv(Kind::Claude, "claude", &[], "haiku-4.5", "x");
        assert!(argv.iter().any(|a| a == "--model=haiku"), "{argv:?}");
        // Ids we don't recognize pass through untouched.
        let argv = build_argv(Kind::Claude, "claude", &[], "claude-custom-1", "x");
        assert!(argv.iter().any(|a| a == "--model=claude-custom-1"));
    }

    #[test]
    fn a_picked_pi_model_is_passed_as_provider_slash_id() {
        let argv = build_argv(Kind::Pi, "pi", &[], "anthropic/claude-fable-5", "x");
        let pos = argv.iter().position(|a| a == "--model").expect("--model");
        assert_eq!(argv[pos + 1], "anthropic/claude-fable-5");
        assert_eq!(argv.last().unwrap(), "x");
    }

    #[test]
    fn pi_model_listing_parses_the_catalog_table() {
        let fx = Fixture::new("list-models");
        let bin = fx.script(
            "printf '%s\\n' \
'provider      model                       context  max-out  thinking  images' \
'anthropic     claude-fable-5              1M       128K     yes       yes' \
'openai        gpt-5-codex                 400K     128K     yes       yes'",
        );
        let models = list_pi_models(&bin).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "anthropic/claude-fable-5");
        assert_eq!(models[0].label, "claude-fable-5");
        assert_eq!(models[0].description, "anthropic · 1M ctx · 128K out");
        assert_eq!(models[1].id, "openai/gpt-5-codex");

        let failing = fx.script("echo boom >&2\nexit 1");
        assert!(list_pi_models(&failing).is_err());
    }

    #[test]
    fn a_user_supplied_model_flag_is_not_duplicated() {
        let argv = build_argv(
            Kind::Claude,
            "claude",
            &args(&["--model=claude-x"]),
            "opus-4.6",
            "x",
        );
        assert_eq!(
            argv.iter().filter(|a| a.starts_with("--model")).count(),
            1
        );

        let argv = build_argv(Kind::Codex, "codex", &args(&["-m", "gpt-x"]), "o3", "x");
        assert!(!argv.iter().any(|a| a == "--model"));
    }

    #[test]
    fn placeholder_and_empty_models_add_no_flag() {
        // Single-entry backends store their backend name as the model id.
        for (kind, id) in [
            (Kind::Codex, "codex"),
            (Kind::Opencode, "opencode"),
            (Kind::Pi, "pi"),
        ] {
            let argv = build_argv(kind, kind.default_bin(), &[], id, "x");
            assert!(!argv.iter().any(|a| a.contains("--model")), "{argv:?}");
        }
        // Legacy/mock sessions may have an empty model.
        let argv = build_argv(Kind::Claude, "claude", &[], "", "x");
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
            let deadline = Instant::now() + Duration::from_secs(10);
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

    #[test]
    fn kind_names_round_trip() {
        for k in [Kind::Claude, Kind::Codex, Kind::Opencode, Kind::Pi] {
            assert_eq!(Kind::from_name(k.as_str()), Some(k));
            assert_eq!(k.default_bin(), k.as_str());
        }
        assert_eq!(Kind::from_name("nope"), None);
    }
}
