//! `swl ws add`: a git worktree in the workspace, from a freshly fetched
//! source, then `swl env`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use anyhow::{Context, Result, anyhow, bail};

use crate::{
    ancestry::RemoteHistory,
    config::Config,
    env::{self, shell_quote},
    git::{
        behind, branch_record, force_pushed, force_pushed_message, git, git_ok,
        gone_worktree_record, record, record_branch, short, unpushed, valid_branch,
    },
    lock::Lock,
    memo::Memo,
    remote_hosts,
    report::Report,
    style::Tone,
    workspace::{Checkout, Workspace, parse_shared_name},
    workspace_link,
    ws_prune::uncommitted,
};

/// Fetches each repository at most once per command; disabled by
/// `--no-fetch`. Shared by the threads of a command: a second fetch of a
/// repository that is being fetched waits for the first.
///
/// A [`Fetcher::memoised`] one, for the commands that list (`ls`,
/// `status`, `ws prune`), also asks each `ls-remote` once, and no more of a
/// host that could not be reached ([`remote_hosts`]), giving up a stalled
/// transfer.
pub struct Fetcher {
    enabled: bool,
    memoised: bool,
    /// By `(git common dir, remote)`: the error of a fetch that failed,
    /// given again to a later caller; worktrees of one source share their
    /// common dir.
    fetched: Memo<(PathBuf, String), Option<String>>,
    /// The output of each `ls-remote`, by `(git common dir, remote,
    /// pattern)`, in a memoised fetcher.
    listed: Memo<(PathBuf, String, String), Result<String, String>>,
    /// The declared sources' history, for the run.
    history: OnceLock<RemoteHistory>,
}

impl Fetcher {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            memoised: false,
            fetched: Memo::default(),
            listed: Memo::default(),
            history: OnceLock::new(),
        }
    }

    /// A fetcher that asks each `ls-remote` once and an unreachable host no
    /// more.
    pub fn memoised(enabled: bool) -> Self {
        Self {
            memoised: true,
            ..Self::new(enabled)
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The history of declared sources ([`RemoteHistory::branch_has`]),
    /// one for the run.
    pub fn history(&self) -> &RemoteHistory {
        self.history.get_or_init(|| match self.memoised {
            true => RemoteHistory::from_env().skipping_unreachable(),
            false => RemoteHistory::from_env(),
        })
    }

    /// `git fetch --prune <remote>` in the repository at `dir`, unless
    /// fetching is off or that repository and remote were fetched already
    /// (one that failed fails again, with its error).
    /// Pruned, so that a branch gone on the remote is gone here too, as
    /// status reads it, whatever the git config's `fetch.prune`.
    pub fn fetch(&self, dir: &Path, remote: &str) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let key = (common_dir(dir)?, remote.to_string());
        let failed = self.fetched.get_or(key, || {
            let fetched = self
                .remote_git(dir, remote, &["fetch", "--quiet", "--prune", remote])
                .with_context(|| {
                    format!(
                        "fetching {remote} in {} (pass --no-fetch to work on the refs already known)",
                        dir.display()
                    )
                });
            fetched.err().map(|e| format!("{e:#}"))
        });
        match failed {
            Some(e) => Err(anyhow!("{e}")),
            None => Ok(()),
        }
    }

    /// `git ls-remote <remote> <pattern>` in the repository at `dir`; once
    /// per run in a memoised fetcher.
    pub fn ls_remote(&self, dir: &Path, remote: &str, pattern: &str) -> Result<String> {
        let ask = || self.remote_git(dir, remote, &["ls-remote", remote, pattern]);
        if !self.memoised {
            return ask();
        }
        let key = (common_dir(dir)?, remote.to_string(), pattern.to_string());
        self.listed
            .get_or(key, || ask().map_err(|e| format!("{e:#}")))
            .map_err(anyhow::Error::msg)
    }

    /// git `args`, which talk to `remote`, in the repository at `dir`; in a
    /// memoised fetcher, not to a host that could not be reached, and given
    /// up when stalled.
    fn remote_git(&self, dir: &Path, remote: &str, args: &[&str]) -> Result<String> {
        if !self.memoised {
            return git(dir, args);
        }
        let url = git(dir, &["remote", "get-url", "--", remote])?;
        let turn = remote_hosts::reach(&url).map_err(anyhow::Error::msg)?;
        let out = git(dir, &[&remote_hosts::GIT_STALL_CONFIG[..], args].concat())?;
        if let Some(turn) = &turn {
            turn.answered();
        }
        Ok(out)
    }
}

