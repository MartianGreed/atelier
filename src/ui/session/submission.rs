//! Turning the composer's contents into what the backend receives.
//!
//! Two prompts come out of a submission: the `display_prompt` written to the
//! session log (what the user typed), and the `backend_prompt` actually sent
//! (the same text plus any attached context, and in plan mode the universal
//! planning preamble).

use std::path::Path;

use super::composer::take_prompt;
use super::{Attachment, PromptMode, State};
use crate::agents::{plan_command_body, PLANNING_PROMPT_HEADER};
use crate::state::{LogAttachment, LogAttachmentKind, StateProvider};
#[cfg(test)]
use crate::state::{LogKind, Session};
use crate::ui::session::timeline::{timeline_entries, timeline_label};

/// Cap on any single embedded attachment body.
const ATTACHMENT_BYTE_LIMIT: usize = 16 * 1024;
/// Cap on lines taken from a file attachment.
const ATTACHMENT_LINE_LIMIT: usize = 300;
/// How many timeline entries a session attachment carries.
const SESSION_ENTRY_LIMIT: usize = 20;

pub struct Submission {
    pub backend_prompt: String,
    pub display_prompt: String,
    pub attachments: Vec<LogAttachment>,
}

/// Drain the composer and build the submission.
///
/// `/plan <body>` is an app-level command: the body becomes the displayed
/// prompt and the backend gets the planning preamble even in build mode.
pub fn take_submission(
    state: &mut State,
    sp: &dyn StateProvider,
    project_root: Option<&Path>,
) -> Submission {
    let raw = take_prompt(state);
    let app_plan = plan_command_body(&raw).is_some();
    let display_prompt = match plan_command_body(&raw) {
        Some(body) => body.to_string(),
        None => raw.clone(),
    };

    let attachments = std::mem::take(&mut state.attachments);
    let summaries = summarize_log_attachments(&attachments);

    let context = render_attachment_blocks(&attachments, sp, project_root);
    let backend_prompt = if app_plan || state.prompt_mode == PromptMode::Plan {
        compose_planning_prompt(&display_prompt, &context)
    } else {
        compose_build_prompt(&display_prompt, &context)
    };

    state.close_overlay();

    Submission {
        backend_prompt,
        display_prompt,
        attachments: summaries,
    }
}

/// The chips recorded alongside the user's log entry.
pub fn summarize_log_attachments(attachments: &[Attachment]) -> Vec<LogAttachment> {
    attachments
        .iter()
        .map(|a| LogAttachment {
            kind: match a {
                Attachment::File { .. } => LogAttachmentKind::File,
                Attachment::Image { .. } => LogAttachmentKind::Image,
                Attachment::Session { .. } => LogAttachmentKind::Session,
            },
            label: a.display_label().to_string(),
        })
        .collect()
}

pub fn compose_build_prompt(raw: &str, context: &str) -> String {
    if context.is_empty() {
        return raw.to_string();
    }
    format!("Attached context:\n{context}\nUser request:\n{raw}")
}

pub fn compose_planning_prompt(raw: &str, context: &str) -> String {
    let mut out = String::from(PLANNING_PROMPT_HEADER);
    if !context.is_empty() {
        out.push_str("\nAttached context:\n");
        out.push_str(context);
    }
    out.push_str("\nUser request:\n");
    out.push_str(raw);
    out
}

fn render_attachment_blocks(
    attachments: &[Attachment],
    sp: &dyn StateProvider,
    project_root: Option<&Path>,
) -> String {
    let mut out = String::new();
    for a in attachments {
        match a {
            Attachment::File {
                relative_path,
                label: _,
            } => out.push_str(&file_block(relative_path, project_root)),
            Attachment::Image {
                absolute_path,
                label,
                format,
                width,
                height,
                size_bytes,
            } => {
                let size = if *width == 0 || *height == 0 {
                    "unknown".to_string()
                } else {
                    format!("{width}x{height}")
                };
                out.push_str(&format!(
                    "\n[Image] {label}\npath: {absolute_path}\nformat: {}\nsize: {size}\nbytes: {}\n",
                    format.label(),
                    format_bytes(*size_bytes)
                ));
            }
            Attachment::Session { session_id, label } => {
                out.push_str(&session_block(session_id, label, sp))
            }
        }
    }
    out
}

