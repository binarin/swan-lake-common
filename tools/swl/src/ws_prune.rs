//! `swl ws prune`: removes every workspace whose checkouts hold nothing
//! that is not in their bases. `swl ls` marks the same workspaces
//! `removable`, and `swl land` removes a landed checkout by the same rule
//! ([`judge_checkout`], [`remove_checkout`]); `swl ws remove` lets go of a
//! branch merged rebased by it too ([`merged_rebased`],
//! [`delete_rebased_branch`]). Read from git, with the refs the caller
//! fetched; the forge is asked only about a branch whose commits are not in
//! the base, for its MR.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use crate::{
    config::Config,
    env::GENERATED_MARKER,
    forge::{PrReader, PrState},
    git::{
        STATUS_PORCELAIN, changes_something, checkout_record, forget_branch_record, git, git_ok,
        refresh_record, short, unpushed,
    },
    mr_ref::MrRef,
    report::Report,
    start::common_dir,
    style::Tone,
    workspace::{Checkout, Workspace},
    workspace_link,
    workspace_location::directories,
    ws_add::{Fetcher, base_remote, prune_stale_worktrees, worktrees},
    ws_remove::not_removable,
};

/// How the branch of a checkout that [`judge_checkout`] lets go is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Merged {
    /// Its HEAD is in its base: its branch goes with `git branch -d`.
    InBase,
    /// Its HEAD is not in its base, but its branch's MR, this one, merged
    /// and every commit of it has a patch-equivalent one in the base (it
    /// was rebased before it landed): its branch goes as `git branch -D`
    /// would delete it, but only from the HEAD that was judged.
    Rebased(u64),
    /// Detached, its HEAD not in its base but in the remote commit recorded
    /// for the checkout ([`checkout_record`]): its commits all came from the
    /// remote (a merged MR's merge commit that a force-push of the base
    /// dropped, say). It has no branch to delete.
    Recorded,
    /// Its HEAD is not in its base, but its MR, this one, was closed as
    /// obsolete (its change in the base by other commits), and its commits
    /// are on remote branches or in its record ([`judge_obsolete`]): its
    /// branch goes as for [`Merged::Rebased`].
    Obsolete(u64),
}

/// A checkout that [`judge_checkout`] lets go, as it was judged: removing
/// it checks that it is still so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Judged {
    pub merged: Merged,
    /// Its HEAD, full sha.
    pub head: String,
    /// The branch checked out, if any.
    pub branch: Option<String>,
}

/// Whether a checkout is kept, and why, or how it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Judgement {
    Keep(String),
    Remove(Judged),
}

/// A checkout to remove: of `repo`, a worktree of `source`, its base `base`.
pub(crate) struct Removal<'a> {
    pub checkout: &'a Checkout,
    pub repo: String,
    pub source: PathBuf,
    pub base: String,
    pub judged: Judged,
}

/// The repo of a checkout: its name, or for a shared one the repo before
/// the `@`.
fn repo_of(c: &Checkout) -> &str {
    c.shared
        .as_ref()
        .map_or(c.name.as_str(), |(r, _)| r.as_str())
}

/// The workspace's checkouts as removals, or why it is kept: of the first
/// checkout that is not in the repos config, that is not a worktree to
/// remove from its source ([`not_removable`]), or that [`judge_checkout`]
/// keeps, `<checkout>: <why>`. A workspace without checkouts is kept.
pub(crate) fn judge<'a>(
    ws: &'a Workspace,
    config: &Config,
    reader: &dyn PrReader,
) -> Result<Result<Vec<Removal<'a>>, String>> {
    if ws.checkouts.is_empty() {
        return Ok(Err("no checkouts".to_string()));
    }
    let mut removals = Vec::new();
    for c in &ws.checkouts {
        let repo = repo_of(c);
        let rc = match config.repo(repo) {
            Ok(rc) => rc,
            Err(e) => return Ok(Err(format!("{}: {e:#}", c.name))),
        };
        if let Some(n) = not_removable(c, &rc.source)? {
            return Ok(Err(format!("{}: {}{}", c.name, n.why, n.remedy)));
        }
        match judge_checkout(c, repo, rc.base(), reader)? {
            Judgement::Keep(why) => return Ok(Err(format!("{}: {why}", c.name))),
            Judgement::Remove(judged) => removals.push(Removal {
                checkout: c,
                repo: repo.to_string(),
                source: rc.source.clone(),
                base: rc.base().to_string(),
                judged,
            }),
        }
    }
    Ok(Ok(removals))
}

/// Why the workspace directory `dir` (an entry of the workspaces
/// directory) is kept before it is read, if it is: a symbolic link is not
/// followed.
fn entry_keep_reason(dir: &Path) -> Option<String> {
    let link = fs::read_link(dir).ok()?;
    Some(format!(
        "a symbolic link to {}, which is not followed",
        link.display()
    ))
}

/// Why `swl ws prune` keeps the workspace `ws` at the entry `dir` of the
/// workspaces directory, or `None` when it removes it: what `swl ls` marks
/// `removable`.
pub fn keep_reason(
    dir: &Path,
    ws: &Workspace,
    config: &Config,
    reader: &dyn PrReader,
) -> Result<Option<String>> {
    if let Some(why) = entry_keep_reason(dir) {
        return Ok(Some(why));
    }
    Ok(judge(ws, config, reader)?.err())
}

fn in_base(dir: &Path, rev: &str, base: &str) -> bool {
    git_ok(dir, &["merge-base", "--is-ancestor", rev, base]).is_some()
}

