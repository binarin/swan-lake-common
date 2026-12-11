//! `swl ws remove`: drops a workspace that is abandoned, or to be joined
//! afresh. Each checkout goes with `git worktree remove` from its source,
//! its branch with it when the branch's commits are pushed, or when its MR
//! merged them rebased (by `swl ws prune`'s rule, the forge asked), then
//! the directory. Nothing is removed while a checkout holds work that is
//! not committed or pushed, unless `--force`.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};

use crate::{
    config::Config,
    forge::PrReader,
    git::{
        branch_record, checkout_record, force_pushed, force_pushed_message, git, git_ok,
        refresh_record, short, unpushed, valid_branch,
    },
    report::Report,
    start::common_dir,
    style::Tone,
    workspace::{Checkout, Workspace},
    workspace_link,
    ws_add::{Fetcher, base_remote, checkout_repo, worktrees},
    ws_prune::{
        delete_rebased_branch, ignored_files, merged_rebased, remove_generated_envrc, uncommitted,
    },
};

/// A checkout to remove, and what of it would be lost.
struct Removal<'a> {
    checkout: &'a Checkout,
    repo: String,
    source: PathBuf,
    /// The source's base remote: only its branches count as pushed.
    remote: Option<String>,
    /// HEAD and its branch when the checkout was checked.
    head: String,
    branch: Option<String>,
    /// `refs/remotes/<remote>/<branch>`, when there is one.
    tracking: Option<String>,
    /// The branch that keeps the commits pushed nowhere of a detached
    /// checkout removed with `--force`: `swl-kept/<workspace>-<checkout>`.
    kept_branch: String,
    /// Why it holds work: uncommitted or untracked files, commits pushed
    /// nowhere (and why they did not land rebased, when that was judged).
    held: Vec<String>,
    /// The MR that merged its branch rebased ([`merged_rebased`]): the
    /// branch's commits are on no remote branch, but their changes are in
    /// the base.
    rebased: Option<u64>,
    /// Its ignored files that removing it deletes, as
    /// [`ignored_files`] names them.
    ignored: Vec<String>,
}

/// The commits of a list, for a message: one per line, at most ten.
fn commit_lines(commits: &[String]) -> String {
    let mut lines: Vec<String> = commits.iter().take(10).cloned().collect();
    if commits.len() > 10 {
        lines.push(format!("… and {} more", commits.len() - 10));
    }
    lines.join("\n")
}

/// Why a checkout is not one that `git worktree remove` from its source
/// may remove, and what to do instead: `remedy` is ` (…)`, or empty.
pub(crate) struct NotRemovable {
    pub why: String,
    pub remedy: String,
}

/// Why the checkout `c` is not one to remove from `source`, if it is not:
/// it must be a linked worktree of `source`, there and not through a
/// symbolic link, not the source's main working tree, and not locked.
pub(crate) fn not_removable(c: &Checkout, source: &Path) -> Result<Option<NotRemovable>> {
    let dir = c.dir.display();
    let not = |why: String, remedy: String| Ok(Some(NotRemovable { why, remedy }));
    if fs::symlink_metadata(&c.dir)
        .with_context(|| format!("reading {dir}"))?
        .file_type()
        .is_symlink()
    {
        return not(
            format!("{dir} is a symbolic link"),
            " (remove the link by hand)".into(),
        );
    }
    let elsewhere = || {
        not(
            format!("{dir} is not a worktree of {}", source.display()),
            " (move it away, or remove it by hand)".into(),
        )
    };
    let top = git_ok(&c.dir, &["rev-parse", "--show-toplevel"])
        .map(PathBuf::from)
        .and_then(|t| t.canonicalize().ok());
    if top.as_deref() != Some(c.dir.as_path())
        || common_dir(&c.dir).is_none()
        || common_dir(&c.dir) != common_dir(source)
    {
        return elsewhere();
    }
    let all = worktrees(source)?;
    match all
        .iter()
        .position(|w| w.path.canonicalize().is_ok_and(|p| p == c.dir))
    {
        Some(0) => not(
            format!(
                "{dir} is the main working tree of {}, not a worktree of a workspace",
                source.display()
            ),
            String::new(),
        ),
        Some(i) if all[i].locked => not(
            format!("{dir} is locked"),
            format!(" (git -C {} worktree unlock {dir})", source.display()),
        ),
        Some(_) => Ok(None),
        None => elsewhere(),
    }
}

