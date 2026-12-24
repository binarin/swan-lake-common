//! `swl refresh`, and the step of `swl land` that it shares: an open MR's
//! branch whose head does not contain its base's tip is rebased onto it, in
//! a scratch worktree, and pushed with `--force-with-lease` on the head that
//! was read. The workspace checkout of the branch, which must be clean, on
//! the branch and at that head, is then moved to the pushed head. Conflicts
//! that git's rerere resolves from recorded resolutions do not stop the
//! rebase; it names them.
//!
//! Only the change's own MR branches are rewritten: never a base branch, a
//! promotion branch (`swan-lake-current…`) or swl bump's branch. A consumer
//! branch whose tip is swl's own landing commit, behind a base whose
//! `flake.lock` moved, is rebased without it and finalized anew before the
//! one push, so that no pushed head lacks a landing: the MR's scheduled
//! merge could merge such a head.

use std::{collections::BTreeSet, path::Path, process::ExitCode};

use anyhow::{Context, Result};

use crate::{
    bump::{BUMP_BRANCH, Scratch},
    config::Config,
    env, finalize,
    forge::{PrInfo, PrReader, PrState, pull_ref, slug},
    git::{base_lock_moved, git, git_no_editor, git_ok, record_push, short, valid_branch},
    land::{
        DryRunWriter, Lander, Options, Rejection, Step, experiment_refusal, naming_entries,
        push_rejection, say_waits, stop, waits_code,
    },
    manifest::MANIFEST_FILE,
    mr_ref::MrRef,
    report::Report,
    status::{self, ConsumerFacts, MrFacts, MrRead, Row, RowFacts, Waits},
    style::Tone,
    workspace::Workspace,
    workspace_link,
    ws_add::{Fetcher, base_remote},
    ws_prune,
};

/// Where a part's branch is rebased from.
pub(crate) enum Place<'a> {
    /// The workspace's checkout `dir` of the branch, in the workspace at
    /// `root`: it is moved to the pushed head.
    Checkout { dir: &'a Path, root: &'a Path },
    /// No checkout: only the scratch worktree.
    Scratch,
}

/// One MR branch of the change.
pub(crate) struct Part<'a> {
    /// `repo#n`, as [`MrRef::link`] says it.
    pub(crate) which: String,
    pub(crate) repo: &'a str,
    /// The open MR, as the forge has it.
    pub(crate) info: &'a PrInfo,
    pub(crate) place: Place<'a>,
    /// A consumer MR: swl's own landing commit at its tip is made anew on
    /// a base whose lock moved.
    pub(crate) consumer: bool,
}

/// Why swl never rewrites `branch`, if it does not: the base branch, a
/// promotion branch, or swl bump's own branch.
fn never_rewritten(branch: &str, base_branch: &str) -> Option<&'static str> {
    if branch == base_branch || branch == "master" || branch == "main" {
        Some("a base branch")
    } else if branch == "swan-lake-current" || branch.starts_with("swan-lake-current/") {
        Some("a promotion branch")
    } else if branch == BUMP_BRANCH {
        Some("swl bump's branch, which swl bump rebuilds")
    } else {
        None
    }
}

fn rev(dir: &Path, refname: &str) -> Result<String> {
    git(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{refname}^{{commit}}"),
        ],
    )
    .with_context(|| format!("{refname} is not known in {}", dir.display()))
}

fn is_ancestor(dir: &Path, a: &str, b: &str) -> bool {
    git_ok(dir, &["merge-base", "--is-ancestor", a, b]).is_some()
}

/// Why the checkout at `dir` cannot be moved to a rebased `branch`, and
/// what to do: changed or untracked files (but swl's `.envrc.local`),
/// another branch, or a HEAD other than `observed`, the head of `tracking`.
fn checkout_problem(
    dir: &Path,
    branch: &str,
    observed: &str,
    tracking: &str,
) -> Result<Option<String>> {
    if let Some(changed) = changed_files(dir)? {
        return Ok(Some(format!(
            "it has uncommitted or untracked files: {changed}; commit or remove them"
        )));
    }
    let on = git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    if on.as_deref() != Some(branch) {
        return Ok(Some(format!(
            "it is on {}, not {branch}; switch to {branch}",
            on.as_deref().unwrap_or("a detached HEAD")
        )));
    }
    let head = git(dir, &["rev-parse", "HEAD"])?;
    if head == observed {
        return Ok(None);
    }
    Ok(Some(if is_ancestor(dir, observed, &head) {
        format!(
            "{branch} has commits that {tracking} lacks; push them first (swl publish, or swl \
             land for a landing commit)"
        )
    } else if is_ancestor(dir, &head, observed) {
        format!("{tracking} has commits that {branch} lacks; git pull --ff-only first")
    } else {
        format!("{branch} and {tracking} have diverged; merge or rebase onto {tracking} first")
    }))
}

