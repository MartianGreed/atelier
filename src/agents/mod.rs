//! Agent backends: the `Backend` trait, the app-level slash commands, and the
//! helpers that write turns into the session log.

pub mod cli;
pub mod mock;
pub mod parse;
pub mod registry;

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;

use crate::clock::now_ms;
use crate::state::{LogAttachment, LogEntry, LogKind, StateProvider};
use crate::ui::text::{trim_ascii_ws, trim_ascii_ws_start};

pub const PLAN_COMMAND: &str = "/plan";
pub const CLEAR_COMMAND: &str = "/clear";
pub const MODEL_COMMAND: &str = "/model";

/// Backend-agnostic planning instructions.
///
/// Deliberately not any agent's own "plan mode": the same wording must produce
/// comparable plans from claude, codex, opencode and pi.
pub const PLANNING_PROMPT_HEADER: &str = "\
Atelier planning request (universal for every agent backend).
Do not rely on any agent-specific planning mode or slash command.
Do not implement, mutate files, or execute the plan yet.
Produce a decision-complete implementation plan with:
- goal and scope
- proposed approach
- file-level changes
- edge cases and risks
- validation/tests
- open questions, if any
Wait for an explicit follow-up before starting implementation.

";

/// A coding-agent backend.
///
/// `run_turn` returns once the turn has been *initiated*, not completed —
/// implementations stream into the state provider from a worker thread.
pub trait Backend: Send + Sync {
    fn run_turn(
        &self,
        sp: Arc<dyn StateProvider>,
        session_id: &str,
        prompt: &str,
        cwd: Option<&Path>,
    ) -> Result<()>;

    fn name(&self) -> &str;

    /// Cancel the session's in-flight turn. Returns whether anything was
    /// actually cancelled.
    fn cancel_session(&self, _session_id: &str) -> bool {
        false
    }
}

/// Zig's `std.ascii.isWhitespace` set, which unlike Rust's includes `\x0b`.
fn is_zig_ascii_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// The body of an app-level `/plan` command, if this prompt is one.
///
/// `"/plan refactor auth"` → `Some("refactor auth")`; `"/plan"` → `Some("")`;
/// `"/planning ..."` and `"please /plan this"` → `None`.
pub fn plan_command_body(raw: &str) -> Option<&str> {
    let trimmed_left = trim_ascii_ws_start(raw);
    let rest = trimmed_left.strip_prefix(PLAN_COMMAND)?;
    match rest.as_bytes().first() {
        // `/planning` must not match.
        Some(&b) if !is_zig_ascii_whitespace(b) => None,
        None => Some(""),
        _ => Some(trim_ascii_ws(rest)),
    }
}

/// Is this prompt the app-level `/clear` command? Exact match only.
pub fn clear_command(raw: &str) -> bool {
    trim_ascii_ws(raw) == CLEAR_COMMAND
}

/// Is this prompt the app-level `/model` command? Exact match only.
pub fn model_command(raw: &str) -> bool {
    trim_ascii_ws(raw) == MODEL_COMMAND
}

/// Wrap a request in the universal planning instructions.
pub fn compose_planning_prompt(raw: &str) -> String {
    let mut out = String::with_capacity(PLANNING_PROMPT_HEADER.len() + raw.len() + 16);
    out.push_str(PLANNING_PROMPT_HEADER);
    out.push_str("\nUser request:\n");
    out.push_str(raw);
    out
}

/// Append the user's turn to the log. The caller does this, not the backend.
pub fn append_user_turn(
    sp: &dyn StateProvider,
    session_id: &str,
    content: &str,
    attachments: &[LogAttachment],
) -> Result<()> {
    sp.append_log(
        session_id,
        LogEntry::new(now_ms(), LogKind::User, content)
            .with_attachments(attachments.to_vec()),
    )
}

/// Append a backend line. Infallible by design — a failed log write must never
/// abort a turn that is already running.
pub fn append_agent_line(
    sp: &dyn StateProvider,
    session_id: &str,
    kind: LogKind,
    content: &str,
    meta: &str,
) {
    let entry = LogEntry::new(now_ms(), kind, content).with_meta(meta);
    if let Err(e) = sp.append_log(session_id, entry) {
        tracing::warn!("agent: appendLog failed: {e}");
    }
}

/// Append a parsed stream event, carrying any tool payload it captured.
///
/// A sibling of [`append_agent_line`] rather than a wider signature on it: the
/// other callers build lines by hand and have no event to hand over.
pub fn append_agent_event(sp: &dyn StateProvider, session_id: &str, event: &parse::StreamEvent) {
    let entry = LogEntry::new(now_ms(), event.kind, &event.text)
        .with_meta(&event.meta)
        .with_payload(&event.payload);
    if let Err(e) = sp.append_log(session_id, entry) {
        tracing::warn!("agent: appendLog failed: {e}");
    }
}

/// End a turn in failure: the error explanation, then the terminal entry.
///
/// Every dispatched turn must finish with a `Complete` entry whose meta records
/// the outcome — `"task complete"`, `"canceled"`, or `"error"`. Error paths
/// that skip the terminal entry leave the session reading as busy forever: the
/// spinner never stops and `/clear` is refused.
///
/// The `Complete` entry itself is hidden from the timeline; the user sees only
/// the error line. `detail` (an error message, an exit description) renders
/// beside the entry label; when empty, the meta falls back to `"error"` so the
/// line still styles as a failure.
pub fn append_turn_failure(sp: &dyn StateProvider, session_id: &str, content: &str, detail: &str) {
    let meta = if detail.is_empty() { "error" } else { detail };
    append_agent_line(sp, session_id, LogKind::Agent, content, meta);
    append_agent_line(sp, session_id, LogKind::Complete, "Turn failed.", "error");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_command_strips_only_the_app_level_slash_command() {
        assert_eq!(plan_command_body("/plan refactor auth"), Some("refactor auth"));
        assert_eq!(
            plan_command_body("  /plan\nrefactor auth  "),
            Some("refactor auth")
        );
        assert_eq!(plan_command_body("/plan"), Some(""));
        assert_eq!(plan_command_body("/planning refactor auth"), None);
        assert_eq!(plan_command_body("please /plan this"), None);
    }

    #[test]
    fn clear_command_accepts_only_the_exact_command() {
        assert!(clear_command("/clear"));
        assert!(clear_command("  /clear\n"));
        assert!(!clear_command("/clear history"));
        assert!(!clear_command("/clearer"));
        assert!(!clear_command("please /clear"));
    }

    #[test]
    fn model_command_accepts_only_the_exact_command() {
        assert!(model_command("/model"));
        assert!(model_command("  /model\n"));
        assert!(!model_command("/models"));
        assert!(!model_command("/model sonnet"));
        assert!(!model_command("please /model"));
    }

    #[test]
    fn compose_planning_prompt_uses_universal_instructions() {
        let out = compose_planning_prompt("refactor auth");
        assert!(out.contains("universal for every agent backend"));
        assert!(out.contains("Do not rely on any agent-specific planning mode"));
        assert!(out.contains("User request:\nrefactor auth"));
        // The header ends with a blank line, so there are three newlines before
        // the request marker.
        assert!(out.contains("implementation.\n\n\nUser request:"));
    }

    #[test]
    fn planning_header_is_verbatim() {
        assert!(PLANNING_PROMPT_HEADER.starts_with("Atelier planning request"));
        assert!(PLANNING_PROMPT_HEADER.ends_with("before starting implementation.\n\n"));
    }
}