/// The checkout as one to remove, after the source's base remote is
/// fetched (unless `--no-fetch`). It must be a worktree to remove from its
/// repo's configured source ([`not_removable`]); the branch that would keep
/// its commits with `--force` must be free. Commits on no remote branch do
/// not hold a clean checkout on a branch gone from the remote, whose base
/// is known, when `reader` tells that its MR merged them rebased
/// ([`merged_rebased`]); else why not (the base not known included) is
/// said after them.
fn plan<'a>(
    config: &Config,
    workspace: &str,
    c: &'a Checkout,
    force: bool,
    fetcher: &Fetcher,
    reader: &dyn PrReader,
) -> Result<Removal<'a>> {
    let repo = checkout_repo(&c.name)?;
    let rc = config.repo(&repo)?;
    let source = rc.source.clone();
    let remote = base_remote(&source, rc.base())?;
    if let Some(remote) = &remote {
        fetcher.fetch(&source, remote)?;
    }
    if let Some(n) = not_removable(c, &source)? {
        bail!("{}; nothing was removed{}", n.why, n.remedy);
    }
    let dir = c.dir.display();
    let head = git(&c.dir, &["rev-parse", "HEAD"])?;
    let branch = git_ok(&c.dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let tracking = match (&remote, &branch) {
        (Some(r), Some(b)) => Some(format!("refs/remotes/{r}/{b}"))
            .filter(|t| git_ok(&c.dir, &["rev-parse", "--verify", "--quiet", t]).is_some()),
        _ => None,
    };
    let mut held = Vec::new();
    let changed = uncommitted(&c.dir)?;
    if !changed.is_empty() {
        held.push(format!(
            "uncommitted or untracked files: {}",
            changed.join(", ")
        ));
    }
    if let Some(r) = &remote
        && fetcher.enabled()
    {
        refresh_record(&c.dir, r)?;
    }
    let recorded = checkout_record(&c.dir);
    let commits = unpushed(
        &c.dir,
        "HEAD",
        remote.as_deref(),
        tracking.as_deref(),
        recorded.as_deref(),
    )?;
    let mut rebased = None;
    if !commits.is_empty() {
        let mut why = match (&branch, &tracking, &recorded) {
            (Some(b), Some(t), Some(r)) if force_pushed(&c.dir, r, t) => force_pushed_message(
                &format!("branch {b}"),
                &commits,
                &source,
                b,
                t.strip_prefix("refs/remotes/").unwrap_or(t),
                r,
                Some(&c.dir),
            ),
            _ => format!("commits on no remote branch:\n{}", commit_lines(&commits)),
        };
        let base = rc.base();
        if let (Some(b), Some(_), None) = (&branch, &remote, &tracking)
            && changed.is_empty()
        {
            let base_known = git_ok(
                &c.dir,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{base}^{{commit}}"),
                ],
            )
            .is_some();
            if base_known {
                let not_in = format!("HEAD {} is not in {base}", short(&head));
                match merged_rebased(&c.dir, &repo, base, b, &not_in, reader)? {
                    Ok(n) => rebased = Some(n),
                    Err(reason) => why = format!("{why}\n{reason}"),
                }
            } else {
                why = format!("{why}\nits base {base} is not known here");
            }
        }
        if rebased.is_none() {
            held.push(why);
        }
    }
    let kept_branch = format!("swl-kept/{workspace}-{}", c.name);
    if force && branch.is_none() && !commits.is_empty() {
        if !valid_branch(&kept_branch) {
            bail!(
                "{kept_branch:?}, the branch to keep the commits of the detached {dir}, is not a \
                 valid branch name; nothing was removed"
            );
        }
        if git_ok(
            &source,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{kept_branch}"),
            ],
        )
        .is_some()
        {
            bail!(
                "the branch {kept_branch} of {repo}, to keep the commits of the detached {dir}, \
                 exists already: rename or delete it (git -C {} branch), then rerun; nothing was \
                 removed",
                source.display()
            );
        }
    }
    Ok(Removal {
        checkout: c,
        repo,
        source,
        remote,
        head,
        branch,
        tracking,
        kept_branch,
        held,
        rebased,
        ignored: ignored_files(&c.dir)?,
    })
}

