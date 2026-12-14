use std::{
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail};

/// The git binary: the package sets `SWL_GIT` at build time.
pub const GIT: &str = match option_env!("SWL_GIT") {
    Some(g) => g,
    None => "git",
};

/// A command running [`GIT`]. In the unit tests it is isolated from the
/// user's git config and from the caller's repository environment, so that
/// they behave the same on every machine, in the sandbox and from a git
/// hook.
pub fn command() -> Command {
    let cmd = Command::new(GIT);
    #[cfg(test)]
    let cmd = isolated(cmd);
    cmd
}

/// Where git runs a command that needs no repository (`check-ref-format`,
/// `ls-remote` of a URL, `init` of an absolute path): a directory that
/// always exists, so that such a command does not fail when the current
/// directory was removed ("Unable to read current working directory").
pub const NO_REPO_DIR: &str = "/";

/// [`command`] run in [`NO_REPO_DIR`], for a git command that needs no
/// repository, or only those it names by absolute path (`-C <dir>`).
pub fn command_without_repo() -> Command {
    let mut cmd = command();
    cmd.current_dir(NO_REPO_DIR);
    cmd
}

/// git's repository variables, the list `git rev-parse --local-env-vars`
/// prints (git's `local_repo_env`): `GIT_DIR`, `GIT_WORK_TREE`,
/// `GIT_INDEX_FILE` and the like, which a git hook exports and which would
/// point a test's git at the caller's repository. Hard-coded rather than
/// asked of git, which [`command`] would do on every call; a unit test
/// checks that it is the list of the git the tests run.
#[cfg(test)]
pub const REPO_ENV: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// Makes `cmd`, a git, read no system or global config: no `~/.gitconfig`,
/// no `$XDG_CONFIG_HOME/git/config`, no system attributes, no global ignore
/// or attributes file (`$XDG_CONFIG_HOME/git/ignore`, which git reads even
/// with no global config), nor config passed through the environment; and
/// no repository from the environment ([`REPO_ENV`]).
#[cfg(test)]
fn isolated(mut cmd: Command) -> Command {
    for var in REPO_ENV.iter().chain(&["GIT_CONFIG_SYSTEM"]) {
        cmd.env_remove(var);
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", "/dev/null")
        .env("XDG_CONFIG_HOME", "/dev/null");
    cmd
}

/// `git status --porcelain` with all changes and untracked files, whatever
/// the git config says of untracked files (`status.showUntrackedFiles`) or
/// submodules: what removing a checkout would lose.
pub const STATUS_PORCELAIN: [&str; 4] = [
    "status",
    "--porcelain",
    "--untracked-files=normal",
    "--ignore-submodules=none",
];

/// Runs git in `dir`; stdout without the trailing newline, or an error with
/// git's stderr.
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    run_git(command(), dir, args)
}

/// [`git`] that never prompts for credentials (`GIT_TERMINAL_PROMPT=0`):
/// a push that needs some fails instead, for the owner to run.
pub fn git_no_prompt(dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = command();
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    run_git(cmd, dir, args)
}

/// [`git`] with `GIT_EDITOR=true`, whatever the caller's: a command that
/// would open an editor (`git rebase --continue`) keeps the message as it
/// is, and never waits for one.
pub fn git_no_editor(dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = command();
    cmd.env("GIT_EDITOR", "true");
    run_git(cmd, dir, args)
}

