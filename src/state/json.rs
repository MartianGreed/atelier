//! JSON-file backed store: one `~/.atelier/sessions/<id>.json` per session.
//!
//! The Zig provider re-read and rewrote a session's entire JSON document on
//! *every* `appendLog`, which is O(n²) I/O over a streaming turn — and the
//! render loop then re-read every file once per frame. Here the sessions live
//! in memory and a background writer flushes dirty ones on a short debounce.
//! The on-disk format is unchanged, so either build can read the other's files.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};

use super::{
    append_log_entry, compact_log, derive_projects, session_list_cmp, LogEntry, Project, Session,
    StateProvider,
};

const FLUSH_INTERVAL: Duration = Duration::from_millis(150);

const SEEDED_PROJECT_IDS: &[&str] = &["sqlv", "dojo", "pencil", "atelier-cli"];
const SEEDED_SESSION_IDS: &[&str] = &["s-01", "s-02", "s-03"];

/// Called after any mutation so the UI can schedule a redraw.
pub type Notifier = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Inner {
    sessions: HashMap<String, Session>,
    dirty: HashSet<String>,
    removed: HashSet<String>,
}

#[derive(Default)]
struct Signal {
    stop: AtomicBool,
    wake: Condvar,
    /// Paired with `wake`; the boolean is "there is work pending".
    pending: Mutex<bool>,
    /// Held for a whole flush — snapshot *and* I/O.
    ///
    /// A flush takes its snapshot under the data lock and writes outside it, so
    /// two overlapping flushes would race to `rename` the same file and the
    /// older snapshot could land last: `flush_now` would report success while
    /// the writer thread quietly restored the previous state over it, losing
    /// whatever the caller had just recorded.
    writing: Mutex<()>,
}

pub struct JsonStore {
    base_dir: PathBuf,
    inner: Arc<Mutex<Inner>>,
    signal: Arc<Signal>,
    writer: Option<JoinHandle<()>>,
    notifier: Mutex<Option<Notifier>>,
}

impl JsonStore {
    /// Open (creating if needed) the store rooted at `base_dir`, loading every
    /// session into memory.
    pub fn open(base_dir: impl AsRef<Path>) -> Result<Self> {
        let base_dir = base_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&base_dir)
            .with_context(|| format!("creating {}", base_dir.display()))?;
        std::fs::create_dir_all(base_dir.join("sessions"))?;
        // Session transcripts carry the full conversation — often including
        // secrets the user pasted or the agent read out of the tree — so the
        // store is kept owner-only. Best-effort on every open, which also
        // tightens stores created by older, laxer versions.
        set_private_mode(&base_dir, 0o700);
        set_private_mode(&base_dir.join("sessions"), 0o700);

        let mut inner = Inner::default();
        for (session, needs_rewrite) in read_all_sessions(&base_dir)? {
            if needs_rewrite {
                inner.dirty.insert(session.id.clone());
            }
            inner.sessions.insert(session.id.clone(), session);
        }

        let inner = Arc::new(Mutex::new(inner));
        let signal = Arc::new(Signal::default());
        let writer = spawn_writer(base_dir.clone(), Arc::clone(&inner), Arc::clone(&signal));

