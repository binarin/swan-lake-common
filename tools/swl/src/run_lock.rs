//! The lock that keeps a second `swl land` or `swl bump` off the repos that
//! a run is landing in or bumping: a file [`LOCK_FILE`] in the git
//! directory of each repo's configured source, locked (`flock`, through
//! [`File::try_lock`]) for the whole run, which names the run that holds
//! it. A second run that needs one of the repos stops before it writes
//! anything; the lock goes with the process, also when it is killed. Dry
//! runs take none.
//!
//! A lock is released by unlocking its file, not only by closing it: a
//! process that another thread is spawning holds a copy of every descriptor
//! until it execs, and with it the lock, so that closing alone could leave
//! the repo locked for a while after the run let it go.

use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use anyhow::{Context, Result, bail};

use crate::{config::Config, start::common_dir};

/// The lock file's name, in a source's git directory.
pub(crate) const LOCK_FILE: &str = "swl-land.lock";

/// The locks of one run; released when its last handle is dropped.
#[derive(Debug)]
pub(crate) struct RunLock {
    /// The repos locked, and their files; shared by the handles of
    /// [`RunLock::share`].
    held: Arc<Mutex<Vec<(String, LockedFile)>>>,
    /// What the files name.
    what: String,
}

/// A lock file this run has locked; unlocked when dropped.
#[derive(Debug)]
struct LockedFile(File);

impl Drop for LockedFile {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl RunLock {
    /// Locks `repos` too, those not held yet, all or none: a batch `land`
    /// that bumps at its end.
    pub(crate) fn extend(&self, config: &Config, repos: &BTreeSet<String>) -> Result<()> {
        let mut held = self.held();
        let missing: BTreeSet<String> = repos
            .iter()
            .filter(|r| !held.iter().any(|(h, _)| h == *r))
            .cloned()
            .collect();
        let more = acquire(config, &missing, &self.what)?;
        held.append(&mut more.held());
        Ok(())
    }

    /// Lets go of every repo; [`RunLock::extend`] locks them again.
    pub(crate) fn release(&self) {
        self.held().clear();
    }

    /// Another handle on the same locks, for another part of the run (the
    /// lander's trains beside its changes): what either extends or
    /// releases, both hold or let go of.
    pub(crate) fn share(&self) -> Self {
        Self {
            held: Arc::clone(&self.held),
            what: self.what.clone(),
        }
    }

    fn held(&self) -> MutexGuard<'_, Vec<(String, LockedFile)>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where `repo`'s lock is: `None` for a repo not in the config, or whose
/// source is no git repository yet (the run says what is wrong with it).
fn lock_path(config: &Config, repo: &str) -> Option<PathBuf> {
    let rc = config.repo(repo).ok()?;
    Some(common_dir(&rc.source)?.join(LOCK_FILE))
}

/// Locks `repos` for the run `what` (its command line, which a refused run
/// names); in their order, all or none. A repo that another run holds
/// stops it, naming that run.
pub(crate) fn acquire(config: &Config, repos: &BTreeSet<String>, what: &str) -> Result<RunLock> {
    let mut held = Vec::new();
    for repo in repos {
        let Some(path) = lock_path(config, repo) else {
            continue;
        };
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                let mut holder = String::new();
                let _ = file.read_to_string(&mut holder);
                let holder = match holder.trim() {
                    "" => "another run".to_string(),
                    h => h.to_string(),
                };
                bail!(
                    "{repo} is being landed or bumped by {holder}: swl land and swl bump take a \
                     repo one run at a time; wait for it to end, or stop it, then rerun (its lock: \
                     {})",
                    path.display()
                );
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("locking {}", path.display()));
            }
        }
        let mut file = LockedFile(file);
        file.0
            .set_len(0)
            .and_then(|()| file.0.rewind())
            .and_then(|()| writeln!(file.0, "pid {} ({what})", std::process::id()))
            .with_context(|| format!("writing {}", path.display()))?;
        held.push((repo.clone(), file));
    }
    Ok(RunLock {
        held: Arc::new(Mutex::new(held)),
        what: what.to_string(),
    })
}