/// The changed and untracked files of the checkout at `dir`, as `git status
/// --porcelain` lines, but swl's generated `.envrc.local` (as removing a
/// landed checkout counts them); `None` when there are none.
fn changed_files(dir: &Path) -> Result<Option<String>> {
    let status = git(dir, &["status", "--porcelain"])?;
    let changed: Vec<&str> = status
        .lines()
        .filter(|l| !(l.starts_with("?? ") && ws_prune::generated_envrc(dir, &l[3..])))
        .collect();
    Ok((!changed.is_empty()).then(|| changed.join(", ")))
}

/// Moves the checkout at `dir` from `observed` to the pushed `head`,
/// checked again now: `branch` by compare-and-swap from `observed`, then,
/// when HEAD is that branch, the index and working tree (`git read-tree -m
/// -u`, which refuses to overwrite changes; the branch is moved back then).
/// Why not, with the commands to do it by hand.
fn move_checkout(dir: &Path, branch: &str, observed: &str, head: &str) -> Result<Option<String>> {
    let by_hand = format!(
        "git -C {d} switch {branch} && git -C {d} reset --keep {head}",
        d = dir.display()
    );
    let refname = format!("refs/heads/{branch}");
    let on = git_ok(dir, &["symbolic-ref", "--quiet", "HEAD"]);
    let checked_out = on.as_deref() == Some(refname.as_str());
    if checked_out && let Some(changed) = changed_files(dir)? {
        return Ok(Some(format!(
            "it has uncommitted or untracked files now: {changed}; once they are committed or \
             removed (commits go on top of the pushed head), {by_hand}"
        )));
    }
    let cas = ["update-ref", "-m", "swl refresh", &refname, head, observed];
    if git(dir, &cas).is_err() {
        let now = git_ok(dir, &["rev-parse", "--verify", "--quiet", &refname]);
        return Ok(Some(format!(
            "{branch} is at {} now, not {}; bring its new commits onto the pushed head: git -C {} \
             switch {branch} && git -C {} rebase {head}",
            now.as_deref().map_or("(none)", short),
            short(observed),
            dir.display(),
            dir.display()
        )));
    }
    if !checked_out {
        return Ok(Some(format!(
            "{branch} was moved to it, but the checkout is on {} now; git -C {} switch {branch}",
            on.as_deref()
                .and_then(|r| r.strip_prefix("refs/heads/"))
                .unwrap_or("a detached HEAD"),
            dir.display()
        )));
    }
    if let Err(e) = git(dir, &["read-tree", "-m", "-u", observed, head]) {
        let _ = git(dir, &["update-ref", &refname, observed, head]);
        return Ok(Some(format!(
            "its working tree cannot be updated ({e:#}); {by_hand}"
        )));
    }
    Ok(None)
}

/// What [`rebase`] came to.
enum Rebased {
    /// Rebased; each commit whose conflicts git's rerere resolved from
    /// recorded resolutions, as `<short sha> <subject>: <files>`.
    Done(Vec<String>),
    /// Aborted on a conflict that no recorded resolution resolved: the
    /// commit and the files, as `<short sha> <subject>: <files>`.
    Conflict(String),
}

