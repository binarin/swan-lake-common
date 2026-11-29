//! `swl ws prune`: removes every workspace whose checkouts hold nothing
//! that is not in their bases. `swl ls` marks the same workspaces
//! `removable`, and `swl land` removes a landed checkout by the same rule
//! ([`judge_checkout`], [`remove_checkout`]). Read from git, with the refs
//! the caller fetched; the forge is asked only about a branch whose commits
//! are not in the base, for its MR.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use crate::{
    config::Config,
    env::GENERATED_MARKER,
    forge::{PrReader, PrState},
    git::{STATUS_PORCELAIN, git, git_ok, short},
    report::Report,
    style::Tone,
    workspace::{Checkout, Workspace},
    workspace_location::directories,
    ws_add::{Fetcher, base_remote},
    ws_remove::not_removable,
};

/// How a checkout that [`judge_checkout`] lets go is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removable {
    /// Its HEAD is in its base: its branch goes with `git branch -d`.
    InBase,
    /// Its HEAD is not in its base, but its branch's MR, this one, merged
    /// and every commit of it has a patch-equivalent one in the base (it
    /// was rebased before it landed): its branch goes with `git branch -D`.
    MergedRebased(u64),
}

/// Whether a checkout is kept, and why, or how it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Judgement {
    Keep(String),
    Remove(Removable),
}

/// A checkout to remove: of `repo`, a worktree of `source`, its base `base`.
pub(crate) struct Removal<'a> {
    pub checkout: &'a Checkout,
    pub repo: String,
    pub source: PathBuf,
    pub base: String,
    pub how: Removable,
}

/// The repo of a checkout: its name, or for a shared one the repo before
/// the `@`.
fn repo_of(c: &Checkout) -> &str {
    c.shared
        .as_ref()
        .map_or(c.name.as_str(), |(r, _)| r.as_str())
}

/// The workspace's checkouts as removals, or why it is kept: of the first
/// checkout that [`judge_checkout`] keeps, or that is not in the repos
/// config, `<checkout>: <why>`. A workspace without checkouts is kept.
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
        match judge_checkout(c, repo, rc.base(), reader)? {
            Judgement::Keep(why) => return Ok(Err(format!("{}: {why}", c.name))),
            Judgement::Remove(how) => removals.push(Removal {
                checkout: c,
                repo: repo.to_string(),
                source: rc.source.clone(),
                base: rc.base().to_string(),
                how,
            }),
        }
    }
    Ok(Ok(removals))
}

/// Why `swl ws prune` keeps the workspace, or `None` when it removes it:
/// what `swl ls` marks `removable`.
pub fn keep_reason(
    ws: &Workspace,
    config: &Config,
    reader: &dyn PrReader,
) -> Result<Option<String>> {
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

/// Whether the checkout `c` of `repo` holds something not in `base`, and
/// so is kept, or how it goes. It goes when `git status --porcelain` shows
/// no changes and no untracked files (but swl's generated `.envrc.local`;
/// ignored files do not count), its HEAD is in the base (also detached at
/// the base), its branch is gone on the remote or in the base, and `git
/// branch -d` would delete its branch (merged into its upstream, when that
/// is known here). Or its HEAD is not in the base, but see
/// [`merged_rebased`].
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
    if !in_base(dir, &head, base) {
        let not_in = format!("HEAD {} is not in {base}", short(&head));
        return match (&branch, &remote, &tracking) {
            (Some(b), Some(_), None) => merged_rebased(dir, repo, base, b, &not_in, reader),
            _ => keep(not_in),
        };
    }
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
    Ok(Judgement::Remove(Removable::InBase))
}