/// The git common dir of the repository at `dir`, canonical.
fn common_dir(dir: &Path) -> Result<PathBuf> {
    let common = dir.join(git(dir, &["rev-parse", "--git-common-dir"])?);
    Ok(common.canonicalize().unwrap_or(common))
}

/// The remote a base such as `origin/master` names: the part before the first
/// `/`, when the repository at `dir` has a remote of that name.
pub fn base_remote(dir: &Path, base: &str) -> Result<Option<String>> {
    let Some((remote, _)) = base.split_once('/') else {
        return Ok(None);
    };
    let remotes = git(dir, &["remote"])?;
    Ok(remotes
        .lines()
        .any(|r| r == remote)
        .then(|| remote.to_string()))
}

/// Where a new worktree starts.
#[derive(Debug, Clone, Copy)]
pub enum Start<'a> {
    /// Detached at the repo's base.
    Base,
    /// On this branch: the local one, else one created from the remote's,
    /// else one created at the base.
    Branch(&'a str),
    /// Detached at this revision.
    Detached(&'a str),
    /// On this branch, the local one, else one created at this revision,
    /// with no upstream: an AGit MR's topic at its head, which no remote
    /// branch has.
    BranchAt(&'a str, &'a str),
}

fn rev(dir: &Path, refname: &str) -> Option<String> {
    git_ok(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{refname}^{{commit}}"),
        ],
    )
}

fn is_ancestor(dir: &Path, a: &str, b: &str) -> bool {
    git_ok(dir, &["merge-base", "--is-ancestor", a, b]).is_some()
}

/// A worktree of a source, as `git worktree list --porcelain` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    /// The full sha of its HEAD (none for a bare main one).
    pub head: Option<String>,
    /// The branch checked out, without `refs/heads/`.
    pub branch: Option<String>,
    pub locked: bool,
    /// Its directory is gone (and it is not locked): `git worktree prune`
    /// drops it.
    pub prunable: bool,
}

/// The worktrees of the repository at `source`, its main one included.
pub fn worktrees(source: &Path) -> Result<Vec<Worktree>> {
    Ok(parse_worktrees(&git(
        source,
        &["worktree", "list", "--porcelain"],
    )?))
}

fn parse_worktrees(text: &str) -> Vec<Worktree> {
    let mut out: Vec<Worktree> = Vec::new();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            out.push(Worktree {
                path: PathBuf::from(p),
                head: None,
                branch: None,
                locked: false,
                prunable: false,
            });
        } else if let Some(w) = out.last_mut() {
            if let Some(h) = line.strip_prefix("HEAD ") {
                w.head = Some(h.to_string());
            } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
                w.branch = Some(b.to_string());
            } else if line == "locked" || line.starts_with("locked ") {
                w.locked = true;
            } else if line == "prunable" || line.starts_with("prunable ") {
                w.prunable = true;
            }
        }
    }
    out
}

/// Clears what stands in the way of `git worktree add` at `dest` (of
/// `branch`, when an existing branch is checked out): a worktree registered
/// there, or one that has the branch. One whose directory is gone (left by
/// a workspace removed by hand) is dropped ([`drop_stale_worktree`]); one
/// that exists refuses with its state and how to free the branch
/// ([`held_branch`]), locked or not, and a locked one whose directory is
/// gone refuses. When the branch that would keep a detached one's commits
/// is invalid or taken, it refuses before dropping any. Other
/// registrations whose directories are gone (a worktree moved, on media
/// not mounted) are not touched.
fn clear_stale_worktrees(
    source: &Path,
    dest: &Path,
    branch: Option<&str>,
    remote: Option<&str>,
    report: &Report,
) -> Result<()> {
    let all = worktrees(source)?;
    let has_branch = |w: &Worktree| branch.is_some() && w.branch.as_deref() == branch;
    let blocking: Vec<&Worktree> = all
        .iter()
        .filter(|w| w.path == dest || has_branch(w))
        .collect();
    if let Some(w) = blocking.iter().find(|w| !w.prunable && has_branch(w)) {
        let branch = branch.expect("matched");
        if w.path.exists() {
            return Err(BranchHeld(held_branch(source, w, branch, remote)).into());
        }
        return Err(BranchHeld(format!(
            "branch {branch} is already checked out at {}{}",
            w.path.display(),
            if w.locked {
                " (locked: git worktree unlock it, or remove it)"
            } else {
                ""
            }
        ))
        .into());
    }
    let mut prunes = Vec::new();
    for w in blocking.iter().filter(|w| w.prunable) {
        prunes.push((w, stale_kept(source, w, remote)?));
    }
    for (w, kept) in prunes {
        drop_stale_worktree(source, w, kept, "swl ws add", report)?;
    }
    Ok(())
}