/// Whether `path`, as `git status --porcelain` shows it in the checkout at
/// `dir`, is the `.envrc.local` that `swl env` generated (it starts with
/// its marker): swl's own file, which does not keep a checkout.
pub fn generated_envrc(dir: &Path, path: &str) -> bool {
    path == ".envrc.local"
        && fs::read_to_string(dir.join(path)).is_ok_and(|t| t.starts_with(GENERATED_MARKER))
}

/// Removes the checkout's generated `.envrc.local`, if it has one, before
/// `git worktree remove`, which refuses untracked files.
pub fn remove_generated_envrc(dir: &Path) -> Result<()> {
    if generated_envrc(dir, ".envrc.local") {
        let envrc = dir.join(".envrc.local");
        fs::remove_file(&envrc).with_context(|| format!("removing {}", envrc.display()))?;
    }
    Ok(())
}

/// The `git status --porcelain` lines of the checkout at `dir`: its changes
/// and untracked files, but swl's generated `.envrc.local`; ignored files
/// do not count. Also what `swl ws remove` refuses without `--force`.
pub fn uncommitted(dir: &Path) -> Result<Vec<String>> {
    Ok(git(dir, &STATUS_PORCELAIN)?
        .lines()
        .filter(|l| {
            l.strip_prefix("?? ")
                .is_none_or(|path| !generated_envrc(dir, path))
        })
        .map(str::to_string)
        .collect())
}

/// Whether an ignored path of `git status --porcelain --ignored` (a
/// directory as `<dir>/`) is one that every checkout may have, which
/// removing it deletes without naming: swl's generated `.envrc.local`,
/// direnv's `.direnv/`, `.swl/` and top-level `result*` links.
fn routine_ignored(dir: &Path, path: &str) -> bool {
    generated_envrc(dir, path)
        || path == ".direnv/"
        || path == ".swl/"
        || (path.starts_with("result") && !path.trim_end_matches('/').contains('/'))
}

/// The ignored files of the checkout at `dir`, which removing it deletes,
/// as `git status --porcelain --ignored` shows them (a directory as
/// `<dir>/`), but routine ones.
pub fn ignored_files(dir: &Path) -> Result<Vec<String>> {
    Ok(git(dir, &[&STATUS_PORCELAIN[..], &["--ignored"]].concat())?
        .lines()
        .filter_map(|l| l.strip_prefix("!! "))
        .filter(|path| !routine_ignored(dir, path))
        .map(str::to_string)
        .collect())
}

/// Whether `path`, not through symbolic links, is or holds a `.git` (a
/// repository, a worktree's or submodule's link to one), at any depth.
fn holds_git(path: &Path) -> bool {
    if path.file_name().is_some_and(|n| n == ".git") {
        return true;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    meta.is_dir()
        && fs::read_dir(path).is_ok_and(|entries| entries.flatten().any(|e| holds_git(&e.path())))
}

/// The first ignored entry of the checkout at `dir`, as `git status
/// --porcelain --ignored` shows it, that holds a git repository: removing
/// the checkout would delete it, with commits of its own.
fn ignored_repository(dir: &Path) -> Result<Option<String>> {
    Ok(git(dir, &[&STATUS_PORCELAIN[..], &["--ignored"]].concat())?
        .lines()
        .filter_map(|l| l.strip_prefix("!! "))
        .find(|path| holds_git(&dir.join(path.trim_end_matches('/'))))
        .map(str::to_string))
}

/// Whether the checkout `c` of `repo` holds something not in `base`, and
/// so is kept, or how it goes. It goes when `git status --porcelain` shows
/// no changes and no untracked files (but swl's generated `.envrc.local`;
/// ignored files do not count, unless one holds a git repository), its
/// HEAD is in the base (also detached at the base), its branch is gone on
/// the remote or in the base, and `git branch -d` would delete its branch
/// (merged into its upstream, when that is known here). Or its HEAD is not
/// in the base, but see [`merged_rebased`], or, detached, in the remote
/// commit recorded for it ([`Merged::Recorded`]).
pub(crate) fn judge_checkout(
    c: &Checkout,
    repo: &str,
    base: &str,
    reader: &dyn PrReader,
) -> Result<Judgement> {
    let dir = &c.dir;
    let keep = |why: String| Ok(Judgement::Keep(why));
    if git_ok(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{base}^{{commit}}"),
        ],
    )
    .is_none()
    {
        return keep(format!("its base {base} is not known here"));
    }
    let changed = uncommitted(dir)?;
    if !changed.is_empty() {
        return keep(format!(
            "uncommitted or untracked files: {}",
            changed.join(", ")
        ));
    }
    let head = git(dir, &["rev-parse", "HEAD"])?;
    let branch = git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let remote = base_remote(dir, base)?;
    let tracking = match (&remote, &branch) {
        (Some(r), Some(b)) => Some(format!("{r}/{b}")).filter(|t| {
            git_ok(
                dir,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/remotes/{t}"),
                ],
            )
            .is_some()
        }),
        _ => None,
    };
    let merged = if in_base(dir, &head, base) {
        if let Some(t) = &tracking
            && !in_base(dir, &format!("refs/remotes/{t}"), base)
        {
            return keep(format!("{t} has commits not in {base}"));
        }
        if let Some(b) = &branch
            && let Some(upstream) = git_ok(
                dir,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--abbrev-ref",
                    &format!("{b}@{{upstream}}"),
                ],
            )
            && !in_base(dir, &head, &format!("{b}@{{upstream}}"))
        {
            return keep(format!(
                "{b} is not merged into its upstream {upstream}, so git branch -d would refuse it"
            ));
        }
        Merged::InBase
    } else {
        let not_in = format!("HEAD {} is not in {base}", short(&head));
        let recorded = || {
            checkout_record(dir)
                .is_some_and(|r| git_ok(dir, &["merge-base", "--is-ancestor", &head, &r]).is_some())
        };
        if branch.is_none() && recorded() {
            Merged::Recorded
        } else if let (Some(b), Some(_), None) = (&branch, &remote, &tracking) {
            match merged_rebased(dir, repo, base, b, &not_in, reader)? {
                Ok(n) => Merged::Rebased(n),
                Err(why) => return keep(why),
            }
        } else {
            return keep(not_in);
        }
    };
    if let Some(path) = ignored_repository(dir)? {
        return keep(format!(
            "the ignored {path} holds a git repository, which removing the checkout would delete"
        ));
    }
    Ok(Judgement::Remove(Judged {
        merged,
        head,
        branch,
    }))
}