/// The command line of this run, as a lock names it.
pub(crate) fn command_line() -> String {
    let args: Vec<String> = std::env::args().skip(1).collect();
    format!("swl {}", args.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{git::git, tempdir::TempDir};

    fn config(tmp: &TempDir, repos: &[&str]) -> Config {
        let mut text = String::new();
        for r in repos {
            let source = tmp.path().join(format!("{r}.git"));
            git(
                tmp.path(),
                &["init", "-q", "--bare", &source.display().to_string()],
            )
            .unwrap();
            text.push_str(&format!("[repos.{r}]\nsource = \"{}\"\n", source.display()));
        }
        Config::parse(&text).unwrap()
    }

    fn set(repos: &[&str]) -> BTreeSet<String> {
        repos.iter().map(|r| r.to_string()).collect()
    }

    #[test]
    fn a_second_run_on_a_locked_repo_is_refused_naming_the_first() {
        let tmp = TempDir::new("swl-run-lock").unwrap();
        let config = config(&tmp, &["a", "b", "c"]);
        let first = acquire(&config, &set(&["b", "c"]), "swl land b#1").unwrap();
        let err = acquire(&config, &set(&["a", "b"]), "swl bump").unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.starts_with(&format!(
                "b is being landed or bumped by pid {} (swl land b#1): swl land and swl bump take \
                 a repo one run at a time",
                std::process::id()
            )),
            "{msg}"
        );
        // All or none: a, locked before b was refused, is free again; and a
        // repo not in the config is no matter.
        drop(acquire(&config, &set(&["a", "nowhere"]), "swl land a#1").unwrap());
        drop(first);
        // A run that holds some locks takes the rest too, all or none.
        let land = acquire(&config, &set(&["a"]), "swl land a#1").unwrap();
        let other = acquire(&config, &set(&["c"]), "swl land c#1").unwrap();
        let err = land.extend(&config, &set(&["a", "b", "c"])).unwrap_err();
        assert!(
            format!("{err:#}").starts_with("c is being landed"),
            "{err:#}"
        );
        drop(acquire(&config, &set(&["b"]), "swl land b#1").unwrap());
        drop(other);
        land.extend(&config, &set(&["a", "b", "c"])).unwrap();
        assert!(acquire(&config, &set(&["b"]), "swl bump").is_err());
        // Released, the repos are free; extended, held again.
        land.release();
        drop(acquire(&config, &set(&["a", "b", "c"]), "swl bump").unwrap());
        land.extend(&config, &set(&["b"])).unwrap();
        assert!(acquire(&config, &set(&["b"]), "swl bump").is_err());
        assert!(acquire(&config, &set(&["a"]), "swl bump").is_ok());
        // A shared handle extends the same locks, and holds them after the
        // first is dropped, until it releases them.
        let shared = land.share();
        shared.extend(&config, &set(&["a", "b"])).unwrap();
        drop(land);
        assert!(acquire(&config, &set(&["a"]), "swl bump").is_err());
        shared.release();
        drop(acquire(&config, &set(&["a", "b"]), "swl bump").unwrap());
    }

    #[test]
    fn a_dropped_lock_is_free_while_a_copy_of_its_descriptor_lives_on() {
        // A child that another thread is spawning holds a copy of every
        // descriptor until it execs; the clone stands in for it.
        let tmp = TempDir::new("swl-run-lock").unwrap();
        let config = config(&tmp, &["a"]);
        let first = acquire(&config, &set(&["a"]), "swl land a#1").unwrap();
        let copy = first.held()[0].1.0.try_clone().unwrap();
        drop(first);
        let second = acquire(&config, &set(&["a"]), "swl bump").unwrap();
        drop(copy);
        drop(second);
    }
}
