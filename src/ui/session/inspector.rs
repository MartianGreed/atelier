//! The context inspector: what the agent is working on and how far along.
//!
//! Everything here is derived from the session log — no I/O. The Zig version
//! also shelled out to `git` from inside the draw path; that work belongs in a
//! background worker and is not part of this module.

use ratatui::style::Color;

use crate::state::{LogKind, Session};
use crate::theme::Palette;
use crate::ui::text::normalize_single_line;

const MAX_STEPS: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskStatus {
    Idle,
    Working,
    Complete,
    Canceled,
    Failed,
}

impl TaskStatus {
    pub fn display(self, p: &Palette) -> (&'static str, Color) {
        match self {
            TaskStatus::Idle => ("idle", p.dim),
            TaskStatus::Working => ("working", p.live),
            TaskStatus::Complete => ("complete", p.diff_add),
            TaskStatus::Canceled => ("canceled", p.muted),
            TaskStatus::Failed => ("failed", p.err),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TaskRecap {
    pub title: String,
    pub detail: String,
    pub status: TaskStatus,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StepStatus {
    Pending,
    Running,
    Done,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Step {
    pub text: String,
    pub status: StepStatus,
}

/// Strip a leading `/plan` so the inspector shows the task, not the command.
fn strip_plan_prefix(text: &str) -> &str {
    match crate::agents::plan_command_body(text) {
        Some(body) => body,
        None => text,
    }
}

pub fn compute_task_recap(session: &Session, busy: bool) -> TaskRecap {
    let latest_user = session
        .log
        .iter()
        .rev()
        .find(|e| e.kind == LogKind::User && !e.content.trim().is_empty());

    let Some(user) = latest_user else {
        return TaskRecap {
            title: "No task yet".into(),
            detail: "Start by sending a prompt".into(),
            status: TaskStatus::Idle,
        };
    };

    let stripped = strip_plan_prefix(&user.content);
    let first_line = stripped.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let title = {
        let t = normalize_single_line(first_line);
        if t.is_empty() {
            session.title.clone()
        } else {
            t
        }
    };

    TaskRecap {
        title,
        detail: latest_activity_detail(session, busy),
        status: task_status(session, busy),
    }
}

fn task_status(session: &Session, busy: bool) -> TaskStatus {
    if busy {
        return TaskStatus::Working;
    }
    // Walk back to the latest completion, stopping at the user's turn.
    for e in session.log.iter().rev() {
        match e.kind {
            LogKind::Complete => {
                if e.meta == "canceled" {
                    return TaskStatus::Canceled;
                }
                if e.meta.contains("fail") || e.meta.contains("error") {
                    return TaskStatus::Failed;
                }
                return TaskStatus::Complete;
            }
            LogKind::User => break,
            _ => {}
        }
    }
    match session.status {
        crate::state::SessionStatus::Failed => TaskStatus::Failed,
        crate::state::SessionStatus::Completed => TaskStatus::Complete,
        _ => TaskStatus::Idle,
    }
}

/// While busy, the most recent tool or reasoning line since the user's turn.
fn latest_activity_detail(session: &Session, busy: bool) -> String {
    if !busy {
        return String::new();
    }
    for e in session.log.iter().rev() {
        if e.kind == LogKind::User {
            break;
        }
        if matches!(e.kind, LogKind::Tool | LogKind::Reasoning) && !e.content.trim().is_empty() {
            let line = e.content.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
            return normalize_single_line(line);
        }
    }
    String::new()
}

/// Extract a step list, trying progressively weaker signals.
pub fn compute_steps(session: &Session, busy: bool) -> Vec<Step> {
    let start = session
        .log
        .iter()
        .rposition(|e| e.kind == LogKind::User)
        .map(|i| i + 1)
        .unwrap_or(0);
    let tail = &session.log[start..];

    let structured = structured_steps(tail);
    if !structured.is_empty() {
        return structured;
    }

    let agent_text = collect_agent_text(tail);
    let mut checklist = parse_checklist_steps(&agent_text);
    if !checklist.is_empty() {
        mark_first_pending_running(&mut checklist, busy);
        return checklist;
    }
    let mut numbered = parse_numbered_plan_steps(&agent_text);
    if !numbered.is_empty() {
        mark_first_pending_running(&mut numbered, busy);
        return numbered;
    }
    activity_steps(tail, busy)
}

/// Entries whose meta is `step:<status>`.
fn structured_steps(log: &[crate::state::LogEntry]) -> Vec<Step> {
    log.iter()
        .filter_map(|e| {
            let suffix = e.meta.strip_prefix("step:")?;
            Some(Step {
                text: normalize_single_line(&e.content),
                status: match suffix {
                    "done" => StepStatus::Done,
                    "running" => StepStatus::Running,
                    _ => StepStatus::Pending,
                },
            })
        })
        .take(MAX_STEPS)
        .collect()
}

fn collect_agent_text(log: &[crate::state::LogEntry]) -> String {
    let mut out = String::new();
    for e in log.iter().filter(|e| e.kind == LogKind::Agent) {
        if e.meta != crate::state::INLINE_STREAM_META && !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&e.content);
    }
    out
}

/// `- [x] done` / `1. [ ] pending`.
fn parse_checklist_steps(text: &str) -> Vec<Step> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        let rest = strip_list_marker(t);
        let Some(rest) = rest else { continue };
        let Some(body) = rest.strip_prefix('[') else {
            continue;
        };
        let mut chars = body.chars();
        let mark = chars.next().unwrap_or(' ');
        if chars.next() != Some(']') {
            continue;
        }
        let status = match mark {
            'x' | 'X' => StepStatus::Done,
            ' ' => StepStatus::Pending,
            _ => continue,
        };
        out.push(Step {
            text: normalize_single_line(&body[2..]),
            status,
        });
        if out.len() == MAX_STEPS {
            break;
        }
    }
    out
}

fn strip_list_marker(line: &str) -> Option<&str> {
    for prefix in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return Some(rest.trim_start());
        }
    }
    let digits: String = line.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = &line[digits.len()..];
    for prefix in [". ", ") "] {
        if let Some(r) = rest.strip_prefix(prefix) {
            return Some(r.trim_start());
        }
    }
    None
}