fn file_block(relative_path: &str, project_root: Option<&Path>) -> String {
    let mut out = format!("\n[File] {relative_path}\n```text\n");
    let Some(root) = project_root else {
        out.push_str("(project path unavailable)\n```\n");
        return out;
    };
    match std::fs::read_to_string(root.join(relative_path)) {
        Err(e) => {
            out.push_str(&format!("(failed to read file: {e})\n```\n"));
        }
        Ok(text) => {
            let (body, truncated) = clip_file_preview(&text);
            out.push_str(body);
            if truncated {
                out.push_str("\n[truncated]");
            }
            out.push_str("\n```\n");
        }
    }
    out
}

/// Clip a file preview to the byte and line budgets.
fn clip_file_preview(text: &str) -> (&str, bool) {
    let mut end = text.len();
    let mut truncated = false;
    if end > ATTACHMENT_BYTE_LIMIT {
        // Back off to a char boundary.
        end = ATTACHMENT_BYTE_LIMIT;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        truncated = true;
    }
    let clipped = &text[..end];
    if let Some((idx, _)) = clipped
        .char_indices()
        .filter(|(_, c)| *c == '\n')
        .nth(ATTACHMENT_LINE_LIMIT - 1)
    {
        return (&clipped[..idx], true);
    }
    (clipped, truncated)
}

fn session_block(session_id: &str, label: &str, sp: &dyn StateProvider) -> String {
    let mut out = format!("\n[Session] {label}\n```text\n");
    let Ok(Some(session)) = sp.get_session(session_id) else {
        out.push_str("(session unavailable)\n```\n");
        return out;
    };

    let entries = timeline_entries(&session.log, &[], 0);
    let dropped = entries.len().saturating_sub(SESSION_ENTRY_LIMIT);
    let tail = &entries[dropped..];

    let mut truncated = dropped > 0;
    let mut used = 0usize;
    for e in tail {
        let line = format!(
            "{}: {}\n",
            timeline_label(e.kind, &session.backend),
            e.content
        );
        if used + line.len() > ATTACHMENT_BYTE_LIMIT {
            truncated = true;
            break;
        }
        used += line.len();
        out.push_str(&line);
    }
    if truncated {
        out.push_str("[truncated]\n");
    }
    out.push_str("```\n");
    out
}

/// `B`, `KB`, `MB`, `GB` — whole numbers for bytes, one decimal above.
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    if b < KB * KB {
        return format!("{:.1} KB", b / KB);
    }
    if b < KB * KB * KB {
        return format!("{:.1} MB", b / (KB * KB));
    }
    format!("{:.1} GB", b / (KB * KB * KB))
}

/// Is a submission worth dispatching at all?
pub fn is_dispatchable(display_prompt: &str, attachments: &[LogAttachment]) -> bool {
    !crate::ui::text::trim_ascii_ws(display_prompt).is_empty() || !attachments.is_empty()
}