        Ok(Self {
            base_dir,
            inner,
            signal,
            writer: Some(writer),
            notifier: Mutex::new(None),
        })
    }

    pub fn set_notifier(&self, notifier: Notifier) {
        *self.notifier.lock().unwrap() = Some(notifier);
    }

    fn touched(&self, id: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.dirty.insert(id.to_string());
        }
        self.wake_writer();
        if let Some(n) = self.notifier.lock().unwrap().as_ref() {
            n();
        }
    }

    fn wake_writer(&self) {
        let mut pending = self.signal.pending.lock().unwrap();
        *pending = true;
        self.signal.wake.notify_all();
    }

    /// Write every pending change synchronously. Used at shutdown and in tests.
    pub fn flush_now(&self) -> Result<()> {
        flush(&self.base_dir, &self.inner, &self.signal)
    }

    /// In-place model update. Mutating under the store lock (rather than
    /// read-modify-`create_session`) cannot lose log entries an agent worker
    /// appends concurrently.
    pub fn set_session_model(&self, id: &str, model: &str) -> Result<()> {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(session) = inner.sessions.get_mut(id) else {
                anyhow::bail!("session not found: {id}");
            };
            session.model = model.to_string();
            session.updated_at_ms = crate::clock::now_ms();
        }
        self.touched(id);
        Ok(())
    }

    /// Remove the placeholder dataset the early builds shipped.
    pub fn cleanup_seed_data(&self) -> Result<()> {
        for id in SEEDED_SESSION_IDS {
            self.delete_session(id)?;
        }
        self.cleanup_seed_projects()?;
        self.flush_now()
    }

    fn cleanup_seed_projects(&self) -> Result<()> {
        let path = self.base_dir.join("projects.json");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Ok(());
        };
        let projects: Vec<Project> = match serde_json::from_str(&text) {
            Ok(p) => p,
            Err(_) => return Ok(()),
        };
        let filtered: Vec<Project> = projects
            .into_iter()
            .filter(|p| !SEEDED_PROJECT_IDS.contains(&p.id.as_str()))
            .collect();
        if filtered.is_empty() {
            let _ = std::fs::remove_file(&path);
            return Ok(());
        }
        write_json_atomic(&path, &filtered)
    }

    fn session_path(&self, id: &str) -> PathBuf {
        session_path(&self.base_dir, id)
    }
}

impl Drop for JsonStore {
    fn drop(&mut self) {
        self.signal.stop.store(true, Ordering::Release);
        self.wake_writer();
        if let Some(handle) = self.writer.take() {
            let _ = handle.join();
        }
        let _ = self.flush_now();
    }
}

impl StateProvider for JsonStore {
    fn list_projects(&self) -> Result<Vec<Project>> {
        Ok(derive_projects(&self.list_sessions(None)?))
    }

    fn list_sessions(&self, project_id: Option<&str>) -> Result<Vec<Session>> {
        let inner = self.inner.lock().unwrap();
        let mut out: Vec<Session> = inner
            .sessions
            .values()
            .filter(|s| project_id.is_none_or(|pid| s.project_id == pid))
            .cloned()
            .collect();
        out.sort_by(session_list_cmp);
        Ok(out)
    }

    fn get_session(&self, id: &str) -> Result<Option<Session>> {
        let inner = self.inner.lock().unwrap();
        Ok(inner.sessions.get(id).cloned())
    }

    fn upsert_project(&self, project: Project) -> Result<()> {
        // Legacy metadata: the UI derives projects from sessions, but keep the
        // file in sync for anything else that reads it.
        let path = self.base_dir.join("projects.json");
        let mut projects: Vec<Project> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        match projects.iter_mut().find(|p| p.id == project.id) {
            Some(slot) => *slot = project,
            None => projects.push(project),
        }
        write_json_atomic(&path, &projects)
    }

    fn create_session(&self, session: Session) -> Result<()> {
        let id = session.id.clone();
        {
            let mut inner = self.inner.lock().unwrap();
            inner.removed.remove(&id);
            inner.sessions.insert(id.clone(), session);
        }
        self.touched(&id);
        Ok(())
    }

    fn delete_session(&self, session_id: &str) -> Result<()> {
        let existed = {
            let mut inner = self.inner.lock().unwrap();
            let existed = inner.sessions.remove(session_id).is_some();
            inner.dirty.remove(session_id);
            inner.removed.insert(session_id.to_string());
            existed
        };
        self.wake_writer();
        if existed {
            if let Some(n) = self.notifier.lock().unwrap().as_ref() {
                n();
            }
        }
        Ok(())
    }

