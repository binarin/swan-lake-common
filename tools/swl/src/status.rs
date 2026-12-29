//! `swl status`: where one change stands. One row per checkout or MR, with
//! its stage, the next step and who it waits for; the local git facts as
//! detail lines below. From a workspace, or from a published consumer MR
//! (`--from <consumer>#<MR>`) without one.
//!
//! The stages, in order: `local`, `needs publish`, `pushed`, `MR open`, `CI`
//! (pending, failing, green), `merged`, `promoted`, `landing pushed`,
//! `landed`; aside, an open consumer MR whose change is in its base already
//! is `obsolete`, and common's MR of a running experiment (its branch locked
//! as `common-next…` by a consumer's base, [`RunningExperiments`]) is
//! `experiment`, which `swl experiment promote` lands, and an open MR into
//! another branch than the base is `stacked` ([`crate::stacked`]). Facts that cannot be
//! read make a row `unknown (<reason>)`, never an error. After the rows, the
//! change's consumers whose base locks common behind its promotion branch
//! ([`behind_promoted`]).

use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::{
    ancestry, behind_promoted,
    bump::{COMMON_REPO, promotion_target, running_experiments},
    check::lock_at,
    common_next::{self, CommonLocks},
    config::Config,
    env::shell_quote,
    experiment::{ExperimentInput, RunningExperiments, UnderExperiment},
    forge::{
        CiState, LOGIN_REJECTED, NOT_FOUND_WITHOUT_LOGIN, PrInfo, PrReader, PrState, StatusCheck,
        agit_mr_of, has_wip_title, pull_ref,
    },
    git::{behind, branch_record, force_pushed, git, git_ok, short, unpushed, valid_branch},
    lock::Lock,
    manifest::{Entry, MANIFEST_FILE, Manifest},
    mr_ref::MrRef,
    nix::Nix,
    pin_policy::is_next_name,
    stacked::{self, Stacked},
    start::{parse_from, parse_ls_remote, source_remote},
    style::{self, Tone},
    switched::{self, Common},
    tempdir::TempDir,
    workspace::{Checkout, Workspace},
    ws_add::{Fetcher, Worktree, base_remote, worktrees},
};

/// Who the next step waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waits {
    /// The repo owner: merging, promoting, landing.
    Owner,
    /// Whoever works on the change.
    Anyone,
    /// Nobody: CI, a mirror, or nothing left to do.
    Nobody,
}

impl fmt::Display for Waits {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Waits::Owner => "owner",
            Waits::Anyone => "anyone",
            Waits::Nobody => "nobody",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    Local,
    NeedsPublish,
    Pushed,
    MrOpen {
        draft: bool,
    },
    Ci(CiState),
    DoNotLand,
    Merged,
    Promoted,
    /// The landing commit is on the open consumer MR's branch.
    LandingPushed {
        ci_failing: bool,
    },
    Landed,
    /// A shared checkout at the locked rev or already in its base.
    NoMrNeeded(String),
    /// A consumer with nothing of its own yet.
    NoChange(String),
    /// A consumer checkout that is detached or on its base branch, at a
    /// commit of its base: it does not hold the change.
    NotAChange(String),
    /// A consumer whose open MR's change is in its base (named) already:
    /// [`change_in_base`].
    Obsolete(String),
    /// Common's MR of a running experiment: the consumers' inputs that lock
    /// its branch. `swl land` refuses it.
    Experiment(Vec<ExperimentInput>),
    /// A checkout whose branch's MR was force-pushed from elsewhere, all
    /// its commits from the remote ([`ForcePushed`]): `behind` when HEAD is
    /// in the MR's new head, else superseded by it.
    ForcePushed {
        behind: bool,
    },
    /// Its open MR merges into the named branch, not the base
    /// ([`crate::stacked`]): swl neither publishes nor lands it.
    Stacked(String),
    Unknown(String),
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Stage::Local => f.write_str("local"),
            Stage::NeedsPublish => f.write_str("needs publish"),
            Stage::Pushed => f.write_str("pushed"),
            Stage::MrOpen { draft: true } => f.write_str("MR open (draft)"),
            Stage::MrOpen { draft: false } => f.write_str("MR open"),
            Stage::DoNotLand => f.write_str("DO NOT LAND"),
            Stage::Ci(CiState::None) => f.write_str("CI pending (no status yet)"),
            Stage::Ci(CiState::Pending) => f.write_str("CI pending"),
            Stage::Ci(CiState::Failing(s)) => write!(f, "CI failing ({s})"),
            Stage::Ci(CiState::Green) => f.write_str("CI green"),
            Stage::Merged => f.write_str("merged"),
            Stage::Promoted => f.write_str("promoted"),
            Stage::LandingPushed { ci_failing: false } => f.write_str("landing pushed"),
            Stage::LandingPushed { ci_failing: true } => f.write_str("landing pushed, CI failing"),
            Stage::Landed => f.write_str("landed"),
            Stage::NoMrNeeded(why) => write!(f, "no MR needed ({why})"),
            Stage::NoChange(why) => write!(f, "no change ({why})"),
            Stage::NotAChange(why) => write!(f, "not a change ({why})"),
            Stage::Obsolete(base) => write!(f, "obsolete: its change is in {base}"),
            Stage::Experiment(inputs) => write!(
                f,
                "experiment ({})",
                inputs
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Stage::ForcePushed { behind: true } => f.write_str("MR force-pushed elsewhere; behind"),
            Stage::ForcePushed { behind: false } => {
                f.write_str("MR force-pushed elsewhere; superseded")
            }
            Stage::Stacked(onto) => write!(f, "MR stacked onto {onto}"),
            Stage::Unknown(why) => write!(f, "unknown ({why})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub stage: Stage,
    pub next: String,
    pub waits: Waits,
    /// A shared change the consumer can land now: promoted, and in the
    /// declared source as far as known.
    pub landable: bool,
    /// The next step is `swl refresh`: an open MR whose base moved
    /// `flake.lock` since the merge base, so its CI tested the old lock.
    pub base_lock_moved: bool,
}

fn verdict(stage: Stage, next: impl Into<String>, waits: Waits) -> Verdict {
    Verdict {
        stage,
        next: next.into(),
        waits,
        landable: false,
        base_lock_moved: false,
    }
}

/// `v` with `swl refresh` as its next step (anyone), for an open MR whose
/// base moved `flake.lock` since the merge base: its CI tested the old
/// lock, and the rebase reruns it.
fn refresh_first(v: Verdict) -> Verdict {
    Verdict {
        next: "swl refresh".to_string(),
        waits: Waits::Anyone,
        base_lock_moved: true,
        ..v
    }
}

/// The branch of a checkout against its remote's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteBranch {
    /// Not on the remote (or no remote, or detached).
    Missing,
    Same,
    /// The remote's is behind HEAD: unpushed commits.
    Behind,
    /// Diverged, or the remote's is ahead.
    Other,
}

/// The MR of a checkout's branch, force-pushed from elsewhere: the remote
/// commit that swl recorded the branch came from ([`branch_record`]) is not
/// in `<remote>/<branch>`, which HEAD does not contain either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForcePushed {
    /// The checkout, for the commands of the next step.
    pub checkout: String,
    pub branch: String,
    /// `<remote>/<branch>`.
    pub tracking: String,
    /// The recorded remote commit.
    pub recorded: String,
    /// The commits of its own: on no remote branch and not in the recorded
    /// commit ([`unpushed`]), as `<short sha> <subject>`.
    pub local: Vec<String>,
    /// HEAD is in `<remote>/<branch>`.
    pub behind: bool,
}

/// The checkout at `dir`, `checkout`, on `branch` at `head`, against its
/// remote's branch at `remote_head` (`state`): [`ForcePushed`] when its MR
/// was force-pushed from elsewhere. Read only: the record is not written.
fn force_pushed_facts(
    dir: &Path,
    checkout: &str,
    remote: Option<&str>,
    branch: Option<&str>,
    head: &str,
    remote_head: Option<&str>,
    state: RemoteBranch,
) -> Result<Option<ForcePushed>> {
    let (RemoteBranch::Other, Some(r), Some(b), Some(rh)) = (state, remote, branch, remote_head)
    else {
        return Ok(None);
    };
    let Some(recorded) = branch_record(dir, b) else {
        return Ok(None);
    };
    if !force_pushed(dir, &recorded, rh) {
        return Ok(None);
    }
    let local = unpushed(
        dir,
        "HEAD",
        Some(r),
        Some(&format!("refs/remotes/{r}/{b}")),
        Some(&recorded),
    )?;
    Ok(Some(ForcePushed {
        checkout: checkout.to_string(),
        branch: b.to_string(),
        tracking: format!("{r}/{b}"),
        recorded,
        local,
        behind: ancestor(dir, head, rh) == Ok(true),
    }))
}

/// The verdict of a checkout whose MR was force-pushed from elsewhere: with
/// no commits of its own, moved to the MR head (a fast-forward when it is
/// behind it); with some, rebased onto it from the recorded commit, then
/// published by `swl publish <consumer>`.
fn force_pushed_verdict(fp: &ForcePushed, consumer: &str) -> Verdict {
    let ForcePushed {
        checkout,
        branch,
        tracking,
        recorded,
        local,
        behind,
    } = fp;
    if !local.is_empty() {
        return verdict(
            Stage::NeedsPublish,
            format!(
                "its MR was force-pushed elsewhere: git -C {checkout} rebase --onto {tracking} {} \
                 {branch}, then swl publish {consumer}",
                short(recorded)
            ),
            Waits::Anyone,
        );
    }
    let next = if *behind {
        format!("git -C {checkout} merge --ff-only {tracking}")
    } else {
        format!("git -C {checkout} reset --keep {tracking}")
    };
    verdict(Stage::ForcePushed { behind: *behind }, next, Waits::Anyone)
}

