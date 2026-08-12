//! Domain types and the state-provider interface.
//!
//! Field order and names match the Zig structs exactly so that
//! `~/.atelier/sessions/*.json` stays readable by either build.

pub mod flex;
pub mod json;
pub mod provider;

use serde::{Deserialize, Serialize};

pub use json::JsonStore;
pub use provider::StateProvider;

/// Sentinel meta marking a streamed token/delta. Adjacent entries carrying it
/// are concatenated with no separator, both on append and on read.
pub const INLINE_STREAM_META: &str = "stream_chunk";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectStatus {
    Active,
    Idle,
    Archived,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Running,
    Paused,
    Completed,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogKind {
    User,
    Agent,
    Reasoning,
    Tool,
    Complete,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogAttachmentKind {
    File,
    Image,
    Session,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct LogAttachment {
    pub kind: LogAttachmentKind,
    #[serde(default, deserialize_with = "flex::string")]
    pub label: String,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Project {
    #[serde(default, deserialize_with = "flex::string")]
    pub id: String,
    #[serde(default, deserialize_with = "flex::string")]
    pub name: String,
    #[serde(default, deserialize_with = "flex::string")]
    pub path: String,
    pub status: ProjectStatus,
    pub active_sessions: u32,
    pub archived_sessions: u32,
    pub touched_at_ms: i64,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct LogEntry {
    pub timestamp_ms: i64,
    pub kind: LogKind,
    #[serde(default, deserialize_with = "flex::string")]
    pub content: String,
    #[serde(default, deserialize_with = "flex::string")]
    pub meta: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<LogAttachment>,
    /// A file-mutating tool call's raw input JSON, kept only so the timeline can
    /// expand the row into a code block or a diff.
    ///
    /// `skip`, not `skip_serializing_if`: session files must stay byte-identical
    /// to what earlier builds wrote, and a reopened session legitimately falls
    /// back to the collapsed one-line tool row. The store is in-memory
    /// authoritative and never re-reads a session it has open, so this survives
    /// for the life of the process — which is exactly as long as it is needed.
    #[serde(skip)]
    pub payload: String,
}

impl LogEntry {
    pub fn new(timestamp_ms: i64, kind: LogKind, content: impl Into<String>) -> Self {
        Self {
            timestamp_ms,
            kind,
            content: content.into(),
            meta: String::new(),
            attachments: Vec::new(),
            payload: String::new(),
        }
    }

    pub fn with_meta(mut self, meta: impl Into<String>) -> Self {
        self.meta = meta.into();
        self
    }

    pub fn with_payload(mut self, payload: impl Into<String>) -> Self {
        self.payload = payload.into();
        self
    }

    pub fn with_attachments(mut self, attachments: Vec<LogAttachment>) -> Self {
        self.attachments = attachments;
        self
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Session {
    #[serde(default, deserialize_with = "flex::string")]
    pub id: String,
    #[serde(default, deserialize_with = "flex::string")]
    pub project_id: String,
    #[serde(default, deserialize_with = "flex::string")]
    pub title: String,
    #[serde(default, deserialize_with = "flex::string")]
    pub model: String,
    #[serde(default, deserialize_with = "flex::string")]
    pub backend: String,
    #[serde(default, deserialize_with = "flex::string")]
    pub branch: String,
    pub status: SessionStatus,
    #[serde(default, deserialize_with = "flex::string")]
    pub status_text: String,
    pub progress: f32,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
    pub tokens: u64,
    /// The backend's own id for this conversation, replayed on the next turn so
    /// the agent continues rather than starting cold. Empty until the first
    /// turn reports one, and cleared by `/clear` so a cleared session also
    /// clears the agent's memory of it.
    ///
    /// Appended after the Zig-era fields rather than beside `backend` so every
    /// pre-existing field keeps its position, and skipped when empty so files
    /// for sessions that never resumed stay byte-identical.
    #[serde(
        default,
        deserialize_with = "flex::string",
        skip_serializing_if = "String::is_empty"
    )]
    pub backend_session_id: String,
    #[serde(default)]
    pub log: Vec<LogEntry>,
}

/// Ordering for session lists.
///
/// Deliberately keyed on `started_at_ms`, **not** `updated_at_ms`: the latter
/// changes on every appended log line, which would make an agent jump to the
/// top of the list the moment the user sends a request. Creation time is
/// stable; project/id tie-breakers make the result deterministic regardless of
/// filesystem iteration order.
pub fn session_list_cmp(x: &Session, y: &Session) -> std::cmp::Ordering {
    y.started_at_ms
        .cmp(&x.started_at_ms)
        .then_with(|| x.project_id.cmp(&y.project_id))
        .then_with(|| x.id.cmp(&y.id))
}

/// May these two adjacent entries be merged into one?
pub fn can_coalesce(left: &LogEntry, right: &LogEntry) -> bool {
    left.kind == right.kind
        && left.meta == INLINE_STREAM_META
        && right.meta == INLINE_STREAM_META
        && left.attachments.is_empty()
        && right.attachments.is_empty()
}

/// Does `entry` merely restate text the turn already streamed?
///
/// Backends stream a reply token by token and then repeat it whole in their
/// terminal event — claude's `result`, and the same shape elsewhere. Rendering
/// both prints the answer twice, so the summary is dropped in favour of the
/// streamed text, which arrived first and is what the user watched appear.
///
/// Deliberately narrow: only a *non-streamed* agent entry is ever dropped, and
/// only when the streamed tail already ends with it, so two genuinely distinct
/// messages, tool lines and attachments are untouched.
pub fn restates_streamed_text(last: &LogEntry, entry: &LogEntry) -> bool {
    let repeated = entry.content.trim();
    last.kind == LogKind::Agent
        && entry.kind == LogKind::Agent
        && last.meta == INLINE_STREAM_META
        && entry.meta != INLINE_STREAM_META
        && entry.attachments.is_empty()
        && !repeated.is_empty()
        && last.content.trim_end().ends_with(repeated)
}

/// Append `entry`, merging it into the tail when both are stream chunks and
/// dropping it when it only repeats what was streamed.
pub fn append_log_entry(log: &mut Vec<LogEntry>, entry: LogEntry) {
    if let Some(last) = log.last_mut() {
        if can_coalesce(last, &entry) {
            last.content.push_str(&entry.content);
            last.timestamp_ms = entry.timestamp_ms;
            return;
        }
        if restates_streamed_text(last, &entry) {
            return;
        }
    }
    log.push(entry);
}

/// Collapse every run of adjacent stream chunks. Applied on read so historical
/// logs written one-token-per-entry render as single messages.
pub fn compact_log(log: Vec<LogEntry>) -> Vec<LogEntry> {
    let mut out: Vec<LogEntry> = Vec::with_capacity(log.len());
    for entry in log {
        append_log_entry(&mut out, entry);
    }
    out
}

/// Aggregate the derived project list from the sessions on disk.
///
/// Projects are not stored: `~/.atelier/projects.json` is legacy metadata and
/// is ignored for the UI.
pub fn derive_projects(sessions: &[Session]) -> Vec<Project> {
    struct Agg {
        id: String,
        running_or_paused: u32,
        archived: u32,
        touched_at_ms: i64,
    }
    let mut aggs: Vec<Agg> = Vec::new();
    for s in sessions {
        let idx = match aggs.iter().position(|a| a.id == s.project_id) {
            Some(i) => i,
            None => {
                aggs.push(Agg {
                    id: s.project_id.clone(),
                    running_or_paused: 0,
                    archived: 0,
                    touched_at_ms: 0,
                });
                aggs.len() - 1
            }
        };
        let agg = &mut aggs[idx];
        match s.status {
            SessionStatus::Running | SessionStatus::Paused => agg.running_or_paused += 1,
            SessionStatus::Completed | SessionStatus::Failed => agg.archived += 1,
        }
        agg.touched_at_ms = agg.touched_at_ms.max(s.updated_at_ms);
    }

    let mut projects: Vec<Project> = aggs
        .into_iter()
        .map(|agg| {
            let (name, path) = derive_project_display(&agg.id);
            Project {
                id: agg.id,
                name,
                path,
                status: if agg.running_or_paused > 0 {
                    ProjectStatus::Active
                } else {
                    ProjectStatus::Archived
                },
                active_sessions: agg.running_or_paused,
                archived_sessions: agg.archived,
                touched_at_ms: agg.touched_at_ms,
            }
        })
        .collect();
    projects.sort_by(|a, b| b.touched_at_ms.cmp(&a.touched_at_ms));
    projects
}

fn derive_project_display(id: &str) -> (String, String) {
    if !looks_like_path(id) {
        return (id.to_string(), String::new());
    }
    let trimmed = id.trim_end_matches('/');
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let name = if base.is_empty() { trimmed } else { base };
    (name.to_string(), id.to_string())
}

fn looks_like_path(id: &str) -> bool {
    id.starts_with("~/")
        || id.starts_with("./")
        || id.starts_with("../")
        || id.starts_with('/')
        || id.contains('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_payloads_are_never_written_to_disk() {
        // The byte-compatibility contract: a session file written by this build
        // must stay readable by, and identical to, what earlier builds wrote.
        let entry = LogEntry::new(1, LogKind::Tool, "Write — a.rs")
            .with_meta("tool_use")
            .with_payload(r#"{"content":"fn main() {}"}"#);
        let json = serde_json::to_string(&entry).unwrap();
        assert!(!json.contains("payload"), "leaked into {json}");
        assert!(!json.contains("fn main"));

        let back: LogEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back.content, "Write — a.rs", "the row still reloads");
        assert!(back.payload.is_empty(), "reopened sessions collapse");
    }

    fn session(id: &str, project: &str, started: i64, status: SessionStatus) -> Session {
        Session {
            id: id.into(),
            project_id: project.into(),
            title: format!("{project} — {id}"),
            model: "opus-4.6".into(),
            backend: "mock".into(),
            branch: "main".into(),
            status,
            status_text: String::new(),
            progress: 0.0,
            started_at_ms: started,
            updated_at_ms: started,
            tokens: 0,
            backend_session_id: String::new(),
            log: Vec::new(),
        }
    }

    #[test]
    fn sessions_sort_newest_first_by_start_time() {
        let mut v = [
            session("older", "x", 10, SessionStatus::Running),
            session("newer", "x", 20, SessionStatus::Running),
        ];
        // Updating the older session must not reorder the list.
        v[0].updated_at_ms = 999;
        v.sort_by(session_list_cmp);
        assert_eq!(v[0].id, "newer");
        assert_eq!(v[1].id, "older");
    }

    #[test]
    fn stream_chunks_coalesce_without_a_separator() {
        let mut log = Vec::new();
        append_log_entry(
            &mut log,
            LogEntry::new(1, LogKind::Agent, "hel").with_meta(INLINE_STREAM_META),
        );
        append_log_entry(
            &mut log,
            LogEntry::new(2, LogKind::Agent, "lo").with_meta(INLINE_STREAM_META),
        );
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].content, "hello");
        assert_eq!(log[0].timestamp_ms, 2);
    }

    #[test]
    fn a_summary_repeating_the_streamed_reply_is_dropped() {
        // Streaming stays: the deltas render as they arrive. What must not
        // happen is the terminal event reprinting the whole answer under them.
        let mut log = Vec::new();
        for (t, chunk) in [(1, "I'm here — what would "), (2, "you like me to work on?")] {
            append_log_entry(
                &mut log,
                LogEntry::new(t, LogKind::Agent, chunk).with_meta(INLINE_STREAM_META),
            );
        }
        append_log_entry(
            &mut log,
            LogEntry::new(3, LogKind::Agent, "I'm here — what would you like me to work on?"),
        );
        assert_eq!(log.len(), 1, "the reply printed twice: {log:#?}");
        assert_eq!(log[0].content, "I'm here — what would you like me to work on?");

        // Surrounding whitespace differences still count as a repeat.
        append_log_entry(
            &mut log,
            LogEntry::new(4, LogKind::Agent, "  you like me to work on?\n").with_meta("error"),
        );
        assert_eq!(log.len(), 1);
    }

    #[test]
    fn a_summary_that_says_something_new_is_kept() {
        let mut log = Vec::new();
        append_log_entry(
            &mut log,
            LogEntry::new(1, LogKind::Agent, "partial answer").with_meta(INLINE_STREAM_META),
        );
        // A real failure reason is not a repeat, so it survives.
        append_log_entry(
            &mut log,
            LogEntry::new(2, LogKind::Agent, "Credit balance is too low").with_meta("error"),
        );
        assert_eq!(log.len(), 2);

        // Neither is a tool line that happens to echo the text...
        append_log_entry(&mut log, LogEntry::new(3, LogKind::Tool, "partial answer"));
        // ...nor two identical streamed runs separated by one.
        append_log_entry(
            &mut log,
            LogEntry::new(4, LogKind::Agent, "partial answer").with_meta(INLINE_STREAM_META),
        );
        assert_eq!(log.len(), 4);
    }

    #[test]
    fn non_chunk_entries_never_coalesce() {
        let mut log = Vec::new();
        append_log_entry(&mut log, LogEntry::new(1, LogKind::Agent, "a"));
        append_log_entry(&mut log, LogEntry::new(2, LogKind::Agent, "b"));
        assert_eq!(log.len(), 2);
    }

    #[test]
    fn attachments_block_coalescing() {
        let mut log = Vec::new();
        append_log_entry(
            &mut log,
            LogEntry::new(1, LogKind::Agent, "a")
                .with_meta(INLINE_STREAM_META)
                .with_attachments(vec![LogAttachment {
                    kind: LogAttachmentKind::Image,
                    label: "x.png".into(),
                }]),
        );
        append_log_entry(
            &mut log,
            LogEntry::new(2, LogKind::Agent, "b").with_meta(INLINE_STREAM_META),
        );
        assert_eq!(log.len(), 2);
    }

    #[test]
    fn projects_are_derived_from_sessions() {
        let sessions = vec![
            session("t1", "~/workspace/atelier", 10, SessionStatus::Running),
            session("t2", "~/workspace/atelier", 30, SessionStatus::Completed),
            session("t3", "scratch", 50, SessionStatus::Running),
        ];
        let projects = derive_projects(&sessions);
        assert_eq!(projects.len(), 2);
        // Sorted by touched_at desc; t3 has the highest updated_at.
        assert_eq!(projects[0].id, "scratch");
        assert_eq!(projects[0].path, "");
        assert_eq!(projects[1].name, "atelier");
        assert_eq!(projects[1].path, "~/workspace/atelier");
        assert_eq!(projects[1].active_sessions, 1);
        assert_eq!(projects[1].archived_sessions, 1);
    }

    #[test]
    fn looks_like_path_distinguishes_slugs() {
        assert!(!looks_like_path("scratch"));
        assert!(!looks_like_path("dojo"));
        assert!(looks_like_path("~/workspace/atelier"));
        assert!(looks_like_path("/tmp/atelier"));
        assert!(looks_like_path("workspace/atelier"));
    }

    #[test]
    fn session_json_matches_the_zig_field_shape() {
        let s = session("t1", "dojo", 1, SessionStatus::Running);
        let text = serde_json::to_string_pretty(&s).unwrap();
        assert!(text.starts_with("{\n  \"id\": \"t1\","), "{text}");
        assert!(text.contains("\"status\": \"running\""));
        assert!(text.contains("\"log\": []"));
        // A session that never resumed adds no key, so its file is unchanged
        // from what an older build would have written.
        assert!(!text.contains("backend_session_id"), "{text}");
    }

    #[test]
    fn a_recorded_backend_session_id_round_trips() {
        let mut s = session("t1", "dojo", 1, SessionStatus::Running);
        s.backend_session_id = "019ff05e-8a82".into();
        let text = serde_json::to_string_pretty(&s).unwrap();
        // Appended after `tokens`, so every Zig-era field keeps its position.
        let tokens_at = text.find("\"tokens\"").unwrap();
        let id_at = text.find("\"backend_session_id\"").unwrap();
        let log_at = text.find("\"log\"").unwrap();
        assert!(tokens_at < id_at && id_at < log_at, "{text}");

        let back: Session = serde_json::from_str(&text).unwrap();
        assert_eq!(back.backend_session_id, "019ff05e-8a82");
    }

    #[test]
    fn legacy_sessions_without_a_backend_session_id_still_parse() {
        // A missing key on a field without `#[serde(default)]` fails the whole
        // document, and json.rs drops unreadable session files silently — so
        // this is the guard against every pre-upgrade session vanishing.
        let raw = r#"{"id":"t1","project_id":"dojo","title":"t","model":"opus","backend":"claude","branch":"main","status":"running","status_text":"","progress":0.0,"started_at_ms":1,"updated_at_ms":1,"tokens":0}"#;
        let s: Session = serde_json::from_str(raw).unwrap();
        assert_eq!(s.backend_session_id, "");
        assert!(s.log.is_empty());
    }

    #[test]
    fn legacy_entries_without_meta_or_attachments_still_parse() {
        let raw = r#"{"timestamp_ms":1,"kind":"user","content":"hi"}"#;
        let e: LogEntry = serde_json::from_str(raw).unwrap();
        assert_eq!(e.meta, "");
        assert!(e.attachments.is_empty());
    }
}