/// The refusal of a branch that another worktree has checked out, which
/// `swl ws add` completes when it picked the branch itself.
#[derive(Debug)]
struct BranchHeld(String);

impl std::fmt::Display for BranchHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BranchHeld {}

/// The refusal of `branch` of `source`, held by the worktree `w` whose
/// directory exists: whether that worktree is clean ([`uncommitted`]),
/// where the branch is against `<remote>/<branch>` ([`against_remote`]),
/// and the command that frees it, which works in a locked worktree too.
/// swl does not detach it itself.
fn held_branch(source: &Path, w: &Worktree, branch: &str, remote: Option<&str>) -> String {
    let (state, changes) = match uncommitted(&w.path) {
        Ok(changed) if changed.is_empty() => ("is clean".to_string(), String::new()),
        Ok(_) => (
            "has uncommitted or untracked files".to_string(),
            format!(
                "; uncommitted changes stay in that worktree: commit them first to have them \
                 on {branch}"
            ),
        ),
        Err(e) => (
            format!("could not be read ({e:#})"),
            "; check that worktree first".to_string(),
        ),
    };
    let against = remote.map_or(String::new(), |r| {
        format!(", and {}", against_remote(source, branch, r))
    });
    format!(
        "branch {branch} is already checked out at {}: that worktree {state}{against}\n\
         to free it: git -C {} switch --detach (the branch keeps its commits{changes})",
        w.path.display(),
        shell_quote(w.path.as_os_str())
    )
}

/// Where the local `branch` of `source` is against the remote's,
/// `<remote>/<branch>`, as the refs say: `B is at <remote>/B`, `is ahead of
/// <remote>/B by N`, `is behind <remote>/B by N`, `has diverged from
/// <remote>/B (ahead by N, behind by M)`, or `is not on <remote>`.
fn against_remote(source: &Path, branch: &str, remote: &str) -> String {
    let tracking = format!("{remote}/{branch}");
    if rev(source, &format!("refs/remotes/{tracking}")).is_none() {
        return format!("{branch} is not on {remote}");
    }
    let counts = git_ok(
        source,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("refs/heads/{branch}...refs/remotes/{tracking}"),
        ],
    );
    let parsed = counts.as_deref().and_then(|c| {
        let (a, b) = c.split_once('\t')?;
        Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))
    });
    match parsed {
        Some((0, 0)) => format!("{branch} is at {tracking}"),
        Some((ahead, 0)) => format!("{branch} is ahead of {tracking} by {ahead}"),
        Some((0, behind)) => format!("{branch} is behind {tracking} by {behind}"),
        Some((ahead, behind)) => {
            format!("{branch} has diverged from {tracking} (ahead by {ahead}, behind by {behind})")
        }
        None => format!("{branch} could not be compared with {tracking}"),
    }
}

/// What dropping the registration of the worktree `w` of `source`, whose
/// directory is gone, keeps: for a detached one, its commits pushed
/// nowhere ([`unpushed`], against the base `remote` and the remote commit
/// recorded in the worktree's git directory), on the new branch
/// `swl-kept/<workspace>-<checkout>`, with those commits. An error when
/// that branch name is invalid or taken.
fn stale_kept(
    source: &Path,
    w: &Worktree,
    remote: Option<&str>,
) -> Result<Option<(String, Vec<String>)>> {
    let (None, Some(head)) = (&w.branch, &w.head) else {
        return Ok(None);
    };
    let recorded = gone_worktree_record(source, &w.path);
    let commits = unpushed(source, head, remote, None, recorded.as_deref())?;
    if commits.is_empty() {
        return Ok(None);
    }
    let kept_branch = kept_branch_name(&w.path);
    check_kept_branch(source, &kept_branch, &w.path)?;
    Ok(Some((kept_branch, commits)))
}

