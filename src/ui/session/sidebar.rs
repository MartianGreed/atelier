//! The session sidebar: projects with their sessions nested underneath,
//! filtered by a fuzzy search.

use crate::state::{LogKind, Project, Session};
use crate::ui::text::normalize_single_line;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SidebarRow {
    Project {
        project_id: String,
        name: String,
        path: String,
        active_sessions: u32,
        expanded: bool,
    },
    Session {
        session_id: String,
        label: String,
        preview: String,
        running: bool,
    },
}

impl SidebarRow {
    pub fn is_selectable(&self) -> bool {
        matches!(self, SidebarRow::Session { .. })
    }

    pub fn session_id(&self) -> Option<&str> {
        match self {
            SidebarRow::Session { session_id, .. } => Some(session_id),
            _ => None,
        }
    }
}

/// Case-insensitive *subsequence* match — `"inspect"` matches
/// `"improve the inspector"`. An empty needle matches everything.
pub fn fuzzy_contains(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut needle_chars = needle.chars().flat_map(char::to_lowercase).peekable();
    for h in haystack.chars().flat_map(char::to_lowercase) {
        match needle_chars.peek() {
            Some(&n) if n == h => {
                needle_chars.next();
            }
            None => return true,
            _ => {}
        }
    }
    needle_chars.peek().is_none()
}

/// What a session row shows: its first user message, else its title.
pub fn sidebar_session_preview(session: &Session) -> String {
    if let Some(first_user) = session
        .log
        .iter()
        .find(|e| e.kind == LogKind::User && !e.content.trim().is_empty())
    {
        return normalize_single_line(&first_user.content);
    }
    if !session.title.is_empty() {
        return session.title.clone();
    }
    if !session.status_text.is_empty() {
        return session.status_text.clone();
    }
    "(no initial task)".to_string()
}

/// Does a session survive the sidebar filter?
///
/// Note `status_text` is deliberately *not* searched — it is transient agent
/// chatter, so matching on it made results flicker as a turn progressed.
pub fn session_matches_query(session: &Session, project_name: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let preview = sidebar_session_preview(session);
    fuzzy_contains(&session.title, query)
        || fuzzy_contains(&session.backend, query)
        || fuzzy_contains(&session.model, query)
        || fuzzy_contains(&preview, query)
        || fuzzy_contains(project_name, query)
}

fn project_cmp(a: &Project, b: &Project) -> std::cmp::Ordering {
    let an = a.name.to_lowercase();
    let bn = b.name.to_lowercase();
    an.cmp(&bn).then_with(|| a.id.cmp(&b.id))
}

/// Build the flattened sidebar.
///
/// While a query is active every project is treated as expanded, and a project
/// whose sessions all filtered out disappears entirely rather than leaving an
/// empty header behind.
pub fn build_sidebar_rows(
    projects: &[Project],
    sessions: &[Session],
    query: &str,
    collapsed: &[String],
) -> Vec<SidebarRow> {
    let mut ordered: Vec<&Project> = projects.iter().collect();
    ordered.sort_by(|a, b| project_cmp(a, b));

    let mut rows = Vec::new();
    for project in ordered {
        let expanded = !query.is_empty() || !collapsed.iter().any(|c| c == &project.id);
        let header_idx = rows.len();
        rows.push(SidebarRow::Project {
            project_id: project.id.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            active_sessions: sessions
                .iter()
                .filter(|s| {
                    s.project_id == project.id && s.status == crate::state::SessionStatus::Running
                })
                .count() as u32,
            expanded,
        });
        if !expanded {
            continue;
        }

        let mut matched = 0usize;
        for s in sessions.iter().filter(|s| s.project_id == project.id) {
            if !session_matches_query(s, &project.name, query) {
                continue;
            }
            matched += 1;
            let label = if s.backend.is_empty() {
                s.model.clone()
            } else {
                s.backend.clone()
            };
            rows.push(SidebarRow::Session {
                session_id: s.id.clone(),
                label,
                preview: sidebar_session_preview(s),
                running: s.status == crate::state::SessionStatus::Running,
            });
        }

        // A filtered project with no hits leaves no header behind.
        if !query.is_empty() && matched == 0 {
            rows.remove(header_idx);
        }
    }
    rows
}

