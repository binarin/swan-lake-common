//! A scratch git repository with commits of common as Forgejo has them,
//! those of open MRs included: Forgejo gives any commit by its ID, and
//! public repos without a login.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::{
    consumers::COMMON_REPO,
    forge::{git_base, slug},
    git::{command, git, git_ok},
    merge_driver::git_args_with_attr_source,
    tempdir::TempDir,
};

/// The lock-entry binary: the package sets `SWL_LOCK_ENTRY` at build time.
const LOCK_ENTRY: &str = match option_env!("SWL_LOCK_ENTRY") {
    Some(p) => p,
    None => "lock-entry",
};

const MASTER: &str = "refs/heads/master";

pub fn forge_url(repo: &str) -> String {
    format!("{}/{}", git_base().trim_end_matches('/'), slug(repo))
}

pub fn forge_flake(repo: &str, rev: &str) -> String {
    format!("git+{}?rev={rev}&shallow=1", forge_url(repo))
}

pub struct CommonRepo {
    dir: PathBuf,
    _tmp: Option<TempDir>,
}

impl CommonRepo {
    /// In a temporary directory, removed on drop.
    pub fn scratch() -> Result<Self> {
        let tmp = TempDir::new("swl-common")?;
        let repo = Self::create(tmp.path())?;
        Ok(Self {
            _tmp: Some(tmp),
            ..repo
        })
    }

    /// In `dir`, which is kept.
    pub fn create(dir: &Path) -> Result<Self> {
        let path = dir.to_string_lossy();
        git(
            Path::new(crate::git::NO_REPO_DIR),
            &["init", "--quiet", "--bare", "--initial-branch=none", &path],
        )?;
        Ok(Self {
            dir: dir.to_path_buf(),
            _tmp: None,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Fetches `specs` (refspecs or commit IDs) from Forgejo.
    pub fn fetch(&self, options: &[&str], specs: &[&str]) -> Result<()> {
        let url = forge_url(COMMON_REPO);
        let args = [&["fetch", "--quiet", "--no-tags"], options, &[&url], specs].concat();
        git(&self.dir, &args)
            .map(|_| ())
            .with_context(|| format!("fetching {} of {COMMON_REPO}", specs.join(", ")))
    }

    /// Common's current master, fetched with its history.
    pub fn master(&self) -> Result<String> {
        self.fetch(&[], &[&format!("+{MASTER}:{MASTER}")])?;
        git(&self.dir, &["rev-parse", "--verify", MASTER])
    }

    /// Whether `tip` contains `commit`; false when either is not fetched.
    pub fn contains(&self, tip: &str, commit: &str) -> bool {
        crate::git::is_ancestor(&self.dir, commit, tip)
    }

    pub fn lock_at(&self, rev: &str) -> Result<Value> {
        crate::check::lock_at(&self.dir, rev)?
            .with_context(|| format!("{COMMON_REPO} has no flake.lock at {rev}"))
    }

    /// A merge commit of `locked` into `master`; `None` when they conflict.
    /// Its identity and dates come from the two commits, so that every job
    /// that makes it has the same commit.
    pub fn merge(&self, master: &str, locked: &str) -> Result<Option<String>> {
        let (tree, conflicts) = self.merge_tree(master, locked, master)?;
        if !conflicts.is_empty() {
            return Ok(None);
        }
        let times = git(
            &self.dir,
            &["log", "--no-walk", "--format=%ct", master, locked],
        )?;
        let time = times
            .lines()
            .filter_map(|t| t.parse::<i64>().ok())
            .max()
            .context("the merged commits have no time")?;
        let date = format!("{time} +0000");
        let mut cmd = own_config(command());
        for who in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{who}_NAME"), "swl")
                .env(format!("GIT_{who}_EMAIL"), "swl@localhost")
                .env(format!("GIT_{who}_DATE"), &date);
        }
        cmd.arg("-C").arg(&self.dir).args([
            "commit-tree",
            "--no-gpg-sign",
            "-p",
            master,
            "-p",
            locked,
            "-m",
            &format!("Test merge of {locked} into {master}"),
            &tree,
        ]);
        let out = crate::logging::output(&mut cmd).context("running git commit-tree")?;
        if !out.status.success() {
            bail!(
                "git commit-tree failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let commit = String::from_utf8_lossy(&out.stdout).trim().to_string();
        // Nix wants the commit on a branch, and HEAD on an existing one.
        git(&self.dir, &["update-ref", "refs/heads/none", &commit])?;
        Ok(Some(commit))
    }

    /// The tree of the merge of `theirs` into `ours`, and the files in
    /// conflict. `.gitattributes` is read from `attributes`.
    pub fn merge_tree(
        &self,
        ours: &str,
        theirs: &str,
        attributes: &str,
    ) -> Result<(String, Vec<String>)> {
        let mut cmd = own_config(command());
        cmd.arg("-C")
            .arg(&self.dir)
            .args(git_args_with_attr_source(attributes)?)
            .args([
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                ours,
                theirs,
            ]);
        let out = crate::logging::output(&mut cmd).context("running git merge-tree")?;
        if !matches!(out.status.code(), Some(0 | 1)) {
            bail!(
                "git merge-tree {ours} {theirs} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut lines = text.lines().filter(|l| !l.is_empty()).map(str::to_string);
        let tree = lines.next().context("git merge-tree printed no tree")?;
        Ok((tree, lines.collect()))
    }

    pub fn ahead(&self, of: &str, tip: &str) -> Result<u64> {
        git(&self.dir, &["rev-list", "--count", &format!("{of}..{tip}")])?
            .parse()
            .context("git rev-list --count")
    }

    pub fn resolve(&self, rev: &str) -> Option<String> {
        git_ok(&self.dir, &["rev-parse", "--verify", "--quiet", rev])
    }
}

/// Git without the machine's config, which may change a merge's result.
fn own_config(mut cmd: std::process::Command) -> std::process::Command {
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    cmd
}

/// Runs lock-entry; an error with its message when it fails.
pub fn lock_entry(args: &[&str], lock: &Path, repo: &Path) -> Result<()> {
    let mut cmd = std::process::Command::new(LOCK_ENTRY);
    cmd.args(args)
        .arg("--repo")
        .arg(repo)
        .arg("--lock")
        .arg(lock);
    let out = crate::logging::output(&mut cmd).with_context(|| format!("running {LOCK_ENTRY}"))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}