/// Whether the checkout at `dir`, clean, on `branch`, which is gone on the
/// remote, with HEAD not in `base` (`not_in` says so), landed rebased: the
/// number of its MR, or why not. The forge has an MR of `branch` into the
/// base's branch that merged, HEAD has no merge commits that the base
/// lacks (`git cherry` does not compare them), and every commit of HEAD
/// that the base lacks has a patch-equivalent one there (`git cherry`
/// shows `-`), but an empty one (all empty commits are the same patch).
/// Commits in the remote commit recorded for the checkout
/// ([`checkout_record`]: the MR head it came from, which a rebase before
/// the merge may have changed in any way) need neither. A forge that
/// cannot be asked keeps it. `swl ws remove` lets go of a branch with
/// commits on no remote branch by the same rule.
pub(crate) fn merged_rebased(
    dir: &Path,
    repo: &str,
    base: &str,
    branch: &str,
    not_in: &str,
    reader: &dyn PrReader,
) -> Result<Result<u64, String>> {
    let base_branch = base.split_once('/').map_or(base, |(_, b)| b);
    let info = match reader.pr_of_branch(repo, base_branch, branch) {
        Ok(Some(info)) => info,
        Ok(None) => {
            return Ok(Err(format!(
                "{not_in}, and {repo} has no MR of {branch} ({})",
                reader.not_found()
            )));
        }
        Err(e) => {
            return Ok(Err(format!(
                "{not_in}, and the MR of {branch} cannot be looked up: {e:#}"
            )));
        }
    };
    let mr = MrRef::new(repo, info.number).mention();
    if !matches!(info.state, PrState::Merged { .. }) {
        return Ok(Err(format!(
            "{not_in}, and its MR {mr} is {}",
            info.state.describe()
        )));
    }
    let recorded = checkout_record(dir);
    let from_remote = |sha: &str| {
        recorded
            .as_deref()
            .is_some_and(|r| git_ok(dir, &["merge-base", "--is-ancestor", sha, r]).is_some())
    };
    let mut merges = vec!["rev-list", "--merges", "HEAD", "--not", base];
    if let Some(r) = &recorded {
        merges.push(r);
    }
    if !git(dir, &merges)?.is_empty() {
        return Ok(Err(format!(
            "MR {mr} merged but HEAD has merge commits not in {base}"
        )));
    }
    let mut left = 0;
    for line in git(dir, &["cherry", base, "HEAD"])?.lines() {
        match line.split_once(' ') {
            Some(("-", sha)) if changes_something(dir, sha)? => {}
            Some((_, sha)) if from_remote(sha) => {}
            Some(_) => left += 1,
            None => {}
        }
    }
    if left > 0 {
        let commits = if left == 1 { "commit" } else { "commits" };
        return Ok(Err(format!(
            "MR {mr} merged but {left} local {commits} not in {base}"
        )));
    }
    Ok(Ok(info.number))
}

/// Why the branch of MR `n` of `repo` goes, which merged it rebased.
fn rebased(repo: &str, n: u64) -> String {
    format!("{} merged it rebased", MrRef::new(repo, n).mention())
}

/// Why the branch of MR `n` of `repo` goes, which was closed as obsolete.
fn closed_obsolete(repo: &str, n: u64) -> String {
    format!(
        "{} was closed as obsolete, and its commits came from the remote",
        MrRef::new(repo, n).mention()
    )
}

/// The checkout `c`, whose MR `n` was closed as obsolete (its change in
/// `base` by other commits, so its HEAD is not in it), is kept as
/// [`judge_checkout`] keeps one with uncommitted or untracked files, or an
/// ignored repository; and when it has commits on no remote branch of the
/// base's remote and not in its record, as `swl ws remove` tells them
/// ([`unpushed`]). Else it goes, its branch with it ([`Merged::Obsolete`]).
pub(crate) fn judge_obsolete(c: &Checkout, base: &str, n: u64) -> Result<Judgement> {
    let dir = &c.dir;
    let keep = |why: String| Ok(Judgement::Keep(why));
    let changed = uncommitted(dir)?;
    if !changed.is_empty() {
        return keep(format!(
            "uncommitted or untracked files: {}",
            changed.join(", ")
        ));
    }
    let head = git(dir, &["rev-parse", "HEAD"])?;
    let branch = git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let remote = base_remote(dir, base)?;
    let tracking = match (&remote, &branch) {
        (Some(r), Some(b)) => Some(format!("refs/remotes/{r}/{b}"))
            .filter(|t| git_ok(dir, &["rev-parse", "--verify", "--quiet", t]).is_some()),
        _ => None,
    };
    let commits = unpushed(
        dir,
        "HEAD",
        remote.as_deref(),
        tracking.as_deref(),
        checkout_record(dir).as_deref(),
    )?;
    if !commits.is_empty() {
        return keep(format!(
            "its MR was closed as obsolete, but it has commits on no remote branch: {}",
            commits.join("; ")
        ));
    }
    if let Some(path) = ignored_repository(dir)? {
        return keep(format!(
            "the ignored {path} holds a git repository, which removing the checkout would delete"
        ));
    }
    Ok(Judgement::Remove(Judged {
        merged: Merged::Obsolete(n),
        head,
        branch,
    }))
}