fn run_git(mut cmd: Command, dir: &Path, args: &[&str]) -> Result<String> {
    let out = crate::logging::output(cmd.arg("-C").arg(dir).args(args))
        .with_context(|| format!("running {GIT}"))?;
    if !out.status.success() {
        bail!(
            "git -C {} {} failed: {}",
            dir.display(),
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Like [`git`], but `None` when git fails.
pub fn git_ok(dir: &Path, args: &[&str]) -> Option<String> {
    git(dir, args).ok()
}

/// The first 12 characters of a revision, for messages; never splits a
/// character, whatever the input.
pub fn short(rev: &str) -> &str {
    rev.get(..12).unwrap_or(rev)
}

/// The commits of `rev` that are pushed nowhere, as `<short sha> <subject>`,
/// newest first: those on no remote-tracking branch of `remote` (the one
/// the command fetched, or would fetch but for `--no-fetch`; none counts
/// without it) in the repository at `dir`, not in `recorded` (the remote
/// commit that swl recorded the branch or checkout came from, [`record`]),
/// whose change is not on the remote branch `tracking` either (by patch id,
/// as `git cherry` tells it). So the old commits of a branch that was
/// rebased and force-pushed count as pushed: by their patch, or, whatever
/// the rebase made of them, by the record. Without a record, amended ones,
/// or a rebase that resolved conflicts, do not. An empty commit is never
/// the same patch as another (all empty commits have one patch id): it is
/// pushed only when on a remote branch or in the record.
pub fn unpushed(
    dir: &Path,
    rev: &str,
    remote: Option<&str>,
    tracking: Option<&str>,
    recorded: Option<&str>,
) -> Result<Vec<String>> {
    let remotes = remote.map(|r| format!("--remotes={r}"));
    let mut args = vec!["log", "--format=%H %h %s", rev];
    if remotes.is_some() || recorded.is_some() {
        args.push("--not");
    }
    if let Some(remotes) = &remotes {
        args.push(remotes);
    }
    if let Some(recorded) = recorded {
        args.push(recorded);
    }
    let log = git(dir, &args)?;
    if log.is_empty() {
        return Ok(Vec::new());
    }
    let mut equivalent = Vec::new();
    if let Some(t) = tracking {
        for sha in git(dir, &["cherry", t, rev])?
            .lines()
            .filter_map(|l| l.strip_prefix("- "))
        {
            if changes_something(dir, sha)? {
                equivalent.push(sha.to_string());
            }
        }
    }
    Ok(log
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(sha, _)| !equivalent.iter().any(|e| e == sha))
        .map(|(_, line)| line.to_string())
        .collect())
}

/// The record of the remote commit a branch came from:
/// `branch.<branch>.swlRemote` in the repository's config, which `git
/// branch -D` drops and `git branch -m` moves with the branch.
fn branch_record_key(branch: &str) -> String {
    format!("branch.{branch}.swlRemote")
}

/// The record of the remote commit a detached worktree came from: this file
/// in the worktree's own git directory (`<common dir>/worktrees/<id>`),
/// which goes with the worktree.
const WORKTREE_RECORD: &str = "swl-remote";

/// `sha` as a commit of the repository at `dir`, when it has it: a record
/// whose commit is gone (garbage-collected) is no record.
fn present_commit(dir: &Path, sha: &str) -> Option<String> {
    let sha = sha.trim();
    if !is_rev(sha) {
        return None;
    }
    git_ok(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{sha}^{{commit}}"),
        ],
    )
}

/// The remote commit recorded for the local `branch` of the repository at
/// `dir` ([`record_branch`]).
pub fn branch_record(dir: &Path, branch: &str) -> Option<String> {
    let sha = git_ok(dir, &["config", "--get", &branch_record_key(branch)])?;
    present_commit(dir, &sha)
}

/// Records that the local `branch` of the repository at `dir` is, or came
/// from, the remote commit `sha`: what it contains counts as pushed
/// ([`unpushed`]).
pub fn record_branch(dir: &Path, branch: &str, sha: &str) -> Result<()> {
    git(dir, &["config", &branch_record_key(branch), sha]).map(|_| ())
}

/// Drops the record of `branch`, for a branch deleted otherwise than by
/// `git branch -D` (`git update-ref -d`), so that a new branch of that name
/// does not inherit it. A record that is not there is no error.
pub fn forget_branch_record(dir: &Path, branch: &str) {
    let _ = git(dir, &["config", "--unset-all", &branch_record_key(branch)]);
}

/// The own git directory of the linked worktree at `dir`; `None` for a main
/// working tree, whose git directory is the common one.
fn worktree_git_dir(dir: &Path) -> Option<PathBuf> {
    let own = PathBuf::from(git_ok(dir, &["rev-parse", "--absolute-git-dir"])?);
    let common = dir.join(git_ok(dir, &["rev-parse", "--git-common-dir"])?);
    let (own, common) = (own.canonicalize().ok()?, common.canonicalize().ok()?);
    (own != common).then_some(own)
}

/// The remote commit recorded in the worktree git directory `git_dir`, of
/// the repository at `dir`.
fn worktree_record(dir: &Path, git_dir: &Path) -> Option<String> {
    let sha = std::fs::read_to_string(git_dir.join(WORKTREE_RECORD)).ok()?;
    present_commit(dir, &sha)
}

/// The remote commit recorded for the checkout at `dir`: its branch's
/// ([`branch_record`]), or, detached, its worktree's.
pub fn checkout_record(dir: &Path) -> Option<String> {
    match git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]) {
        Some(b) => branch_record(dir, &b),
        None => worktree_record(dir, &worktree_git_dir(dir)?),
    }
}

