//! Resolve a session's `project_id` to a working directory for the agent CLI.
//!
//! A `project_id` is either a *slug* (`"scratch"`, `"dojo"`) or a *path*
//! (`"~/workspace/atelier"`, `"./src"`, `"/tmp/x"`). Slugs resolve to the
//! process cwd; paths must exist as a directory or the turn is aborted, so a
//! typo never silently runs an agent in the wrong tree.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::ui::text::trim_ascii_ws;

/// Does this id look like a filesystem path rather than a project slug?
pub fn looks_like_path(project_id: &str) -> bool {
    let path = trim_ascii_ws(project_id);
    if path.is_empty() {
        return false;
    }
    path == "~"
        || path == "."
        || path == ".."
        || path.starts_with("~/")
        || path.starts_with("./")
        || path.starts_with("../")
        || Path::new(path).is_absolute()
        || path.contains('/')
}

pub fn resolve_project_working_dir(project_id: &str) -> Result<PathBuf> {
    let path = trim_ascii_ws(project_id);
    if !looks_like_path(path) {
        // Slugs never fail: they just run where atelier was started.
        return std::env::current_dir().context("resolving current directory");
    }
    let absolute = absolute_project_path(path)?;
    canonical_existing_dir(&absolute)
}

fn absolute_project_path(path: &str) -> Result<PathBuf> {
    if path == "~" {
        return home_dir();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return Ok(home_dir()?.join(rest));
    }
    let p = Path::new(path);
    if p.is_absolute() {
        return Ok(p.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(p))
}

fn home_dir() -> Result<PathBuf> {
    match std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        Some(h) => Ok(PathBuf::from(h)),
        None => bail!("HOME is not set"),
    }
}

/// Require the path to exist and be a directory, then canonicalize it.
fn canonical_existing_dir(path: &Path) -> Result<PathBuf> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("project directory not found: {}", path.display()))?;
    if !meta.is_dir() {
        bail!("project path is not a directory: {}", path.display());
    }
    // Canonicalization is best-effort; a symlink loop shouldn't abort the turn.
    Ok(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_like_path_distinguishes_paths_from_project_slugs() {
        assert!(!looks_like_path("scratch"));
        assert!(!looks_like_path("dojo"));
        assert!(looks_like_path("~"));
        assert!(looks_like_path("~/workspace/atelier"));
        assert!(looks_like_path("./atelier"));
        assert!(looks_like_path("../atelier"));
        assert!(looks_like_path("workspace/atelier"));
        assert!(looks_like_path("/tmp/atelier"));
        assert!(!looks_like_path(""));
        assert!(!looks_like_path("   "));
    }

    #[test]
    fn slugs_resolve_to_the_process_cwd() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(resolve_project_working_dir("scratch").unwrap(), cwd);
    }

    #[test]
    fn relative_paths_resolve_against_the_cwd() {
        let cwd = std::env::current_dir().unwrap();
        let expected = std::fs::canonicalize(cwd.join("src")).unwrap();
        assert_eq!(resolve_project_working_dir("./src").unwrap(), expected);
    }

    #[test]
    fn tilde_resolves_to_home() {
        let Ok(home) = std::env::var("HOME") else {
            return;
        };
        if home.is_empty() {
            return;
        }
        let expected = std::fs::canonicalize(&home).unwrap();
        assert_eq!(resolve_project_working_dir("~").unwrap(), expected);
    }

    #[test]
    fn missing_path_like_directories_are_rejected() {
        let err = resolve_project_working_dir("./.atelier-definitely-missing-dir-9f6adf");
        assert!(err.is_err(), "a missing directory must not silently resolve");
    }

    #[test]
    fn a_file_is_not_a_working_directory() {
        assert!(resolve_project_working_dir("./Cargo.toml").is_err());
    }
}
