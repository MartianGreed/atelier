//! Probe installed coding-agent CLIs via `<bin> --version`, with a TTL cache.

use std::collections::HashMap;
use std::process::Command;
use std::sync::Mutex;

use anyhow::Result;

use crate::clock::now_ms;

/// How long a probe result stays fresh.
const DEFAULT_TTL_MS: i64 = 5 * 60 * 1000;

const OUTPUT_LIMIT: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Availability {
    pub installed: bool,
    pub version: String,
    pub checked_at_ms: i64,
}

pub struct Registry {
    ttl_ms: i64,
    entries: Mutex<HashMap<String, Availability>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    pub fn new() -> Self {
        Self {
            ttl_ms: DEFAULT_TTL_MS,
            entries: Mutex::new(HashMap::new()),
        }
    }

    #[cfg(test)]
    fn with_ttl(ttl_ms: i64) -> Self {
        Self {
            ttl_ms,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Cached availability for `bin`, re-probing once the entry goes stale.
    ///
    /// A missing binary is a cached negative result; any other spawn failure
    /// propagates and is *not* cached.
    pub fn probe(&self, bin: &str) -> Result<Availability> {
        let now = now_ms();
        if let Some(hit) = self.entries.lock().unwrap().get(bin) {
            if now - hit.checked_at_ms < self.ttl_ms {
                return Ok(hit.clone());
            }
        }
        let fresh = run_probe(bin, now)?;
        self.entries
            .lock()
            .unwrap()
            .insert(bin.to_string(), fresh.clone());
        Ok(fresh)
    }
}

fn run_probe(bin: &str, now_ms: i64) -> Result<Availability> {
    let output = match Command::new(bin).arg("--version").output() {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Availability {
                installed: false,
                version: String::new(),
                checked_at_ms: now_ms,
            })
        }
        Err(e) => return Err(e.into()),
    };

    let mut stdout = output.stdout;
    stdout.truncate(OUTPUT_LIMIT);
    let version = String::from_utf8_lossy(&stdout)
        .trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
        .to_string();

    Ok(Availability {
        installed: output.status.success(),
        version,
        checked_at_ms: now_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_binary_reports_not_installed() {
        let reg = Registry::new();
        let a = reg.probe("definitely-not-a-real-binary-xyz-zzz").unwrap();
        assert!(!a.installed);
        assert_eq!(a.version, "");
    }

    #[test]
    fn results_are_cached_within_the_ttl() {
        let reg = Registry::with_ttl(60_000);
        let first = reg.probe("definitely-not-a-real-binary-xyz-zzz").unwrap();
        let second = reg.probe("definitely-not-a-real-binary-xyz-zzz").unwrap();
        assert_eq!(first.checked_at_ms, second.checked_at_ms);
    }

    #[test]
    fn a_real_binary_reports_its_version() {
        // `echo --version` prints "--version" and exits 0 on every unix.
        let reg = Registry::new();
        let a = reg.probe("echo").unwrap();
        assert!(a.installed);
        assert_eq!(a.version, "--version");
    }
}