pub fn selectable_count(rows: &[SidebarRow]) -> u32 {
    rows.iter().filter(|r| r.is_selectable()).count() as u32
}

pub fn clamp_sidebar_selection(selected: &mut u32, rows: &[SidebarRow]) {
    let n = selectable_count(rows);
    *selected = if n == 0 { 0 } else { (*selected).min(n - 1) };
}

/// The session id under the selection, if the selected row is a session.
pub fn selected_sidebar_session_id(rows: &[SidebarRow], selected: u32) -> Option<&str> {
    rows.iter()
        .filter(|r| r.is_selectable())
        .nth(selected as usize)
        .and_then(|r| r.session_id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{LogEntry, SessionStatus};

    fn project(id: &str, name: &str) -> Project {
        Project {
            id: id.into(),
            name: name.into(),
            path: format!("~/code/{name}"),
            status: crate::state::ProjectStatus::Active,
            active_sessions: 1,
            archived_sessions: 0,
            touched_at_ms: 0,
        }
    }

    fn session(id: &str, project_id: &str, title: &str) -> Session {
        Session {
            id: id.into(),
            project_id: project_id.into(),
            title: title.into(),
            model: "opus-4.6".into(),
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
        }
    }

    #[test]
    fn fuzzy_matching_is_a_case_insensitive_subsequence() {
        assert!(fuzzy_contains("improve the inspector", "inspect"));
        assert!(fuzzy_contains("Improve The Inspector", "INSPECT"));
        assert!(fuzzy_contains("abcdef", "ace"));
        assert!(fuzzy_contains("anything", ""));
        assert!(!fuzzy_contains("abc", "abcd"));
        assert!(!fuzzy_contains("cba", "abc"));
    }

    #[test]
    fn projects_are_listed_alphabetically_with_their_sessions() {
        let projects = vec![project("p2", "sqlv"), project("p1", "dojo"), project("p3", "pencil")];
        let sessions = vec![
            session("s1", "p1", "dojo work"),
            session("s2", "p2", "sqlv work"),
        ];
        let rows = build_sidebar_rows(&projects, &sessions, "", &[]);

        let names: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                SidebarRow::Project { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["dojo", "pencil", "sqlv"]);

        // Each session sits directly under its project header.
        match (&rows[0], &rows[1]) {
            (SidebarRow::Project { name, .. }, SidebarRow::Session { session_id, .. }) => {
                assert_eq!(name, "dojo");
                assert_eq!(session_id, "s1");
            }
            other => panic!("unexpected rows: {other:?}"),
        }
    }

    #[test]
    fn collapsed_projects_hide_their_sessions() {
        let projects = vec![project("p1", "dojo")];
        let sessions = vec![session("s1", "p1", "work")];
        let rows = build_sidebar_rows(&projects, &sessions, "", &["p1".to_string()]);
        assert_eq!(rows.len(), 1);
        assert!(matches!(rows[0], SidebarRow::Project { expanded: false, .. }));
    }

    #[test]
    fn an_active_query_expands_everything() {
        let projects = vec![project("p1", "dojo")];
        let sessions = vec![session("s1", "p1", "work")];
        let rows = build_sidebar_rows(&projects, &sessions, "work", &["p1".to_string()]);
        assert_eq!(selectable_count(&rows), 1);
    }

    #[test]
    fn search_narrows_to_matching_sessions_and_drops_empty_projects() {
        let projects = vec![project("p1", "dojo"), project("p2", "sqlv")];
        let mut s1 = session("s1", "p1", "unrelated");
        s1.log = vec![LogEntry::new(0, LogKind::User, "improve the inspector")];
        let sessions = vec![s1, session("s2", "p2", "unrelated too")];

        let rows = build_sidebar_rows(&projects, &sessions, "inspect", &[]);
        assert_eq!(selectable_count(&rows), 1);
        assert_eq!(selected_sidebar_session_id(&rows, 0), Some("s1"));
        // The non-matching project header is gone.
        assert!(rows.iter().all(|r| !matches!(
            r,
            SidebarRow::Project { name, .. } if name == "sqlv"
        )));
    }

    #[test]
    fn search_matches_backend_and_project_name_but_not_status_text() {
        let projects = vec![project("p1", "dojo")];
        let mut s = session("s1", "p1", "title");
        s.status_text = "refactoring assertions".into();
        let sessions = vec![s];

        assert_eq!(
            selectable_count(&build_sidebar_rows(&projects, &sessions, "claude", &[])),
            1,
            "backend is searchable"
        );
        assert_eq!(
            selectable_count(&build_sidebar_rows(&projects, &sessions, "dojo", &[])),
            1,
            "project name is searchable"
        );
        assert_eq!(
            selectable_count(&build_sidebar_rows(&projects, &sessions, "refactoring", &[])),
            0,
            "status_text is deliberately not searchable"
        );
    }

    #[test]
    fn the_preview_prefers_the_first_user_message() {
        let mut s = session("s1", "p1", "the title");
        s.log = vec![
            LogEntry::new(0, LogKind::Agent, "agent first"),
            LogEntry::new(1, LogKind::User, "  do   the\n thing  "),
            LogEntry::new(2, LogKind::User, "later message"),
        ];
        assert_eq!(sidebar_session_preview(&s), "do the thing");
    }

    #[test]
    fn the_preview_falls_back_through_title_then_status_then_placeholder() {
        let mut s = session("s1", "p1", "the title");
        assert_eq!(sidebar_session_preview(&s), "the title");

        s.title = String::new();
        s.status_text = "starting up…".into();
        assert_eq!(sidebar_session_preview(&s), "starting up…");

        s.status_text = String::new();
        assert_eq!(sidebar_session_preview(&s), "(no initial task)");
    }

    #[test]
    fn selection_indexes_only_session_rows() {
        let projects = vec![project("p1", "dojo"), project("p2", "sqlv")];
        let sessions = vec![
            session("s1", "p1", "a"),
            session("s2", "p2", "b"),
            session("s3", "p2", "c"),
        ];
        let rows = build_sidebar_rows(&projects, &sessions, "", &[]);
        assert_eq!(selectable_count(&rows), 3);
        assert_eq!(selected_sidebar_session_id(&rows, 0), Some("s1"));
        assert_eq!(selected_sidebar_session_id(&rows, 1), Some("s2"));
        assert_eq!(selected_sidebar_session_id(&rows, 2), Some("s3"));
        assert_eq!(selected_sidebar_session_id(&rows, 9), None);
    }

    #[test]
    fn selection_is_clamped_to_the_available_rows() {
        let projects = vec![project("p1", "dojo")];
        let sessions = vec![session("s1", "p1", "a")];
        let rows = build_sidebar_rows(&projects, &sessions, "", &[]);

        let mut selected = 7;
        clamp_sidebar_selection(&mut selected, &rows);
        assert_eq!(selected, 0);

        let mut selected = 7;
        clamp_sidebar_selection(&mut selected, &[]);
        assert_eq!(selected, 0);
    }

    #[test]
    fn a_session_row_labels_itself_by_backend_then_model() {
        let projects = vec![project("p1", "dojo")];
        let mut s = session("s1", "p1", "a");
        s.backend = String::new();
        let rows = build_sidebar_rows(&projects, &[s], "", &[]);
        match &rows[1] {
            SidebarRow::Session { label, .. } => assert_eq!(label, "opus-4.6"),
            other => panic!("expected a session row, got {other:?}"),
        }
    }
}