/// Deletes the branch `branch` of `repo` in `source`, which its MR `n`
/// merged rebased ([`merged_rebased`]), from `head`, the HEAD that was
/// judged, only (`git update-ref -d`), after its worktree is removed; said
/// so with its sha. A branch that moved after it was checked is kept, and
/// said so.
pub(crate) fn delete_rebased_branch(
    report: &Report,
    source: &Path,
    repo: &str,
    branch: &str,
    head: &str,
    n: u64,
) {
    delete_judged_branch(report, source, repo, branch, head, &rebased(repo, n));
}

/// [`delete_rebased_branch`] for the branch that goes because `why`.
fn delete_judged_branch(
    report: &Report,
    source: &Path,
    repo: &str,
    branch: &str,
    head: &str,
    why: &str,
) {
    let branch_ref = format!("refs/heads/{branch}");
    match git(source, &["update-ref", "-d", &branch_ref, head]) {
        Ok(_) => {
            forget_branch_record(source, branch);
            report.outcome(
                Tone::Good,
                format!(
                    "deleted the branch {branch} of {repo} (was {}): {why}",
                    short(head)
                ),
            );
        }
        Err(e) => report.warn(format!(
            "kept the branch {branch} of {repo}, which moved after it was checked: {e:#}"
        )),
    }
}

/// Whether the checkout at `dir` is at `head`, on `branch`, with no
/// changes and no untracked files ([`uncommitted`]).
fn still(dir: &Path, head: &str, branch: Option<&str>) -> Result<bool> {
    Ok(git(dir, &["rev-parse", "HEAD"])? == head
        && git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]).as_deref() == branch
        && uncommitted(dir)?.is_empty())
}

/// Removes the checkout of `r`, which [`judge_checkout`] or
/// [`judge_obsolete`] let go, when it is still as judged (its HEAD, branch
/// and files; else it is kept, and said so). A branch merged in its base is
/// deleted first with `git branch -d`, off it, detached at the base, so
/// that git checks it merged. Then swl's generated `.envrc.local` goes,
/// and, the checkout checked once more, the worktree with `git worktree
/// remove` from its source, its ignored files with it (named, but routine
/// ones). Then a branch merged rebased, or of an MR closed as obsolete, is
/// deleted in the source, from the HEAD that was judged only
/// ([`delete_rebased_branch`]). A deleted branch is said so with its sha.
/// Whether it was removed: a checkout that is not a worktree to remove
/// ([`not_removable`]), whose branch git does not delete (it is switched
/// back to it), or whose worktree git does not remove is kept, and said
/// so. A dry run says what it would do.
pub(crate) fn remove_checkout(report: &Report, r: &Removal, dry_run: bool) -> Result<bool> {
    let c = r.checkout;
    let dir = &c.dir;
    let j = &r.judged;
    let keep = |why: String| {
        report.warn(format!("keeping {}: {why}", c.name));
        Ok(false)
    };
    let changed = "it changed after it was checked (its HEAD, branch or files); rerun";
    if let Some(n) = not_removable(c, &r.source)? {
        return keep(format!("{}{}", n.why, n.remedy));
    }
    if !still(dir, &j.head, j.branch.as_deref())? {
        return keep(changed.to_string());
    }
    let ignored = ignored_files(dir)?;
    if dry_run {
        let branch = match (&j.branch, j.merged) {
            (None, _) | (Some(_), Merged::Recorded) => String::new(),
            (Some(b), Merged::InBase) => format!(" and its branch {b}"),
            (Some(b), Merged::Rebased(n)) => {
                format!(
                    " and its branch {b} (git branch -D: {})",
                    rebased(&r.repo, n)
                )
            }
            (Some(b), Merged::Obsolete(n)) => {
                format!(
                    " and its branch {b} (git branch -D: {})",
                    closed_obsolete(&r.repo, n)
                )
            }
        };
        report.step(format!("would remove {}{branch}", dir.display()));
        if !ignored.is_empty() {
            report.step(format!(
                "would delete the ignored files of {}: {}",
                c.name,
                ignored.join(", ")
            ));
        }
        return Ok(true);
    }
    let (mut head, mut branch) = (j.head.clone(), j.branch.as_deref());
    if let (Merged::InBase, Some(b)) = (j.merged, &j.branch) {
        git(dir, &["switch", "--quiet", "--detach", &r.base])?;
        if let Err(e) = git(dir, &["branch", "--quiet", "-d", b]) {
            git(dir, &["switch", "--quiet", b])
                .with_context(|| format!("switching {} back to {b}", dir.display()))?;
            return keep(format!("git branch -d {b} refused: {e:#}"));
        }
        report.outcome(
            Tone::Good,
            format!(
                "deleted the merged branch {b} of {} (was {})",
                r.repo,
                short(&j.head)
            ),
        );
        // Detached at the base, as it was just switched.
        head = git(dir, &["rev-parse", &format!("{}^{{commit}}", r.base)])?;
        branch = None;
    }
    if !ignored.is_empty() {
        report.step(format!(
            "deleting the ignored files of {}: {}",
            c.name,
            ignored.join(", ")
        ));
    }
    remove_generated_envrc(dir)?;
    if !still(dir, &head, branch)? {
        return keep(changed.to_string());
    }
    if let Err(e) = git(&r.source, &["worktree", "remove", &dir.to_string_lossy()]) {
        return keep(format!("{e:#}"));
    }
    report.outcome(Tone::Good, format!("removed {}", dir.display()));
    match (j.merged, &j.branch) {
        (Merged::Rebased(n), Some(b)) => {
            delete_rebased_branch(report, &r.source, &r.repo, b, &j.head, n)
        }
        (Merged::Obsolete(n), Some(b)) => {
            let why = closed_obsolete(&r.repo, n);
            delete_judged_branch(report, &r.source, &r.repo, b, &j.head, &why)
        }
        _ => {}
    }
    Ok(true)
}