/// Rebases the detached HEAD of `dir` onto `onto`, without the repo's
/// hooks, `tools/swl/version.nix` with swl's merge driver. A commit that
/// stops it with every conflict resolved by git's rerere is committed as
/// rerere resolved it (`git rebase --continue`, the message kept), and the
/// rebase goes on; on any other conflict it aborts and says where.
fn rebase(dir: &Path, onto: &str) -> Result<Rebased> {
    // With rerere.autoUpdate, rerere stages each path it resolves and no
    // other: a path left unmerged is a conflict to resolve by hand. The
    // driver goes to `--continue` too, for the commits after the stop.
    let mut options = crate::merge_driver::git_args()?;
    options.extend(
        [
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "rerere.autoUpdate=true",
        ]
        .map(String::from),
    );
    let options: Vec<&str> = options.iter().map(String::as_str).collect();
    let run = |args: &[&str]| git_no_editor(dir, &[&options[..], args].concat());
    let mut result = run(&[
        "rebase",
        "--quiet",
        "--no-autosquash",
        "--no-update-refs",
        onto,
    ]);
    let mut by_rerere = Vec::new();
    // The commit that the last `--continue` went on from: stopping at it
    // again is not a conflict that rerere resolved.
    let mut continued_from = None;
    while let Err(e) = result {
        let files = git_ok(dir, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default();
        let stopped_at = git_ok(dir, &["rev-parse", "--verify", "--quiet", "REBASE_HEAD"]);
        let commit = git_ok(dir, &["log", "-1", "--format=%h %s", "REBASE_HEAD"]);
        let commit = commit.as_deref().unwrap_or("a commit");
        if files.is_empty() && stopped_at.is_some() && stopped_at != continued_from {
            let resolved = resolved_paths(dir);
            if !resolved.is_empty() {
                by_rerere.push(format!("{commit}: {}", resolved.join(", ")));
                continued_from = stopped_at;
                result = run(&["rebase", "--continue"]);
                continue;
            }
        }
        let _ = git(dir, &["rebase", "--abort"]);
        if files.is_empty() {
            return Err(e.context("rebasing"));
        }
        return Ok(Rebased::Conflict(format!(
            "{commit}: {}",
            files.lines().collect::<Vec<_>>().join(", ")
        )));
    }
    Ok(Rebased::Done(by_rerere))
}

/// The paths of the index at `dir` that were unmerged and are resolved now
/// (its resolve-undo records): those rerere staged at the commit a rebase
/// stopped at, as a new merge starts the index afresh.
fn resolved_paths(dir: &Path) -> Vec<String> {
    let records = git_ok(dir, &["ls-files", "--resolve-undo"]).unwrap_or_default();
    let paths: BTreeSet<&str> = records
        .lines()
        .filter_map(|l| l.split_once('\t').map(|(_, path)| path))
        .collect();
    paths.into_iter().map(str::to_string).collect()
}

/// Reruns `swl env` for the workspace at `root`, for checkouts whose
/// `flake.lock` moved; a failure is a warning.
fn rerun_env(report: &Report, root: &Path, config: &Config) {
    let result = (|| -> Result<()> {
        let ws = Workspace::scan(root)?;
        env::run_to(&ws, config, &crate::swl_exe()?, false, |line| {
            report.detail(format!("swl env: {line}"))
        })
    })();
    if let Err(e) = result {
        report.warn(format!(
            "swl env failed after the rebase: {e:#}; fix that and run swl env --workspace {}",
            root.display()
        ));
    }
}

/// A local branch of a source that `finalize` needs in a scratch worktree;
/// deleted on drop, which must come after the worktree's removal (declare
/// it before the [`Scratch`]): a branch checked out cannot be deleted.
struct TempBranch<'a> {
    source: &'a Path,
    name: String,
}

impl<'a> TempBranch<'a> {
    fn new(source: &'a Path) -> Self {
        Self {
            source,
            name: format!("swl-refresh-{}", std::process::id()),
        }
    }
}

impl Drop for TempBranch<'_> {
    fn drop(&mut self) {
        let _ = git(self.source, &["branch", "--quiet", "-D", &self.name]);
    }
}

