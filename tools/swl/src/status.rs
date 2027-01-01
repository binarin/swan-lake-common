//! `swl status`: where one change stands. One row per checkout or MR, with
//! its stage, the next step and who it waits for; the local git facts as
//! detail lines below. From a workspace, or from a published consumer MR
//! (`--from <consumer>#<MR>`) without one.
//!
//! The stages, in order: `local`, `needs publish`, `pushed`, `MR open`, `CI`
//! (pending, failing, green), `merged`, `landed`; aside, an open consumer MR
//! whose change is in its base already is `obsolete`, common's MR of a
//! running experiment (its branch locked as `common-next…` by a consumer's
//! base, [`RunningExperiments`]) is `experiment`, and an open MR into
//! another branch than the base is `stacked` ([`crate::stacked`]). Facts
//! that cannot be read make a row `unknown (<reason>)`, never an error.

use std::{
    cell::OnceCell,
    collections::BTreeSet,
    fmt,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::{
    check::lock_at,
    common_input::{self, Common},
    common_next::{self, CommonLocks},
    config::Config,
    consumers::{COMMON_REPO, running_experiments},
    env::shell_quote,
    experiment::{ExperimentInput, RunningExperiments, UnderExperiment},
    forge::{
        CiState, LOGIN_REJECTED, NOT_FOUND_WITHOUT_LOGIN, PrInfo, PrReader, PrState, StatusCheck,
        agit_mr_of, pull_ref,
    },
    git::{behind, branch_record, force_pushed, git, git_ok, short, unpushed, valid_branch},
    lock::Lock,
    mr_ref::MrRef,
    nix::Nix,
    pin_policy::is_next_name,
    stacked::{self, Stacked},
    start::{parse_from, parse_ls_remote, source_remote},
    style::{self, Tone},
    workspace::{Checkout, Workspace},
    ws_add::{Fetcher, Worktree, base_remote, worktrees},
};

/// Who the next step waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waits {
    /// The repo owner: merging.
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
    /// its branch.
    Experiment(Vec<ExperimentInput>),
    /// A checkout whose branch's MR was force-pushed from elsewhere, all
    /// its commits from the remote ([`ForcePushed`]): `behind` when HEAD is
    /// in the MR's new head, else superseded by it.
    ForcePushed {
        behind: bool,
    },
    /// Its open MR merges into the named branch, not the base
    /// ([`crate::stacked`]): swl does not publish it.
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
}