/// Drops the registration of the worktree `w` of `source`, whose directory
/// is gone, with `git worktree remove` of just that registration, and says
/// so with its full HEAD; first the commits that `kept` names are kept on
/// its branch ([`stale_kept`]), said so too. `cmd` names the command in the
/// branch's reflog.
fn drop_stale_worktree(
    source: &Path,
    w: &Worktree,
    kept: Option<(String, Vec<String>)>,
    cmd: &str,
    report: &Report,
) -> Result<()> {
    let path = w.path.to_string_lossy();
    let head = w
        .head
        .as_deref()
        .map_or(String::new(), |h| format!(" at {h}"));
    let what = match &w.branch {
        Some(b) => format!(" (branch {b}{head})"),
        None if w.head.is_some() => format!(" (detached{head})"),
        None => String::new(),
    };
    if let (Some((kept_branch, _)), Some(head)) = (&kept, &w.head) {
        let kept_ref = format!("refs/heads/{kept_branch}");
        git(
            source,
            &[
                "update-ref",
                "-m",
                &format!("{cmd}: keep the commits of a detached worktree whose directory is gone"),
                &kept_ref,
                head,
                "",
            ],
        )
        .with_context(|| format!("keeping the commits of {path} on {kept_ref}"))?;
    }
    git(source, &["worktree", "remove", &path])?;
    let kept_note = kept.map_or(String::new(), |(kept_branch, commits)| {
        format!(
            "; its commits on no remote branch are kept on the branch {kept_branch}:\n  {}\n\
             git -C {} branch -D {kept_branch} drops them",
            commits.join("\n  "),
            source.display()
        )
    });
    report.say(
        Tone::Warn,
        format!(
            "pruned the worktree {path}{what} of {}, whose directory is gone (git worktree \
             remove){kept_note}",
            source.display()
        ),
    );
    Ok(())
}

/// Drops every registration of `source` whose directory is gone, each as
/// [`clear_stale_worktrees`] drops one (a detached one's commits pushed
/// nowhere kept first): `git worktree prune`, but nothing lost. One that
/// cannot be dropped so (its keeping branch invalid or taken, a git that
/// fails) is skipped, with a warning.
pub(crate) fn prune_stale_worktrees(
    source: &Path,
    remote: Option<&str>,
    cmd: &str,
    report: &Report,
) -> Result<()> {
    for w in worktrees(source)?.iter().filter(|w| w.prunable) {
        if let Err(e) = stale_kept(source, w, remote)
            .and_then(|kept| drop_stale_worktree(source, w, kept, cmd, report))
        {
            report.say(
                Tone::Warn,
                format!(
                    "warning: kept the worktree registration {} of {}, whose directory is gone: \
                     {e:#}",
                    w.path.display(),
                    source.display()
                ),
            );
        }
    }
    Ok(())
}

/// `swl-kept/<workspace>-<checkout>` for the worktree at `path`
/// (`<workspace>/<checkout>`).
pub(crate) fn kept_branch_name(path: &Path) -> String {
    let name = |p: Option<&Path>| {
        p.and_then(Path::file_name)
            .map_or(String::new(), |n| n.to_string_lossy().into_owned())
    };
    format!("swl-kept/{}-{}", name(path.parent()), name(Some(path)))
}

/// Refuses when `kept_branch`, to keep the commits of the detached worktree
/// at `path`, is not a valid branch name or exists already in `source`.
fn check_kept_branch(source: &Path, kept_branch: &str, path: &Path) -> Result<()> {
    if !valid_branch(kept_branch) {
        bail!(
            "{kept_branch:?}, the branch to keep the commits of the detached worktree {}, whose \
             directory is gone, is not a valid branch name; nothing was pruned",
            path.display()
        );
    }
    if rev(source, &format!("refs/heads/{kept_branch}")).is_some() {
        bail!(
            "the branch {kept_branch} of {}, to keep the commits of the detached worktree {}, \
             whose directory is gone, exists already: rename or delete it (git -C {0} branch), \
             then rerun; nothing was pruned",
            source.display(),
            path.display()
        );
    }
    Ok(())
}