/// Whether a merged MR's merge commit is in what the consumer's flake.nix
/// declares for the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Promotion {
    /// The declared branch, e.g. `swan-lake-current`; the base branch when
    /// the input names none.
    pub branch: String,
    /// On the forge: in `<remote>/<branch>`.
    pub on_forge: Result<bool, String>,
    /// The declared source (e.g. the GitHub mirror) and whether it has it;
    /// `None` when not checked.
    pub declared_source: Option<(String, Result<bool, String>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MrRead {
    /// The forge could not be asked.
    Error(String),
    /// A 404: why, for this reader.
    NotFound(String),
    Open {
        info: PrInfo,
        ci: Result<Option<CiState>, String>,
        /// Failing CI whose every failing job is a matrix entry that builds
        /// what its merge base builds ([`crate::inherited_failure`]): those
        /// entries. Only `swl status` reads it.
        inherited: Option<Vec<String>>,
    },
    /// Merged; the promotion is read for shared repos only.
    Merged {
        merge_commit: String,
        /// Its head branch, as the forge says: `refs/pull/N/head` once the
        /// branch is gone.
        head_ref: String,
        promotion: Option<Promotion>,
    },
    Closed {
        info: PrInfo,
    },
}

impl MrRead {
    fn unmerged_info(&self) -> Option<&PrInfo> {
        match self {
            Self::Open { info, .. } | Self::Closed { info } => Some(info),
            _ => None,
        }
    }
}

/// The MR a row follows.
// A few per run, matched by reference everywhere: boxing the read would only
// add indirection.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MrFacts {
    /// No swl.toml entry (shared) or pull ref (consumer) names one.
    None,
    /// Not looked up, and why.
    NotLookedUp(String),
    /// The consumers' swl.toml entries name different MRs.
    Conflict(Vec<u64>),
    Read {
        number: u64,
        read: MrRead,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFacts {
    pub repo: String,
    /// The base, e.g. `origin/master`.
    pub base: String,
    pub branch: Option<String>,
    /// Uncommitted changes to tracked files.
    pub dirty: bool,
    pub head_in_base: bool,
    /// HEAD is the rev, or in the history of the rev, that every consumer
    /// overriding it locks.
    pub in_locked: bool,
    pub remote: RemoteBranch,
    /// Its branch's MR was force-pushed from elsewhere.
    pub force_pushed: Option<ForcePushed>,
    /// The consumers that override it.
    pub consumers: Vec<String>,
    /// Consumers that use a changed HEAD without a swl.toml entry for it.
    pub missing_entry: Vec<String>,
    pub mr: MrFacts,
    /// HEAD is behind the base, which moved flake.lock since their merge
    /// base: an open MR's CI tested the old lock.
    pub base_lock_moved: bool,
    /// Detached: the workspace's branch, to switch to.
    pub workspace_branch: Option<WorkspaceBranch>,
    /// Its open MR, the entry's or its branch's, merges into another
    /// branch than the base.
    pub stacked: Option<Stacked>,
}

/// A stacked MR's verdict: the person who stacked it unstacks it.
fn stacked_verdict(s: &Stacked) -> Verdict {
    verdict(Stage::Stacked(s.onto.clone()), s.next(), Waits::Anyone)
}

/// The workspace's branch ([`Workspace::branch`]) as the source of a
/// checkout that is not on a topic branch has it, for the step that puts
/// the checkout on it ([`switch_to_branch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceBranch {
    pub name: String,
    /// The checkout's directory, which the step names.
    pub dir: PathBuf,
    /// The source has a local branch of that name.
    pub local: bool,
    /// The remote the base names, if any.
    pub remote: Option<String>,
    /// That remote has the branch, as its fetched refs say.
    pub on_remote: bool,
    /// Another worktree of the source has the branch checked out, so that
    /// `git switch` to it fails.
    pub held_by: Option<Worktree>,
    /// HEAD has commits on neither the branch (the local one, else the
    /// remote's) nor the base, which a switch to it leaves behind.
    pub left_behind: bool,
}

/// The step that puts a checkout that is not on a topic branch on the
/// workspace's branch `b`, saying whether the base's remote has it: `git -C
/// <dir> switch <branch>` for a local branch, `switch --track
/// <remote>/<branch>` for the remote's alone, `switch -c <branch>` for a
/// new one; with the commits a switch to an existing branch leaves behind.
/// When another worktree holds the branch, where it is instead.
pub fn switch_to_branch(base: &str, b: &WorkspaceBranch) -> String {
    let dir = shell_quote(b.dir.as_os_str());
    let name = &b.name;
    let quoted = shell_quote(name.as_ref());
    if let Some(w) = &b.held_by {
        let at = shell_quote(w.path.as_os_str());
        if w.prunable {
            return format!(
                "{name} is held by the worktree {at}, whose directory is gone: git -C {dir} \
                 worktree prune frees it; then rerun swl status"
            );
        }
        return format!(
            "{name} is checked out at {at}: move the change there, or give this checkout a \
             branch of its own (git -C {dir} switch -c <branch>)"
        );
    }
    let on_remote = b.remote.as_deref().filter(|_| b.on_remote);
    let (command, remark) = match (b.local, on_remote) {
        (true, Some(r)) => (format!("switch {quoted}"), format!("{r} has {name} too")),
        (true, None) => (
            format!("switch {quoted}"),
            b.remote.as_ref().map_or("a local branch".to_string(), |r| {
                format!("{name} is not on {r}")
            }),
        ),
        (false, Some(r)) => (
            format!(
                "switch --track {}",
                shell_quote(format!("{r}/{name}").as_ref())
            ),
            format!("{r} has {name}"),
        ),
        (false, None) => (
            format!("switch -c {quoted}"),
            b.remote.as_ref().map_or("a new branch".to_string(), |r| {
                format!("a new branch: {name} is not on {r}")
            }),
        ),
    };
    let left_behind = if b.left_behind && (b.local || on_remote.is_some()) {
        format!(
            "; HEAD's commits on neither {name} nor {base} stay behind: cherry-pick them onto it"
        )
    } else {
        String::new()
    };
    format!("git -C {dir} {command} ({remark}{left_behind})")
}

/// The workspace's branch `name` as the source of the checkout at `dir`,
/// with the base `base` and its remote `remote`, has it; `None` without a
/// branch, or for a name that is no valid branch.
fn workspace_branch_at(
    dir: &Path,
    name: Option<&str>,
    base: &str,
    remote: Option<&str>,
) -> Option<WorkspaceBranch> {
    let name = name.filter(|b| valid_branch(b))?;
    let local = format!("refs/heads/{name}");
    let theirs = remote.map(|r| format!("refs/remotes/{r}/{name}"));
    let local_exists = rev(dir, &local).is_some();
    let on_remote = theirs.as_deref().is_some_and(|t| rev(dir, t).is_some());
    let target = if local_exists {
        Some(local.as_str())
    } else {
        theirs.as_deref().filter(|_| on_remote)
    };
    // Unknown counts as left behind.
    let left_behind = target.is_some_and(|t| {
        git_ok(dir, &["rev-list", "--count", "HEAD", "--not", t, base]).is_none_or(|n| n != "0")
    });
    let here = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let held_by = worktrees(dir).ok().and_then(|all| {
        all.into_iter().find(|w| {
            w.branch.as_deref() == Some(name)
                && w.path.canonicalize().unwrap_or_else(|_| w.path.clone()) != here
        })
    });
    Some(WorkspaceBranch {
        name: name.to_string(),
        dir: dir.to_path_buf(),
        local: local_exists,
        remote: remote.map(str::to_string),
        on_remote,
        held_by,
        left_behind,
    })
}

fn open_verdict(
    which: &str,
    info: &PrInfo,
    ci: &Result<Option<CiState>, String>,
    inherited: Option<&[String]>,
    consumer: &str,
) -> Verdict {
    if info.draft && !has_wip_title(info) {
        return verdict(
            Stage::MrOpen { draft: true },
            format!("mark {which} ready"),
            Waits::Anyone,
        );
    }
    // A `WIP:` draft is the owner's to land: the lander marks it ready as it
    // boards. Its stage stays a draft's.
    let wip = info.draft;
    let stage = |ci: Stage| match wip {
        true => Stage::MrOpen { draft: true },
        false => ci,
    };
    match ci {
        Ok(Some(CiState::Green)) => verdict(
            stage(Stage::Ci(CiState::Green)),
            match wip {
                true => "swl land".to_string(),
                false => format!("merge {which}"),
            },
            Waits::Owner,
        ),
        Ok(Some(CiState::Failing(s))) => verdict(
            stage(Stage::Ci(CiState::Failing(s.clone()))),
            match inherited {
                Some(entries) => inherited_step(entries),
                None => format!("fix it, then swl publish {consumer}"),
            },
            Waits::Anyone,
        ),
        Ok(Some(state)) => verdict(
            stage(Stage::Ci(state.clone())),
            match wip {
                true => "wait for CI",
                false => "wait for CI, or request merge when checks succeed",
            },
            Waits::Nobody,
        ),
        Ok(None) | Err(_) => verdict(Stage::MrOpen { draft: wip }, "wait for CI", Waits::Nobody),
    }
}

/// The step for failing CI that its base has too: the rebase onto the base
/// that fixed it, or will.
fn inherited_step(entries: &[String]) -> String {
    format!(
        "CI failing in {}, same build as at its base (not this MR): swl refresh",
        entries.join(", ")
    )
}

/// Common as a consumer whose MR merged: landed once promoted and in the
/// declared sources (once promoted, when none is declared), else as a
/// merged shared MR; unknown when its promotion target cannot be read.
fn consumer_promotion_verdict(p: &ConsumerPromotion) -> Verdict {
    let promotion = match &p.promotion {
        Ok(promotion) => promotion,
        Err(e) => return error_verdict(e),
    };
    match (&promotion.on_forge, &promotion.declared_source) {
        (Ok(true), Some((_, Ok(true)))) => verdict(Stage::Landed, "-", Waits::Nobody),
        (Ok(true), None) if p.mirrors.is_empty() => verdict(Stage::Landed, "-", Waits::Nobody),
        _ => merged_verdict(promotion),
    }
}

fn merged_verdict(p: &Promotion) -> Verdict {
    match (&p.on_forge, &p.declared_source) {
        (Ok(true), Some((url, Ok(false)))) => verdict(
            Stage::Promoted,
            format!("wait for {url} to have it"),
            Waits::Nobody,
        ),
        (Ok(true), _) => Verdict {
            landable: true,
            ..verdict(Stage::Promoted, "swl land", Waits::Owner)
        },
        (Ok(false), _) => verdict(Stage::Merged, format!("promote {}", p.branch), Waits::Owner),
        (Err(e), _) => verdict(
            Stage::Merged,
            format!("promote {} (unknown whether done: {e})", p.branch),
            Waits::Owner,
        ),
    }
}

/// A forge read that failed: a rejected fj login is for the user to renew.
fn error_verdict(e: &str) -> Verdict {
    if e == LOGIN_REJECTED {
        verdict(
            Stage::Unknown(e.to_string()),
            "fj auth login",
            Waits::Anyone,
        )
    } else {
        verdict(
            Stage::Unknown(e.to_string()),
            "rerun swl status",
            Waits::Nobody,
        )
    }
}

/// Common's MR of a running experiment, run by `inputs`: `swl experiment
/// promote` lands it, when the owner promotes it; not `publish` or `land`.
fn experiment_verdict(inputs: Vec<ExperimentInput>) -> Verdict {
    verdict(
        Stage::Experiment(inputs),
        "swl experiment promote",
        Waits::Owner,
    )
}

/// The head branch of an open or merged MR.
fn mr_head_ref(read: &MrRead) -> Option<&str> {
    match read {
        MrRead::Open { info, .. } => Some(&info.head_ref),
        MrRead::Merged { head_ref, .. } => Some(head_ref),
        _ => None,
    }
}

/// What [`experiment_detail`] says after the MR or branch.
const RUNNING_EXPERIMENT: &str = " is the running experiment ";

/// What [`experiment_detail`] says before the `swl start` that joins it.
const JOIN_EXPERIMENT: &str = "; to build or inspect it: ";

/// The next step of a checkout with local work on a running experiment's
/// branch, or a branch made from one ([`local_work_detail`]).
const FIX_ON_MASTER_NEXT: &str = "fix it on master instead (swl publish refuses local work on an \
                                  experiment)";

/// The detail line of a checkout with local work (`branch`, `dirty`) on a
/// running experiment: what it has, and that it belongs on master.
fn local_work_detail(under: &UnderExperiment, branch: Option<&str>, dirty: bool) -> String {
    format!(
        "{}: local work on an experiment, which swl publish refuses; fix it on master instead",
        under.local_work(branch, dirty)
    )
}

/// The verdict of a checkout with local work on a running experiment.
fn local_work_verdict(inputs: Vec<ExperimentInput>) -> Verdict {
    Verdict {
        next: FIX_ON_MASTER_NEXT.to_string(),
        waits: Waits::Anyone,
        ..experiment_verdict(inputs)
    }
}

/// The detail line of common's MR (`which`, `<repo>#<n>`) or branch
/// (`the branch <branch>`) of a running experiment. For its MR (`mr`),
/// when a consumer's base locks it, also the `swl start` that joins it.
fn experiment_detail(which: &str, mr: Option<&MrRef>, inputs: &[ExperimentInput]) -> String {
    let mut line = format!(
        "{which}{RUNNING_EXPERIMENT}{}: swl experiment promote lands it, not swl land",
        inputs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    if let Some(mr) = mr.filter(|_| inputs.iter().any(|i| !i.starting)) {
        line.push_str(&format!("{JOIN_EXPERIMENT}swl start {}", mr.link()));
    }
    line
}

fn title_hold(which: &str, info: &PrInfo) -> Option<Verdict> {
    info.landing_hold(which)
        .map(|why| verdict(Stage::DoNotLand, why, Waits::Anyone))
}

fn mr_hold(which: &str, read: &MrRead) -> Option<Verdict> {
    title_hold(which, read.unmerged_info()?)
}

fn own_hold(repo: &str, mr: &MrFacts) -> Option<Verdict> {
    match mr {
        MrFacts::Read { number, read } => mr_hold(&MrRef::new(repo, *number).link(), read),
        _ => None,
    }
}

pub(crate) fn landing_hold(rows: &[Row]) -> Option<&str> {
    rows.iter()
        .find(|row| row.verdict.stage == Stage::DoNotLand)
        .map(|row| row.verdict.next.as_str())
}

/// The stage of an MR alone, as far as the forge says.
fn mr_verdict(which: &str, read: &MrRead, consumer: &str) -> Verdict {
    if let Some(hold) = mr_hold(which, read) {
        return hold;
    }
    match read {
        MrRead::Error(e) => error_verdict(e),
        MrRead::NotFound(why) => verdict(
            Stage::Unknown(why.clone()),
            format!("check {which} on the forge"),
            Waits::Anyone,
        ),
        MrRead::Open {
            info,
            ci,
            inherited,
        } => open_verdict(which, info, ci, inherited.as_deref(), consumer),
        MrRead::Merged {
            promotion: Some(p), ..
        } => merged_verdict(p),
        MrRead::Merged { .. } => verdict(Stage::Merged, "-", Waits::Nobody),
        MrRead::Closed { .. } => verdict(
            Stage::NeedsPublish,
            format!("reopen {which}, or swl publish {consumer} for a new MR"),
            Waits::Anyone,
        ),
    }
}

pub fn shared_verdict(f: &SharedFacts) -> Verdict {
    if let Some(hold) = own_hold(&f.repo, &f.mr) {
        return hold;
    }
    let consumer = f.consumers.first().map_or("<consumer>", String::as_str);
    let publish = |c: &str| {
        verdict(
            Stage::NeedsPublish,
            format!("swl publish {c}"),
            Waits::Anyone,
        )
    };
    if let MrFacts::Read {
        number,
        read: read @ MrRead::Merged { .. },
    } = &f.mr
    {
        return mr_verdict(&MrRef::new(&f.repo, *number).link(), read, consumer);
    }
    if f.mr == MrFacts::None {
        if f.dirty && (f.in_locked || f.head_in_base) {
            return verdict(
                Stage::Local,
                format!("commit the changes, then swl publish {consumer}"),
                Waits::Anyone,
            );
        }
        if f.in_locked {
            return verdict(
                Stage::NoMrNeeded(format!("in the rev {} locks", f.consumers.join(", "))),
                "-",
                Waits::Nobody,
            );
        }
        if f.head_in_base {
            return verdict(
                Stage::NoMrNeeded(format!("in {}", f.base)),
                format!("bump the lock in {consumer} by hand"),
                Waits::Anyone,
            );
        }
    }
    let Some(branch) = &f.branch else {
        let check_out = match &f.workspace_branch {
            Some(b) => switch_to_branch(&f.base, b),
            None => "check out a branch".to_string(),
        };
        return verdict(
            Stage::Local,
            format!("{check_out}, then swl publish {consumer}"),
            Waits::Anyone,
        );
    };
    let tracking = format!(
        "{}/{branch}",
        f.base.split_once('/').map_or("origin", |(r, _)| r)
    );
    if let Some(s) = &f.stacked
        && matches!(f.remote, RemoteBranch::Same | RemoteBranch::Behind)
    {
        return stacked_verdict(s);
    }
    match f.remote {
        RemoteBranch::Missing => return publish(consumer).with_stage(Stage::Local),
        RemoteBranch::Behind => return publish(consumer),
        RemoteBranch::Other if f.force_pushed.is_some() => {
            return force_pushed_verdict(f.force_pushed.as_ref().expect("matched"), consumer);
        }
        RemoteBranch::Other => {
            return verdict(
                Stage::NeedsPublish,
                format!("merge or rebase onto {tracking}, then swl publish {consumer}"),
                Waits::Anyone,
            );
        }
        RemoteBranch::Same => {}
    }
    if let Some(c) = f.missing_entry.first() {
        return publish(c);
    }
    match &f.mr {
        MrFacts::None => publish(consumer),
        MrFacts::NotLookedUp(why) => verdict(Stage::Pushed, format!("({why})"), Waits::Nobody),
        MrFacts::Conflict(ns) => verdict(
            Stage::Unknown(format!(
                "the consumers' {MANIFEST_FILE} name different MRs: {}",
                ns.iter()
                    .map(|n| MrRef::new(&f.repo, *n).link())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            "make the swl.toml entries agree",
            Waits::Anyone,
        ),
        MrFacts::Read {
            number,
            read: MrRead::NotFound(why),
        } => verdict(
            Stage::Pushed,
            format!(
                "check {} on the forge ({why})",
                MrRef::new(&f.repo, *number).link()
            ),
            Waits::Anyone,
        ),
        MrFacts::Read {
            number,
            read: read @ MrRead::Open { .. },
        } if f.base_lock_moved => refresh_first(mr_verdict(
            &MrRef::new(&f.repo, *number).link(),
            read,
            consumer,
        )),
        MrFacts::Read { number, read } => {
            mr_verdict(&MrRef::new(&f.repo, *number).link(), read, consumer)
        }
    }
}

impl Verdict {
    fn with_stage(self, stage: Stage) -> Self {
        Self { stage, ..self }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumerFacts {
    pub name: String,
    pub base: String,
    /// The topic branch; `None` when detached or on the base branch.
    pub topic: Option<String>,
    /// Where HEAD is when not on a topic branch: `detached at
    /// origin/master`, `detached at 1c0ffee`, `on master`.
    pub head_at: String,
    /// Uncommitted changes to tracked files.
    pub dirty: bool,
    pub head_in_base: bool,
    pub remote: RemoteBranch,
    /// Its topic branch's MR was force-pushed from elsewhere.
    pub force_pushed: Option<ForcePushed>,
    /// Not on a topic branch: the workspace's branch, to switch to.
    pub workspace_branch: Option<WorkspaceBranch>,
    /// The remote branch head is in the base.
    pub remote_in_base: bool,
    /// The unpushed commits change flake.lock (a local `finalize` commit).
    pub local_lock_change: bool,
    /// HEAD is behind the base, which moved flake.lock since their merge
    /// base (a bump or a landing): the MR's green CI tested the old lock.
    pub base_lock_moved: bool,
    /// The remote branch has no pending swl.toml entries, removed some, and
    /// changes flake.lock: the landing commit is pushed.
    pub landing_pushed: bool,
    /// The MR's change, open or closed, is in the base already
    /// ([`change_in_base`]): an open one is obsolete, a closed one landed.
    pub obsolete: bool,
    /// Overridden inputs whose checkout is changed (its HEAD, or
    /// uncommitted changes to tracked files) and has no entry.
    pub unpublished_inputs: Vec<String>,
    /// The swl.toml entries' MRs and the verdicts of their rows.
    pub entries: Vec<(MrRef, Verdict)>,
    pub mr: MrFacts,
    /// An open MR of the consumer's repo on the workspace's branch
    /// ([`Workspace::branch`]), while
    /// the checkout is at its base on another branch or none: `(MR,
    /// branch)`.
    pub workspace_mr: Option<(Box<PrInfo>, String)>,
    /// The merged MR of the topic branch, which is gone on the remote, while
    /// HEAD has commits outside the base.
    pub merged_branch_mr: Option<MergedBranchMr>,
    /// A lookup of an MR by branch (the workspace's, or the topic branch's)
    /// that failed: why. The row stays as it is; land stops.
    pub branch_mr_error: Option<String>,
    /// Common as the consumer, its MR merged: its promotion.
    pub promotion: Option<Box<ConsumerPromotion>>,
    /// Its open MR merges into another branch than the base.
    pub stacked: Option<Stacked>,
    /// Declares common at its master: `entries` is the common MR that its MR
    /// waits for.
    pub switched: bool,
    /// Only the CI job that waits for that MR fails
    /// ([`LANDING_JOB`]).
    pub only_landing_fails: bool,
}

/// What the name of a consumer's CI job that runs `swl ci landing-check`
/// contains, in any case.
pub(crate) const LANDING_JOB: &str = "landing";

impl ConsumerFacts {
    /// The entry that the consumer's MR waits for: the first whose row is
    /// not landable.
    pub fn waited_entry(&self) -> Option<&(MrRef, Verdict)> {
        self.entries.iter().find(|(_, v)| !v.landable)
    }
}

/// The promotion of common as a consumer whose MR merged, as a shared MR's:
/// the commit (the MR's merge commit), the declared sources that must have
/// it, and where it stands (the first declared source without it), or why
/// the branch and the declared sources cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumerPromotion {
    pub commit: String,
    pub mirrors: Vec<String>,
    pub promotion: Result<Promotion, String>,
}

/// A merged MR of a consumer's topic branch, which is gone on the remote,
/// while HEAD has commits outside the base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergedBranchMr {
    /// Its merge commit is not in HEAD's history: the commits are from
    /// before a rebase.
    WithoutHead(u64),
    /// Whether its merge commit is in HEAD's history is unknown: why.
    Unknown(u64, String),
    /// Not looked up (`--no-fetch`): why.
    NotLookedUp(String),
}

/// Why `--no-fetch` leaves a consumer's MR, by pull ref or by branch,
/// unknown.
pub const NO_FETCH_MR: &str = "--no-fetch: the MR is not looked up";

/// The step for a consumer checkout at its base that is not on the branch
/// of the workspace's open MR.
pub fn switch_step(checkout: &str, branch: &str) -> String {
    format!("git -C {checkout} switch {branch}, then swl land")
}

/// Joining elsewhere needs an explicit new path: `land --from` otherwise
/// reuses the matching workspace and keeps its existing checkouts as they are.
pub fn land_from_note(mr: &MrRef, branch: &str) -> String {
    format!(
        "{} is open on {branch}, the workspace's branch; or swl land --from {} --workspace \
         <new-path>, which makes a workspace of its own and needs the branches of its shared MRs \
         not checked out here",
        mr.mention(),
        mr.link()
    )
}

/// How a consumer's next step that waits for an entry's row starts: `wait
/// for <repo>#<N> (<its next step>)`. Who it waits for is the entry's.
pub const WAIT_FOR_ENTRY: &str = "wait for ";

fn consumer_hold(f: &ConsumerFacts) -> Option<Verdict> {
    own_hold(&f.name, &f.mr)
        .or_else(|| {
            let (info, _) = f.workspace_mr.as_ref()?;
            title_hold(&MrRef::new(&f.name, info.number).link(), info)
        })
        .or_else(|| {
            f.entries
                .iter()
                .find_map(|(_, v)| (v.stage == Stage::DoNotLand).then(|| v.clone()))
        })
}

pub fn consumer_verdict(f: &ConsumerFacts) -> Verdict {
    let c = &f.name;
    let landed = || match &f.promotion {
        Some(p) => consumer_promotion_verdict(p),
        None => verdict(Stage::Landed, "-", Waits::Nobody),
    };
    if let MrFacts::Read {
        read: MrRead::Merged { .. },
        ..
    } = &f.mr
    {
        return landed();
    }
    if let Some(hold) = consumer_hold(f) {
        return hold;
    }
    // At the base, with no overridden checkout changed: done, unless the
    // workspace's open MR is not checked out.
    let at_base_only = f.head_in_base && !f.dirty && f.unpublished_inputs.is_empty();
    let at_base = |stage: Stage| match &f.workspace_mr {
        Some((_, b)) => verdict(stage, switch_step(c, b), Waits::Anyone),
        None => verdict(stage, "-", Waits::Nobody),
    };
    let Some(branch) = &f.topic else {
        return if at_base_only {
            at_base(Stage::NotAChange(f.head_at.clone()))
        } else {
            let check_out = match &f.workspace_branch {
                Some(b) => switch_to_branch(&f.base, b),
                None => "check out a topic branch".to_string(),
            };
            verdict(
                Stage::Local,
                format!("{check_out}, then swl publish {c}"),
                Waits::Anyone,
            )
        };
    };
    if f.head_in_base && f.remote_in_base {
        return landed();
    }
    let publish = verdict(
        Stage::NeedsPublish,
        format!("swl publish {c}"),
        Waits::Anyone,
    );
    let closed_obsolete = f.obsolete
        && matches!(
            f.mr,
            MrFacts::Read {
                read: MrRead::Closed { .. },
                ..
            }
        );
    if let Some(s) = &f.stacked
        && matches!(f.remote, RemoteBranch::Same | RemoteBranch::Behind)
    {
        return stacked_verdict(s);
    }
    match f.remote {
        RemoteBranch::Missing if at_base_only => {
            return at_base(Stage::NoChange(format!("HEAD is in {}", f.base)));
        }
        // Closed as obsolete, its branch deleted then.
        RemoteBranch::Missing if closed_obsolete => return landed(),
        RemoteBranch::Missing => {
            return match &f.merged_branch_mr {
                Some(MergedBranchMr::WithoutHead(n)) => verdict(
                    Stage::Merged,
                    format!(
                        "remove the workspace ({} of {branch} is merged)",
                        MrRef::new(c, *n).link()
                    ),
                    Waits::Anyone,
                ),
                Some(MergedBranchMr::Unknown(n, why)) => verdict(
                    Stage::Unknown(why.clone()),
                    format!("check {} on the forge", MrRef::new(c, *n).link()),
                    Waits::Anyone,
                ),
                Some(MergedBranchMr::NotLookedUp(why)) => verdict(
                    Stage::Local,
                    format!("swl publish {c} (unless {branch}'s MR merged: {why})"),
                    Waits::Anyone,
                ),
                None => publish.with_stage(Stage::Local),
            };
        }
        RemoteBranch::Behind if f.local_lock_change => {
            return verdict(
                Stage::NeedsPublish,
                "swl land: it pushes the local landing commit to the MR branch",
                Waits::Owner,
            );
        }
        RemoteBranch::Behind => return publish,
        RemoteBranch::Other if f.force_pushed.is_some() => {
            return force_pushed_verdict(f.force_pushed.as_ref().expect("matched"), c);
        }
        RemoteBranch::Other => {
            let tracking = format!(
                "{}/{branch}",
                f.base.split_once('/').map_or("origin", |(r, _)| r)
            );
            return verdict(
                Stage::NeedsPublish,
                format!("merge or rebase onto {tracking}, then swl publish {c}"),
                Waits::Anyone,
            );
        }
        RemoteBranch::Same => {}
    }
    if !f.unpublished_inputs.is_empty() {
        return publish;
    }
    let which = |n: &u64| MrRef::new(c, *n).link();
    match &f.mr {
        MrFacts::Read {
            number,
            read: MrRead::Open { .. },
        } if f.obsolete => {
            return verdict(
                Stage::Obsolete(f.base.clone()),
                format!("close {}", which(number)),
                Waits::Anyone,
            );
        }
        // Closed as obsolete (as `swl land` closes it): its change landed.
        _ if closed_obsolete => return landed(),
        _ => {}
    }
    if f.landing_pushed {
        return match &f.mr {
            MrFacts::Read {
                number,
                read: MrRead::Open { info, .. },
            } if info.draft && !has_wip_title(info) => verdict(
                Stage::MrOpen { draft: true },
                format!("mark {} ready", which(number)),
                Waits::Anyone,
            ),
            MrFacts::Read {
                read: MrRead::Open { ci, .. },
                ..
            } if f.base_lock_moved => refresh_first(verdict(
                Stage::LandingPushed {
                    ci_failing: matches!(ci, Ok(Some(CiState::Failing(_)))),
                },
                "-",
                Waits::Anyone,
            )),
            MrFacts::Read {
                read: MrRead::Open { ci, inherited, .. },
                ..
            } => match ci {
                Ok(Some(CiState::Failing(_))) => verdict(
                    Stage::LandingPushed { ci_failing: true },
                    inherited
                        .as_deref()
                        .map_or("fix CI".to_string(), inherited_step),
                    Waits::Anyone,
                ),
                _ => verdict(
                    Stage::LandingPushed { ci_failing: false },
                    "request merge when checks succeed",
                    Waits::Owner,
                ),
            },
            MrFacts::None => verdict(
                Stage::Pushed,
                "open the MR (the landing commit is pushed)",
                Waits::Anyone,
            ),
            MrFacts::Read {
                number,
                read: MrRead::Closed { .. },
            } => verdict(
                Stage::NeedsPublish,
                format!("reopen {} (the landing commit is pushed)", which(number)),
                Waits::Anyone,
            ),
            MrFacts::Read {
                read: MrRead::Error(e),
                ..
            } => error_verdict(e),
            MrFacts::Read { number, .. } => verdict(
                Stage::Pushed,
                format!(
                    "check {} on the forge (the landing commit is pushed)",
                    which(number)
                ),
                Waits::Anyone,
            ),
            _ => verdict(
                Stage::Pushed,
                format!("check the MR of {c} on the forge (the landing commit is pushed)"),
                Waits::Anyone,
            ),
        };
    }
    let own = match &f.mr {
        MrFacts::None => return publish.with_stage(Stage::Pushed),
        MrFacts::NotLookedUp(why) if why == NO_FETCH_MR => {
            return verdict(
                Stage::Pushed,
                "rerun without --no-fetch (it does not look up the MR)",
                Waits::Anyone,
            );
        }
        MrFacts::Read { number, read } => match read {
            MrRead::Open {
                info,
                ci,
                inherited,
            } => open_verdict(&which(number), info, ci, inherited.as_deref(), c),
            MrRead::Closed { .. } => {
                return verdict(
                    Stage::NeedsPublish,
                    format!("reopen {}, or swl publish {c} for a new MR", which(number)),
                    Waits::Anyone,
                );
            }
            MrRead::Error(e) => error_verdict(e),
            _ => verdict(Stage::Pushed, "-", Waits::Nobody),
        },
        _ => verdict(Stage::Pushed, "-", Waits::Nobody),
    };
    // A consumer MR with entries waits for them, then lands; but a draft to
    // mark ready or failing CI is its own step first.
    if own.waits == Waits::Anyone && !f.only_landing_fails {
        return own;
    }
    // An entry's open MR whose base lock moved: refresh rebases it (and
    // this MR) first.
    if f.entries.iter().any(|(_, v)| v.base_lock_moved) {
        return refresh_first(own);
    }
    if let Some((mr, v)) = f.waited_entry() {
        return Verdict {
            next: format!("{WAIT_FOR_ENTRY}{} ({})", mr.link(), v.next),
            waits: v.waits,
            ..own
        };
    }
    // No common MR is left to wait for: the job has to run again.
    if f.only_landing_fails {
        return Verdict {
            next: format!("rerun the {LANDING_JOB} job of CI"),
            ..own
        };
    }
    if f.switched {
        return own;
    }
    // A base whose lock moved: refresh first, for CI to test the new lock;
    // a base that merely moved on is rebased by land itself.
    if !f.entries.is_empty() {
        let land = Verdict {
            next: "swl land".to_string(),
            waits: Waits::Owner,
            ..own
        };
        return match f.base_lock_moved {
            true => refresh_first(land),
            false => land,
        };
    }
    own
}

pub struct Row {
    pub name: String,
    /// The MR `repo#n` the row follows.
    pub follows: Option<String>,
    /// Where the row sits in the change: the consumers and the input paths
    /// there that it overrides or that their `swl.toml` entries name. Empty
    /// for a consumer.
    pub under: Vec<(String, String)>,
    pub verdict: Verdict,
    pub details: Vec<String>,
    /// What the verdict was computed from, for `swl land`.
    pub facts: RowFacts,
}

/// The facts behind a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowFacts {
    /// Not read (the row is unknown).
    None,
    Shared(SharedFacts),
    /// A manifest entry that no checkout follows: its MR alone.
    Entry {
        repo: String,
        read: MrRead,
    },
    Consumer(ConsumerFacts),
}

impl Row {
    /// The forge's read of the MR the row follows or, for a consumer, of its
    /// own MR.
    pub fn mr_read(&self) -> Option<(u64, &MrRead)> {
        let facts = match &self.facts {
            RowFacts::Shared(f) => &f.mr,
            RowFacts::Consumer(f) => &f.mr,
            RowFacts::Entry { read, .. } => {
                let n = self.follows.as_deref()?.rsplit_once('#')?.1.parse().ok()?;
                return Some((n, read));
            }
            RowFacts::None => return None,
        };
        match facts {
            MrFacts::Read { number, read } => Some((*number, read)),
            _ => None,
        }
    }
}

impl Row {
    /// The MR of an entry row, whose name it is (`repo#N`).
    pub fn named_mr(&self) -> Option<MrRef> {
        let which = self.follows.as_deref().filter(|f| *f == self.name)?;
        let (repo, n) = which.rsplit_once('#')?;
        Some(MrRef::new(repo, n.parse().ok()?))
    }

    /// The MR of [`Row::mr_read`].
    pub fn mr(&self) -> Option<MrRef> {
        let (number, _) = self.mr_read()?;
        let repo = match &self.facts {
            RowFacts::Shared(f) => &f.repo,
            RowFacts::Consumer(f) => &f.name,
            RowFacts::Entry { repo, .. } => repo,
            RowFacts::None => return None,
        };
        Some(MrRef::new(repo, number))
    }

    /// The name as a column prints it: an entry row's MR as a
    /// [`MrRef::link`].
    pub fn label(&self) -> String {
        self.named_mr()
            .map_or_else(|| self.name.clone(), |mr| mr.link())
    }

    /// For a row at [`Stage::Experiment`], its detail line that says which
    /// experiment it is ([`experiment_detail`]), without how to join it.
    pub fn experiment_detail(&self) -> Option<&str> {
        if !matches!(self.verdict.stage, Stage::Experiment(_)) {
            return None;
        }
        self.details
            .iter()
            .find(|d| d.contains(RUNNING_EXPERIMENT))
            .and_then(|d| d.split(JOIN_EXPERIMENT).next())
    }

    fn unknown(name: &str, e: anyhow::Error, details: Vec<String>) -> Self {
        Self {
            name: name.to_string(),
            follows: None,
            under: Vec::new(),
            verdict: verdict(Stage::Unknown(format!("{e:#}")), "-", Waits::Nobody),
            details,
            facts: RowFacts::None,
        }
    }

    /// Logs the row's verdict, at debug.
    fn log(&self) {
        let v = &self.verdict;
        tracing::debug!(
            target: "swl::status",
            row = %self.name,
            follows = ?self.follows,
            stage = %v.stage,
            next = %v.next,
            waits = %v.waits,
            landable = v.landable,
            "verdict"
        );
    }
}

/// Where a flake.nix that declares an input is.
enum FlakeSource {
    Dir(PathBuf),
    Git { dir: PathBuf, rev: String },
}

/// What a flake.nix declares for an input: its ref and git URL.
struct Declared {
    branch: Option<String>,
    git_url: Option<String>,
}

/// For a shared MR's promotion: a repo with the forge's refs (if the repo is
/// configured) and the input's declaration.
type PromotionSource<'a> = (Option<&'a Path>, &'a dyn Fn() -> Result<Declared, String>);

/// Reads the forge, git and nix for the rows.
struct Ctx<'a> {
    config: &'a Config,
    /// The workspace's branch ([`Workspace::branch`]); none for `--from`.
    ws_branch: Option<String>,
    reader: &'a dyn PrReader,
    fetcher: &'a Fetcher,
    nix: OnceCell<Result<Nix, String>>,
    /// Read for the first MR of common.
    experiments: OnceCell<Result<RunningExperiments, String>>,
    /// Whether an open MR's failing CI is compared with its merge base's
    /// builds ([`crate::inherited_failure`]): nix evaluations, which only
    /// `swl status` waits for.
    inherited_failures: bool,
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

/// `Ok(true)` when `a` is in `b`'s history; an error when either is unknown.
fn ancestor(dir: &Path, a: &str, b: &str) -> Result<bool, String> {
    for r in [a, b] {
        if rev(dir, r).is_none() {
            return Err(format!("{} is not known here", short(r)));
        }
    }
    Ok(git_ok(dir, &["merge-base", "--is-ancestor", a, b]).is_some())
}

fn remote_state(dir: &Path, head: &str, remote_head: Option<&str>) -> RemoteBranch {
    match remote_head {
        None => RemoteBranch::Missing,
        Some(r) if r == head => RemoteBranch::Same,
        Some(r) if ancestor(dir, r, head) == Ok(true) => RemoteBranch::Behind,
        Some(_) => RemoteBranch::Other,
    }
}

/// Whether `commit` is in `branch` on the forge: in `<remote>/<branch>` in
/// `dir`, or the local branch without a remote.
fn on_forge(dir: &Path, remote: Option<&str>, branch: &str, commit: &str) -> Result<bool, String> {
    let tip = match remote {
        Some(r) => format!("refs/remotes/{r}/{branch}"),
        None => format!("refs/heads/{branch}"),
    };
    ancestor(dir, commit, &tip)
}

impl Ctx<'_> {
    fn nix(&self) -> Result<&Nix, String> {
        self.nix
            .get_or_init(|| Nix::find().map_err(|e| format!("{e:#}")))
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The consumers' inputs that run common's MR `read` as an experiment:
    /// its head branch is a running experiment's ([`RunningExperiments`]).
    /// None for another repo's MR, or one neither open nor merged. A merged
    /// MR whose branch was deleted (by hand: the design keeps it) has
    /// `refs/pull/N/head` as its head and is not one, which needs no read of
    /// the consumers' bases. An error when those cannot be read: whether
    /// `swl land` may land it is not known.
    fn experiment(&self, repo: &str, read: &MrRead) -> Result<Vec<ExperimentInput>> {
        match mr_head_ref(read) {
            Some(branch) if !branch.starts_with("refs/") => self.experiment_branch(repo, branch),
            _ => Ok(Vec::new()),
        }
    }

    /// The consumers' inputs that run `repo`'s `branch` as an experiment:
    /// none unless `repo` is common. An error as for [`Ctx::experiment`].
    fn experiment_branch(&self, repo: &str, branch: &str) -> Result<Vec<ExperimentInput>> {
        if repo != COMMON_REPO {
            return Ok(Vec::new());
        }
        Ok(self.running()?.of_mr(repo, branch).to_vec())
    }

    /// The running experiments, read once, for the first MR or checkout
    /// of common.
    fn running(&self) -> Result<&RunningExperiments> {
        self.experiments
            .get_or_init(|| {
                running_experiments(self.config, self.fetcher, "swl status")
                    .map_err(|e| format!("{e:#}"))
            })
            .as_ref()
            .map_err(|e| anyhow!("cannot tell whether it is a running experiment: {e}"))
    }

    /// The running experiment that `repo`'s checkout in `dir`, on `branch`,
    /// is on or was made from ([`RunningExperiments::under`]), as `dir`'s
    /// remote-tracking refs say; none unless `repo` is common. An error as
    /// for [`Ctx::experiment`].
    fn under_experiment(
        &self,
        repo: &str,
        dir: &Path,
        branch: Option<&str>,
    ) -> Result<Option<UnderExperiment>> {
        if repo != COMMON_REPO {
            return Ok(None);
        }
        let base = self.config.base_for(repo);
        let remote = base_remote(dir, base)?;
        let remote = remote.as_deref().unwrap_or("origin");
        Ok(self.running()?.under(dir, branch, remote, base))
    }

    fn declared(&self, src: &FlakeSource, input: &str) -> Result<Declared, String> {
        let text = match src {
            FlakeSource::Dir(dir) => fs::read_to_string(dir.join("flake.nix"))
                .map_err(|e| format!("reading {}/flake.nix: {e}", dir.display()))?,
            FlakeSource::Git { dir, rev } => {
                git(dir, &["show", &format!("{rev}:flake.nix")]).map_err(|e| format!("{e:#}"))?
            }
        };
        let nix = self.nix()?;
        let tmp = TempDir::new("swl-status").map_err(|e| format!("{e:#}"))?;
        fs::write(tmp.path().join("flake.nix"), text).map_err(|e| e.to_string())?;
        let decls = nix.declarations(tmp.path()).map_err(|e| format!("{e:#}"))?;
        let decl = decls
            .get(input)
            .ok_or_else(|| format!("flake.nix does not declare {input}"))?;
        let attrs = match decl.get("url").and_then(Value::as_str) {
            Some(url) => nix.parse_flake_ref(url).map_err(|e| format!("{e:#}"))?,
            None if decl.get("type").is_some() => decl.clone(),
            None => return Err(format!("{input} has no url in flake.nix")),
        };
        Ok(Declared {
            branch: attrs.get("ref").and_then(Value::as_str).map(str::to_string),
            git_url: ancestry::git_url(&attrs),
        })
    }

    /// Whether `merge_commit` is in the declared branch on the forge (the
    /// remote-tracking ref in `dir` of the base's remote; the local branch
    /// for a base without one) and in the declared source.
    fn promotion(
        &self,
        dir: &Path,
        base: &str,
        merge_commit: &str,
        declared: Result<Declared, String>,
    ) -> Promotion {
        let (remote, base_branch) = match base.split_once('/') {
            Some((r, b)) => (Some(r), b),
            None => (None, base),
        };
        let declared = match declared {
            Ok(d) => d,
            Err(e) => {
                return Promotion {
                    branch: "the declared branch".into(),
                    on_forge: Err(format!("cannot read the declared input: {e}")),
                    declared_source: None,
                };
            }
        };
        let branch = declared.branch.unwrap_or_else(|| base_branch.to_string());
        let on_forge = on_forge(dir, remote, &branch, merge_commit);
        let declared_source = declared
            .git_url
            .and_then(|url| Some((url.clone(), self.source_has(&url, &branch, merge_commit)?)));
        Promotion {
            branch,
            on_forge,
            declared_source,
        }
    }

    /// Whether the declared source at `url` has `commit` in `branch`
    /// ([`ancestry::RemoteHistory::branch_has`]); `None` when not fetching.
    fn source_has(&self, url: &str, branch: &str, commit: &str) -> Option<Result<bool, String>> {
        self.fetcher
            .enabled()
            .then(|| self.fetcher.history().branch_has(url, branch, commit))
    }

    /// The promotion of `commit`, common's change as a consumer in `dir`
    /// with `base`, to the branch and declared sources that common's
    /// consumers declare ([`promotion_target`]).
    fn consumer_promotion(&self, dir: &Path, base: &str, commit: &str) -> ConsumerPromotion {
        let target = match promotion_target(self.config, self.fetcher, "common's promotion") {
            Ok(t) => t,
            Err(e) => {
                return ConsumerPromotion {
                    commit: commit.to_string(),
                    mirrors: Vec::new(),
                    promotion: Err(format!("cannot read the declared branch: {e:#}")),
                };
            }
        };
        let remote = base.split_once('/').map(|(r, _)| r);
        let on_forge = on_forge(dir, remote, &target.branch, commit);
        let mut declared_source = None;
        for url in &target.mirrors {
            let Some(has) = self.source_has(url, &target.branch, commit) else {
                break;
            };
            let missing = has != Ok(true);
            if missing || declared_source.is_none() {
                declared_source = Some((url.clone(), has));
            }
            if missing {
                break;
            }
        }
        ConsumerPromotion {
            commit: commit.to_string(),
            mirrors: target.mirrors.into_iter().collect(),
            promotion: Ok(Promotion {
                branch: target.branch,
                on_forge,
                declared_source,
            }),
        }
    }

    /// Whether nothing but [`LANDING_JOB`] fails in the CI of the consumer's
    /// MR.
    fn only_landing_fails(&self, f: &ConsumerFacts) -> bool {
        let MrFacts::Read {
            read:
                MrRead::Open {
                    info,
                    ci: Ok(Some(CiState::Failing(_))),
                    ..
                },
            ..
        } = &f.mr
        else {
            return false;
        };
        if !f.switched {
            return false;
        }
        let checks = self.reader.status_checks(&f.name, &info.head_sha);
        let failing: Vec<StatusCheck> = checks
            .ok()
            .flatten()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| !c.pending() && !matches!(c.state.as_str(), "success" | "skipped"))
            .collect();
        !failing.is_empty()
            && failing
                .iter()
                .all(|c| c.context.to_lowercase().contains(LANDING_JOB))
    }

    /// For common as a consumer whose MR merged: the promotion of its merge
    /// commit, with a detail line. A change in the base without a merged
    /// MR (such as a branch pushed at master) has none.
    fn read_consumer_promotion(
        &self,
        dir: &Path,
        f: &mut ConsumerFacts,
        details: &mut Vec<String>,
    ) {
        let MrFacts::Read {
            read: MrRead::Merged { merge_commit, .. },
            ..
        } = &f.mr
        else {
            return;
        };
        if f.name != COMMON_REPO {
            return;
        }
        let p = self.consumer_promotion(dir, &f.base, merge_commit);
        let text = match &p.promotion {
            Ok(promotion) => promotion_text(promotion, !p.mirrors.is_empty()),
            Err(e) => format!("unknown ({e})"),
        };
        details.push(format!("promotion of {}: {text}", short(merge_commit)));
        f.promotion = Some(Box::new(p));
    }

    /// The MR `repo#n` from the forge, with CI or promotion as its state
    /// needs. For a shared repo, `promote` is a repo with the forge's refs
    /// and the input's declaration, read only for a merged MR. `local` is a
    /// repo of `repo` with its base, where failing CI's builds are compared.
    fn read_mr(
        &self,
        repo: &str,
        n: u64,
        promote: Option<PromotionSource>,
        local: Option<&Path>,
    ) -> MrRead {
        let info = match self.reader.pr(repo, n) {
            Err(e) => return MrRead::Error(format!("{e:#}")),
            Ok(None) => return MrRead::NotFound(self.reader.not_found().to_string()),
            Ok(Some(info)) => info,
        };
        match &info.state {
            PrState::Open => {
                let ci = self
                    .reader
                    .commit_status(repo, &info.head_sha)
                    .map_err(|e| format!("{e:#}"));
                let inherited = match (&ci, local) {
                    (Ok(Some(CiState::Failing(_))), Some(dir)) if self.inherited_failures => {
                        self.nix().ok().and_then(|nix| {
                            crate::inherited_failure::inherited(
                                nix,
                                self.reader,
                                dir,
                                self.config.base_for(repo),
                                &MrRef::new(repo, n),
                                &info.head_sha,
                            )
                        })
                    }
                    _ => None,
                };
                MrRead::Open {
                    info,
                    ci,
                    inherited,
                }
            }
            PrState::Merged { merge_commit } => {
                let promotion = promote.map(|(dir, declared)| match dir {
                    Some(dir) => {
                        self.promotion(dir, self.config.base_for(repo), merge_commit, declared())
                    }
                    None => Promotion {
                        branch: "the declared branch".into(),
                        on_forge: Err(format!("{repo} is not in the swl config")),
                        declared_source: None,
                    },
                });
                MrRead::Merged {
                    merge_commit: merge_commit.clone(),
                    head_ref: info.head_ref.clone(),
                    promotion,
                }
            }
            PrState::ClosedUnmerged => MrRead::Closed { info },
        }
    }

    /// The detail lines of a consumer whose `lock` locks an experiment
    /// input of common (`common-next…`) behind its locked common
    /// ([`common_next::behind_lines`]), compared in common's source.
    fn next_behind(&self, lock: &Value) -> Vec<String> {
        let locks = CommonLocks::of(self.config, lock);
        if !locks.has_both() {
            return Vec::new();
        }
        let source =
            common_next::common_source(self.config, self.fetcher).map_err(|e| format!("{e:#}"));
        common_next::behind_lines(source.as_deref().map_err(String::as_str), &locks, true)
    }

    /// Fetches the remote of `dir`'s base; `Ok(remote)`, `None` without one.
    fn fetch(&self, dir: &Path, base: &str) -> Result<Option<String>> {
        let remote = base_remote(dir, base)?;
        if let Some(r) = &remote {
            self.fetcher.fetch(dir, r)?;
        }
        Ok(remote)
    }

    /// The MR of `branch` into `base` in `repo`, in any state. A forge that
    /// cannot be asked is a detail line, a warning and `failed`, not the
    /// row's state; none found without fj's login, a detail line.
    fn branch_mr(
        &self,
        repo: &str,
        base: &str,
        branch: &str,
        details: &mut Vec<String>,
        failed: &mut Option<String>,
    ) -> Option<PrInfo> {
        match self.reader.pr_of_branch(repo, base, branch) {
            // Without fj's login a private repo answers 404 too.
            Ok(None) if self.reader.not_found() == NOT_FOUND_WITHOUT_LOGIN => {
                details.push(format!("MR of {branch}: {NOT_FOUND_WITHOUT_LOGIN}"));
                None
            }
            Ok(info) => info,
            Err(e) => {
                details.push(format!("MR of {branch}: unknown ({e:#})"));
                let why = format!("cannot look up the MR of {branch}: {e:#}");
                style::tell("swl", Tone::Warn, format!("warning: {repo}: {why}"));
                failed.get_or_insert(why);
                None
            }
        }
    }

    /// The row's open MR `mr` as stacked, when it merges into another
    /// branch than `base_branch`; without an MR, the open MR of the pushed
    /// `branch` into another branch, from the forge's list of open MRs (not
    /// with `--no-fetch`; a list that cannot be read is a detail line). A
    /// stacked MR is a detail line.
    fn stacked(
        &self,
        repo: &str,
        base_branch: &str,
        mr: &MrFacts,
        branch: Option<&str>,
        details: &mut Vec<String>,
    ) -> Option<Stacked> {
        let found = match (mr, branch) {
            (
                MrFacts::Read {
                    read: MrRead::Open { info, .. },
                    ..
                },
                _,
            ) => stacked::of_open(self.reader, repo, base_branch, info),
            (MrFacts::None, Some(b)) if self.fetcher.enabled() => {
                match stacked::of_branch(self.reader, repo, base_branch, b, || None) {
                    Ok(s) => s,
                    Err(e) => {
                        details.push(format!("open MRs of {b}: unknown ({e:#})"));
                        None
                    }
                }
            }
            _ => None,
        };
        if let Some(s) = &found {
            details.push(format!("{}{}", s.detail(), s.mr().line_end()));
        }
        found
    }

    /// The open AGit MR of `branch` in `repo`, its topic the branch, any
    /// user's ([`agit_mr_of`]): into `base_branch`, else into another branch
    /// (stacked, which the row then says), from the forge's list of open
    /// MRs; a list that cannot be read is a detail line.
    fn agit_mr(
        &self,
        repo: &str,
        base_branch: &str,
        branch: &str,
        details: &mut Vec<String>,
    ) -> Option<PrInfo> {
        match self.reader.open_prs(repo) {
            Ok(open) => {
                let open = open.unwrap_or_default();
                agit_mr_of(&open, Some(base_branch), branch, || None)
                    .or_else(|| agit_mr_of(&open, None, branch, || None))
                    .cloned()
            }
            Err(e) => {
                details.push(format!("AGit MR of {branch}: unknown ({e:#})"));
                None
            }
        }
    }

    /// The head of the AGit MR `info`, which stands in for a remote branch
    /// that the MR has none of: fetched by its pull ref from `remote` when
    /// `dir` lacks it (not with `--no-fetch`).
    fn agit_head(&self, dir: &Path, remote: &str, info: &PrInfo) -> String {
        if self.fetcher.enabled() && rev(dir, &info.head_sha).is_none() {
            let _ = git(
                dir,
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    remote,
                    &pull_ref(info.number),
                ],
            );
        }
        info.head_sha.clone()
    }

    /// The MR of a consumer branch at `head`: the highest-numbered pull ref
    /// at that head, read with `ls-remote` (works for private repos).
    fn consumer_mr(&self, dir: &Path, remote: &str, repo: &str, head: &str) -> MrFacts {
        if !self.fetcher.enabled() {
            return MrFacts::NotLookedUp(NO_FETCH_MR.into());
        }
        let refs = match self.fetcher.ls_remote(dir, remote, "refs/pull/*/head") {
            Ok(r) => r,
            Err(e) => return MrFacts::NotLookedUp(format!("{e:#}")),
        };
        let number = parse_ls_remote(&refs)
            .into_iter()
            .filter(|(sha, _)| sha == head)
            .filter_map(|(_, r)| {
                r.strip_prefix("refs/pull/")?
                    .strip_suffix("/head")?
                    .parse()
                    .ok()
            })
            .max();
        match number {
            None => MrFacts::None,
            Some(n) => MrFacts::Read {
                number: n,
                read: self.read_mr(repo, n, None, Some(dir)),
            },
        }
    }
}

/// The listing line of an MR in a row's details: `repo#N: open, …`, with
/// [`MrRef::line_end`].
fn describe_mr(mr: &MrRef, read: &MrRead) -> String {
    format!("{}{}", mr_state(mr, read), mr.line_end())
}

/// [`describe_mr`] without the line's end.
pub(crate) fn mr_state(mr: &MrRef, read: &MrRead) -> String {
    let which = mr.link();
    match read {
        MrRead::Error(e) => format!("{which}: unknown ({e})"),
        MrRead::NotFound(why) => format!("{which}: unknown ({why})"),
        MrRead::Open {
            info,
            ci,
            inherited,
        } => {
            let ci = match ci {
                Ok(Some(CiState::None)) => "no CI status yet".to_string(),
                Ok(Some(CiState::Pending)) => "CI pending".into(),
                Ok(Some(CiState::Failing(s))) => match inherited {
                    Some(entries) => format!(
                        "CI failing ({s}) in {}, built as at its merge base",
                        entries.join(", ")
                    ),
                    None => format!("CI failing ({s})"),
                },
                Ok(Some(CiState::Green)) => "CI green".into(),
                Ok(None) => "CI unknown (no status readable)".into(),
                Err(e) => format!("CI unknown ({e})"),
            };
            let head = match &info.agit {
                Some(a) => format!("AGit {}/{}", a.pusher, a.topic),
                None => info.head_ref.clone(),
            };
            format!(
                "{which}: open{}, {head} at {}, {ci}",
                if info.draft { " (draft)" } else { "" },
                short(&info.head_sha)
            )
        }
        MrRead::Merged {
            merge_commit,
            promotion,
            ..
        } => {
            let s = format!("{which}: merged as {}", short(merge_commit));
            match promotion {
                Some(p) => format!("{s}, {}", promotion_text(p, true)),
                None => s,
            }
        }
        MrRead::Closed { .. } => format!("{which}: closed without merging"),
    }
}

/// `in <branch>; <declared source> has it`, and the like. Without a
/// declared source in `p`: not checked when `declared`, else there is none.
fn promotion_text(p: &Promotion, declared: bool) -> String {
    let mut s = match &p.on_forge {
        Ok(true) => format!("in {}", p.branch),
        Ok(false) => format!("not in {} yet", p.branch),
        Err(e) => format!("promotion unknown ({e})"),
    };
    match &p.declared_source {
        Some((url, Ok(true))) => s.push_str(&format!("; {url} has it")),
        Some((url, Ok(false))) => s.push_str(&format!("; {url} does not have it yet")),
        Some((url, Err(e))) => s.push_str(&format!("; {url}: unknown ({e})")),
        None if declared => s.push_str("; the declared source is not checked"),
        None => s.push_str("; no declared source"),
    }
    s
}

/// Tracked changes only: git+file: sees tracked files only.
fn is_dirty(dir: &Path) -> Result<bool> {
    Ok(!git(dir, &["status", "--porcelain", "--untracked-files=no"])?.is_empty())
}

/// `HEAD <short>  <branch or detached>  clean|dirty`.
fn head_line(dir: &Path) -> Result<String> {
    let head = git(dir, &["rev-parse", "--short", "HEAD"])?;
    let branch = git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .unwrap_or_else(|| "detached".into());
    let dirty = if is_dirty(dir)? { "dirty" } else { "clean" };
    Ok(format!("HEAD {head}  {branch}  {dirty}"))
}

fn compare(dir: &Path, locked: &str) -> String {
    let short = locked.get(..7).unwrap_or(locked);
    if git_ok(dir, &["cat-file", "-e", &format!("{locked}^{{commit}}")]).is_none() {
        return format!("locked {short}, not in the local repo");
    }
    match git_ok(
        dir,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{locked}...HEAD"),
        ],
    ) {
        Some(counts) => {
            let mut it = counts.split_whitespace();
            let behind = it.next().unwrap_or("?");
            let ahead = it.next().unwrap_or("?");
            format!("locked {short}, ahead {ahead}, behind {behind}")
        }
        None => format!("locked {short}"),
    }
}