fn verdict(stage: Stage, next: impl Into<String>, waits: Waits) -> Verdict {
    Verdict {
        stage,
        next: next.into(),
        waits,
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
    Merged {
        merge_commit: String,
        /// Its head branch, as the forge says: `refs/pull/N/head` once the
        /// branch is gone.
        head_ref: String,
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
    /// None is open for its branch (shared), or has its head (consumer).
    None,
    /// Not looked up, and why.
    NotLookedUp(String),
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
    pub mr: MrFacts,
    /// Detached: the workspace's branch, to switch to.
    pub workspace_branch: Option<WorkspaceBranch>,
    /// Its open MR merges into another branch than the base.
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
    if info.draft {
        return verdict(
            Stage::MrOpen { draft: true },
            format!("mark {which} ready"),
            Waits::Anyone,
        );
    }
    match ci {
        Ok(Some(CiState::Green)) => verdict(
            Stage::Ci(CiState::Green),
            format!("merge {which}"),
            Waits::Owner,
        ),
        Ok(Some(CiState::Failing(s))) => verdict(
            Stage::Ci(CiState::Failing(s.clone())),
            match inherited {
                Some(entries) => inherited_step(entries),
                None => format!("fix it, then swl publish {consumer}"),
            },
            Waits::Anyone,
        ),
        Ok(Some(state)) => verdict(Stage::Ci(state.clone()), "wait for CI", Waits::Nobody),
        Ok(None) | Err(_) => verdict(Stage::MrOpen { draft: false }, "wait for CI", Waits::Nobody),
    }
}

/// The step for failing CI that its base has too: the merge of the base
/// that fixed it, or will.
fn inherited_step(entries: &[String]) -> String {
    format!(
        "CI failing in {}, same build as at its base (not this MR): merge the base into it once \
         that is fixed",
        entries.join(", ")
    )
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

/// Common's MR of a running experiment, run by `inputs`: the owner decides
/// how it ends.
fn experiment_verdict(inputs: Vec<ExperimentInput>) -> Verdict {
    verdict(
        Stage::Experiment(inputs),
        "mark it ready and merge it, or swl experiment abandon",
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
        "{which}{RUNNING_EXPERIMENT}{}",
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
        MrRead::Merged { .. } => verdict(Stage::Landed, "-", Waits::Nobody),
        MrRead::Closed { .. } => verdict(
            Stage::NeedsPublish,
            format!("reopen {which}, or swl publish {consumer} for a new MR"),
            Waits::Anyone,
        ),
    }
}

/// A pushed branch whose MR was not looked up, and `why`.
fn not_looked_up_verdict(why: &str) -> Verdict {
    match why {
        NO_FETCH_MR => verdict(
            Stage::Pushed,
            "rerun without --no-fetch (it does not look up the MR)",
            Waits::Anyone,
        ),
        _ => error_verdict(why),
    }
}

pub fn shared_verdict(f: &SharedFacts) -> Verdict {
    if let Some(hold) = own_hold(&f.repo, &f.mr) {
        return hold;
    }
    let consumer = f.consumers.first().map_or("<consumer>", String::as_str);
    let publish = verdict(
        Stage::NeedsPublish,
        format!("swl publish {consumer}"),
        Waits::Anyone,
    );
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
            let stage = Stage::NoMrNeeded(format!("in {}", f.base));
            return match f.repo == COMMON_REPO {
                true => verdict(stage, "-", Waits::Nobody),
                false => verdict(
                    stage,
                    format!("merge {COMMON_REPO}'s MR \"update zwanenzang\""),
                    Waits::Owner,
                ),
            };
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
        RemoteBranch::Missing => return publish.with_stage(Stage::Local),
        RemoteBranch::Behind => return publish,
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
    match &f.mr {
        MrFacts::None => publish,
        MrFacts::NotLookedUp(why) => not_looked_up_verdict(why),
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
    /// The MR's change, open or closed, is in the base already
    /// ([`change_in_base`]): an open one is obsolete, a closed one landed.
    pub obsolete: bool,
    /// Overridden inputs whose checkout is changed (its HEAD, or
    /// uncommitted changes to tracked files) and not published.
    pub unpublished_inputs: Vec<String>,
    /// The open MRs of the shared checkouts, which its MR waits for, and the
    /// verdicts of their rows.
    pub waits_for: Vec<(MrRef, Verdict)>,
    pub mr: MrFacts,
    /// An open MR of the consumer's repo on the workspace's branch
    /// ([`Workspace::branch`]), while the checkout is at its base on another
    /// branch or none: `(MR, branch)`.
    pub workspace_mr: Option<(Box<PrInfo>, String)>,
    /// The merged MR of the topic branch, which is gone on the remote, while
    /// HEAD has commits outside the base.
    pub merged_branch_mr: Option<MergedBranchMr>,
    /// A lookup of an MR by branch (the workspace's, or the topic branch's)
    /// that failed: why. The row stays as it is.
    pub branch_mr_error: Option<String>,
    /// Its open MR merges into another branch than the base.
    pub stacked: Option<Stacked>,
    /// Only the CI job that waits for common's MR fails
    /// ([`LANDING_JOB`]).
    pub only_landing_fails: bool,
}

/// What the name of a consumer's CI job that runs `swl ci landing-check`
/// contains, in any case.
pub(crate) const LANDING_JOB: &str = "landing";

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
    format!("git -C {checkout} switch {branch}")
}

/// How a consumer's next step that waits for a shared MR starts: `wait for
/// <repo>#<N> (<its next step>)`. Who it waits for is that MR's.
pub const WAIT_FOR: &str = "wait for ";

fn consumer_hold(f: &ConsumerFacts) -> Option<Verdict> {
    own_hold(&f.name, &f.mr)
        .or_else(|| {
            let (info, _) = f.workspace_mr.as_ref()?;
            title_hold(&MrRef::new(&f.name, info.number).link(), info)
        })
        .or_else(|| {
            f.waits_for
                .iter()
                .find_map(|(_, v)| (v.stage == Stage::DoNotLand).then(|| v.clone()))
        })
}

pub fn consumer_verdict(f: &ConsumerFacts) -> Verdict {
    let c = &f.name;
    let landed = || verdict(Stage::Landed, "-", Waits::Nobody);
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
        // Closed as obsolete: its change landed.
        _ if closed_obsolete => return landed(),
        _ => {}
    }
    let mut unread = false;
    let own = match &f.mr {
        MrFacts::None => return publish.with_stage(Stage::Pushed),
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
            MrRead::NotFound(why) => {
                unread = true;
                verdict(
                    Stage::Pushed,
                    format!("check {} on the forge ({why})", which(number)),
                    Waits::Anyone,
                )
            }
            MrRead::Merged { .. } => return landed(),
        },
        MrFacts::NotLookedUp(why) => not_looked_up_verdict(why),
    };
    // A consumer MR waits for common's; but a draft to mark ready or failing
    // CI is its own step first.
    if own.waits == Waits::Anyone && !f.only_landing_fails && !unread {
        return own;
    }
    if let Some((mr, v)) = f.waits_for.first() {
        return Verdict {
            next: format!("{WAIT_FOR}{} ({})", mr.link(), v.next),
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
    own
}

pub struct Row {
    pub name: String,
    /// The MR `repo#n` the row follows.
    pub follows: Option<String>,
    /// Where the row sits in the change: the consumers and the input paths
    /// there that it overrides or, for an MR alone, is locked at. Empty for a
    /// consumer.
    pub under: Vec<(String, String)>,
    pub verdict: Verdict,
    pub details: Vec<String>,
    /// What the verdict was computed from.
    pub facts: RowFacts,
}

/// The facts behind a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowFacts {
    /// Not read (the row is unknown).
    None,
    Shared(SharedFacts),
    /// Common's MR of a consumer MR, without a checkout.
    Mr {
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
            RowFacts::Mr { read, .. } => {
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
    /// The MR of a row without a checkout, whose name it is (`repo#N`).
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
            RowFacts::Mr { repo, .. } => repo,
            RowFacts::None => return None,
        };
        Some(MrRef::new(repo, number))
    }

    /// The name as a column prints it: that MR as a
    /// [`MrRef::link`].
    pub fn label(&self) -> String {
        self.named_mr()
            .map_or_else(|| self.name.clone(), |mr| mr.link())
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
            "verdict"
        );
    }
}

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
    /// the consumers' bases. An error when those cannot be read.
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
                running_experiments(self.config, self.fetcher).map_err(|e| format!("{e:#}"))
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

    /// The MR `repo#n` from the forge, with the CI of an open one. `local` is
    /// a repo of `repo` with its base, where failing CI's builds are compared.
    fn read_mr(&self, repo: &str, n: u64, local: Option<&Path>) -> MrRead {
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
            PrState::Merged { merge_commit } => MrRead::Merged {
                merge_commit: merge_commit.clone(),
                head_ref: info.head_ref.clone(),
            },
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

    /// The row's open MR `mr` as stacked, when it merges into another branch
    /// than `base_branch`, with a detail line.
    fn stacked(
        &self,
        repo: &str,
        base_branch: &str,
        mr: &MrFacts,
        details: &mut Vec<String>,
    ) -> Option<Stacked> {
        let MrFacts::Read {
            read: MrRead::Open { info, .. },
            ..
        } = mr
        else {
            return None;
        };
        let s = stacked::of_open(self.reader, repo, base_branch, info)?;
        details.push(format!("{}{}", s.detail(), s.mr().line_end()));
        Some(s)
    }

    /// The open MR of `branch` in `repo`, from the forge's list of open MRs:
    /// one with it as its head branch, else an AGit MR with it as its topic,
    /// any user's ([`agit_mr_of`]); one into `base_branch` before one into
    /// another branch (stacked, which the row then says).
    fn open_mr(&self, repo: &str, base_branch: &str, branch: &str) -> Result<Option<PrInfo>> {
        let open = self.reader.open_prs(repo)?.unwrap_or_default();
        Ok(open
            .iter()
            .filter(|p| p.agit.is_none() && stacked::own_head(p, repo, branch))
            .min_by_key(|p| (p.base_ref.as_deref() != Some(base_branch), p.number))
            .or_else(|| agit_mr_of(&open, Some(base_branch), branch, || None))
            .or_else(|| agit_mr_of(&open, None, branch, || None))
            .cloned())
    }

    /// The open AGit MR of `branch` in `repo` ([`Ctx::open_mr`]); a list that
    /// cannot be read is a detail line.
    fn agit_mr(
        &self,
        repo: &str,
        base_branch: &str,
        branch: &str,
        details: &mut Vec<String>,
    ) -> Option<PrInfo> {
        self.open_mr(repo, base_branch, branch)
            .unwrap_or_else(|e| {
                details.push(format!("AGit MR of {branch}: unknown ({e:#})"));
                None
            })
            .filter(|p| p.agit.is_some())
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
                read: self.read_mr(repo, n, Some(dir)),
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
        MrRead::Merged { merge_commit, .. } => {
            format!("{which}: merged as {}", short(merge_commit))
        }
        MrRead::Closed { .. } => format!("{which}: closed without merging"),
    }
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

fn shared_row(ctx: &Ctx, ws: &Workspace, hops: &[Hop], c: &Checkout, repo: &str) -> Row {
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
        let base_branch = base.split_once('/').map_or(base.as_str(), |(_, b)| b);
        // Only a branch not in the base has an MR of its own.
        let unlanded = branch
            .as_deref()
            .filter(|b| !head_in_base && *b != base_branch);
        let found = match unlanded {
            None => Ok(None),
            Some(_) if !ctx.fetcher.enabled() => match remote_head {
                Some(_) => Err(NO_FETCH_MR.to_string()),
                None => Ok(None),
            },
            Some(b) => ctx
                .open_mr(repo, base_branch, b)
                .map_err(|e| format!("{e:#}")),
        };
        // An open AGit MR of the branch has its head where a remote branch
        // would.
        let mut agit = None;
        let mr = match found {
            Ok(None) => MrFacts::None,
            Ok(Some(info)) => {
                let mr = MrRef::new(repo, info.number);
                if let (Some(r), None, Some(_)) = (&remote, &remote_head, &info.agit) {
                    remote_head = Some(ctx.agit_head(&c.dir, r, &info));
                    agit = Some(mr.link());
                }
                let read = ctx.read_mr(repo, info.number, Some(&c.dir));
                details.push(describe_mr(&mr, &read));
                MrFacts::Read {
                    number: info.number,
                    read,
                }
            }
            Err(why) => {
                details.push(format!("MR: {why}"));
                MrFacts::NotLookedUp(why)
            }
        };
        let stacked = ctx.stacked(repo, base_branch, &mr, &mut details);
        // Its MR's head branch, else the checkout's branch.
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
        // Unknown: a detail line, the row as it is.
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
            mr,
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

/// The commit of common that the consumer locks, and the open MRs that it
/// waits for: `flake.lock: common at <rev>, <repo>#<n>`.
fn lock_line(common: Option<&Common>, waits_for: &[(MrRef, Verdict)]) -> Option<String> {
    let mrs: Vec<String> = waits_for.iter().map(|(mr, _)| mr.link()).collect();
    match common {
        Some(c) => Some(format!(
            "flake.lock: {} at {}{}",
            c.input,
            short(&c.rev),
            mrs.iter().map(|m| format!(", {m}")).collect::<String>()
        )),
        None if mrs.is_empty() => None,
        None => Some(format!("waits for {}", mrs.join(", "))),
    }
}

fn consumer_row(ctx: &Ctx, hops: &[Hop], ws: &Workspace, rows: &[Row], c: &Checkout) -> Row {
    let _span = tracing::debug_span!("checkout", name = %c.name).entered();
    let mut details = Vec::new();
    let result = (|| -> Result<(Verdict, ConsumerFacts)> {
        details.push(head_line(&c.dir)?);
        let common =
            lock_at(&c.dir, "HEAD")?.and_then(|lock| common_input::common(ctx.config, &lock));
        let waits_for = waits_for(rows, &c.name);
        details.extend(lock_line(common.as_ref(), &waits_for));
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
            let locks = common.as_ref().is_some_and(|s| s.input == h.input_path);
            let published = rows.iter().any(|r| {
                r.name == checkout.name && matches!(r.mr_read(), Some((_, MrRead::Open { .. })))
            });
            if (!locks && published)
                || (!is_dirty(&checkout.dir)?
                    && (h.locked.as_deref() == Some(ch.as_str())
                        || ancestor(&checkout.dir, &ch, ctx.config.base_for(repo)) == Ok(true)))
            {
                continue;
            }
            // A running experiment's branch, or one made from it: its row
            // says so (and whether it is one, when that is unknown).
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
            details.push(format!(
                "changed, not at the commit in flake.lock: {}",
                unpublished_inputs.join(", ")
            ));
        }
        if let Ok(Some(lock)) = common_next::read_lock(&c.dir) {
            details.extend(ctx.next_behind(&lock));
        }
        let remote_in_base = remote_head
            .as_deref()
            .is_some_and(|rh| ancestor(&c.dir, rh, &base) == Ok(true));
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
        let stacked = ctx.stacked(&c.name, base_branch, &mr, &mut details);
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
            // Closed as obsolete, its branch deleted then: the MR whose head
            // HEAD is, by its pull ref, when the branch came from the remote
            // at HEAD.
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
                                details.push(format!(
                                    "{} is open on {b}, the workspace's branch{}",
                                    mr.link(),
                                    mr.line_end()
                                ));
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
        // A pushed topic already in its base: its MR is looked up only for
        // a DO NOT LAND title.
        if mr == MrFacts::None
            && head_in_base
            && remote_in_base
            && ctx.fetcher.enabled()
            && let (Some(t), Some(rh)) = (&topic, &remote_head)
            && let Some(info) =
                ctx.branch_mr(&c.name, base_branch, t, &mut details, &mut branch_mr_error)
            && info.head_sha == *rh
            && info.do_not_land()
        {
            workspace_mr = Some((Box::new(info), t.clone()));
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
            obsolete,
            unpublished_inputs,
            waits_for,
            mr,
            workspace_mr,
            merged_branch_mr,
            branch_mr_error,
            stacked,
            only_landing_fails: false,
        };
        facts.only_landing_fails = ctx.only_landing_fails(&facts);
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

/// The open MRs of the rows under `consumer`, but those of its experiment
/// inputs, by input path, with the rows' verdicts.
fn waits_for(rows: &[Row], consumer: &str) -> Vec<(MrRef, Verdict)> {
    let mut found: Vec<(&str, MrRef, Verdict)> = rows
        .iter()
        .filter(|r| {
            matches!(
                r.mr_read(),
                Some((
                    _,
                    MrRead::Open { .. } | MrRead::Error(_) | MrRead::NotFound(_)
                ))
            )
        })
        .filter_map(|r| {
            let (_, path) = r
                .under
                .iter()
                .find(|(c, path)| c == consumer && !is_next_name(path))?;
            Some((path.as_str(), r.mr()?, r.verdict.clone()))
        })
        .collect();
    found.sort_by_key(|(path, ..)| *path);
    found.into_iter().map(|(_, mr, v)| (mr, v)).collect()
}

/// The row of common's MR `n`, which `consumer`'s MR waits for as its input
/// `path`.
fn mr_row(ctx: &Ctx, consumer: &str, path: &str, n: u64) -> Row {
    let mr = MrRef::new(COMMON_REPO, n);
    let which = format!("{COMMON_REPO}#{n}");
    let base = ctx.config.base_for(COMMON_REPO);
    let base_branch = base.split_once('/').map_or(base, |(_, b)| b);
    let mut details = vec![format!("{consumer}: {path}")];
    let mut read = MrRead::NotFound(String::new());
    let verdict = (|| -> Result<Verdict> {
        let dir = ctx
            .config
            .repo(COMMON_REPO)
            .ok()
            .map(|r| r.source.as_path());
        if let Some(dir) = dir {
            ctx.fetch(dir, base)?;
        }
        read = ctx.read_mr(COMMON_REPO, n, dir);
        details.push(describe_mr(&mr, &read));
        let own = mr_verdict(&mr.link(), &read, consumer);
        if own.stage == Stage::DoNotLand {
            return Ok(own);
        }
        // An open MR's head, when the source has it, against the base.
        if let (Some(dir), MrRead::Open { info, .. }) = (dir, &read)
            && let Some(b) = behind(dir, &info.head_sha, base)
        {
            details.push(b.describe(base));
        }
        let facts = MrFacts::Read {
            number: n,
            read: read.clone(),
        };
        let stacked = ctx.stacked(COMMON_REPO, base_branch, &facts, &mut details);
        let inputs = ctx.experiment(COMMON_REPO, &read)?;
        if !inputs.is_empty() {
            details.push(experiment_detail(&mr.link(), Some(&mr), &inputs));
            return Ok(experiment_verdict(inputs));
        }
        Ok(stacked.map_or(own, |s| stacked_verdict(&s)))
    })();
    let under = vec![(consumer.to_string(), path.to_string())];
    match verdict {
        Ok(verdict) => Row {
            name: which.clone(),
            follows: Some(which),
            under,
            verdict,
            details,
            facts: RowFacts::Mr {
                repo: COMMON_REPO.to_string(),
                read,
            },
        },
        Err(e) => Row {
            follows: Some(which.clone()),
            under,
            ..Row::unknown(&which, e, details)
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

/// When no consumer checkout of the workspace holds a change, why: each is
/// at its base (`no change` or `not a change`), without commits of its own
/// or a pushed branch.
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

/// The rows of a workspace: shared checkouts, then consumers.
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
    let mut rows = Vec::new();
    for c in &ws.checkouts {
        if let Some((repo, _)) = &c.shared {
            rows.push(shared_row(&ctx, ws, &hops, c, repo));
        }
    }
    for c in ws.checkouts.iter().filter(|c| c.is_consumer()) {
        let row = consumer_row(&ctx, &hops, ws, &rows, c);
        rows.push(row);
    }
    rows.iter().for_each(Row::log);
    Ok(rows)
}

/// `swl status --from <consumer>#<MR>`: the published change, without a
/// workspace: the consumer MR from git and the forge, and the common MR that
/// it waits for.
pub fn run_from(
    config: &Config,
    from: &str,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
) -> Result<()> {
    crate::status_tree::print(&collect_from_rows(config, from, reader, fetcher, true)?);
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
    let rows = collect_from_rows(config, from, reader, fetcher, false)?;
    let lines = crate::status_tree::lines(&rows);
    Ok((rows, lines))
}

/// The rows of a published consumer MR: the common MR that it waits for, then
/// the consumer; comparing failing CI's builds with the merge base's when
/// `inherited_failures`.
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
    let read = ctx.read_mr(&consumer, n, Some(&source));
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
    let lock = lock_at(&source, &head)?;
    let common = lock.as_ref().and_then(|l| common_input::common(config, l));
    let mut rows = Vec::new();
    if let Some(common) = &common
        && fetcher.enabled()
        && let Some(p) = common_input::open_common_mr(
            reader,
            &mr,
            branches.first().copied().unwrap_or_default(),
        )?
    {
        rows.push(mr_row(&ctx, &consumer, &common.input, p.number));
    }
    let waits_for = waits_for(&rows, &consumer);

    let mut details = vec![format!(
        "{pull} at {}, {}",
        short(&head),
        match (&agit, branches.as_slice()) {
            (Some(a), _) => format!("the AGit MR of {}/{}", a.pusher, a.topic),
            (None, []) => "the head of no branch".to_string(),
            (None, bs) => format!("the head of {}", bs.join(", ")),
        }
    )];
    details.extend(lock_line(common.as_ref(), &waits_for));
    details.push(describe_mr(&mr, &read));
    let head_in_base = ancestor(&source, &head, &base) == Ok(true);
    let behind_base = (!head_in_base)
        .then(|| behind(&source, &head, &base))
        .flatten();
    if let Some(b) = &behind_base {
        details.push(b.describe(&base));
    }
    if let Some(lock) = &lock {
        details.extend(ctx.next_behind(lock));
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
    let stacked = ctx.stacked(&consumer, base_branch, &own, &mut details);
    let row = (|| -> Result<(Verdict, ConsumerFacts)> {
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
            obsolete,
            unpublished_inputs: Vec::new(),
            waits_for,
            mr: MrFacts::Read { number: n, read },
            workspace_mr: None,
            merged_branch_mr: None,
            branch_mr_error: None,
            stacked,
            only_landing_fails: false,
        };
        facts.only_landing_fails = ctx.only_landing_fails(&facts);
        let verdict = consumer_experiment_verdict(&ctx, &facts, None, &mut details)?;
        Ok((verdict, facts))
    })();
    // The MR head is the head of no branch: unknown, unless landed.
    let headless = branches.is_empty()
        && row
            .as_ref()
            .is_ok_and(|(v, _)| !matches!(v.stage, Stage::Landed | Stage::DoNotLand));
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
            mr: MrFacts::None,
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

    fn merged() -> MrFacts {
        read(MrRead::Merged {
            merge_commit: "m".into(),
            head_ref: "x".into(),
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
    fn a_stacked_mr_is_to_be_retargeted_unless_local_work_comes_first() {
        let stacked = Some(Stacked {
            repo: "swan-lake-common".into(),
            number: 2,
            onto: "sl-1-a".into(),
            base: "master".into(),
            parent: Some(1),
        });
        let want = (
            "MR stacked onto sl-1-a".to_string(),
            "merge swan-lake-common#1 first, then retarget swan-lake-common#2 to master".into(),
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
                "merge swan-lake#1 first, then retarget swan-lake#2 to master".into(),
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
                mr: merged(),
                ..shared()
            }),
            ("landed".into(), "-".into(), Waits::Nobody)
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
                "-".into(),
                Waits::Nobody
            )
        );
        // Common's lock moves to what landed below it.
        assert_eq!(
            sv(SharedFacts {
                repo: "zwanenzang".into(),
                head_in_base: true,
                ..shared()
            }),
            (
                "no MR needed (in origin/master)".into(),
                "merge swan-lake-common's MR \"update zwanenzang\"".into(),
                Waits::Owner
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
        for (why, stage, next) in [
            (
                NO_FETCH_MR,
                "pushed".to_string(),
                "rerun without --no-fetch (it does not look up the MR)",
            ),
            (
                LOGIN_REJECTED,
                format!("unknown ({LOGIN_REJECTED})"),
                "fj auth login",
            ),
        ] {
            assert_eq!(
                sv(SharedFacts {
                    mr: MrFacts::NotLookedUp(why.into()),
                    ..shared()
                }),
                (stage, next.into(), Waits::Anyone)
            );
        }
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
            obsolete: false,
            unpublished_inputs: Vec::new(),
            waits_for: Vec::new(),
            mr: MrFacts::None,
            workspace_mr: None,
            merged_branch_mr: None,
            branch_mr_error: None,
            stacked: None,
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
            s(ConsumerFacts {
                mr: merged(),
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
                "git -C swan-lake switch sl-1-y".into(),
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
        // Dirty, or using a changed checkout that is not locked: local work.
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
            waits_for: vec![(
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
    fn a_draft_is_to_be_marked_ready_whatever_its_ci() {
        for ci in [
            Some(CiState::Green),
            Some(CiState::Pending),
            Some(CiState::Failing("failure".into())),
            None,
        ] {
            assert_eq!(
                sv(SharedFacts {
                    mr: open(true, ci),
                    ..shared()
                }),
                (
                    "MR open (draft)".into(),
                    "mark swan-lake-common#1 ready".into(),
                    Waits::Anyone
                )
            );
        }
    }

    #[test]
    fn a_consumer_mr_waits_for_commons_then_for_the_owner() {
        let common = shared_verdict(&SharedFacts {
            mr: open(false, Some(CiState::Green)),
            ..shared()
        });
        let waits = |ci| ConsumerFacts {
            mr: open(false, Some(ci)),
            waits_for: vec![(MrRef::new("swan-lake-common", 1), common.clone())],
            ..consumer()
        };
        for ci in [CiState::Green, CiState::Pending] {
            let (_, next, waits) = cv(waits(ci));
            assert_eq!(
                (next.as_str(), waits),
                (
                    "wait for swan-lake-common#1 (merge swan-lake-common#1)",
                    Waits::Owner
                )
            );
        }
        let green = ConsumerFacts {
            waits_for: Vec::new(),
            ..waits(CiState::Green)
        };
        assert_eq!(
            cv(green),
            ("CI green".into(), "merge swan-lake#1".into(), Waits::Owner)
        );
        // A draft or failing CI is the consumer's own step first.
        let draft = ConsumerFacts {
            mr: open(true, Some(CiState::Green)),
            ..waits(CiState::Green)
        };
        assert_eq!(cv(draft).1, "mark swan-lake#1 ready");
        let failing = waits(CiState::Failing("failure".into()));
        assert_eq!(
            cv(failing.clone()),
            (
                "CI failing (failure)".into(),
                "fix it, then swl publish swan-lake".into(),
                Waits::Anyone
            )
        );
        // But the job that waits for common fails until common has merged.
        let landing = ConsumerFacts {
            only_landing_fails: true,
            ..failing
        };
        assert_eq!(
            cv(landing.clone()).1,
            "wait for swan-lake-common#1 (merge swan-lake-common#1)"
        );
        let merged = ConsumerFacts {
            waits_for: Vec::new(),
            ..landing
        };
        assert_eq!(cv(merged).1, "rerun the landing job of CI");
    }
}