/// Readies the existing local `branch`, which no worktree has checked out,
/// to be checked out: fast-forwarded when it is strictly behind the
/// remote's, reset to it when it diverged from it (a stale branch, left
/// at its old head when the remote's was rebased and force-pushed) and
/// said so; the remote's head is then recorded for it, as when it is at
/// the remote's already ([`record_branch`]). A diverged branch with commits
/// that are pushed nowhere ([`unpushed`], the recorded remote commit it
/// came from counting as pushed) is refused, naming them; nothing is lost.
fn existing_branch(
    source: &Path,
    remote: Option<&str>,
    branch: &str,
    report: &Report,
) -> Result<String> {
    let local = rev(source, &format!("refs/heads/{branch}")).expect("checked by the caller");
    let Some(remote) = remote else {
        return Ok(format!("existing branch {branch}"));
    };
    let tracking = format!("{remote}/{branch}");
    let Some(theirs) = rev(source, &format!("refs/remotes/{tracking}")) else {
        return Ok(format!("existing branch {branch}"));
    };
    if theirs == local {
        record_branch(source, branch, &theirs)?;
    }
    if theirs == local || is_ancestor(source, &theirs, &local) {
        return Ok(format!("existing branch {branch}"));
    }
    let behind = is_ancestor(source, &local, &theirs);
    let recorded = branch_record(source, branch);
    if !behind {
        let lost = unpushed(
            source,
            &local,
            Some(remote),
            Some(&format!("refs/remotes/{tracking}")),
            recorded.as_deref(),
        )?;
        if let Some(r) = &recorded
            && !lost.is_empty()
            && force_pushed(source, r, &theirs)
        {
            bail!(
                "{}\nthen rerun to join afresh",
                force_pushed_message(
                    &format!("branch {branch} has diverged from {tracking}"),
                    &lost,
                    source,
                    branch,
                    &tracking,
                    r,
                    None,
                )
            );
        }
        if !lost.is_empty() {
            bail!(
                "branch {branch} has diverged from {tracking}, and it has commits that are on no \
                 remote branch, which resetting it would lose:\n  {}\nto keep them, push them \
                 (or rebase them onto {tracking}) from a checkout of {branch}; to drop them, `git \
                 -C {} branch -D {branch}`; then rerun to join afresh (`swl ws remove` drops a \
                 workspace with its pushed branches, so that none is left behind)",
                lost.join("\n  "),
                source.display()
            );
        }
    }
    let what = if behind { "fast-forward" } else { "reset" };
    git(
        source,
        &[
            "update-ref",
            "-m",
            &format!("swl ws add: {what} to {tracking}"),
            &format!("refs/heads/{branch}"),
            &theirs,
            &local,
        ],
    )?;
    record_branch(source, branch, &theirs)?;
    if behind {
        return Ok(format!(
            "existing branch {branch}, fast-forwarded to {tracking}"
        ));
    }
    let why = if recorded.is_some_and(|r| force_pushed(source, &r, &theirs)) {
        "its MR was force-pushed from elsewhere, and its commits came from the remote"
    } else {
        "its commits are on remote branches"
    };
    report.say(
        Tone::Warn,
        format!(
            "reset the branch {branch} of {} from {} to {tracking} at {}: it had diverged, \
             and {why}",
            source.display(),
            short(&local),
            short(&theirs)
        ),
    );
    Ok(format!("existing branch {branch}, reset to {tracking}"))
}

/// Adds the checkout `name` (`<repo>` or `<repo>@<input>`) to the workspace
/// `root` from the repo's configured source, after fetching the remote of its
/// base. A checkout put on a remote commit (a branch created from the
/// remote's, an existing one at or moved to it, detached at a revision)
/// gets that commit recorded ([`record`]). Returns the checkout's directory.
pub fn add(
    config: &Config,
    root: &Path,
    name: &str,
    start: Start,
    fetcher: &Fetcher,
    report: &Report,
) -> Result<PathBuf> {
    let repo = checkout_repo(name)?;
    let repo_config = config.repo(&repo)?;
    let source = &repo_config.source;
    let base = repo_config.base();
    fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
    let dest = root.canonicalize()?.join(name);
    if dest.exists() {
        bail!("{} already exists", dest.display());
    }
    let remote = base_remote(source, base)?;
    if let Some(remote) = &remote {
        fetcher.fetch(source, remote)?;
    }
    let existing = match start {
        Start::Branch(b) | Start::BranchAt(b, _)
            if rev(source, &format!("refs/heads/{b}")).is_some() =>
        {
            Some(b)
        }
        _ => None,
    };
    clear_stale_worktrees(source, &dest, existing, remote.as_deref(), report)?;
    let dest_str = dest.to_string_lossy().into_owned();
    let how = match start {
        Start::Base => {
            git(
                source,
                &["worktree", "add", "--quiet", "--detach", &dest_str, base],
            )?;
            format!("detached at {base}")
        }
        Start::Detached(at) => {
            git(
                source,
                &["worktree", "add", "--quiet", "--detach", &dest_str, at],
            )?;
            record(&dest, &git(&dest, &["rev-parse", "HEAD"])?)?;
            format!("detached at {}", crate::git::short(at))
        }
        Start::Branch(b) | Start::BranchAt(b, _)
            if rev(source, &format!("refs/heads/{b}")).is_some() =>
        {
            let how = existing_branch(source, remote.as_deref(), b, report)?;
            git(source, &["worktree", "add", "--quiet", &dest_str, b])?;
            how
        }
        Start::BranchAt(b, at) => {
            git(
                source,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "--no-track",
                    "-b",
                    b,
                    &dest_str,
                    at,
                ],
            )?;
            record(&dest, &git(&dest, &["rev-parse", "HEAD"])?)?;
            format!("new branch {b} at {}", crate::git::short(at))
        }
        Start::Branch(b)
            if remote
                .as_ref()
                .is_some_and(|r| rev(source, &format!("refs/remotes/{r}/{b}")).is_some()) =>
        {
            let tracking = format!("{}/{b}", remote.as_deref().expect("matched"));
            git(
                source,
                &[
                    "worktree", "add", "--quiet", "--track", "-b", b, &dest_str, &tracking,
                ],
            )?;
            record(&dest, &git(&dest, &["rev-parse", "HEAD"])?)?;
            format!("new branch {b} tracking {tracking}")
        }
        Start::Branch(b) => {
            git(
                source,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "--no-track",
                    "-b",
                    b,
                    &dest_str,
                    base,
                ],
            )?;
            format!("new branch {b} at {base}")
        }
    };
    let head = git(&dest, &["rev-parse", "--short", "HEAD"])?;
    crate::style::out(format!("{}: {how} ({head})", dest.display()));
    if let Start::Branch(b) | Start::BranchAt(b, _) = start
        && parse_shared_name(name)?.is_some()
        && let Some(w) = behind_warning(b, &dest, base)
    {
        report.say(Tone::Warn, format!("warning: {name}: {w}"));
    }
    Ok(dest)
}

