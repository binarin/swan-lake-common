//! `swl bump`: moves common's inputs forward and the consumers' `common`
//! after them. Stateless, like `land`: each run reads the state from the
//! repos' sources (fetched), the locks, the forge and the mirror, does what it
//! can, and stops at the first step it cannot do, saying what it waits for
//! and for whom. Rerun it to continue.
//!
//! 1. Common, from its `origin/master`: each root input whose declared
//!    branch (the forks' `swan-lake-current…`, the default branch without a
//!    ref) has moved forward of the locked rev is relocked to that branch's
//!    head; an input whose head does not descend from the locked rev is left
//!    and reported. One commit of `flake.lock`, pushed to master directly
//!    (fast-forward only), which only the owner may do.
//! 2. The branch the consumers declare for common (`swan-lake-current`) is
//!    promoted to master by fast-forward, and the declared source (the
//!    GitHub mirror) waited for, as `land` does.
//! 3. Each running experiment ([`RunningExperiments`]) levelled with the
//!    promoted rev ([`Bumper::level`]): master merged into its branch, its
//!    `swan-lake-next…` inputs moved forward, pushed fast-forward. One that
//!    stops does not stop the rest.
//! 4. Each consumer: a bump MR from the swl-owned branch [`BUMP_BRANCH`]
//!    that moves `common` to the promoted rev, its running experiments'
//!    `common-next…` to their levelled heads, and an idle `common-next…`
//!    (declared at the promoted branch) to the promoted rev, and nothing
//!    else; merged as `land` merges;
//!    started over when the consumer's base moves before the push. A bump
//!    branch that is not needed any more is deleted, its open MR closed.
//!    A bump MR that has landed, now or on its schedule since an earlier
//!    run, has its unfinished CI runs of the configured workflows cancelled
//!    ([`Lander::cancel_landed_runs`]).
//!
//! Everything runs in scratch worktrees of the repos' configured sources,
//! removed at the end. `--dry-run` writes nothing.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::{
    ancestry::{self, History, Source},
    check,
    common_next::{CommonRoot, common_roots},
    config::{Config, RepoConfig},
    experiment::{ExperimentInput, RunningExperiments, START_BRANCH_PREFIX},
    forge::{CloseOutcome, ForgeWriter, PrInfo, PrReader, PrState, slug},
    git::{base_lock_moved, git, git_ok, is_rev, short, valid_branch},
    land::{self, Ended, Lander, MergeStage, Rejection, Repeated, Step, push_rejection, stop},
    lock_change, lock_rules, ls,
    mr_ref::MrRef,
    nix::Nix,
    open_mrs::{self, Held, OpenMr},
    pin_policy,
    report::Report,
    start,
    status::Waits,
    style::{self, Tone},
    switched,
    tempdir::TempDir,
    workspace::Workspace,
    workspace_location::directories,
    ws_add::{Fetcher, base_remote},
};

mod end;
mod level;
mod opt;
mod owned;

pub(crate) use end::{SETS_FILE, machines_on};
pub(crate) use level::{Levelling, NotLevel, levelling, merge_level, merge_lines};
pub(crate) use opt::{Opt, set_machines};

use level::Level;

const CMD: &str = "swl bump";

/// The section of [`Bumper::refresh_hints`].
const REFRESH_SECTION: &str =
    "open MRs whose base flake.lock moved since their merge base (refresh them)";

/// What [`Bumper::refresh_hints`] says of a train MR in place of a command:
/// the lander builds its leg again on the moved base.
const TRAIN_MR_STALE: &str = "a train MR: no step, the lander builds it again on its base";

/// The shared repo whose inputs are bumped, and which the consumers pin.
pub const COMMON_REPO: &str = "swan-lake-common";

/// The repo below common: common's provider in a merge train, whose head
/// in the train common's closing commit relocks common's input of it to.
pub const ZWANENZANG_REPO: &str = "zwanenzang";

/// The branch of a consumer's bump MR. swl owns it: it updates it (with a
/// lease on the head it read) only while it has nothing but its own commit.
pub const BUMP_BRANCH: &str = "swl-bump-common";

/// The subject of common's bump commit starts so.
pub(crate) const COMMON_SUBJECT: &str = "swl: bump ";
/// The subject (and MR title) of a consumer's bump commit starts so.
const CONSUMER_SUBJECT: &str = "swl: bump common to ";

pub struct Options {
    /// `dry_run`, and how long to wait for the mirror and the forge.
    pub land: land::Options,
    /// `nix flake check --no-build` on each relocked tree before committing.
    pub check: bool,
}

/// One part of a bump, as `swl land --follow`'s table shows its sub-row:
/// where it stands after a run, [`Bumper::run`] reporting one [`Part`] per
/// part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Part {
    /// What the sub-row names: an experiment's branch, or a consumer's
    /// repo — the relock and the promotion are named by themselves.
    pub(crate) name: String,
    /// The consumer's bump MR's number, once it has one, for the sub-row's
    /// name as a link; `None` for the relock, the promotion, an experiment
    /// and a consumer still queued.
    pub(crate) mr: Option<u64>,
    /// Where it stands.
    pub(crate) stage: PartStage,
    /// Whom it waits for, when its run stopped at it: the sub-row's tone.
    pub(crate) waits: Option<Waits>,
    /// What it waits on, or why it stopped.
    pub(crate) message: String,
}

/// Where one part of a bump stands, as its sub-row's stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PartStage {
    /// Before the bump reaches it.
    Queued,
    /// Its work is under way: a relock that a rerun does again, an
    /// experiment a dry run would level, a stopped one, a consumer stopped
    /// before it has a bump MR.
    Running,
    /// Its MR is open, its merge not under way: waiting for it to be
    /// opened by the forge, for an approval, a fix or a rebase (whom, its
    /// [`Part::waits`]).
    Opened,
    /// Its CI — the promotion's: its declared source — has not run
    /// through ([`MergeStage::CiPending`]).
    CiPending,
    /// Its merge is requested, waiting for its checks
    /// ([`MergeStage::Scheduled`]).
    Scheduled,
    /// Through, merged.
    Merged,
    /// Through without an MR: the relock, a levelled experiment, a
    /// consumer that needed no bump.
    Done,
    /// It failed: an error, or its MR's CI fails
    /// ([`MergeStage::CiFailing`]); the reason is in the message.
    Failed,
}

/// What `swl land --follow`'s table shows of one run of `swl bump`: where
/// each part of it stands, for the sub-rows under its own row, and that
/// row's message, a progress summary naming the part it waits for.
/// [`bump`] returns it alongside the [`Ended`] that drives the follow
/// engine unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct View {
    /// Common's relock of its master (step 1).
    pub(crate) relock: Part,
    /// Common's promotion to the consumers' branch (step 2).
    pub(crate) promotion: Part,
    /// The running experiments (step 3), by branch.
    pub(crate) experiments: Vec<Part>,
    /// The consumers (step 4), in the config's order.
    pub(crate) consumers: Vec<Part>,
    /// The parent row's message.
    pub(crate) summary: String,
}

impl View {
    /// Every part, in the table's fixed order: the relock, the promotion,
    /// the experiments, the consumers.
    pub(crate) fn parts(&self) -> impl Iterator<Item = &Part> {
        std::iter::once(&self.relock)
            .chain(std::iter::once(&self.promotion))
            .chain(self.experiments.iter())
            .chain(self.consumers.iter())
    }

    /// Every part queued, as the bump starts them: the running
    /// `experiments` by branch, the `consumers` by name, in the table's
    /// fixed order.
    fn queued(consumers: &[Consumer], experiments: &[&str]) -> Self {
        let part = |name: &str| Part {
            name: name.to_string(),
            mr: None,
            stage: PartStage::Queued,
            waits: None,
            message: String::new(),
        };
        Self {
            relock: part("common relock"),
            promotion: part("common promotion"),
            experiments: experiments.iter().map(|b| part(b)).collect(),
            consumers: consumers.iter().map(|c| part(&c.name)).collect(),
            summary: String::new(),
        }
    }

    /// The parent row's message: how many consumers are through, and —
    /// when the run stopped or failed — the most urgent stop's first
    /// clause, which names the blocking part; the parts it failed are
    /// named by their own sub-rows.
    fn summarize(&mut self, stops: &[(Waits, String)], errors: &[String]) {
        let through = self
            .consumers
            .iter()
            .filter(|p| matches!(p.stage, PartStage::Merged | PartStage::Done))
            .count();
        let mut summary = format!("{}/{} consumers merged", through, self.consumers.len());
        if !errors.is_empty() {
            summary.push_str(&format!("; {}", errors.join("; ")));
        } else if let Some((_, msg)) = stops.iter().min_by_key(|(w, _)| land::waits_code(*w)) {
            summary.push_str(&format!("; {}", msg.split(',').next().unwrap_or(msg)));
        }
        self.summary = summary;
    }
}

impl View {
    /// The consumers that `before`, an earlier run's view, showed with
    /// their bump MR, and that are through now: merged, the MR's link kept.
    /// A run after the merge finds the consumer at the promoted common
    /// already, done, and names no MR of its branch, which may be an
    /// earlier bump's.
    pub(crate) fn carry_merged(&mut self, before: &View) {
        for p in &mut self.consumers {
            let earlier = before.consumers.iter().find(|b| b.name == p.name);
            if let Some(mr) = earlier.and_then(|b| b.mr)
                && p.stage == PartStage::Done
            {
                p.mr = Some(mr);
                p.stage = PartStage::Merged;
            }
        }
    }
}

impl Part {
    /// At `stage`, saying `message`, waiting for no one; its name stays.
    fn set(&mut self, stage: PartStage, message: impl Into<String>) {
        self.stage = stage;
        self.waits = None;
        self.message = message.into();
    }

    /// At `stage`, its run stopped at it waiting for `waits`, saying
    /// `message`.
    fn stopped(&mut self, stage: PartStage, waits: Waits, message: impl Into<String>) {
        self.set(stage, message);
        self.waits = Some(waits);
    }

    /// The sub-row of consumer `name` after its `step` in a run: from its
    /// bump MR as the run last saw it (`mr`), and where the run's merge of
    /// that MR stopped (`merge`, [`Lander::merge_stage`]).
    fn consumer(name: &str, step: &Step, mr: Option<BumpMr>, merge: Option<MergeStage>) -> Self {
        let mut p = Part {
            name: name.to_string(),
            mr: None,
            stage: PartStage::Queued,
            waits: None,
            message: String::new(),
        };
        match step {
            // Its bump MR merged in this run; a later run finds it done, and
            // `carry_merged` keeps the MR an earlier one saw.
            Step::Done | Step::Progress if mr.is_some_and(|m| m.merged) => {
                p.set(PartStage::Merged, "");
                p.mr = mr.map(|m| m.number);
            }
            Step::Done => p.set(PartStage::Done, ""),
            Step::Progress => p.set(PartStage::Merged, ""),
            // A dry run began nothing: the part stays queued.
            Step::Planned(then) => p.set(PartStage::Queued, then.clone()),
            Step::Stop(waits, msg) => {
                let stage = match (merge, mr) {
                    (Some(MergeStage::CiFailing), _) => PartStage::Failed,
                    (Some(MergeStage::CiPending), _) => PartStage::CiPending,
                    (Some(MergeStage::Scheduled), _) => PartStage::Scheduled,
                    (None, Some(_)) => PartStage::Opened,
                    (None, None) => PartStage::Running,
                };
                p.stopped(stage, *waits, msg.clone());
                p.mr = mr.map(|m| m.number);
            }
        }
        p
    }
}

/// A consumer's bump MR as a run last saw it, for its sub-row
/// ([`Part::consumer`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BumpMr {
    number: u64,
    /// The run merged it.
    merged: bool,
}

/// A worktree of a repo's source, detached at a revision in a scratch
/// directory, checked out without the source's hooks; removed on drop.
/// `swl refresh` rebases in one too.
pub(crate) struct Scratch {
    source: PathBuf,
    pub(crate) dir: PathBuf,
    _tmp: TempDir,
}

impl Scratch {
    pub(crate) fn new(source: &Path, name: &str, rev: &str) -> Result<Self> {
        let tmp = TempDir::new("swl-scratch")?;
        let dir = tmp.path().join(name);
        git(
            source,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "worktree",
                "add",
                "--quiet",
                "--detach",
                &dir.to_string_lossy(),
                rev,
            ],
        )?;
        Ok(Self {
            source: source.to_path_buf(),
            dir,
            _tmp: tmp,
        })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let dir = self.dir.to_string_lossy();
        if git(&self.source, &["worktree", "remove", "--force", &dir]).is_err() {
            let _ = fs::remove_dir_all(&self.dir);
            let _ = git(&self.source, &["worktree", "prune"]);
        }
    }
}

pub(crate) fn rev_parse(dir: &Path, rev: &str) -> Option<String> {
    git_ok(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )
}

pub(crate) fn is_ancestor(dir: &Path, a: &str, b: &str) -> bool {
    git_ok(dir, &["merge-base", "--is-ancestor", a, b]).is_some()
}

/// The branch of a base such as `origin/master`.
pub(crate) fn base_branch(base: &str) -> &str {
    base.split_once('/').map_or(base, |(_, b)| b)
}

