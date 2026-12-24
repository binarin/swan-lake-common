//! Keeping a running experiment level with common ([`Bumper::level`]):
//! common's promoted master merged into the experiment's branch (or the
//! branch fast-forwarded to it, when master has it), never rebased (the
//! consumers' locks pin its revs), the branch's own inputs
//! moved forward to their `swan-lake-next…` fork branches, and the branch
//! pushed fast-forward. `swl bump` levels each running experiment after
//! promoting common; `swl experiment promote` levels its experiment before
//! landing it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use super::{
    Bumper, COMMON_REPO, COMMON_SUBJECT, Judged, Scratch, base_branch, check_flake, commit_lock,
    is_ancestor, judge, locked_rev, relock, rev_parse,
};
use crate::{
    ancestry::Source,
    check,
    experiment::ExperimentInput,
    fork,
    git::{GIT, git, is_rev, short},
    land::{Rejection, Step, push_rejection, stop},
    lock_change, logging,
    status::Waits,
    style::Tone,
    ws_add::base_remote,
};

/// How a running experiment stands after [`Bumper::level`], for the
/// consumers' inputs of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Level {
    /// Level with the promoted rev, and in the declared sources: the head
    /// of its branch, which the consumers' inputs of it move to.
    Ready(String),
    /// A dry run would level it first: its new head is not known.
    Planned,
    /// It stopped or failed: the consumers' inputs of it stay.
    Stopped,
}