/// Makes the dropped landing commit `dropped`, which landed `paths`, anew
/// on the scratch worktree's HEAD, on the temporary branch `tmp` (which
/// `finalize` needs), without hooks: the same entries landed, and the same
/// `swl.toml` left. The new head, or why not.
fn refinalize(
    l: &Lander,
    s: &Scratch,
    tmp: &TempBranch,
    which: &str,
    dropped: &str,
    paths: &BTreeSet<String>,
) -> Result<String, String> {
    let err = |e: anyhow::Error| format!("{e:#}");
    git(&s.dir, &["switch", "--quiet", "-C", &tmp.name]).map_err(err)?;
    let done = finalize::land_exactly(&s.dir, l.reader, paths).map_err(err)??;
    let source = tmp.source;
    let manifest = |rev: &str| git_ok(source, &["show", &format!("{rev}:{MANIFEST_FILE}")]);
    if manifest(&done.head) != manifest(dropped) {
        return Err(format!(
            "its {MANIFEST_FILE} would differ from the dropped commit's"
        ));
    }
    l.report
        .step(format!("{which}: finalized anew: {}", done.subject));
    Ok(done.head)
}

/// Rebases `part`'s branch onto its base's tip and pushes it with a lease,
/// when its head does not contain that tip: [`Step::Done`] when it does,
/// [`Step::Progress`] once pushed and the forge shows the new head.
pub(crate) fn refresh(l: &Lander, part: &Part) -> Result<Step> {
    let which = &part.which;
    // An AGit MR's topic stands for its branch; its pull ref is its head.
    let branch = part.info.branch();
    let agit = part.info.agit.is_some();
    let pull = pull_ref(part.info.number);
    let rc = l.config.repo(part.repo)?;
    let source = &rc.source;
    let base = rc.base();
    let base_branch = base.split_once('/').map_or(base, |(_, b)| b);
    let Some(remote) = base_remote(source, base)? else {
        return stop(
            Waits::Anyone,
            format!(
                "{which}: the base {base} names no remote of {}, so {branch} is not refreshed",
                source.display()
            ),
        );
    };
    let base_ref = format!("refs/remotes/{remote}/{base_branch}");
    let fetch = |refspec: &str| git(source, &["fetch", "--quiet", &remote, refspec]);
    fetch(&format!("+refs/heads/{base_branch}:{base_ref}"))?;
    let base_tip = rev(source, &base_ref)?;
    // Whether a rebase is needed is the MR head's to say, whatever branch
    // or repo it comes from.
    let head_sha = part.info.head_sha.as_str();
    if rev(source, head_sha).is_err() {
        let _ = fetch(&pull);
    }
    if rev(source, head_sha).is_err() {
        return stop(
            Waits::Nobody,
            format!(
                "{which}: its head {} cannot be fetched from {remote}{}",
                short(head_sha),
                l.rerun_tail(";")
            ),
        );
    }
    if is_ancestor(source, &base_tip, head_sha) {
        return Ok(Step::Done);
    }
    let into = part.info.base_ref.as_deref();
    if into != Some(base_branch) {
        return stop(
            Waits::Anyone,
            format!(
                "{which} merges into {}, not {base_branch}: swl rebases only MRs into the repo's \
                 base",
                into.unwrap_or("a branch the forge does not name")
            ),
        );
    }
    let own = slug(part.repo);
    let from = part.info.head_repo.as_deref();
    if !from.is_some_and(|r| r.eq_ignore_ascii_case(&own)) {
        return stop(
            Waits::Anyone,
            format!(
                "{which}'s head branch is in {}, not {own}: swl does not rebase an MR from another \
                 repo",
                from.unwrap_or("a repo the forge does not name")
            ),
        );
    }
    if let Some(why) = never_rewritten(branch, base_branch) {
        return stop(
            Waits::Anyone,
            format!(
                "{which}: its head branch {branch} is {why}; swl rewrites only the change's own \
                 MR branches"
            ),
        );
    }
    if !valid_branch(branch) {
        return stop(
            Waits::Anyone,
            format!("{which}: its head branch {branch:?} is not a branch name"),
        );
    }
    let (tracking, observed) = match agit {
        true => match agit_head(source, &remote, &pull) {
            Ok(observed) => (pull.clone(), observed),
            Err(e) => {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{which}: its head {pull} cannot be fetched from {remote} ({e:#}); check \
                         {which} on the forge"
                    ),
                );
            }
        },
        false => {
            let tracking = format!("{remote}/{branch}");
            let branch_ref = format!("refs/remotes/{tracking}");
            if let Err(e) = fetch(&format!("+refs/heads/{branch}:{branch_ref}")) {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{which}: its head branch {branch} cannot be fetched from {remote} \
                         ({e:#}); check {which} on the forge"
                    ),
                );
            }
            let observed = rev(source, &branch_ref)?;
            (tracking, observed)
        }
    };
    if observed != head_sha {
        return stop(
            Waits::Nobody,
            format!(
                "{which}: the forge has its head at {}, {tracking} is at {}{}",
                short(head_sha),
                short(&observed),
                l.rerun_tail(";")
            ),
        );
    }
    let behind = format!(
        "{which}: {branch} does not contain {base} at {}",
        short(&base_tip)
    );
    if let Place::Checkout { dir, .. } = part.place
        && let Some(why) = checkout_problem(dir, branch, &observed, &tracking)?
    {
        return stop(
            Waits::Anyone,
            format!(
                "{behind}, and its checkout {} is not rebased: {why}{}",
                dir.display(),
                match l.rerun_hint().as_str() {
                    "" => String::new(),
                    cmd => format!("; then rerun {cmd} (or swl refresh)"),
                }
            ),
        );
    }
    let landed = match part.consumer {
        true => finalize::own_landing(source, &observed)?,
        false => None,
    };
    let lock_moved = base_lock_moved(source, &observed, &base_tip)?;
    let landed = landed.filter(|_| lock_moved);
    let drop_landing = landed.is_some();
    let start = match drop_landing {
        true => rev(source, &format!("{observed}^"))?,
        false => observed.clone(),
    };
    let range = format!("{base_tip}..{start}");
    let merges = git(source, &["log", "--merges", "--format=%h %s", &range])?;
    if !merges.is_empty() {
        return stop(
            Waits::Anyone,
            format!(
                "{behind}, and it has merge commits, which a rebase would not keep (nor what they \
                 resolve): {}; rebase it by hand, push it{}",
                merges.lines().collect::<Vec<_>>().join(", "),
                l.rerun_tail(", then")
            ),
        );
    }
    let count = git(source, &["rev-list", "--count", &range])?;
    // Forgejo takes a push to an AGit MR's pull ref from its author or a
    // writer; it is leased as a branch is.
    let dest = match agit {
        true => pull.clone(),
        false => format!("refs/heads/{branch}"),
    };
    let lease = format!("--force-with-lease={dest}:{observed}");
    let what = format!(
        "rebase {branch} of {which} ({count} commit{}{}) onto {base} at {}{}, and push it with \
         --force-with-lease={dest}:{}",
        if count == "1" { "" } else { "s" },
        match drop_landing {
            true => format!(
                ", without swl's landing commit {}, as {base} moved flake.lock",
                short(&observed)
            ),
            false => String::new(),
        },
        short(&base_tip),
        match drop_landing {
            true => " and finalize it anew",
            false => "",
        },
        short(&observed)
    );
    // Why the push reruns CI: a moved lock is what the old head's green CI
    // did not test.
    let why = match lock_moved {
        true => {
            format!("{which}: {base} moved flake.lock since the merge base (a bump or a landing)")
        }
        false => {
            let n = git(
                source,
                &["rev-list", "--count", &format!("{observed}..{base_tip}")],
            )?;
            format!("{which}: {branch} is behind {base} by {n}")
        }
    };
    l.report.step(match l.dry_run() {
        true => format!("{why}: it would be rebased (CI reruns once pushed)"),
        false => format!("{why}: rebasing it (CI reruns once pushed)"),
    });
    if !l.act(&format!("refresh {which}"), &what)? {
        return Ok(Step::Planned(format!(
            "CI runs on the new head of {which}, then its merge is requested"
        )));
    }
    // Dropped after the scratch worktree.
    let tmp_branch = TempBranch::new(source);
    let scratch = Scratch::new(source, part.repo, &start)?;
    let by_rerere = match rebase(&scratch.dir, &base_tip)? {
        Rebased::Done(by_rerere) => by_rerere,
        Rebased::Conflict(conflict) => {
            let by_hand = match part.place {
                Place::Checkout { dir, .. } => format!(" in {}", dir.display()),
                Place::Scratch => String::new(),
            };
            return stop(
                Waits::Anyone,
                format!(
                    "{behind}, and rebasing it conflicts in {conflict}; nothing was changed: \
                     rebase it by hand{by_hand}, push it{}",
                    l.rerun_tail(", then")
                ),
            );
        }
    };
    let mut head = git(&scratch.dir, &["rev-parse", "HEAD"])?;
    if head == base_tip {
        return stop(
            Waits::Anyone,
            format!(
                "{which}: everything on {branch} is in {base} already; nothing was pushed: close \
                 {which}"
            ),
        );
    }
    if let Some(paths) = &landed {
        match refinalize(l, &scratch, &tmp_branch, which, &observed, paths) {
            Ok(h) => head = h,
            Err(why) => {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{behind}, and its landing commit, dropped to rebase it, cannot be made \
                         anew: {why}; nothing was pushed"
                    ),
                );
            }
        }
    }
    let refspec = format!("{head}:{dest}");
    let push = [
        "-c",
        "core.hooksPath=/dev/null",
        "push",
        "--quiet",
        &lease,
        &remote,
        &refspec,
    ];
    if let Err(e) = git(&scratch.dir, &push) {
        return match push_rejection(&format!("{e:#}")) {
            None => Err(e.context(format!("pushing {branch} of {which}"))),
            Some(Rejection::Moved) => stop(
                Waits::Nobody,
                format!(
                    "{which}: {tracking} moved since it was read at {}, so the lease refused the \
                     push; nothing was changed{}",
                    short(&observed),
                    l.rerun_tail(":")
                ),
            ),
            Some(Rejection::Refused(reason)) => stop(
                Waits::Owner,
                format!("{which}: the push of the rebased {branch} was refused: {reason}"),
            ),
        };
    }
    l.report.outcome(
        Tone::Good,
        format!(
            "{which}: pushed {branch} at {}, rebased onto {base}",
            short(&head)
        ),
    );
    for resolved in by_rerere {
        l.report.warn(format!(
            "{which}: rebasing it conflicted in {resolved}, which git rerere resolved with \
             recorded resolutions; review them"
        ));
    }
    if let Place::Checkout { dir, root } = part.place {
        let not_moved = move_checkout(dir, branch, &observed, &head)?;
        record_push(source, branch, &head)?;
        if let Some(why) = not_moved {
            return stop(
                Waits::Anyone,
                format!(
                    "{which}: pushed, but its checkout {} was not moved: {why}",
                    dir.display()
                ),
            );
        }
        if lock_changed(source, &observed, &head)? {
            rerun_env(&l.report, root, l.config);
        }
    } else {
        follow_local_branch(&l.report, source, which, branch, &observed, &head);
        record_push(source, branch, &head)?;
    }
    l.await_pull_at(source, &remote, which, part.info.number, &head)
}