/// A commit of swl bump's own: one parent, only `flake.lock`, a subject
/// with `prefix`.
pub(crate) fn own_commit(dir: &Path, sha: &str, prefix: &str) -> Result<bool> {
    let line = git(dir, &["log", "-1", "--format=%P%x00%s", sha])?;
    let (parents, subject) = line.split_once('\0').unwrap_or((&line, ""));
    let files = git(
        dir,
        &["diff-tree", "--no-commit-id", "--name-only", "-r", sha],
    )?;
    Ok(parents.split_whitespace().count() == 1
        && subject.starts_with(prefix)
        && files == "flake.lock")
}

/// The locked rev at an input path of a lock.
fn locked_rev(lock: &Value, path: &str) -> Option<String> {
    let key = lock_change::resolve_path(lock, path).ok()?;
    lock.pointer(&format!("/nodes/{key}/locked/rev"))?
        .as_str()
        .map(str::to_string)
}

/// Whether the root input `name` of `lock` follows `common`, as an idle
/// experiment input does.
fn follows_common(lock: &Value, name: &str) -> bool {
    lock_change::root_inputs(lock).is_ok_and(|i| i.get(name).is_some_and(pin_policy::is_idle_edge))
}

/// A relock: the lock nix makes for the flake in `dir` from `old` with each
/// moved input `(name, its locked source, the new rev)` locked at that rev,
/// as `swl check` relocks to compare; and the bytes nix wrote. Nothing else
/// may change, and each input must be at its new rev. A train's closing
/// commit relocks so too ([`train_moves`]).
pub(crate) fn relock(
    nix: &Nix,
    dir: &Path,
    old: &Value,
    moves: &[(String, Value, String)],
) -> Result<Vec<u8>> {
    relock_with(nix, dir, old, moves, &[])
}

/// [`relock`], with the inputs `idle`, which the flake in `dir` has follow
/// `common`, following it in the new lock too.
fn relock_with(
    nix: &Nix,
    dir: &Path,
    old: &Value,
    moves: &[(String, Value, String)],
    idle: &[String],
) -> Result<Vec<u8>> {
    let mut reference = old.clone();
    let root = old["root"].as_str().unwrap_or("root").to_string();
    if let Some(inputs) = reference["nodes"][&root]["inputs"].as_object_mut() {
        for name in moves.iter().map(|(n, _, _)| n).chain(idle) {
            inputs.remove(name);
        }
    }
    let mut overrides = Vec::new();
    for (name, locked, rev) in moves {
        let mut at = locked.clone();
        at["rev"] = rev.as_str().into();
        let flake_ref = lock_rules::locked_ref(&at).map_err(|e| anyhow!("{name}: {e}"))?;
        overrides.push((name.clone(), flake_ref));
    }
    let tmp = TempDir::new("swl-bump-lock")?;
    let (reference_path, output) = (
        tmp.path().join("reference.lock"),
        tmp.path().join("flake.lock"),
    );
    fs::write(&reference_path, serde_json::to_vec_pretty(&reference)?)?;
    nix.lock_from(dir, &reference_path, &overrides, &output)?;
    let bytes = fs::read(&output).context("nix wrote no lock")?;
    let new: Value = serde_json::from_slice(&bytes).context("parsing the lock nix wrote")?;
    for (name, _, rev) in moves {
        let got = locked_rev(&new, name);
        if got.as_deref() != Some(rev.as_str()) {
            bail!(
                "{name} was locked at {}, not at {}",
                got.as_deref().map_or("(nothing)", short),
                short(rev)
            );
        }
    }
    if let Some(name) = idle.iter().find(|n| !follows_common(&new, n)) {
        bail!("{name} does not follow common in the new lock");
    }
    let names: Vec<String> = moves
        .iter()
        .map(|(n, _, _)| n)
        .chain(idle)
        .cloned()
        .collect();
    lock_change::verify(old, &new, &names)
        .context("the relock changed more than the moved inputs")?;
    Ok(bytes)
}

/// `nix flake check --no-build` of the relocked flake in `dir`.
fn check_flake(nix: &Nix, dir: &Path) -> Result<()> {
    let dir_s = dir.to_string_lossy();
    nix.run(&[
        "flake",
        "check",
        "--no-build",
        "--no-write-lock-file",
        &dir_s,
    ])
    .context("checking the relocked flake")
    .map(drop)
}

/// Writes the relocked lock into the worktree, checks it with `nix flake
/// check --no-build` if asked, and commits it; the new HEAD. The source's
/// hooks are not run: they are for its checkouts, which may have tools
/// that a scratch worktree lacks, and the lock is checked here.
fn commit_lock(
    nix: &Nix,
    dir: &Path,
    bytes: &[u8],
    check: bool,
    subject: &str,
    body: &str,
) -> Result<String> {
    fs::write(dir.join("flake.lock"), bytes).context("writing flake.lock")?;
    if check {
        check_flake(nix, dir)?;
    }
    git(
        dir,
        &[
            "commit",
            "--quiet",
            "--no-verify",
            "-m",
            subject,
            "-m",
            body,
            "--",
            "flake.lock",
        ],
    )?;
    git(dir, &["rev-parse", "HEAD"])
}

/// How one of common's inputs stands against its declared branch.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Judged {
    Current,
    /// The branch's head descends from the locked rev.
    Forward(String),
    /// The branch's head does not descend from the locked rev (a rebased
    /// fork): left.
    NotForward(String),
    /// Not judged, with the reason: left.
    Unknown(String),
}

#[derive(Debug)]
struct InputPlan {
    name: String,
    /// The lock node's `locked`, and its rev.
    locked: Value,
    old: String,
    /// The declared branch, for messages.
    branch: String,
    judged: Judged,
}

/// One of a consumer's root inputs of common.
#[derive(Debug)]
struct CommonInput {
    name: String,
    locked: Value,
    rev: String,
    /// The declared ref; `None` for the default branch.
    branch: Option<String>,
    /// The declared source's git URL (the GitHub mirror).
    declared_source: Option<String>,
}

/// A repo of the config that pins common: its source, the head of its base
/// branch on the forge, and its lock there.
#[derive(Debug)]
pub(crate) struct Consumer {
    pub(crate) name: String,
    pub(crate) source: PathBuf,
    remote: String,
    branch: String,
    pub(crate) head: String,
    lock: Value,
    inputs: Vec<CommonInput>,
    /// Its experiment inputs (`common-next…`) declared at a branch of
    /// common: a running experiment's, or the idle slot.
    next: Vec<CommonInput>,
}

impl Consumer {
    /// Its base's `flake.lock`.
    pub(crate) fn lock(&self) -> &Value {
        &self.lock
    }

    /// The branch of common that its base declares the experiment input
    /// `input` at; `None` without one.
    pub(crate) fn next_branch(&self, input: &str) -> Option<&str> {
        self.next
            .iter()
            .find(|i| i.name == input)
            .and_then(|i| i.branch.as_deref())
    }

    /// Whether its base declares the experiment input `input` as an idle
    /// slot: it follows `common`, or is declared at the branch that `common`
    /// is, or at `promoted`.
    pub(crate) fn idle(&self, config: &Config, input: &str, promoted: &str) -> bool {
        let master = base_branch(config.base_for(COMMON_REPO));
        follows_common(&self.lock, input)
            || self.next_branch(input).is_some_and(|at| {
                at == promoted
                    || self
                        .inputs
                        .iter()
                        .any(|i| i.branch.as_deref().unwrap_or(master) == at)
            })
    }

    /// Whether its base declares common at common's master
    /// ([`switched::switched`]).
    pub(crate) fn switched(&self, config: &Config) -> bool {
        switched::switched(config, &self.lock).is_some()
    }

    /// Its start branches ([`START_BRANCH_PREFIX`]) that its base does not
    /// have: `(the input, the branch's tip)`, each tip fetched when not
    /// known here. Asked of its remote (`ls-remote`, through `fetcher`) when
    /// `fetcher` fetches, else read from the refs already known.
    pub(crate) fn start_branches(&self, fetcher: &Fetcher) -> Result<Vec<(String, String)>> {
        let pattern = format!("refs/heads/{START_BRANCH_PREFIX}*");
        let listed: Vec<(String, String)> = match fetcher.enabled() {
            true => {
                let out = fetcher.ls_remote(&self.source, &self.remote, &pattern)?;
                start::parse_ls_remote(&out)
                    .into_iter()
                    .filter_map(|(sha, r)| {
                        let b = r.strip_prefix("refs/heads/")?;
                        Some((b.to_string(), sha.to_string()))
                    })
                    .collect()
            }
            false => {
                let prefix = format!("refs/remotes/{}/", self.remote);
                let out = git(
                    &self.source,
                    &[
                        "for-each-ref",
                        "--format=%(objectname)%09%(refname)",
                        &format!("{prefix}{START_BRANCH_PREFIX}*"),
                    ],
                )?;
                start::parse_ls_remote(&out)
                    .into_iter()
                    .filter_map(|(sha, r)| {
                        let b = r.strip_prefix(&prefix)?;
                        Some((b.to_string(), sha.to_string()))
                    })
                    .collect()
            }
        };
        let mut out = Vec::new();
        for (branch, tip) in listed {
            let Some(input) = branch.strip_prefix(START_BRANCH_PREFIX) else {
                continue;
            };
            if !pin_policy::is_next_name(input) {
                continue;
            }
            if rev_parse(&self.source, &tip).is_none() {
                let refspec = format!("refs/heads/{branch}");
                git(&self.source, &["fetch", "--quiet", &self.remote, &refspec])?;
            }
            if !is_ancestor(&self.source, &tip, &self.head) {
                out.push((input.to_string(), tip));
            }
        }
        Ok(out)
    }

    /// The declared sources (common's GitHub mirror) of its experiment
    /// inputs declared at common's `branch`.
    pub(crate) fn next_sources(&self, branch: &str) -> BTreeSet<String> {
        self.next
            .iter()
            .filter(|i| i.branch.as_deref() == Some(branch))
            .filter_map(|i| i.declared_source.clone())
            .collect()
    }

    /// Its experiment inputs (`common-next…`) that `flake.nix` declares at
    /// common's `branch`, as its base locks them.
    pub(crate) fn inputs_at(&self, branch: &str) -> Vec<String> {
        self.next
            .iter()
            .filter(|i| i.branch.as_deref() == Some(branch))
            .map(|i| i.name.clone())
            .collect()
    }
}

/// The root inputs of `lock` that are common: direct nodes of the repo by
/// both their sources, other than the experiment inputs (`common-next…`).
fn common_inputs(config: &Config, lock: &Value) -> Result<Vec<CommonInput>> {
    let mut out = Vec::new();
    for (name, edge) in lock_change::root_inputs(lock)? {
        let Some(key) = edge.as_str() else { continue };
        if pin_policy::is_next_name(&name) {
            continue;
        }
        let node = &lock["nodes"][key];
        if !check::node_names_repo(config, node, COMMON_REPO) {
            continue;
        }
        let rev = node
            .pointer("/locked/rev")
            .and_then(Value::as_str)
            .filter(|r| is_rev(r))
            .ok_or_else(|| anyhow!("{name}: no full locked rev"))?;
        let original = &node["original"];
        out.push(CommonInput {
            name,
            locked: node["locked"].clone(),
            rev: rev.to_string(),
            branch: original
                .get("ref")
                .and_then(Value::as_str)
                .map(str::to_string),
            declared_source: ancestry::git_url(original),
        });
    }
    Ok(out)
}

/// The branch of common that `lock` declares its root input `input` at
/// (by its node's `original` ref).
pub(crate) fn locked_branch(config: &Config, lock: &Value, input: &str) -> Option<String> {
    common_roots(config, lock)
        .into_iter()
        .find(|r| !r.follows && r.name == input)
        .and_then(|r| {
            r.node
                .pointer("/original/ref")?
                .as_str()
                .map(str::to_string)
        })
}

/// The root inputs of `lock` that are experiment inputs (`common-next…`)
/// of common declared at a branch, with a full locked rev: the ones a bump
/// can move.
fn next_inputs(config: &Config, lock: &Value) -> Vec<CommonInput> {
    common_roots(config, lock)
        .into_iter()
        .filter(|r| !r.follows && pin_policy::is_next_name(&r.name))
        .filter_map(|CommonRoot { name, node, .. }| {
            let original = &node["original"];
            let rev = node
                .pointer("/locked/rev")
                .and_then(Value::as_str)
                .filter(|r| is_rev(r))?;
            if original.get("rev").is_some() {
                return None;
            }
            Some(CommonInput {
                name,
                locked: node["locked"].clone(),
                rev: rev.to_string(),
                branch: Some(original.get("ref")?.as_str()?.to_string()),
                declared_source: ancestry::git_url(original),
            })
        })
        .collect()
}

/// How each of common's root inputs stands against the head of its
/// declared ref (from its lock node's `original`; the default branch
/// without one), by `ls-remote`, and whether that is a forward move, asked
/// of its source as `swl check` does.
fn plan_inputs(lock: &Value, history: &dyn History) -> Result<Vec<InputPlan>> {
    let mut plans = Vec::new();
    for (name, edge) in lock_change::root_inputs(lock)? {
        let Some(key) = edge.as_str() else { continue };
        let node = &lock["nodes"][key];
        let locked = node.get("locked").cloned().unwrap_or(Value::Null);
        let original = node.get("original").cloned().unwrap_or(Value::Null);
        let old = locked
            .get("rev")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let declared_ref = original.get("ref").and_then(Value::as_str);
        let branch = declared_ref.unwrap_or("the default branch").to_string();
        let judged = judge(&locked, &original, &old, declared_ref, history);
        tracing::debug!(%name, %old, ?judged, "common's input against its declared branch");
        plans.push(InputPlan {
            name,
            locked,
            old,
            branch,
            judged,
        });
    }
    Ok(plans)
}