/// Records that the checkout at `dir` is, or came from, the remote commit
/// `sha`: on its branch ([`record_branch`]), or, detached, in its
/// worktree's git directory. A detached main working tree gets no record.
pub fn record(dir: &Path, sha: &str) -> Result<()> {
    match git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]) {
        Some(b) => record_branch(dir, &b, sha),
        None => {
            let Some(git_dir) = worktree_git_dir(dir) else {
                return Ok(());
            };
            let file = git_dir.join(WORKTREE_RECORD);
            std::fs::write(&file, format!("{sha}\n"))
                .with_context(|| format!("writing {}", file.display()))
        }
    }
}

/// The remote commit recorded for the worktree of `source` at `path`, whose
/// directory may be gone: its git directory is the one under
/// `<common dir>/worktrees/` whose `gitdir` points to `<path>/.git`.
pub fn gone_worktree_record(source: &Path, path: &Path) -> Option<String> {
    let common = source.join(git_ok(source, &["rev-parse", "--git-common-dir"])?);
    let link = path.join(".git");
    std::fs::read_dir(common.join("worktrees"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|d| {
            std::fs::read_to_string(d.join("gitdir"))
                .is_ok_and(|g| Path::new(g.trim_end_matches('\n')) == link)
        })
        .and_then(|d| worktree_record(source, &d))
}

/// Records HEAD for the checkout at `dir`, on `branch`, when the head of
/// `refs/remotes/<remote>/<branch>` contains it and the record does not
/// already: the command found the checkout's commits on the remote, so
/// they count as pushed should the branch be force-pushed elsewhere later.
/// HEAD, not the remote's head, so that the local branch keeps the recorded
/// commit from garbage collection once the remote's is gone. Nothing for a
/// detached checkout or one ahead of, or diverged from, the remote's branch.
pub fn refresh_record(dir: &Path, remote: &str) -> Result<()> {
    let Some(branch) = git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]) else {
        return Ok(());
    };
    let tracking = format!("refs/remotes/{remote}/{branch}^{{commit}}");
    let Some(theirs) = git_ok(dir, &["rev-parse", "--verify", "--quiet", &tracking]) else {
        return Ok(());
    };
    let contains_head =
        |rev: &str| git_ok(dir, &["merge-base", "--is-ancestor", "HEAD", rev]).is_some();
    if contains_head(&theirs) && !branch_record(dir, &branch).is_some_and(|r| contains_head(&r)) {
        record_branch(dir, &branch, &git(dir, &["rev-parse", "HEAD"])?)?;
    }
    Ok(())
}

/// After a push of `rev` to the remote's `branch` from the repository at
/// `dir`: records it for the local `branch`, when that is at it. A local
/// branch elsewhere (not moved to a rebased head) keeps its record.
pub fn record_push(dir: &Path, branch: &str, rev: &str) -> Result<()> {
    let sha = git(dir, &["rev-parse", &format!("{rev}^{{commit}}")])?;
    let local = format!("refs/heads/{branch}");
    if git_ok(dir, &["rev-parse", "--verify", "--quiet", &local]).as_deref() != Some(&sha) {
        return Ok(());
    }
    record_branch(dir, branch, &sha)
}