    fn append_log(&self, session_id: &str, entry: LogEntry) -> Result<()> {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(session) = inner.sessions.get_mut(session_id) else {
                anyhow::bail!("session not found: {session_id}");
            };
            session.updated_at_ms = entry.timestamp_ms;
            append_log_entry(&mut session.log, entry);
        }
        self.touched(session_id);
        Ok(())
    }

    /// In place under the lock, for `set_session_model`'s reason: a
    /// read-modify-`create_session` would drop log entries an agent worker
    /// appends in the window between the read and the write.
    fn set_backend_session(&self, session_id: &str, backend_session_id: &str) -> Result<()> {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(session) = inner.sessions.get_mut(session_id) else {
                anyhow::bail!("session not found: {session_id}");
            };
            // opencode and claude repeat the id on every line of the stream.
            // Returning early keeps that from waking the writer and redrawing
            // the UI once per line.
            if session.backend_session_id == backend_session_id {
                return Ok(());
            }
            session.backend_session_id = backend_session_id.to_string();
        }
        self.touched(session_id);
        Ok(())
    }

    fn add_tokens(&self, session_id: &str, tokens: u64, cumulative: bool) -> Result<()> {
        if tokens == 0 {
            return Ok(());
        }
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(session) = inner.sessions.get_mut(session_id) else {
                anyhow::bail!("session not found: {session_id}");
            };
            session.tokens = if cumulative {
                tokens.max(session.tokens)
            } else {
                session.tokens.saturating_add(tokens)
            };
        }
        self.touched(session_id);
        Ok(())
    }
}

fn session_path(base: &Path, id: &str) -> PathBuf {
    base.join("sessions").join(format!("{id}.json"))
}

/// Read every session file. The `bool` is "the log was compacted on read, so
/// the file on disk is stale and should be rewritten".
fn read_all_sessions(base: &Path) -> Result<Vec<(Session, bool)>> {
    let dir = base.join("sessions");
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };

    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut session) = serde_json::from_str::<Session>(&text) else {
            tracing::warn!("skipping unreadable session file {}", path.display());
            continue;
        };
        let before = session.log.len();
        session.log = compact_log(std::mem::take(&mut session.log));
        let compacted = session.log.len() != before;
        out.push((session, compacted));
    }
    Ok(out)
}

fn spawn_writer(base: PathBuf, inner: Arc<Mutex<Inner>>, signal: Arc<Signal>) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("atelier-state-writer".into())
        .spawn(move || loop {
            {
                let pending = signal.pending.lock().unwrap();
                let (mut pending, _) = signal
                    .wake
                    .wait_timeout_while(pending, FLUSH_INTERVAL, |p| {
                        !*p && !signal.stop.load(Ordering::Acquire)
                    })
                    .unwrap();
                *pending = false;
            }
            if let Err(e) = flush(&base, &inner, &signal) {
                tracing::warn!("state flush failed: {e}");
            }
            if signal.stop.load(Ordering::Acquire) {
                return;
            }
        })
        .expect("spawn state writer")
}

fn flush(base: &Path, inner: &Arc<Mutex<Inner>>, signal: &Signal) -> Result<()> {
    // One flush at a time: a concurrent one would take its snapshot while this
    // one is still writing, and the two renames would land in either order.
    // Waiting here also means the loser re-snapshots afterwards, so it writes
    // the newest state rather than the state it saw when it started waiting.
    let _writing = signal.writing.lock().unwrap();
    // Snapshot under the data lock, do the I/O outside it.
    let (to_write, to_remove) = {
        let mut guard = inner.lock().unwrap();
        let dirty: Vec<String> = guard.dirty.drain().collect();
        let removed: Vec<String> = guard.removed.drain().collect();
        let to_write: Vec<Session> = dirty
            .iter()
            .filter_map(|id| guard.sessions.get(id).cloned())
            .collect();
        (to_write, removed)
    };

    for id in to_remove {
        let path = session_path(base, &id);
        if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("deleting {} failed: {e}", path.display());
            }
        }
    }
    for session in to_write {
        let path = session_path(base, &session.id);
        if let Err(e) = write_json_atomic(&path, &session) {
            tracing::warn!("writing {} failed: {e}", path.display());
        }
    }
    Ok(())
}