fn judge(
    locked: &Value,
    original: &Value,
    old: &str,
    declared_ref: Option<&str>,
    history: &dyn History,
) -> Judged {
    if original.get("rev").is_some() {
        return Judged::Unknown("flake.nix pins it to a rev".into());
    }
    if !is_rev(old) {
        return Judged::Unknown("no full locked rev".into());
    }
    let source = match Source::of(locked) {
        Ok(s) => s,
        Err(e) => return Judged::Unknown(e),
    };
    let Some(url) = ancestry::git_url(locked) else {
        return Judged::Unknown("not a git source".into());
    };
    let refname = match declared_ref {
        None => "HEAD".to_string(),
        Some(r) if r.starts_with("refs/") => r.to_string(),
        Some(r) if valid_branch(r) => format!("refs/heads/{r}"),
        Some(r) => return Judged::Unknown(format!("its ref {r:?} is not a branch name")),
    };
    let tip = match ancestry::remote_head(&url, &refname) {
        Ok(t) => t,
        Err(e) => return Judged::Unknown(format!("cannot read {refname} of {url}: {e}")),
    };
    if tip == old {
        return Judged::Current;
    }
    match history.contains(&source, old, &tip) {
        Ok(true) => Judged::Forward(tip),
        Ok(false) => Judged::NotForward(tip),
        Err(e) => Judged::Unknown(format!(
            "cannot determine whether {} -> {} is a forward move: {e}",
            short(old),
            short(&tip)
        )),
    }
}

/// Says how common's inputs stand.
fn report_plan(report: &Report, plans: &[InputPlan]) {
    let current: Vec<&str> = plans
        .iter()
        .filter(|p| p.judged == Judged::Current)
        .map(|p| p.name.as_str())
        .collect();
    if !current.is_empty() {
        report.list("common: up to date", &current);
    }
    for p in plans {
        let (old, name) = (short(&p.old), &p.name);
        match &p.judged {
            Judged::Current => {}
            Judged::Forward(new) => report.step(format!(
                "common: {name} {old} -> {} ({})",
                short(new),
                p.branch
            )),
            Judged::NotForward(new) => report.warn(format!(
                "common: {name}: not bumped: {old} -> {} ({}) is not a forward move, the new rev \
                 does not descend from the locked one; left at {old}",
                short(new),
                p.branch
            )),
            Judged::Unknown(why) => {
                report.warn(format!("common: {name}: not bumped: {why}; left at {old}"))
            }
        }
    }
}

/// The repos of the config other than common whose base branch locks
/// common, each fetched.
pub(crate) fn consumers(config: &Config, fetcher: &Fetcher) -> Result<Vec<Consumer>> {
    Ok(consumers_and_unread(config, fetcher)?.0)
}

/// The [`consumers`], and the repos of the config whose base could not be
/// read (it names no remote), with why.
fn consumers_and_unread(
    config: &Config,
    fetcher: &Fetcher,
) -> Result<(Vec<Consumer>, Vec<String>)> {
    let mut out = Vec::new();
    let mut unread = Vec::new();
    for (name, rc) in config.repos() {
        if name == COMMON_REPO {
            continue;
        }
        match consumer_at_base(config, fetcher, name, rc)? {
            Ok(consumer) => out.extend(consumer),
            Err(why) => unread.push(why),
        }
    }
    Ok((out, unread))
}

/// The repo `name` as a consumer at its base, fetched: `None` when it is
/// not one; `Err` with why when its base names no remote, so that it is
/// not read.
fn consumer_at_base(
    config: &Config,
    fetcher: &Fetcher,
    name: &str,
    rc: &RepoConfig,
) -> Result<Result<Option<Consumer>, String>> {
    let base = rc.base();
    let Some(remote) = base_remote(&rc.source, base)? else {
        tracing::debug!(%name, %base, "not a consumer: its base names no remote");
        return Ok(Err(format!(
            "{name}: its base {base} names no remote of {}",
            rc.source.display()
        )));
    };
    fetcher.fetch(&rc.source, &remote)?;
    consumer_of(config, name, rc, remote).map(Ok)
}

/// The repo `name` as a consumer at its base's remote-tracking branch of
/// `remote`, as fetched; `None` when that does not lock common.
fn consumer_of(
    config: &Config,
    name: &str,
    rc: &RepoConfig,
    remote: String,
) -> Result<Option<Consumer>> {
    let base = rc.base();
    let branch = base_branch(base).to_string();
    let Some(head) = rev_parse(&rc.source, &format!("refs/remotes/{remote}/{branch}")) else {
        bail!("{name}: {base} is not known in {}", rc.source.display());
    };
    let Some(lock) = check::lock_at(&rc.source, &head)? else {
        tracing::debug!(%name, "not a consumer: no flake.lock");
        return Ok(None);
    };
    let inputs = common_inputs(config, &lock).with_context(|| format!("{name}'s flake.lock"))?;
    if inputs.is_empty() {
        tracing::debug!(%name, "not a consumer: no common input");
        return Ok(None);
    }
    let next = next_inputs(config, &lock);
    Ok(Some(Consumer {
        name: name.to_string(),
        source: rc.source.clone(),
        remote,
        branch,
        head,
        lock,
        inputs,
        next,
    }))
}

/// A consumer's base branch on the forge is no longer at the head that its
/// step read: the step starts over rather than push a bump of the old one.
#[derive(Debug)]
struct BaseMoved {
    /// The branch's head on the forge now; empty when it is gone.
    now: String,
    /// The write it was found before.
    before: String,
}

impl std::fmt::Display for BaseMoved {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let now = if self.now.is_empty() {
            "nothing"
        } else {
            short(&self.now)
        };
        write!(f, "moved to {now} (found before {})", self.before)
    }
}

impl std::error::Error for BaseMoved {}

/// How often one run starts a consumer's step over when its base moved
/// ([`BaseMoved`]) before it stops, for a rerun.
const BASE_RESTARTS: usize = 3;

/// The names of the [`consumers`]: the repos of the config other than
/// common whose base branch locks common, each fetched.
pub(crate) fn consumer_names(config: &Config, fetcher: &Fetcher) -> Result<Vec<String>> {
    Ok(consumers(config, fetcher)?
        .into_iter()
        .map(|c| c.name)
        .collect())
}

/// One consumer's base branch as `swl fork` and `swl ls` read it: its
/// name, the base branch and its head, and its `flake.lock` there.
pub(crate) struct BaseLock {
    pub(crate) repo: String,
    pub(crate) branch: String,
    pub(crate) head: String,
    pub(crate) lock: Value,
}

/// The consumers' base locks, as `swl fork` reads what they reference.
pub(crate) struct ConsumerBaseLocks {
    pub(crate) locks: Vec<BaseLock>,
    /// The branch they declare for common (`swan-lake-current`).
    pub(crate) promoted: String,
    /// The repos of the config whose base could not be read, with why: a
    /// consumer among them would go unseen.
    pub(crate) unread: Vec<String>,
}

/// The base `flake.lock` of each of the [`consumers`] (each fetched), and
/// the branch they declare for common; for `swl fork`.
pub(crate) fn consumer_base_locks(
    config: &Config,
    fetcher: &Fetcher,
    cmd: &str,
) -> Result<ConsumerBaseLocks> {
    let (consumers, unread) = consumers_and_unread(config, fetcher)?;
    let target = unswitched_target(config, &consumers, cmd)?;
    let locks = consumers
        .into_iter()
        .map(|c| BaseLock {
            repo: c.name,
            branch: c.branch,
            head: c.head,
            lock: c.lock,
        })
        .collect();
    Ok(ConsumerBaseLocks {
        locks,
        promoted: target.branch,
        unread,
    })
}

/// For each repo of the config other than common, in the order of
/// [`consumers`], its base fetched: its base lock when it locks common,
/// `None` when it is not a consumer, or why it cannot be read (as
/// [`consumers_and_unread`] says, or its own error); for `swl ls`, which
/// reads the others.
pub(crate) fn base_locks_by_repo(
    config: &Config,
    fetcher: &Fetcher,
) -> Vec<(String, Result<Option<BaseLock>>)> {
    config
        .repos()
        .filter(|(name, _)| *name != COMMON_REPO)
        .map(|(name, _)| (name.to_string(), base_lock(config, fetcher, name)))
        .collect()
}

/// The repo `name`'s base fetched: its base lock when it locks common,
/// `None` when it is not a consumer (common is none), or why it cannot be
/// read, as [`base_locks_by_repo`] reads each.
pub(crate) fn base_lock(
    config: &Config,
    fetcher: &Fetcher,
    name: &str,
) -> Result<Option<BaseLock>> {
    if name == COMMON_REPO {
        return Ok(None);
    }
    let rc = config.repo(name)?;
    consumer_at_base(config, fetcher, name, rc)
        .and_then(|r| r.map_err(anyhow::Error::msg))
        .map(|c| {
            c.map(|c| BaseLock {
                repo: c.name,
                branch: c.branch,
                head: c.head,
                lock: c.lock,
            })
        })
}

/// The running experiments that the [`consumers`]' base locks run (each
/// fetched), and those their start branches start
/// ([`RunningExperiments::add_starting`]); none without a consumer. An
/// error when the consumers' bases, or the branch they declare for common,
/// cannot be read; `cmd` names who reads them.
pub(crate) fn running_experiments(
    config: &Config,
    fetcher: &Fetcher,
    cmd: &str,
) -> Result<RunningExperiments> {
    let consumers = consumers(config, fetcher)?;
    if consumers.is_empty() {
        return Ok(RunningExperiments::default());
    }
    let target = unswitched_target(config, &consumers, cmd)?;
    let bases = consumers.iter().map(|c| (c.name.as_str(), &c.lock));
    let mut running = RunningExperiments::of(config, bases, &target.branch);
    add_starting(config, &consumers, fetcher, &target.branch, &mut running)?;
    Ok(running)
}

/// Adds to `running` the experiments that `consumers`' start branches
/// start ([`Consumer::start_branches`]).
pub(crate) fn add_starting(
    config: &Config,
    consumers: &[Consumer],
    fetcher: &Fetcher,
    promoted: &str,
    running: &mut RunningExperiments,
) -> Result<()> {
    for c in consumers {
        for (input, tip) in c.start_branches(fetcher)? {
            if let Some(lock) = check::lock_at(&c.source, &tip)? {
                running.add_starting(config, &c.name, &input, &lock, promoted);
            }
        }
    }
    Ok(())
}

/// Where common is promoted: the one branch its consumers declare for it
/// (`swan-lake-current`), and the union of their declared sources (the
/// GitHub mirror), which must have it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromotionTarget {
    pub(crate) branch: String,
    pub(crate) mirrors: BTreeSet<String>,
}

/// The promotion target that `consumers` declare; `cmd` names who refuses
/// none or several branches.
pub(crate) fn target_of(
    config: &Config,
    consumers: &[Consumer],
    cmd: &str,
) -> Result<PromotionTarget> {
    target_from(config, &consumers.iter().collect::<Vec<_>>(), cmd)
}

/// [`target_of`] the consumers that declare a promotion branch; of all of
/// them, so common's master, when none does.
fn unswitched_target(
    config: &Config,
    consumers: &[Consumer],
    cmd: &str,
) -> Result<PromotionTarget> {
    let all: Vec<&Consumer> = consumers.iter().collect();
    let promoted: Vec<&Consumer> = all
        .iter()
        .filter(|c| !c.switched(config))
        .copied()
        .collect();
    let of = if promoted.is_empty() { &all } else { &promoted };
    target_from(config, of, cmd)
}

fn target_from(config: &Config, consumers: &[&Consumer], cmd: &str) -> Result<PromotionTarget> {
    if consumers.is_empty() {
        bail!(
            "no repo of the swl config locks {COMMON_REPO}: {cmd} needs its consumers, whose \
             flake.nix declares the branch to promote"
        );
    }
    let master = base_branch(config.base_for(COMMON_REPO));
    let mut branches = BTreeSet::new();
    let mut mirrors = BTreeSet::new();
    for c in consumers {
        for i in &c.inputs {
            branches.insert(i.branch.clone().unwrap_or_else(|| master.to_string()));
            mirrors.extend(i.declared_source.clone());
        }
    }
    let branch = match branches.into_iter().collect::<Vec<_>>().as_slice() {
        [one] => one.clone(),
        many => bail!(
            "the consumers declare {COMMON_REPO} at different branches ({}); {cmd} promotes one",
            many.join(", ")
        ),
    };
    if !valid_branch(&branch) {
        bail!("the declared branch {branch:?} is not a branch name");
    }
    Ok(PromotionTarget { branch, mirrors })
}

/// Common's promotion target, from the config's repos that lock common at
/// their base, as `bump` promotes it; for `land` and `promote`.
pub(crate) fn promotion_target(
    config: &Config,
    fetcher: &Fetcher,
    cmd: &str,
) -> Result<PromotionTarget> {
    unswitched_target(config, &consumers(config, fetcher)?, cmd)
}

/// Common's promotion target as [`promotion_target`] reads it, but from
/// the consumers among `repos` alone, each fetched: for `swl status`,
/// which reads one change and fetches no other consumer.
pub(crate) fn promotion_target_of(
    config: &Config,
    fetcher: &Fetcher,
    repos: &[&str],
    cmd: &str,
) -> Result<PromotionTarget> {
    let mut consumers = Vec::new();
    for name in repos.iter().filter(|r| **r != COMMON_REPO) {
        let rc = config.repo(name)?;
        if let Ok(Some(c)) = consumer_at_base(config, fetcher, name, rc)? {
            consumers.push(c);
        }
    }
    unswitched_target(config, &consumers, cmd)
}