/// Whether the checkout at `dir`, clean, on `branch`, which is gone on the
/// remote, with HEAD not in `base` (`not_in` says so), landed rebased: the
/// forge has an MR of `branch` into the base's branch that merged, and
/// every commit of HEAD that is not in the base has a patch-equivalent one
/// there (`git cherry` shows no `+`). A forge that cannot be asked keeps
/// it.
fn merged_rebased(
    dir: &Path,
    repo: &str,
    base: &str,
    branch: &str,
    not_in: &str,
    reader: &dyn PrReader,
) -> Result<Judgement> {
    let keep = |why: String| Ok(Judgement::Keep(why));
    let base_branch = base.split_once('/').map_or(base, |(_, b)| b);
    let info = match reader.pr_of_branch(repo, base_branch, branch) {
        Ok(Some(info)) => info,
        Ok(None) => {
            return keep(format!(
                "{not_in}, and {repo} has no MR of {branch} ({})",
                reader.not_found()
            ));
        }
        Err(e) => {
            return keep(format!(
                "{not_in}, and the MR of {branch} cannot be looked up: {e:#}"
            ));
        }
    };
    let mr = format!("{repo}#{}", info.number);
    if !matches!(info.state, PrState::Merged { .. }) {
        return keep(format!(
            "{not_in}, and its MR {mr} is {}",
            info.state.describe()
        ));
    }
    let left = git(dir, &["cherry", base, "HEAD"])?
        .lines()
        .filter(|l| l.starts_with('+'))
        .count();
    if left > 0 {
        let commits = if left == 1 { "commit" } else { "commits" };
        return keep(format!(
            "MR {mr} merged but {left} local {commits} not in {base}"
        ));
    }
    Ok(Judgement::Remove(Removable::MergedRebased(info.number)))
}

/// Removes the checkout of `r`, which [`judge_checkout`] lets go: its
/// branch (off it, detached at the base: with `git branch -d`, so that git
/// checks it merged, or `git branch -D` for a branch merged rebased), swl's
/// generated `.envrc.local`, then the worktree with `git worktree remove`
/// from its source, its ignored files with it (named, but routine ones).
/// Whether it was removed: a checkout that is not a worktree to remove
/// ([`not_removable`]), whose branch git does not delete (it is switched
/// back to it), or whose worktree git does not remove is kept, and said so.
/// A dry run says what it would do.
pub(crate) fn remove_checkout(report: &Report, r: &Removal, dry_run: bool) -> Result<bool> {
    let c = r.checkout;
    let dir = &c.dir;
    if let Some(n) = not_removable(c, &r.source)? {
        report.warn(format!("keeping {}: {}{}", c.name, n.why, n.remedy));
        return Ok(false);
    }
    let ignored = ignored_files(dir)?;
    let branch = git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let (delete, how) = match r.how {
        Removable::InBase => ("-d", String::new()),
        Removable::MergedRebased(n) => (
            "-D",
            format!(" (git branch -D: {}#{n} merged it rebased)", r.repo),
        ),
    };
    if dry_run {
        report.step(format!(
            "would remove {}{}",
            dir.display(),
            branch
                .as_deref()
                .map(|b| format!(" and its branch {b}{how}"))
                .unwrap_or_default()
        ));
        if !ignored.is_empty() {
            report.step(format!(
                "would delete the ignored files of {}: {}",
                c.name,
                ignored.join(", ")
            ));
        }
        return Ok(true);
    }
    if let Some(b) = &branch {
        git(dir, &["switch", "--quiet", "--detach", &r.base])?;
        if let Err(e) = git(dir, &["branch", "--quiet", delete, b]) {
            git(dir, &["switch", "--quiet", b])
                .with_context(|| format!("switching {} back to {b}", dir.display()))?;
            report.warn(format!(
                "keeping {}: git branch {delete} {b} refused: {e:#}",
                c.name
            ));
            return Ok(false);
        }
        let merged = match r.how {
            Removable::InBase => format!("deleted the merged branch {b} of {}", r.repo),
            Removable::MergedRebased(_) => format!("deleted the branch {b} of {}{how}", r.repo),
        };
        report.outcome(Tone::Good, merged);
    }
    if !ignored.is_empty() {
        report.step(format!(
            "deleting the ignored files of {}: {}",
            c.name,
            ignored.join(", ")
        ));
    }
    remove_generated_envrc(dir)?;
    if let Err(e) = git(&r.source, &["worktree", "remove", &dir.to_string_lossy()]) {
        report.warn(format!("keeping {}: {e:#}", c.name));
        return Ok(false);
    }
    report.outcome(Tone::Good, format!("removed {}", dir.display()));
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

/// Removes the workspace's checkouts (`removals`), then, when they are
/// all removed, its directory ([`remove_directory`]). Whether the
/// directory was removed (or would be, in a dry run).
fn remove_workspace(
    report: &Report,
    ws: &Workspace,
    removals: &[Removal],
    dry_run: bool,
) -> Result<bool> {
    let root = ws.root.display();
    report.section(format!("workspace {root}"));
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
            format!("kept {} and the workspace {root}", kept.join(", ")),
        );
        return Ok(false);
    }
    remove_directory(report, ws, dry_run)
}