/// One of an experiment's fork branches: `swan-lake-next`,
/// `swan-lake-next/<X>`.
pub(super) fn is_next_ref(r: &str) -> bool {
    r.strip_prefix(fork::NEXT)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// `common-next of swan-lake, common-next-x of zw`.
fn names(inputs: &[ExperimentInput]) -> String {
    inputs
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// What merging master into an experiment's branch does to the branch's
/// root inputs, three ways, by their declarations (each lock node's
/// `original`) and locked revs at the merge base, on master and on the
/// branch. An input declared alike on both sides takes master's locked
/// source and rev when the branch left it since the merge base, keeps the
/// branch's when master left it, and when both moved it takes master's
/// only if that descends from the branch's. One declared otherwise by one
/// side alone takes that side's (the branch's own, such as a
/// `swan-lake-next…` fork branch, stays). Those master added are added at
/// its rev; those master removed (and the branch left) go.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct LockMerge {
    /// `(name, master's locked source, its rev)`.
    pub(crate) moves: Vec<(String, Value, String)>,
    pub(crate) dropped: Vec<String>,
}

/// The root inputs of `lock`: a direct one's node, a `follows` one as
/// `{"follows": <path>}`.
fn roots(lock: Option<&Value>) -> Result<BTreeMap<String, Value>> {
    let Some(lock) = lock else {
        return Ok(BTreeMap::new());
    };
    Ok(lock_change::root_inputs(lock)?
        .into_iter()
        .map(|(name, edge)| {
            let node = match edge.as_str() {
                Some(key) => lock["nodes"][key].clone(),
                None => serde_json::json!({ "follows": edge }),
            };
            (name, node)
        })
        .collect())
}

/// What a root input declares: its `original`, or what it follows.
fn declared(node: &Value) -> &Value {
    node.get("follows")
        .or_else(|| node.get("original"))
        .unwrap_or(&Value::Null)
}

/// Whether the rev `new` of a locked source (`locked`) descends from `old`,
/// or why that is not known.
pub(super) type Descends<'a> = dyn Fn(&Value, &str, &str) -> Result<bool, String> + 'a;

/// The locked rev of a root input's node, `""` without one.
fn node_rev(node: &Value) -> &str {
    node.pointer("/locked/rev")
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// [`LockMerge`] of master's lock `theirs` into the branch's `ours`, from
/// their merge base's `base` (`None` without a lock there), asking
/// `descends` when both moved an input; why not, when a root input changed
/// on both sides in ways that do not merge.
pub(super) fn merge_locks(
    base: Option<&Value>,
    ours: &Value,
    theirs: &Value,
    descends: &Descends,
) -> Result<Result<LockMerge, String>> {
    let (b, o, m) = (roots(base)?, roots(Some(ours))?, roots(Some(theirs))?);
    let mut out = LockMerge::default();
    let all: BTreeSet<&String> = o.keys().chain(m.keys()).collect();
    for name in all {
        let master = match (o.get(name), m.get(name), b.get(name)) {
            (Some(on), Some(mn), bn) => {
                let take = if declared(on) == declared(mn) {
                    let locked = |n: &Value| n.get("locked").cloned();
                    match bn.filter(|bn| declared(bn) == declared(on)) {
                        _ if locked(on) == locked(mn) => false,
                        Some(bn) if locked(bn) == locked(on) => true,
                        Some(bn) if locked(bn) == locked(mn) => false,
                        _ => {
                            let (old, new) = (node_rev(on), node_rev(mn));
                            let (o, n) = (short(old), short(new));
                            match descends(&mn["locked"], old, new) {
                                Ok(true) => true,
                                Ok(false) => {
                                    return Ok(Err(format!(
                                        "{name}: both moved it, the branch to {o}, master to \
                                         {n}, which does not descend from {o}"
                                    )));
                                }
                                Err(e) => {
                                    return Ok(Err(format!(
                                        "{name}: both moved it, the branch to {o}, master to \
                                         {n}; cannot tell whether {n} descends from {o}: {e}"
                                    )));
                                }
                            }
                        }
                    }
                } else {
                    match bn.map(declared) {
                        Some(bd) if bd == declared(mn) => false,
                        Some(bd) if bd == declared(on) => true,
                        _ => {
                            return Ok(Err(format!(
                                "{name}: master and the branch both changed its declaration"
                            )));
                        }
                    }
                };
                let same = on.get("locked") == mn.get("locked") && declared(on) == declared(mn);
                (take && !same).then_some(mn)
            }
            (None, Some(mn), None) => Some(mn),
            (None, Some(_), Some(_)) | (Some(_), None, None) => None,
            (Some(on), None, Some(bn)) => {
                if on != bn {
                    return Ok(Err(format!(
                        "{name}: master removed it, and the branch changed it"
                    )));
                }
                out.dropped.push(name.clone());
                None
            }
            (None, None, _) => unreachable!("a name of one of the locks"),
        };
        let Some(mn) = master else { continue };
        if mn.get("follows").is_some() {
            return Ok(Err(format!(
                "{name}: master has it follow another input, which a relock does not move"
            )));
        }
        let rev = mn
            .pointer("/locked/rev")
            .and_then(Value::as_str)
            .filter(|r| is_rev(r))
            .ok_or_else(|| anyhow!("{name}: master's lock has no full locked rev"))?;
        out.moves
            .push((name.clone(), mn["locked"].clone(), rev.to_string()));
    }
    Ok(Ok(out))
}

/// The files that merging `theirs` into `ours` conflicts in, as `git
/// merge-tree` tells it in the repository at `dir`, without a worktree;
/// none for a clean merge. `tools/swl/version.nix` merges with swl's
/// driver, by the `.gitattributes` of `theirs`, as in
/// [`Bumper::merge_master`].
fn merge_conflicts(dir: &Path, ours: &str, theirs: &str) -> Result<Vec<String>> {
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        ours,
        theirs,
    ];
    let driver = crate::merge_driver::git_args_with_attr_source(theirs)?;
    let out = logging::output(
        crate::git::command()
            .arg("-C")
            .arg(dir)
            .args(driver)
            .args(args),
    )
    .with_context(|| format!("running {GIT}"))?;
    match out.status.code() {
        Some(0) => Ok(Vec::new()),
        Some(1) => Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .skip(1)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()),
        _ => bail!(
            "git -C {} {} failed: {}",
            dir.display(),
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

/// How an experiment branch comes level with a rev of common's master
/// ([`levelling`]).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Levelling {
    /// The branch has it already.
    Level,
    /// It has the branch: the branch moves to it.
    FastForward,
    /// It is merged into the branch, whose `flake.lock` is merged so.
    Merge(LockMerge),
}

/// Why an experiment branch does not come level by a merge alone.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NotLevel {
    /// The merge conflicts in these files, `flake.lock` aside.
    Conflicts(Vec<String>),
    /// The two `flake.lock`s do not merge three ways: why.
    Locks(String),
    /// The merged lock does not relock with nix: the error.
    Relock(String),
}

/// How the experiment branch at `head` (its lock `ours`) comes level with
/// `target`, in common's source `src`: by nothing, a fast-forward, or a
/// merge whose lock is [`merge_locks`]'s, asking `history` when both sides
/// moved an input; or why a merge does not do. Never a rebase: the
/// consumers' locks pin the branch's revs.
pub(crate) fn levelling(
    src: &Path,
    head: &str,
    ours: &Value,
    target: &str,
    history: &dyn crate::ancestry::History,
) -> Result<Result<Levelling, NotLevel>> {
    if is_ancestor(src, target, head) {
        return Ok(Ok(Levelling::Level));
    }
    if is_ancestor(src, head, target) {
        return Ok(Ok(Levelling::FastForward));
    }
    let other: Vec<String> = merge_conflicts(src, head, target)?
        .into_iter()
        .filter(|f| f != "flake.lock")
        .collect();
    if !other.is_empty() {
        return Ok(Err(NotLevel::Conflicts(other)));
    }
    let mb = git(src, &["merge-base", head, target])?;
    let base_lock = check::lock_at(src, &mb)?;
    let theirs = check::lock_at(src, target)?
        .ok_or_else(|| anyhow!("{COMMON_REPO} has no flake.lock at {}", short(target)))?;
    let descends =
        |locked: &Value, old: &str, new: &str| history.contains(&Source::of(locked)?, old, new);
    Ok(merge_locks(base_lock.as_ref(), ours, &theirs, &descends)?
        .map(Levelling::Merge)
        .map_err(NotLevel::Locks))
}

/// Merges `target` into the scratch worktree `dir`, checked out at an
/// experiment branch's head (its lock `ours`): a merge commit with the
/// paragraphs `message`, whose `flake.lock` is the branch's relocked with
/// `merge`'s moves, nothing else in it changed, checked with `nix flake
/// check --no-build` when `check`; its sha, or why it does not merge so.
pub(crate) fn merge_level(
    nix: &crate::nix::Nix,
    dir: &Path,
    ours: &Value,
    target: &str,
    merge: &LockMerge,
    check: bool,
    message: &[&str],
) -> Result<Result<String, NotLevel>> {
    // `tools/swl/version.nix` merges with swl's driver, by the
    // `.gitattributes` of `target`, as in [`merge_conflicts`].
    let mut args = crate::merge_driver::git_args_with_attr_source(target)?;
    args.extend(
        [
            "-c",
            "core.hooksPath=/dev/null",
            "merge",
            "--quiet",
            "--no-ff",
            "--no-commit",
            target,
        ]
        .map(String::from),
    );
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let merged = git(dir, &args);
    let conflicted = git(dir, &["diff", "--name-only", "--diff-filter=U"])?;
    let other: Vec<String> = conflicted
        .lines()
        .filter(|f| *f != "flake.lock")
        .map(str::to_string)
        .collect();
    if !other.is_empty() {
        return Ok(Err(NotLevel::Conflicts(other)));
    }
    if let Err(e) = merged
        && conflicted.is_empty()
    {
        return Err(e.context(format!("merging {}", short(target))));
    }
    // nix reads the worktree's flake: the branch's lock, not git's merge
    // of it, until the relock replaces it.
    let path = dir.join("flake.lock");
    fs::write(&path, serde_json::to_vec_pretty(ours)?).context("writing flake.lock")?;
    let mut old = ours.clone();
    let root = ours["root"].as_str().unwrap_or("root").to_string();
    if let Some(inputs) = old["nodes"][&root]["inputs"].as_object_mut() {
        for name in &merge.dropped {
            inputs.remove(name);
        }
    }
    let bytes = match relock(nix, dir, &old, &merge.moves) {
        Ok(bytes) => bytes,
        Err(e) => return Ok(Err(NotLevel::Relock(format!("{e:#}")))),
    };
    fs::write(&path, &bytes).context("writing flake.lock")?;
    git(dir, &["add", "flake.lock"])?;
    if check {
        check_flake(nix, dir)?;
    }
    let mut args = vec![
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--quiet",
        "--no-verify",
    ];
    for m in message {
        args.extend(["-m", m]);
    }
    git(dir, &args)?;
    Ok(Ok(git(dir, &["rev-parse", "HEAD"])?))
}

/// The lines of a levelling merge's message that say what `merge` did to
/// the branch's lock `ours`: each input taken from `master` (named so),
/// each dropped as there.
pub(crate) fn merge_lines(ours: &Value, merge: &LockMerge, master: &str) -> Vec<String> {
    merge
        .moves
        .iter()
        .map(|(name, _, rev)| {
            let old = locked_rev(ours, name).unwrap_or_default();
            match old.is_empty() {
                true => format!("{name}: {} ({master}'s)", short(rev)),
                false => format!("{name}: {} -> {} ({master}'s)", short(&old), short(rev)),
            }
        })
        .chain(
            merge
                .dropped
                .iter()
                .map(|name| format!("{name}: removed (as on {master})")),
        )
        .collect()
}

/// The plan of [`Bumper::level`] for an experiment branch at `head`.
struct Plan {
    /// Master's rev to merge, and what that does to the lock; `None` when
    /// the branch has it, or master has the branch.
    merge: Option<LockMerge>,
    /// Master has the branch: the branch moves to master's rev.
    fast_forward: bool,
    /// The branch's `swan-lake-next…` inputs that move forward.
    advance: Vec<(String, Value, String)>,
}

impl Bumper<'_> {
    /// Levels the running experiment whose branch of common is `branch`,
    /// which the consumers' `inputs` lock, with common's promoted master at
    /// `target`: (1) merged when the branch lacks it, a merge commit whose
    /// `flake.lock` is relocked with master's inputs at master's revs and
    /// the branch's own at the branch's ([`LockMerge`]); a conflict in any
    /// other file stops it; fast-forwarded to it when master has the
    /// branch; (2) each root input declared at a
    /// `swan-lake-next…` fork branch moved forward to that branch's head,
    /// committed as common's bump is; one that cannot move forward stops
    /// it (with `move_next` only: `swl experiment promote` lands the revs
    /// the consumers tried, not the fork branches' newer heads); (3) pushed
    /// fast-forward, and waited for in the declared sources `mirrors`. In a
    /// scratch worktree of common's source, never a checkout. Its head once
    /// level, or the step it stopped at.
    pub(crate) fn level(
        &self,
        branch: &str,
        inputs: &[ExperimentInput],
        target: &str,
        mirrors: &BTreeSet<String>,
        move_next: bool,
    ) -> Result<Result<String, Step>> {
        let by = self.lander.cmd;
        let rc = self.config.repo(COMMON_REPO)?;
        let src = &rc.source;
        let base = rc.base();
        let Some(remote) = base_remote(src, base)? else {
            bail!(
                "{COMMON_REPO}: its base {base} names no remote of {}",
                src.display()
            );
        };
        let master = base_branch(base);
        let which = format!("{COMMON_REPO} {branch}");
        self.report()
            .section_also(format!("experiment {branch}"), &[branch, &which]);
        self.fetcher.fetch(src, &remote)?;
        let Some(head) = rev_parse(src, &format!("refs/remotes/{remote}/{branch}")) else {
            return Ok(Err(stop(
                Waits::Anyone,
                format!(
                    "{branch}: not on {remote}, but {} lock it: push it back{}",
                    names(inputs),
                    self.lander.rerun_tail(", then")
                ),
            )?));
        };
        for i in inputs {
            let Some(rev) = &i.rev else { continue };
            if !is_ancestor(src, rev, &head) {
                return Ok(Err(stop(
                    Waits::Anyone,
                    format!(
                        "{branch} at {} does not contain {}, which {i} locks: {by} levels \
                         an experiment by merging only; push the branch so that it contains \
                         {}{}",
                        short(&head),
                        short(rev),
                        short(rev),
                        self.lander.rerun_tail(", then")
                    ),
                )?));
            }
        }
        let ours = check::lock_at(src, &head)?
            .ok_or_else(|| anyhow!("{branch} has no flake.lock at {}", short(&head)))?;
        let plan = match self.plan_level(src, branch, &head, &ours, target, master, move_next)? {
            Ok(plan) => plan,
            Err(step) => return Ok(Err(step)),
        };
        let mut new_head = match plan.fast_forward {
            true => target.to_string(),
            false => head.clone(),
        };
        if plan.merge.is_some() || plan.fast_forward || !plan.advance.is_empty() {
            let advanced: Vec<&str> = plan.advance.iter().map(|(n, _, _)| n.as_str()).collect();
            let subject = format!("{COMMON_SUBJECT}{}", advanced.join(", "));
            let mut what = Vec::new();
            if plan.fast_forward {
                what.push(format!(
                    "fast-forward {branch} from {} to {master} ({})",
                    short(&head),
                    short(target)
                ));
            }
            if plan.merge.is_some() {
                what.push(format!(
                    "merge {master} ({}) into {branch} at {}, its flake.lock relocked",
                    short(target),
                    short(&head)
                ));
            }
            if !plan.advance.is_empty() {
                what.push(format!(
                    "relock {} on it and commit {subject:?}",
                    advanced.join(", ")
                ));
            }
            let what = format!(
                "{}, and push it to {remote}'s {branch} (fast-forward)",
                what.join(", ")
            );
            if !self
                .lander
                .act(&format!("level {branch} on {head}"), &what)?
            {
                return Ok(Err(Step::Planned(format!(
                    "the bump MRs move {} to its new head",
                    names(inputs)
                ))));
            }
            let scratch = Scratch::new(src, COMMON_REPO, &new_head)?;
            if let Some(merge) = &plan.merge {
                match self.merge_master(&scratch.dir, branch, &head, &ours, target, merge)? {
                    Ok(merged) => new_head = merged,
                    Err(step) => return Ok(Err(step)),
                }
            }
            if !plan.advance.is_empty() {
                let text =
                    fs::read(scratch.dir.join("flake.lock")).context("reading flake.lock")?;
                let lock: Value = serde_json::from_slice(&text).context("parsing flake.lock")?;
                let nix = self.nix()?;
                let bytes = relock(nix, &scratch.dir, &lock, &plan.advance)?;
                let body: String = plan
                    .advance
                    .iter()
                    .map(|(name, _, rev)| {
                        let old = locked_rev(&lock, name).unwrap_or_default();
                        format!("{name}: {} -> {}\n", short(&old), short(rev))
                    })
                    .collect();
                new_head = commit_lock(
                    nix,
                    &scratch.dir,
                    &bytes,
                    self.opts.check,
                    &subject,
                    body.trim_end(),
                )?;
            }
            let refspec = format!("HEAD:refs/heads/{branch}");
            if let Err(e) = git(&scratch.dir, &["push", "--quiet", &remote, &refspec]) {
                return match push_rejection(&format!("{e:#}")) {
                    None => Err(e.context(format!("pushing {branch}"))),
                    Some(Rejection::Moved) => Ok(Err(stop(
                        Waits::Nobody,
                        format!(
                            "{branch}: {remote}'s {branch} moved since it was fetched{}",
                            self.lander.rerun_tail(";")
                        ),
                    )?)),
                    Some(Rejection::Refused(reason)) => Ok(Err(stop(
                        Waits::Owner,
                        format!(
                            "push {branch}, levelled{} git -C {} push {remote} \
                             {new_head}:refs/heads/{branch} (the push was refused: {reason})",
                            match self.opts.land.follow {
                                true => " as the owner:".to_string(),
                                false =>
                                    format!(": rerun {} as the owner, or", self.lander.rerun()),
                            },
                            src.display()
                        ),
                    )?)),
                };
            }
            self.report().outcome(
                Tone::Good,
                format!("{branch}: pushed {} to {branch}", short(&new_head)),
            );
        }
        for url in mirrors {
            match self.lander.mirror(&which, url, branch, &new_head)? {
                Step::Done => {}
                step => return Ok(Err(step)),
            }
        }
        self.report().end(
            Tone::Good,
            format!(
                "{branch}: level with {master} at {}, at {}",
                short(target),
                short(&new_head)
            ),
        );
        Ok(Ok(new_head))
    }

    /// What [`Bumper::level`] does to the branch at `head` (its lock
    /// `ours`): the merge of `target` it needs, and the moves of its
    /// `swan-lake-next…` inputs, as judged against what the merge leaves;
    /// or the stop for a merge that is not flake.lock's alone, or an input
    /// that cannot move forward. Without `move_next`, no input moves.
    #[allow(clippy::too_many_arguments)]
    fn plan_level(
        &self,
        src: &Path,
        branch: &str,
        head: &str,
        ours: &Value,
        target: &str,
        master: &str,
        move_next: bool,
    ) -> Result<Result<Plan, Step>> {
        let by = self.lander.cmd;
        let (t, h) = (short(target), short(head));
        let mut merge = None;
        let mut theirs = None;
        let mut fast_forward = false;
        let mut nodes: BTreeMap<String, Value> = roots(Some(ours))?;
        match levelling(src, head, ours, target, self.history)? {
            Ok(Levelling::Level) => {}
            Ok(Levelling::FastForward) => {
                self.report().step(format!(
                    "{branch}: {master} ({t}) has it at {h}: fast-forward it"
                ));
                let m = check::lock_at(src, target)?
                    .ok_or_else(|| anyhow!("{COMMON_REPO} has no flake.lock at {t}"))?;
                nodes = roots(Some(&m))?;
                fast_forward = true;
            }
            Ok(Levelling::Merge(planned)) => {
                let taken: Vec<&str> = planned.moves.iter().map(|(n, _, _)| n.as_str()).collect();
                let mut said = format!("{branch}: {master} ({t}) is not in it at {h}: merge it");
                if !taken.is_empty() {
                    said.push_str(&format!(", with {master}'s {}", taken.join(", ")));
                }
                if !planned.dropped.is_empty() {
                    said.push_str(&format!(", without {}", planned.dropped.join(", ")));
                }
                self.report().step(said);
                merge = Some(planned);
                theirs = check::lock_at(src, target)?;
            }
            Err(NotLevel::Conflicts(other)) => {
                return Ok(Err(stop(
                    Waits::Anyone,
                    format!(
                        "{branch}: merging {master} ({t}) into it at {h} conflicts in {}; {by} \
                         resolves a conflict in flake.lock alone: merge {t} into {branch} \
                         by hand, push it{}",
                        other.join(", "),
                        self.lander.rerun_tail(", then")
                    ),
                )?));
            }
            Err(NotLevel::Locks(why) | NotLevel::Relock(why)) => {
                return Ok(Err(stop(
                    Waits::Anyone,
                    format!(
                        "{branch}: the flake.lock of {master} ({t}) and of the branch ({h}) \
                         do not merge: {why}; merge {t} into {branch} by hand, push it{}",
                        self.lander.rerun_tail(", then")
                    ),
                )?));
            }
        }
        let moved_by_merge = |name: &str| {
            merge
                .as_ref()
                .is_some_and(|m: &LockMerge| m.moves.iter().any(|(n, _, _)| n == name))
        };
        if let (Some(m), Some(theirs)) = (&merge, &theirs) {
            let theirs = roots(Some(theirs))?;
            for name in &m.dropped {
                nodes.remove(name);
            }
            for (name, _, _) in &m.moves {
                nodes.insert(name.clone(), theirs[name].clone());
            }
        }
        let mut advance = Vec::new();
        let mut current = Vec::new();
        let mut blocked = Vec::new();
        // Without `move_next` no input is judged: they all stay.
        let none = BTreeMap::new();
        let judged_nodes = if move_next { &nodes } else { &none };
        for (name, node) in judged_nodes {
            let original = node.get("original").cloned().unwrap_or(Value::Null);
            let Some(r) = original.get("ref").and_then(Value::as_str) else {
                continue;
            };
            if !is_next_ref(r) {
                continue;
            }
            let locked = node.get("locked").cloned().unwrap_or(Value::Null);
            let old = locked
                .get("rev")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let judged = judge(&locked, &original, &old, Some(r), self.history);
            tracing::debug!(%branch, %name, %old, merged = moved_by_merge(name), ?judged, "an experiment's next input");
            match judged {
                Judged::Current => current.push(name.as_str()),
                Judged::Forward(new) => {
                    self.report().step(format!(
                        "{branch}: {name} {} -> {} ({r})",
                        short(&old),
                        short(&new)
                    ));
                    advance.push((name.clone(), locked, new));
                }
                Judged::NotForward(new) => blocked.push(format!(
                    "{name} {} -> {} ({r}) is not a forward move, the new rev does not descend \
                     from the locked one",
                    short(&old),
                    short(&new)
                )),
                Judged::Unknown(why) => blocked.push(format!("{name}: {why}")),
            }
        }
        if !current.is_empty() {
            self.report()
                .list(&format!("{branch}: up to date"), &current);
        }
        if !blocked.is_empty() {
            return Ok(Err(stop(
                Waits::Anyone,
                format!(
                    "{branch}: not levelled: {}; swl bump moves an experiment's swan-lake-next \
                     inputs forward only: set the fork branch (swl fork set){}",
                    blocked.join("; "),
                    self.lander.rerun_tail(", then")
                ),
            )?));
        }
        Ok(Ok(Plan {
            merge,
            fast_forward,
            advance,
        }))
    }

    /// Merges `target` into the scratch worktree `dir` at the branch's
    /// `head` (its lock `ours`): a merge commit whose `flake.lock` is the
    /// branch's relocked with `merge`'s moves, nothing else in it changed;
    /// its sha, or the stop for a merge that does not go so.
    fn merge_master(
        &self,
        dir: &Path,
        branch: &str,
        head: &str,
        ours: &Value,
        target: &str,
        merge: &LockMerge,
    ) -> Result<Result<String, Step>> {
        let nix = self.nix()?;
        let master = base_branch(self.config.base_for(COMMON_REPO));
        let t = short(target);
        let by_hand = format!(
            "merge {t} into {branch} by hand, push it{}",
            self.lander.rerun_tail(", then")
        );
        let subject = format!("Merge {master} ({t}) into {branch}");
        let mut body = format!(
            "Keeps {branch} level with {COMMON_REPO}'s promoted {master}. A merge, not a rebase: \
             the consumers' locks pin revs of {branch}, which must stay on it."
        );
        let lines = merge_lines(ours, merge, master);
        if !lines.is_empty() {
            body.push_str("\n\n");
            body.push_str(&lines.join("\n"));
        }
        let message = [subject.as_str(), body.as_str()];
        let sha = match merge_level(nix, dir, ours, target, merge, self.opts.check, &message)? {
            Ok(sha) => sha,
            Err(NotLevel::Conflicts(other)) => {
                return Ok(Err(stop(
                    Waits::Anyone,
                    format!(
                        "{branch}: merging {t} into it at {} conflicts in {}: {by_hand}",
                        short(head),
                        other.join(", ")
                    ),
                )?));
            }
            Err(NotLevel::Locks(e) | NotLevel::Relock(e)) => {
                return Ok(Err(stop(
                    Waits::Anyone,
                    format!(
                        "{branch}: the merge of {t} into it at {} does not relock with {master}'s \
                         inputs and the branch's own: {e}; {by_hand}",
                        short(head)
                    ),
                )?));
            }
        };
        self.report()
            .step(format!("{branch}: merged {t}: {}", short(&sha)));
        Ok(Ok(sha))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(original: Value, rev: char) -> Value {
        json!({ "original": original, "locked": { "type": "git", "url": "https://x", "rev": rev.to_string().repeat(40) } })
    }

    fn lock(inputs: &[(&str, Value)]) -> Value {
        let mut nodes = serde_json::Map::new();
        let mut root = serde_json::Map::new();
        for (name, n) in inputs {
            nodes.insert(name.to_string(), n.clone());
            root.insert(name.to_string(), (*name).into());
        }
        nodes.insert("root".into(), json!({ "inputs": root }));
        json!({ "root": "root", "version": 7, "nodes": nodes })
    }

    fn at(r: &str) -> Value {
        json!({ "type": "git", "url": "https://x", "ref": r })
    }

    /// Ancestry asked of no source: an error when asked.
    fn never(_: &Value, old: &str, new: &str) -> Result<bool, String> {
        Err(format!("asked whether {new} descends from {old}"))
    }

    /// The moves of a merge, `(name, first character of the rev)`.
    fn moved(m: &LockMerge) -> Vec<(&str, &str)> {
        m.moves
            .iter()
            .map(|(n, _, r)| (n.as_str(), &r[..1]))
            .collect()
    }

    #[test]
    fn next_refs_are_swan_lake_next_and_below() {
        assert!(is_next_ref("swan-lake-next"));
        assert!(is_next_ref("swan-lake-next/nixos-26.11"));
        assert!(!is_next_ref("swan-lake-nextish"));
        assert!(!is_next_ref("swan-lake-current/nixos-26.05"));
    }

    #[test]
    fn master_inputs_move_and_the_branch_keeps_its_own() {
        let base = lock(&[
            ("nixpkgs", node(at("current/26.05"), '1')),
            ("disko", node(at("current"), '1')),
            ("gone", node(at("current"), '1')),
        ]);
        // The branch retargets nixpkgs to its next branch and adds its own.
        let ours = lock(&[
            ("nixpkgs", node(at("swan-lake-next/26.11"), '5')),
            ("disko", node(at("current"), '1')),
            ("gone", node(at("current"), '1')),
            ("mine", node(at("swan-lake-next"), '5')),
        ]);
        // Master bumps nixpkgs and disko, adds one and removes one.
        let theirs = lock(&[
            ("nixpkgs", node(at("current/26.05"), '2')),
            ("disko", node(at("current"), '2')),
            ("new", node(at("current"), '2')),
        ]);
        let m = merge_locks(Some(&base), &ours, &theirs, &never)
            .unwrap()
            .unwrap();
        assert_eq!(moved(&m), [("disko", "2"), ("new", "2")]);
        assert_eq!(m.dropped, ["gone"]);
    }

    /// An input declared alike on both sides, three ways by its locked rev.
    #[test]
    fn an_input_declared_alike_merges_three_ways_by_its_rev() {
        let one = |r: char| lock(&[("disko", node(at("current"), r))]);
        let base = one('1');
        // The branch left it: master's.
        let m = merge_locks(Some(&base), &one('1'), &one('2'), &never)
            .unwrap()
            .unwrap();
        assert_eq!(moved(&m), [("disko", "2")]);
        // Master left it: the branch's, not back to master's older rev.
        let m = merge_locks(Some(&base), &one('3'), &one('1'), &never)
            .unwrap()
            .unwrap();
        assert!(m.moves.is_empty(), "{m:?}");
        // Both moved it to the same rev: nothing to move.
        let m = merge_locks(Some(&base), &one('2'), &one('2'), &never)
            .unwrap()
            .unwrap();
        assert!(m.moves.is_empty(), "{m:?}");
        // Both moved it: master's when it descends from the branch's.
        let asked = std::cell::RefCell::new(Vec::new());
        let descends = |_: &Value, old: &str, new: &str| {
            asked
                .borrow_mut()
                .push(format!("{}..{}", &old[..1], &new[..1]));
            Ok(new.starts_with('4'))
        };
        let m = merge_locks(Some(&base), &one('3'), &one('4'), &descends)
            .unwrap()
            .unwrap();
        assert_eq!(moved(&m), [("disko", "4")]);
        // Else (the branch ahead, or diverged) it does not merge.
        let why = merge_locks(Some(&base), &one('3'), &one('2'), &descends)
            .unwrap()
            .unwrap_err();
        assert!(
            why.contains("both moved it, the branch to 333333333333, master to 222222222222, which does not descend from 333333333333"),
            "{why}"
        );
        assert_eq!(*asked.borrow(), ["3..4", "3..2"]);
        // Unknown ancestry does not merge either.
        let why = merge_locks(Some(&base), &one('3'), &one('2'), &never)
            .unwrap()
            .unwrap_err();
        assert!(why.contains("cannot tell whether"), "{why}");
        // Added on both sides at different revs: as both moved.
        let m = merge_locks(Some(&lock(&[])), &one('3'), &one('4'), &descends)
            .unwrap()
            .unwrap();
        assert_eq!(moved(&m), [("disko", "4")]);
    }

    #[test]
    fn declarations_changed_on_both_sides_do_not_merge() {
        let base = lock(&[("nixpkgs", node(at("a"), '1'))]);
        let ours = lock(&[("nixpkgs", node(at("b"), '1'))]);
        let theirs = lock(&[("nixpkgs", node(at("c"), '1'))]);
        let why = merge_locks(Some(&base), &ours, &theirs, &never)
            .unwrap()
            .unwrap_err();
        assert!(why.contains("both changed its declaration"), "{why}");
        // Master retargeting an input the branch left: master's.
        let ours = lock(&[("nixpkgs", node(at("a"), '1'))]);
        let m = merge_locks(Some(&base), &ours, &theirs, &never)
            .unwrap()
            .unwrap();
        assert_eq!(m.moves.len(), 1);
        // Master removing one the branch changed.
        let ours = lock(&[("nixpkgs", node(at("a"), '5'))]);
        let why = merge_locks(Some(&base), &ours, &lock(&[]), &never)
            .unwrap()
            .unwrap_err();
        assert!(why.contains("master removed it"), "{why}");
    }
}