/// What a merge train's closing commit moves in the consumer lock `lock` to
/// common's head in the train, `rev`, as [`relock`] takes it: each root
/// input of common (`common`), and each idle experiment input (declared at
/// `promoted`, the branch common is promoted to, and locked at a rev of a
/// `common` input), not at `rev` yet; a running experiment's input is
/// [`train_next_moves`]'s. Forward moves only, asked of `common_src`: an
/// input that `rev` does not descend from stays, with a line in the log of
/// why.
pub(crate) fn train_moves(
    config: &Config,
    lock: &Value,
    rev: &str,
    promoted: &str,
    common_src: &Path,
) -> Result<Vec<(String, Value, String)>> {
    let common = common_inputs(config, lock)?;
    let idle: Vec<CommonInput> = next_inputs(config, lock)
        .into_iter()
        .filter(|i| i.branch.as_deref() == Some(promoted))
        .filter(|i| common.iter().any(|c| c.rev == i.rev))
        .collect();
    let mut moves = Vec::new();
    for i in common.into_iter().chain(idle) {
        if i.rev == rev {
            continue;
        }
        if !is_ancestor(common_src, &i.rev, rev) {
            tracing::warn!(
                input = %i.name,
                locked = %i.rev,
                %rev,
                "not relocked: not a forward move"
            );
            continue;
        }
        moves.push((i.name, i.locked, rev.to_string()));
    }
    Ok(moves)
}

/// What a merge train's closing commit moves in the consumer lock `lock` to
/// the train's experiment legs, `heads` (each running experiment's branch
/// of common, with its head in the train), as [`relock`] takes it: each
/// experiment input (`common-next…`) declared at one of those branches and
/// not at its head yet. Forward moves only, as [`train_moves`].
pub(crate) fn train_next_moves(
    config: &Config,
    lock: &Value,
    heads: &BTreeMap<String, String>,
    common_src: &Path,
) -> Result<Vec<(String, Value, String)>> {
    let mut moves = Vec::new();
    for i in next_inputs(config, lock) {
        let Some(head) = i.branch.as_ref().and_then(|b| heads.get(b)) else {
            continue;
        };
        if i.rev == *head {
            continue;
        }
        if !is_ancestor(common_src, &i.rev, head) {
            tracing::warn!(
                input = %i.name,
                locked = %i.rev,
                %head,
                "not relocked to the experiment's leg: not a forward move"
            );
            continue;
        }
        moves.push((i.name, i.locked, head.clone()));
    }
    Ok(moves)
}

/// Common's root inputs of zwanenzang in its lock `lock` that a merge
/// train relocks to zwanenzang's leg: direct nodes of the repo by both
/// their sources, declared at its base branch (`branch`, or no ref) and no
/// rev. `(name, its locked source, its rev, its declared source)`.
fn provider_inputs(
    config: &Config,
    lock: &Value,
    branch: &str,
) -> Vec<(String, Value, String, Option<String>)> {
    let Ok(inputs) = lock_change::root_inputs(lock) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, edge) in inputs {
        let Some(key) = edge.as_str() else { continue };
        let node = &lock["nodes"][key];
        if !check::node_names_repo(config, node, ZWANENZANG_REPO) {
            continue;
        }
        let original = &node["original"];
        let at_base = original
            .get("ref")
            .and_then(Value::as_str)
            .is_none_or(|r| r == branch);
        if !at_base || original.get("rev").is_some() {
            continue;
        }
        let Some(rev) = node
            .pointer("/locked/rev")
            .and_then(Value::as_str)
            .filter(|r| is_rev(r))
        else {
            continue;
        };
        out.push((
            name,
            node["locked"].clone(),
            rev.to_string(),
            ancestry::git_url(original),
        ));
    }
    out
}

/// What a merge train's closing commit in common moves in common's lock
/// `lock` to `rev`, zwanenzang's head in the train, as [`relock`] takes it:
/// each input of [`provider_inputs`] not at `rev` yet, forward moves only,
/// asked of zwanenzang's source `src`.
pub(crate) fn provider_moves(
    config: &Config,
    lock: &Value,
    rev: &str,
    branch: &str,
    src: &Path,
) -> Vec<(String, Value, String)> {
    let mut moves = Vec::new();
    for (name, locked, at, _) in provider_inputs(config, lock, branch) {
        if at == rev {
            continue;
        }
        if !is_ancestor(src, &at, rev) {
            tracing::warn!(
                input = %name,
                locked = %at,
                %rev,
                "not relocked to zwanenzang's leg: not a forward move"
            );
            continue;
        }
        moves.push((name, locked, rev.to_string()));
    }
    moves
}

/// The declared sources (zwanenzang's GitHub mirror) of common's inputs
/// of zwanenzang that [`provider_moves`] moves.
pub(crate) fn provider_sources(config: &Config, lock: &Value, branch: &str) -> BTreeSet<String> {
    provider_inputs(config, lock, branch)
        .into_iter()
        .filter_map(|(_, _, _, url)| url)
        .collect()
}

/// What the consumers' bump MRs move their inputs of common to.
struct Targets<'a> {
    /// The promoted rev, for `common` and the idle slot.
    rev: &'a str,
    /// The branch it is promoted to (`swan-lake-current`), which the idle
    /// slot declares.
    promoted: &'a str,
    /// The running experiments, by branch, as [`Bumper::level`] left them.
    levels: &'a BTreeMap<String, Level>,
}

/// What one consumer's bump MR moves ([`Bumper::plan_bump`]).
#[derive(Debug, Default)]
struct ConsumerBump {
    /// `(input, its locked source, the new rev)`, as [`relock`] takes them.
    moves: Vec<(String, Value, String)>,
    /// The experiment inputs among them: `(input, the new rev, what that
    /// is)`, for the MR's title and description.
    next: Vec<(String, String, String)>,
    /// `(input, branch)`: an experiment input that moves to the head of
    /// its branch once a dry run's levelling is done.
    pending: Vec<(String, String)>,
    /// The rev each input of common is locked at once bumped.
    wanted: Vec<(String, String)>,
    /// The experiment inputs at their target already: `common-next at <rev>`.
    already: Vec<String>,
}

/// Where common stands for the consumers.
enum Common {
    /// Promoted and in the declared sources: the rev to bump them to.
    Ready(String),
    /// The run stops here.
    Stopped(Step),
}

/// The steps of `bump` that `swl experiment promote` shares: levelling an
/// experiment ([`Bumper::level`]) and a consumer's MR, a bump
/// ([`Bumper::bump_consumer`]) or an experiment's end
/// ([`Bumper::end_experiment`]).
pub(crate) struct Bumper<'a> {
    config: &'a Config,
    reader: &'a dyn PrReader,
    writer: &'a dyn ForgeWriter,
    history: &'a dyn History,
    opts: &'a Options,
    lander: Lander<'a>,
    fetcher: Fetcher,
    nix: std::cell::OnceCell<Nix>,
    /// Each consumer's bump MR as this run last saw it, for its sub-row
    /// ([`Part::consumer`]).
    bump_mrs: std::cell::RefCell<BTreeMap<String, BumpMr>>,
}

impl<'a> Bumper<'a> {
    /// The steps of one run of `cmd`, which the messages say to rerun.
    pub(crate) fn new(
        cmd: &'static str,
        config: &'a Config,
        reader: &'a dyn PrReader,
        writer: &'a dyn ForgeWriter,
        history: &'a dyn History,
        opts: &'a Options,
    ) -> Self {
        Self {
            config,
            reader,
            writer,
            history,
            opts,
            lander: Lander::new(cmd, config, reader, writer, &opts.land),
            fetcher: Fetcher::new(true),
            nix: std::cell::OnceCell::new(),
            bump_mrs: Default::default(),
        }
    }

    /// The `land` steps of the run: its report, merges and promotion.
    pub(crate) fn lander(&self) -> &Lander<'a> {
        &self.lander
    }

    /// The consumers ([`consumers`]), each fetched.
    pub(crate) fn consumers(&self) -> Result<Vec<Consumer>> {
        consumers(self.config, &self.fetcher)
    }

    /// Where common is promoted for `consumers` ([`target_of`]).
    pub(crate) fn promotion_target(&self, consumers: &[Consumer]) -> Result<PromotionTarget> {
        target_of(self.config, consumers, self.lander.cmd)
    }

    /// The promotion branch that tells idle slots from running experiments:
    /// the one of [`unswitched_target`], with the declared sources of all
    /// `consumers`.
    pub(crate) fn experiment_target(&self, consumers: &[Consumer]) -> Result<PromotionTarget> {
        let mut target = unswitched_target(self.config, consumers, self.lander.cmd)?;
        let sources = consumers.iter().flat_map(|c| &c.inputs);
        target
            .mirrors
            .extend(sources.filter_map(|i| i.declared_source.clone()));
        Ok(target)
    }

    /// Step 4 of `bump` for one consumer outside a bump run: its bump MR
    /// moving common (and an idle slot) to `rev`, promoted to `promoted`;
    /// its running experiments' inputs stay.
    pub(crate) fn bump_consumer(
        &self,
        c: &Consumer,
        rev: &str,
        promoted: &str,
        common_src: &Path,
    ) -> Result<Step> {
        if let Some(step) = self.bump_branch_past(c, rev, common_src)? {
            return Ok(step);
        }
        let levels = BTreeMap::new();
        let targets = Targets {
            rev,
            promoted,
            levels: &levels,
        };
        self.consumer(c, &targets, common_src)
    }
}

