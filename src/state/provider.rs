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
}