/// The head of the pull ref `pull` on `remote`, read with `ls-remote` and
/// fetched into `source`.
fn agit_head(source: &Path, remote: &str, pull: &str) -> Result<String> {
    let listed = git(source, &["ls-remote", remote, pull])?;
    let head = listed
        .split_whitespace()
        .next()
        .with_context(|| format!("{remote} has no {pull}"))?
        .to_string();
    git(source, &["fetch", "--quiet", "--no-tags", remote, pull])?;
    rev(source, &head)
}

/// Without a checkout, moves the source's own local `branch` to the pushed
/// `head` by compare-and-swap when it is at the `observed` head and no
/// worktree has it checked out, so that a later push of it is a
/// fast-forward; else leaves it, and says so when it exists.
fn follow_local_branch(
    report: &Report,
    source: &Path,
    which: &str,
    branch: &str,
    observed: &str,
    head: &str,
) {
    let refname = format!("refs/heads/{branch}");
    let Some(local) = git_ok(source, &["rev-parse", "--verify", "--quiet", &refname]) else {
        return;
    };
    let worktrees = git_ok(source, &["worktree", "list", "--porcelain"]).unwrap_or_default();
    let checked_out = worktrees.lines().any(|l| l == format!("branch {refname}"));
    let moved = local == observed
        && !checked_out
        && git(
            source,
            &["update-ref", "-m", "swl refresh", &refname, head, observed],
        )
        .is_ok();
    if !moved {
        report.warn(format!(
            "{which}: the local {branch} of {} (at {}) was left as it is; it is not the pushed \
             head {}",
            source.display(),
            short(&local),
            short(head)
        ));
    }
}