/// Whether the MR of a branch was force-pushed from elsewhere: the remote
/// commit it came from, `recorded`, is not in its remote branch `tracking`
/// any more.
pub fn force_pushed(dir: &Path, recorded: &str, tracking: &str) -> bool {
    git_ok(dir, &["merge-base", "--is-ancestor", recorded, tracking]).is_none()
}

/// The refusal of a branch whose MR was force-pushed from elsewhere while
/// it holds commits of its own: `what` (where the branch is), the local
/// commits only (those not in `recorded`, the remote commit it came from),
/// and the remedies, never a bare `swl publish`: keep them, rebased onto
/// the MR head `tracking` (`<remote>/<branch>`) in `checkout` (or a
/// checkout of the branch, when `None`), then publish; or drop them with
/// the branch of `source`, after `swl ws remove --force` when it is
/// checked out.
pub fn force_pushed_message(
    what: &str,
    commits: &[String],
    source: &Path,
    branch: &str,
    tracking: &str,
    recorded: &str,
    checkout: Option<&Path>,
) -> String {
    let rebase = format!("rebase --onto {tracking} {} {branch}", short(recorded));
    let (keep, drop) = match checkout {
        Some(dir) => (
            format!("git -C {} {rebase}", dir.display()),
            format!(
                "swl ws remove --force, then git -C {} branch -D {branch}",
                source.display()
            ),
        ),
        None => (
            format!("git {rebase} in a checkout of {branch}"),
            format!("git -C {} branch -D {branch}", source.display()),
        ),
    };
    format!(
        "{what}: its MR was force-pushed from elsewhere ({tracking} does not have {}, which \
         {branch} came from), and {branch} has commits of its own, on no remote branch:\n  {}\n\
         to keep them: {keep}, then swl publish; to drop them: {drop}",
        short(recorded),
        commits.join("\n  ")
    )
}