/// The entries of the workspace's directory but its checkouts and `.swl`,
/// by name, a directory as `<name>/`: what keeps the directory once its
/// checkouts are removed.
fn leftovers(ws: &Workspace) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(&ws.root).with_context(|| format!("reading {}", ws.root.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".swl" || ws.checkouts.iter().any(|c| c.name == name) {
            continue;
        }
        let dir = entry.file_type().is_ok_and(|t| t.is_dir());
        names.push(if dir { format!("{name}/") } else { name });
    }
    names.sort();
    Ok(names)
}

/// What became of a workspace's directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectoryOutcome {
    /// Removed (or would be, in a dry run).
    Removed,
    /// Its checkouts are removed, but other files keep it.
    OtherFiles,
    /// Some checkouts are kept, and it with them.
    Kept,
}

/// Removes the workspace's checkouts (`removals`), then, when they are
/// all removed, its directory ([`remove_directory`]).
fn remove_workspace(
    report: &Report,
    ws: &Workspace,
    removals: &[Removal],
    dry_run: bool,
) -> Result<DirectoryOutcome> {
    report.section_workspace(&ws.root);
    let mut kept = Vec::new();
    for r in removals {
        match remove_checkout(report, r, dry_run) {
            Ok(true) => {}
            Ok(false) => kept.push(r.checkout.name.as_str()),
            Err(e) => {
                report.end(
                    Tone::Error,
                    format!(
                        "stopped at {}: what is not said removed above is kept",
                        r.checkout.name
                    ),
                );
                return Err(e);
            }
        }
    }
    if !kept.is_empty() {
        report.end(
            Tone::Warn,
            format!(
                "kept {} and the workspace {}",
                kept.join(", "),
                workspace_link::path(&ws.root)
            ),
        );
        return Ok(DirectoryOutcome::Kept);
    }
    remove_directory(report, ws, dry_run)
}

/// Removes the directory of the workspace, whose checkouts are removed:
/// `.swl`, then the directory, which other files keep (it is not emptied).
/// It ends the workspace's section.
pub(crate) fn remove_directory(
    report: &Report,
    ws: &Workspace,
    dry_run: bool,
) -> Result<DirectoryOutcome> {
    let root = ws.root.display();
    let linked = workspace_link::path(&ws.root);
    let others = leftovers(ws)?;
    if dry_run {
        if others.is_empty() {
            report.end(Tone::Plain, format!("would remove {linked}"));
            return Ok(DirectoryOutcome::Removed);
        }
        report.end(
            Tone::Warn,
            format!(
                "would remove its checkouts, but keep {linked}, which has other files: {}",
                others.join(", ")
            ),
        );
        return Ok(DirectoryOutcome::OtherFiles);
    }
    let dot_swl = ws.root.join(".swl");
    if dot_swl.exists() {
        fs::remove_dir_all(&dot_swl).with_context(|| format!("removing {}", dot_swl.display()))?;
    }
    match fs::remove_dir(&ws.root) {
        Ok(()) => {
            report.end(Tone::Good, format!("removed {root}"));
            Ok(DirectoryOutcome::Removed)
        }
        Err(e) => {
            let why = if others.is_empty() {
                e.to_string()
            } else {
                others.join(", ")
            };
            report.end(
                Tone::Warn,
                format!("removed its checkouts, kept {linked}, which has other files: {why}"),
            );
            Ok(DirectoryOutcome::OtherFiles)
        }
    }
}

fn count(n: usize) -> String {
    format!("{n} workspace{}", if n == 1 { "" } else { "s" })
}

/// Reattaches the checkouts at `dirs` that are worktrees of `source` but
/// registered elsewhere (their workspace was moved): `git worktree repair`,
/// said so; so that [`prune_stale_worktrees`] does not drop their
/// registrations. A failure is a warning.
fn reattach(report: &Report, source: &Path, dirs: &[&Path]) {
    let registered: Vec<PathBuf> = match worktrees(source) {
        Ok(all) => all
            .iter()
            .filter_map(|w| w.path.canonicalize().ok())
            .collect(),
        Err(e) => {
            report.say(
                Tone::Warn,
                format!(
                    "warning: cannot list the worktrees of {}: {e:#}",
                    source.display()
                ),
            );
            return;
        }
    };
    let common = common_dir(source);
    for dir in dirs {
        if registered.iter().any(|r| r == dir) || common.is_none() || common_dir(dir) != common {
            continue;
        }
        match git(source, &["worktree", "repair", &dir.to_string_lossy()]) {
            Ok(_) => report.say(
                Tone::Plain,
                format!(
                    "reattached the worktree {} to {}, which had it elsewhere (git worktree \
                     repair)",
                    dir.display(),
                    source.display()
                ),
            ),
            Err(e) => report.say(
                Tone::Warn,
                format!(
                    "warning: cannot reattach the worktree {} to {}: {e:#}",
                    dir.display(),
                    source.display()
                ),
            ),
        }
    }
}