/// The revision [`add`] would check out from `source` for `start`, by the
/// refs the source has: the local branch, or the remote's when the local one
/// is behind it or diverged from it; else the remote's branch; else `base`.
fn start_rev(source: &Path, base: &str, remote: Option<&str>, start: Start) -> String {
    let Start::Branch(b) = start else {
        return match start {
            Start::Detached(at) => at.to_string(),
            Start::BranchAt(b, at) => {
                rev(source, &format!("refs/heads/{b}")).unwrap_or_else(|| at.to_string())
            }
            _ => base.to_string(),
        };
    };
    let theirs = remote.and_then(|r| rev(source, &format!("refs/remotes/{r}/{b}")));
    match (rev(source, &format!("refs/heads/{b}")), theirs) {
        (Some(local), Some(theirs)) if theirs != local && !is_ancestor(source, &theirs, &local) => {
            theirs
        }
        (Some(local), _) => local,
        (None, Some(theirs)) => theirs,
        (None, None) => base.to_string(),
    }
}

/// The lock of the checkout `name` that [`add`] would make for `start`, read
/// from its source after fetching the base's remote. A fetch that fails is
/// left for [`add`] to report.
fn lock_at_start(
    config: &Config,
    name: &str,
    start: Start,
    fetcher: &Fetcher,
) -> Result<Option<Lock>> {
    let repo_config = config.repo(&checkout_repo(name)?)?;
    let source = &repo_config.source;
    let base = repo_config.base();
    let remote = base_remote(source, base)?;
    if let Some(remote) = &remote {
        let _ = fetcher.fetch(source, remote);
    }
    let at = start_rev(source, base, remote.as_deref(), start);
    match git_ok(source, &["show", &format!("{at}:flake.lock")]) {
        Some(text) => Lock::parse(&text)
            .map(Some)
            .with_context(|| format!("parsing flake.lock of {name} at {at}")),
        None => Ok(None),
    }
}

/// A refusal that running the command again does not clear: the layout
/// of a workspace, or which workspace is used, has to change first, which
/// its message says how. `swl land --follow` fails an item on it at once
/// instead of trying again.
#[derive(Debug)]
pub struct LastingRefusal(pub String);

impl std::fmt::Display for LastingRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LastingRefusal {}

impl LastingRefusal {
    /// Whether `e`, or an error it was made from, is one.
    pub fn is_in(e: &anyhow::Error) -> bool {
        e.chain().any(|c| c.is::<Self>())
    }
}

/// Refuses the layout of the workspace `root` once the checkouts `adding`
/// are added (each with where it starts) when a checkout in it would
/// override nothing it is meant to ([`Workspace::misnamed`]): the checkouts
/// present with their locks, the added ones with their locks where they
/// start. With `only`, only what involves that checkout is refused. The
/// refusal is a [`LastingRefusal`].
pub fn check_layout(
    config: &Config,
    root: &Path,
    adding: &[(&str, Start)],
    fetcher: &Fetcher,
    only: Option<&str>,
) -> Result<()> {
    let mut ws = if root.is_dir() {
        Workspace::scan(root)?
    } else {
        Workspace {
            root: root.to_path_buf(),
            checkouts: Vec::new(),
        }
    };
    let present: Vec<String> = ws.checkouts.iter().map(|c| c.name.clone()).collect();
    let mut starts = BTreeMap::new();
    for (name, start) in adding {
        if present.iter().any(|p| p == name) {
            continue;
        }
        ws.checkouts.push(Checkout {
            name: name.to_string(),
            dir: ws.root.join(name),
            shared: parse_shared_name(name)?,
        });
        starts.insert(name.to_string(), *start);
    }
    ws.checkouts.sort_by(|a, b| a.name.cmp(&b.name));
    let load = |c: &Checkout| match starts.get(&c.name) {
        Some(start) => lock_at_start(config, &c.name, *start, fetcher),
        None => Lock::read(&c.dir),
    };
    let refused: Vec<String> = ws
        .misnamed(config, &load)?
        .iter()
        .filter(|m| only.is_none_or(|n| m.involves(n)))
        .map(|m| m.refusal(&ws, present.iter().any(|p| p == m.checkout())))
        .collect();
    if !refused.is_empty() {
        return Err(LastingRefusal(refused.join("\n")).into());
    }
    Ok(())
}