/// Removes the checkout's worktree, then its branch when the branch's
/// commits are pushed (else the branch is kept, and said so), or when its
/// MR merged it rebased, from the HEAD that [`plan`] found only
/// ([`delete_rebased_branch`]). Without `--force`, only when its HEAD,
/// branch and files are as [`plan`] found them. With `--force`, the
/// commits pushed nowhere of a detached checkout are kept on the branch
/// `kept_branch`, and said so.
fn remove(report: &Report, r: &Removal, force: bool) -> Result<()> {
    let dir = &r.checkout.dir;
    let head = git(dir, &["rev-parse", "HEAD"])?;
    let branch = git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    if !force {
        let changed = uncommitted(dir)?;
        if head != r.head || branch != r.branch || !changed.is_empty() {
            bail!(
                "{} changed while swl ws remove ran (its HEAD, branch or files); it was kept: \
                 rerun swl ws remove",
                dir.display()
            );
        }
    }
    if force && branch.is_none() {
        let recorded = checkout_record(dir);
        let commits = unpushed(dir, "HEAD", r.remote.as_deref(), None, recorded.as_deref())?;
        if !commits.is_empty() {
            let kept = format!("refs/heads/{}", r.kept_branch);
            git(
                &r.source,
                &[
                    "update-ref",
                    "-m",
                    "swl ws remove: keep the commits of a detached checkout",
                    &kept,
                    &head,
                    "",
                ],
            )
            .with_context(|| format!("keeping the commits of {} on {kept}", dir.display()))?;
            report.warn(format!(
                "kept the commits of {}, detached at {head}, on the branch {} of {}:\n{}\n\
                 git -C {} branch -D {1} drops them",
                r.checkout.name,
                r.kept_branch,
                r.repo,
                commit_lines(&commits),
                r.source.display()
            ));
        }
    }
    if !r.ignored.is_empty() {
        report.step(format!(
            "deleting the ignored files of {}: {}",
            r.checkout.name,
            r.ignored.join(", ")
        ));
    }
    remove_generated_envrc(dir)?;
    let dir_s = dir.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&dir_s);
    git(&r.source, &args).with_context(|| format!("removing the worktree {}", dir.display()))?;
    report.outcome(Tone::Good, format!("removed {}", dir.display()));
    let Some(b) = &branch else {
        return Ok(());
    };
    if let Some(n) = r.rebased
        && r.branch.as_ref() == Some(b)
    {
        delete_rebased_branch(report, &r.source, &r.repo, b, &r.head, n);
        return Ok(());
    }
    let recorded = branch_record(&r.source, b);
    let commits = unpushed(
        &r.source,
        &format!("refs/heads/{b}"),
        r.remote.as_deref(),
        // With --force, the checkout may have switched branches since it
        // was checked: no remote branch is known for the new one.
        r.tracking
            .as_deref()
            .filter(|_| r.branch.as_ref() == Some(b)),
        recorded.as_deref(),
    )?;
    if !commits.is_empty() {
        report.warn(format!(
            "kept the branch {b} of {}, which has commits on no remote branch:\n{}\n\
             git -C {} branch -D {b} drops them",
            r.repo,
            commit_lines(&commits),
            r.source.display()
        ));
        return Ok(());
    }
    match git(&r.source, &["branch", "--quiet", "-D", b]) {
        Ok(_) => report.outcome(
            Tone::Good,
            format!(
                "deleted the branch {b} of {}: its commits are on remote branches",
                r.repo
            ),
        ),
        Err(e) => report.warn(format!("kept the branch {b} of {}: {e:#}", r.repo)),
    }
    Ok(())
}

/// `swl ws remove`: the workspace at `root`, from `cwd`; `reader` tells
/// which branches merged rebased.
pub fn run(
    config: &Config,
    root: &Path,
    cwd: &Path,
    force: bool,
    fetcher: &Fetcher,
    reader: &dyn PrReader,
) -> Result<()> {
    let ws = Workspace::scan(root)?;
    let dot_swl = ws.root.join(".swl");
    if ws.checkouts.is_empty() && !dot_swl.is_dir() {
        bail!(
            "{} is not a workspace: it has no checkouts and no .swl; nothing was removed",
            ws.root.display()
        );
    }
    let name = ws
        .root
        .file_name()
        .map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let removals = ws
        .checkouts
        .iter()
        .map(|c| plan(config, &name, c, force, fetcher, reader))
        .collect::<Result<Vec<_>>>()?;
    let report = Report::new("swl ws remove");
    report.section_workspace(&ws.root);
    let held: Vec<&Removal> = removals.iter().filter(|r| !r.held.is_empty()).collect();
    for r in &held {
        let why = r.held.join("; ");
        if force {
            report.warn(format!(
                "removing {} anyway (--force): {why}",
                r.checkout.name
            ));
        } else {
            report.warn(format!("keeping {}: {why}", r.checkout.name));
        }
    }
    if !force && !held.is_empty() {
        report.end(
            Tone::Warn,
            format!(
                "kept the workspace {}; nothing was removed",
                workspace_link::path(&ws.root)
            ),
        );
        bail!(
            "{} holds work that is not committed or pushed (above): commit and push it, or pass \
             --force to remove the workspace anyway",
            ws.root.display()
        );
    }
    // The current directory may be in the workspace: out of it, so that
    // nothing that runs on is left in a removed directory.
    let inside = cwd
        .canonicalize()
        .is_ok_and(|cwd| cwd.starts_with(&ws.root));
    if inside && let Some(parent) = ws.root.parent() {
        std::env::set_current_dir(parent)
            .with_context(|| format!("changing to {}", parent.display()))?;
    }
    for r in &removals {
        if let Err(e) = remove(&report, r, force) {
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
    if dot_swl.exists() {
        fs::remove_dir_all(&dot_swl).with_context(|| format!("removing {}", dot_swl.display()))?;
    }
    match fs::remove_dir(&ws.root) {
        Ok(()) => report.end(Tone::Good, format!("removed {}", ws.root.display())),
        Err(e) => report.end(
            Tone::Warn,
            format!(
                "kept {}, which has other files: {e}",
                workspace_link::path(&ws.root)
            ),
        ),
    }
    if inside {
        report.say(
            Tone::Plain,
            format!(
                "the current directory was in {}; cd out of it",
                ws.root.display()
            ),
        );
        if let Some(parent) = ws.root.parent()
            && !ws.root.exists()
        {
            crate::hook::write_cd_file("swl ws remove", parent);
        }
    }
    Ok(())
}