/// `swl ws prune [--dry-run] [--no-fetch]`, from `cwd`: every workspace
/// below the repos config's `workspaces` directory that [`keep_reason`]
/// lets go is removed, the others are named with why they are kept. The
/// checkouts' base remotes are fetched first, each source once (unless
/// `--no-fetch`). Afterwards, in each configured source that exists, the
/// workspaces' checkouts that were moved are reattached ([`reattach`]),
/// then the registrations whose directories are gone are dropped
/// ([`prune_stale_worktrees`]); a failure is only a warning.
pub fn run(
    config: &Config,
    cwd: &Path,
    dry_run: bool,
    fetcher: &Fetcher,
    reader: &dyn PrReader,
) -> Result<()> {
    let root = config.workspaces()?;
    let report = Report::new("swl ws prune");
    let dirs = directories(&root)?;
    if dirs.is_empty() {
        report.say(Tone::Plain, format!("no workspaces in {}", root.display()));
        return Ok(());
    }
    let scanned: Vec<(String, Result<Workspace, String>)> = dirs
        .iter()
        .map(|d| {
            let name = workspace_link::name(d);
            let ws = match entry_keep_reason(d) {
                Some(why) => Err(why),
                None => Workspace::scan(d).map_err(|e| format!("{e:#}")),
            };
            (name, ws)
        })
        .collect();
    for ws in scanned.iter().filter_map(|(_, ws)| ws.as_ref().ok()) {
        for c in &ws.checkouts {
            // A checkout that git cannot read is judged, and kept, below.
            if let Ok(Some(r)) = base_remote(&c.dir, config.base_for(repo_of(c))) {
                fetcher.fetch(&c.dir, &r)?;
                if !dry_run && fetcher.enabled() {
                    // A record not written leaves the checkout as it was
                    // judged before: no reason to stop.
                    let _ = refresh_record(&c.dir, &r);
                }
            }
        }
    }
    let cwd = cwd.canonicalize().ok();
    let mut left: Option<PathBuf> = None;
    let (mut removed, mut emptied, mut kept) = (0, 0, 0);
    for (name, ws) in &scanned {
        let judged = ws.as_ref().map_err(String::clone).and_then(|ws| {
            judge(ws, config, reader)
                .unwrap_or_else(|e| Err(format!("{e:#}")))
                .map(|removals| (ws, removals))
        });
        let (ws, removals) = match judged {
            Ok(j) => j,
            Err(why) => {
                report.say(Tone::Plain, format!("keeping {name}: {why}"));
                kept += 1;
                continue;
            }
        };
        // Out of a workspace before it is removed, so that nothing runs on
        // in a removed directory.
        if !dry_run
            && let Some(cwd) = &cwd
            && cwd.starts_with(&ws.root)
        {
            std::env::set_current_dir(&root)
                .with_context(|| format!("changing to {}", root.display()))?;
            left = Some(cwd.clone());
        }
        match remove_workspace(&report, ws, &removals, dry_run)? {
            DirectoryOutcome::Removed => removed += 1,
            DirectoryOutcome::OtherFiles => emptied += 1,
            DirectoryOutcome::Kept => kept += 1,
        }
    }
    let emptied = if emptied > 0 {
        format!(
            ", the checkouts of {} (other files keep the directory)",
            count(emptied)
        )
    } else {
        String::new()
    };
    if dry_run {
        report.say(
            Tone::Plain,
            format!(
                "dry run, nothing was removed: would remove {}{emptied}, keep {kept}",
                count(removed)
            ),
        );
        return Ok(());
    }
    for (repo, rc) in config.repos() {
        if !rc.source.exists() {
            continue;
        }
        let dirs: Vec<&Path> = scanned
            .iter()
            .filter_map(|(_, ws)| ws.as_ref().ok())
            .flat_map(|ws| &ws.checkouts)
            .filter(|c| repo_of(c) == repo && c.dir.exists())
            .map(|c| c.dir.as_path())
            .collect();
        reattach(&report, &rc.source, &dirs);
        let remote = base_remote(&rc.source, rc.base()).ok().flatten();
        if let Err(e) =
            prune_stale_worktrees(&rc.source, remote.as_deref(), "swl ws prune", &report)
        {
            report.say(
                Tone::Warn,
                format!(
                    "warning: cannot prune the worktrees of {}: {e:#}",
                    rc.source.display()
                ),
            );
        }
    }
    report.say(
        if removed > 0 { Tone::Good } else { Tone::Plain },
        format!("removed {}{emptied}, kept {kept}", count(removed)),
    );
    if let Some(dir) = left
        && !dir.exists()
    {
        report.say(
            Tone::Plain,
            format!(
                "the current directory {} was removed; cd out of it",
                dir.display()
            ),
        );
        crate::hook::write_cd_file("swl ws prune", &root);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::*;
    use crate::{
        forge::{CiState, PrInfo},
        tempdir::TempDir,
    };

    /// A forge whose every branch has the merged MR 7.
    struct MergedForge;

    impl PrReader for MergedForge {
        fn pr(&self, _: &str, _: u64) -> Result<Option<PrInfo>> {
            anyhow::bail!("not asked")
        }

        fn commit_status(&self, _: &str, _: &str) -> Result<Option<CiState>> {
            anyhow::bail!("not asked")
        }

        fn pr_of_branch(&self, _: &str, _: &str, _: &str) -> Result<Option<PrInfo>> {
            Ok(Some(PrInfo {
                agit: None,
                number: 7,
                state: PrState::Merged {
                    merge_commit: "0".repeat(40),
                },
                head_sha: "0".repeat(40),
                head_ref: "refs/pull/7/head".into(),
                title: "t".into(),
                draft: false,
                base_ref: Some("master".into()),
                head_repo: None,
                merge_base: None,
            }))
        }
    }

    /// A forge that cannot be asked, and has no lookup by branch.
    struct NoForge;

    impl PrReader for NoForge {
        fn pr(&self, _: &str, _: u64) -> Result<Option<PrInfo>> {
            anyhow::bail!("no forge")
        }

        fn commit_status(&self, _: &str, _: &str) -> Result<Option<CiState>> {
            anyhow::bail!("no forge")
        }
    }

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

    /// A clone of a forge repo with one commit on master, detached at
    /// `origin/master`.
    fn checkout(tmp: &TempDir) -> Checkout {
        let forge = tmp.path().join("forge");
        let dir = tmp.path().join("swan-lake");
        fs::create_dir_all(&forge).unwrap();
        g(&forge, &["init", "-q", "--bare", "-b", "master"]);
        g(
            tmp.path(),
            &["clone", "-q", &forge.display().to_string(), "swan-lake"],
        );
        g(&dir, &["commit", "-q", "--allow-empty", "-m", "base"]);
        g(&dir, &["push", "-q", "origin", "HEAD:master"]);
        g(&dir, &["fetch", "-q", "origin"]);
        g(&dir, &["checkout", "-q", "--detach", "origin/master"]);
        Checkout {
            name: "swan-lake".into(),
            dir,
            shared: None,
        }
    }

    fn keep(c: &Checkout) -> Option<String> {
        match judge_checkout(c, "swan-lake", "origin/master", &NoForge).unwrap() {
            Judgement::Keep(why) => Some(why),
            Judgement::Remove(judged) => {
                assert_eq!(judged.merged, Merged::InBase);
                None
            }
        }
    }

    #[test]
    fn a_checkout_detached_at_its_base_is_removable() {
        let tmp = TempDir::new("swl-ws-prune-test").unwrap();
        let c = checkout(&tmp);
        assert_eq!(keep(&c), None);
        g(&c.dir, &["commit", "-q", "--allow-empty", "-m", "local"]);
        assert!(keep(&c).unwrap().contains("is not in origin/master"));
    }

    #[test]
    fn a_branch_whose_remote_branch_is_in_the_base_is_removable() {
        let tmp = TempDir::new("swl-ws-prune-test").unwrap();
        let c = checkout(&tmp);
        g(&c.dir, &["switch", "-q", "-c", "sl-1-x"]);
        g(&c.dir, &["commit", "-q", "--allow-empty", "-m", "change"]);
        g(&c.dir, &["push", "-q", "origin", "sl-1-x"]);
        // Pushed, and not merged: kept, also with HEAD back at the base.
        g(&c.dir, &["reset", "-q", "--hard", "origin/master"]);
        assert_eq!(
            keep(&c).as_deref(),
            Some("origin/sl-1-x has commits not in origin/master")
        );
        // Merged: the remote branch is in the base.
        g(&c.dir, &["push", "-q", "origin", "origin/sl-1-x:master"]);
        g(&c.dir, &["fetch", "-q", "origin"]);
        assert_eq!(keep(&c), None);
    }

    #[test]
    fn only_swls_generated_envrc_local_does_not_keep_a_checkout() {
        let tmp = TempDir::new("swl-ws-prune-test").unwrap();
        let c = checkout(&tmp);
        let envrc: PathBuf = c.dir.join(".envrc.local");
        fs::write(&envrc, "use_flake_args+=(--impure)\n").unwrap();
        assert_eq!(
            keep(&c).as_deref(),
            Some("uncommitted or untracked files: ?? .envrc.local")
        );
        fs::write(&envrc, format!("{GENERATED_MARKER} for the workspace x\n")).unwrap();
        assert!(envrc.is_file());
        assert_eq!(keep(&c), None);
        fs::write(c.dir.join("notes.txt"), "x").unwrap();
        assert_eq!(
            keep(&c).as_deref(),
            Some("uncommitted or untracked files: ?? notes.txt")
        );
    }

    #[test]
    fn a_branch_not_merged_into_its_upstream_is_kept() {
        let tmp = TempDir::new("swl-ws-prune-test").unwrap();
        let c = checkout(&tmp);
        g(&c.dir, &["switch", "-q", "-c", "sl-1-x"]);
        g(&c.dir, &["commit", "-q", "--allow-empty", "-m", "a"]);
        g(&c.dir, &["push", "-q", "-u", "origin", "sl-1-x"]);
        g(&c.dir, &["commit", "-q", "--allow-empty", "-m", "b"]);
        // Both in the base, b not on the branch's upstream.
        g(&c.dir, &["push", "-q", "origin", "HEAD:master"]);
        g(&c.dir, &["fetch", "-q", "origin"]);
        assert_eq!(
            keep(&c).as_deref(),
            Some(
                "sl-1-x is not merged into its upstream origin/sl-1-x, so git branch -d would \
                 refuse it"
            )
        );
        g(&c.dir, &["push", "-q", "origin", "sl-1-x"]);
        g(&c.dir, &["fetch", "-q", "origin"]);
        assert_eq!(keep(&c), None);
    }

    #[test]
    fn a_branch_gone_on_the_remote_with_head_not_in_the_base_asks_the_forge() {
        let tmp = TempDir::new("swl-ws-prune-test").unwrap();
        let c = checkout(&tmp);
        g(&c.dir, &["switch", "-q", "-c", "sl-1-x"]);
        g(&c.dir, &["commit", "-q", "--allow-empty", "-m", "a"]);
        let head = g(&c.dir, &["rev-parse", "HEAD"]);
        assert_eq!(
            keep(&c),
            Some(format!(
                "HEAD {} is not in origin/master, and the MR of sl-1-x cannot be looked up: this \
                 reader does not look up MRs by branch",
                short(&head)
            ))
        );
        // Detached, no MR is looked up.
        g(&c.dir, &["switch", "-q", "--detach"]);
        assert_eq!(
            keep(&c),
            Some(format!("HEAD {} is not in origin/master", short(&head)))
        );
    }

    #[test]
    fn a_checkout_of_an_mr_closed_as_obsolete_goes_when_clean_and_pushed() {
        let tmp = TempDir::new("swl-ws-prune-test").unwrap();
        let c = checkout(&tmp);
        let judge = || judge_obsolete(&c, "origin/master", 7).unwrap();
        g(&c.dir, &["switch", "-q", "-c", "sl-1-x"]);
        g(&c.dir, &["commit", "-q", "--allow-empty", "-m", "a"]);
        let head = g(&c.dir, &["rev-parse", "HEAD"]);
        g(&c.dir, &["push", "-q", "origin", "sl-1-x"]);
        let goes = Judgement::Remove(Judged {
            merged: Merged::Obsolete(7),
            head: head.clone(),
            branch: Some("sl-1-x".into()),
        });
        assert_eq!(judge(), goes);
        // Untracked files keep it.
        fs::write(c.dir.join("notes.txt"), "x").unwrap();
        assert_eq!(
            judge(),
            Judgement::Keep("uncommitted or untracked files: ?? notes.txt".into())
        );
        fs::remove_file(c.dir.join("notes.txt")).unwrap();
        // Its branch gone on the remote: its commit is on no remote branch,
        // unless recorded as one that came from the remote.
        g(&c.dir, &["push", "-q", "origin", "--delete", "sl-1-x"]);
        g(&c.dir, &["fetch", "-q", "--prune", "origin"]);
        assert_eq!(
            judge(),
            Judgement::Keep(format!(
                "its MR was closed as obsolete, but it has commits on no remote branch: {}",
                g(&c.dir, &["log", "-1", "--format=%h %s"])
            ))
        );
        crate::git::record_branch(&c.dir, "sl-1-x", &head).unwrap();
        assert_eq!(judge(), goes);
    }

    #[test]
    fn routine_ignored_files() {
        let tmp = TempDir::new("swl-ws-prune-test").unwrap();
        let d = tmp.path();
        for (path, routine) in [
            (".direnv/", true),
            ("result", true),
            ("result-1", true),
            (".swl/", true),
            ("progress.md", false),
            ("sub/result", false),
            (".envrc.local", false),
        ] {
            assert_eq!(routine_ignored(d, path), routine, "{path}");
        }
        fs::write(d.join(".envrc.local"), format!("{GENERATED_MARKER} x\n")).unwrap();
        assert!(routine_ignored(d, ".envrc.local"));
        assert!(generated_envrc(d, ".envrc.local"));
    }

    #[test]
    fn a_branch_merged_rebased_goes_but_for_merge_or_empty_commits() {
        let tmp = TempDir::new("swl-ws-prune-test").unwrap();
        let c = checkout(&tmp);
        let judge = || judge_checkout(&c, "swan-lake", "origin/master", &MergedForge).unwrap();
        g(&c.dir, &["switch", "-q", "-c", "sl-1-x"]);
        fs::write(c.dir.join("a.txt"), "a").unwrap();
        g(&c.dir, &["add", "a.txt"]);
        g(&c.dir, &["commit", "-q", "-m", "a"]);
        // Master moves on, then gets the change rebased, and an empty
        // commit.
        g(&c.dir, &["switch", "-q", "--detach", "origin/master"]);
        fs::write(c.dir.join("o.txt"), "o").unwrap();
        g(&c.dir, &["add", "o.txt"]);
        g(&c.dir, &["commit", "-q", "-m", "o"]);
        g(&c.dir, &["cherry-pick", "sl-1-x"]);
        g(&c.dir, &["commit", "-q", "--allow-empty", "-m", "empty"]);
        g(&c.dir, &["push", "-q", "origin", "HEAD:master"]);
        g(&c.dir, &["fetch", "-q", "origin"]);
        g(&c.dir, &["switch", "-q", "sl-1-x"]);
        let head = g(&c.dir, &["rev-parse", "HEAD"]);
        assert_eq!(
            judge(),
            Judgement::Remove(Judged {
                merged: Merged::Rebased(7),
                head,
                branch: Some("sl-1-x".into()),
            })
        );
        // An empty commit is matched by none, also with one in the base.
        g(&c.dir, &["commit", "-q", "--allow-empty", "-m", "mine"]);
        assert_eq!(
            judge(),
            Judgement::Keep(format!(
                "MR swan-lake#7 ({}) merged but 1 local commit not in origin/master",
                crate::forge::pr_url("swan-lake", 7)
            ))
        );
        g(&c.dir, &["reset", "-q", "--hard", "HEAD~1"]);
        // A merge commit is not compared by git cherry: kept.
        g(
            &c.dir,
            &["merge", "-q", "--no-ff", "-m", "m", "origin/master~2"],
        );
        assert_eq!(
            judge(),
            Judgement::Keep(format!(
                "MR swan-lake#7 ({}) merged but HEAD has merge commits not in origin/master",
                crate::forge::pr_url("swan-lake", 7)
            ))
        );
    }

    #[test]
    fn an_ignored_git_repository_keeps_a_checkout() {
        let tmp = TempDir::new("swl-ws-prune-test").unwrap();
        let c = checkout(&tmp);
        fs::write(c.dir.join(".git/info/exclude"), "vendor/\n").unwrap();
        fs::create_dir_all(c.dir.join("vendor/foo/src")).unwrap();
        fs::write(c.dir.join("vendor/foo/src/x"), "x").unwrap();
        assert_eq!(keep(&c), None);
        fs::create_dir_all(c.dir.join("vendor/foo/.git")).unwrap();
        fs::write(c.dir.join("vendor/foo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(
            keep(&c).as_deref(),
            Some(
                "the ignored vendor/ holds a git repository, which removing the checkout would \
                 delete"
            )
        );
    }
}