/// Whether `flake.lock` differs between two revisions.
fn lock_changed(dir: &Path, a: &str, b: &str) -> Result<bool> {
    Ok(!git(dir, &["diff", "--name-only", a, b, "--", "flake.lock"])?.is_empty())
}

/// The depth of a row's deepest input path: nested ones are refreshed
/// first.
fn depth(row: &Row) -> usize {
    row.under
        .iter()
        .map(|(_, p)| p.matches('/').count())
        .max()
        .unwrap_or(0)
}

/// The open MRs of the workspace's rows, bottom-up: the shared ones (nested
/// first), then the consumers'; each with its row.
fn parts<'a>(ws: &'a Workspace, rows: &'a [Row]) -> Vec<(&'a Row, Part<'a>)> {
    let mut shared: Vec<(&Row, Part)> = Vec::new();
    let mut consumers = Vec::new();
    for row in rows {
        let open = |facts: &'a MrFacts| match facts {
            MrFacts::Read {
                number,
                read: MrRead::Open { info, .. },
            } => Some((*number, info)),
            _ => None,
        };
        let checkout = ws.checkouts.iter().find(|c| c.name == row.name);
        match &row.facts {
            RowFacts::Shared(f) => {
                if let (Some((n, info)), Some(c)) = (open(&f.mr), checkout) {
                    let part = Part {
                        which: MrRef::new(&f.repo, n).link(),
                        repo: &f.repo,
                        info,
                        place: Place::Checkout {
                            dir: &c.dir,
                            root: &ws.root,
                        },
                        consumer: false,
                    };
                    shared.push((row, part));
                }
            }
            RowFacts::Entry {
                repo,
                read: MrRead::Open { info, .. },
            } => {
                let part = Part {
                    which: MrRef::new(repo, info.number).link(),
                    repo,
                    info,
                    place: Place::Scratch,
                    consumer: false,
                };
                shared.push((row, part));
            }
            RowFacts::Consumer(f) => {
                if let (Some((n, info)), Some(c)) = (open(&f.mr), checkout) {
                    consumers.push((
                        row,
                        Part {
                            which: MrRef::new(&c.name, n).link(),
                            repo: &c.name,
                            info,
                            place: Place::Checkout {
                                dir: &c.dir,
                                root: &ws.root,
                            },
                            consumer: true,
                        },
                    ));
                }
            }
            _ => {}
        }
    }
    shared.sort_by_key(|(row, _)| std::cmp::Reverse(depth(row)));
    shared.into_iter().chain(consumers).collect()
}