/// For a checkout in `dir` of an experiment input of common (`common-next…`)
/// of `consumer`: HEAD against each other input of common that the
/// consumer's lock locks, `<consumer>: <input> locked <rev>, ahead A,
/// behind B`, with the commits HEAD lacks.
fn against_common(config: &Config, ws: &Workspace, consumer: &str, dir: &Path) -> Vec<String> {
    let Some(target) = ws.checkouts.iter().find(|c| c.name == consumer) else {
        return Vec::new();
    };
    let Ok(Some(lock)) = common_next::read_lock(&target.dir) else {
        return Vec::new();
    };
    CommonLocks::of(config, &lock)
        .common
        .iter()
        .map(|l| {
            format!(
                "{consumer}: {} {}{}",
                l.name,
                compare(dir, &l.rev),
                common_next::lag(dir, "HEAD", &l.rev).lacks_suffix()
            )
        })
        .collect()
}

/// One override of a workspace flake: which flake, the input path, the
/// checkout, and the rev the flake's lock has there.
struct Hop {
    target: String,
    target_is_consumer: bool,
    input_path: String,
    checkout: String,
    locked: Option<String>,
}

/// The manifest `m` of the consumer checkout `target`, with the entries
/// of each shared checkout's own `swl.toml` (common's, naming a zwanenzang
/// MR) at their nested paths (`common/zwanenzang`): a change below common
/// is named there, not in the consumer's.
fn with_nested(ws: &Workspace, hops: &[Hop], target: &str, mut m: Manifest) -> Manifest {
    for h in hops.iter().filter(|h| h.target == target) {
        let Some(c) = ws.checkouts.iter().find(|c| c.name == h.checkout) else {
            continue;
        };
        let Ok(Some(own)) = Manifest::read(&c.dir) else {
            continue;
        };
        for (path, e) in own.inputs {
            m.inputs
                .entry(format!("{}/{path}", h.input_path))
                .or_insert(e);
        }
    }
    m
}