impl Bumper<'_> {
    /// When `c`'s bump branch, not in its base, moves one of its common
    /// inputs past `rev` (in common's history, asked of `common_src`), a
    /// later bump than `rev`: that branch is left as it is, never moved
    /// back, and the consumer waits for nobody, until that bump MR merges
    /// when green (`swl bump`'s).
    fn bump_branch_past(&self, c: &Consumer, rev: &str, common_src: &Path) -> Result<Option<Step>> {
        let refname = format!("refs/heads/{BUMP_BRANCH}");
        let remote_tip = git(&c.source, &["ls-remote", &c.remote, &refname])?;
        let Some(tip) = remote_tip.split_whitespace().next() else {
            return Ok(None);
        };
        self.fetch_tip(c, tip)?;
        if is_ancestor(&c.source, tip, &c.head) {
            return Ok(None);
        }
        let Some(lock) = check::lock_at(&c.source, tip)? else {
            return Ok(None);
        };
        for i in &c.inputs {
            let Some(at) = locked_rev(&lock, &i.name) else {
                continue;
            };
            if at != rev && is_ancestor(common_src, rev, &at) {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{}: {BUMP_BRANCH} (at {}) moves {} to {}, past {}: a later bump, left \
                         as it is; its MR is open still, and merges when green (swl bump's){}",
                        c.name,
                        short(tip),
                        i.name,
                        short(&at),
                        short(rev),
                        self.lander.rerun_tail("; then")
                    ),
                )
                .map(Some);
            }
        }
        Ok(None)
    }

    fn nix(&self) -> Result<&Nix> {
        if self.nix.get().is_none() {
            let _ = self.nix.set(Nix::find()?);
        }
        Ok(self.nix.get().expect("set above"))
    }

    fn report(&self) -> &Report {
        &self.lander.report
    }

    /// The hint a stop message of the bump itself ends with, `{lead}
    /// rerun {CMD}` (`lead` as the message reads: `";"`, `", then"`, `""`
    /// after a colon); nothing under a follow run
    /// ([`land::Options::follow`]), whose loop reruns the bump on its own,
    /// so that its rows say nothing to rerun.
    fn rerun_tail(&self, lead: &str) -> String {
        match self.opts.land.follow {
            true => String::new(),
            false => format!("{lead} rerun {CMD}"),
        }
    }

    /// Steps 1 and 2: common bumped, promoted to `promoted` and in the
    /// declared sources.
    fn common(
        &self,
        promoted: &str,
        mirrors: &BTreeSet<String>,
        view: &mut View,
    ) -> Result<Common> {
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
        let which = format!("{COMMON_REPO} {master}");
        self.report().section_also("common", &[&which]);
        self.fetcher.fetch(src, &remote)?;
        let tracking = |b: &str| {
            rev_parse(src, &format!("refs/remotes/{remote}/{b}")).ok_or_else(|| {
                anyhow!(
                    "{COMMON_REPO}: {remote}/{b} is not known in {}",
                    src.display()
                )
            })
        };
        let head = tracking(master)?;
        let current = tracking(promoted)?;
        tracing::debug!(%head, %current, "common's master and its promoted branch");
        if !is_ancestor(src, &current, &head) {
            return Ok(Common::Stopped(self.part_stop(
                &mut view.promotion,
                PartStage::Opened,
                stop(
                    Waits::Owner,
                    format!(
                        "common: {promoted} at {} has commits that {master} at {} does not; swl \
                         bump moves {promoted} by fast-forward only",
                        short(&current),
                        short(&head)
                    ),
                )?,
            )));
        }
        let unpromoted = git(
            src,
            &["rev-list", "--reverse", &format!("{current}..{head}")],
        )?;
        let unpromoted: Vec<&str> = unpromoted.lines().collect();
        let mut foreign = Vec::new();
        for c in &unpromoted {
            if !own_commit(src, c, COMMON_SUBJECT)? {
                foreign.push(git(src, &["log", "-1", "--format=%h %s", c])?);
            }
        }
        if !foreign.is_empty() {
            return Ok(Common::Stopped(self.part_stop(
                &mut view.promotion,
                PartStage::Opened,
                stop(
                    Waits::Owner,
                    format!(
                        "common: {master} at {} has {} commit(s) not promoted to {promoted} that \
                         are not swl bump's ({}); promote them first (swl promote {head}){}",
                        short(&head),
                        foreign.len(),
                        foreign.join("; "),
                        self.rerun_tail(", then"),
                    ),
                )?,
            )));
        }
        let target = if !unpromoted.is_empty() {
            // An earlier run relocked master: this one only promotes it.
            view.relock.set(PartStage::Done, "");
            self.report().step(format!(
                "common: {master} at {} has swl bump's commit, not promoted to {promoted} yet",
                short(&head)
            ));
            head
        } else {
            match self.bump_common(src, &remote, master, &head, promoted, mirrors)? {
                Ok(target) => {
                    view.relock.set(PartStage::Done, "");
                    target
                }
                // A dry run would relock: in play, nothing done.
                Err(Step::Planned(then)) => {
                    view.relock.set(PartStage::Running, "");
                    return Ok(Common::Stopped(Step::Planned(then)));
                }
                Err(step) => {
                    return Ok(Common::Stopped(self.part_stop(
                        &mut view.relock,
                        PartStage::Running,
                        step,
                    )));
                }
            }
        };
        if target != current {
            match self
                .lander
                .promote(&which, COMMON_REPO, &target, promoted)?
            {
                Step::Progress => self.report().outcome(
                    Tone::Good,
                    format!("common: promoted {promoted} to {}", short(&target)),
                ),
                step => {
                    return Ok(Common::Stopped(self.part_stop(
                        &mut view.promotion,
                        PartStage::Opened,
                        step,
                    )));
                }
            }
        }
        for url in mirrors {
            match self.lander.mirror(&which, url, promoted, &target)? {
                Step::Done => {}
                // Waiting for nobody, for the declared source: the
                // promotion's CI.
                step => {
                    let stage = match &step {
                        Step::Stop(Waits::Nobody, _) => PartStage::CiPending,
                        _ => PartStage::Opened,
                    };
                    return Ok(Common::Stopped(self.part_stop(
                        &mut view.promotion,
                        stage,
                        step,
                    )));
                }
            }
        }
        view.promotion.set(PartStage::Merged, "");
        Ok(Common::Ready(target))
    }

    /// The step of the part `p`, stopped as `step`: at `stage`, its
    /// message, waiting for whom the step waits for — a stop is no failure,
    /// which only an error is.
    fn part_stop(&self, p: &mut Part, stage: PartStage, step: Step) -> Step {
        if let Step::Stop(waits, msg) = &step {
            p.stopped(stage, *waits, msg.clone());
        }
        step
    }

    /// Records the bump MR `number` of the consumer `name` as this run saw
    /// it, `merged` by it ([`Part::consumer`]).
    fn saw_bump_mr(&self, name: &str, number: u64, merged: bool) {
        self.bump_mrs
            .borrow_mut()
            .insert(name.to_string(), BumpMr { number, merged });
    }

    /// Step 1 on common's master at `head`: the forward moves relocked,
    /// committed and pushed; the new master, or `head` with nothing to bump.
    fn bump_common(
        &self,
        src: &Path,
        remote: &str,
        master: &str,
        head: &str,
        promoted: &str,
        mirrors: &BTreeSet<String>,
    ) -> Result<Result<String, Step>> {
        let Some(old) = check::lock_at(src, head)? else {
            bail!("{COMMON_REPO} has no flake.lock at {}", short(head));
        };
        let plans = plan_inputs(&old, self.history)?;
        report_plan(self.report(), &plans);
        let moves: Vec<(String, Value, String)> = plans
            .iter()
            .filter_map(|p| match &p.judged {
                Judged::Forward(new) => Some((p.name.clone(), p.locked.clone(), new.clone())),
                _ => None,
            })
            .collect();
        if moves.is_empty() {
            self.report()
                .step(format!("common: nothing to bump at {}", short(head)));
            return Ok(Ok(head.to_string()));
        }
        let names: Vec<&str> = moves.iter().map(|(n, _, _)| n.as_str()).collect();
        let subject = format!("{COMMON_SUBJECT}{}", names.join(", "));
        let checked = if self.opts.check {
            ", checked with nix flake check --no-build,"
        } else {
            ""
        };
        let what = format!(
            "relock {} on {master} at {}{checked} commit {subject:?} and push it to {remote}'s \
             {master} (fast-forward)",
            names.join(", "),
            short(head)
        );
        if !self.lander.act("push common", &what)? {
            let then = format!(
                "promote {promoted}{}",
                if mirrors.is_empty() {
                    ""
                } else {
                    ", wait for its declared source"
                }
            );
            return Ok(Err(Step::Planned(then)));
        }
        let nix = self.nix()?;
        let scratch = Scratch::new(src, COMMON_REPO, head)?;
        let bytes = relock(nix, &scratch.dir, &old, &moves)?;
        let body: String = plans
            .iter()
            .filter_map(|p| match &p.judged {
                Judged::Forward(new) => Some(format!(
                    "{}: {} -> {} ({})\n",
                    p.name,
                    short(&p.old),
                    short(new),
                    p.branch
                )),
                Judged::NotForward(new) => Some(format!(
                    "{}: left at {}: {} is not a forward move\n",
                    p.name,
                    short(&p.old),
                    short(new)
                )),
                _ => None,
            })
            .collect();
        let new_head = commit_lock(
            nix,
            &scratch.dir,
            &bytes,
            self.opts.check,
            &subject,
            body.trim_end(),
        )?;
        let refspec = format!("HEAD:refs/heads/{master}");
        match git(&scratch.dir, &["push", "--quiet", remote, &refspec]) {
            Ok(_) => {
                self.report().outcome(
                    Tone::Good,
                    format!("common: pushed {} to {master}: {subject}", short(&new_head)),
                );
                Ok(Ok(new_head))
            }
            Err(e) => match push_rejection(&format!("{e:#}")) {
                None => Err(e.context("pushing common's bump")),
                Some(Rejection::Moved) => Ok(Err(stop(
                    Waits::Nobody,
                    format!(
                        "common: {remote}'s {master} moved since it was fetched{}",
                        self.rerun_tail(";")
                    ),
                )?)),
                Some(Rejection::Refused(reason)) => Ok(Err(stop(
                    Waits::Owner,
                    format!(
                        "push common's bump to {master}{} git -C {} push {remote} \
                         {new_head}:refs/heads/{master} (the push was refused: {reason})",
                        match self.opts.land.follow {
                            true => " as the owner:".to_string(),
                            false => format!(": rerun {CMD} as the owner, or"),
                        },
                        src.display()
                    ),
                )?)),
            },
        }
    }

    /// The bump MRs (of [`BUMP_BRANCH`]) whose head is `sha`, by the forge's
    /// pull refs, newest first.
    fn mrs_at(&self, c: &Consumer, sha: &str) -> Result<Vec<PrInfo>> {
        let mut out = self.prs_at(c, sha)?;
        out.retain(|i| i.head_ref == BUMP_BRANCH);
        out.sort_by_key(|i| std::cmp::Reverse(i.number));
        Ok(out)
    }

    /// The consumer's MRs whose head is `sha`, by the forge's pull refs.
    fn prs_at(&self, c: &Consumer, sha: &str) -> Result<Vec<PrInfo>> {
        let refs = git(&c.source, &["ls-remote", &c.remote, "refs/pull/*/head"])?;
        let mut out = Vec::new();
        for (at, refname) in start::parse_ls_remote(&refs) {
            let n = refname
                .strip_prefix("refs/pull/")
                .and_then(|r| r.strip_suffix("/head"))
                .and_then(|n| n.parse::<u64>().ok());
            let (true, Some(n)) = (at == sha, n) else {
                continue;
            };
            if let Some(info) = self.reader.pr(&c.name, n)? {
                out.push(info);
            }
        }
        Ok(out)
    }

    /// When the consumer's base tip is swl bump's own commit, the bump MR at
    /// it that the forge shows merged (by its schedule, since an earlier
    /// run) has landed, whether or not common has moved on since, and
    /// [`Lander::cancel_landed_runs`] cancels the CI runs it left. Only for a
    /// consumer whose config lists workflows to cancel; a failure is a
    /// warning.
    fn cancel_landed_bump(&self, c: &Consumer) {
        if self.config.cancel_after_merge(&c.name).is_empty() {
            return;
        }
        let merged = own_commit(&c.source, &c.head, CONSUMER_SUBJECT).and_then(|own| match own {
            true => self.prs_at(c, &c.head),
            false => Ok(Vec::new()),
        });
        let merged = match merged {
            Ok(prs) => prs,
            Err(e) => {
                self.report().warn(format!(
                    "{}: the CI runs of its merged bump MR are not cancelled: {e:#}",
                    c.name
                ));
                return;
            }
        };
        for info in merged.iter().filter(|i| {
            matches!(i.state, PrState::Merged { .. })
                && i.base_ref.as_deref() == Some(c.branch.as_str())
        }) {
            let mr = MrRef::new(&c.name, info.number);
            self.report().introduce(&mr);
            self.lander
                .cancel_landed_runs(&mr.link(), &c.name, info.number, Some(&info.head_sha));
        }
    }

    /// Step 4 for one consumer: its bump MR to `targets`, pushed, opened and
    /// merged. When its base moved between the read and the push of the bump
    /// branch, or the opening of its MR ([`BaseMoved`]), nothing is pushed
    /// over it: the base is fetched and the step starts over, up to
    /// [`BASE_RESTARTS`] times, then waits for nobody.
    fn consumer(&self, first: &Consumer, targets: &Targets, common_src: &Path) -> Result<Step> {
        self.restarting(first, &|c| self.consumer_pass(c, targets, common_src))
    }

    /// `pass` on the consumer `first`, started over on its base read again
    /// when it moved before a write ([`BaseMoved`]), up to
    /// [`BASE_RESTARTS`] times; then it waits for nobody.
    fn restarting(
        &self,
        first: &Consumer,
        pass_on: &dyn Fn(&Consumer) -> Result<Step>,
    ) -> Result<Step> {
        let mut reread: Option<Consumer> = None;
        for pass in 0..=BASE_RESTARTS {
            let c = reread.as_ref().unwrap_or(first);
            let moved = match pass_on(c) {
                Err(e) => e.downcast::<BaseMoved>()?,
                done => return done,
            };
            let (name, base) = (&c.name, format!("{}/{}", c.remote, c.branch));
            let moved = format!("{name}: {base} at {} {moved}", short(&c.head));
            if pass == BASE_RESTARTS {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{moved}, {} times in this run{}",
                        pass + 1,
                        self.lander.rerun_tail(";")
                    ),
                );
            }
            self.report()
                .step(format!("{moved}: starting {name} over on it"));
            match self.reread(c)? {
                Some(next) => reread = Some(next),
                None => {
                    self.report().end(
                        Tone::Plain,
                        format!("{name}: {base} does not lock common now"),
                    );
                    return Ok(Step::Done);
                }
            }
        }
        unreachable!("the last pass returns")
    }

    /// The consumer `c` read again: its base branch fetched.
    fn reread(&self, c: &Consumer) -> Result<Option<Consumer>> {
        let (remote, branch) = (&c.remote, &c.branch);
        let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
        git(&c.source, &["fetch", "--quiet", remote, &refspec])?;
        consumer_of(
            self.config,
            &c.name,
            self.config.repo(&c.name)?,
            remote.clone(),
        )
    }

    /// A [`BaseMoved`] error when the consumer's base branch on the forge,
    /// asked by `ls-remote`, is not at the head read; `before` names the
    /// write that then is not done.
    fn base_unmoved(&self, c: &Consumer, before: impl Into<String>) -> Result<()> {
        let refname = format!("refs/heads/{}", c.branch);
        let at = git(&c.source, &["ls-remote", &c.remote, &refname])?;
        let now = at.split_whitespace().next().unwrap_or("");
        tracing::debug!(consumer = %c.name, read = %c.head, %now, "the base before a write");
        if now == c.head {
            return Ok(());
        }
        Err(BaseMoved {
            now: now.to_string(),
            before: before.into(),
        }
        .into())
    }

    /// Whether `c`'s input `input`, locked at `rev`, moves forward to `to`
    /// (`of` names it: `the promoted`), asked of `common_src`; when not, it is
    /// reported and left.
    fn moves_forward(
        &self,
        c: &Consumer,
        input: &str,
        rev: &str,
        to: &str,
        of: &str,
        common_src: &Path,
    ) -> bool {
        let name = &c.name;
        if git_ok(
            common_src,
            &["cat-file", "-e", &format!("{rev}^{{commit}}")],
        )
        .is_none()
        {
            self.report().warn(format!(
                "{name}: {input} locks {}, which {COMMON_REPO} does not have; not bumped",
                short(rev)
            ));
        } else if is_ancestor(common_src, to, rev) {
            self.report().warn(format!(
                "{name}: not bumped: {input} locks {}, which is ahead of {of} {}; left at {}",
                short(rev),
                short(to),
                short(rev)
            ));
        } else if !is_ancestor(common_src, rev, to) {
            self.report().warn(format!(
                "{name}: not bumped: {input} {} -> {} is not a forward move; left at {}",
                short(rev),
                short(to),
                short(rev)
            ));
        } else {
            return true;
        }
        false
    }

    /// What `c`'s bump MR moves to `targets`: its common inputs to the
    /// promoted rev, each running experiment's input to the head of its
    /// levelled branch, and the idle slot (declared at the promoted branch)
    /// to the promoted rev; forward moves only.
    fn plan_bump(&self, c: &Consumer, targets: &Targets, common_src: &Path) -> ConsumerBump {
        let name = &c.name;
        let mut out = ConsumerBump::default();
        for i in &c.inputs {
            let moves = i.rev != targets.rev
                && self.moves_forward(c, &i.name, &i.rev, targets.rev, "the promoted", common_src);
            if moves {
                out.moves
                    .push((i.name.clone(), i.locked.clone(), targets.rev.to_string()));
            }
            out.wanted.push((
                i.name.clone(),
                if moves { targets.rev } else { &i.rev }.to_string(),
            ));
        }
        for i in &c.next {
            let Some(branch) = i.branch.as_deref() else {
                continue;
            };
            let (to, why) = if branch == targets.promoted {
                (targets.rev.to_string(), "the idle slot".to_string())
            } else {
                match targets.levels.get(branch) {
                    Some(Level::Ready(head)) => (
                        head.clone(),
                        format!("the head of the running experiment {branch}, level with it"),
                    ),
                    Some(Level::Planned) => {
                        out.pending.push((i.name.clone(), branch.to_string()));
                        continue;
                    }
                    Some(Level::Stopped) => {
                        self.report().step(format!(
                            "{name}: {} stays at {}: {branch} is not level",
                            i.name,
                            short(&i.rev)
                        ));
                        out.wanted.push((i.name.clone(), i.rev.clone()));
                        continue;
                    }
                    None => {
                        out.wanted.push((i.name.clone(), i.rev.clone()));
                        continue;
                    }
                }
            };
            let of = format!("{branch}'s head");
            let moves = i.rev != to && self.moves_forward(c, &i.name, &i.rev, &to, &of, common_src);
            if i.rev == to {
                out.already.push(format!("{} at {}", i.name, short(&to)));
            }
            if moves {
                out.moves
                    .push((i.name.clone(), i.locked.clone(), to.clone()));
                out.next.push((i.name.clone(), to.clone(), why));
            }
            out.wanted
                .push((i.name.clone(), if moves { to } else { i.rev.clone() }));
        }
        out
    }

    /// One pass of [`Bumper::consumer`] on the base as read in `c`.
    fn consumer_pass(&self, c: &Consumer, targets: &Targets, common_src: &Path) -> Result<Step> {
        let _span = tracing::debug_span!("consumer", name = %c.name).entered();
        let name = &c.name;
        let target = targets.rev;
        self.cancel_landed_bump(c);
        let bump = self.plan_bump(c, targets, common_src);
        let moves = &bump.moves;
        let remote_tip = git(
            &c.source,
            &["ls-remote", &c.remote, &format!("refs/heads/{BUMP_BRANCH}")],
        )?;
        let tip = remote_tip.split_whitespace().next().map(str::to_string);
        if moves.is_empty() && bump.pending.is_empty() {
            let at = c.inputs.iter().all(|i| i.rev == target).then(|| {
                let mut at = format!("{name}: common is at {} already", short(target));
                for a in &bump.already {
                    at.push_str(&format!(", {a}"));
                }
                at
            });
            return match (at, &tip) {
                (Some(at), Some(tip)) => {
                    self.report().outcome(Tone::Good, at);
                    self.drop_unneeded(c, tip, target, common_src)
                }
                (None, Some(tip)) => self.drop_unneeded(c, tip, target, common_src),
                (Some(at), None) => {
                    self.report().end(Tone::Good, at);
                    Ok(Step::Done)
                }
                (None, None) => Ok(Step::Done),
            };
        }
        // The title starts with the promoted rev, as swl's own commit does
        // ([`own_commit`]); the description names only what moves.
        let common: Vec<&str> = moves
            .iter()
            .map(|(n, _, _)| n.as_str())
            .filter(|n| c.inputs.iter().any(|i| i.name == *n))
            .collect();
        let mut title = format!("{CONSUMER_SUBJECT}{}", short(target));
        let mut said = Vec::new();
        if !common.is_empty() {
            said.push(format!(
                "Moves {} to {}, the promoted {COMMON_REPO}.",
                common.join(", "),
                short(target)
            ));
        }
        for (input, rev, why) in &bump.next {
            title.push_str(&format!(", {input} to {}", short(rev)));
            said.push(format!("Moves {input} to {}, {why}.", short(rev)));
        }
        let body = format!(
            "{}\n\nOpened by `{}`, which updates `{BUMP_BRANCH}` (with a lease on the head it \
             read) while it has nothing but its own commit.",
            said.join(" "),
            self.lander.cmd
        );
        let mut mr = None;
        let mut up_to_date = false;
        if let Some(tip) = &tip {
            self.fetch_tip(c, tip)?;
            if let Some(why) = self.foreign_branch(c, tip)? {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{name}: {BUMP_BRANCH} at {} {why}; swl bump updates that branch only \
                         while it has nothing but its bump commit: delete it on the forge{}",
                        short(tip),
                        self.lander.rerun_tail(", then")
                    ),
                );
            }
            let lock = check::lock_at(&c.source, tip)?;
            up_to_date = bump.pending.is_empty()
                && git_ok(&c.source, &["rev-parse", &format!("{tip}^")]).as_deref()
                    == Some(c.head.as_str())
                && lock.is_some_and(|l| {
                    bump.wanted
                        .iter()
                        .all(|(n, rev)| locked_rev(&l, n).as_deref() == Some(rev.as_str()))
                });
            let mrs = self.mrs_at(c, tip)?;
            mr = mrs.iter().find(|i| i.state == PrState::Open).cloned();
            if let (true, None, Some(newest)) = (up_to_date, &mr, mrs.first())
                && newest.state == PrState::ClosedUnmerged
            {
                let mr = MrRef::new(name, newest.number);
                self.report().introduce(&mr);
                self.saw_bump_mr(name, newest.number, false);
                return stop(
                    Waits::Owner,
                    format!(
                        "{}, the bump MR of {BUMP_BRANCH} at {}, was closed without merging: \
                         reopen it, or delete {BUMP_BRANCH} on the forge for a new one{}",
                        mr.link(),
                        short(tip),
                        self.lander.rerun_tail("; then")
                    ),
                );
            }
        }
        tracing::debug!(?tip, up_to_date, mr = ?mr.as_ref().map(|m| m.number), "the bump branch");
        let mut head = tip.clone().unwrap_or_default();
        // Kept until the forge has the pushed head, for await_pull_head.
        let mut _scratch = None;
        if !up_to_date {
            let mut what: Vec<String> = Vec::new();
            if !common.is_empty() {
                what.push(format!("{} to {}", common.join(", "), short(target)));
            }
            for (input, rev, _) in &bump.next {
                what.push(format!("{input} to {}", short(rev)));
            }
            for (input, branch) in &bump.pending {
                what.push(format!("{input} to the levelled head of {branch}"));
            }
            let what = format!(
                "push {name}'s bump of {} as {}'s {BUMP_BRANCH}{}",
                what.join(", "),
                c.remote,
                match &tip {
                    Some(t) => format!(" (replacing its own commit {})", short(t)),
                    None => String::new(),
                }
            );
            // Keyed by the base too: a pass started over on a moved base
            // pushes anew.
            if !self
                .lander
                .act(&format!("push {name} on {}", c.head), &what)?
            {
                return Ok(Step::Planned(format!(
                    "{} the bump MR of {name} and merge it",
                    if mr.is_some() { "update" } else { "open" }
                )));
            }
            if !bump.pending.is_empty() {
                bail!("{name}: an experiment is not levelled yet, but this is no dry run");
            }
            let scratch = Scratch::new(&c.source, name, &c.head)?;
            head = self.build(c, &scratch, moves, &title)?;
            // The relock takes a while, and another bump may land meanwhile.
            self.base_unmoved(c, "pushing its bump")?;
            let lease = format!(
                "--force-with-lease=refs/heads/{BUMP_BRANCH}:{}",
                tip.as_deref().unwrap_or("")
            );
            let refspec = format!("HEAD:refs/heads/{BUMP_BRANCH}");
            if let Err(e) = git(
                &scratch.dir,
                &["push", "--quiet", &lease, &c.remote, &refspec],
            ) {
                return match push_rejection(&format!("{e:#}")) {
                    None => Err(e.context(format!("pushing {name}'s bump"))),
                    Some(Rejection::Moved) => stop(
                        Waits::Nobody,
                        format!(
                            "{name}: {BUMP_BRANCH} moved since it was read{}",
                            self.lander.rerun_tail(";")
                        ),
                    ),
                    Some(Rejection::Refused(reason)) => stop(
                        Waits::Owner,
                        format!("{name}: the push to {BUMP_BRANCH} was refused: {reason}"),
                    ),
                };
            }
            if let Some(info) = &mr {
                let mr = MrRef::new(name, info.number);
                self.report().introduce(&mr);
                self.saw_bump_mr(name, info.number, false);
                let which = mr.link();
                match self
                    .lander
                    .await_pull_head(&scratch.dir, &c.remote, &which, info.number)?
                {
                    Step::Progress => {}
                    step => return Ok(step),
                }
            }
            _scratch = Some(scratch);
        }
        // A pull ref that lags behind a push hides the MR: ask the list.
        if mr.is_none() {
            mr = self.reader.open_pr_from(name, &c.branch, BUMP_BRANCH)?;
        }
        let info = match mr {
            Some(info) => match self.reader.pr(name, info.number)? {
                Some(fresh) => fresh,
                None => bail!(
                    "{}: the forge does not show it any more",
                    MrRef::new(name, info.number).mention()
                ),
            },
            None => {
                self.base_unmoved(c, "opening its bump MR")?;
                let what = format!("open the bump MR {title:?} of {name}");
                if !self
                    .lander
                    .act(&format!("open {name} on {}", c.head), &what)?
                {
                    return Ok(Step::Planned(format!("merge the bump MR of {name}")));
                }
                self.writer
                    .create_pr(name, &c.branch, BUMP_BRANCH, &title, &body)?
            }
        };
        let mr = MrRef::new(name, info.number);
        self.report().introduce(&mr);
        self.saw_bump_mr(name, info.number, false);
        let which = mr.link();
        if info.head_sha != head {
            return stop(
                Waits::Nobody,
                format!(
                    "{which}: the forge has its head at {}, not {} yet{}",
                    short(&info.head_sha),
                    short(&head),
                    self.lander.rerun_tail(";")
                ),
            );
        }
        // Its title names the rev: a stale one means a stale description.
        if info.title != title
            && self.lander.act(
                &format!("title {which}"),
                &format!("retitle {which} {title:?} and update its description"),
            )?
        {
            self.writer.set_title(name, info.number, &title)?;
            self.writer.set_body(name, info.number, &body)?;
        }
        let rebase = match self.opts.land.follow {
            // The follow loop's rerun rebuilds the branch: the message says
            // nothing to rebase.
            true => String::new(),
            false => format!(
                "rerun {}, which rebuilds {BUMP_BRANCH} on {}",
                self.lander.rerun(),
                c.branch
            ),
        };
        match self.lander.merge(&which, name, &info, &rebase)? {
            Step::Progress => {
                self.report().end(
                    Tone::Good,
                    format!("{name}: common is at {}", short(target)),
                );
                self.saw_bump_mr(name, info.number, true);
                Ok(Step::Done)
            }
            step => Ok(step),
        }
    }

    /// Fetches the bump branch when its head `tip` is not known in the
    /// consumer's source.
    fn fetch_tip(&self, c: &Consumer, tip: &str) -> Result<()> {
        if rev_parse(&c.source, tip).is_none() {
            let refspec = format!("refs/heads/{BUMP_BRANCH}");
            git(&c.source, &["fetch", "--quiet", &c.remote, &refspec])?;
        }
        Ok(())
    }

    /// A consumer with nothing to bump to `target` whose bump branch is at
    /// `tip`: when the branch is swl bump's own (as [`Bumper::foreign_branch`]
    /// judges it for a rebuild) and moves common no further than the base
    /// locks it ([`Bumper::ahead_of_base`]), its open bump MR is closed, then
    /// the branch is deleted with a lease on `tip`. Anything else is left and
    /// reported; a branch that moves common further may be another run's
    /// newer bump, so it waits for nobody. A refused close or delete waits
    /// for the owner.
    fn drop_unneeded(
        &self,
        c: &Consumer,
        tip: &str,
        target: &str,
        common_src: &Path,
    ) -> Result<Step> {
        let name = &c.name;
        let unneeded = format!(
            "{name}: {BUMP_BRANCH} (at {}) is not needed any more",
            short(tip)
        );
        self.fetch_tip(c, tip)?;
        if let Some(why) = self.foreign_branch(c, tip)? {
            self.report().end(
                Tone::Warn,
                format!("{unneeded}, but it {why}; left as it is"),
            );
            return Ok(Step::Done);
        }
        if let Some((input, rev)) = self.ahead_of_base(c, tip, common_src)? {
            return stop(
                Waits::Nobody,
                format!(
                    "{name}: {BUMP_BRANCH} (at {}) moves {input} to {}, past {}, which this run \
                     bumps to: another run's newer bump, maybe; left as it is{}",
                    short(tip),
                    short(&rev),
                    short(target),
                    self.lander.rerun_tail(";")
                ),
            );
        }
        self.report().step(&unneeded);
        let mut open = self
            .mrs_at(c, tip)?
            .into_iter()
            .find(|i| i.state == PrState::Open);
        if open.is_none() {
            open = self.reader.open_pr_from(name, &c.branch, BUMP_BRANCH)?;
        }
        let delete = format!("delete {BUMP_BRANCH} on {}", c.remote);
        if let Some(info) = &open {
            let mr = MrRef::new(name, info.number);
            self.report().introduce(&mr);
            let which = mr.link();
            if info.head_sha != tip {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{which}: the forge has its head at {}, not {} yet{}",
                        short(&info.head_sha),
                        short(tip),
                        self.lander.rerun_tail(";")
                    ),
                );
            }
            // Only the consumer's own bump MR into its base is closed.
            if info.base_ref.as_deref() != Some(c.branch.as_str())
                || info.head_repo.as_deref().is_some_and(|r| r != slug(name))
            {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{which}, open at {BUMP_BRANCH}'s head {}, is not {name}'s bump MR into \
                         {} (it is from {} into {}): check it on the forge; {BUMP_BRANCH} is \
                         left",
                        short(tip),
                        c.branch,
                        info.head_repo.as_deref().unwrap_or("(unknown)"),
                        info.base_ref.as_deref().unwrap_or("(unknown)")
                    ),
                );
            }
            let what = format!("close {which}, the bump MR of {BUMP_BRANCH}");
            if !self.lander.act(&format!("close {which}"), &what)? {
                return Ok(Step::Planned(delete));
            }
            match self.writer.close_pr(name, info.number)? {
                CloseOutcome::Closed => {
                    self.report().outcome(Tone::Good, format!("closed {which}"))
                }
                CloseOutcome::Refused(why) => {
                    return stop(
                        Waits::Owner,
                        format!(
                            "close {} on the forge (the forge refused: {why}){}",
                            mr.mention(),
                            match self.opts.land.follow {
                                true => String::new(),
                                false => format!(
                                    "; then rerun {}, which deletes {BUMP_BRANCH}",
                                    self.lander.rerun()
                                ),
                            }
                        ),
                    );
                }
            }
        }
        let what = format!("{delete} (with a lease on {})", short(tip));
        if !self
            .lander
            .act(&format!("delete {name}'s {BUMP_BRANCH}"), &what)?
        {
            return Ok(Step::Planned(format!("{name} is done")));
        }
        let lease = format!("--force-with-lease=refs/heads/{BUMP_BRANCH}:{tip}");
        let refname = format!("refs/heads/{BUMP_BRANCH}");
        let push = ["push", "--quiet", &lease, "--delete", &c.remote, &refname];
        if let Err(e) = git(&c.source, &push) {
            return match push_rejection(&format!("{e:#}")) {
                None => Err(e.context(format!("deleting {name}'s {BUMP_BRANCH}"))),
                Some(Rejection::Moved) => stop(
                    Waits::Nobody,
                    format!(
                        "{name}: {BUMP_BRANCH} moved since it was read{}",
                        self.lander.rerun_tail(";")
                    ),
                ),
                Some(Rejection::Refused(reason)) => stop(
                    Waits::Owner,
                    format!(
                        "{name}: delete {BUMP_BRANCH}: git -C {} push --delete {} {BUMP_BRANCH} \
                         (the push was refused: {reason})",
                        c.source.display(),
                        c.remote
                    ),
                ),
            };
        }
        self.report()
            .end(Tone::Good, format!("{name}: deleted {BUMP_BRANCH}"));
        Ok(Step::Done)
    }

    /// A common input that the bump branch at `tip` locks at a rev that is
    /// neither the one the consumer's base locks nor one of its ancestors
    /// in common (asked of `common_src`, fetched by this run): its name and
    /// that rev. A branch that is in the base has none.
    fn ahead_of_base(
        &self,
        c: &Consumer,
        tip: &str,
        common_src: &Path,
    ) -> Result<Option<(String, String)>> {
        if is_ancestor(&c.source, tip, &c.head) {
            return Ok(None);
        }
        let Some(lock) = check::lock_at(&c.source, tip)? else {
            return Ok(None);
        };
        for i in c.inputs.iter().chain(&c.next) {
            let Some(rev) = locked_rev(&lock, &i.name) else {
                continue;
            };
            if rev != i.rev && !is_ancestor(common_src, &rev, &i.rev) {
                return Ok(Some((i.name.clone(), rev)));
            }
        }
        Ok(None)
    }

    /// Why the bump branch at `tip` is not swl bump's own, if it is not. It
    /// is when it is in the consumer's base, or when it is one own commit
    /// on a commit of the base that moves nothing in `flake.lock` but the
    /// common inputs (`lock_change::verify` against its parent's lock).
    fn foreign_branch(&self, c: &Consumer, tip: &str) -> Result<Option<String>> {
        if is_ancestor(&c.source, tip, &c.head) {
            return Ok(None);
        }
        let commits = git(&c.source, &["rev-list", &format!("{}..{tip}", c.head)])?;
        let parent = format!("{tip}^");
        if commits.lines().count() != 1
            || !own_commit(&c.source, tip, CONSUMER_SUBJECT)?
            || !is_ancestor(&c.source, &parent, &c.head)
        {
            return Ok(Some("has commits other than swl bump's own".into()));
        }
        let (Some(old), Some(new)) = (
            check::lock_at(&c.source, &parent)?,
            check::lock_at(&c.source, tip)?,
        ) else {
            return Ok(Some("has no flake.lock".into()));
        };
        let names: Vec<String> = c
            .inputs
            .iter()
            .chain(&c.next)
            .map(|i| i.name.clone())
            .collect();
        Ok(lock_change::verify(&old, &new, &names)
            .err()
            .map(|e| format!("has a commit that changes flake.lock beyond common ({e:#})")))
    }

    /// The bump commit in the scratch worktree of the consumer's base: its
    /// common inputs relocked to the target as `swl check` relocks, checked
    /// as `finalize` checks a landing; the new HEAD.
    fn build(
        &self,
        c: &Consumer,
        scratch: &Scratch,
        moves: &[(String, Value, String)],
        subject: &str,
    ) -> Result<String> {
        let nix = self.nix()?;
        let bytes = relock(nix, &scratch.dir, &c.lock, moves).context("relocking")?;
        let new: Value = serde_json::from_slice(&bytes)?;
        let decls = nix.declarations(&scratch.dir)?;
        pin_policy::check(&decls, &new, &|url| nix.parse_flake_ref(url))
            .context("the relocked flake.lock breaks the common pin policy")?;
        let body: String = moves
            .iter()
            .map(|(name, _, rev)| {
                let old = locked_rev(&c.lock, name).unwrap_or_default();
                format!("{name}: {} -> {}\n", short(&old), short(rev))
            })
            .collect();
        commit_lock(
            nix,
            &scratch.dir,
            &bytes,
            self.opts.check,
            subject,
            body.trim_end(),
        )
    }

    /// After the run: the open change MRs (not bump's own, nor a running
    /// experiment's common MR) of common and of `consumers` whose base moved
    /// `flake.lock` since their merge base, by whatever moved it (this run,
    /// an earlier one, a landing), from the forge's list of open MRs that
    /// `swl ls` reads; each with the command that refreshes it, but the
    /// lander's train MRs, which have none. What cannot be read is a
    /// warning: it does not change the run.
    fn refresh_hints(&self, consumers: &[Consumer], promoted: &str) {
        let report = self.report();
        report.section(REFRESH_SECTION);
        let (stale, unchecked) = self.stale_mrs(consumers, promoted);
        unchecked.iter().for_each(|w| report.warn(w));
        if let Some((last, rest)) = stale.split_last() {
            rest.iter().for_each(|l| report.step(l));
            report.end(Tone::Plain, last);
        }
        report.leave();
    }

    /// The lines of [`Bumper::refresh_hints`]: `<repo>#<n> (<branch>):
    /// <command>` per stale MR ([`TRAIN_MR_STALE`] for a train MR), and
    /// what was not checked, with why;
    /// `promoted` is the branch the consumers declare for common.
    fn stale_mrs(&self, consumers: &[Consumer], promoted: &str) -> (Vec<String>, Vec<String>) {
        let repos: Vec<&str> = std::iter::once(COMMON_REPO)
            .chain(consumers.iter().map(|c| c.name.as_str()))
            .collect();
        let listing = open_mrs::list(self.config, self.reader);
        let mut unchecked: Vec<String> = listing
            .unread
            .iter()
            .filter(|(repo, _)| repos.contains(&repo.as_str()))
            .map(|(repo, why)| format!("{repo}: its open MRs are not read ({why})"))
            .collect();
        let changes: Vec<OpenMr> = listing
            .mrs
            .into_iter()
            .filter(|m| repos.contains(&m.repo.as_str()) && !m.is_bump())
            .collect();
        if changes.is_empty() {
            return (Vec::new(), unchecked);
        }
        // A running experiment's common MR is not rebased: the consumers'
        // locks pin its revs, and `swl experiment promote` lands it.
        // So is one that a start branch starts.
        let bases = consumers.iter().map(|c| (c.name.as_str(), &c.lock));
        let mut experiments = RunningExperiments::of(self.config, bases, promoted);
        if let Err(e) = add_starting(
            self.config,
            consumers,
            &self.fetcher,
            promoted,
            &mut experiments,
        ) {
            unchecked.push(format!(
                "the consumers' start branches are not read ({e:#}): an MR of common they start \
                 may be listed"
            ));
        }
        let changes: Vec<OpenMr> = changes
            .into_iter()
            .filter(|m| experiments.of_mr(&m.repo, &m.info.head_ref).is_empty())
            .collect();
        let groups = open_mrs::groups(changes.clone());
        let names: Vec<String> = consumers.iter().map(|c| c.name.clone()).collect();
        let holders = self.holders();
        // Each repo's base tip, fetched once; `None` when it cannot be read,
        // which is warned of once.
        let mut tips: BTreeMap<String, Option<(String, String)>> = BTreeMap::new();
        let mut stale = Vec::new();
        for mr in &changes {
            let into_base = self
                .config
                .repo(&mr.repo)
                .is_ok_and(|rc| mr.info.base_ref.as_deref() == Some(base_branch(rc.base())));
            if !into_base {
                continue;
            }
            let tip = tips.entry(mr.repo.clone()).or_insert_with(|| {
                self.base_tip(&mr.repo)
                    .map_err(|e| {
                        unchecked.push(format!(
                            "{}: its base is not read ({e:#}); its open MRs are not checked",
                            mr.repo
                        ))
                    })
                    .ok()
            });
            let Some((remote, tip)) = tip else {
                continue;
            };
            match self.mr_base_lock_moved(mr, remote, tip) {
                Ok(false) => continue,
                Ok(true) => {}
                Err(e) => {
                    unchecked.push(format!("{}: not checked ({e:#})", mr.mr_ref().mention()));
                    continue;
                }
            }
            let how = match holders.iter().find(|(_, held)| held.holds(mr)) {
                _ if mr.is_train() => TRAIN_MR_STALE.to_string(),
                Some((name, _)) => format!("swl refresh --workspace {name}"),
                None => {
                    let from = groups
                        .iter()
                        .find(|g| g.mrs.contains(mr))
                        .and_then(|g| g.start_from(&names))
                        .map_or_else(|| mr.mr_ref(), |(from, _)| from.mr_ref());
                    let from = match from == mr.mr_ref() {
                        true => from.link(),
                        false => from.mention(),
                    };
                    format!("swl start --from {from}, then swl refresh")
                }
            };
            stale.push(format!(
                "{} ({}): {how}",
                mr.mr_ref().mention(),
                mr.info.head_ref
            ));
        }
        (stale, unchecked)
    }

    /// The remote of `repo`'s base and the base branch's tip there, fetched
    /// afresh: bump's merges move it.
    fn base_tip(&self, repo: &str) -> Result<(String, String)> {
        let rc = self.config.repo(repo)?;
        let (source, base) = (&rc.source, rc.base());
        let branch = base_branch(base);
        let Some(remote) = base_remote(source, base)? else {
            bail!("{base} names no remote of {}", source.display());
        };
        let tracking = format!("refs/remotes/{remote}/{branch}");
        let refspec = format!("+refs/heads/{branch}:{tracking}");
        git(source, &["fetch", "--quiet", &remote, &refspec])?;
        let tip = rev_parse(source, &tracking)
            .ok_or_else(|| anyhow!("{base} is not known in {}", source.display()))?;
        Ok((remote, tip))
    }

    /// Whether the base tip `tip` of the open MR `mr` moved `flake.lock`
    /// since its merge base with the MR's head, which is fetched by its pull
    /// ref from `remote` when the source lacks it.
    fn mr_base_lock_moved(&self, mr: &OpenMr, remote: &str, tip: &str) -> Result<bool> {
        let source = &self.config.repo(&mr.repo)?.source;
        let head = mr.info.head_sha.as_str();
        if rev_parse(source, head).is_none() {
            let pull = format!("refs/pull/{}/head", mr.info.number);
            let _ = git(source, &["fetch", "--quiet", remote, &pull]);
        }
        if rev_parse(source, head).is_none() {
            bail!("its head {} cannot be fetched from {remote}", short(head));
        }
        base_lock_moved(source, head, tip)
    }

    /// The local workspaces, by directory name, with the MRs each holds as
    /// `swl ls` tells them; none when they cannot be read.
    fn holders(&self) -> Vec<(String, Held)> {
        let dirs = match self.config.workspaces().and_then(|root| directories(&root)) {
            Ok(dirs) => dirs,
            Err(e) => {
                tracing::debug!(error = %format!("{e:#}"), "no workspaces hold an MR");
                return Vec::new();
            }
        };
        dirs.iter()
            .filter_map(|dir| {
                let ws = Workspace::scan(dir).ok()?;
                let mut held = Held::default();
                ls::hold(&ws, self.config, &mut held);
                let name = dir.file_name()?.to_string_lossy().into_owned();
                Some((name, held))
            })
            .collect()
    }

    fn run(&self) -> Result<(Ended, View)> {
        let common_rc = self.config.repo(COMMON_REPO)?;
        let consumers = consumers(self.config, &self.fetcher)?;
        let PromotionTarget {
            branch: promoted,
            mirrors,
        } = target_of(self.config, &consumers, CMD)?;
        let names: Vec<&str> = consumers.iter().map(|c| c.name.as_str()).collect();
        let bases = consumers.iter().map(|c| (c.name.as_str(), &c.lock));
        let running = RunningExperiments::of(self.config, bases, &promoted);
        let experiments: Vec<&str> = running.iter().map(|(b, _)| b.as_str()).collect();
        tracing::debug!(%promoted, ?mirrors, consumers = ?names, ?experiments, "what bump works on");
        let mut view = View::queued(&consumers, &experiments);
        let mut stops: Vec<(Waits, String)> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let mut planned = false;
        let target = match self.common(&promoted, &mirrors, &mut view)? {
            Common::Ready(target) => target,
            Common::Stopped(Step::Planned(then)) => {
                let level = match experiments.is_empty() {
                    true => String::new(),
                    false => format!("; then level {} with it", experiments.join(", ")),
                };
                land::planned(
                    self.report(),
                    &format!("{then}{level}; then the bump MRs of {}", names.join(", ")),
                );
                self.refresh_hints(&consumers, &promoted);
                view.summarize(&stops, &errors);
                return Ok((Ended::Planned, view));
            }
            Common::Stopped(Step::Stop(waits, msg)) => {
                land::say_waits(self.report(), waits, &msg);
                self.refresh_hints(&consumers, &promoted);
                stops.push((waits, msg));
                view.summarize(&stops, &errors);
                return Ok((self.end(stops, &errors), view));
            }
            Common::Stopped(step) => bail!("common stopped at an unexpected step: {step:?}"),
        };
        let mut levels = BTreeMap::new();
        for (branch, inputs) in running.iter() {
            let step = match self.level_experiment(&consumers, branch, inputs, &target) {
                Ok(Ok(head)) => {
                    levels.insert(branch.clone(), Level::Ready(head));
                    view.experiments
                        .iter_mut()
                        .find(|p| p.name == *branch)
                        .expect("queued above")
                        .set(PartStage::Done, "");
                    continue;
                }
                Ok(Err(step)) => step,
                Err(e) => match e.downcast_ref::<Repeated>() {
                    Some(r) => Step::Stop(Waits::Nobody, r.0.clone()),
                    None => {
                        tracing::debug!(%branch, "levelling the experiment failed: {e:#}");
                        errors.push(format!("{branch}: {e:#}"));
                        levels.insert(branch.clone(), Level::Stopped);
                        view.experiments
                            .iter_mut()
                            .find(|p| p.name == *branch)
                            .expect("queued above")
                            .set(PartStage::Failed, format!("{branch}: {e:#}"));
                        continue;
                    }
                },
            };
            tracing::debug!(%branch, ?step, "the experiment's step");
            if let Some(p) = view.experiments.iter_mut().find(|p| p.name == *branch) {
                // In play: a dry run would level it, or it waits for
                // someone (no failure, which only an error is).
                match &step {
                    Step::Stop(waits, msg) => p.stopped(PartStage::Running, *waits, msg.clone()),
                    _ => p.set(PartStage::Running, ""),
                }
            }
            let level = match step {
                Step::Planned(then) => {
                    land::planned(self.report(), &then);
                    planned = true;
                    Level::Planned
                }
                Step::Stop(waits, msg) => {
                    land::say_waits(self.report(), waits, &msg);
                    stops.push((waits, msg));
                    Level::Stopped
                }
                step => bail!("{branch}: levelling stopped at an unexpected step: {step:?}"),
            };
            levels.insert(branch.clone(), level);
        }
        let targets = Targets {
            rev: &target,
            promoted: &promoted,
            levels: &levels,
        };
        for c in &consumers {
            self.report().section(&c.name);
            let step = match self.consumer(c, &targets, &common_rc.source) {
                Err(e) => match e.downcast_ref::<Repeated>() {
                    Some(r) => Step::Stop(Waits::Nobody, r.0.clone()),
                    None => {
                        tracing::debug!(consumer = %c.name, "the consumer failed: {e:#}");
                        errors.push(format!("{}: {e:#}", c.name));
                        if let Some(p) = view.consumers.iter_mut().find(|p| p.name == c.name) {
                            p.set(PartStage::Failed, format!("{}: {e:#}", c.name));
                        }
                        continue;
                    }
                },
                Ok(step) => step,
            };
            tracing::debug!(consumer = %c.name, ?step, "the consumer's step");
            // Where its sub-row stands, from its bump MR as this pass saw
            // it and where the merge of that stopped.
            let mr = self.bump_mrs.borrow().get(&c.name).copied();
            let merge = mr.and_then(|m| self.lander.merge_stage(&c.name, m.number));
            let part = Part::consumer(&c.name, &step, mr, merge);
            match step {
                Step::Done | Step::Progress => {}
                Step::Planned(then) => {
                    land::planned(self.report(), &then);
                    planned = true;
                }
                Step::Stop(waits, msg) => {
                    land::say_waits(self.report(), waits, &msg);
                    stops.push((waits, msg));
                }
            }
            if let Some(p) = view.consumers.iter_mut().find(|p| p.name == c.name) {
                *p = part;
            }
        }
        self.refresh_hints(&consumers, &promoted);
        if stops.is_empty() && !planned && errors.is_empty() {
            let msg = if self.lander.wrote() {
                let level = match experiments.is_empty() {
                    true => String::new(),
                    false => format!("; {} level with it", experiments.join(", ")),
                };
                format!(
                    "done: {} lock common at {}{level}",
                    names.join(", "),
                    short(&target)
                )
            } else {
                "nothing to bump".to_string()
            };
            self.report().say(Tone::Good, msg);
            view.summarize(&stops, &errors);
            return Ok((Ended::Done, view));
        }
        if stops.is_empty() && errors.is_empty() {
            view.summarize(&stops, &errors);
            return Ok((Ended::Planned, view));
        }
        view.summarize(&stops, &errors);
        Ok((self.end(stops, &errors), view))
    }

    /// Step 3 for the running experiment of `branch`, which the consumers'
    /// `inputs` lock: [`Bumper::level`] with `target`, waited for in the
    /// declared sources of those inputs (the GitHub mirror).
    fn level_experiment(
        &self,
        consumers: &[Consumer],
        branch: &str,
        inputs: &[ExperimentInput],
        target: &str,
    ) -> Result<Result<String, Step>> {
        let mirrors: BTreeSet<String> = consumers
            .iter()
            .flat_map(|c| &c.next)
            .filter(|i| i.branch.as_deref() == Some(branch))
            .filter_map(|i| i.declared_source.clone())
            .collect();
        self.level(branch, inputs, target, &mirrors, true)
    }

    /// Says which consumers failed, after what each stopped item waits for
    /// and what a dry run planned, which close their sections. How the run
    /// ended: failed with a failure, else at the most urgent wait: the
    /// owner, anyone, then nobody (the first of those).
    fn end(&self, stops: Vec<(Waits, String)>, errors: &[String]) -> Ended {
        self.report().close();
        for e in errors {
            style::tell(CMD, Tone::Error, format!("error: {e}"));
        }
        if !errors.is_empty() {
            return Ended::Failed(errors.join("; "));
        }
        match stops.into_iter().min_by_key(|(w, _)| land::waits_code(*w)) {
            Some((waits, msg)) => Ended::Waits(waits, msg),
            None => Ended::Planned,
        }
    }
}