/// Why `row` has no open MR to rebase: its MR and why nothing is done, or
/// why it has none. A consumer whose pushed branch is in its base has its
/// MR not looked up by `swl status` (git alone says it landed, and an older
/// MR can have the same head): it is looked up here by its branch.
fn not_refreshed(row: &Row, reader: &dyn PrReader) -> String {
    if let RowFacts::Consumer(f) = &row.facts {
        if let (Some(branch), MrFacts::None, true) = (&f.topic, &f.mr, f.remote_in_base) {
            return branch_in_base(f, branch, reader);
        }
        if let MrFacts::NotLookedUp(why) = &f.mr {
            return format!("{}: its MR was not looked up ({why})", f.name);
        }
    }
    if let (Some(mr), Some((_, read))) = (row.mr(), row.mr_read()) {
        let obsolete = match &row.facts {
            RowFacts::Consumer(f) if f.obsolete => format!(", its change is in {}", f.base),
            _ => String::new(),
        };
        let state = mr.mention_in(&status::mr_state(&mr, read));
        return format!("{state}{obsolete}: nothing to rebase");
    }
    let v = &row.verdict;
    match v.next.as_str() {
        "-" => format!("{}: no MR ({})", row.label(), v.stage),
        next => format!("{}: no MR ({}; next: {next})", row.label(), v.stage),
    }
}