/// Rebuild the session's timeline label list — used by the session attachment
/// block and exposed for tests.
#[cfg(test)]
fn session_transcript(session: &Session) -> Vec<String> {
    timeline_entries(&session.log, &[], 0)
        .iter()
        .map(|e| format!("{}: {}", timeline_label(e.kind, &session.backend), e.content))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{JsonStore, LogEntry, SessionStatus};
    use crate::ui::session::ImageFormat;

    struct NoStore;
    impl StateProvider for NoStore {
        fn list_projects(&self) -> anyhow::Result<Vec<crate::state::Project>> {
            Ok(vec![])
        }
        fn list_sessions(&self, _: Option<&str>) -> anyhow::Result<Vec<Session>> {
            Ok(vec![])
        }
        fn get_session(&self, _: &str) -> anyhow::Result<Option<Session>> {
            Ok(None)
        }
        fn upsert_project(&self, _: crate::state::Project) -> anyhow::Result<()> {
            Ok(())
        }
        fn create_session(&self, _: Session) -> anyhow::Result<()> {
            Ok(())
        }
        fn delete_session(&self, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        fn append_log(&self, _: &str, _: LogEntry) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn state_with(prompt: &str) -> State {
        let mut s = State::new();
        s.prompt.insert_at_cursor(prompt);
        s
    }

    #[test]
    fn a_plain_prompt_passes_through_untouched() {
        let mut s = state_with("refactor auth");
        let out = take_submission(&mut s, &NoStore, None);
        assert_eq!(out.display_prompt, "refactor auth");
        assert_eq!(out.backend_prompt, "refactor auth");
        assert!(out.attachments.is_empty());
    }

    #[test]
    fn slash_plan_strips_the_command_and_adds_the_preamble() {
        let mut s = state_with("/plan refactor auth");
        let out = take_submission(&mut s, &NoStore, None);
        assert_eq!(out.display_prompt, "refactor auth");
        assert!(out.backend_prompt.contains("universal for every agent backend"));
        assert!(out.backend_prompt.contains("User request:\nrefactor auth"));
        // The raw command never reaches the backend.
        assert!(!out.backend_prompt.contains("/plan refactor auth"));
    }

    #[test]
    fn plan_mode_adds_the_preamble_without_a_slash_command() {
        let mut s = state_with("refactor auth");
        s.prompt_mode = PromptMode::Plan;
        let out = take_submission(&mut s, &NoStore, None);
        assert_eq!(out.display_prompt, "refactor auth");
        assert!(out.backend_prompt.starts_with("Atelier planning request"));
    }

    #[test]
    fn image_attachments_are_described_not_embedded() {
        let mut s = state_with("count these");
        s.append_attachment(Attachment::Image {
            absolute_path: "/tmp/shots/screen.png".into(),
            label: "shots/screen.png".into(),
            format: ImageFormat::Png,
            width: 800,
            height: 600,
            size_bytes: 20_480,
        });
        let out = take_submission(&mut s, &NoStore, None);

        assert_eq!(out.display_prompt, "count these");
        assert!(out.backend_prompt.contains("Attached context:"));
        assert!(out.backend_prompt.contains("[Image] shots/screen.png"));
        assert!(out.backend_prompt.contains("path: /tmp/shots/screen.png"));
        assert!(out.backend_prompt.contains("format: PNG"));
        assert!(out.backend_prompt.contains("size: 800x600"));
        assert!(out.backend_prompt.contains("bytes: 20.0 KB"));
        assert!(out.backend_prompt.ends_with("User request:\ncount these"));

        // The log records one image chip, labelled by basename.
        assert_eq!(out.attachments.len(), 1);
        assert_eq!(out.attachments[0].kind, LogAttachmentKind::Image);
        assert_eq!(out.attachments[0].label, "screen.png");
        // And the composer's attachments are consumed.
        assert!(s.attachments.is_empty());
    }

    #[test]
    fn images_of_unknown_dimensions_say_so() {
        let mut s = state_with("look");
        s.append_attachment(Attachment::Image {
            absolute_path: "/tmp/a.gif".into(),
            label: "a.gif".into(),
            format: ImageFormat::Gif,
            width: 0,
            height: 0,
            size_bytes: 12,
        });
        let out = take_submission(&mut s, &NoStore, None);
        assert!(out.backend_prompt.contains("size: unknown"));
        assert!(out.backend_prompt.contains("bytes: 12 B"));
    }

    #[test]
    fn file_attachments_embed_their_contents() {
        let dir = std::env::temp_dir().join(format!(
            "atelier-sub-{}-{}",
            std::process::id(),
            crate::clock::test_nonce()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn main() {}\n").unwrap();

        let mut s = state_with("explain");
        s.append_attachment(Attachment::File {
            relative_path: "a.rs".into(),
            label: "a.rs".into(),
        });
        let out = take_submission(&mut s, &NoStore, Some(&dir));
        assert!(out.backend_prompt.contains("[File] a.rs"));
        assert!(out.backend_prompt.contains("fn main() {}"));
        assert_eq!(out.attachments[0].kind, LogAttachmentKind::File);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_file_reports_rather_than_failing_the_turn() {
        let mut s = state_with("explain");
        s.append_attachment(Attachment::File {
            relative_path: "definitely-missing.rs".into(),
            label: "definitely-missing.rs".into(),
        });
        let out = take_submission(&mut s, &NoStore, Some(Path::new("/tmp")));
        assert!(out.backend_prompt.contains("failed to read file"));
    }

    #[test]
    fn a_file_without_a_project_root_says_so() {
        let mut s = state_with("explain");
        s.append_attachment(Attachment::File {
            relative_path: "a.rs".into(),
            label: "a.rs".into(),
        });
        let out = take_submission(&mut s, &NoStore, None);
        assert!(out.backend_prompt.contains("(project path unavailable)"));
    }

    #[test]
    fn session_attachments_embed_a_transcript_tail() {
        let dir = std::env::temp_dir().join(format!(
            "atelier-sub-sess-{}-{}",
            std::process::id(),
            crate::clock::test_nonce()
        ));
        let store = JsonStore::open(&dir).unwrap();
        let mut other = Session {
            id: "s-other".into(),
            project_id: "x".into(),
            title: "other".into(),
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
            log: vec![],
        };
        for i in 0..30 {
            other
                .log
                .push(LogEntry::new(i, LogKind::User, format!("message {i}")));
        }
        store.create_session(other).unwrap();

        let mut s = state_with("compare");
        s.append_attachment(Attachment::Session {
            session_id: "s-other".into(),
            label: "other session".into(),
        });
        let out = take_submission(&mut s, &store, None);

        assert!(out.backend_prompt.contains("[Session] other session"));
        assert!(out.backend_prompt.contains("YOU: message 29"));
        // Only the tail survives, and the drop is announced.
        assert!(!out.backend_prompt.contains("message 0\n"));
        assert!(out.backend_prompt.contains("[truncated]"));
        assert_eq!(out.attachments[0].kind, LogAttachmentKind::Session);

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_session_attachment_degrades_gracefully() {
        let mut s = state_with("compare");
        s.append_attachment(Attachment::Session {
            session_id: "nope".into(),
            label: "gone".into(),
        });
        let out = take_submission(&mut s, &NoStore, None);
        assert!(out.backend_prompt.contains("(session unavailable)"));
    }

    #[test]
    fn file_previews_are_clipped_by_line_and_byte_budgets() {
        let many_lines: String = (0..400).map(|i| format!("line {i}\n")).collect();
        let (body, truncated) = clip_file_preview(&many_lines);
        assert!(truncated);
        assert_eq!(body.lines().count(), ATTACHMENT_LINE_LIMIT);

        let huge = "x".repeat(ATTACHMENT_BYTE_LIMIT * 2);
        let (body, truncated) = clip_file_preview(&huge);
        assert!(truncated);
        assert!(body.len() <= ATTACHMENT_BYTE_LIMIT);

        let small = "just a bit\n";
        let (body, truncated) = clip_file_preview(small);
        assert!(!truncated);
        assert_eq!(body, small);
    }

    #[test]
    fn byte_sizes_are_human_readable() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(20_480), "20.0 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn dispatchability_needs_text_or_an_attachment() {
        assert!(!is_dispatchable("   \n ", &[]));
        assert!(is_dispatchable("hi", &[]));
        assert!(is_dispatchable(
            "  ",
            &[LogAttachment {
                kind: LogAttachmentKind::Image,
                label: "a.png".into()
            }]
        ));
    }

    #[test]
    fn the_transcript_helper_labels_by_backend() {
        let s = Session {
            id: "s".into(),
            project_id: "p".into(),
            title: "t".into(),
            model: "m".into(),
            backend: "codex".into(),
            branch: "main".into(),
            status: SessionStatus::Running,
            status_text: String::new(),
            progress: 0.0,
            started_at_ms: 0,
            updated_at_ms: 0,
            tokens: 0,
            backend_session_id: String::new(),
            log: vec![
                LogEntry::new(1, LogKind::User, "ask"),
                LogEntry::new(2, LogKind::Agent, "reply"),
            ],
        };
        assert_eq!(
            session_transcript(&s),
            vec!["YOU: ask".to_string(), "codex: reply".to_string()]
        );
    }
}
