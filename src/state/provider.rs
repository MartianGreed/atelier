//! The state-provider interface.
//!
//! The Zig version was a hand-rolled vtable whose every read took an arena
//! allocator; here it is a plain trait returning owned values. Implementations
//! must be `Send + Sync` because agent worker threads append to the log
//! concurrently with the UI thread reading it.

use anyhow::Result;

use super::{LogEntry, Project, Session};

pub trait StateProvider: Send + Sync {
    fn list_projects(&self) -> Result<Vec<Project>>;
    fn list_sessions(&self, project_id: Option<&str>) -> Result<Vec<Session>>;
    fn get_session(&self, id: &str) -> Result<Option<Session>>;
    fn upsert_project(&self, project: Project) -> Result<()>;
    fn create_session(&self, session: Session) -> Result<()>;
    fn delete_session(&self, session_id: &str) -> Result<()>;
    fn append_log(&self, session_id: &str, entry: LogEntry) -> Result<()>;

    /// Record the backend's own conversation id for this session.
    ///
    /// On the trait rather than inherent to the store because agent workers
    /// hold an `Arc<dyn StateProvider>` and would otherwise be able to write
    /// nothing but log entries. Defaulted so read-only test doubles need no
    /// change. Implementations must ignore an unchanged id: opencode and
    /// claude stamp theirs on every line, and a store write per line would
    /// wake the writer and redraw the UI for nothing.
    fn set_backend_session(&self, _session_id: &str, _backend_session_id: &str) -> Result<()> {
        Ok(())
    }

    /// Fold a turn's token usage into the session's running total.
    ///
    /// `cumulative` means the backend reported a total for the whole
    /// conversation rather than this turn, in which case the larger of the two
    /// wins instead of the two being added.
    fn add_tokens(&self, _session_id: &str, _tokens: u64, _cumulative: bool) -> Result<()> {
        Ok(())
    }
}