/// What to warn of when a shared checkout at `dir`, on `branch`, is behind
/// its `base`: it is built and tested against an old base (and its lock)
/// until it is rebased. A warning, not a refusal.
pub fn behind_warning(branch: &str, dir: &Path, base: &str) -> Option<String> {
    let b = behind(dir, "HEAD", base)?;
    Some(format!(
        "{branch} is {}; rebase it onto {base} (swl refresh does, once its MR is open)",
        b.describe(base)
    ))
}

/// The repo of a checkout name, refusing names that are not a checkout.
pub fn checkout_repo(name: &str) -> Result<String> {
    if name.is_empty() || name.starts_with('.') || name.contains('/') {
        bail!("{name:?} is not a checkout name: <repo> or <repo>@<input>");
    }
    Ok(match parse_shared_name(name)? {
        Some((repo, _)) => repo,
        None => name.to_string(),
    })
}

/// `swl env` for the workspace after checkouts were added (`what`), skipped
/// with a note while it has no consumer checkout. Its failure says that the
/// checkouts are there and how to finish.
pub fn env_after_add(config: &Config, root: &Path, swl: &Path, what: &str) -> Result<()> {
    let ws = Workspace::scan(root)?;
    if !ws.checkouts.iter().any(|c| c.is_consumer()) {
        crate::style::out(format!(
            "no consumer checkout in {} yet; swl env runs once one is added",
            workspace_link::path(&ws.root)
        ));
        return Ok(());
    }
    env::run(&ws, config, swl, false).with_context(|| {
        format!(
            "{what} added, but swl env failed; fix that and run `swl env --workspace {}` \
             (`swl env --force` replaces a hand-written .envrc.local)",
            ws.root.display()
        )
    })
}

/// The branch `swl ws add` puts a checkout of the workspace `root` on
/// without `--branch`: the workspace's ([`Workspace::branch`]). Refuses a
/// workspace whose name gives no valid branch name.
fn default_branch(config: &Config, root: &Path) -> Result<String> {
    let ws = if root.is_dir() {
        Workspace::scan(root)?
    } else {
        Workspace {
            root: root.to_path_buf(),
            checkouts: Vec::new(),
        }
    };
    match ws.branch(config) {
        Some(b) if valid_branch(&b) => Ok(b),
        _ => bail!(
            "the name of the workspace {} gives no valid branch name; pass --branch <branch>, or \
             --detached",
            ws.root.display()
        ),
    }
}