/// Items under a "Plan" / "Steps" / "Implementation" / "Approach" heading.
fn parse_numbered_plan_steps(text: &str) -> Vec<Step> {
    let mut out: Vec<Step> = Vec::new();
    let mut in_section = false;
    let mut in_fence = false;
    let mut seen_item = false;

    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if t.starts_with('#') {
            let heading = t
                .trim_start_matches('#')
                .trim()
                .trim_matches([' ', '\t', ':', '.', '-'])
                .to_lowercase();
            in_section = ["plan", "steps", "implementation", "approach"]
                .iter()
                .any(|k| heading.contains(k));
            seen_item = false;
            continue;
        }
        if !in_section {
            continue;
        }
        if t.is_empty() {
            if seen_item {
                break;
            }
            continue;
        }
        let Some(body) = strip_list_marker(t) else {
            if seen_item {
                break;
            }
            continue;
        };
        // Checklist items belong to the other parser.
        if body.starts_with('[') {
            continue;
        }
        seen_item = true;
        out.push(Step {
            text: normalize_single_line(body),
            status: StepStatus::Pending,
        });
        if out.len() == MAX_STEPS {
            break;
        }
    }
    out
}

/// Weakest signal: one done step per tool call.
fn activity_steps(log: &[crate::state::LogEntry], busy: bool) -> Vec<Step> {
    let mut out: Vec<Step> = log
        .iter()
        .filter(|e| e.kind == LogKind::Tool)
        .map(|e| Step {
            text: normalize_single_line(e.content.lines().next().unwrap_or("")),
            status: StepStatus::Done,
        })
        .take(MAX_STEPS)
        .collect();
    if busy {
        if let Some(last) = out.last_mut() {
            last.status = StepStatus::Running;
        }
    }
    out
}