/// Whether the (non-merge) commit `sha` changes any file:
/// `git diff-tree --quiet` exits 1 when it does.
pub(crate) fn changes_something(dir: &Path, sha: &str) -> Result<bool> {
    let out = crate::logging::output(command().arg("-C").arg(dir).args([
        "diff-tree",
        "--quiet",
        "--root",
        "-r",
        sha,
    ]))
    .with_context(|| format!("running {GIT}"))?;
    match out.status.code() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => bail!(
            "git -C {} diff-tree --quiet --root -r {sha} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

/// How far a head is behind its base ([`behind`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Behind {
    /// The commits of the base that the head lacks.
    pub commits: u64,
    /// The base changes `flake.lock` since its merge base with the head
    /// ([`base_lock_moved`]).
    pub lock_moved: bool,
}

impl Behind {
    /// `behind <base> by N`, and when the base moved `flake.lock` since the
    /// merge base, `; <base> moved flake.lock since the merge base (a bump
    /// or a landing)`.
    pub fn describe(&self, base: &str) -> String {
        let mut s = format!("behind {base} by {}", self.commits);
        if self.lock_moved {
            s.push_str(&format!(
                "; {base} moved flake.lock since the merge base (a bump or a landing)"
            ));
        }
        s
    }
}

/// How far `head` is behind `base` in the repository at `dir`: `None` when
/// `head` contains `base`, or when either ref is unknown.
pub fn behind(dir: &Path, head: &str, base: &str) -> Option<Behind> {
    let count = git_ok(dir, &["rev-list", "--count", &format!("{head}..{base}")])?;
    let commits: u64 = count.parse().ok()?;
    if commits == 0 {
        return None;
    }
    let lock_moved = base_lock_moved(dir, head, base).unwrap_or(false);
    Some(Behind {
        commits,
        lock_moved,
    })
}

/// Whether `base` changes `flake.lock` since its merge base with `head`: a
/// bump (or a landing) that the head's CI did not test.
pub fn base_lock_moved(dir: &Path, head: &str, base: &str) -> Result<bool> {
    let mb = git(dir, &["merge-base", head, base])?;
    Ok(!git(dir, &["diff", "--name-only", &mb, base, "--", "flake.lock"])?.is_empty())
}

/// A full revision: 40 lower-case hex digits.
pub fn is_rev(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A valid branch name (`git check-ref-format --branch`), not an option.
pub fn valid_branch(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && crate::logging::status(
            command_without_repo()
                .args(["check-ref-format", "--branch", name])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        )
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::TempDir;

    fn g(dir: &Path, args: &[&str]) -> String {
        let out = command()
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn unpushed_counts_the_fetched_remote_and_the_same_patch_but_no_empty_commit() {
        let tmp = TempDir::new("swl-git-test").unwrap();
        let dir = tmp.path();
        g(dir, &["init", "-q", "-b", "master"]);
        std::fs::write(dir.join("a"), "a").unwrap();
        g(dir, &["add", "a"]);
        g(dir, &["commit", "-qm", "base"]);
        g(dir, &["update-ref", "refs/remotes/origin/master", "HEAD"]);
        // Local: a change, then an empty commit.
        g(dir, &["switch", "-q", "-c", "feature"]);
        std::fs::write(dir.join("b"), "b").unwrap();
        g(dir, &["add", "b"]);
        g(dir, &["commit", "-qm", "change"]);
        let change = g(dir, &["rev-parse", "HEAD"]);
        g(dir, &["commit", "-q", "--allow-empty", "-m", "local empty"]);
        let empty = g(dir, &["log", "-1", "--format=%h local empty"]);
        let local = g(dir, &["rev-parse", "HEAD"]);
        // origin/feature: the same change as another commit, and an empty one.
        g(dir, &["switch", "-q", "--detach", "master"]);
        g(dir, &["cherry-pick", change.as_str()]);
        g(dir, &["commit", "-q", "--amend", "-m", "change, rebased"]);
        g(dir, &["commit", "-q", "--allow-empty", "-m", "their empty"]);
        g(dir, &["update-ref", "refs/remotes/origin/feature", "HEAD"]);
        // Another remote that has it all, which this run did not fetch.
        g(dir, &["update-ref", "refs/remotes/other/feature", &local]);
        let tracking = Some("refs/remotes/origin/feature");

        assert_eq!(
            unpushed(dir, &local, Some("origin"), tracking, None).unwrap(),
            [empty]
        );
        assert_eq!(
            unpushed(dir, &local, Some("other"), None, None).unwrap(),
            [""; 0]
        );
        // Without the remote branch, both; without a remote, the base too.
        assert_eq!(
            unpushed(dir, &local, Some("origin"), None, None)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(unpushed(dir, &local, None, None, None).unwrap().len(), 3);
        // On the fetched remote's branches, an empty commit is pushed.
        g(dir, &["update-ref", "refs/remotes/origin/feature", &local]);
        assert_eq!(
            unpushed(dir, &local, Some("origin"), tracking, None).unwrap(),
            [""; 0]
        );
    }

    /// A commit of `file` with `value` in the checkout at `dir`; its sha.
    fn commit(dir: &Path, file: &str, value: &str, subject: &str) -> String {
        std::fs::write(dir.join(file), value).unwrap();
        g(dir, &["add", file]);
        g(dir, &["commit", "-qm", subject]);
        g(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn the_recorded_remote_commit_counts_as_pushed_whatever_the_rebase_made_of_it() {
        let tmp = TempDir::new("swl-git-test").unwrap();
        let dir = tmp.path();
        g(dir, &["init", "-q", "-b", "master"]);
        let base = commit(dir, "a", "a", "base");
        g(dir, &["update-ref", "refs/remotes/origin/master", &base]);
        // Joined: a change and a version bump, as the remote had them.
        g(dir, &["switch", "-q", "-c", "feature"]);
        commit(dir, "notes", "a change", "a change");
        let joined = commit(dir, "version", "0.15.1", "version 0.15.1");
        record(dir, &joined).unwrap();
        assert_eq!(branch_record(dir, "feature").as_deref(), Some(&*joined));
        assert_eq!(checkout_record(dir).as_deref(), Some(&*joined));
        // Rebased elsewhere: the bump redone with another version, the
        // change's patch changed; force-pushed.
        g(dir, &["switch", "-q", "--detach", &base]);
        commit(dir, "other", "o", "other");
        commit(dir, "notes", "a change, reworked", "a change");
        let theirs = commit(dir, "version", "0.16.2", "version 0.16.2");
        g(dir, &["update-ref", "refs/remotes/origin/feature", &theirs]);
        g(dir, &["switch", "-q", "feature"]);
        let tracking = Some("refs/remotes/origin/feature");
        assert!(force_pushed(dir, &joined, &theirs));
        assert!(!force_pushed(dir, &joined, &joined));

        // By patch alone both old commits are pushed nowhere; with the
        // record, none.
        let old = unpushed(dir, "HEAD", Some("origin"), tracking, None).unwrap();
        assert_eq!(old.len(), 2, "{old:?}");
        let rec = checkout_record(dir);
        assert_eq!(
            unpushed(dir, "HEAD", Some("origin"), tracking, rec.as_deref()).unwrap(),
            [""; 0]
        );
        // A commit of its own on top is still pushed nowhere, alone.
        commit(dir, "local", "mine", "local work");
        let mine = g(dir, &["log", "-1", "--format=%h local work"]);
        assert_eq!(
            unpushed(dir, "HEAD", Some("origin"), tracking, rec.as_deref()).unwrap(),
            [mine]
        );

        // `git branch -m` moves the record, `git branch -D` drops it.
        g(dir, &["branch", "-m", "feature", "renamed"]);
        assert_eq!(branch_record(dir, "renamed").as_deref(), Some(&*joined));
        assert_eq!(branch_record(dir, "feature"), None);
        g(dir, &["switch", "-q", "--detach"]);
        g(dir, &["branch", "-q", "-D", "renamed"]);
        assert_eq!(branch_record(dir, "renamed"), None);
        // A record of a commit that is not here is no record.
        record_branch(dir, "master", &"0".repeat(40)).unwrap();
        assert_eq!(branch_record(dir, "master"), None);
        forget_branch_record(dir, "master");
        forget_branch_record(dir, "master");
        assert_eq!(
            git_ok(dir, &["config", "--get", "branch.master.swlRemote"]),
            None
        );
    }

    #[test]
    fn a_detached_worktree_keeps_its_record_in_its_own_git_dir() {
        let tmp = TempDir::new("swl-git-test").unwrap();
        let source = tmp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        g(&source, &["init", "-q", "-b", "master"]);
        let base = commit(&source, "a", "a", "base");
        let joined = commit(&source, "b", "b", "merged");
        g(&source, &["switch", "-q", "--detach", &base]);
        g(&source, &["branch", "-q", "-f", "master", &base]);
        g(
            &source,
            &["update-ref", "refs/remotes/origin/master", &base],
        );
        // A detached main working tree gets no record.
        record(&source, &base).unwrap();
        assert_eq!(checkout_record(&source), None);

        let wt = tmp.path().join("ws").join("zw");
        let wt_s = wt.to_string_lossy().into_owned();
        g(
            &source,
            &["worktree", "add", "-q", "--detach", &wt_s, &joined],
        );
        record(&wt, &joined).unwrap();
        let wt = wt.canonicalize().unwrap();
        assert_eq!(checkout_record(&wt).as_deref(), Some(&*joined));
        assert_eq!(
            unpushed(&wt, "HEAD", Some("origin"), None, None)
                .unwrap()
                .len(),
            1
        );
        let rec = checkout_record(&wt);
        assert_eq!(
            unpushed(&wt, "HEAD", Some("origin"), None, rec.as_deref()).unwrap(),
            [""; 0]
        );
        // Its directory gone, the record is found by its registration.
        std::fs::remove_dir_all(&wt).unwrap();
        assert_eq!(
            gone_worktree_record(&source, &wt).as_deref(),
            Some(&*joined)
        );
        assert_eq!(gone_worktree_record(&source, &tmp.path().join("x")), None);
        // And goes with it.
        g(&source, &["worktree", "prune"]);
        assert_eq!(gone_worktree_record(&source, &wt), None);
    }

    #[test]
    fn the_record_is_refreshed_when_the_remote_branch_contains_head_and_pushed_when_at_it() {
        let tmp = TempDir::new("swl-git-test").unwrap();
        let dir = tmp.path();
        g(dir, &["init", "-q", "-b", "feature"]);
        let one = commit(dir, "a", "1", "one");
        let two = commit(dir, "a", "2", "two");
        g(dir, &["reset", "-q", "--hard", &one]);
        // Behind the remote's branch: HEAD is recorded, which the local
        // branch keeps; a record that contains HEAD already stays.
        g(dir, &["update-ref", "refs/remotes/origin/feature", &two]);
        refresh_record(dir, "origin").unwrap();
        assert_eq!(branch_record(dir, "feature").as_deref(), Some(&*one));
        record_branch(dir, "feature", &two).unwrap();
        refresh_record(dir, "origin").unwrap();
        assert_eq!(branch_record(dir, "feature").as_deref(), Some(&*two));
        // Ahead of it, or without it: not.
        g(dir, &["update-ref", "refs/remotes/origin/feature", &one]);
        g(dir, &["reset", "-q", "--hard", &two]);
        forget_branch_record(dir, "feature");
        refresh_record(dir, "origin").unwrap();
        refresh_record(dir, "upstream").unwrap();
        assert_eq!(branch_record(dir, "feature"), None);
        // A push records the pushed head for a local branch at it only.
        record_push(dir, "feature", &one).unwrap();
        assert_eq!(branch_record(dir, "feature"), None);
        record_push(dir, "feature", "HEAD").unwrap();
        assert_eq!(branch_record(dir, "feature").as_deref(), Some(&*two));
        record_push(dir, "gone", "HEAD").unwrap();
        assert_eq!(branch_record(dir, "gone"), None);
    }

    #[test]
    fn revisions_and_branches() {
        assert_eq!(short("0123456789abcdef"), "0123456789ab");
        assert_eq!(short("abc"), "abc");
        // A multi-byte character across byte 12 is not split.
        assert_eq!(short("aaaaaaaaaaaé"), "aaaaaaaaaaaé");
        assert!(is_rev(&"a".repeat(40)));
        assert!(!is_rev(&"A".repeat(40)));
        assert!(!is_rev("."));
        assert!(valid_branch("swan-lake-current"));
        assert!(valid_branch("feature/x"));
        for bad in ["", "-x", "--upload-pack=x", "a..b", "a b", "a~1", "x.lock"] {
            assert!(!valid_branch(bad), "{bad}");
        }
    }

    #[test]
    fn repo_env_is_the_list_of_gits_repository_variables() {
        let out = Command::new(GIT)
            .args(["rev-parse", "--local-env-vars"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let git: std::collections::BTreeSet<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .collect();
        let ours = REPO_ENV.iter().map(|v| v.to_string()).collect();
        assert_eq!(git, ours, "update REPO_ENV to this git's list");
    }

    /// Every file below `dir` with its contents.
    fn files(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut all = std::collections::BTreeMap::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for entry in std::fs::read_dir(&d).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    todo.push(path);
                } else {
                    all.insert(path.clone(), std::fs::read(&path).unwrap());
                }
            }
        }
        all
    }

    /// As from a git hook: with the caller's repository in `GIT_DIR`,
    /// `GIT_WORK_TREE` and `GIT_INDEX_FILE`, a test that makes and commits
    /// to repositories of its own passes, and the caller's is unchanged.
    #[test]
    fn the_callers_repository_env_reaches_no_test_git() {
        let tmp = TempDir::new("swl-git-env-test").unwrap();
        let other = tmp.path();
        g(other, &["init", "-q", "-b", "master"]);
        std::fs::write(other.join("a"), "a").unwrap();
        g(other, &["add", "a"]);
        g(other, &["commit", "-qm", "theirs"]);
        let before = files(other);
        let test =
            "git::tests::unpushed_counts_the_fetched_remote_and_the_same_patch_but_no_empty_commit";
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--test-threads=1"])
            .env("GIT_DIR", other.join(".git"))
            .env("GIT_WORK_TREE", other)
            .env("GIT_INDEX_FILE", other.join(".git/index"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{out:?}");
        assert!(stdout.contains("1 passed"), "{stdout}");
        assert!(files(other) == before, "the caller's repository changed");
    }
}