/// `swl ws add`: [`add`], then `swl env` unless `swl` is `None` (`--no-env`).
/// The checkout is on `branch`, else detached at the base when `detached`,
/// else on the workspace's branch ([`default_branch`]).
pub fn run(
    config: &Config,
    root: &Path,
    name: &str,
    branch: Option<&str>,
    detached: bool,
    fetcher: &Fetcher,
    swl: Option<&Path>,
) -> Result<()> {
    crate::ws_clone::check(config, [checkout_repo(name)?.as_str()])?;
    // An existing checkout is left to `add`'s refusal, before the branch
    // matters.
    let exists = root.join(name).exists();
    let ws_branch;
    let start = match branch {
        Some(b) => Start::Branch(b),
        None if detached || exists => Start::Base,
        None => {
            ws_branch = default_branch(config, root)?;
            Start::Branch(&ws_branch)
        }
    };
    if !exists {
        check_layout(config, root, &[(name, start)], fetcher, Some(name))?;
    }
    let defaulted = branch.is_none() && !detached;
    let dest = add(
        config,
        root,
        name,
        start,
        fetcher,
        &Report::new("swl ws add"),
    )
    .map_err(|e| match e.downcast_ref::<BranchHeld>() {
        Some(held) if defaulted => anyhow!(
            "{held}\nor keep it there: add {name} detached at the base with --detached, or on \
             another branch with --branch <branch>"
        ),
        _ => e,
    })?;
    match swl {
        Some(swl) => env_after_add(config, root, swl, &dest.display().to_string()),
        None => {
            crate::style::out("run `swl env` to update the overrides");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::TempDir;

    fn g(dir: &Path, args: &[&str]) -> String {
        let out = crate::git::command()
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
    fn base_remote_is_a_remote_of_the_source() {
        let tmp = TempDir::new("swl-ws-add-test").unwrap();
        let dir = tmp.path();
        g(dir, &["init", "-q", "--bare"]);
        g(dir, &["remote", "add", "origin", "/nowhere"]);
        assert_eq!(
            base_remote(dir, "origin/master").unwrap().as_deref(),
            Some("origin")
        );
        assert_eq!(base_remote(dir, "upstream/master").unwrap(), None);
        assert_eq!(base_remote(dir, "master").unwrap(), None);
    }

    #[test]
    fn worktree_list_porcelain() {
        let text = "worktree /src\nbare\n\n\
            worktree /ws/a\nHEAD 1111\nbranch refs/heads/feature/x\nprunable gitdir file points to non-existent location\n\n\
            worktree /ws/b\nHEAD 2222\ndetached\nlocked\n\n\
            worktree /ws/c\nHEAD 3333\nbranch refs/heads/c\nlocked because\n";
        let w = |path: &str, head: Option<&str>, branch: Option<&str>, locked, prunable| Worktree {
            path: PathBuf::from(path),
            head: head.map(str::to_string),
            branch: branch.map(str::to_string),
            locked,
            prunable,
        };
        assert_eq!(
            parse_worktrees(text),
            [
                w("/src", None, None, false, false),
                w("/ws/a", Some("1111"), Some("feature/x"), false, true),
                w("/ws/b", Some("2222"), None, true, false),
                w("/ws/c", Some("3333"), Some("c"), true, false),
            ]
        );
    }

    #[test]
    fn held_branch_without_a_remote_or_a_readable_worktree() {
        let tmp = TempDir::new("swl-ws-add-test").unwrap();
        let source = tmp.path().join("source");
        fs::create_dir(&source).unwrap();
        g(&source, &["init", "-q", "-b", "feature"]);
        g(&source, &["commit", "-q", "--allow-empty", "-m", "c1"]);
        let holder = |path: &Path| Worktree {
            path: path.to_path_buf(),
            head: None,
            branch: Some("feature".to_string()),
            locked: false,
            prunable: false,
        };

        // A base without a remote: no clause about one.
        assert_eq!(
            held_branch(&source, &holder(&source), "feature", None),
            format!(
                "branch feature is already checked out at {0}: that worktree is clean\n\
                 to free it: git -C {0} switch --detach (the branch keeps its commits)",
                source.display()
            )
        );

        // A worktree whose state git cannot read is not called dirty.
        let broken = tmp.path().join("broken");
        fs::create_dir(&broken).unwrap();
        fs::write(broken.join(".git"), "gitdir: /nowhere\n").unwrap();
        let refusal = held_branch(&source, &holder(&broken), "feature", None);
        let (first, second) = refusal.split_once('\n').unwrap();
        assert!(
            first.starts_with(&format!(
                "branch feature is already checked out at {}: that worktree could not be read (",
                broken.display()
            )),
            "{refusal}"
        );
        assert_eq!(
            second,
            format!(
                "to free it: git -C {} switch --detach (the branch keeps its commits; check that \
                 worktree first)",
                broken.display()
            )
        );
    }

    #[test]
    fn against_remote_without_a_local_branch_could_not_be_compared() {
        let tmp = TempDir::new("swl-ws-add-test").unwrap();
        let dir = tmp.path();
        g(dir, &["init", "-q", "-b", "feature"]);
        g(dir, &["commit", "-q", "--allow-empty", "-m", "c1"]);
        g(dir, &["update-ref", "refs/remotes/origin/feature", "HEAD"]);
        assert_eq!(
            against_remote(dir, "feature", "origin"),
            "feature is at origin/feature"
        );
        assert_eq!(
            against_remote(dir, "other", "upstream"),
            "other is not on upstream"
        );
        g(dir, &["update-ref", "refs/remotes/origin/other", "HEAD"]);
        assert_eq!(
            against_remote(dir, "other", "origin"),
            "other could not be compared with origin/other"
        );
    }

    #[test]
    fn checkout_names() {
        assert_eq!(checkout_repo("swan-lake").unwrap(), "swan-lake");
        assert_eq!(
            checkout_repo("swan-lake-common@common").unwrap(),
            "swan-lake-common"
        );
        for bad in ["", ".swl", "a/b", "a@"] {
            assert!(checkout_repo(bad).is_err(), "{bad}");
        }
    }
}
