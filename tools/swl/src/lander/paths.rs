//! Where the lander of an umbrella keeps its state, and its socket.

use std::{
    fs::{File, OpenOptions},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow};

use crate::config::Config;

/// The lander's directory, below the umbrella.
pub(crate) const DIR: &str = ".swl-lander";

/// The lander's files of one umbrella.
#[derive(Debug, Clone)]
pub(crate) struct Paths {
    /// The umbrella: the directory of the configured `workspaces`.
    pub(crate) umbrella: PathBuf,
    /// `<umbrella>/.swl-lander`.
    pub(crate) dir: PathBuf,
    /// The socket, in `$XDG_RUNTIME_DIR`; `None` without one.
    pub(crate) socket: Option<PathBuf>,
}

impl Paths {
    /// The lander's files for the umbrella of `config`: the parent of its
    /// `workspaces` directory.
    pub(crate) fn of(config: &Config) -> Result<Self> {
        let workspaces = config.workspaces()?;
        let umbrella = workspaces
            .parent()
            .ok_or_else(|| {
                anyhow!(
                    "the workspaces directory {} has no parent: no umbrella for the lander",
                    workspaces.display()
                )
            })?
            .to_path_buf();
        let umbrella = umbrella.canonicalize().unwrap_or(umbrella);
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from);
        Ok(Self::at(&umbrella, runtime.as_deref()))
    }

    /// The lander's files for `umbrella`, its socket in `runtime` when
    /// given.
    pub(crate) fn at(umbrella: &Path, runtime: Option<&Path>) -> Self {
        Self {
            umbrella: umbrella.to_path_buf(),
            dir: umbrella.join(DIR),
            socket: runtime.map(|r| socket_in(r, umbrella)),
        }
    }

    /// The queue, as JSON ([`super::queue::Queue`]).
    pub(crate) fn queue(&self) -> PathBuf {
        self.dir.join("queue.json")
    }

    /// Locked (`flock`) around each change of the queue.
    pub(crate) fn queue_lock(&self) -> PathBuf {
        self.dir.join("queue.lock")
    }

    /// Locked by the running lander for its lifetime; names its pid.
    pub(crate) fn daemon_lock(&self) -> PathBuf {
        self.dir.join("daemon.lock")
    }

    /// The logs, one per lander lifetime.
    pub(crate) fn logs(&self) -> PathBuf {
        self.dir.join("log")
    }

    /// The socket; an error without `$XDG_RUNTIME_DIR`.
    pub(crate) fn socket(&self) -> Result<&Path> {
        self.socket.as_deref().ok_or_else(|| {
            anyhow!(
                "XDG_RUNTIME_DIR is not set: the lander's socket lives there (swl land \
                 --foreground lands without the lander)"
            )
        })
    }

    /// The lander's directory, made when missing.
    pub(crate) fn make_dir(&self) -> Result<()> {
        std::fs::create_dir_all(self.logs())
            .with_context(|| format!("creating {}", self.logs().display()))
    }

    /// Whether a lander runs for this umbrella: one holds the daemon lock.
    pub(crate) fn lander_runs(&self) -> bool {
        let Ok(file) = File::open(self.daemon_lock()) else {
            return false;
        };
        let runs = matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock));
        let _ = file.unlock();
        runs
    }

    /// The daemon lock's file, opened to be locked.
    pub(crate) fn open_daemon_lock(&self) -> Result<File> {
        let path = self.daemon_lock();
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))
    }
}

/// The socket of the lander of `umbrella` in `runtime`: named by a hash of
/// the umbrella's path, which keeps it short for a socket's address
/// (`sun_path`) and the same in every swl.
fn socket_in(runtime: &Path, umbrella: &Path) -> PathBuf {
    let hash = fnv1a(umbrella.as_os_str().as_bytes());
    runtime.join(format!("swl-lander-{hash:016x}.sock"))
}

/// The 64-bit FNV-1a hash of `bytes`: stable, unlike std's hashers.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_is_named_by_the_umbrella_in_the_runtime_directory() {
        let a = Paths::at(
            Path::new("/home/u/umbrella"),
            Some(Path::new("/run/user/1000")),
        );
        let b = Paths::at(
            Path::new("/home/u/other"),
            Some(Path::new("/run/user/1000")),
        );
        let a_socket = a.socket().unwrap().display().to_string();
        assert!(
            a_socket.starts_with("/run/user/1000/swl-lander-") && a_socket.ends_with(".sock"),
            "{a_socket}"
        );
        assert_eq!(a_socket.len(), "/run/user/1000/swl-lander-".len() + 16 + 5);
        assert_ne!(a.socket().unwrap(), b.socket().unwrap());
        assert_eq!(a.dir, Path::new("/home/u/umbrella/.swl-lander"));
        // The known FNV-1a values: the name stays the same across builds.
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        let none = Paths::at(Path::new("/home/u/umbrella"), None);
        assert!(
            format!("{:#}", none.socket().unwrap_err()).starts_with("XDG_RUNTIME_DIR is not set")
        );
    }
}