/// The common that the consumer checkout `c` locks, when it declares common
/// at its master.
fn switched_common(ctx: &Ctx, c: &Checkout) -> Option<Common> {
    let lock = lock_at(&c.dir, "HEAD").ok()??;
    switched::switched(ctx.config, &lock)
}

/// The pending MRs of the consumer checkout `c`: its `swl.toml`, and for
/// one that declares common at its master the open MR of the workspace's
/// common.
fn pending(ctx: &Ctx, ws: &Workspace, hops: &[Hop], c: &Checkout) -> Result<Manifest> {
    let mut m = Manifest::read(&c.dir)?.unwrap_or_default();
    if ctx.fetcher.enabled()
        && let Some(common) = switched_common(ctx, c)
        && let Some(h) = hops
            .iter()
            .find(|h| h.target == c.name && h.input_path == common.input)
        && let Some(shared) = ws.checkouts.iter().find(|s| s.name == h.checkout)
        && let Some(branch) = git_ok(&shared.dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        && let Some(open) = ctx.reader.open_prs(COMMON_REPO)?
        && let Some(p) = open.iter().find(|p| p.branch() == branch)
    {
        let entry = Entry {
            repo: COMMON_REPO.to_string(),
            mr: p.number,
        };
        m.inputs.entry(common.input).or_insert(entry);
    }
    Ok(m)
}

fn hops(ws: &Workspace, config: &Config) -> Result<Vec<Hop>> {
    let mut out = Vec::new();
    for target in &ws.checkouts {
        let lock = Lock::read(&target.dir)?;
        for o in ws.overrides_for(config, target)? {
            let path: Vec<String> = o.input_path.split('/').map(str::to_string).collect();
            out.push(Hop {
                target: target.name.clone(),
                target_is_consumer: target.is_consumer(),
                locked: lock.as_ref().and_then(|l| l.locked_rev(&path)),
                input_path: o.input_path,
                checkout: o.checkout,
            });
        }
    }
    Ok(out)
}

/// The flake that declares `input_path` for consumer `target`: the consumer
/// for a root input, else the checkout that overrides the parent path.
fn declaring_flake(
    ws: &Workspace,
    hops: &[Hop],
    target: &str,
    input_path: &str,
) -> Option<FlakeSource> {
    let dir = match input_path.rsplit_once('/') {
        None => ws.checkouts.iter().find(|c| c.name == target)?.dir.clone(),
        Some((parent, _)) => {
            let h = hops
                .iter()
                .find(|h| h.target == target && h.input_path == parent)?;
            ws.checkouts
                .iter()
                .find(|c| c.name == h.checkout)?
                .dir
                .clone()
        }
    };
    Some(FlakeSource::Dir(dir))
}

fn last_segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn shared_row(
    ctx: &Ctx,
    ws: &Workspace,
    hops: &[Hop],
    manifests: &BTreeMap<String, Manifest>,
    c: &Checkout,
    repo: &str,
) -> Row {
    let _span = tracing::debug_span!("checkout", name = %c.name).entered();
    let under: Vec<(String, String)> = hops
        .iter()
        .filter(|h| h.checkout == c.name && h.target_is_consumer)
        .map(|h| (h.target.clone(), h.input_path.clone()))
        .collect();
    let mut details = Vec::new();
    let input = c.shared.as_ref().map_or("", |(_, i)| i.as_str());
    let result = (|| -> Result<(Verdict, Option<String>, SharedFacts)> {
        details.push(format!("input {input}  {}", head_line(&c.dir)?));
        let base = ctx.config.base_for(repo).to_string();
        // Fetched before the locked revs are compared, which a bump may
        // have moved to commits that only the fetch brings; a failed fetch
        // fails the row after the comparisons, with their lines.
        let fetched = ctx.fetch(&c.dir, &base);
        let mine: Vec<&Hop> = hops.iter().filter(|h| h.checkout == c.name).collect();
        let mut compared_with_common = BTreeSet::new();
        for h in &mine {
            let state = match &h.locked {
                Some(rev) => compare(&c.dir, rev),
                None => "not locked".into(),
            };
            details.push(format!("{}: {} {state}", h.target, h.input_path));
            if h.target_is_consumer
                && is_next_name(&h.input_path)
                && compared_with_common.insert(&h.target)
            {
                details.extend(against_common(ctx.config, ws, &h.target, &c.dir));
            }
        }
        let remote = fetched?;
        let head = git(&c.dir, &["rev-parse", "HEAD"])?;
        let branch = git_ok(&c.dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
        let mut remote_head = match (&remote, &branch) {
            (Some(r), Some(b)) => rev(&c.dir, &format!("refs/remotes/{r}/{b}")),
            _ => None,
        };
        let head_in_base = ancestor(&c.dir, &head, &base) == Ok(true);
        let behind_base = branch
            .as_ref()
            .filter(|_| !head_in_base)
            .and_then(|_| behind(&c.dir, &head, &base));
        if let Some(b) = &behind_base {
            details.push(b.describe(&base));
        }
        let consumer_hops: Vec<&&Hop> = mine.iter().filter(|h| h.target_is_consumer).collect();
        let in_locked = !consumer_hops.is_empty()
            && consumer_hops.iter().all(|h| {
                h.locked
                    .as_deref()
                    .is_some_and(|l| ancestor(&c.dir, &head, l) == Ok(true))
            });
        let mut consumers: Vec<String> = consumer_hops.iter().map(|h| h.target.clone()).collect();
        consumers.dedup();
        let mut numbers: Vec<(u64, &Hop)> = Vec::new();
        let mut missing_entry = Vec::new();
        for h in &consumer_hops {
            match manifests
                .get(&h.target)
                .and_then(|m| m.inputs.get(&h.input_path))
            {
                Some(e) if e.repo == repo => numbers.push((e.mr, h)),
                _ if h.locked.as_deref() != Some(head.as_str()) && !head_in_base => {
                    missing_entry.push(h.target.clone())
                }
                _ => {}
            }
        }
        let mut distinct: Vec<u64> = numbers.iter().map(|(n, _)| *n).collect();
        distinct.sort();
        distinct.dedup();
        let mr = match distinct.as_slice() {
            [] => MrFacts::None,
            [n] => {
                let (_, h) = numbers[0];
                let declared = || match declaring_flake(ws, hops, &h.target, &h.input_path) {
                    Some(src) => ctx.declared(&src, last_segment(&h.input_path)),
                    None => Err(format!(
                        "no flake in the workspace declares {}",
                        h.input_path
                    )),
                };
                let read = ctx.read_mr(repo, *n, Some((Some(&c.dir), &declared)), Some(&c.dir));
                details.push(describe_mr(&MrRef::new(repo, *n), &read));
                MrFacts::Read { number: *n, read }
            }
            many => MrFacts::Conflict(many.to_vec()),
        };
        // An open AGit MR of the branch has its head where a remote branch
        // would.
        let mut agit = None;
        if let (
            Some(r),
            Some(b),
            None,
            MrFacts::Read {
                number,
                read: MrRead::Open { info, .. },
            },
        ) = (&remote, &branch, &remote_head, &mr)
            && info.agit.as_ref().is_some_and(|a| a.topic == *b)
        {
            remote_head = Some(ctx.agit_head(&c.dir, r, info));
            agit = Some(MrRef::new(repo, *number).link());
        }
        let base_branch = base.split_once('/').map_or(base.as_str(), |(_, b)| b);
        // A branch without a swl.toml entry can still have an open AGit MR,
        // such as one that publish refused as stacked.
        if let (Some(r), Some(b), None, MrFacts::None) = (&remote, &branch, &remote_head, &mr)
            && !head_in_base
            && !in_locked
            && ctx.fetcher.enabled()
            && let Some(info) = ctx.agit_mr(repo, base_branch, b, &mut details)
        {
            remote_head = Some(ctx.agit_head(&c.dir, r, &info));
            agit = Some(MrRef::new(repo, info.number).link());
        }
        // Only a pushed branch not in the base, nor in what the consumers
        // lock, needs an MR of its own.
        let unlanded_branch = branch
            .as_deref()
            .filter(|_| remote_head.is_some() && !head_in_base && !in_locked);
        let stacked = ctx.stacked(repo, base_branch, &mr, unlanded_branch, &mut details);
        // Its MR's head branch, else the checkout's branch: a running
        // experiment's branch has no swl.toml entry (`swl publish` writes
        // none): the consumers lock the branch itself.
        let mut experiment = match &mr {
            MrFacts::Read { number, read } => {
                let inputs = if read.unmerged_info().is_some_and(PrInfo::do_not_land) {
                    Vec::new()
                } else {
                    ctx.experiment(repo, read)?
                };
                if !inputs.is_empty() {
                    let mr = MrRef::new(repo, *number);
                    details.push(experiment_detail(&mr.link(), Some(&mr), &inputs));
                }
                inputs
            }
            _ => Vec::new(),
        };
        // The experiment the checkout is on, or made its branch from.
        // Unknown: a detail line, the row as it is (`land` reads only MRs).
        let held = own_hold(repo, &mr);
        let under = match held {
            Some(_) => None,
            None if head_in_base => None,
            None => match ctx.under_experiment(repo, &c.dir, branch.as_deref()) {
                Ok(under) => under,
                Err(e) => {
                    let which = branch.as_deref().unwrap_or("HEAD");
                    details.push(format!("the branch {which}: {e:#}"));
                    None
                }
            },
        };
        if let Some(u) = &under
            && experiment.is_empty()
        {
            details.push(experiment_detail(
                &format!("the branch {}", u.branch),
                None,
                &u.inputs,
            ));
            experiment = u.inputs.clone();
        }
        if let (Some(r), Some(b), Some(rh)) = (&remote, &branch, &remote_head)
            && *rh != head
        {
            let tracking = agit.clone().unwrap_or_else(|| format!("{r}/{b}"));
            details.push(format!("{tracking} is at {}", short(rh)));
        }
        let follows = match &mr {
            MrFacts::Read { number, .. } => Some(format!("{repo}#{number}")),
            _ => None,
        };
        let dirty = is_dirty(&c.dir)?;
        let local_work = match &under {
            Some(u) if u.ahead || dirty => {
                details.push(local_work_detail(u, branch.as_deref(), dirty));
                true
            }
            _ => false,
        };
        let state = remote_state(&c.dir, &head, remote_head.as_deref());
        let force_pushed = force_pushed_facts(
            &c.dir,
            &c.name,
            remote.as_deref(),
            branch.as_deref(),
            &head,
            remote_head.as_deref(),
            state,
        )?;
        let workspace_branch = match &branch {
            None => workspace_branch_at(&c.dir, ctx.ws_branch.as_deref(), &base, remote.as_deref()),
            Some(_) => None,
        };
        let facts = SharedFacts {
            repo: repo.to_string(),
            base,
            workspace_branch,
            branch,
            dirty,
            head_in_base,
            in_locked,
            remote: state,
            force_pushed,
            consumers,
            missing_entry,
            mr,
            base_lock_moved: behind_base.is_some_and(|b| b.lock_moved),
            stacked,
        };
        let verdict = if let Some(hold) = held {
            hold
        } else {
            match (experiment.is_empty(), local_work) {
                (true, _) => shared_verdict(&facts),
                (false, false) => experiment_verdict(experiment),
                (false, true) => local_work_verdict(experiment),
            }
        };
        Ok((verdict, follows, facts))
    })();
    let mut row = match result {
        Ok((verdict, follows, facts)) => Row {
            name: c.name.clone(),
            follows,
            under: Vec::new(),
            verdict,
            details,
            facts: RowFacts::Shared(facts),
        },
        Err(e) => Row::unknown(&c.name, e, details),
    };
    row.under = under;
    row
}

/// Whether the commit `at` is a pushed landing: it has no pending swl.toml
/// entries, its branch had some (commits since the merge base with `base`
/// touch swl.toml), and it changes flake.lock against that merge base. So a
/// plain lock bump is not one.
fn landing_at(dir: &Path, at: &str, base: &str) -> Result<bool> {
    let file = format!("{at}:{MANIFEST_FILE}");
    if git_ok(dir, &["cat-file", "-e", &file]).is_some() {
        let m = Manifest::parse(&git(dir, &["show", &file])?)
            .with_context(|| format!("{MANIFEST_FILE} at {}", short(at)))?;
        if !m.is_empty() {
            return Ok(false);
        }
    }
    let mb = git(dir, &["merge-base", at, base])?;
    let range = format!("{mb}..{at}");
    let had_entries = !git(dir, &["log", "--format=%H", &range, "--", MANIFEST_FILE])?.is_empty();
    Ok(had_entries && lock_changed(dir, at, base)?)
}

/// Whether the change of the commit `head` is in `base` already: merging
/// `head` into `base`'s tip (`git merge-tree --write-tree`, in the object
/// store only) is clean and gives the tip's own tree. So is a head whose
/// commits made a change that the base got meanwhile by other commits (the
/// same bump made twice on one parent, a rebased copy that landed); one
/// whose change the base has in part only, or conflicts with, is not. A
/// rebase of `head` onto the tip would tell the same, but needs a worktree;
/// a diff against the merge base, or `git cherry`, misses a change that
/// landed in other commits.
fn change_in_base(dir: &Path, head: &str, base: &str) -> bool {
    let tip_tree = git_ok(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{base}^{{tree}}"),
        ],
    );
    let merged = git_ok(
        dir,
        &["merge-tree", "--write-tree", "--no-messages", base, head],
    );
    tracing::debug!(%head, %base, ?tip_tree, ?merged, "the MR's change against its base");
    tip_tree.is_some() && merged == tip_tree
}

/// The detail line of an open MR [`change_in_base`].
fn obsolete_detail(which: &str, base: &str) -> String {
    format!("{which}: its change is in {base} already (merging it changes nothing)")
}

fn lock_changed(dir: &Path, at: &str, base: &str) -> Result<bool> {
    let mb = git(dir, &["merge-base", at, base])?;
    Ok(!git(dir, &["diff", "--name-only", &mb, at, "--", "flake.lock"])?.is_empty())
}

fn entry_lines(manifest: &Manifest, switched: Option<&Common>) -> String {
    if let Some(c) = switched {
        let mrs: Vec<String> = manifest
            .inputs
            .values()
            .map(|e| format!(", {}", MrRef::new(&e.repo, e.mr).link()))
            .collect();
        return format!(
            "flake.lock: {} at {}{}",
            c.input,
            short(&c.rev),
            mrs.concat()
        );
    }
    if manifest.is_empty() {
        return format!("no pending {MANIFEST_FILE} entries");
    }
    let entries: Vec<String> = manifest
        .inputs
        .iter()
        .map(|(p, e)| format!("{p} {}", MrRef::new(&e.repo, e.mr).link()))
        .collect();
    format!("{MANIFEST_FILE}: {}", entries.join(", "))
}

fn consumer_row(ctx: &Ctx, hops: &[Hop], ws: &Workspace, rows: &[Row], c: &Checkout) -> Row {
    let _span = tracing::debug_span!("checkout", name = %c.name).entered();
    let mut details = Vec::new();
    let result = (|| -> Result<(Verdict, ConsumerFacts)> {
        details.push(head_line(&c.dir)?);
        let switched = switched_common(ctx, c);
        let manifest = pending(ctx, ws, hops, c)?;
        details.push(entry_lines(&manifest, switched.as_ref()));
        let manifest = with_nested(ws, hops, &c.name, manifest);
        let base = ctx.config.base_for(&c.name).to_string();
        let base_branch = base.split_once('/').map_or(base.as_str(), |(_, b)| b);
        let remote = ctx.fetch(&c.dir, &base)?;
        let head = git(&c.dir, &["rev-parse", "HEAD"])?;
        let on = git_ok(&c.dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
        let topic = on.clone().filter(|b| b != base_branch);
        let head_at = match &on {
            Some(b) => format!("on {b}"),
            None if rev(&c.dir, &base).as_deref() == Some(head.as_str()) => {
                format!("detached at {base}")
            }
            None => format!("detached at {}", short(&head)),
        };
        let mut remote_head = match (&remote, &topic) {
            (Some(r), Some(b)) => rev(&c.dir, &format!("refs/remotes/{r}/{b}")),
            _ => None,
        };
        // Without a remote branch, an open AGit MR of the topic branch has
        // its head where the remote branch would.
        let mut agit = None;
        if let (Some(r), Some(t), None) = (&remote, &topic, &remote_head)
            && ctx.fetcher.enabled()
            && let Some(info) = ctx.agit_mr(&c.name, base_branch, t, &mut details)
        {
            remote_head = Some(ctx.agit_head(&c.dir, r, &info));
            agit = Some(MrRef::new(&c.name, info.number).link());
        }
        let head_in_base = ancestor(&c.dir, &head, &base) == Ok(true);
        let behind_base = on
            .as_ref()
            .filter(|_| !head_in_base)
            .and_then(|_| behind(&c.dir, &head, &base));
        if let Some(b) = &behind_base {
            details.push(b.describe(&base));
        }
        let state = remote_state(&c.dir, &head, remote_head.as_deref());
        let mut unpublished_inputs = Vec::new();
        for h in hops.iter().filter(|h| h.target == c.name) {
            let checkout = ws.checkouts.iter().find(|x| x.name == h.checkout);
            let Some(checkout) = checkout else { continue };
            let Some((repo, _)) = &checkout.shared else {
                continue;
            };
            let ch = git(&checkout.dir, &["rev-parse", "HEAD"])?;
            // Uncommitted changes are a change too: Nix builds them.
            let locks = switched.as_ref().is_some_and(|s| s.input == h.input_path);
            if (!locks && manifest.inputs.contains_key(&h.input_path))
                || (!is_dirty(&checkout.dir)?
                    && (h.locked.as_deref() == Some(ch.as_str())
                        || ancestor(&checkout.dir, &ch, ctx.config.base_for(repo)) == Ok(true)))
            {
                continue;
            }
            // A running experiment's branch, or one made from it, has no
            // entry: its row says so (and whether it is one, when that is
            // unknown).
            let on = git_ok(
                &checkout.dir,
                &["symbolic-ref", "--quiet", "--short", "HEAD"],
            );
            if ctx
                .under_experiment(repo, &checkout.dir, on.as_deref())
                .is_ok_and(|u| u.is_some())
            {
                continue;
            }
            unpublished_inputs.push(h.input_path.clone());
        }
        if !unpublished_inputs.is_empty() {
            let lacks = match &switched {
                Some(_) => "changed, not at the commit in flake.lock".to_string(),
                None => format!("changed without a {MANIFEST_FILE} entry"),
            };
            details.push(format!("{lacks}: {}", unpublished_inputs.join(", ")));
        }
        if let Ok(Some(lock)) = common_next::read_lock(&c.dir) {
            details.extend(ctx.next_behind(&lock));
        }
        let (remote_in_base, landing_pushed) = match &remote_head {
            Some(rh) => (
                ancestor(&c.dir, rh, &base) == Ok(true),
                landing_at(&c.dir, rh, &base)?,
            ),
            None => (false, false),
        };
        let local_lock_change =
            state == RemoteBranch::Behind && lock_changed(&c.dir, &head, &base)?;
        // The MR at the remote branch head. Not for a head already in the
        // base: that is landed by git alone, and an older merged MR can have
        // the same head (a new branch at master).
        let mut mr = match (&remote, &remote_head) {
            (Some(r), Some(rh)) if !remote_in_base => ctx.consumer_mr(&c.dir, r, &c.name, rh),
            _ => MrFacts::None,
        };
        let mut obsolete = match (&mr, &remote_head) {
            (
                MrFacts::Read {
                    read: MrRead::Open { .. } | MrRead::Closed { .. },
                    ..
                },
                Some(rh),
            ) => change_in_base(&c.dir, rh, &base),
            _ => false,
        };
        if let (Some(r), Some(b), Some(rh)) = (&remote, &topic, &remote_head)
            && *rh != head
        {
            let tracking = agit.clone().unwrap_or_else(|| format!("{r}/{b}"));
            details.push(format!("{tracking} is at {}", short(rh)));
        }
        match &mr {
            MrFacts::Read { number, read } => {
                let mr = MrRef::new(&c.name, *number);
                details.push(describe_mr(&mr, read));
                if obsolete {
                    details.push(obsolete_detail(&mr.link(), &base));
                }
            }
            MrFacts::NotLookedUp(why) => details.push(format!("MR: {why}")),
            _ => {}
        }
        // Its pull ref finds the MR whatever its base: no lookup by branch.
        let stacked = ctx.stacked(&c.name, base_branch, &mr, None, &mut details);
        let dirty = is_dirty(&c.dir)?;
        let mut workspace_mr = None;
        let mut merged_branch_mr = None;
        let mut branch_mr_error = None;
        if remote.is_some() && state == RemoteBranch::Missing && ctx.fetcher.enabled() {
            let ws_branch = ctx.ws_branch.clone();
            let clean_at_base = head_in_base && !dirty && unpublished_inputs.is_empty();
            // A topic branch at the base, gone on the remote (as a merge
            // deletes it, and a pruning fetch its tracking branch): landed
            // when its MR merged at HEAD, or HEAD has the merge commit.
            if clean_at_base
                && let Some(t) = &topic
                && let Some(info) =
                    ctx.branch_mr(&c.name, base_branch, t, &mut details, &mut branch_mr_error)
                && let PrState::Merged { merge_commit } = &info.state
                && (info.head_sha == head || ancestor(&c.dir, merge_commit, &head) == Ok(true))
            {
                let read = MrRead::Merged {
                    merge_commit: merge_commit.clone(),
                    head_ref: info.head_ref.clone(),
                    promotion: None,
                };
                let merged = MrRef::new(&c.name, info.number);
                details.push(format!(
                    "{}; {t} is gone on the remote{}",
                    mr_state(&merged, &read),
                    merged.line_end()
                ));
                mr = MrFacts::Read {
                    number: info.number,
                    read,
                };
            }
            // The forge's lookup by branch finds one MR of the name, which a
            // later MR of a reused branch (`swl bump`'s) hides: then the
            // merged MR whose head HEAD is, by its pull ref, when the branch
            // came from the remote at HEAD (not a new branch at the base).
            if clean_at_base
                && branch_mr_error.is_none()
                && !matches!(
                    mr,
                    MrFacts::Read {
                        read: MrRead::Merged { .. },
                        ..
                    }
                )
                && let (Some(t), Some(r)) = (&topic, &remote)
                && branch_record(&c.dir, t).as_deref() == Some(head.as_str())
                && let MrFacts::Read {
                    number,
                    read: read @ MrRead::Merged { .. },
                } = ctx.consumer_mr(&c.dir, r, &c.name, &head)
            {
                let merged = MrRef::new(&c.name, number);
                details.push(format!(
                    "{}; {t} is gone on the remote{}",
                    mr_state(&merged, &read),
                    merged.line_end()
                ));
                mr = MrFacts::Read { number, read };
            }
            // Closed as obsolete, its branch deleted then (as `swl land`
            // deletes swl bump's): the MR whose head HEAD is, by its pull
            // ref, when the branch came from the remote at HEAD.
            if !head_in_base
                && unpublished_inputs.is_empty()
                && mr == MrFacts::None
                && let (Some(t), Some(r)) = (&topic, &remote)
                && branch_record(&c.dir, t).as_deref() == Some(head.as_str())
                && let MrFacts::Read {
                    number,
                    read: read @ MrRead::Closed { .. },
                } = ctx.consumer_mr(&c.dir, r, &c.name, &head)
                && change_in_base(&c.dir, &head, &base)
            {
                let closed = MrRef::new(&c.name, number);
                details.push(format!(
                    "{}; {t} is gone on the remote{}",
                    mr_state(&closed, &read),
                    closed.line_end()
                ));
                details.push(obsolete_detail(&closed.link(), &base));
                mr = MrFacts::Read { number, read };
                obsolete = true;
            }
            let landed = matches!(
                mr,
                MrFacts::Read {
                    read: MrRead::Merged { .. },
                    ..
                }
            );
            match (&topic, ws_branch) {
                // At the base, not on the workspace's branch: is its MR open?
                (t, Some(b)) if clean_at_base && !landed && t.as_ref() != Some(&b) => {
                    match ctx.branch_mr(
                        &c.name,
                        base_branch,
                        &b,
                        &mut details,
                        &mut branch_mr_error,
                    ) {
                        Some(info) if info.state == PrState::Open || info.do_not_land() => {
                            let mr = MrRef::new(&c.name, info.number);
                            if !info.do_not_land() {
                                details.push(land_from_note(&mr, &b));
                            }
                            workspace_mr = Some((Box::new(info), b));
                        }
                        _ => {}
                    }
                }
                // Commits on a branch gone on the remote: did its MR merge
                // without them (as rebased)?
                (Some(t), _) if !head_in_base && !obsolete => {
                    if let Some(info) =
                        ctx.branch_mr(&c.name, base_branch, t, &mut details, &mut branch_mr_error)
                    {
                        let mr = MrRef::new(&c.name, info.number);
                        if info.do_not_land() {
                            workspace_mr = Some((Box::new(info), t.clone()));
                        } else if let PrState::Merged { merge_commit } = &info.state {
                            let merged =
                                format!("{}: merged as {}", mr.link(), short(merge_commit));
                            match ancestor(&c.dir, merge_commit, &head) {
                                Ok(true) => {}
                                Ok(false) => {
                                    details.push(format!(
                                    "{merged}; {t} is gone on the remote, and the merge does not \
                                     have HEAD's commits outside {base}: from before a rebase, or \
                                     new work for a new branch{}",
                                    mr.line_end()
                                ));
                                    merged_branch_mr =
                                        Some(MergedBranchMr::WithoutHead(info.number));
                                }
                                Err(e) => {
                                    details.push(format!(
                                        "{merged}; whether HEAD has it is unknown ({e}){}",
                                        mr.line_end()
                                    ));
                                    merged_branch_mr = Some(MergedBranchMr::Unknown(
                                        info.number,
                                        format!("{merged}, {e}"),
                                    ));
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        } else if remote.is_some()
            && state == RemoteBranch::Missing
            && !ctx.fetcher.enabled()
            && !head_in_base
            && let Some(t) = &topic
        {
            // Not fetching: whether the branch's MR merged (the commits
            // from before a rebase) is not known.
            details.push(format!("MR of {t}: {NO_FETCH_MR}"));
            merged_branch_mr = Some(MergedBranchMr::NotLookedUp(
                "--no-fetch does not look it up".into(),
            ));
        }
        // A pushed topic already in its base normally needs no MR lookup.
        // A marked one still refuses; common's merged MR may need promotion.
        if mr == MrFacts::None
            && head_in_base
            && remote_in_base
            && ctx.fetcher.enabled()
            && let (Some(t), Some(rh)) = (&topic, &remote_head)
            && let Some(info) =
                ctx.branch_mr(&c.name, base_branch, t, &mut details, &mut branch_mr_error)
            && info.head_sha == *rh
        {
            if info.do_not_land() {
                workspace_mr = Some((Box::new(info), t.clone()));
            } else if c.name == COMMON_REPO
                && let PrState::Merged { merge_commit } = &info.state
            {
                let read = MrRead::Merged {
                    merge_commit: merge_commit.clone(),
                    head_ref: info.head_ref.clone(),
                    promotion: None,
                };
                details.push(describe_mr(&MrRef::new(&c.name, info.number), &read));
                mr = MrFacts::Read {
                    number: info.number,
                    read,
                };
            }
        }
        let force_pushed = force_pushed_facts(
            &c.dir,
            &c.name,
            remote.as_deref(),
            topic.as_deref(),
            &head,
            remote_head.as_deref(),
            state,
        )?;
        let workspace_branch = match &topic {
            None => workspace_branch_at(&c.dir, ctx.ws_branch.as_deref(), &base, remote.as_deref()),
            Some(_) => None,
        };
        let mut facts = ConsumerFacts {
            name: c.name.clone(),
            base,
            topic,
            head_at,
            dirty,
            head_in_base,
            remote: state,
            force_pushed,
            workspace_branch,
            remote_in_base,
            local_lock_change,
            base_lock_moved: behind_base.is_some_and(|b| b.lock_moved),
            landing_pushed,
            obsolete,
            unpublished_inputs,
            entries: entry_verdicts(&manifest, rows),
            mr,
            workspace_mr,
            merged_branch_mr,
            branch_mr_error,
            promotion: None,
            stacked,
            switched: switched.is_some(),
            only_landing_fails: false,
        };
        facts.only_landing_fails = ctx.only_landing_fails(&facts);
        ctx.read_consumer_promotion(&c.dir, &mut facts, &mut details);
        let verdict = consumer_experiment_verdict(ctx, &facts, Some(&c.dir), &mut details)?;
        Ok((verdict, facts))
    })();
    match result {
        Ok((verdict, facts)) => Row {
            name: c.name.clone(),
            follows: None,
            under: Vec::new(),
            verdict,
            details,
            facts: RowFacts::Consumer(facts),
        },
        Err(e) => Row::unknown(&c.name, e, details),
    }
}

/// A consumer's verdict: [`consumer_verdict`], but for common's own MR of a
/// running experiment, or its checkout (in `dir`) on or made from one's
/// branch, with a detail line; with local work, a flag that it belongs on
/// master.
fn consumer_experiment_verdict(
    ctx: &Ctx,
    f: &ConsumerFacts,
    dir: Option<&Path>,
    details: &mut Vec<String>,
) -> Result<Verdict> {
    let v = consumer_verdict(f);
    if v.stage == Stage::DoNotLand {
        return Ok(v);
    }
    let under = match dir {
        Some(dir) if !f.head_in_base => {
            match ctx.under_experiment(&f.name, dir, f.topic.as_deref()) {
                Ok(under) => under,
                Err(e) => {
                    let which = f.topic.as_deref().unwrap_or("HEAD");
                    details.push(format!("the branch {which}: {e:#}"));
                    None
                }
            }
        }
        _ => None,
    };
    let mut inputs = Vec::new();
    if let MrFacts::Read { number, read } = &f.mr {
        inputs = ctx.experiment(&f.name, read)?;
        if !inputs.is_empty() {
            let mr = MrRef::new(&f.name, *number);
            details.push(experiment_detail(&mr.link(), Some(&mr), &inputs));
        }
    }
    let Some(under) = under else {
        return Ok(match inputs.is_empty() {
            true => v,
            false => experiment_verdict(inputs),
        });
    };
    if inputs.is_empty() {
        details.push(experiment_detail(
            &format!("the branch {}", under.branch),
            None,
            &under.inputs,
        ));
        inputs = under.inputs.clone();
    }
    Ok(match under.ahead || f.dirty {
        true => {
            details.push(local_work_detail(&under, f.topic.as_deref(), f.dirty));
            local_work_verdict(inputs)
        }
        false => experiment_verdict(inputs),
    })
}

/// The verdicts of a manifest's entries, from the rows that follow their MRs.
fn entry_verdicts(manifest: &Manifest, rows: &[Row]) -> Vec<(MrRef, Verdict)> {
    manifest
        .inputs
        .values()
        .map(|e| {
            let which = format!("{}#{}", e.repo, e.mr);
            let v = rows
                .iter()
                .find(|r| r.follows.as_deref() == Some(which.as_str()))
                .map(|r| r.verdict.clone())
                .unwrap_or_else(|| verdict(Stage::Unknown("no row".into()), "-", Waits::Nobody));
            (MrRef::new(&e.repo, e.mr), v)
        })
        .collect()
}

/// Marks the rows that follow `which` done, when the consumers that name it
/// have all landed: a merged entry needs nothing more.
fn finish_landed_entry(rows: &mut [Row], which: &str, consumers: &[&str]) {
    let landed = |name: &str| {
        rows.iter()
            .any(|r| r.name == name && r.follows.is_none() && r.verdict.stage == Stage::Landed)
    };
    if consumers.is_empty() || !consumers.iter().all(|c| landed(c)) {
        return;
    }
    for r in rows.iter_mut() {
        if r.follows.as_deref() == Some(which)
            && matches!(r.verdict.stage, Stage::Merged | Stage::Promoted)
        {
            r.verdict = verdict(Stage::Landed, "-", Waits::Nobody);
            r.details
                .push(format!("landed in {}", consumers.join(", ")));
        }
    }
}

/// Marks a shared checkout's row landed when its MR is promoted, waiting
/// only for `swl land`, and every consumer's base already locks a rev that
/// has its HEAD: the change landed, while the workspace's consumer checkout
/// may still lock the rev from before. Run after the consumer rows, which
/// wait for the row as it was.
fn finish_landed_in_bases(ctx: &Ctx, ws: &Workspace, hops: &[Hop], row: &mut Row) {
    let RowFacts::Shared(facts) = &row.facts else {
        return;
    };
    if row.verdict.stage != Stage::Promoted || !row.verdict.landable || facts.dirty {
        return;
    }
    let Some(c) = ws.checkouts.iter().find(|c| c.name == row.name) else {
        return;
    };
    let Some(head) = git_ok(&c.dir, &["rev-parse", "HEAD"]) else {
        return;
    };
    let mut lines = Vec::new();
    for h in hops
        .iter()
        .filter(|h| h.checkout == c.name && h.target_is_consumer)
    {
        let Some(target) = ws.checkouts.iter().find(|t| t.name == h.target) else {
            return;
        };
        let base = ctx.config.base_for(&h.target);
        let Some(locked) = base_locked_rev(&target.dir, base, &h.input_path) else {
            return;
        };
        if ancestor(&c.dir, &head, &locked) != Ok(true) {
            return;
        }
        lines.push(format!(
            "landed in {}: {base} locks {} at {}",
            h.target,
            h.input_path,
            short(&locked)
        ));
    }
    if lines.is_empty() {
        return;
    }
    row.verdict = verdict(Stage::Landed, "-", Waits::Nobody);
    row.details.extend(lines);
}

/// The rev that the `flake.lock` of `base` (`origin/master`) in the
/// checkout `dir` locks at `input_path`, as last fetched.
fn base_locked_rev(dir: &Path, base: &str, input_path: &str) -> Option<String> {
    let text = git_ok(dir, &["show", &format!("{base}:flake.lock")])?;
    let path: Vec<String> = input_path.split('/').map(str::to_string).collect();
    Lock::parse(&text).ok()?.locked_rev(&path)
}

/// A row for a manifest entry without a checkout: the MR alone.
fn mr_row(
    ctx: &Ctx,
    consumer: &str,
    path: &str,
    entry: &Entry,
    declared: &dyn Fn() -> Result<Declared, String>,
) -> Row {
    let which = format!("{}#{}", entry.repo, entry.mr);
    let dir = ctx.config.repo(&entry.repo).ok().map(|r| r.source.clone());
    if let Some(dir) = &dir
        && let Err(e) = ctx.fetch(dir, ctx.config.base_for(&entry.repo))
    {
        let mut row = Row::unknown(&which, e, vec![format!("{consumer}: {path}")]);
        row.follows = Some(which);
        row.under = vec![(consumer.to_string(), path.to_string())];
        return row;
    }
    let read = ctx.read_mr(
        &entry.repo,
        entry.mr,
        Some((dir.as_deref(), declared)),
        dir.as_deref(),
    );
    let mr = MrRef::new(&entry.repo, entry.mr);
    let mut details = vec![format!("{consumer}: {path}"), describe_mr(&mr, &read)];
    let mut verdict = mr_verdict(&mr.link(), &read, consumer);
    if verdict.stage != Stage::DoNotLand {
        let base = ctx.config.base_for(&entry.repo);
        let base_branch = base.split_once('/').map_or(base, |(_, b)| b);
        let own = MrFacts::Read {
            number: entry.mr,
            read: read.clone(),
        };
        if let Some(s) = ctx.stacked(&entry.repo, base_branch, &own, None, &mut details) {
            verdict = stacked_verdict(&s);
        }
    }
    // An open MR's head, when the source has it, against the base.
    if verdict.stage != Stage::DoNotLand
        && let (Some(dir), MrRead::Open { info, .. }) = (&dir, &read)
        && let Some(b) = behind(dir, &info.head_sha, ctx.config.base_for(&entry.repo))
    {
        details.push(b.describe(ctx.config.base_for(&entry.repo)));
        if b.lock_moved && !matches!(verdict.stage, Stage::Stacked(_)) {
            verdict = refresh_first(verdict);
        }
    }
    match if verdict.stage == Stage::DoNotLand {
        Ok(Vec::new())
    } else {
        ctx.experiment(&entry.repo, &read)
    } {
        Ok(inputs) if inputs.is_empty() => {}
        Ok(inputs) => {
            details.push(experiment_detail(&mr.link(), Some(&mr), &inputs));
            verdict = experiment_verdict(inputs);
        }
        Err(e) => {
            let mut row = Row::unknown(&which, e, details);
            row.follows = Some(which);
            row.under = vec![(consumer.to_string(), path.to_string())];
            return row;
        }
    }
    Row {
        details,
        verdict,
        follows: Some(which.clone()),
        under: vec![(consumer.to_string(), path.to_string())],
        name: which,
        facts: RowFacts::Entry {
            repo: entry.repo.clone(),
            read,
        },
    }
}

pub fn run(
    ws: &Workspace,
    config: &Config,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
) -> Result<()> {
    let rows = collect_named(ws, config, reader, fetcher, true)?;
    crate::status_tree::print(&rows);
    if let Some(why) = holds_no_change(ws, &rows) {
        let _ = writeln!(anstream::stdout(), "\n{why}");
    }
    print_lines(&behind_promoted_lines(config, fetcher, &consumers(ws)));
    print_versions(ws);
    Ok(())
}

/// The workspace's rows and the lines that `swl status` prints of them,
/// but the versions of swl: for `swl status --follow`.
pub fn look(
    ws: &Workspace,
    config: &Config,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
) -> Result<(Vec<Row>, Vec<String>)> {
    let rows = collect_named(ws, config, reader, fetcher, false)?;
    let mut lines = crate::status_tree::lines(&rows);
    if let Some(why) = holds_no_change(ws, &rows) {
        lines.push(String::new());
        lines.push(why);
    }
    lines.extend(behind_promoted_lines(config, fetcher, &consumers(ws)));
    Ok((rows, lines))
}

/// The workspace's rows ([`collect`]), a misnamed checkout noted: on
/// stderr with the fix, and on the row whose input is not overridden (or
/// of the shared checkout that overrides nothing) without it.
fn collect_named(
    ws: &Workspace,
    config: &Config,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
    inherited_failures: bool,
) -> Result<Vec<Row>> {
    let mut rows = collect_rows(ws, config, reader, fetcher, inherited_failures)?;
    for m in crate::env::warn_misnamed(ws, config, "swl") {
        if let Some(row) = rows.iter_mut().find(|r| r.name == m.row()) {
            row.details.push(m.text());
        }
    }
    Ok(rows)
}

/// The workspace's consumer checkouts' names.
fn consumers(ws: &Workspace) -> Vec<&str> {
    ws.checkouts
        .iter()
        .filter(|c| c.is_consumer())
        .map(|c| c.name.as_str())
        .collect()
}

fn print_lines(lines: &[String]) {
    let mut stdout = anstream::stdout();
    for l in lines {
        let _ = writeln!(stdout, "{l}");
    }
}

/// After the rows: the consumers `repos` of the change whose base locks
/// common behind its promotion branch ([`behind_promoted`]), under a
/// heading, the branch read from them alone, so that no other consumer is
/// fetched; then common's master ahead of that branch, if it is (read
/// from the same fetch of common). Each after a blank line. Nothing when
/// neither, when the change has no consumer of common, or when that cannot
/// be read: the rows say what cannot.
fn behind_promoted_lines(config: &Config, fetcher: &Fetcher, repos: &[&str]) -> Vec<String> {
    let repos: Vec<&str> = repos
        .iter()
        .copied()
        .filter(|r| *r != COMMON_REPO)
        .collect();
    if repos.is_empty() {
        return Vec::new();
    }
    let tip = match behind_promoted::promoted_tip_of(config, fetcher, &repos, "swl status") {
        Ok(tip) => tip,
        Err(e) => {
            tracing::debug!(error = %format!("{e:#}"), "no consumer is shown behind the promoted common");
            return Vec::new();
        }
    };
    let bases: Vec<_> = repos
        .iter()
        .map(|r| (r.to_string(), crate::bump::base_lock(config, fetcher, r)))
        .collect();
    let behind = behind_promoted::base_lines(config, &bases, &tip);
    let mut out = Vec::new();
    if !behind.is_empty() {
        out.push(String::new());
        out.push(behind_promoted::heading(&tip));
        out.extend(behind);
    }
    if let Some(u) = tip.unpromoted() {
        out.push(String::new());
        out.push(u.line);
    }
    out
}

/// When no consumer checkout of the workspace holds a change, why: each is
/// at its base (`no change` or `not a change`), without commits of its own
/// or a pushed branch, so `swl land` has nothing to land.
pub fn holds_no_change(ws: &Workspace, rows: &[Row]) -> Option<String> {
    let mut at = Vec::new();
    for c in ws.checkouts.iter().filter(|c| c.is_consumer()) {
        let row = rows
            .iter()
            .find(|r| r.name == c.name && r.follows.is_none())?;
        match &row.verdict.stage {
            Stage::NoChange(_) | Stage::NotAChange(_) => {
                at.push(format!("{}: {}", c.name, row.verdict.stage))
            }
            _ => return None,
        }
    }
    (!at.is_empty()).then(|| {
        format!(
            "no consumer checkout holds a change: none has commits of its own or a pushed \
             branch ({})",
            at.join("; ")
        )
    })
}

/// After the rows: the running swl's version and that of the swl the
/// wrappers exec, with a warning when they differ.
fn print_versions(ws: &Workspace) {
    let exe = crate::swl_exe().unwrap_or_else(|_| PathBuf::from("swl"));
    let (lines, warning) = crate::version::status_lines(
        &crate::version::line(),
        &exe,
        &crate::version::wrapped(&ws.root),
    );
    let mut stdout = anstream::stdout();
    let _ = writeln!(stdout);
    for l in lines {
        let _ = writeln!(stdout, "{}", style::paint(style::DIM, l));
    }
    if let Some(w) = warning {
        style::tell("swl status", Tone::Warn, w);
    }
}

/// The rows of a workspace: shared checkouts, entries without one, then
/// consumers.
pub fn collect(
    ws: &Workspace,
    config: &Config,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
) -> Result<Vec<Row>> {
    collect_rows(ws, config, reader, fetcher, false)
}

/// [`collect`], comparing failing CI's builds with the merge base's when
/// `inherited_failures`.
fn collect_rows(
    ws: &Workspace,
    config: &Config,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
    inherited_failures: bool,
) -> Result<Vec<Row>> {
    let ctx = Ctx {
        config,
        ws_branch: ws.branch(config),
        reader,
        fetcher,
        nix: OnceCell::new(),
        experiments: OnceCell::new(),
        inherited_failures,
    };
    let hops = hops(ws, config)?;
    let mut manifests = BTreeMap::new();
    for c in ws.checkouts.iter().filter(|c| c.is_consumer()) {
        if let Ok(m) = pending(&ctx, ws, &hops, c) {
            let m = with_nested(ws, &hops, &c.name, m);
            if !m.is_empty() {
                manifests.insert(c.name.clone(), m);
            }
        }
    }
    let mut rows = Vec::new();
    for c in &ws.checkouts {
        if let Some((repo, _)) = &c.shared {
            rows.push(shared_row(&ctx, ws, &hops, &manifests, c, repo));
        }
    }
    // Entries whose MR no checkout follows.
    for (consumer, m) in &manifests {
        for (path, e) in &m.inputs {
            let which = format!("{}#{}", e.repo, e.mr);
            if let Some(r) = rows
                .iter_mut()
                .find(|r| r.follows.as_deref() == Some(which.as_str()))
            {
                let at = (consumer.clone(), path.clone());
                if !matches!(r.facts, RowFacts::Shared(_)) && !r.under.contains(&at) {
                    r.under.push(at);
                }
                continue;
            }
            let declared = || match declaring_flake(ws, &hops, consumer, path) {
                Some(src) => ctx.declared(&src, last_segment(path)),
                None => Err(format!("no flake in the workspace declares {path}")),
            };
            rows.push(mr_row(&ctx, consumer, path, e, &declared));
        }
    }
    for c in ws.checkouts.iter().filter(|c| c.is_consumer()) {
        let row = consumer_row(&ctx, &hops, ws, &rows, c);
        rows.push(row);
    }
    for r in rows.iter_mut() {
        finish_landed_in_bases(&ctx, ws, &hops, r);
    }
    let mut named: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (consumer, m) in &manifests {
        for e in m.inputs.values() {
            named
                .entry(format!("{}#{}", e.repo, e.mr))
                .or_default()
                .push(consumer);
        }
    }
    for (which, consumers) in &named {
        finish_landed_entry(&mut rows, which, consumers);
    }
    rows.iter().for_each(Row::log);
    Ok(rows)
}

/// `swl status --from <consumer>#<MR>`: the published change, without a
/// workspace: the consumer MR from git and the forge, and a row per
/// swl.toml entry from the forge.
pub fn run_from(
    config: &Config,
    from: &str,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
) -> Result<()> {
    crate::status_tree::print(&collect_from_rows(config, from, reader, fetcher, true)?);
    let (consumer, _) = parse_from(from)?;
    print_lines(&behind_promoted_lines(
        config,
        fetcher,
        &[consumer.as_str()],
    ));
    Ok(())
}

/// The rows of the published consumer MR `from` and the lines that `swl
/// status --from` prints of them: for `swl status --follow`.
pub fn look_from(
    config: &Config,
    from: &str,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
) -> Result<(Vec<Row>, Vec<String>)> {
    let rows = collect_from(config, from, reader, fetcher)?;
    let mut lines = crate::status_tree::lines(&rows);
    let (consumer, _) = parse_from(from)?;
    lines.extend(behind_promoted_lines(config, fetcher, &[consumer.as_str()]));
    Ok((rows, lines))
}

/// The rows of a published consumer MR: one per entry, then the consumer.
pub fn collect_from(
    config: &Config,
    from: &str,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
) -> Result<Vec<Row>> {
    collect_from_rows(config, from, reader, fetcher, false)
}

/// [`collect_from`], comparing failing CI's builds with the merge base's
/// when `inherited_failures`.
fn collect_from_rows(
    config: &Config,
    from: &str,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
    inherited_failures: bool,
) -> Result<Vec<Row>> {
    let ctx = Ctx {
        config,
        ws_branch: None,
        reader,
        fetcher,
        nix: OnceCell::new(),
        experiments: OnceCell::new(),
        inherited_failures,
    };
    let (consumer, n) = parse_from(from)?;
    let mr = MrRef::new(&consumer, n);
    let (source, remote) = source_remote(config, &consumer)?;
    let base = config.base_for(&consumer).to_string();
    let pull = format!("refs/pull/{n}/head");
    let refs = git(&source, &["ls-remote", &remote, &pull, "refs/heads/*"])
        .with_context(|| format!("reading {} from {remote}", mr.mention()))?;
    let refs = parse_ls_remote(&refs);
    let head = refs
        .iter()
        .find(|(_, r)| *r == pull)
        .map(|(sha, _)| sha.clone())
        .ok_or_else(|| anyhow!("{}: no {pull} on the forge: no such MR", mr.mention()))?;
    let mut branches: Vec<&str> = refs
        .iter()
        .filter(|(sha, _)| *sha == head)
        .filter_map(|(_, r)| r.strip_prefix("refs/heads/"))
        .collect();
    // An AGit MR has no branch: its topic stands for one.
    let read = ctx.read_mr(&consumer, n, None, Some(&source));
    let agit = match &read {
        MrRead::Open { info, .. } | MrRead::Closed { info } => info.agit.clone(),
        _ => None,
    };
    if let Some(a) = &agit {
        branches = vec![a.topic.as_str()];
    }
    fetcher.fetch(&source, &remote)?;
    if fetcher.enabled() {
        git(&source, &["fetch", "--quiet", &remote, &pull])?;
    }
    if rev(&source, &head).is_none() {
        bail!(
            "{}: its head {} is not in {}; rerun without --no-fetch",
            mr.mention(),
            short(&head),
            source.display()
        );
    }
    let file = format!("{head}:{MANIFEST_FILE}");
    let mut manifest = if git_ok(&source, &["cat-file", "-e", &file]).is_some() {
        Manifest::parse(&git(&source, &["show", &file])?)
            .with_context(|| format!("{}: parsing {MANIFEST_FILE}", mr.mention()))?
    } else {
        Manifest::default()
    };
    let switched = lock_at(&source, &head)?.and_then(|l| switched::switched(config, &l));
    if let Some(common) = &switched
        && fetcher.enabled()
        && let Some(p) =
            switched::open_common_mr(reader, &mr, branches.first().copied().unwrap_or_default())?
    {
        let entry = Entry {
            repo: COMMON_REPO.to_string(),
            mr: p.number,
        };
        manifest.inputs.entry(common.input.clone()).or_insert(entry);
    }

    let mut rows = Vec::new();
    for (path, e) in &manifest.inputs {
        // The flake that declares the input: the consumer at the MR head for a
        // root input; for a nested one, the parent entry's MR head.
        let declared = || -> Result<Declared, String> {
            match path.rsplit_once('/') {
                None => ctx.declared(
                    &FlakeSource::Git {
                        dir: source.clone(),
                        rev: head.clone(),
                    },
                    path,
                ),
                Some((parent, name)) => {
                    let pe = manifest.inputs.get(parent).ok_or_else(|| {
                        format!("{parent} has no entry to read its flake.nix from")
                    })?;
                    let dir = config
                        .repo(&pe.repo)
                        .map_err(|e| format!("{e:#}"))?
                        .source
                        .clone();
                    let info = reader
                        .pr(&pe.repo, pe.mr)
                        .map_err(|e| format!("{e:#}"))?
                        .ok_or_else(|| {
                            format!(
                                "{}: {}",
                                MrRef::new(&pe.repo, pe.mr).mention(),
                                reader.not_found()
                            )
                        })?;
                    let at = match info.state {
                        PrState::Merged { merge_commit } => merge_commit,
                        _ => info.head_sha,
                    };
                    ctx.declared(&FlakeSource::Git { dir, rev: at }, name)
                }
            }
        };
        rows.push(mr_row(&ctx, &consumer, path, e, &declared));
    }

    let mut details = vec![
        format!(
            "{pull} at {}, {}",
            short(&head),
            match (&agit, branches.as_slice()) {
                (Some(a), _) => format!("the AGit MR of {}/{}", a.pusher, a.topic),
                (None, []) => "the head of no branch".to_string(),
                (None, bs) => format!("the head of {}", bs.join(", ")),
            }
        ),
        entry_lines(&manifest, switched.as_ref()),
    ];
    details.push(describe_mr(&mr, &read));
    let head_in_base = ancestor(&source, &head, &base) == Ok(true);
    let behind_base = (!head_in_base)
        .then(|| behind(&source, &head, &base))
        .flatten();
    if let Some(b) = &behind_base {
        details.push(b.describe(&base));
    }
    if let Ok(Some(lock)) = lock_at(&source, &head) {
        details.extend(ctx.next_behind(&lock));
    }
    let obsolete = matches!(read, MrRead::Open { .. } | MrRead::Closed { .. })
        && !head_in_base
        && change_in_base(&source, &head, &base);
    if obsolete {
        details.push(obsolete_detail(&mr.link(), &base));
    }
    let base_branch = base.split_once('/').map_or(base.as_str(), |(_, b)| b);
    let own = MrFacts::Read {
        number: n,
        read: read.clone(),
    };
    let stacked = ctx.stacked(&consumer, base_branch, &own, None, &mut details);
    let row = (|| -> Result<(Verdict, ConsumerFacts)> {
        let landing_pushed = landing_at(&source, &head, &base)?;
        let mut facts = ConsumerFacts {
            name: consumer.clone(),
            base: base.clone(),
            topic: Some(branches.first().map_or("(gone)", |b| b).to_string()),
            head_at: format!("on {}", branches.first().map_or("(gone)", |b| b)),
            dirty: false,
            head_in_base,
            remote: if branches.is_empty() {
                RemoteBranch::Other
            } else {
                RemoteBranch::Same
            },
            force_pushed: None,
            workspace_branch: None,
            remote_in_base: head_in_base,
            local_lock_change: false,
            base_lock_moved: behind_base.is_some_and(|b| b.lock_moved),
            landing_pushed,
            obsolete,
            unpublished_inputs: Vec::new(),
            entries: entry_verdicts(&manifest, &rows),
            mr: MrFacts::Read { number: n, read },
            workspace_mr: None,
            merged_branch_mr: None,
            branch_mr_error: None,
            promotion: None,
            stacked,
            switched: switched.is_some(),
            only_landing_fails: false,
        };
        facts.only_landing_fails = ctx.only_landing_fails(&facts);
        ctx.read_consumer_promotion(&source, &mut facts, &mut details);
        let verdict = consumer_experiment_verdict(&ctx, &facts, None, &mut details)?;
        Ok((verdict, facts))
    })();
    // The MR head is the head of no branch: unknown, unless landed or
    // common's merged MR to promote.
    let headless = branches.is_empty()
        && row.as_ref().is_ok_and(|(v, f)| {
            !matches!(v.stage, Stage::Landed | Stage::DoNotLand) && f.promotion.is_none()
        });
    rows.push(match row {
        Ok((_, facts)) if headless => Row {
            name: consumer.clone(),
            follows: None,
            under: Vec::new(),
            verdict: verdict(
                Stage::Unknown(format!(
                    "the MR head {} is the head of no branch: the branch moved on (Forgejo has not updated the MR yet), or its branch is gone",
                    short(&head)
                )),
                format!("check {} on the forge", mr.link()),
                Waits::Anyone,
            ),
            details,
            facts: RowFacts::Consumer(facts),
        },
        Ok((verdict, facts)) => Row {
            name: consumer.clone(),
            follows: None,
            under: Vec::new(),
            verdict,
            details,
            facts: RowFacts::Consumer(facts),
        },
        Err(e) => Row::unknown(&consumer, e, details),
    });
    let entries: Vec<String> = manifest
        .inputs
        .values()
        .map(|e| format!("{}#{}", e.repo, e.mr))
        .collect();
    for which in &entries {
        finish_landed_entry(&mut rows, which, &[consumer.as_str()]);
    }
    rows.iter().for_each(Row::log);
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(draft: bool) -> PrInfo {
        PrInfo {
            agit: None,
            number: 1,
            state: PrState::Open,
            head_sha: "h".into(),
            head_ref: "sl-1-x".into(),
            title: "t".into(),
            draft,
            base_ref: None,
            head_repo: None,
            merge_base: None,
        }
    }

    fn shared() -> SharedFacts {
        SharedFacts {
            repo: "swan-lake-common".into(),
            base: "origin/master".into(),
            branch: Some("sl-1-x".into()),
            dirty: false,
            head_in_base: false,
            in_locked: false,
            remote: RemoteBranch::Same,
            force_pushed: None,
            consumers: vec!["swan-lake".into()],
            missing_entry: Vec::new(),
            mr: MrFacts::None,
            base_lock_moved: false,
            workspace_branch: None,
            stacked: None,
        }
    }

    fn read(read: MrRead) -> MrFacts {
        MrFacts::Read { number: 1, read }
    }

    fn open(draft: bool, ci: Option<CiState>) -> MrFacts {
        read(MrRead::Open {
            info: pr(draft),
            ci: Ok(ci),
            inherited: None,
        })
    }

    /// An open draft MR titled `title`.
    fn open_titled(title: &str, ci: Option<CiState>) -> MrFacts {
        read(MrRead::Open {
            info: PrInfo {
                title: title.into(),
                ..pr(true)
            },
            ci: Ok(ci),
            inherited: None,
        })
    }

    fn merged(on_forge: Result<bool, String>, source: Option<Result<bool, String>>) -> MrFacts {
        read(MrRead::Merged {
            merge_commit: "m".into(),
            head_ref: "x".into(),
            promotion: Some(Promotion {
                branch: "swan-lake-current".into(),
                on_forge,
                declared_source: source.map(|s| ("https://github.com/x".into(), s)),
            }),
        })
    }

    fn sv(f: SharedFacts) -> (String, String, Waits) {
        let v = shared_verdict(&f);
        (v.stage.to_string(), v.next, v.waits)
    }

    #[test]
    fn a_branch_whose_mr_was_force_pushed_elsewhere_is_no_publish_unless_it_has_its_own() {
        let fp = |local: &[&str], behind| ForcePushed {
            checkout: "swan-lake-common@lib".into(),
            branch: "sl-1-x".into(),
            tracking: "origin/sl-1-x".into(),
            recorded: "0123456789abcdef0123456789abcdef01234567".into(),
            local: local.iter().map(|l| l.to_string()).collect(),
            behind,
        };
        let other = |fp| SharedFacts {
            remote: RemoteBranch::Other,
            force_pushed: Some(fp),
            mr: open(false, None),
            ..shared()
        };
        assert_eq!(
            sv(other(fp(&[], false))),
            (
                "MR force-pushed elsewhere; superseded".into(),
                "git -C swan-lake-common@lib reset --keep origin/sl-1-x".into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            sv(other(fp(&[], true))),
            (
                "MR force-pushed elsewhere; behind".into(),
                "git -C swan-lake-common@lib merge --ff-only origin/sl-1-x".into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            sv(other(fp(&["abc local"], false))),
            (
                "needs publish".into(),
                "its MR was force-pushed elsewhere: git -C swan-lake-common@lib rebase --onto \
                 origin/sl-1-x 0123456789ab sl-1-x, then swl publish swan-lake"
                    .into(),
                Waits::Anyone
            )
        );
    }

    #[test]
    fn a_stacked_mr_is_to_land_its_parent_then_retarget_unless_local_work_comes_first() {
        let stacked = Some(Stacked {
            repo: "swan-lake-common".into(),
            number: 2,
            onto: "sl-1-a".into(),
            base: "master".into(),
            parent: Some(1),
        });
        let want = (
            "MR stacked onto sl-1-a".to_string(),
            "land swan-lake-common#1 first, then retarget swan-lake-common#2 to master".into(),
            Waits::Anyone,
        );
        for remote in [RemoteBranch::Same, RemoteBranch::Behind] {
            let f = SharedFacts {
                mr: open(false, Some(CiState::Green)),
                stacked: stacked.clone(),
                remote,
                ..shared()
            };
            assert_eq!(sv(f), want);
        }
        let f = SharedFacts {
            remote: RemoteBranch::Missing,
            stacked: stacked.clone(),
            ..shared()
        };
        assert_eq!(sv(f).0, "local");
        let f = ConsumerFacts {
            mr: open(false, Some(CiState::Green)),
            stacked: stacked.map(|s| Stacked {
                repo: "swan-lake".into(),
                ..s
            }),
            ..consumer()
        };
        assert_eq!(
            cv(f),
            (
                want.0,
                "land swan-lake#1 first, then retarget swan-lake#2 to master".into(),
                Waits::Anyone
            )
        );
    }

    #[test]
    fn shared_stages_in_order() {
        let s = |f: SharedFacts| sv(f).0;
        assert_eq!(
            s(SharedFacts {
                remote: RemoteBranch::Missing,
                ..shared()
            }),
            "local"
        );
        assert_eq!(
            s(SharedFacts {
                branch: None,
                ..shared()
            }),
            "local"
        );
        assert_eq!(
            sv(SharedFacts {
                remote: RemoteBranch::Behind,
                mr: open(false, None),
                ..shared()
            }),
            (
                "needs publish".into(),
                "swl publish swan-lake".into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            s(SharedFacts {
                missing_entry: vec!["nixos-config".into()],
                mr: open(false, None),
                ..shared()
            }),
            "needs publish"
        );
        assert_eq!(s(shared()), "needs publish");
        assert_eq!(
            sv(SharedFacts {
                mr: open(true, Some(CiState::Green)),
                ..shared()
            }),
            (
                "MR open (draft)".into(),
                "mark swan-lake-common#1 ready".into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            sv(SharedFacts {
                mr: open(false, Some(CiState::Pending)),
                ..shared()
            })
            .2,
            Waits::Nobody
        );
        assert_eq!(
            sv(SharedFacts {
                mr: open(false, Some(CiState::Green)),
                ..shared()
            }),
            (
                "CI green".into(),
                "merge swan-lake-common#1".into(),
                Waits::Owner
            )
        );
        assert_eq!(
            sv(SharedFacts {
                mr: merged(Ok(false), None),
                ..shared()
            }),
            (
                "merged".into(),
                "promote swan-lake-current".into(),
                Waits::Owner
            )
        );
        let mirror_pending = shared_verdict(&SharedFacts {
            mr: merged(Ok(true), Some(Ok(false))),
            ..shared()
        });
        assert_eq!(mirror_pending.stage, Stage::Promoted);
        assert_eq!(mirror_pending.waits, Waits::Nobody);
        assert!(!mirror_pending.landable);
        let promoted = shared_verdict(&SharedFacts {
            mr: merged(Ok(true), Some(Ok(true))),
            ..shared()
        });
        assert!(promoted.landable);
        // Only the owner lands.
        assert_eq!(
            (promoted.next.as_str(), promoted.waits),
            ("swl land", Waits::Owner)
        );
        // A merged MR wins over a detached or deleted branch.
        assert_eq!(
            s(SharedFacts {
                branch: None,
                remote: RemoteBranch::Missing,
                mr: merged(Ok(true), None),
                ..shared()
            }),
            "promoted"
        );
    }

    #[test]
    fn shared_without_an_mr_or_readable_forge() {
        let s = |f: SharedFacts| sv(f).0;
        assert_eq!(
            s(SharedFacts {
                in_locked: true,
                ..shared()
            }),
            "no MR needed (in the rev swan-lake locks)"
        );
        assert_eq!(
            s(SharedFacts {
                in_locked: true,
                dirty: true,
                ..shared()
            }),
            "local"
        );
        assert_eq!(
            sv(SharedFacts {
                head_in_base: true,
                ..shared()
            }),
            (
                "no MR needed (in origin/master)".into(),
                "bump the lock in swan-lake by hand".into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            s(SharedFacts {
                mr: read(MrRead::NotFound("not readable".into())),
                ..shared()
            }),
            "pushed"
        );
        assert_eq!(
            s(SharedFacts {
                mr: read(MrRead::Error("forge API unreachable".into())),
                ..shared()
            }),
            "unknown (forge API unreachable)"
        );
        assert_eq!(
            s(SharedFacts {
                mr: MrFacts::Conflict(vec![1, 2]),
                ..shared()
            }),
            "unknown (the consumers' swl.toml name different MRs: swan-lake-common#1, \
             swan-lake-common#2)"
        );
        assert_eq!(
            s(SharedFacts {
                mr: read(MrRead::Closed {
                    info: PrInfo {
                        agit: None,
                        state: PrState::ClosedUnmerged,
                        ..pr(false)
                    }
                }),
                ..shared()
            }),
            "needs publish"
        );
    }

    fn consumer() -> ConsumerFacts {
        ConsumerFacts {
            name: "swan-lake".into(),
            base: "origin/master".into(),
            topic: Some("sl-1-x".into()),
            head_at: "on sl-1-x".into(),
            dirty: false,
            head_in_base: false,
            remote: RemoteBranch::Same,
            force_pushed: None,
            workspace_branch: None,
            remote_in_base: false,
            local_lock_change: false,
            base_lock_moved: false,
            landing_pushed: false,
            obsolete: false,
            unpublished_inputs: Vec::new(),
            entries: Vec::new(),
            mr: MrFacts::None,
            workspace_mr: None,
            merged_branch_mr: None,
            branch_mr_error: None,
            promotion: None,
            stacked: None,
            switched: false,
            only_landing_fails: false,
        }
    }

    fn cv(f: ConsumerFacts) -> (String, String, Waits) {
        let v = consumer_verdict(&f);
        (v.stage.to_string(), v.next, v.waits)
    }

    #[test]
    fn an_open_consumer_mr_whose_change_is_in_its_base_is_obsolete() {
        let obsolete = (
            "obsolete: its change is in origin/master".to_string(),
            "close swan-lake#1".to_string(),
            Waits::Anyone,
        );
        for ci in [Some(CiState::Pending), Some(CiState::Green), None] {
            assert_eq!(
                cv(ConsumerFacts {
                    obsolete: true,
                    mr: open(false, ci.clone()),
                    ..consumer()
                }),
                obsolete,
                "{ci:?}"
            );
        }
        assert_eq!(
            cv(ConsumerFacts {
                obsolete: true,
                landing_pushed: true,
                mr: open(false, Some(CiState::Pending)),
                ..consumer()
            }),
            obsolete
        );
        // Unpushed commits are the change's first.
        assert_eq!(
            cv(ConsumerFacts {
                obsolete: true,
                remote: RemoteBranch::Behind,
                mr: open(false, Some(CiState::Pending)),
                ..consumer()
            })
            .1,
            "swl publish swan-lake"
        );
    }

    #[test]
    fn consumer_stages_in_order() {
        let s = |f: ConsumerFacts| cv(f).0;
        assert_eq!(
            s(ConsumerFacts {
                topic: None,
                ..consumer()
            }),
            "local"
        );
        assert_eq!(
            s(ConsumerFacts {
                topic: None,
                head_at: "on master".into(),
                head_in_base: true,
                ..consumer()
            }),
            "not a change (on master)"
        );
        assert_eq!(
            s(ConsumerFacts {
                remote: RemoteBranch::Missing,
                ..consumer()
            }),
            "local"
        );
        assert_eq!(
            s(ConsumerFacts {
                remote: RemoteBranch::Behind,
                ..consumer()
            }),
            "needs publish"
        );
        let local_landing = cv(ConsumerFacts {
            remote: RemoteBranch::Behind,
            local_lock_change: true,
            ..consumer()
        });
        assert!(local_landing.1.starts_with("swl land"));
        assert_eq!(local_landing.2, Waits::Owner);
        assert_eq!(
            s(ConsumerFacts {
                unpublished_inputs: vec!["common".into()],
                ..consumer()
            }),
            "needs publish"
        );
        assert_eq!(
            cv(consumer()),
            (
                "pushed".into(),
                "swl publish swan-lake".into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            s(ConsumerFacts {
                mr: open(false, Some(CiState::Green)),
                ..consumer()
            }),
            "CI green"
        );
        assert_eq!(
            cv(ConsumerFacts {
                landing_pushed: true,
                mr: open(false, Some(CiState::Pending)),
                ..consumer()
            }),
            (
                "landing pushed".into(),
                "request merge when checks succeed".into(),
                Waits::Owner
            )
        );
        // The landing commit is pushed: only an open MR is `landing pushed`.
        assert_eq!(
            cv(ConsumerFacts {
                landing_pushed: true,
                ..consumer()
            }),
            (
                "pushed".into(),
                "open the MR (the landing commit is pushed)".into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            cv(ConsumerFacts {
                landing_pushed: true,
                mr: open(false, Some(CiState::Failing("failure".into()))),
                ..consumer()
            }),
            (
                "landing pushed, CI failing".into(),
                "fix CI".into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            cv(ConsumerFacts {
                landing_pushed: true,
                mr: open(true, Some(CiState::Green)),
                ..consumer()
            }),
            (
                "MR open (draft)".into(),
                "mark swan-lake#1 ready".into(),
                Waits::Anyone
            )
        );
        for (e, next, waits) in [
            (LOGIN_REJECTED, "fj auth login", Waits::Anyone),
            ("forge API unreachable", "rerun swl status", Waits::Nobody),
        ] {
            assert_eq!(
                cv(ConsumerFacts {
                    landing_pushed: true,
                    mr: read(MrRead::Error(e.into())),
                    ..consumer()
                }),
                (format!("unknown ({e})"), next.into(), waits)
            );
        }
        assert_eq!(
            cv(ConsumerFacts {
                landing_pushed: true,
                mr: read(MrRead::NotFound("private".into())),
                ..consumer()
            })
            .0,
            "pushed"
        );
        assert_eq!(
            s(ConsumerFacts {
                mr: read(MrRead::Merged {
                    merge_commit: "m".into(),
                    head_ref: "x".into(),
                    promotion: None
                }),
                ..consumer()
            }),
            "landed"
        );
        // A local HEAD in the base does not land an open MR whose branch is
        // not.
        assert_eq!(
            s(ConsumerFacts {
                head_in_base: true,
                remote: RemoteBranch::Other,
                mr: open(false, Some(CiState::Green)),
                ..consumer()
            }),
            "needs publish"
        );
        assert_eq!(
            cv(ConsumerFacts {
                mr: read(MrRead::Error(LOGIN_REJECTED.into())),
                ..consumer()
            }),
            (
                format!("unknown ({LOGIN_REJECTED})"),
                "fj auth login".into(),
                Waits::Anyone
            )
        );
        // Without a readable MR, from git: the branch head is in master.
        assert_eq!(
            s(ConsumerFacts {
                head_in_base: true,
                remote_in_base: true,
                mr: read(MrRead::NotFound("private".into())),
                ..consumer()
            }),
            "landed"
        );
    }

    #[test]
    fn a_consumer_at_its_base_does_not_hold_the_change() {
        let detached = ConsumerFacts {
            topic: None,
            head_at: "detached at origin/master".into(),
            head_in_base: true,
            remote: RemoteBranch::Missing,
            ..consumer()
        };
        assert_eq!(
            cv(detached.clone()),
            (
                "not a change (detached at origin/master)".into(),
                "-".into(),
                Waits::Nobody
            )
        );
        // The workspace's MR is open: switch to its branch.
        let held_elsewhere = |f: ConsumerFacts| {
            cv(ConsumerFacts {
                workspace_mr: Some((Box::new(pr(false)), "sl-1-y".into())),
                ..f
            })
        };
        assert_eq!(
            held_elsewhere(detached.clone()),
            (
                "not a change (detached at origin/master)".into(),
                "git -C swan-lake switch sl-1-y, then swl land".into(),
                Waits::Anyone
            )
        );
        let fresh = ConsumerFacts {
            head_in_base: true,
            remote: RemoteBranch::Missing,
            ..consumer()
        };
        assert_eq!(
            held_elsewhere(fresh).0,
            "no change (HEAD is in origin/master)"
        );
        // Dirty, or using a changed checkout without an entry: local work.
        assert_eq!(
            cv(ConsumerFacts {
                dirty: true,
                ..detached.clone()
            })
            .0,
            "local"
        );
        assert_eq!(
            cv(ConsumerFacts {
                unpublished_inputs: vec!["common".into()],
                ..detached
            }),
            (
                "local".into(),
                "check out a topic branch, then swl publish swan-lake".into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            cv(ConsumerFacts {
                head_in_base: true,
                remote: RemoteBranch::Missing,
                unpublished_inputs: vec!["common".into()],
                ..consumer()
            }),
            (
                "local".into(),
                "swl publish swan-lake".into(),
                Waits::Anyone
            )
        );
        // Commits on a branch whose MR merged without them.
        assert_eq!(
            cv(ConsumerFacts {
                remote: RemoteBranch::Missing,
                merged_branch_mr: Some(MergedBranchMr::WithoutHead(3)),
                ..consumer()
            }),
            (
                "merged".into(),
                "remove the workspace (swan-lake#3 of sl-1-x is merged)".into(),
                Waits::Anyone
            )
        );
        // Whether HEAD has the merge commit is unknown: not to remove.
        assert_eq!(
            cv(ConsumerFacts {
                remote: RemoteBranch::Missing,
                merged_branch_mr: Some(MergedBranchMr::Unknown(
                    3,
                    "swan-lake#3: merged as 1c0ffee, 1c0ffee is not known here".into()
                )),
                ..consumer()
            }),
            (
                "unknown (swan-lake#3: merged as 1c0ffee, 1c0ffee is not known here)".into(),
                "check swan-lake#3 on the forge".into(),
                Waits::Anyone
            )
        );
        // --no-fetch: whether it merged is not known, so publishing is not
        // the plain next step.
        assert_eq!(
            cv(ConsumerFacts {
                remote: RemoteBranch::Missing,
                merged_branch_mr: Some(MergedBranchMr::NotLookedUp(
                    "--no-fetch does not look it up".into()
                )),
                ..consumer()
            }),
            (
                "local".into(),
                "swl publish swan-lake (unless sl-1-x's MR merged: --no-fetch does not look it up)"
                    .into(),
                Waits::Anyone
            )
        );
    }

    #[test]
    fn a_checkout_off_a_topic_branch_is_told_the_switch_to_the_workspaces_branch() {
        let b = |local, on_remote| WorkspaceBranch {
            name: "sl-1-x".into(),
            dir: "/ws/swan-lake".into(),
            local,
            remote: Some("origin".into()),
            on_remote,
            held_by: None,
            left_behind: false,
        };
        let step = |b: WorkspaceBranch| switch_to_branch("origin/master", &b);
        assert_eq!(
            step(b(true, true)),
            "git -C /ws/swan-lake switch sl-1-x (origin has sl-1-x too)"
        );
        assert_eq!(
            step(b(true, false)),
            "git -C /ws/swan-lake switch sl-1-x (sl-1-x is not on origin)"
        );
        assert_eq!(
            step(b(false, true)),
            "git -C /ws/swan-lake switch --track origin/sl-1-x (origin has sl-1-x)"
        );
        assert_eq!(
            step(b(false, false)),
            "git -C /ws/swan-lake switch -c sl-1-x (a new branch: sl-1-x is not on origin)"
        );
        // Commits a switch would leave behind: said for a branch that
        // exists; a new branch keeps them.
        let left = |local, on_remote| WorkspaceBranch {
            left_behind: true,
            ..b(local, on_remote)
        };
        assert_eq!(
            step(left(false, true)),
            "git -C /ws/swan-lake switch --track origin/sl-1-x (origin has sl-1-x; HEAD's commits \
             on neither sl-1-x nor origin/master stay behind: cherry-pick them onto it)"
        );
        assert_eq!(
            step(left(false, false)),
            "git -C /ws/swan-lake switch -c sl-1-x (a new branch: sl-1-x is not on origin)"
        );
        // A base that names no remote.
        let no_remote = |local| WorkspaceBranch {
            remote: None,
            ..b(local, false)
        };
        assert_eq!(
            step(no_remote(true)),
            "git -C /ws/swan-lake switch sl-1-x (a local branch)"
        );
        assert_eq!(
            step(no_remote(false)),
            "git -C /ws/swan-lake switch -c sl-1-x (a new branch)"
        );
        // Paths and names that need it are quoted.
        assert_eq!(
            step(WorkspaceBranch {
                name: "sl-1-$x".into(),
                dir: "/my ws/swan-lake".into(),
                ..b(false, true)
            }),
            "git -C '/my ws/swan-lake' switch --track 'origin/sl-1-$x' (origin has sl-1-$x)"
        );
        // Another worktree holds the branch: where, not a switch that fails.
        let held = |prunable| WorkspaceBranch {
            held_by: Some(Worktree {
                path: "/ws/swan-lake-common@a".into(),
                head: None,
                branch: Some("sl-1-x".into()),
                locked: false,
                prunable,
            }),
            ..b(true, false)
        };
        assert_eq!(
            step(held(false)),
            "sl-1-x is checked out at /ws/swan-lake-common@a: move the change there, or give this \
             checkout a branch of its own (git -C /ws/swan-lake switch -c <branch>)"
        );
        assert_eq!(
            step(held(true)),
            "sl-1-x is held by the worktree /ws/swan-lake-common@a, whose directory is gone: git \
             -C /ws/swan-lake worktree prune frees it; then rerun swl status"
        );

        // As a consumer's next step, and a shared checkout's; without the
        // workspace's branch (a name that is no valid branch), as before.
        let detached = ConsumerFacts {
            topic: None,
            head_at: "detached at origin/master".into(),
            head_in_base: true,
            dirty: true,
            remote: RemoteBranch::Missing,
            workspace_branch: Some(b(false, true)),
            ..consumer()
        };
        assert_eq!(
            cv(detached.clone()),
            (
                "local".into(),
                "git -C /ws/swan-lake switch --track origin/sl-1-x (origin has sl-1-x), then swl \
                 publish swan-lake"
                    .into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            cv(ConsumerFacts {
                workspace_branch: None,
                ..detached
            })
            .1,
            "check out a topic branch, then swl publish swan-lake"
        );
        let shared_detached = SharedFacts {
            branch: None,
            workspace_branch: Some(WorkspaceBranch {
                dir: "/ws/swan-lake-common@common".into(),
                ..left(true, false)
            }),
            ..shared()
        };
        assert_eq!(
            sv(shared_detached.clone()),
            (
                "local".into(),
                "git -C /ws/swan-lake-common@common switch sl-1-x (sl-1-x is not on origin; HEAD's \
                 commits on neither sl-1-x nor origin/master stay behind: cherry-pick them onto \
                 it), then swl publish swan-lake"
                    .into(),
                Waits::Anyone
            )
        );
        assert_eq!(
            sv(SharedFacts {
                workspace_branch: None,
                ..shared_detached
            })
            .1,
            "check out a branch, then swl publish swan-lake"
        );
    }

    #[test]
    fn a_consumer_mr_not_looked_up_with_no_fetch_is_to_rerun_without_it() {
        let pushed = ConsumerFacts {
            mr: MrFacts::NotLookedUp(NO_FETCH_MR.into()),
            entries: vec![(
                MrRef::new("swan-lake-common", 32),
                verdict(
                    Stage::Unknown("x".into()),
                    "rerun swl status",
                    Waits::Nobody,
                ),
            )],
            ..consumer()
        };
        assert_eq!(
            cv(pushed),
            (
                "pushed".into(),
                "rerun without --no-fetch (it does not look up the MR)".into(),
                Waits::Anyone
            )
        );
    }

    #[test]
    fn an_open_shared_mr_whose_base_lock_moved_is_refreshed_first() {
        for (draft, ci) in [
            (false, Some(CiState::Green)),
            (false, Some(CiState::Pending)),
            (true, None),
        ] {
            let f = SharedFacts {
                mr: open(draft, ci),
                base_lock_moved: true,
                ..shared()
            };
            let v = shared_verdict(&f);
            assert_eq!((v.next.as_str(), v.waits), ("swl refresh", Waits::Anyone));
            assert!(v.base_lock_moved);
        }
        // Behind without a lock move: the MR's own step.
        assert_eq!(
            sv(SharedFacts {
                mr: open(false, Some(CiState::Green)),
                ..shared()
            })
            .1,
            "merge swan-lake-common#1"
        );
        // A merged MR needs no refresh.
        assert_eq!(
            sv(SharedFacts {
                mr: merged(Ok(false), None),
                base_lock_moved: true,
                ..shared()
            })
            .1,
            "promote swan-lake-current"
        );
    }

    #[test]
    fn a_wip_draft_waits_for_ci_or_the_owner_and_another_draft_to_be_marked_ready() {
        let failing = || Some(CiState::Failing("failure".into()));
        for title in ["WIP: t", "[WIP] t"] {
            let wip = |ci| {
                sv(SharedFacts {
                    mr: open_titled(title, ci),
                    ..shared()
                })
            };
            let draft =
                |next: &str, waits| ("MR open (draft)".to_string(), next.to_string(), waits);
            assert_eq!(wip(Some(CiState::Green)), draft("swl land", Waits::Owner));
            assert_eq!(
                wip(Some(CiState::Pending)),
                draft("wait for CI", Waits::Nobody)
            );
            assert_eq!(wip(None), draft("wait for CI", Waits::Nobody));
            assert_eq!(
                wip(failing()),
                draft("fix it, then swl publish swan-lake", Waits::Anyone)
            );
        }
        // A draft without the prefix stays out of a train until marked ready.
        for ci in [Some(CiState::Green), Some(CiState::Pending), failing()] {
            assert_eq!(
                sv(SharedFacts {
                    mr: open_titled("t", ci),
                    ..shared()
                }),
                (
                    "MR open (draft)".into(),
                    "mark swan-lake-common#1 ready".into(),
                    Waits::Anyone
                )
            );
        }
        // A consumer waits on a green WIP entry for the owner to land.
        let entry = shared_verdict(&SharedFacts {
            mr: open_titled("WIP: t", Some(CiState::Green)),
            ..shared()
        });
        let f = ConsumerFacts {
            mr: open(false, Some(CiState::Green)),
            entries: vec![(MrRef::new("swan-lake-common", 1), entry)],
            ..consumer()
        };
        assert_eq!(
            cv(f.clone()),
            (
                "CI green".into(),
                "wait for swan-lake-common#1 (swl land)".into(),
                Waits::Owner
            )
        );
        // A WIP consumer MR waits for its entries as a ready one does.
        assert_eq!(
            cv(ConsumerFacts {
                mr: open_titled("WIP: t", Some(CiState::Green)),
                ..f
            }),
            (
                "MR open (draft)".into(),
                "wait for swan-lake-common#1 (swl land)".into(),
                Waits::Owner
            )
        );
        // A pushed landing of a WIP draft is the owner's to merge.
        assert_eq!(
            cv(ConsumerFacts {
                landing_pushed: true,
                mr: open_titled("WIP: t", Some(CiState::Green)),
                ..consumer()
            }),
            (
                "landing pushed".into(),
                "request merge when checks succeed".into(),
                Waits::Owner
            )
        );
    }

    #[test]
    fn a_consumer_mr_waits_for_its_entries_then_lands() {
        let waiting = verdict(Stage::Merged, "promote swan-lake-current", Waits::Owner);
        let f = ConsumerFacts {
            mr: open(false, Some(CiState::Green)),
            entries: vec![(MrRef::new("swan-lake-common", 1), waiting)],
            ..consumer()
        };
        assert_eq!(
            cv(f.clone()),
            (
                "CI green".into(),
                "wait for swan-lake-common#1 (promote swan-lake-current)".into(),
                Waits::Owner
            )
        );
        let ready = Verdict {
            landable: true,
            ..verdict(Stage::Promoted, "swl land", Waits::Owner)
        };
        let f = ConsumerFacts {
            entries: vec![(MrRef::new("swan-lake-common", 1), ready)],
            ..f
        };
        assert_eq!(
            cv(f.clone()),
            ("CI green".into(), "swl land".into(), Waits::Owner)
        );
        // CI pending waits for nobody: deferred too.
        let pending = ConsumerFacts {
            mr: open(false, Some(CiState::Pending)),
            ..f.clone()
        };
        assert_eq!(cv(pending.clone()).1, "swl land");
        // A base whose lock moved since the merge base: refresh first, so
        // that CI tests the new lock.
        for f in [f.clone(), pending] {
            let moved = ConsumerFacts {
                base_lock_moved: true,
                ..f
            };
            assert_eq!(cv(moved).1, "swl refresh");
        }
        // So does an entry's open MR whose base lock moved, while the
        // consumer's own step waits for CI or the owner.
        let stale = shared_verdict(&SharedFacts {
            mr: open(false, Some(CiState::Green)),
            base_lock_moved: true,
            ..shared()
        });
        let with_stale = ConsumerFacts {
            entries: vec![(MrRef::new("swan-lake-common", 1), stale)],
            ..f.clone()
        };
        assert_eq!(
            cv(with_stale),
            ("CI green".into(), "swl refresh".into(), Waits::Anyone)
        );
        // A pushed landing on a base whose lock moved is stale: refresh
        // makes it anew.
        assert_eq!(
            cv(ConsumerFacts {
                landing_pushed: true,
                base_lock_moved: true,
                mr: open(false, Some(CiState::Green)),
                ..consumer()
            }),
            ("landing pushed".into(), "swl refresh".into(), Waits::Anyone)
        );
        // A draft or failing CI is the consumer's own step first.
        let draft = ConsumerFacts {
            mr: open(true, Some(CiState::Green)),
            entries: vec![(
                MrRef::new("swan-lake-common", 1),
                verdict(Stage::Merged, "promote swan-lake-current", Waits::Owner),
            )],
            ..f.clone()
        };
        assert_eq!(
            cv(draft),
            (
                "MR open (draft)".into(),
                "mark swan-lake#1 ready".into(),
                Waits::Anyone
            )
        );
        let failing = ConsumerFacts {
            mr: open(false, Some(CiState::Failing("failure".into()))),
            ..f
        };
        assert_eq!(
            cv(failing),
            (
                "CI failing (failure)".into(),
                "fix it, then swl publish swan-lake".into(),
                Waits::Anyone
            )
        );
    }

    #[test]
    fn common_as_a_consumer_lands_once_promoted_and_mirrored() {
        let mirror = "https://github.com/binarin/swan-lake-common.git";
        let with = |mirrors: &[&str], promotion: Result<Promotion, String>| ConsumerFacts {
            name: COMMON_REPO.into(),
            mr: read(MrRead::Merged {
                merge_commit: "1c0ffee".into(),
                head_ref: "x".into(),
                promotion: None,
            }),
            promotion: Some(Box::new(ConsumerPromotion {
                commit: "1c0ffee".into(),
                mirrors: mirrors.iter().map(|m| m.to_string()).collect(),
                promotion,
            })),
            ..consumer()
        };
        let at = |on_forge: Result<bool, String>, source: Option<Result<bool, String>>| {
            with(
                &[mirror],
                Ok(Promotion {
                    branch: "swan-lake-current".into(),
                    on_forge,
                    declared_source: source.map(|s| (mirror.to_string(), s)),
                }),
            )
        };
        assert_eq!(
            cv(at(Ok(false), Some(Ok(false)))),
            (
                "merged".into(),
                "promote swan-lake-current".into(),
                Waits::Owner
            )
        );
        assert_eq!(
            cv(at(Ok(true), Some(Ok(false)))),
            (
                "promoted".into(),
                format!("wait for {mirror} to have it"),
                Waits::Nobody
            )
        );
        assert_eq!(
            cv(at(Ok(true), Some(Ok(true)))),
            ("landed".into(), "-".into(), Waits::Nobody)
        );
        // The mirror not checked (--no-fetch): promoted, as a shared MR.
        assert_eq!(
            cv(at(Ok(true), None)),
            ("promoted".into(), "swl land".into(), Waits::Owner)
        );
        let unmirrored = |on_forge| {
            with(
                &[],
                Ok(Promotion {
                    branch: "swan-lake-current".into(),
                    on_forge,
                    declared_source: None,
                }),
            )
        };
        assert_eq!(cv(unmirrored(Ok(true))).0, "landed");
        assert_eq!(cv(unmirrored(Ok(false))).0, "merged");
        let unreadable = with(&[], Err("cannot read the declared branch: offline".into()));
        assert_eq!(
            cv(unreadable),
            (
                "unknown (cannot read the declared branch: offline)".into(),
                "rerun swl status".into(),
                Waits::Nobody
            )
        );
        assert_eq!(
            cv(ConsumerFacts {
                promotion: None,
                ..at(Ok(false), None)
            })
            .0,
            "landed"
        );
    }
}