/// Removes the directory of the workspace, whose checkouts are removed:
/// `.swl`, then the directory, which other files keep (it is not emptied).
/// Whether it was removed (or would be, in a dry run). It ends the
/// workspace's section.
pub(crate) fn remove_directory(report: &Report, ws: &Workspace, dry_run: bool) -> Result<bool> {
    let root = ws.root.display();
    let others = leftovers(ws)?;
    if dry_run {
        if others.is_empty() {
            report.end(Tone::Plain, format!("would remove {root}"));
            return Ok(true);
        }
        report.end(
            Tone::Warn,
            format!(
                "would keep {root}, which has other files: {}",
                others.join(", ")
            ),
        );
        return Ok(false);
    }
    let dot_swl = ws.root.join(".swl");
    if dot_swl.exists() {
        fs::remove_dir_all(&dot_swl).with_context(|| format!("removing {}", dot_swl.display()))?;
    }
    match fs::remove_dir(&ws.root) {
        Ok(()) => {
            report.end(Tone::Good, format!("removed {root}"));
            Ok(true)
        }
        Err(e) => {
            let why = if others.is_empty() {
                e.to_string()
            } else {
                others.join(", ")
            };
            report.end(
                Tone::Warn,
                format!("kept {root}, which has other files: {why}"),
            );
            Ok(false)
        }
    }
}

fn count(n: usize) -> String {
    format!("{n} workspace{}", if n == 1 { "" } else { "s" })
}

/// `swl ws prune [--dry-run] [--no-fetch]`, from `cwd`: every workspace
/// below the repos config's `workspaces` directory that [`judge`] lets go
/// is removed, the others are named with why they are kept. The checkouts'
/// base remotes are fetched first, each source once (unless `--no-fetch`);
/// afterwards `git worktree prune` runs in each configured source that
/// exists, a failure only a warning.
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
    let scanned: Vec<(String, Result<Workspace>)> = dirs
        .iter()
        .map(|d| {
            let name = d.file_name().map_or_else(
                || d.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            (name, Workspace::scan(d))
        })
        .collect();
    for ws in scanned.iter().filter_map(|(_, ws)| ws.as_ref().ok()) {
        for c in &ws.checkouts {
            // A checkout that git cannot read is judged, and kept, below.
            if let Ok(Some(r)) = base_remote(&c.dir, config.base_for(repo_of(c))) {
                fetcher.fetch(&c.dir, &r)?;
            }
        }
    }
    let cwd = cwd.canonicalize().ok();
    let mut left: Option<PathBuf> = None;
    let (mut removed, mut kept) = (0, 0);
    for (name, ws) in &scanned {
        let judged = match ws {
            Ok(ws) => judge(ws, config, reader)
                .unwrap_or_else(|e| Err(format!("{e:#}")))
                .and_then(|removals| {
                    for r in &removals {
                        match not_removable(r.checkout, &r.source) {
                            Ok(None) => {}
                            Ok(Some(n)) => {
                                return Err(format!("{}: {}{}", r.checkout.name, n.why, n.remedy));
                            }
                            Err(e) => return Err(format!("{}: {e:#}", r.checkout.name)),
                        }
                    }
                    Ok((ws, removals))
                }),
            Err(e) => Err(format!("{e:#}")),
        };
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
        if remove_workspace(&report, ws, &removals, dry_run)? {
            removed += 1;
        } else {
            kept += 1;
        }
    }
    if dry_run {
        report.say(
            Tone::Plain,
            format!(
                "dry run, nothing was written: would remove {}, keep {kept}",
                count(removed)
            ),
        );
        return Ok(());
    }
    for (repo, rc) in config.repos() {
        if !rc.source.exists() {
            continue;
        }
        if let Err(e) = git(&rc.source, &["worktree", "prune"]) {
            report.say(
                Tone::Warn,
                format!("warning: git worktree prune in the source of {repo} failed: {e:#}"),
            );
        }
    }
    report.say(
        if removed > 0 { Tone::Good } else { Tone::Plain },
        format!("removed {}, kept {kept}", count(removed)),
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
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, process::Command};

    use super::*;
    use crate::{
        forge::{CiState, PrInfo},
        git::GIT,
        tempdir::TempDir,
    };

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
        let out = Command::new(GIT)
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
            Judgement::Remove(how) => {
                assert_eq!(how, Removable::InBase);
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
}