/// Serialize to a temp file then rename, so a reader never sees a half-written
/// document. Matches the Zig writer's 2-space indentation.
/// Restrict `path` to owner-only access. Best-effort: a chmod failure on a
/// non-unix platform (or an exotic filesystem) must not abort the store.
fn set_private_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
}

fn write_json_atomic<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    use std::io::Write;

    let text = serde_json::to_string_pretty(value)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        crate::clock::now_ms()
    ));
    // Create, then lock down, then write: the temp file is never readable by
    // others even in the window before the rename replaces the target.
    let mut file = std::fs::File::create(&tmp)?;
    set_private_mode(&tmp, 0o600);
    file.write_all(text.as_bytes())?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        LogAttachment, LogAttachmentKind, LogKind, SessionStatus, INLINE_STREAM_META,
    };

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "atelier-test-{name}-{}-{}",
                std::process::id(),
                crate::clock::test_nonce()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn session(id: &str, project: &str, started: i64, status: SessionStatus) -> Session {
        Session {
            id: id.into(),
            project_id: project.into(),
            title: format!("{project} — {id}"),
            model: "opus-4.6".into(),
            backend: "claude".into(),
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
    #[cfg(unix)]
    fn store_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new("owner-only");
        {
            let store = JsonStore::open(tmp.path()).unwrap();
            store
                .create_session(session("s1", "scratch", 10, SessionStatus::Running))
                .unwrap();
            store.flush_now().unwrap();
        }

        let sessions_dir = tmp.path().join("sessions");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(tmp.path()), 0o700, "base dir");
        assert_eq!(mode(&sessions_dir), 0o700, "sessions dir");
        assert_eq!(mode(&sessions_dir.join("s1.json")), 0o600, "session file");

        // Reopening a store created world-writable tightens it in place.
        std::fs::set_permissions(&sessions_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = JsonStore::open(tmp.path()).unwrap();
        assert_eq!(mode(&sessions_dir), 0o700, "healed sessions dir");
    }

    #[test]
    fn json_round_trip_projects_and_sessions() {
        let tmp = TempDir::new("round-trip");
        let store = JsonStore::open(tmp.path()).unwrap();
        store
            .create_session(session(
                "t1",
                "~/workspace/atelier",
                10,
                SessionStatus::Running,
            ))
            .unwrap();
        store
            .create_session(session(
                "t2",
                "~/workspace/atelier",
                30,
                SessionStatus::Completed,
            ))
            .unwrap();
        store
            .create_session(session("t3", "scratch", 50, SessionStatus::Running))
            .unwrap();

        let projects = store.list_projects().unwrap();
        assert!(projects.len() >= 2);
        assert_eq!(projects[0].id, "scratch");
        assert_eq!(projects[1].name, "atelier");
        assert_eq!(projects[1].path, "~/workspace/atelier");
        assert_eq!(projects[1].active_sessions, 1);
        assert_eq!(projects[1].archived_sessions, 1);

        let sessions = store.list_sessions(Some("~/workspace/atelier")).unwrap();
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().all(|s| s.project_id == "~/workspace/atelier"));
    }

    #[test]
    fn set_session_model_updates_in_place_and_persists() {
        let tmp = TempDir::new("set-model");
        {
            let store = JsonStore::open(tmp.path()).unwrap();
            store
                .create_session(session("t1", "x", 10, SessionStatus::Running))
                .unwrap();
            store.set_session_model("t1", "haiku-4.5").unwrap();
            assert_eq!(
                store.get_session("t1").unwrap().unwrap().model,
                "haiku-4.5"
            );
            store.flush_now().unwrap();

            assert!(store.set_session_model("nope", "haiku-4.5").is_err());
        }
        let reopened = JsonStore::open(tmp.path()).unwrap();
        assert_eq!(
            reopened.get_session("t1").unwrap().unwrap().model,
            "haiku-4.5"
        );
    }

    #[test]
    fn list_sessions_ignores_updated_at_when_ordering() {
        let tmp = TempDir::new("order");
        let store = JsonStore::open(tmp.path()).unwrap();
        store
            .create_session(session("older", "x", 10, SessionStatus::Running))
            .unwrap();
        store
            .create_session(session("newer", "x", 20, SessionStatus::Running))
            .unwrap();
        store
            .append_log("older", LogEntry::new(30, LogKind::User, "continue"))
            .unwrap();

        let sessions = store.list_sessions(Some("x")).unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "newer");
        assert_eq!(sessions[1].id, "older");
    }

    #[test]
    fn add_tokens_accumulates_each_turns_usage() {
        let tmp = TempDir::new("tokens-add");
        let store = JsonStore::open(tmp.path()).unwrap();
        store
            .create_session(session("t1", "x", 0, SessionStatus::Running))
            .unwrap();

        // Every backend measured reports per-turn, so turns sum.
        store.add_tokens("t1", 14_387, false).unwrap();
        store.add_tokens("t1", 29_163, false).unwrap();
        assert_eq!(store.get_session("t1").unwrap().unwrap().tokens, 43_550);
    }

    #[test]
    fn add_tokens_takes_the_larger_value_from_a_cumulative_reporter() {
        let tmp = TempDir::new("tokens-cumulative");
        let store = JsonStore::open(tmp.path()).unwrap();
        store
            .create_session(session("t1", "x", 0, SessionStatus::Running))
            .unwrap();

        store.add_tokens("t1", 500, true).unwrap();
        store.add_tokens("t1", 1_200, true).unwrap();
        // A repeat of an already-seen total must not inflate the count.
        store.add_tokens("t1", 1_200, true).unwrap();
        assert_eq!(store.get_session("t1").unwrap().unwrap().tokens, 1_200);
    }

    #[test]
    fn set_backend_session_does_not_notify_when_the_id_is_unchanged() {
        let tmp = TempDir::new("resume-id");
        let store = JsonStore::open(tmp.path()).unwrap();
        store
            .create_session(session("t1", "x", 0, SessionStatus::Running))
            .unwrap();

        let notifies = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&notifies);
        store.set_notifier(Box::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));

        // opencode and claude stamp the id on every line of the stream, so the
        // repeats must be free: one write, then nothing.
        for _ in 0..50 {
            store.set_backend_session("t1", "ses_00fa06fc").unwrap();
        }
        assert_eq!(notifies.load(Ordering::Relaxed), 1);
        assert_eq!(
            store.get_session("t1").unwrap().unwrap().backend_session_id,
            "ses_00fa06fc"
        );
    }

    #[test]
    fn a_flush_is_never_overwritten_by_an_older_in_flight_one() {
        // The background writer takes its snapshot under the data lock and
        // writes outside it, so a `flush_now` racing a writer tick used to be
        // able to land *first* and be overwritten by the older snapshot — the
        // caller saw success while the session's `backend_session_id` and
        // tokens quietly reverted. Each iteration below opens a store and
        // mutates it while the writer's first tick is in flight; before the
        // flush lock this failed on the first one.
        for i in 0..50 {
            let tmp = TempDir::new(&format!("flush-race-{i}"));
            {
                let store = JsonStore::open(tmp.path()).unwrap();
                store
                    .create_session(session("t1", "x", 0, SessionStatus::Running))
                    .unwrap();
                store.set_backend_session("t1", "019ff05e-8a82").unwrap();
                store.add_tokens("t1", 1_998, false).unwrap();
                store.flush_now().unwrap();
            }
            let reopened = JsonStore::open(tmp.path()).unwrap();
            let s = reopened
                .get_session("t1")
                .unwrap()
                .unwrap_or_else(|| panic!("iteration {i}: the session was never written"));
            assert_eq!(s.backend_session_id, "019ff05e-8a82", "iteration {i}");
            assert_eq!(s.tokens, 1_998, "iteration {i}");
        }
    }

    #[test]
    fn a_backend_session_id_survives_a_reopen() {
        let tmp = TempDir::new("resume-persist");
        {
            let store = JsonStore::open(tmp.path()).unwrap();
            store
                .create_session(session("t1", "x", 0, SessionStatus::Running))
                .unwrap();
            store.set_backend_session("t1", "019ff05e-8a82").unwrap();
            store.add_tokens("t1", 1_998, false).unwrap();
            store.flush_now().unwrap();
        }
        let store = JsonStore::open(tmp.path()).unwrap();
        let s = store.get_session("t1").unwrap().unwrap();
        assert_eq!(s.backend_session_id, "019ff05e-8a82");
        assert_eq!(s.tokens, 1_998);
    }

    #[test]
    fn append_log_coalesces_inline_stream_chunks() {
        let tmp = TempDir::new("coalesce");
        let store = JsonStore::open(tmp.path()).unwrap();
        store
            .create_session(session("t1", "x", 0, SessionStatus::Running))
            .unwrap();
        store
            .append_log(
                "t1",
                LogEntry::new(1, LogKind::Agent, "hel").with_meta(INLINE_STREAM_META),
            )
            .unwrap();
        store
            .append_log(
                "t1",
                LogEntry::new(2, LogKind::Agent, "lo").with_meta(INLINE_STREAM_META),
            )
            .unwrap();

        let s = store.get_session("t1").unwrap().unwrap();
        assert_eq!(s.log.len(), 1);
        assert_eq!(s.log[0].content, "hello");
        assert_eq!(s.updated_at_ms, 2);
    }

    #[test]
    fn append_log_persists_across_reopen() {
        let tmp = TempDir::new("append");
        {
            let store = JsonStore::open(tmp.path()).unwrap();
            store
                .create_session(session("t1", "x", 0, SessionStatus::Running))
                .unwrap();
            store
                .append_log("t1", LogEntry::new(42, LogKind::Agent, "hello"))
                .unwrap();
            store.flush_now().unwrap();
        }
        let store = JsonStore::open(tmp.path()).unwrap();
        let s = store.get_session("t1").unwrap().unwrap();
        assert_eq!(s.log.len(), 1);
        assert_eq!(s.updated_at_ms, 42);
        assert_eq!(s.log[0].content, "hello");
    }

    #[test]
    fn append_log_persists_attachment_summaries() {
        let tmp = TempDir::new("attachments");
        {
            let store = JsonStore::open(tmp.path()).unwrap();
            store
                .create_session(session("t1", "x", 0, SessionStatus::Running))
                .unwrap();
            store
                .append_log(
                    "t1",
                    LogEntry::new(42, LogKind::User, "count these").with_attachments(vec![
                        LogAttachment {
                            kind: LogAttachmentKind::Image,
                            label: "Screenshot 2026-04-23 at 09.49.57.png".into(),
                        },
                    ]),
                )
                .unwrap();
            store.flush_now().unwrap();
        }
        let store = JsonStore::open(tmp.path()).unwrap();
        let s = store.get_session("t1").unwrap().unwrap();
        assert_eq!(s.log[0].attachments.len(), 1);
        assert_eq!(s.log[0].attachments[0].kind, LogAttachmentKind::Image);
        assert_eq!(
            s.log[0].attachments[0].label,
            "Screenshot 2026-04-23 at 09.49.57.png"
        );
    }

    #[test]
    fn delete_session_removes_persisted_json() {
        let tmp = TempDir::new("delete");
        let store = JsonStore::open(tmp.path()).unwrap();
        store
            .create_session(session("t-delete", "x", 0, SessionStatus::Running))
            .unwrap();
        store.flush_now().unwrap();
        assert!(session_path(tmp.path(), "t-delete").exists());

        store.delete_session("t-delete").unwrap();
        store.flush_now().unwrap();
        assert!(store.get_session("t-delete").unwrap().is_none());
        assert!(!session_path(tmp.path(), "t-delete").exists());
    }

    #[test]
    fn cleanup_seed_data_removes_known_placeholders() {
        let tmp = TempDir::new("cleanup");
        let store = JsonStore::open(tmp.path()).unwrap();
        for id in SEEDED_SESSION_IDS {
            store
                .create_session(session(id, "sqlv", 1, SessionStatus::Running))
                .unwrap();
        }
        let seed_projects: Vec<Project> = SEEDED_PROJECT_IDS
            .iter()
            .map(|id| Project {
                id: (*id).into(),
                name: (*id).into(),
                path: format!("~/code/{id}"),
                status: crate::state::ProjectStatus::Active,
                active_sessions: 1,
                archived_sessions: 0,
                touched_at_ms: 1,
            })
            .collect();
        write_json_atomic(&tmp.path().join("projects.json"), &seed_projects).unwrap();

        store.cleanup_seed_data().unwrap();

        assert!(store.list_projects().unwrap().is_empty());
        for id in SEEDED_SESSION_IDS {
            assert!(store.get_session(id).unwrap().is_none());
        }
        assert!(!tmp.path().join("projects.json").exists());
    }

    #[test]
    fn stored_logs_are_compacted_on_load() {
        let tmp = TempDir::new("compact-on-load");
        // Write a file the way the old build did: one entry per streamed token.
        let mut s = session("t1", "x", 0, SessionStatus::Running);
        s.log = vec![
            LogEntry::new(1, LogKind::Agent, "he").with_meta(INLINE_STREAM_META),
            LogEntry::new(2, LogKind::Agent, "ll").with_meta(INLINE_STREAM_META),
            LogEntry::new(3, LogKind::Agent, "o").with_meta(INLINE_STREAM_META),
        ];
        std::fs::create_dir_all(tmp.path().join("sessions")).unwrap();
        write_json_atomic(&session_path(tmp.path(), "t1"), &s).unwrap();

        let store = JsonStore::open(tmp.path()).unwrap();
        let loaded = store.get_session("t1").unwrap().unwrap();
        assert_eq!(loaded.log.len(), 1);
        assert_eq!(loaded.log[0].content, "hello");
    }

    #[test]
    fn loads_sessions_whose_content_zig_wrote_as_a_byte_array() {
        // Real `~/.atelier` files mix both encodings; dropping the file would
        // silently lose an entire session from the sidebar.
        let tmp = TempDir::new("byte-array-content");
        std::fs::create_dir_all(tmp.path().join("sessions")).unwrap();
        let raw = r#"{
  "id": "s-mixed",
  "project_id": "dojo",
  "title": "mixed",
  "model": "pi",
  "backend": "pi",
  "branch": "main",
  "status": "running",
  "status_text": "",
  "progress": 0,
  "started_at_ms": 1,
  "updated_at_ms": 2,
  "tokens": 0,
  "log": [
    { "timestamp_ms": 1, "kind": "tool", "content": "read — a.zig", "meta": "", "attachments": [] },
    { "timestamp_ms": 2, "kind": "tool", "content": [114,101,97,100,32,226,128,148], "meta": "", "attachments": [] }
  ]
}"#;
        std::fs::write(session_path(tmp.path(), "s-mixed"), raw).unwrap();

        let store = JsonStore::open(tmp.path()).unwrap();
        let s = store.get_session("s-mixed").unwrap().unwrap();
        assert_eq!(s.log.len(), 2);
        assert_eq!(s.log[0].content, "read — a.zig");
        assert_eq!(s.log[1].content, "read —");
    }

    #[test]
    fn unreadable_session_files_are_skipped_not_fatal() {
        let tmp = TempDir::new("garbage");
        std::fs::create_dir_all(tmp.path().join("sessions")).unwrap();
        std::fs::write(session_path(tmp.path(), "broken"), b"{not json").unwrap();
        let store = JsonStore::open(tmp.path()).unwrap();
        assert!(store.list_sessions(None).unwrap().is_empty());
    }

    #[test]
    fn notifier_fires_on_mutation() {
        use std::sync::atomic::AtomicUsize;
        let tmp = TempDir::new("notify");
        let store = JsonStore::open(tmp.path()).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&count);
        store.set_notifier(Box::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }));
        store
            .create_session(session("t1", "x", 0, SessionStatus::Running))
            .unwrap();
        store
            .append_log("t1", LogEntry::new(1, LogKind::Agent, "x"))
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}