/// `swl bump`.
pub fn run(
    config: &Config,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    history: &dyn History,
    opts: &Options,
) -> Result<ExitCode> {
    let (ended, _) = bump(config, reader, writer, history, opts)?;
    Ok(ended.code(opts.land.dry_run))
}

/// [`run`], saying how it ended, with what the follow table shows of it
/// ([`View`]).
pub(crate) fn bump(
    config: &Config,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    history: &dyn History,
    opts: &Options,
) -> Result<(Ended, View)> {
    Bumper::new(CMD, config, reader, writer, history, opts).run()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, mr: Option<u64>, stage: PartStage) -> Part {
        Part {
            name: name.into(),
            mr,
            stage,
            waits: None,
            message: String::new(),
        }
    }

    #[test]
    fn a_consumers_stage_comes_from_its_bump_mr_and_where_its_merge_stopped() {
        let open = Some(BumpMr {
            number: 24,
            merged: false,
        });
        let merged = Some(BumpMr {
            number: 24,
            merged: true,
        });
        let at = |step: &Step, mr, merge| {
            let p = Part::consumer("c", step, mr, merge);
            (p.stage, p.waits, p.mr)
        };
        let stop = |waits| Step::Stop(waits, "a message".into());
        // Where the merge stopped, typed; the message has no say.
        assert_eq!(
            at(&stop(Waits::Nobody), open, Some(MergeStage::Scheduled)),
            (PartStage::Scheduled, Some(Waits::Nobody), Some(24))
        );
        assert_eq!(
            at(&stop(Waits::Nobody), open, Some(MergeStage::CiPending)),
            (PartStage::CiPending, Some(Waits::Nobody), Some(24))
        );
        assert_eq!(
            at(&stop(Waits::Anyone), open, Some(MergeStage::CiFailing)),
            (PartStage::Failed, Some(Waits::Anyone), Some(24))
        );
        // Waiting for the owner's approval, or anyone's fix: open, not
        // failed.
        assert_eq!(
            at(&stop(Waits::Owner), open, None),
            (PartStage::Opened, Some(Waits::Owner), Some(24))
        );
        assert_eq!(
            at(&stop(Waits::Anyone), open, None),
            (PartStage::Opened, Some(Waits::Anyone), Some(24))
        );
        // Stopped before it has a bump MR: in play still.
        assert_eq!(
            at(&stop(Waits::Owner), None, None),
            (PartStage::Running, Some(Waits::Owner), None)
        );
        // Through: merged by this run, its MR a link; done without one.
        assert_eq!(
            at(&Step::Done, merged, None),
            (PartStage::Merged, None, Some(24))
        );
        assert_eq!(at(&Step::Done, None, None), (PartStage::Done, None, None));
        // A dry run began nothing.
        assert_eq!(
            at(&Step::Planned("open it".into()), None, None),
            (PartStage::Queued, None, None)
        );
    }

    fn view(consumers: Vec<Part>) -> View {
        View {
            relock: part("common relock", None, PartStage::Done),
            promotion: part("common promotion", None, PartStage::Merged),
            experiments: Vec::new(),
            consumers,
            summary: String::new(),
        }
    }

    #[test]
    fn the_bumps_summary_counts_the_consumers_through_and_names_the_most_urgent_stop() {
        let mut v = view(vec![
            part("swan-lake", None, PartStage::Done),
            part("beaking-cove", Some(24), PartStage::Scheduled),
            part("nixos-config", Some(4), PartStage::Failed),
        ]);
        v.summarize(
            &[
                (
                    Waits::Nobody,
                    "beaking-cove#24 waits for CI, then it merges (merge when checks succeed)"
                        .into(),
                ),
                (
                    Waits::Owner,
                    "approve nixos-config#4 on the forge (no), then it merges".into(),
                ),
            ],
            &[],
        );
        assert_eq!(
            v.summary,
            "1/3 consumers merged; approve nixos-config#4 on the forge (no)"
        );
        v.summarize(
            &[(
                Waits::Nobody,
                "beaking-cove#24 waits for CI, then it merges (merge when checks succeed)".into(),
            )],
            &[],
        );
        assert_eq!(
            v.summary,
            "1/3 consumers merged; beaking-cove#24 waits for CI"
        );
        // An error is said whole, before any stop.
        v.summarize(&[], &["nixos-config: boom".into()]);
        assert_eq!(v.summary, "1/3 consumers merged; nixos-config: boom");
    }

    #[test]
    fn a_consumer_done_after_its_bump_mr_was_seen_shows_merged_with_its_link() {
        let before = view(vec![
            part("swan-lake", Some(7), PartStage::Scheduled),
            part("nixos-config", None, PartStage::Done),
            part("beaking-cove", Some(24), PartStage::CiPending),
        ]);
        let mut now = view(vec![
            part("swan-lake", None, PartStage::Done),
            part("nixos-config", None, PartStage::Done),
            part("beaking-cove", Some(24), PartStage::Scheduled),
        ]);
        now.carry_merged(&before);
        assert_eq!(
            now.consumers,
            [
                part("swan-lake", Some(7), PartStage::Merged),
                part("nixos-config", None, PartStage::Done),
                part("beaking-cove", Some(24), PartStage::Scheduled),
            ]
        );
    }
}
