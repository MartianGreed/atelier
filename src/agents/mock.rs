//! A scripted backend used when a session's `backend` name matches no real
//! CLI. The deltas shape timestamps only — the script is appended immediately,
//! with no wall-clock pacing.

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;

use super::Backend;
use crate::clock::now_ms;
use crate::state::{LogEntry, LogKind, StateProvider};

struct Step {
    kind: LogKind,
    content: &'static str,
    meta: &'static str,
    delta_ms: i64,
}

const DEFAULT_SCRIPT: [Step; 4] = [
    Step {
        kind: LogKind::Reasoning,
        content: "Reading the request and looking for existing patterns.",
        meta: "",
        delta_ms: 800,
    },
    Step {
        kind: LogKind::Tool,
        content: "rg -n 'fn main' src/",
        meta: "search",
        delta_ms: 600,
    },
    Step {
        kind: LogKind::Agent,
        content: "Here's a first pass. Let me know if you want me to adjust scope or style.",
        meta: "assistant_message",
        delta_ms: 1200,
    },
    Step {
        kind: LogKind::Complete,
        content: "Turn complete.",
        meta: "task complete",
        delta_ms: 400,
    },
];

#[derive(Default)]
pub struct Adapter;

impl Adapter {
    pub fn new() -> Self {
        Self
    }
}

impl Backend for Adapter {
    fn name(&self) -> &str {
        "mock"
    }

    fn run_turn(
        &self,
        sp: Arc<dyn StateProvider>,
        session_id: &str,
        _prompt: &str,
        _cwd: Option<&Path>,
    ) -> Result<()> {
        run_scripted(sp.as_ref(), session_id, now_ms())
    }
}

/// Append the script with cumulative timestamp offsets from `now_ms`.
pub fn run_scripted(sp: &dyn StateProvider, session_id: &str, now_ms: i64) -> Result<()> {
    let mut at = now_ms;
    for step in DEFAULT_SCRIPT.iter() {
        at += step.delta_ms;
        sp.append_log(
            session_id,
            LogEntry::new(at, step.kind, step.content).with_meta(step.meta),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{JsonStore, Session, SessionStatus};

    fn store() -> (JsonStore, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "atelier-mock-{}-{}",
            std::process::id(),
            crate::clock::test_nonce()
        ));
        let store = JsonStore::open(&dir).unwrap();
        store
            .create_session(Session {
                id: "s1".into(),
                project_id: "x".into(),
                title: "t".into(),
                model: "opus-4.6".into(),
                backend: "mock".into(),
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
        (store, dir)
    }

    #[test]
    fn scripted_turn_appends_four_entries_with_cumulative_offsets() {
        let (store, dir) = store();
        run_scripted(&store, "s1", 1000).unwrap();
        let s = store.get_session("s1").unwrap().unwrap();
        assert_eq!(s.log.len(), 4);
        assert_eq!(s.log[0].kind, LogKind::Reasoning);
        assert_eq!(s.log[0].timestamp_ms, 1800);
        assert_eq!(s.log[1].kind, LogKind::Tool);
        assert_eq!(s.log[1].timestamp_ms, 2400);
        assert_eq!(s.log[2].kind, LogKind::Agent);
        assert_eq!(s.log[2].timestamp_ms, 3600);
        assert_eq!(s.log[3].kind, LogKind::Complete);
        assert_eq!(s.log[3].timestamp_ms, 4000);
        assert_eq!(s.log[3].content, "Turn complete.");
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_backend_is_named_mock() {
        assert_eq!(Adapter::new().name(), "mock");
    }
}