fn mark_first_pending_running(steps: &mut [Step], busy: bool) {
    if !busy {
        return;
    }
    if let Some(s) = steps.iter_mut().find(|s| s.status == StepStatus::Pending) {
        s.status = StepStatus::Running;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{LogEntry, SessionStatus};

    fn session(log: Vec<LogEntry>) -> Session {
        Session {
            id: "s".into(),
            project_id: "p".into(),
            title: "fallback title".into(),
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
            log,
        }
    }

    #[test]
    fn an_empty_session_has_no_task() {
        let r = compute_task_recap(&session(vec![]), false);
        assert_eq!(r.title, "No task yet");
        assert_eq!(r.detail, "Start by sending a prompt");
        assert_eq!(r.status, TaskStatus::Idle);
    }

    #[test]
    fn the_recap_strips_plan_and_flattens_whitespace() {
        let s = session(vec![
            LogEntry::new(1, LogKind::User, "/plan  refactor   the\n auth layer"),
            LogEntry::new(2, LogKind::Tool, "read — src/auth.rs"),
        ]);
        let r = compute_task_recap(&s, true);
        assert_eq!(r.title, "refactor the");
        assert_eq!(r.detail, "read — src/auth.rs");
        assert_eq!(r.status, TaskStatus::Working);
    }

    #[test]
    fn status_reflects_the_latest_completion() {
        let done = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Complete, "Turn complete.").with_meta("task complete"),
        ]);
        assert_eq!(compute_task_recap(&done, false).status, TaskStatus::Complete);

        let canceled = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Complete, "Turn canceled.").with_meta("canceled"),
        ]);
        assert_eq!(
            compute_task_recap(&canceled, false).status,
            TaskStatus::Canceled
        );

        let failed = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Complete, "x").with_meta("failed"),
        ]);
        assert_eq!(compute_task_recap(&failed, false).status, TaskStatus::Failed);

        // The terminal entry a failed turn now writes: meta "error".
        let errored = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Agent, "claude exited with code 1").with_meta("error"),
            LogEntry::new(3, LogKind::Complete, "Turn failed.").with_meta("error"),
        ]);
        assert_eq!(compute_task_recap(&errored, false).status, TaskStatus::Failed);
    }

    #[test]
    fn busy_always_wins_over_a_stale_completion() {
        let s = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Complete, "done").with_meta("task complete"),
            LogEntry::new(3, LogKind::User, "again"),
        ]);
        assert_eq!(compute_task_recap(&s, true).status, TaskStatus::Working);
    }

    #[test]
    fn checklists_become_steps_with_the_first_pending_running() {
        let s = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(
                2,
                LogKind::Agent,
                "- [x] read the code\n- [ ] write the patch\n- [ ] run tests",
            ),
        ]);
        let steps = compute_steps(&s, true);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].status, StepStatus::Done);
        assert_eq!(steps[0].text, "read the code");
        assert_eq!(steps[1].status, StepStatus::Running);
        assert_eq!(steps[2].status, StepStatus::Pending);
    }

    #[test]
    fn numbered_checklists_are_recognized_too() {
        let s = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Agent, "1. [x] one\n2. [ ] two"),
        ]);
        let steps = compute_steps(&s, false);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].status, StepStatus::Done);
    }

    #[test]
    fn a_plan_heading_yields_its_list_items() {
        let s = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(
                2,
                LogKind::Agent,
                "Intro text\n\n## Plan\n1. first thing\n- second thing\n\nDone talking",
            ),
        ]);
        let steps = compute_steps(&s, false);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].text, "first thing");
        assert_eq!(steps[1].text, "second thing");
    }

    #[test]
    fn tool_calls_are_the_fallback_step_source() {
        let s = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Tool, "read — a.rs"),
            LogEntry::new(3, LogKind::Tool, "bash — cargo test"),
        ]);
        let steps = compute_steps(&s, true);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].status, StepStatus::Done);
        assert_eq!(steps[1].status, StepStatus::Running, "the latest is in flight");
    }

    #[test]
    fn structured_step_metadata_takes_priority() {
        let s = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Agent, "- [ ] ignored checklist"),
            LogEntry::new(3, LogKind::Agent, "explicit step").with_meta("step:done"),
        ]);
        let steps = compute_steps(&s, false);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].text, "explicit step");
        assert_eq!(steps[0].status, StepStatus::Done);
    }

    #[test]
    fn steps_only_come_from_the_current_turn() {
        let s = session(vec![
            LogEntry::new(1, LogKind::User, "first"),
            LogEntry::new(2, LogKind::Agent, "- [x] old step"),
            LogEntry::new(3, LogKind::User, "second"),
        ]);
        assert!(compute_steps(&s, false).is_empty());
    }

    #[test]
    fn steps_are_capped() {
        let many: String = (0..20).map(|i| format!("- [ ] step {i}\n")).collect();
        let s = session(vec![
            LogEntry::new(1, LogKind::User, "go"),
            LogEntry::new(2, LogKind::Agent, many),
        ]);
        assert_eq!(compute_steps(&s, false).len(), MAX_STEPS);
    }
}
