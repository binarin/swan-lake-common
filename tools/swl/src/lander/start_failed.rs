//! Why the last lander did not start: `start-failed` in the lander's
//! directory, written by a lander that gives up before it serves, removed
//! by one that serves. While it is recent and of this swl, the swl
//! commands that start a missing lander by themselves
//! ([`super::client::ensure_running`]) say why instead of starting another
//! one that would fail the same way; `swl land` still starts one.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::{log, paths::Paths};

/// How long after a failed start the swl commands leave the lander be.
pub(crate) const BACKOFF_SECS: u64 = 600;

/// A lander's failed start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StartFailed {
    /// The lander's [`super::version`].
    pub(crate) version: String,
    /// Its pid.
    pub(crate) pid: u32,
    /// When it gave up, in seconds since the epoch.
    pub(crate) at: u64,
    /// Why.
    pub(crate) error: String,
}

/// The file in the lander's directory of `paths`.
fn path(paths: &Paths) -> PathBuf {
    paths.dir.join("start-failed")
}

impl StartFailed {
    /// The failed start that `paths` records, if any (an unreadable one
    /// counts as none).
    pub(crate) fn read(paths: &Paths) -> Option<Self> {
        let text = std::fs::read_to_string(path(paths)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Records this failed start for `paths`.
    pub(crate) fn write(&self, paths: &Paths) -> Result<()> {
        let path = path(paths);
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_string(self)?)
            .and_then(|()| std::fs::rename(&tmp, &path))
            .with_context(|| format!("writing {}", path.display()))
    }

    /// Forgets the failed start of `paths`.
    pub(crate) fn clear(paths: &Paths) {
        let _ = std::fs::remove_file(path(paths));
    }

    /// Whether a lander of the swl `version` would still be left be at
    /// `now`.
    pub(crate) fn holds_back(&self, version: &str, now: u64) -> bool {
        self.version == version && now < self.at.saturating_add(BACKOFF_SECS)
    }

    /// `the lander did not start at <time>: <error>`.
    pub(crate) fn text(&self) -> String {
        format!(
            "the lander did not start at {}: {}",
            log::timestamp(self.at),
            self.error
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_start_holds_back_the_same_swl_for_a_while() {
        let failed = StartFailed {
            version: "swl 1".to_string(),
            pid: 7,
            at: 1000,
            error: "no login".to_string(),
        };
        assert!(failed.holds_back("swl 1", 1000));
        assert!(failed.holds_back("swl 1", 1000 + BACKOFF_SECS - 1));
        assert!(!failed.holds_back("swl 1", 1000 + BACKOFF_SECS));
        assert!(!failed.holds_back("swl 2", 1000));
        assert_eq!(
            failed.text(),
            "the lander did not start at 1970-01-01T00:16:40Z: no login"
        );
    }

    #[test]
    fn a_failed_start_is_written_read_and_cleared() {
        let dir = crate::tempdir::TempDir::new("start-failed").unwrap();
        let paths = Paths::at(dir.path(), None);
        std::fs::create_dir_all(&paths.dir).unwrap();
        assert_eq!(StartFailed::read(&paths), None);
        let failed = StartFailed {
            version: "swl 1".to_string(),
            pid: 7,
            at: 1000,
            error: "no login".to_string(),
        };
        failed.write(&paths).unwrap();
        assert_eq!(StartFailed::read(&paths), Some(failed));
        StartFailed::clear(&paths);
        assert_eq!(StartFailed::read(&paths), None);
    }
}