/// [`not_refreshed`] for a consumer whose pushed `branch` is in its base:
/// the branch's open MR, else its MR in any state, and that the branch is
/// in the base.
fn branch_in_base(f: &ConsumerFacts, branch: &str, reader: &dyn PrReader) -> String {
    let base_branch = f.base.split_once('/').map_or(f.base.as_str(), |(_, b)| b);
    let in_base = format!("{branch} is in {} already: nothing to rebase", f.base);
    let found = match reader.open_pr_from(&f.name, base_branch, branch) {
        Ok(None) => reader.pr_of_branch(&f.name, base_branch, branch),
        open => open,
    };
    match found {
        Ok(Some(info)) => {
            let state = match &info.state {
                PrState::Open if info.draft => "open (draft)".to_string(),
                PrState::Open => "open".into(),
                PrState::Merged { merge_commit } => format!("merged as {}", short(merge_commit)),
                PrState::ClosedUnmerged => "closed without merging".into(),
            };
            let which = MrRef::new(&f.name, info.number).mention();
            format!("{which}: {state}; {in_base}")
        }
        Ok(None) => format!("{}: no MR of {branch} found; {in_base}", f.name),
        Err(e) => format!(
            "{}: the MR of {branch} cannot be looked up ({e:#}); {in_base}",
            f.name
        ),
    }
}

const CMD: &str = "swl refresh";

/// `swl refresh`: every open MR branch of the workspace's change, bottom-up,
/// rebased onto its base and pushed when it does not contain the base's
/// tip. Stops at the first that cannot be, and at common's MR of a running
/// experiment ([`experiment_refusal`]).
pub fn run(
    root: &Path,
    config: &Config,
    reader: &dyn PrReader,
    opts: &Options,
) -> Result<ExitCode> {
    let lander = Lander::new(CMD, config, reader, &DryRunWriter, opts);
    let report = &lander.report;
    let ws = Workspace::scan(root)?;
    let rows = status::collect(&ws, config, reader, &Fetcher::new(true))?;
    let parts = parts(&ws, &rows);
    if parts.is_empty() {
        report.say(
            Tone::Plain,
            format!("nothing to refresh in {}", workspace_link::path(&ws.root)),
        );
        for row in &rows {
            report.say(Tone::Plain, not_refreshed(row, reader));
        }
        return Ok(ExitCode::SUCCESS);
    }
    let mut pushed: Vec<String> = Vec::new();
    for (row, part) in &parts {
        let mr = MrRef::new(part.repo, part.info.number);
        let _span = tracing::debug_span!("refresh", which = %part.which).entered();
        report.section_mr(&mr, &[]);
        // The consumers' locks pin a running experiment's revs: a rebase
        // would drop them.
        let refused = experiment_refusal(
            &part.which,
            row,
            &naming_entries(row, Some(&ws)),
            "swl refresh does not rebase it, the consumers' locks pin its revs",
        );
        match refused.map_or_else(|| refresh(&lander, part), Ok)? {
            Step::Done => {
                let base = config.base_for(part.repo);
                let source = &config.repo(part.repo)?.source;
                let state = match is_ancestor(source, &part.info.head_sha, base) {
                    true => "is in",
                    false => "contains",
                };
                report.end(
                    Tone::Plain,
                    format!(
                        "{}: {} {state} {base} already: nothing to rebase",
                        part.which,
                        part.info.branch()
                    ),
                )
            }
            Step::Progress => pushed.push(mr.mention()),
            Step::Planned(_) => {}
            Step::Stop(waits, msg) => {
                say_waits(report, waits, &msg);
                return Ok(match opts.dry_run {
                    true => ExitCode::SUCCESS,
                    false => ExitCode::from(waits_code(waits)),
                });
            }
        }
    }
    if opts.dry_run {
        report.say(Tone::Plain, "dry run, nothing was written");
    } else if !pushed.is_empty() {
        report.say(
            Tone::Good,
            format!(
                "rebased and pushed {}: CI runs on the new heads (swl status shows CI pending), \
                 then swl land goes on",
                pushed.join(", ")
            ),
        );
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branches_never_rewritten() {
        for b in [
            "master",
            "main",
            "trunk",
            "swan-lake-current",
            "swan-lake-current/nixos-26.05",
            "swl-bump-common",
        ] {
            assert!(never_rewritten(b, "trunk").is_some(), "{b}");
        }
        for b in ["sl-0067-autorebase", "feature/x", "swan-lake-currentish"] {
            assert_eq!(never_rewritten(b, "master"), None, "{b}");
        }
    }
}
