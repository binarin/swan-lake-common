//! `swl land`: takes a workspace's change to master. Stateless: each run
//! reads the state as `swl status` does (the checkouts, manifests, forge and
//! mirror), does what it can, and stops at the first step it cannot do,
//! saying what it waits for and for whom. Rerun it to continue.
//!
//! 1. The shared MRs that the consumers' `swl.toml` entries name, nested
//!    entries first: one behind its base is rebased and pushed with a lease
//!    ([`refresh`]). Then the gate ([`Lander::consumer_gate`]): each consumer
//!    MR is brought onto its base, and its CI, which builds against the
//!    shared MRs' heads, must be green and newer than them; else nothing
//!    is merged. Then each shared MR, a draft marked ready, is merged by
//!    fast-forward: now when its checks are green, else when they succeed.
//! 2. A merged MR whose input `flake.nix` declares at a branch other than the
//!    base (common's `swan-lake-current`) is promoted: that branch is
//!    fast-forwarded on the forge to the merge commit. Then the declared
//!    source (common's GitHub mirror) must have it.
//! 3. Each consumer: rebased as a shared MR is when behind its base, `swl
//!    finalize` when every entry is satisfied, the landing commit pushed to
//!    its MR branch, and its merge requested; an obsolete consumer MR (its
//!    change in its base already) is closed with a comment instead, and
//!    counts as landed ([`Lander::close_obsolete`]); a bump MR's branch is
//!    deleted with it. Common as a consumer, its MR merged, is promoted
//!    then as in step 2, to the branch and declared sources that `bump`
//!    promotes ([`crate::bump::promotion_target`]).
//! 4. When every consumer MR is merged (or closed as obsolete), the
//!    workspace is removed (unless `--keep`); the checkout of an MR closed
//!    as obsolete when it is clean and its commits came from the remote.
//!
//! An open MR whose head declares a `swan-lake-next…` fork branch stops the
//! run in step 1 or 3 before anything is written for it, and `--from`
//! before a workspace is made ([`next_forks_hold`]).
//!
//! A merge that the forge refuses for required status checks waits for
//! nobody while a check of the head is pending, and for the owner once none
//! is ([`Lander::checks_refusal`]).
//!
//! `--direct` replaces the merges of steps 1 and 3 ([`Lander::merge_direct`]):
//! the owner's push of the head to the base, then the MR marked merged.
//!
//! An MR of the change that has landed (merged, or with `--direct` pushed to
//! its base) has its unfinished CI runs of the workflows that the config
//! lists cancelled ([`Lander::cancel_landed_runs`]); a failure is a warning.
//!
//! Writes: only those, the forge's through [`ForgeWriter`]; git pushes are
//! fast-forward only, but those of rebased MR branches, with a lease.
//! `--dry-run` writes nothing.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use crate::{
    ancestry,
    bump::{BUMP_BRANCH, COMMON_REPO},
    config::Config,
    finalize::{self, Landing},
    forge::{
        CancelOutcome, CiState, CloseOutcome, ForgeWriter, MarkOutcome, MergeOutcome, MergeWhen,
        PrInfo, PrReader, PrState, context_matches, ready_title, slug,
    },
    git::{git, git_ok, record_push, refresh_record, short, valid_branch},
    manifest::{Entry, MANIFEST_FILE, Manifest},
    mr_ref::MrRef,
    refresh::{self, Part, Place},
    report::Report,
    start,
    status::{
        self, ConsumerFacts, ConsumerPromotion, MrFacts, MrRead, RemoteBranch, Row, RowFacts,
        Stage, Waits,
    },
    style::Tone,
    workspace::{Checkout, Workspace},
    workspace_link,
    ws_add::{Fetcher, LastingRefusal, base_remote},
    ws_prune::{self, Judgement, Removal},
};

/// Exit status when the next step waits for the owner (a merge or a
/// promotion that the user may not do).
pub const EXIT_OWNER: u8 = 3;
/// Exit status when the next step waits for whoever works on the change.
pub const EXIT_ANYONE: u8 = 4;
/// Exit status when the next step waits for nobody (CI, a mirror, the
/// forge): rerun later.
pub const EXIT_NOBODY: u8 = 5;

/// Runs before giving up in one run: each step that writes collects the
/// state again.
const MAX_STEPS: usize = 40;

const CMD: &str = "swl land";

pub struct Options {
    pub dry_run: bool,
    pub keep: bool,
    /// `land --direct`: each MR is pushed to its base and marked merged,
    /// instead of the forge's merge ([`Lander::merge_direct`]).
    pub direct: bool,
    /// `land --direct --force`: also an MR whose CI is failing.
    pub force: bool,
    /// The run is one of a follow loop's (`swl land --follow`'s inner
    /// runs, `swl bump --follow`'s): its stop messages say nothing to
    /// rerun ([`Lander::rerun_tail`]), which the loop does on its own.
    pub follow: bool,
    /// How long to wait for the mirror and the forge, and how often to look.
    pub timeout: Duration,
    pub interval: Duration,
}

/// A write that this run did already is due again: the forge lags.
#[derive(Debug)]
pub(crate) struct Repeated(pub(crate) String);

impl std::fmt::Display for Repeated {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Repeated {}

/// Where a run stopped.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Something was written: read the state again.
    Progress,
    /// Nothing to do for this item.
    Done,
    /// A dry run reached a write; what follows depends on it.
    Planned(String),
    /// The next step waits for someone.
    Stop(Waits, String),
}

/// Where an MR's merge stopped, when it got further than an open MR:
/// what [`Lander::merge`] records ([`Lander::merge_stage`]) for the sub-rows
/// of `swl bump`'s follow table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MergeStage {
    /// A required status check has not passed yet.
    CiPending,
    /// Its merge is scheduled, or requested, for the forge to do.
    Scheduled,
    /// Its CI fails.
    CiFailing,
}

/// How a run of `land` ended, after it said so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ended {
    /// Everything landed.
    Done,
    /// There is nothing to land: why, as the run said it.
    NothingToLand(String),
    /// A dry run reached a write.
    Planned,
    /// The next step waits for someone: who, and the message.
    Waits(Waits, String),
    /// Parts of the run failed, which it said, after the rest of it (`swl
    /// bump`'s consumers): the errors.
    Failed(String),
}

impl Ended {
    /// The exit status of a run that ended so: success for a dry run, but
    /// 2 after errors.
    pub(crate) fn code(&self, dry_run: bool) -> ExitCode {
        match self {
            Ended::Failed(_) => ExitCode::from(2),
            Ended::Waits(waits, _) if !dry_run => ExitCode::from(waits_code(*waits)),
            _ => ExitCode::SUCCESS,
        }
    }
}

pub(crate) fn stop(waits: Waits, msg: impl Into<String>) -> Result<Step> {
    Ok(Step::Stop(waits, msg.into()))
}

/// Why `cmd` stops at common's MR `which` of a running experiment (its row
/// at [`Stage::Experiment`]): `does_not` says what `cmd` does not do to it;
/// `swl experiment promote` lands it. The stop waits for the owner, whose
/// promotion it is. The `swl.toml` entries that name it (`(consumer, input
/// path)`, [`naming_entries`]) are to be removed: `swl publish` writes none
/// for it. `None` for any other row.
pub(crate) fn experiment_refusal(
    which: &str,
    row: &Row,
    entries: &[(String, String)],
    does_not: &str,
) -> Option<Step> {
    let Stage::Experiment(inputs) = &row.verdict.stage else {
        return None;
    };
    let inputs: Vec<String> = inputs.iter().map(ToString::to_string).collect();
    let mut msg = format!(
        "{which} is the running experiment {}: {does_not}; swl experiment promote lands it",
        inputs.join(", ")
    );
    if !entries.is_empty() {
        let entries: Vec<String> = entries.iter().map(|(c, p)| format!("{c} {p}")).collect();
        msg.push_str(&format!(
            "; remove its {MANIFEST_FILE} entry ({}): swl publish writes none for it",
            entries.join(", ")
        ));
    }
    Some(Step::Stop(Waits::Owner, msg))
}

/// Why the landing path refuses `repo`'s open MR `number` at `head`: its
/// `flake.lock` declares a `swan-lake-next…` fork branch, which `swl check`
/// lets an MR do but master must never lock
/// ([`crate::fork::next_forks_refusal`]). `swl experiment promote` merges
/// below this guard, after it declared them at `swan-lake-current…`. The
/// head is read in `dir` when it has it, else in the repo's source, fetched
/// from the MR's pull ref.
pub(crate) fn next_forks_hold(
    config: &Config,
    dir: Option<&Path>,
    repo: &str,
    number: u64,
    head: &str,
) -> Result<Option<String>> {
    let lock = match dir.filter(|d| known_commit(d, head).is_some()) {
        Some(d) => crate::check::lock_at(d, head)?,
        None => {
            let base = FetchedBase::fetch(config, repo)?;
            base.fetch_head(repo, number, head)?;
            crate::check::lock_at(&base.src, head)?
        }
    };
    let which = MrRef::new(repo, number).link();
    Ok(lock.and_then(|l| crate::fork::next_forks_refusal(&which, &l)))
}

/// The `swl.toml` entries that name the MR a row follows, `(consumer, input
/// path)`: an entry row's own; for a shared checkout's, those of the
/// consumer checkouts of `ws` (not every consumer it overrides an input
/// of); none for a consumer's row.
pub(crate) fn naming_entries(row: &Row, ws: Option<&Workspace>) -> Vec<(String, String)> {
    match (&row.facts, ws, &row.follows) {
        (RowFacts::Entry { .. }, _, _) => row.under.clone(),
        (RowFacts::Shared(_), Some(ws), Some(which)) => {
            let mut out = Vec::new();
            for c in ws.checkouts.iter().filter(|c| c.is_consumer()) {
                let Ok(Some(m)) = Manifest::read(&c.dir) else {
                    continue;
                };
                for (path, e) in &m.inputs {
                    if format!("{}#{}", e.repo, e.mr) == *which {
                        out.push((c.name.clone(), path.clone()));
                    }
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// `swl land`'s [`experiment_refusal`]: no option of `land` overrides it.
fn refuse_experiment(which: &str, row: &Row, ws: Option<&Workspace>) -> Option<Step> {
    let entries = naming_entries(row, ws);
    experiment_refusal(
        which,
        row,
        &entries,
        "swl land does not merge or promote it",
    )
}

/// A row's own verdict as the reason to stop, said in the section of the
/// row's MR, whose heading mentions it first.
fn stop_at(row: &Row) -> Result<Step> {
    let v = &row.verdict;
    stop(
        v.waits,
        format!("{}: {}; next: {}", row.label(), v.stage, v.next),
    )
}

/// What a scheduled merge request does, for [`Lander::act`].
fn schedule_what(which: &str, info: &PrInfo, fate: &str) -> String {
    format!(
        "request the merge of {which} at {} (fast-forward only, when its checks succeed, {fate})",
        short(&info.head_sha)
    )
}

/// The stop of `--direct` at a marking that the forge refused for `why`:
/// naming the repo setting "Allow manual merge" only when the forge says
/// that the merge style is not allowed, as Forgejo does with it off; else
/// the forge's reason alone (the merge whitelist, a closed MR). `rerun`
/// is the command that marks it; empty under a follow run, whose loop
/// marks it, so the hint to rerun is left out.
fn refused_marking(which: &str, repo: &str, branch: &str, why: &str, rerun: &str) -> String {
    let marks = match rerun.is_empty() {
        true => "it is marked".to_string(),
        false => format!("rerun {rerun}, which marks it"),
    };
    let lower = why.to_ascii_lowercase();
    match lower.contains("merge style") || lower.contains("manually-merged") {
        true => format!(
            "{which} is in {branch}, but the forge refused to mark it merged ({why}): enable \
             \"Allow manual merge\" in the settings of {repo}, then {marks}"
        ),
        false => format!(
            "{which} is in {branch}, but the forge refused to mark it merged ({why}); once it \
             allows that, {marks}"
        ),
    }
}

/// Whether the MR `pr` of `repo` has `branch` of `repo` as its head or its
/// base: Forgejo closes it when that branch is deleted by a push. A head of
/// an unnamed repo counts as `repo`'s.
fn uses_branch(pr: &PrInfo, repo: &str, branch: &str) -> bool {
    let own_head = pr
        .head_repo
        .as_deref()
        .is_none_or(|r| r.eq_ignore_ascii_case(&slug(repo)));
    pr.base_ref.as_deref() == Some(branch) || (own_head && pr.head_ref == branch)
}

/// Why the forge refused a push.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    /// Not a fast-forward of the branch as the forge has it now: it moved.
    Moved,
    /// Refused (a protected branch, a hook), with the forge's words.
    Refused(String),
}

/// The rejection in git's error output of a push; `None` for another
/// failure (offline, no such remote).
pub(crate) fn push_rejection(msg: &str) -> Option<Rejection> {
    let lower = msg.to_ascii_lowercase();
    if ["non-fast-forward", "fetch first", "stale info"]
        .iter()
        .any(|m| lower.contains(m))
    {
        return Some(Rejection::Moved);
    }
    if !["rejected", "denied", "protected", "declined", "not allowed"]
        .iter()
        .any(|m| lower.contains(m))
    {
        return None;
    }
    // The forge's own words: `remote:` lines and the rejection.
    let reason: Vec<&str> = msg
        .lines()
        .filter_map(|l| match l.find("remote:") {
            Some(i) => Some(l[i..].trim()),
            None => l.contains("rejected").then(|| l.trim()),
        })
        .collect();
    Some(Rejection::Refused(match reason.as_slice() {
        [] => msg.lines().last().unwrap_or("").trim().to_string(),
        lines => lines.join("; "),
    }))
}

/// One shared MR to land: the first consumer that names it, the input path
/// there, and the entry.
type SharedMr = (String, String, Entry);

/// How the green CI of a consumer stands against its shared MRs' heads
/// ([`Lander::ci_predates`]).
enum CiAge<'a> {
    /// Newer than every head, or not dated.
    Counts,
    /// Older than the head of this shared MR (`repo#n`).
    Predates(String, &'a str),
    /// This shared MR's head has no CI run yet, which would date it.
    SharedUndated(String, &'a str),
}

/// A repo's base branch as just fetched into its source, for a merge.
pub(crate) struct FetchedBase {
    pub(crate) src: PathBuf,
    pub(crate) remote: String,
    pub(crate) branch: String,
    pub(crate) tip: String,
}

impl FetchedBase {
    /// The base branch of `repo`, fetched into its source now.
    pub(crate) fn fetch(config: &Config, repo: &str) -> Result<Self> {
        let rc = config.repo(repo)?;
        let (src, base) = (&rc.source, rc.base());
        let remote = base_remote(src, base)?.with_context(|| {
            format!("{repo}'s base {base} names no remote of {}", src.display())
        })?;
        let branch = base.split_once('/').map_or(base, |(_, b)| b);
        let tracking = format!("refs/remotes/{remote}/{branch}");
        let refspec = format!("+refs/heads/{branch}:{tracking}");
        git(src, &["fetch", "--quiet", &remote, &refspec])
            .with_context(|| format!("fetching {base} into {}", src.display()))?;
        let tip = known_commit(src, &tracking)
            .with_context(|| format!("{tracking} is not in {}", src.display()))?;
        Ok(FetchedBase {
            src: src.clone(),
            remote,
            branch: branch.to_string(),
            tip,
        })
    }

    /// Makes sure that the source has `head`, the head of `repo`'s MR
    /// `number`: fetched from the MR's pull ref when it lacks it.
    pub(crate) fn fetch_head(&self, repo: &str, number: u64, head: &str) -> Result<()> {
        if known_commit(&self.src, head).is_none() {
            let pull = format!("refs/pull/{number}/head");
            let _ = git(&self.src, &["fetch", "--quiet", &self.remote, &pull]);
        }
        known_commit(&self.src, head).map(|_| ()).with_context(|| {
            format!(
                "the head {} of {} is not in {}",
                short(head),
                MrRef::new(repo, number).mention(),
                self.src.display()
            )
        })
    }

    /// Whether the base has `rev`.
    pub(crate) fn has(&self, rev: &str) -> bool {
        git_ok(&self.src, &["merge-base", "--is-ancestor", rev, &self.tip]).is_some()
    }

    /// Whether `rev` has the base's tip: a push of it is a fast-forward.
    fn contained_in(&self, rev: &str) -> bool {
        git_ok(&self.src, &["merge-base", "--is-ancestor", &self.tip, rev]).is_some()
    }

    /// Whether the forge shows `info` merging into this branch.
    fn is_base_of(&self, info: &PrInfo) -> bool {
        info.base_ref.as_deref() == Some(self.branch.as_str())
    }
}

/// `rev` as the commit it names in the repo at `dir`, when it has it.
fn known_commit(dir: &Path, rev: &str) -> Option<String> {
    git_ok(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )
}

/// The unique MRs of the consumers' manifests, nested input paths first
/// (deepest first), then by path.
fn shared_entries(manifests: &[(String, Manifest)]) -> Vec<SharedMr> {
    let mut seen = BTreeSet::new();
    let mut out: Vec<SharedMr> = Vec::new();
    for (consumer, m) in manifests {
        for (path, e) in &m.inputs {
            if seen.insert((e.repo.clone(), e.mr)) {
                out.push((consumer.clone(), path.clone(), e.clone()));
            }
        }
    }
    out.sort_by(|(_, a, _), (_, b, _)| {
        let depth = |p: &str| p.matches('/').count();
        depth(b).cmp(&depth(a)).then_with(|| a.cmp(b))
    });
    out
}

/// The steps of `land` that `bump` shares: merging an MR, promoting a
/// branch, waiting for a mirror and for the forge. `cmd` (`swl land`, `swl
/// bump`) is what the messages say to rerun; they go to `report`.
pub(crate) struct Lander<'a> {
    pub(crate) cmd: &'static str,
    pub(crate) report: Report,
    pub(crate) config: &'a Config,
    pub(crate) reader: &'a dyn PrReader,
    writer: &'a dyn ForgeWriter,
    opts: &'a Options,
    /// Writes done in this run, so that none is repeated when the forge
    /// lags.
    done: RefCell<BTreeSet<String>>,
    /// The landed MRs (`repo#n`) whose CI runs this run has dealt with
    /// ([`Lander::cancel_landed_runs`]).
    runs_checked: RefCell<BTreeSet<String>>,
    /// The MRs (`repo#n`) whose branch stays when they merge
    /// ([`Lander::keep_branch`]).
    kept_branches: RefCell<BTreeSet<String>>,
    /// What the messages say to rerun, when not [`Lander::cmd`] with its
    /// `--direct` ([`Lander::set_rerun`]).
    rerun_as: RefCell<Option<String>>,
    /// The MRs (`repo#n`) that the owner may land directly with this
    /// command ([`Lander::offer_direct`]).
    direct_offers: RefCell<BTreeMap<String, String>>,
    /// Where the merge of each MR (`repo#n`) stopped in this run, when it
    /// got further than an open MR ([`Lander::merge_stage`]).
    merge_stages: RefCell<BTreeMap<String, MergeStage>>,
}

impl<'a> Lander<'a> {
    pub(crate) fn new(
        cmd: &'static str,
        config: &'a Config,
        reader: &'a dyn PrReader,
        writer: &'a dyn ForgeWriter,
        opts: &'a Options,
    ) -> Self {
        Self {
            cmd,
            report: Report::new(cmd),
            config,
            reader,
            writer,
            opts,
            done: RefCell::new(BTreeSet::new()),
            runs_checked: RefCell::new(BTreeSet::new()),
            kept_branches: RefCell::new(BTreeSet::new()),
            rerun_as: RefCell::new(None),
            direct_offers: RefCell::new(BTreeMap::new()),
            merge_stages: RefCell::new(BTreeMap::new()),
        }
    }
}

impl Lander<'_> {
    /// The branch of `repo`'s MR `number` stays when this run merges it,
    /// by the forge's merge or `--direct`: a running experiment's, which the
    /// consumers' locks pin until their end MRs land.
    pub(crate) fn keep_branch(&self, repo: &str, number: u64) {
        self.kept_branches
            .borrow_mut()
            .insert(format!("{repo}#{number}"));
    }

    /// The messages say to rerun `rerun` (`swl experiment promote
    /// <branch>`), not the bare command.
    pub(crate) fn set_rerun(&self, rerun: String) {
        *self.rerun_as.borrow_mut() = Some(rerun);
    }

    /// A stop at a merge of `repo`'s MR `number` that the user may not do
    /// says that the owner can land it with `command` instead, as `land`'s
    /// stops name `swl land --direct`.
    pub(crate) fn offer_direct(&self, repo: &str, number: u64, command: &str) {
        self.direct_offers
            .borrow_mut()
            .insert(format!("{repo}#{number}"), command.to_string());
    }

    /// Whether [`Lander::keep_branch`] keeps the MR's branch.
    fn keeps_branch(&self, repo: &str, number: u64) -> bool {
        self.kept_branches
            .borrow()
            .contains(&format!("{repo}#{number}"))
    }

    /// What becomes of the branch of `repo`'s MR `number` when it merges,
    /// for the messages.
    fn branch_fate(&self, repo: &str, number: u64) -> &'static str {
        match self.keeps_branch(repo, number) {
            true => "keeping its branch",
            false => "deleting its branch",
        }
    }

    /// Whether this run wrote anything.
    pub(crate) fn wrote(&self) -> bool {
        !self.done.borrow().is_empty()
    }

    /// `--dry-run`: nothing is written.
    pub(crate) fn dry_run(&self) -> bool {
        self.opts.dry_run
    }

    /// What the messages say to rerun: `cmd`, with `--direct` when this run
    /// has it, so that a rerun goes on as it began.
    pub(crate) fn rerun(&self) -> String {
        if let Some(rerun) = &*self.rerun_as.borrow() {
            return rerun.clone();
        }
        match self.opts.direct {
            true => format!("{} --direct", self.cmd),
            false => self.cmd.to_string(),
        }
    }

    /// Where the merge of MR `number` of `repo` stopped in this run's last
    /// [`Lander::merge`] of it; `None` when it got no further than an open
    /// MR, or was not merged in this run.
    pub(crate) fn merge_stage(&self, repo: &str, number: u64) -> Option<MergeStage> {
        self.merge_stages
            .borrow()
            .get(&format!("{repo}#{number}"))
            .copied()
    }

    /// [`stop`] at a merge of MR `number` of `repo` that got to `stage`,
    /// which it records ([`Lander::merge_stage`]).
    fn merge_stop(
        &self,
        repo: &str,
        number: u64,
        stage: MergeStage,
        waits: Waits,
        msg: String,
    ) -> Result<Step> {
        self.merge_stages
            .borrow_mut()
            .insert(format!("{repo}#{number}"), stage);
        stop(waits, msg)
    }

    /// The hint a stop message ends with, `{lead} rerun {cmd}` (`lead` as
    /// the message reads: `";"`, `", then"`, `""` after a colon); nothing
    /// under a follow run ([`Options::follow`]), whose loop reruns the
    /// command on its own, so that its rows say nothing to rerun.
    pub(crate) fn rerun_tail(&self, lead: &str) -> String {
        match self.opts.follow {
            true => String::new(),
            false => format!("{lead} rerun {}", self.rerun()),
        }
    }

    /// The command the messages that name it in their own words say to
    /// rerun ([`refused_marking`]); empty under a follow run
    /// ([`Options::follow`]), whose loop reruns it on its own, which they
    /// then leave out.
    pub(crate) fn rerun_hint(&self) -> String {
        match self.opts.follow {
            true => String::new(),
            false => self.rerun(),
        }
    }

    /// Says what is (or with `--dry-run` would be) done. `Ok(false)` in a dry
    /// run; a [`Repeated`] error when this run did the same already.
    pub(crate) fn act(&self, key: &str, what: &str) -> Result<bool> {
        self.act_running(key, what, None)
    }

    /// [`Lander::act`] for a step that is the command `command`, which
    /// follows as a detail.
    fn act_running(&self, key: &str, what: &str, command: Option<&str>) -> Result<bool> {
        let full = match command {
            Some(c) => format!("{what}: {c}"),
            None => what.to_string(),
        };
        if !self.opts.dry_run && !self.done.borrow_mut().insert(key.to_string()) {
            return Err(Repeated(format!(
                "{full}: done once in this run already, but the forge does not show it yet{}",
                self.rerun_tail(";")
            ))
            .into());
        }
        if self.opts.dry_run {
            self.report.step(format!("would {what}"));
        } else {
            self.report.step(what);
        }
        if let Some(c) = command {
            self.report.detail(c);
        }
        Ok(!self.opts.dry_run)
    }

    fn dry_stop(&self, what: &str) -> Result<Step> {
        Ok(Step::Planned(what.to_string()))
    }

    /// Cancels the CI runs that the landed MR `which` (`repo#number`) left
    /// unfinished: its `pull_request` runs at its head (`head`, else read
    /// from the forge) of the workflows that the config lists for the repo
    /// ([`Config::cancel_after_merge`]); the base's own run builds the same
    /// commit. Nothing, and no forge request, for a repo without such
    /// workflows; once per MR in a run. A failure is a warning: it never
    /// stops the run or changes its exit status.
    pub(crate) fn cancel_landed_runs(
        &self,
        which: &str,
        repo: &str,
        number: u64,
        head: Option<&str>,
    ) {
        let workflows = self.config.cancel_after_merge(repo);
        if workflows.is_empty()
            || !self
                .runs_checked
                .borrow_mut()
                .insert(format!("{repo}#{number}"))
        {
            return;
        }
        let head = match head {
            Some(head) => head.to_string(),
            None => match self.reader.pr(repo, number) {
                Ok(Some(info)) => info.head_sha,
                Ok(None) => {
                    let why = self.reader.not_found();
                    self.report
                        .warn(format!("{which}: its CI runs are not cancelled: {why}"));
                    return;
                }
                Err(e) => {
                    self.report
                        .warn(format!("{which}: its CI runs are not cancelled: {e:#}"));
                    return;
                }
            },
        };
        for workflow in workflows {
            let runs = match self.reader.mr_runs(repo, number, &head, workflow) {
                Ok(runs) => runs,
                Err(e) => {
                    self.report.warn(format!(
                        "{which}: its CI runs of {workflow} are not cancelled: they cannot be \
                         listed: {e:#}"
                    ));
                    continue;
                }
            };
            for run in runs.iter().filter(|r| !r.finished()) {
                let what = format!("cancel CI run {} ({}) of {which}", run.id, run.workflow);
                if self.opts.dry_run {
                    self.report.step(format!("would {what}"));
                    continue;
                }
                self.report.step(&what);
                if let Err(e) = self.writer.cancel_run(repo, run.id) {
                    self.report.warn(format!(
                        "{which}: CI run {} ({}) is not cancelled: {e:#}",
                        run.id, run.workflow
                    ));
                }
            }
        }
    }

    /// [`Lander::cancel_landed_runs`] for each MR of `rows` that the forge
    /// shows merged, each in its section.
    fn cancel_merged_rows(&self, rows: &[Row]) {
        for row in rows {
            let Some((number, MrRead::Merged { .. })) = row.mr_read() else {
                continue;
            };
            let repo = match (&row.follows, &row.facts) {
                (Some(which), _) => which.rsplit_once('#').map(|(r, _)| r.to_string()),
                (None, RowFacts::Consumer(_)) => Some(row.name.clone()),
                _ => None,
            };
            let Some(repo) = repo else { continue };
            let mr = MrRef::new(&repo, number);
            self.report.section_mr(&mr, &[]);
            self.cancel_landed_runs(&mr.link(), &repo, number, None);
        }
    }

    /// Marks a draft MR ready by dropping its `WIP:` title prefix. A draft
    /// without one is for someone to mark ready on the forge.
    fn mark_ready(&self, which: &str, repo: &str, info: &PrInfo) -> Result<Option<Step>> {
        if !info.draft {
            return Ok(None);
        }
        let title = ready_title(&info.title);
        if title == info.title.trim() {
            return stop(
                Waits::Anyone,
                format!(
                    "{which} is a draft without a WIP: title; mark it ready on the forge{}",
                    self.rerun_tail(", then")
                ),
            )
            .map(Some);
        }
        if self.act(
            &format!("ready {which}"),
            &format!("mark {which} ready: {title:?}"),
        )? {
            self.writer.set_title(repo, info.number, &title)?;
        }
        Ok(None)
    }

    /// Steps 1 and 2 for one shared MR; its checkout, if any, in `ws`.
    /// Without `merge`, only what comes before its merge (its refresh onto
    /// its base), for the consumers' gate ([`Lander::consumer_gate`]): a
    /// merged one is done, its promotion left for the run with `merge`.
    fn shared(
        &self,
        rows: &[Row],
        ws: Option<&Workspace>,
        (_, path, e): &SharedMr,
        merge: bool,
    ) -> Result<Step> {
        let key = format!("{}#{}", e.repo, e.mr);
        let _span = tracing::debug_span!("shared", which = %key, %path).entered();
        let mr = MrRef::new(&e.repo, e.mr);
        let which = mr.link();
        self.report.section_mr(&mr, &[]);
        let Some(row) = rows
            .iter()
            .find(|r| r.follows.as_deref() == Some(key.as_str()))
        else {
            return stop(
                Waits::Nobody,
                format!("{which}: no status{}", self.rerun_tail(";")),
            );
        };
        // Before anything is written for it, its CI runs' cancels too.
        if let Some(step) = refuse_experiment(&which, row, ws) {
            return Ok(step);
        }
        if let Some((n, MrRead::Merged { .. })) = row.mr_read() {
            self.cancel_landed_runs(&which, &e.repo, n, None);
        }
        if row.verdict.stage == Stage::Landed {
            return Ok(Step::Done);
        }
        if let RowFacts::Shared(_) = &row.facts
            && matches!(
                row.verdict.stage,
                Stage::Local
                    | Stage::NeedsPublish
                    | Stage::ForcePushed { .. }
                    | Stage::Pushed
                    | Stage::Unknown(_)
            )
        {
            return stop_at(row);
        }
        let Some((_, read)) = row.mr_read() else {
            return stop_at(row);
        };
        match read {
            MrRead::Error(_) | MrRead::NotFound(_) => stop_at(row),
            MrRead::Closed { .. } => stop(
                Waits::Anyone,
                format!(
                    "{which} ({path}) was closed without merging: reopen it, or drop the entry"
                ),
            ),
            MrRead::Open { info, .. } => {
                let checkout = match (&row.facts, ws) {
                    (RowFacts::Shared(_), Some(ws)) => {
                        ws.checkouts.iter().find(|c| c.name == row.name)
                    }
                    _ => None,
                };
                let dir = checkout.map(|c| c.dir.as_path());
                if let Some(why) = next_forks_hold(self.config, dir, &e.repo, e.mr, &info.head_sha)?
                {
                    return stop(Waits::Anyone, why);
                }
                let place = match (checkout, ws) {
                    (Some(c), Some(ws)) => Place::Checkout {
                        dir: &c.dir,
                        root: &ws.root,
                    },
                    _ => Place::Scratch,
                };
                let rebase = self.rebase_step(&e.repo, info);
                // `--direct`: the base fetched once for the pass. A head
                // that the base has already (an earlier run's push) is only
                // marked merged, and an MR into another branch stops: either
                // before the refresh, which would rebase it.
                let direct = match self.opts.direct {
                    true => Some(
                        self.fetch_base(&e.repo, info)
                            .with_context(|| format!("{}: reading its base", mr.mention()))?,
                    ),
                    false => None,
                };
                if let Some(base) = &direct
                    && (!base.is_base_of(info) || base.has(&info.head_sha))
                {
                    if !merge {
                        return Ok(Step::Done);
                    }
                    return self.merge_direct_onto(&which, &e.repo, info, &rebase, base);
                }
                let part = Part {
                    which: which.clone(),
                    repo: &e.repo,
                    info,
                    place,
                    consumer: false,
                };
                match refresh::refresh(self, &part)? {
                    Step::Done => {}
                    step => return Ok(step),
                }
                if !merge {
                    return Ok(Step::Done);
                }
                match &direct {
                    Some(base) => self.merge_direct_onto(&which, &e.repo, info, &rebase, base),
                    None => self.merge(&which, &e.repo, info, &rebase),
                }
            }
            MrRead::Merged { .. } if !merge => Ok(Step::Done),
            MrRead::Merged {
                merge_commit,
                promotion,
                ..
            } => {
                let Some(p) = promotion else {
                    return stop_at(row);
                };
                if !valid_branch(&p.branch) {
                    return stop(
                        Waits::Anyone,
                        format!(
                            "{which}: the declared branch {:?} is not a branch name",
                            p.branch
                        ),
                    );
                }
                match &p.on_forge {
                    Err(err) => stop(
                        Waits::Owner,
                        format!(
                            "{which}: promote {} (cannot tell whether done: {err})",
                            p.branch
                        ),
                    ),
                    Ok(false) => self.promote(&which, &e.repo, merge_commit, &p.branch),
                    Ok(true) => match &p.declared_source {
                        Some((url, _)) => self.mirror(&which, url, &p.branch, merge_commit),
                        None => Ok(Step::Done),
                    },
                }
            }
        }
    }

    /// The gate before the shared MRs of the consumer `consumer` (its
    /// `swl.toml` `entries`) merge: while one of them is open, the
    /// consumer's MR must be open (or merged), and is first brought onto
    /// its base (refreshed, in its checkout `dir` of the workspace `root`
    /// when given, as step 3 would), then its CI, which builds against the
    /// shared MRs' heads, must be green and newer than each of those heads
    /// ([`Lander::ci_predates`]): so that a consumer that the shared change
    /// breaks stops the landing before anything is merged. It fails closed:
    /// a consumer MR closed waits for the owner, one not published for
    /// anyone, one that cannot be read for nobody. CI pending waits for
    /// nobody; failing, for anyone; green but older than a shared head, its
    /// CI is run again (the MR closed and reopened) and it waits for
    /// nobody. `--direct` waits likewise; only `--direct --force` skips the
    /// CI.
    fn consumer_gate(
        &self,
        rows: &[Row],
        checkout: Option<(&Path, &Checkout)>,
        consumer: &str,
        entries: &[Entry],
    ) -> Result<Step> {
        let open: Vec<(MrRef, &PrInfo)> = entries
            .iter()
            .filter_map(|e| {
                let key = format!("{}#{}", e.repo, e.mr);
                let row = rows
                    .iter()
                    .find(|r| r.follows.as_deref() == Some(key.as_str()))?;
                match row.mr_read()? {
                    (_, MrRead::Open { info, .. }) => Some((MrRef::new(&e.repo, e.mr), info)),
                    _ => None,
                }
            })
            .collect();
        if open.is_empty() {
            return Ok(Step::Done);
        }
        let heads = open
            .iter()
            .map(|(m, i)| format!("{} at {}", m.link(), short(&i.head_sha)))
            .collect::<Vec<_>>()
            .join(", ");
        let Some(RowFacts::Consumer(f)) = rows
            .iter()
            .find(|r| r.name == consumer && r.follows.is_none())
            .map(|r| &r.facts)
        else {
            return stop(
                Waits::Nobody,
                format!(
                    "{consumer}: no status before {heads} merge{}",
                    self.rerun_tail(";")
                ),
            );
        };
        let (number, info) = match &f.mr {
            MrFacts::Read {
                number,
                read: MrRead::Open { info, .. },
            } => (*number, info),
            MrFacts::Read {
                read: MrRead::Merged { .. },
                ..
            } => return Ok(Step::Done),
            MrFacts::Read {
                number,
                read: MrRead::Closed { .. },
            } => {
                return stop(
                    Waits::Owner,
                    format!(
                        "{} is closed, so its CI cannot gate {heads}, which are not merged: \
                         reopen it on the forge{}",
                        MrRef::new(consumer, *number).link(),
                        self.rerun_tail(", then")
                    ),
                );
            }
            MrFacts::Read {
                number,
                read: MrRead::NotFound(why),
            } => {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{}: {why}, so its CI cannot gate {heads}, which are not merged",
                        MrRef::new(consumer, *number).link()
                    ),
                );
            }
            MrFacts::None => {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{consumer} has no MR, whose CI would gate {heads}, which are not \
                         merged: publish it (swl publish {consumer}){}",
                        self.rerun_tail(", then")
                    ),
                );
            }
            MrFacts::Read {
                read: MrRead::Error(why),
                ..
            }
            | MrFacts::NotLookedUp(why) => {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{consumer}: its MR cannot be read ({why}), so its CI cannot gate \
                         {heads}, which are not merged{}",
                        self.rerun_tail(";")
                    ),
                );
            }
            MrFacts::Conflict(numbers) => {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{consumer}: its MR is not one ({numbers:?}), so its CI cannot gate \
                         {heads}, which are not merged"
                    ),
                );
            }
        };
        let mr = MrRef::new(consumer, number);
        let which = mr.link();
        let _span = tracing::debug_span!("consumer gate", %which).entered();
        self.report.section_mr(&mr, &[consumer]);
        if let Some((root, c)) = checkout
            && f.remote == RemoteBranch::Same
        {
            let part = Part {
                which: which.clone(),
                repo: consumer,
                info,
                place: Place::Checkout { dir: &c.dir, root },
                consumer: true,
            };
            match refresh::refresh(self, &part)? {
                Step::Done => {}
                step => return Ok(step),
            }
        }
        if self.opts.direct && self.opts.force {
            self.report.warn(format!(
                "{which}: not reading its CI against {heads} (--direct --force)"
            ));
            return Ok(Step::Done);
        }
        let ci = match self.reader.commit_status(consumer, &info.head_sha) {
            Ok(ci) => ci,
            Err(e) => {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{which}: its CI cannot be read ({e:#}){}",
                        self.rerun_tail(";")
                    ),
                );
            }
        };
        tracing::debug!(?ci, "the consumer head's CI before its shared MRs merge");
        match ci {
            Some(CiState::Failing(s)) => {
                let force = match self.opts.direct {
                    true => " (or add --force to merge them anyway)",
                    false => "",
                };
                stop(
                    Waits::Anyone,
                    format!(
                        "{which}: CI failing ({s}) against {heads}, which are not merged: fix \
                         it{}{force}",
                        self.rerun_tail(", then")
                    ),
                )
            }
            Some(CiState::Pending) | Some(CiState::None) | None => stop(
                Waits::Nobody,
                format!(
                    "{which} waits for its CI against {heads} before they merge{}",
                    self.rerun_tail(";")
                ),
            ),
            Some(CiState::Green) => {
                let age = match self.ci_predates(consumer, number, &info.head_sha, &open) {
                    Ok(age) => age,
                    Err(e) => {
                        return stop(
                            Waits::Nobody,
                            format!(
                                "{which}: its CI runs cannot be read ({e:#}){}",
                                self.rerun_tail(";")
                            ),
                        );
                    }
                };
                match age {
                    CiAge::Counts => Ok(Step::Done),
                    CiAge::SharedUndated(shared, head) => stop(
                        Waits::Nobody,
                        format!(
                            "{which}: {shared} has no CI run at its head {} yet, which would \
                             tell whether the CI of {which} is newer (when none comes, Actions \
                             did not start one: an outage, or a path filter that skips it; \
                             push the head again){}",
                            short(head),
                            self.rerun_tail(";")
                        ),
                    ),
                    CiAge::Predates(shared, head) => self.rerun_ci(
                        &which,
                        consumer,
                        number,
                        &format!("its green CI ran before {shared} was at {}", short(head)),
                    ),
                }
            }
        }
    }

    /// Whether the CI of the consumer MR `repo#number` at `head` is newer
    /// than each of the shared MRs' heads in `shared`, which it built
    /// against: its latest Forgejo Actions run of each workflow for the MR
    /// (a `pull_request` run of `#number`,
    /// [`crate::forge::ActionRun::for_mr`]) came after the first run at each
    /// shared head (run ids grow with each run on the forge), which the push
    /// of that head started. A consumer without such runs at its head (CI
    /// that is not Forgejo Actions) cannot be dated: its CI counts. So does
    /// it when one of its runs is newer than every shared head's first run,
    /// though another workflow's is not (one that does not run on
    /// `reopened`): running its CI again would not make that one newer.
    fn ci_predates<'s>(
        &self,
        repo: &str,
        number: u64,
        head: &str,
        shared: &'s [(MrRef, &PrInfo)],
    ) -> Result<CiAge<'s>> {
        let mut latest: BTreeMap<String, u64> = BTreeMap::new();
        for run in self.reader.head_runs(repo, head)? {
            if !run.for_mr(number, head) {
                continue;
            }
            let id = latest.entry(run.workflow).or_default();
            *id = (*id).max(run.id);
        }
        let (Some(oldest), Some(newest)) = (
            latest.values().min().copied(),
            latest.values().max().copied(),
        ) else {
            tracing::debug!("no CI runs of the consumer MR at its head: its CI is not dated");
            return Ok(CiAge::Counts);
        };
        let mut firsts = Vec::new();
        for (mr, info) in shared {
            let first = self
                .reader
                .head_runs(&mr.repo, &info.head_sha)?
                .iter()
                .map(|r| r.id)
                .min();
            tracing::debug!(shared = %mr.link(), ?first, oldest, newest, "dating the consumer's CI");
            match first {
                None => return Ok(CiAge::SharedUndated(mr.link(), &info.head_sha)),
                Some(first) => firsts.push((first, mr, info)),
            }
        }
        if firsts.iter().all(|(first, ..)| newest > *first) {
            if oldest < firsts.iter().map(|(first, ..)| *first).max().unwrap_or(0) {
                tracing::debug!(
                    ?latest,
                    "a run of the consumer MR is newer than every shared head, another is not: \
                     its CI is not run again"
                );
            }
            return Ok(CiAge::Counts);
        }
        Ok(firsts
            .iter()
            .find(|(first, ..)| oldest < *first)
            .map_or(CiAge::Counts, |(_, mr, info)| {
                CiAge::Predates(mr.link(), &info.head_sha)
            }))
    }

    /// Runs the CI of the open MR `repo#number` (`which`) again, at the
    /// same head, by closing and reopening it (its workflows run on
    /// `reopened`), because `why`; then waits for nobody.
    fn rerun_ci(&self, which: &str, repo: &str, number: u64, why: &str) -> Result<Step> {
        if !self.act(
            &format!("rerun ci {which}"),
            &format!("run the CI of {which} again ({why}): close and reopen it"),
        )? {
            return self.dry_stop(&format!(
                "{which} waits for its CI, then the shared MRs merge"
            ));
        }
        // Re-running its jobs on the forge keeps their runs' ids, which
        // date the CI ([`Lander::ci_predates`]): it does not count.
        let not_rerun = "re-running its jobs on the forge does not count (they keep their old \
                         run ids)";
        if let CloseOutcome::Refused(why) = self.writer.close_pr(repo, number)? {
            return stop(
                Waits::Owner,
                format!(
                    "{which}: closing it to run its CI again was refused ({why}); {not_rerun}: \
                     push to its branch, or close and reopen it on the forge{}",
                    self.rerun_tail(", then")
                ),
            );
        }
        let reopened = self.writer.reopen_pr(repo, number).with_context(|| {
            format!(
                "{which} is now closed: it was closed to run its CI again, and reopening it \
                 failed; reopen it on the forge{}",
                self.rerun_tail(", then")
            )
        })?;
        if let Some(why) = reopened {
            return stop(
                Waits::Owner,
                format!(
                    "{which} is now closed: reopening it was refused ({why}); reopen it on the \
                     forge{}",
                    self.rerun_tail(", then")
                ),
            );
        }
        stop(
            Waits::Nobody,
            format!(
                "{which} waits for its CI, run again, before the shared MRs merge ({not_rerun}: \
                 push to its branch, or let swl close and reopen it){}",
                self.rerun_tail(";")
            ),
        )
    }

    /// Why `info`'s head is not mergeable by fast-forward into `repo`'s
    /// base, told by git in the repo's source after fetching the base
    /// branch: `None` when the head contains the base's tip, or when that
    /// cannot be told (a repo not in the config, a base without a remote, a
    /// head that cannot be fetched).
    fn base_missing(&self, repo: &str, info: &PrInfo) -> Option<String> {
        let base = match self.fetch_base(repo, info) {
            Ok(base) => base,
            Err(e) => {
                tracing::debug!(error = %format!("{e:#}"), "fetching the base before a merge");
                return None;
            }
        };
        let contains = base.contained_in(&info.head_sha);
        tracing::debug!(%repo, head = %info.head_sha, tip = %base.tip, contains, "the MR head against its base");
        (!contains).then(|| {
            format!(
                "its head {} does not contain {}/{} at {}",
                short(&info.head_sha),
                base.remote,
                base.branch,
                short(&base.tip)
            )
        })
    }

    /// `repo`'s base branch fetched into the repo's source, and `info`'s
    /// head there too (by its pull ref when the source lacks it). An error
    /// for a repo not in the config, a base without a remote, a fetch that
    /// fails, a head that cannot be fetched.
    fn fetch_base(&self, repo: &str, info: &PrInfo) -> Result<FetchedBase> {
        let base = FetchedBase::fetch(self.config, repo)?;
        base.fetch_head(repo, info.number, &info.head_sha)?;
        Ok(base)
    }

    /// Requests the merge of `info`'s head. Forgejo answers a 500 to a
    /// fast-forward-only merge it cannot do: when git shows that the head
    /// does not contain the base, that is [`MergeOutcome::NotFastForward`],
    /// else an error.
    fn request_merge(&self, repo: &str, info: &PrInfo, when: MergeWhen) -> Result<MergeOutcome> {
        let keep = self.keeps_branch(repo, info.number);
        let outcome = self
            .writer
            .request_merge(repo, info.number, &info.head_sha, when, keep)?;
        let MergeOutcome::ServerError(why) = outcome else {
            return Ok(outcome);
        };
        match self.base_missing(repo, info) {
            Some(missing) => Ok(MergeOutcome::NotFastForward(format!("{why}; {missing}"))),
            None => bail!(
                "merge request of {}: {why}",
                MrRef::new(repo, info.number).mention()
            ),
        }
    }

    /// The combined commit status of an MR head, read now; `None` when it
    /// cannot be read.
    fn ci_now(&self, repo: &str, head: &str) -> Option<CiState> {
        self.reader.commit_status(repo, head).ok().flatten()
    }

    /// Marks an open MR ready and merges it: now when its checks are green,
    /// else when they succeed. `rebase` is the step that makes it mergeable
    /// by fast-forward again when the base moved ([`Lander::rebase_step`]
    /// for `land`).
    ///
    /// Forgejo merges a scheduled MR on a later commit status event only:
    /// scheduled on checks that are green already, it never merges. So a
    /// green MR is merged directly, and so is one that turns green right
    /// after its merge was scheduled. A direct merge that branch protection
    /// refuses leaves the schedule in place, or makes one. Nothing is
    /// requested for a head that git shows does not contain the base: that
    /// merge cannot be a fast-forward.
    pub(crate) fn merge(
        &self,
        which: &str,
        repo: &str,
        info: &PrInfo,
        rebase: &str,
    ) -> Result<Step> {
        if let Some(why) = info.landing_hold(which) {
            return stop(Waits::Anyone, why);
        }
        self.merge_stages
            .borrow_mut()
            .remove(&format!("{repo}#{}", info.number));
        if self.opts.direct {
            return self.merge_direct(which, repo, info, rebase);
        }
        let ci = self.ci_now(repo, &info.head_sha);
        tracing::debug!(%which, ?ci, "the head's combined commit status before merging");
        if let Some(CiState::Failing(s)) = &ci {
            return self.merge_stop(
                repo,
                info.number,
                MergeStage::CiFailing,
                Waits::Anyone,
                format!(
                    "{which}: CI failing ({s}); fix it{}",
                    self.rerun_tail(", then")
                ),
            );
        }
        if let Some(why) = self.base_missing(repo, info) {
            let outcome = MergeOutcome::NotFastForward(why);
            return self.merge_answer(which, repo, info, outcome, rebase);
        }
        if let Some(step) = self.mark_ready(which, repo, info)? {
            return Ok(step);
        }
        if ci == Some(CiState::Green) {
            return self.merge_now(which, repo, info, rebase, false);
        }
        if !self.act(
            &format!("merge {which}"),
            &schedule_what(which, info, self.branch_fate(repo, info.number)),
        )? {
            return self.dry_stop(&format!("{which} merges when its checks succeed"));
        }
        let outcome = self.request_merge(repo, info, MergeWhen::ChecksSucceed)?;
        if outcome == MergeOutcome::Scheduled {
            if self.ci_now(repo, &info.head_sha) == Some(CiState::Green) {
                self.report.step(format!(
                    "{which}: its checks turned green as the merge was scheduled, and no later \
                     status would start it"
                ));
                return self.merge_now(which, repo, info, rebase, true);
            }
            return self.merge_stop(
                repo,
                info.number,
                MergeStage::Scheduled,
                Waits::Nobody,
                format!(
                    "{which} waits for CI, then it merges (merge when checks succeed){}",
                    self.rerun_tail(";")
                ),
            );
        }
        self.merge_answer(which, repo, info, outcome, rebase)
    }

    /// Merges an MR whose checks are green with a plain fast-forward merge.
    /// Forgejo deletes a pending schedule when it merges (relied on, not
    /// verified against a running Forgejo); a stale one on a merged MR does
    /// nothing. A refusal by branch protection or permissions keeps the
    /// schedule (`scheduled`), or requests one.
    fn merge_now(
        &self,
        which: &str,
        repo: &str,
        info: &PrInfo,
        rebase: &str,
        scheduled: bool,
    ) -> Result<Step> {
        let what = format!(
            "merge {which} at {} now, its checks being green (fast-forward only, {})",
            short(&info.head_sha),
            self.branch_fate(repo, info.number)
        );
        if !self.act(&format!("merge now {which}"), &what)? {
            return self.dry_stop(&format!("{which} is merged"));
        }
        let outcome = self.request_merge(repo, info, MergeWhen::Now)?;
        match &outcome {
            MergeOutcome::Scheduled => self.merge_stop(
                repo,
                info.number,
                MergeStage::Scheduled,
                Waits::Nobody,
                format!(
                    "{which}: the forge did not merge it yet{}",
                    self.rerun_tail(";")
                ),
            ),
            MergeOutcome::ChecksPending(_)
            | MergeOutcome::NeedsApproval(_)
            | MergeOutcome::Refused(_)
                if !self.merged_now(repo, info.number) =>
            {
                let note = if scheduled {
                    "its merge stays scheduled for when its checks succeed".to_string()
                } else {
                    self.schedule_after_refusal(which, repo, info)?
                };
                self.refusal(which, repo, info, outcome, &note)
            }
            _ => self.merge_answer(which, repo, info, outcome, rebase),
        }
    }

    /// Requests the scheduled merge of an MR whose direct merge was refused;
    /// what came of it, for the message.
    fn schedule_after_refusal(&self, which: &str, repo: &str, info: &PrInfo) -> Result<String> {
        self.act(
            &format!("merge {which}"),
            &schedule_what(which, info, self.branch_fate(repo, info.number)),
        )?;
        let answer = self.request_merge(repo, info, MergeWhen::ChecksSucceed);
        Ok(match answer {
            Ok(MergeOutcome::Scheduled) => {
                "its merge is scheduled for when its checks succeed".to_string()
            }
            Ok(MergeOutcome::Refused(why)) => {
                format!("scheduling its merge was refused too: {why}")
            }
            Ok(other) => format!("its merge could not be scheduled: {other:?}"),
            Err(e) => format!("scheduling its merge failed: {e:#}"),
        })
    }

    /// The stop for a refused direct merge; `note` says what became of the
    /// schedule.
    fn refusal(
        &self,
        which: &str,
        repo: &str,
        info: &PrInfo,
        outcome: MergeOutcome,
        note: &str,
    ) -> Result<Step> {
        let number = info.number;
        match outcome {
            MergeOutcome::ChecksPending(why) => {
                self.checks_refusal(which, repo, info, &why, &format!("; {note}"))
            }
            MergeOutcome::NeedsApproval(why) => stop(
                Waits::Owner,
                format!(
                    "approve {which} on the forge ({why}); {note}{}{}",
                    self.rerun_tail("; then"),
                    self.direct_hint(repo, number)
                ),
            ),
            MergeOutcome::Refused(why) => stop(
                Waits::Owner,
                format!(
                    "merge {which} (the forge refused: {why}); {note}{}",
                    self.direct_hint(repo, number)
                ),
            ),
            other => unreachable!("not a refusal: {other:?}"),
        }
    }

    /// The stop at a merge of `info` that the forge refused for required
    /// status checks (`why`; `note`, `; …` or empty, says what became of
    /// its schedule). While a check of its head is pending, it waits for
    /// nobody; once none is ([`Lander::unreported_checks`]), a check that
    /// the base's branch protection requires is one that no run reports (a
    /// workflow the change renamed, say): for the owner, who fixes the
    /// branch protection or lands the MR with `--direct`.
    fn checks_refusal(
        &self,
        which: &str,
        repo: &str,
        info: &PrInfo,
        why: &str,
        note: &str,
    ) -> Result<Step> {
        let Some(missing) = self.unreported_checks(repo, info) else {
            return self.merge_stop(
                repo,
                info.number,
                MergeStage::CiPending,
                Waits::Nobody,
                format!(
                    "{which}: a required status check has not passed yet ({why}){note}{}",
                    self.rerun_tail(";")
                ),
            );
        };
        let branch = self.base_branch_of(repo, info);
        let unreported = match missing.as_slice() {
            [] => format!(
                "so a check that the branch protection of {branch} requires is reported by no run"
            ),
            contexts => format!(
                "and no status on it reports {}, which the branch protection of {branch} requires",
                contexts
                    .iter()
                    .map(|c| format!("{c:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        stop(
            Waits::Owner,
            format!(
                "{which}: the forge refuses its merge for required status checks ({why}), but no \
                 check of its head {} is pending, {unreported}{note}; fix the required checks \
                 of {branch}'s branch protection{}{}",
                short(&info.head_sha),
                self.rerun_tail(", then"),
                self.direct_hint(repo, info.number)
            ),
        )
    }

    /// When no check of `info`'s head is pending (its combined status
    /// green, and no Actions run at the head unfinished): the status
    /// contexts that the branch protection of its base requires and no
    /// status of the head matches, as far as the forge says (none when it
    /// does not). `None` while a check is pending, or when that cannot be
    /// read.
    fn unreported_checks(&self, repo: &str, info: &PrInfo) -> Option<Vec<String>> {
        let head = &info.head_sha;
        if self.ci_now(repo, head) != Some(CiState::Green) {
            return None;
        }
        match self.reader.head_runs(repo, head) {
            Ok(runs) if runs.iter().any(|r| !r.finished()) => return None,
            Ok(_) => {}
            Err(e) => {
                tracing::debug!(error = %format!("{e:#}"), "the head's CI runs, for required checks")
            }
        }
        let reported: Vec<String> = match self.reader.status_checks(repo, head) {
            Ok(Some(checks)) if checks.iter().any(|c| c.pending()) => return None,
            Ok(Some(checks)) => checks.into_iter().map(|c| c.context).collect(),
            Ok(None) => Vec::new(),
            Err(e) => {
                tracing::debug!(error = %format!("{e:#}"), "the head's statuses, for required checks");
                Vec::new()
            }
        };
        let required = match self
            .reader
            .required_checks(repo, &self.base_branch_of(repo, info))
        {
            Ok(required) => required.unwrap_or_default(),
            Err(e) => {
                tracing::debug!(error = %format!("{e:#}"), "the base's required checks");
                Vec::new()
            }
        };
        Some(
            required
                .into_iter()
                .filter(|p| !reported.iter().any(|c| context_matches(p, c)))
                .collect(),
        )
    }

    /// The branch `info` merges into: as the forge says, else `repo`'s base
    /// branch.
    fn base_branch_of(&self, repo: &str, info: &PrInfo) -> String {
        info.base_ref.clone().unwrap_or_else(|| {
            let base = self.config.base_for(repo);
            base.split_once('/').map_or(base, |(_, b)| b).to_string()
        })
    }

    /// For the stops at a merge that the user may not do: the owner can
    /// land the MR with `swl land --direct` instead, or with what
    /// [`Lander::offer_direct`] offers for it.
    fn direct_hint(&self, repo: &str, number: u64) -> String {
        let command = match self.cmd {
            CMD => Some("swl land --direct".to_string()),
            _ => self
                .direct_offers
                .borrow()
                .get(&format!("{repo}#{number}"))
                .cloned(),
        };
        command.map_or_else(String::new, |c| {
            format!("; or, as the owner, {c} pushes it to its base instead")
        })
    }

    /// Whether the forge shows the MR merged (by hand, or by its schedule).
    fn merged_now(&self, repo: &str, number: u64) -> bool {
        matches!(
            self.reader.pr(repo, number),
            Ok(Some(PrInfo {
                state: PrState::Merged { .. },
                ..
            }))
        )
    }

    /// The stop when the forge says `which` is merged already but the
    /// re-read does not show it.
    fn unconfirmed_merge(&self, which: &str) -> Result<Step> {
        stop(
            Waits::Nobody,
            format!(
                "the forge says {which} is already merged, but reading it back does not show \
                 it{}",
                self.rerun_tail(";")
            ),
        )
    }

    /// The step after the forge's answer to a merge request.
    fn merge_answer(
        &self,
        which: &str,
        repo: &str,
        info: &PrInfo,
        outcome: MergeOutcome,
        rebase: &str,
    ) -> Result<Step> {
        match outcome {
            MergeOutcome::Merged => {
                self.report
                    .outcome(Tone::Good, format!("{which} is merged"));
                self.cancel_landed_runs(which, repo, info.number, Some(&info.head_sha));
                Ok(Step::Progress)
            }
            MergeOutcome::Scheduled => self.merge_stop(
                repo,
                info.number,
                MergeStage::Scheduled,
                Waits::Nobody,
                format!(
                    "{which} waits for CI, then it merges (merge when checks succeed){}",
                    self.rerun_tail(";")
                ),
            ),
            _ if self.merged_now(repo, info.number) => {
                self.cancel_landed_runs(which, repo, info.number, None);
                Ok(Step::Progress)
            }
            MergeOutcome::AlreadyMerged => self.unconfirmed_merge(which),
            MergeOutcome::Refused(why) => stop(
                Waits::Owner,
                format!(
                    "merge {which} (the forge refused: {why}){}",
                    self.direct_hint(repo, info.number)
                ),
            ),
            MergeOutcome::ChecksPending(why) => self.checks_refusal(which, repo, info, &why, ""),
            MergeOutcome::NeedsApproval(why) => stop(
                Waits::Owner,
                format!(
                    "approve {which} on the forge ({why}){}{}",
                    self.rerun_tail(", then"),
                    self.direct_hint(repo, info.number)
                ),
            ),
            MergeOutcome::NotFastForward(why) => stop(
                Waits::Anyone,
                match rebase.is_empty() {
                    // A caller under follow (`swl bump`'s, whose rerun
                    // rebuilds the branch) says nothing to rebase.
                    true => format!("{which} is not mergeable by fast-forward: {why}"),
                    false => format!("{rebase} ({which} is not mergeable by fast-forward: {why})"),
                },
            ),
            MergeOutcome::HeadMoved(why) => stop(
                Waits::Anyone,
                format!("{which}: its head moved ({why}){}", self.rerun_tail(";")),
            ),
            MergeOutcome::TryLater(why) => stop(
                Waits::Nobody,
                format!(
                    "{which}: the forge is not ready ({why}){}",
                    self.rerun_tail(";")
                ),
            ),
            MergeOutcome::ServerError(why) => bail!(
                "{}: merge request: {why}",
                MrRef::new(repo, info.number).mention()
            ),
        }
    }

    /// `land`'s step for an MR whose branch is not mergeable by
    /// fast-forward: a rerun rebases it ([`refresh::refresh`]); under a
    /// follow run, whose loop's rerun rebases it, `swl refresh` alone.
    fn rebase_step(&self, repo: &str, info: &PrInfo) -> String {
        let base = self.config.base_for(repo);
        let base_branch = base.split_once('/').map_or(base, |(_, b)| b);
        let how = match self.opts.follow {
            true => "swl refresh".to_string(),
            false => format!("rerun {}, or swl refresh", self.rerun()),
        };
        format!("rebase {} onto {base_branch}: {how}", info.head_ref)
    }

    /// `--direct`: lands an open MR without the forge's merge, as the owner
    /// may, in place of [`Lander::merge`]: [`Lander::merge_direct_onto`] its
    /// base, fetched.
    pub(crate) fn merge_direct(
        &self,
        which: &str,
        repo: &str,
        info: &PrInfo,
        rebase: &str,
    ) -> Result<Step> {
        let base = self
            .fetch_base(repo, info)
            .with_context(|| format!("{which}: reading its base"))?;
        self.merge_direct_onto(which, repo, info, rebase, &base)
    }

    /// `--direct` onto `base`, just fetched: cancels the MR's scheduled
    /// merge, pushes its head to the base branch (a fast-forward, never
    /// forced, so that branch protection asks nothing but the owner's push
    /// rights), marks it merged at its head ([`Lander::mark_merged`]) and
    /// deletes its branch. A head that the base has already (a rerun after
    /// the push) is only marked merged. It does not wait for CI; a failing
    /// CI stops it, unless `--force`.
    fn merge_direct_onto(
        &self,
        which: &str,
        repo: &str,
        info: &PrInfo,
        rebase: &str,
        base: &FetchedBase,
    ) -> Result<Step> {
        if let Some(why) = info.landing_hold(which) {
            return stop(Waits::Anyone, why);
        }
        let cmd = self.rerun();
        let (src, remote, branch) = (&base.src, &base.remote, &base.branch);
        let head = &info.head_sha;
        if !base.is_base_of(info) {
            return stop(
                Waits::Anyone,
                format!(
                    "{which} merges into {}, not {branch}: {cmd} pushes only to the repo's base",
                    info.base_ref
                        .as_deref()
                        .unwrap_or("a branch the forge does not name")
                ),
            );
        }
        if base.has(head) {
            return self.mark_merged(which, repo, info, base);
        }
        if !base.contained_in(head) {
            return stop(
                Waits::Anyone,
                format!(
                    "{rebase} ({which} is not mergeable by fast-forward: its head {} does not \
                     contain {remote}/{branch} at {})",
                    short(head),
                    short(&base.tip)
                ),
            );
        }
        let ci = self.ci_now(repo, head);
        tracing::debug!(%which, ?ci, "the head's combined commit status before a direct merge");
        match ci {
            Some(CiState::Green) => {}
            Some(CiState::Failing(s)) if !self.opts.force => {
                return self.merge_stop(
                    repo,
                    info.number,
                    MergeStage::CiFailing,
                    Waits::Anyone,
                    format!(
                        "{which}: CI failing ({s}); fix it{} (or add --force \
                         to merge it anyway)",
                        self.rerun_tail(", then")
                    ),
                );
            }
            Some(CiState::Failing(s)) => self.report.warn(format!(
                "{which}: CI failing ({s}); merging it anyway (--force)"
            )),
            other => {
                let state = match other {
                    Some(CiState::Pending) => "CI pending",
                    Some(CiState::None) => "no CI status yet",
                    _ => "its CI status cannot be read",
                };
                self.report.warn(format!(
                    "{which}: not waiting for CI ({state}): --direct merges it now"
                ));
            }
        }
        if let Some(step) = self.mark_ready(which, repo, info)? {
            return Ok(step);
        }
        if self.act(
            &format!("cancel {which}"),
            &format!("cancel the scheduled merge of {which}, if any"),
        )? {
            match self.writer.cancel_scheduled_merge(repo, info.number)? {
                CancelOutcome::Cancelled => {
                    self.report
                        .detail(format!("{which}: its scheduled merge is cancelled"));
                }
                CancelOutcome::NoneScheduled => {
                    self.report
                        .detail(format!("{which}: no merge was scheduled"));
                }
                CancelOutcome::Refused(why) => {
                    return stop(
                        Waits::Owner,
                        format!(
                            "{which}: cancelling its scheduled merge was refused ({why}); cancel \
                             it on the forge{}",
                            self.rerun_tail(", then")
                        ),
                    );
                }
            }
        }
        let push = format!(
            "git -C {} push {remote} {head}:refs/heads/{branch}",
            src.display()
        );
        let what = format!(
            "merge {which} directly: push its head {} to {remote}/{branch} (fast-forward; the \
             approvals and checks that the forge's merge asks for do not apply to the push)",
            short(head)
        );
        if !self.act_running(&format!("push {which}"), &what, Some(&push))? {
            return self.mark_merged(which, repo, info, base);
        }
        let refspec = format!("{head}:refs/heads/{branch}");
        if let Err(e) = git(src, &["push", remote, &refspec]) {
            return match push_rejection(&format!("{e:#}")) {
                None => Err(e.context(format!(
                    "pushing {} to {branch}",
                    MrRef::new(repo, info.number).mention()
                ))),
                Some(Rejection::Moved) => stop(
                    Waits::Nobody,
                    format!(
                        "{which}: {remote}'s {branch} moved since it was fetched{}",
                        self.rerun_tail(";")
                    ),
                ),
                Some(Rejection::Refused(reason)) => stop(
                    Waits::Owner,
                    format!(
                        "merge {which} directly: {push} (the push was refused: {reason}); only \
                         the owner may push to {branch}"
                    ),
                ),
            };
        }
        self.mark_merged(which, repo, info, base)
    }

    /// `--direct`: marks the MR merged at its head, which the base has, as
    /// merged by hand; then deletes its branch. A forge that refuses it is
    /// for the owner ([`refused_marking`]); a rerun marks it. The MR has
    /// landed by the push already: its CI runs are cancelled first.
    pub(crate) fn mark_merged(
        &self,
        which: &str,
        repo: &str,
        info: &PrInfo,
        base: &FetchedBase,
    ) -> Result<Step> {
        let (head, branch) = (&info.head_sha, &base.branch);
        self.cancel_landed_runs(which, repo, info.number, Some(head));
        let what = format!(
            "mark {which} merged at {} (merged by hand: {}/{branch} has it)",
            short(head),
            base.remote
        );
        if !self.act(&format!("mark {which} merged"), &what)? {
            self.delete_branch(which, repo, info, base)?;
            return self.dry_stop(&format!("{which} is merged"));
        }
        match self.writer.mark_merged(repo, info.number, head)? {
            MarkOutcome::Marked => {}
            MarkOutcome::Refused(_) | MarkOutcome::Conflict(_) | MarkOutcome::AlreadyMerged
                if self.merged_now(repo, info.number) => {}
            MarkOutcome::AlreadyMerged => return self.unconfirmed_merge(which),
            MarkOutcome::Refused(why) => {
                return stop(
                    Waits::Owner,
                    refused_marking(which, repo, branch, &why, &self.rerun_hint()),
                );
            }
            MarkOutcome::Conflict(why) => {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{which}: the forge does not find {} in {branch} yet ({why}){}",
                        short(head),
                        self.rerun_tail(";")
                    ),
                );
            }
        }
        self.report.outcome(
            Tone::Good,
            format!("{which} is merged ({branch} has its head {})", short(head)),
        );
        self.delete_branch(which, repo, info, base)?;
        Ok(Step::Progress)
    }

    /// `--direct`: deletes the merged MR's branch, as the forge's merge
    /// does (and the branch of a bump MR closed as obsolete): only a branch
    /// of the repo itself, not the base nor one that [`Lander::keep_branch`]
    /// keeps, and only at the merged head (a lease). Unlike the forge's
    /// merge, deleting a branch by a push closes every open MR that has it
    /// as head or base: a branch that another open MR has, or one when the
    /// open MRs cannot be listed, is kept. A deletion that fails is a
    /// warning.
    fn delete_branch(
        &self,
        which: &str,
        repo: &str,
        info: &PrInfo,
        base: &FetchedBase,
    ) -> Result<()> {
        let (branch, remote) = (&info.head_ref, &base.remote);
        let own = info
            .head_repo
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case(&slug(repo)));
        if !own
            || *branch == base.branch
            || branch.starts_with("refs/")
            || !valid_branch(branch)
            || self.keeps_branch(repo, info.number)
        {
            return Ok(());
        }
        let listed = match self.reader.open_prs(repo) {
            Ok(Some(prs)) => Ok(prs),
            Ok(None) => Err(self.reader.not_found().to_string()),
            Err(e) => Err(format!("{e:#}")),
        };
        let others = match listed {
            Ok(prs) => prs,
            Err(why) => {
                self.report.warn(format!(
                    "{which}: its branch {branch} is kept: the open MRs of {repo}, which deleting \
                     it would close if they had it, cannot be listed: {why}"
                ));
                return Ok(());
            }
        };
        let users: Vec<String> = others
            .iter()
            .filter(|p| p.number != info.number && uses_branch(p, repo, branch))
            .map(|p| MrRef::new(repo, p.number).mention())
            .collect();
        if !users.is_empty() {
            self.report.detail(format!(
                "{which}: its branch {branch} is kept: deleting it would close {}, open with it \
                 as head or base",
                users.join(", ")
            ));
            return Ok(());
        }
        let what = format!("delete {which}'s branch {branch} on {remote}");
        if !self.act(&format!("delete {which}"), &what)? {
            return Ok(());
        }
        let lease = format!("--force-with-lease=refs/heads/{branch}:{}", info.head_sha);
        let refspec = format!(":refs/heads/{branch}");
        if let Err(e) = git(&base.src, &["push", "--quiet", &lease, remote, &refspec]) {
            self.report.warn(format!(
                "{which}: its branch {branch} is not deleted: {e:#}"
            ));
        }
        Ok(())
    }

    /// Step 2: fast-forwards `branch` on the forge to the merge commit.
    pub(crate) fn promote(
        &self,
        which: &str,
        repo: &str,
        merge_commit: &str,
        branch: &str,
    ) -> Result<Step> {
        let rc = self.config.repo(repo)?;
        let src = &rc.source;
        let remote = base_remote(src, rc.base())?.unwrap_or_else(|| "origin".into());
        let tracking = format!("refs/remotes/{remote}/{branch}");
        let tip =
            git(src, &["rev-parse", "--verify", "--quiet", &tracking]).with_context(|| {
                format!(
                    "{which}: {remote}/{branch} is not known in {}",
                    src.display()
                )
            })?;
        let cmd = format!(
            "git -C {} push {remote} {merge_commit}:refs/heads/{branch}",
            src.display()
        );
        if git_ok(src, &["merge-base", "--is-ancestor", &tip, merge_commit]).is_none() {
            return stop(
                Waits::Owner,
                format!(
                    "promote {branch}: {remote}/{branch} at {} is not an ancestor of {which}'s \
                     merge commit {}, so it cannot be fast-forwarded (swl never force-pushes a \
                     promotion branch)",
                    short(&tip),
                    short(merge_commit)
                ),
            );
        }
        let range = format!("{tip}..{merge_commit}");
        let promoted = git(src, &["log", "--reverse", "--format=%h %s", &range])?;
        if !promoted.is_empty() {
            let lines: Vec<&str> = promoted.lines().collect();
            self.report.step(format!(
                "{which}: {branch} at {} gets {} commit(s):\n  {}",
                short(&tip),
                lines.len(),
                lines.join("\n  ")
            ));
        }
        let what = format!("promote {which}");
        if !self.act_running(&what, &what, Some(&cmd))? {
            return self.dry_stop(&format!(
                "{branch} has {which}, and its declared source too"
            ));
        }
        let refspec = format!("{merge_commit}:refs/heads/{branch}");
        match git(src, &["push", &remote, &refspec]) {
            Ok(_) => Ok(Step::Progress),
            Err(e) => match push_rejection(&format!("{e:#}")) {
                None => Err(e.context(format!("promoting {which}"))),
                Some(Rejection::Moved) => stop(
                    Waits::Nobody,
                    format!(
                        "promote {which}: {remote}'s {branch} moved since it was fetched{}",
                        self.rerun_tail(";")
                    ),
                ),
                Some(Rejection::Refused(reason)) => stop(
                    Waits::Owner,
                    format!("promote: {cmd} (the push was refused: {reason})"),
                ),
            },
        }
    }

    /// Common as a consumer, its MR merged: promoted as a shared MR is in
    /// step 2, to the branch and declared sources that common's consumers
    /// declare.
    fn promote_consumer(&self, which: &str, p: &ConsumerPromotion) -> Result<Step> {
        let promotion = match &p.promotion {
            Ok(promotion) => promotion,
            Err(e) => {
                return stop(
                    Waits::Nobody,
                    format!("{which}: {e}{}", self.rerun_tail(";")),
                );
            }
        };
        let (commit, branch) = (&p.commit, &promotion.branch);
        match &promotion.on_forge {
            Err(err) => stop(
                Waits::Owner,
                format!("{which}: promote {branch} (cannot tell whether done: {err})"),
            ),
            Ok(false) => {
                let step = self.promote(which, COMMON_REPO, commit, branch)?;
                if step == Step::Progress {
                    self.report.outcome(
                        Tone::Good,
                        format!(
                            "{which}: promoted {branch} to {}; next: swl bump, to move the \
                             consumers",
                            short(commit)
                        ),
                    );
                }
                Ok(step)
            }
            Ok(true) => {
                for url in &p.mirrors {
                    match self.mirror(which, url, branch, commit)? {
                        Step::Done => {}
                        step => return Ok(step),
                    }
                }
                Ok(Step::Done)
            }
        }
    }

    /// Waits for the declared source (common's GitHub mirror) to have the
    /// merge commit in `branch`.
    pub(crate) fn mirror(
        &self,
        which: &str,
        url: &str,
        branch: &str,
        merge_commit: &str,
    ) -> Result<Step> {
        let deadline = Instant::now() + self.opts.timeout;
        let refname = format!("refs/heads/{branch}");
        loop {
            let has = ancestry::remote_head(url, &refname)
                .and_then(|tip| ancestry::is_ancestor(url, merge_commit, &tip, false));
            if has == Ok(true) {
                return Ok(Step::Done);
            }
            let why = match has {
                Err(e) => format!("cannot tell yet: {e}"),
                _ => "not yet".into(),
            };
            if self.opts.dry_run || Instant::now() + self.opts.interval > deadline {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{which}: waiting for {url} {branch} to have {} ({why}){}",
                        short(merge_commit),
                        self.rerun_tail(";")
                    ),
                );
            }
            self.report.detail(format!(
                "{which}: {url} {branch} does not have {} yet; checking again in {}s",
                short(merge_commit),
                self.opts.interval.as_secs()
            ));
            thread::sleep(self.opts.interval);
        }
    }

    /// Step 3 for one consumer checkout of the workspace at `ws_root`.
    fn consumer(&self, rows: &[Row], ws_root: &Path, c: &Checkout) -> Result<Step> {
        let _span = tracing::debug_span!("consumer", name = %c.name).entered();
        self.report.section(&c.name);
        let Some(row) = rows
            .iter()
            .find(|r| r.name == c.name && r.follows.is_none())
        else {
            return stop(
                Waits::Nobody,
                format!("{}: no status{}", c.name, self.rerun_tail(";")),
            );
        };
        if let RowFacts::Consumer(ConsumerFacts {
            mr: MrFacts::Read { number, read },
            ..
        }) = &row.facts
        {
            let mr = MrRef::new(&c.name, *number);
            let which = mr.link();
            self.report.section_mr(&mr, &[&c.name]);
            // Before anything is written for it, its CI runs' cancels too.
            if let Some(step) = refuse_experiment(&which, row, None) {
                return Ok(step);
            }
            if let MrRead::Merged { .. } = read {
                self.cancel_landed_runs(&which, &c.name, *number, None);
            }
        }
        if let (Stage::NoChange(_) | Stage::NotAChange(_), RowFacts::Consumer(f)) =
            (&row.verdict.stage, &row.facts)
        {
            // Whether the workspace's MR is open, or this branch's merged,
            // is unknown: landing the rest could remove the workspace
            // without it.
            if let Some(why) = &f.branch_mr_error {
                return stop(
                    Waits::Nobody,
                    format!("{}: {why}{}", c.name, self.rerun_tail(";")),
                );
            }
            // The workspace's open MR is not checked out: landing the rest
            // would remove the workspace without it.
            let Some((info, branch)) = &f.workspace_mr else {
                return Ok(Step::Done);
            };
            return stop(
                Waits::Anyone,
                format!(
                    "{}: {}; next: {}\n  {}",
                    c.name,
                    row.verdict.stage,
                    status::switch_step(&c.dir.display().to_string(), branch),
                    status::land_from_note(&MrRef::new(&c.name, info.number), branch)
                ),
            );
        }
        if row.verdict.stage == Stage::Landed
            && let RowFacts::Consumer(f) = &row.facts
            && let Some(step) = self.pushed_unmarked(c, f)?
        {
            return Ok(step);
        }
        if row.verdict.stage == Stage::Landed {
            return Ok(Step::Done);
        }
        let RowFacts::Consumer(f) = &row.facts else {
            return stop_at(row);
        };
        if let Some(p) = &f.promotion {
            let which = match &f.mr {
                MrFacts::Read { number, .. } => MrRef::new(&c.name, *number).link(),
                _ => c.name.clone(),
            };
            return self.promote_consumer(&which, p);
        }
        let Some(branch) = &f.topic else {
            return stop_at(row);
        };
        if f.dirty {
            return stop(
                Waits::Anyone,
                format!("{}: commit or stash the uncommitted changes first", c.name),
            );
        }
        if let (
            Stage::Obsolete(base),
            MrFacts::Read {
                read: MrRead::Open { info, .. },
                ..
            },
        ) = (&row.verdict.stage, &f.mr)
        {
            return self.close_obsolete(&c.dir, &c.name, info, base);
        }
        if !f.unpublished_inputs.is_empty() {
            return stop_at(row);
        }
        let remote = base_remote(&c.dir, &f.base)?.unwrap_or_else(|| "origin".into());
        // An AGit MR of the branch has its head where the remote branch
        // would, as status reads it.
        let agit = match &f.mr {
            MrFacts::Read {
                read: MrRead::Open { info, .. },
                ..
            } if info.agit.as_ref().is_some_and(|a| a.topic == *branch) => Some(info),
            _ => None,
        };
        let remote_head = git(
            &c.dir,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/remotes/{remote}/{branch}"),
            ],
        )
        .ok()
        .or_else(|| agit.map(|info| info.head_sha.clone()));
        match f.remote {
            RemoteBranch::Missing | RemoteBranch::Other => return stop_at(row),
            RemoteBranch::Behind => {
                let rh = remote_head.as_deref().unwrap_or("HEAD");
                let changed = git(&c.dir, &["diff", "--name-only", rh, "HEAD"])?;
                if changed
                    .lines()
                    .any(|f| f != "flake.lock" && f != MANIFEST_FILE)
                {
                    return stop(
                        Waits::Anyone,
                        format!(
                            "{}: {branch} has unpushed commits besides a landing; swl publish {}",
                            c.name, c.name
                        ),
                    );
                }
            }
            RemoteBranch::Same => {}
        }
        let (number, read) = match &f.mr {
            MrFacts::Read { number, read } => (*number, read),
            MrFacts::None => {
                return stop(
                    Waits::Anyone,
                    format!("{}: {branch} has no MR; swl publish {}", c.name, c.name),
                );
            }
            _ => return stop_at(row),
        };
        let which = MrRef::new(&c.name, number).link();
        let info = match read {
            MrRead::Merged { .. } => return Ok(Step::Done),
            MrRead::Open { info, .. } => info,
            _ => return stop_at(row),
        };
        // The MR was found by its head commit: it must be this branch's.
        if info.branch() != branch || Some(info.head_sha.as_str()) != remote_head.as_deref() {
            return stop(
                Waits::Anyone,
                format!(
                    "{which} is not the MR of {branch} at {}: the forge has {} at {}; check it on \
                     the forge",
                    remote_head.as_deref().map_or("(none)", short),
                    info.branch(),
                    short(&info.head_sha)
                ),
            );
        }
        if let Some(why) =
            next_forks_hold(self.config, Some(&c.dir), &c.name, number, &info.head_sha)?
        {
            return stop(Waits::Anyone, why);
        }
        if let Some(step) = self.mark_ready(&which, &c.name, info)? {
            return Ok(step);
        }
        // A landing commit not pushed yet is pushed first; the next pass
        // rebases the branch with it.
        if f.remote == RemoteBranch::Same {
            let part = Part {
                which: which.clone(),
                repo: &c.name,
                info,
                place: Place::Checkout {
                    dir: &c.dir,
                    root: ws_root,
                },
                consumer: true,
            };
            match refresh::refresh(self, &part)? {
                Step::Done => {}
                step => return Ok(step),
            }
        }
        match finalize::land_all(&c.dir, self.reader, self.opts.dry_run)? {
            Landing::NoManifest => {}
            Landing::Empty => {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{}: {MANIFEST_FILE} has no entries; git rm {MANIFEST_FILE}, commit{}",
                        c.name,
                        self.rerun_tail(", then")
                    ),
                );
            }
            Landing::Waiting(lines) => {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{}: not every entry has landed, so no landing is pushed:\n  {}",
                        c.name,
                        lines.join("\n  ")
                    ),
                );
            }
            Landing::WouldLand(lines) => {
                self.report.step(format!(
                    "would finalize {}:\n  {}",
                    c.name,
                    lines.join("\n  ")
                ));
                return self.dry_stop(&format!(
                    "then push the landing to {branch} and request the merge of {which}"
                ));
            }
            Landing::Committed(done) => {
                self.report.outcome(
                    Tone::Good,
                    format!(
                        "{}: committed {} on {branch}: {}",
                        c.name,
                        short(&done.head),
                        done.subject
                    ),
                );
                return Ok(Step::Progress);
            }
        }
        if f.remote == RemoteBranch::Behind {
            let what = format!(
                "push {}'s landing to {remote}/{branch} (fast-forward)",
                c.name
            );
            if !self.act(&format!("push {}", c.name), &what)? {
                return self.dry_stop(&format!("then request the merge of {which}"));
            }
            let head = git(&c.dir, &["rev-parse", "HEAD"])?;
            let dest = match agit {
                Some(_) => crate::forge::pull_ref(number),
                None => format!("refs/heads/{branch}"),
            };
            let refspec = format!("{head}:{dest}");
            git(&c.dir, &["push", "--quiet", &remote, &refspec])?;
            record_push(&c.dir, branch, &head)?;
            return self.await_pull_head(&c.dir, &remote, &which, number);
        }
        self.merge(&which, &c.name, info, &self.rebase_step(&c.name, info))
    }

    /// Step 3 for the consumer MR `info` of `repo` whose change is in its
    /// base already ([`Stage::Obsolete`]), read in the checkout `dir`:
    /// closed, with a comment that names the base's commit that has its
    /// change. Closed so, it counts as landed ([`status::consumer_verdict`]).
    /// A bump MR's branch is deleted then ([`Lander::delete_branch`]).
    fn close_obsolete(&self, dir: &Path, repo: &str, info: &PrInfo, base: &str) -> Result<Step> {
        let number = info.number;
        let which = MrRef::new(repo, number).link();
        let tip = git(dir, &["rev-parse", &format!("{base}^{{commit}}")])?;
        let bump = match info.head_ref == BUMP_BRANCH {
            true => format!(", and delete its branch {BUMP_BRANCH} for the next swl bump"),
            false => String::new(),
        };
        let what = format!(
            "close {which}: its change is in {base} at {} already (merging it would change \
             nothing), so it counts as landed{bump}",
            short(&tip)
        );
        if !self.act(&format!("close {which}"), &what)? {
            return self.dry_stop(&format!("{which} counts as landed"));
        }
        let branch = base.split_once('/').map_or(base, |(_, b)| b);
        let body = format!(
            "Closed by `swl land`: the change of this merge request is in `{branch}` already, at \
             {tip}; merging it would change nothing, so it counts as landed."
        );
        self.writer.comment(repo, number, &body)?;
        match self.writer.close_pr(repo, number)? {
            CloseOutcome::Closed => {
                self.report
                    .outcome(Tone::Good, format!("{which} is closed, as landed"));
                // swl bump stops at a closed bump MR at its branch's head:
                // without the branch, the next bump opens a new MR.
                if info.head_ref == BUMP_BRANCH {
                    match self.fetch_base(repo, info) {
                        Ok(base) => self.delete_branch(&which, repo, info, &base)?,
                        Err(e) => self.report.warn(format!(
                            "{which}: its branch {BUMP_BRANCH} is not deleted: {e:#}"
                        )),
                    }
                }
                Ok(Step::Progress)
            }
            CloseOutcome::Refused(why) => stop(
                Waits::Owner,
                format!(
                    "{which}: its change is in {base} already, but closing it was refused \
                     ({why}); close it on the forge{}",
                    self.rerun_tail(", then")
                ),
            ),
        }
    }

    /// A consumer landed by git alone, its pushed branch in its base, whose
    /// MR (the open MR of that branch) is open still: an earlier `--direct`
    /// run pushed its head to the base but did not mark it merged. With
    /// `--direct`, [`Lander::merge_direct`] marks it; without, it waits for
    /// the owner to. `None` for any other.
    fn pushed_unmarked(&self, c: &Checkout, f: &ConsumerFacts) -> Result<Option<Step>> {
        let (Some(branch), MrFacts::None, true) = (&f.topic, &f.mr, f.remote_in_base) else {
            return Ok(None);
        };
        let Some(remote) = base_remote(&c.dir, &f.base)? else {
            return Ok(None);
        };
        let Some(remote_head) = git_ok(
            &c.dir,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/remotes/{remote}/{branch}"),
            ],
        ) else {
            return Ok(None);
        };
        let base_branch = f.base.split_once('/').map_or(f.base.as_str(), |(_, b)| b);
        let info = match self.reader.open_pr_from(&c.name, base_branch, branch) {
            Ok(Some(info)) => info,
            Ok(None) => return Ok(None),
            Err(e) => {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{}: cannot look up the open MR of {branch}: {e:#}{}",
                        c.name,
                        self.rerun_tail(";")
                    ),
                )
                .map(Some);
            }
        };
        let mr = MrRef::new(&c.name, info.number);
        let which = mr.link();
        self.report.section_mr(&mr, &[&c.name]);
        if let Some(why) = info.landing_hold(&which) {
            return stop(Waits::Anyone, why).map(Some);
        }
        if info.head_sha != remote_head {
            return stop(
                Waits::Anyone,
                format!(
                    "{which} is not the MR of {branch} at {}: the forge has {} at {}; check it on \
                     the forge",
                    short(&remote_head),
                    info.head_ref,
                    short(&info.head_sha)
                ),
            )
            .map(Some);
        }
        self.cancel_landed_runs(&which, &c.name, info.number, Some(&info.head_sha));
        if !self.opts.direct {
            return stop(
                Waits::Owner,
                format!(
                    "{which} is in {}, but open (its head was pushed there without the forge's \
                     merge, as {} --direct does); as the owner, {} --direct marks it merged",
                    f.base, self.cmd, self.cmd
                ),
            )
            .map(Some);
        }
        let rebase = self.rebase_step(&c.name, &info);
        self.merge_direct(&which, &c.name, &info, &rebase).map(Some)
    }

    /// After a push of `dir`'s HEAD: waits until the forge has updated the
    /// MR's pull ref.
    pub(crate) fn await_pull_head(
        &self,
        dir: &Path,
        remote: &str,
        which: &str,
        n: u64,
    ) -> Result<Step> {
        let head = git(dir, &["rev-parse", "HEAD"])?;
        self.await_pull_at(dir, remote, which, n, &head)
    }

    /// After a push of `head`: waits until the forge has the MR's pull ref
    /// there.
    pub(crate) fn await_pull_at(
        &self,
        dir: &Path,
        remote: &str,
        which: &str,
        n: u64,
        head: &str,
    ) -> Result<Step> {
        let pull = format!("refs/pull/{n}/head");
        let deadline = Instant::now() + self.opts.timeout;
        loop {
            let at = git(dir, &["ls-remote", remote, &pull])?;
            if at.split_whitespace().next() == Some(head) {
                return Ok(Step::Progress);
            }
            if Instant::now() + self.opts.interval > deadline {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{which}: waiting for the forge to update the MR to {}{}",
                        short(head),
                        self.rerun_tail(";")
                    ),
                );
            }
            thread::sleep(self.opts.interval);
        }
    }

    /// One pass over the state: the first step that writes or stops.
    fn step(&self, ws: &Workspace, rows: &[Row]) -> Result<Step> {
        let consumers: Vec<&Checkout> = ws.checkouts.iter().filter(|c| c.is_consumer()).collect();
        if consumers.is_empty() {
            bail!("no consumer checkout in {}", ws.root.display());
        }
        let mut manifests = Vec::new();
        for c in &consumers {
            if let Some(m) = Manifest::read(&c.dir)? {
                manifests.push((c.name.clone(), m));
            }
        }
        let shared = shared_entries(&manifests);
        for mr in &shared {
            match self.shared(rows, Some(ws), mr, false)? {
                Step::Done => {}
                other => return Ok(other),
            }
        }
        for c in &consumers {
            let entries = manifests
                .iter()
                .find(|(name, _)| *name == c.name)
                .map(|(_, m)| m.inputs.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            match self.consumer_gate(rows, Some((&ws.root, c)), &c.name, &entries)? {
                Step::Done => {}
                other => return Ok(other),
            }
        }
        for mr in &shared {
            match self.shared(rows, Some(ws), mr, true)? {
                Step::Done => {}
                other => return Ok(other),
            }
        }
        for c in &consumers {
            match self.consumer(rows, &ws.root, c)? {
                Step::Done => {}
                other => return Ok(other),
            }
        }
        Ok(Step::Done)
    }
}

impl Lander<'_> {
    /// Whether a consumer of the workspace landed through a merged MR: the
    /// forge says its MR is merged, or its pushed branch, now in the base, is
    /// the head of a merged MR; or through its MR closed as obsolete, its
    /// change in the base ([`Lander::close_obsolete`]).
    fn landed_by_merge(&self, ws: &Workspace, rows: &[Row]) -> Result<bool> {
        for c in ws.checkouts.iter().filter(|c| c.is_consumer()) {
            let Some(RowFacts::Consumer(f)) = rows
                .iter()
                .find(|r| r.name == c.name && r.follows.is_none())
                .map(|r| &r.facts)
            else {
                continue;
            };
            if let MrFacts::Read {
                read: MrRead::Merged { .. },
                ..
            } = f.mr
            {
                return Ok(true);
            }
            if let MrFacts::Read {
                read: MrRead::Closed { .. },
                ..
            } = f.mr
                && f.obsolete
            {
                return Ok(true);
            }
            let (Some(branch), true) = (&f.topic, f.remote_in_base) else {
                continue;
            };
            let Some(remote) = base_remote(&c.dir, &f.base)? else {
                continue;
            };
            let Some(head) = git_ok(
                &c.dir,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/remotes/{remote}/{branch}"),
                ],
            ) else {
                continue;
            };
            let refs = git(&c.dir, &["ls-remote", &remote, "refs/pull/*/head"])?;
            for (sha, r) in start::parse_ls_remote(&refs) {
                let n = r
                    .strip_prefix("refs/pull/")
                    .and_then(|r| r.strip_suffix("/head"))
                    .and_then(|n| n.parse().ok());
                if let (true, Some(n)) = (sha == head, n)
                    && let Ok(Some(PrInfo {
                        state: PrState::Merged { .. },
                        ..
                    })) = self.reader.pr(&c.name, n)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

/// Records, for each checkout of `ws` on a branch, the head of its base
/// remote's branch when that contains HEAD ([`refresh_record`]), after
/// status fetched the remotes. A checkout that git cannot read, or whose
/// record cannot be written, is left as it is: status's row says what is
/// wrong with it.
fn refresh_records(ws: &Workspace, config: &Config) {
    for c in &ws.checkouts {
        let repo = c
            .shared
            .as_ref()
            .map_or(c.name.as_str(), |(r, _)| r.as_str());
        if let Ok(Some(r)) = base_remote(&c.dir, config.base_for(repo)) {
            let _ = refresh_record(&c.dir, &r);
        }
    }
}

/// Step 4: removes the workspace's checkouts that hold nothing not in
/// their bases, by the rule of `swl ws prune` ([`ws_prune::judge_checkout`],
/// after a pruning fetch, so that the merges are in the bases and the
/// merged branches gone): `git worktree remove` from their sources, their
/// branches with them; then, when they are all removed, `.swl` and the
/// directory. A consumer whose MR was closed as obsolete, by its row in
/// `rows`, goes by [`ws_prune::judge_obsolete`] instead. The other
/// checkouts are kept, and said so.
pub(crate) fn remove_workspace(
    report: &Report,
    ws: &Workspace,
    rows: &[Row],
    config: &Config,
    reader: &dyn PrReader,
    dry_run: bool,
) -> Result<()> {
    report.section_workspace(&ws.root);
    let mut kept = Vec::new();
    let mut left = None;
    for c in &ws.checkouts {
        let repo = c
            .shared
            .as_ref()
            .map_or(c.name.as_str(), |(r, _)| r.as_str());
        let rc = config.repo(repo)?;
        let base = rc.base();
        if let Some(r) = base_remote(&c.dir, base)? {
            git(&c.dir, &["fetch", "--quiet", "--prune", &r])?;
        }
        let judgement = match closed_as_obsolete(rows, c) {
            Some(n) => ws_prune::judge_obsolete(c, base, n)?,
            None => ws_prune::judge_checkout(c, repo, base, reader)?,
        };
        let judged = match judgement {
            Judgement::Keep(why) => {
                report.warn(format!("keeping {}: {why}", c.dir.display()));
                kept.push(c.name.clone());
                continue;
            }
            Judgement::Remove(judged) => judged,
        };
        let removal = Removal {
            checkout: c,
            repo: repo.to_string(),
            source: rc.source.clone(),
            base: base.to_string(),
            judged,
        };
        if !dry_run && left.is_none() {
            left = leave(&ws.root)?;
        }
        if !ws_prune::remove_checkout(report, &removal, dry_run)? {
            kept.push(c.name.clone());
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
    } else {
        ws_prune::remove_directory(report, ws, dry_run)?;
    }
    if left.is_some_and(|dir| !dir.exists()) {
        report.say(
            Tone::Plain,
            format!(
                "the current directory was in {}; cd out of it",
                ws.root.display()
            ),
        );
        if let Some(parent) = ws.root.parent() {
            crate::hook::write_cd_file("swl land", parent);
        }
    }
    Ok(())
}

/// The number of the MR of the consumer checkout `c` when its row in
/// `rows` has it closed as obsolete ([`Lander::close_obsolete`]).
fn closed_as_obsolete(rows: &[Row], c: &Checkout) -> Option<u64> {
    let row = rows
        .iter()
        .find(|r| r.name == c.name && r.follows.is_none())?;
    match &row.facts {
        RowFacts::Consumer(ConsumerFacts {
            mr:
                MrFacts::Read {
                    number,
                    read: MrRead::Closed { .. },
                },
            obsolete: true,
            ..
        }) if c.is_consumer() => Some(*number),
        _ => None,
    }
}

/// Out of the workspace at `root` before a checkout of it is removed: when
/// the current directory is in it, to the directory that holds it, so that
/// what runs on (the next change of `swl land A B`, its git and direnv)
/// does not run in a removed directory. The directory left, if any.
fn leave(root: &Path) -> Result<Option<PathBuf>> {
    let (Ok(cwd), Some(parent)) = (std::env::current_dir(), root.parent()) else {
        return Ok(None);
    };
    if !cwd.starts_with(root) {
        return Ok(None);
    }
    std::env::set_current_dir(parent)
        .with_context(|| format!("changing to {}", parent.display()))?;
    Ok(Some(cwd))
}

/// Says what the next step waits for, `waits for <who>: <msg>`: the end of
/// the current section.
pub(crate) fn say_waits(report: &Report, waits: Waits, msg: &str) {
    let (who, tone) = match waits {
        Waits::Owner => ("the owner", Tone::Owner),
        Waits::Anyone => ("anyone", Tone::Warn),
        Waits::Nobody => ("nobody", Tone::Nobody),
    };
    report.end(tone, format!("waits for {who}: {msg}"));
}

/// The exit status of a run whose next step waits for `waits`.
pub(crate) fn waits_code(waits: Waits) -> u8 {
    match waits {
        Waits::Owner => EXIT_OWNER,
        Waits::Anyone => EXIT_ANYONE,
        Waits::Nobody => EXIT_NOBODY,
    }
}

/// The end of a run whose next step waits for `waits`: its exit status,
/// success for a dry run.
pub(crate) fn exit(report: &Report, waits: Waits, msg: &str, dry_run: bool) -> ExitCode {
    say_waits(report, waits, msg);
    if dry_run {
        return ExitCode::SUCCESS;
    }
    ExitCode::from(waits_code(waits))
}

/// [`exit`] as an [`Ended`].
fn ended(report: &Report, waits: Waits, msg: &str) -> Ended {
    say_waits(report, waits, msg);
    Ended::Waits(waits, msg.to_string())
}

/// [`planned`] as an [`Ended`].
fn ended_planned(report: &Report, then: &str) -> Ended {
    planned(report, then);
    Ended::Planned
}

/// The end of a dry run that reached a write.
pub(crate) fn planned(report: &Report, then: &str) -> ExitCode {
    report.end(
        Tone::Plain,
        format!("dry run, nothing was written; then: {then}"),
    );
    ExitCode::SUCCESS
}

/// The writer of a dry run, which writes nothing: it needs no fj login.
pub struct DryRunWriter;

impl ForgeWriter for DryRunWriter {
    fn set_title(&self, _: &str, _: u64, _: &str) -> Result<()> {
        bail!("a dry run writes nothing")
    }

    fn reopen_pr(&self, _: &str, _: u64) -> Result<Option<String>> {
        bail!("a dry run writes nothing")
    }

    fn set_body(&self, _: &str, _: u64, _: &str) -> Result<()> {
        bail!("a dry run writes nothing")
    }

    fn request_merge(
        &self,
        _: &str,
        _: u64,
        _: &str,
        _: MergeWhen,
        _: bool,
    ) -> Result<MergeOutcome> {
        bail!("a dry run writes nothing")
    }

    fn create_pr(&self, _: &str, _: &str, _: &str, _: &str, _: &str) -> Result<PrInfo> {
        bail!("a dry run writes nothing")
    }

    fn comment(&self, _: &str, _: u64, _: &str) -> Result<()> {
        bail!("a dry run writes nothing")
    }

    fn close_pr(&self, _: &str, _: u64) -> Result<CloseOutcome> {
        bail!("a dry run writes nothing")
    }

    fn cancel_scheduled_merge(&self, _: &str, _: u64) -> Result<CancelOutcome> {
        bail!("a dry run writes nothing")
    }

    fn mark_merged(&self, _: &str, _: u64, _: &str) -> Result<MarkOutcome> {
        bail!("a dry run writes nothing")
    }

    fn cancel_run(&self, _: &str, _: u64) -> Result<()> {
        bail!("a dry run writes nothing")
    }
}

/// Lands the change of the workspace at `root`.
pub fn run(
    root: &Path,
    config: &Config,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    opts: &Options,
) -> Result<ExitCode> {
    Ok(land(root, config, reader, writer, opts)?.code(opts.dry_run))
}

/// [`run`], saying how it ended.
pub(crate) fn land(
    root: &Path,
    config: &Config,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    opts: &Options,
) -> Result<Ended> {
    let lander = Lander::new(CMD, config, reader, writer, opts);
    let report = &lander.report;
    for pass in 0..MAX_STEPS {
        let _span = tracing::debug_span!("land", pass).entered();
        let ws = Workspace::scan(root)?;
        let rows = status::collect(&ws, config, reader, &Fetcher::new(true))?;
        if let Some(why) = status::landing_hold(&rows) {
            return Ok(ended(report, Waits::Anyone, why));
        }
        if !opts.dry_run {
            refresh_records(&ws, config);
        }
        let step = match lander.step(&ws, &rows) {
            Err(e) => match e.downcast_ref::<Repeated>() {
                Some(r) => Step::Stop(Waits::Nobody, r.0.clone()),
                None => return Err(e),
            },
            Ok(step) => step,
        };
        tracing::debug!(?step, "the pass ends");
        // A checkout on a running experiment's branch is no change to
        // publish and land: its row's step (push it, or the owner's
        // promotion) instead.
        if step == Step::Done
            && status::holds_no_change(&ws, &rows).is_some()
            && let Some((row, detail)) = rows
                .iter()
                .find_map(|r| r.experiment_detail().map(|d| (r, d)))
        {
            let v = &row.verdict;
            let msg = format!("{}: {detail}; next: {}", row.label(), v.next);
            let msg = match row.mr() {
                Some(mr) => mr.mention_in(&msg),
                None => msg,
            };
            report.leave();
            return Ok(ended(report, v.waits, &msg));
        }
        if step == Step::Done
            && let Some(why) = status::holds_no_change(&ws, &rows)
        {
            let msg = format!(
                "{why}; commit on a topic branch and swl publish the consumer, or join a \
                 published change with swl land --from <consumer>#<MR>"
            );
            report.leave();
            return Ok(ended(report, Waits::Anyone, &msg));
        }
        match step {
            Step::Progress => continue,
            Step::Planned(then) => return Ok(ended_planned(report, &then)),
            Step::Stop(waits, msg) => return Ok(ended(report, waits, &msg)),
            Step::Done if !lander.landed_by_merge(&ws, &rows)? => {
                let why = format!(
                    "no consumer of {} has a merged MR; the workspace stays",
                    workspace_link::path(&ws.root)
                );
                report.say(Tone::Plain, format!("nothing to land: {why}"));
                return Ok(Ended::NothingToLand(why));
            }
            Step::Done => {
                report.say(Tone::Good, "every MR of the change is merged");
                if opts.keep {
                    report.say(
                        Tone::Plain,
                        format!(
                            "keeping the workspace {} (--keep)",
                            workspace_link::path(&ws.root)
                        ),
                    );
                } else {
                    remove_workspace(report, &ws, &rows, config, reader, opts.dry_run)?;
                }
                return Ok(Ended::Done);
            }
        }
    }
    report.leave();
    Ok(ended(
        report,
        Waits::Nobody,
        &format!("too many steps in one run{}", lander.rerun_tail(";")),
    ))
}

/// `swl land --from <consumer>#<MR>`: lands in the workspace `swl start
/// --from` makes (or reuses). A landed MR (as `swl status --from` sees it)
/// has nothing left to do, unless `--workspace` names one to remove. With
/// `--dry-run` and no workspace yet, the plan for the shared MRs from the
/// forge.
#[allow(clippy::too_many_arguments)]
pub fn run_from(
    config: &Config,
    cwd: &Path,
    from: &str,
    workspace: Option<&Path>,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    swl: &Path,
    opts: &Options,
) -> Result<ExitCode> {
    Ok(land_from(config, cwd, from, workspace, reader, writer, swl, opts)?.code(opts.dry_run))
}

/// [`run_from`], saying how it ended.
#[allow(clippy::too_many_arguments)]
pub(crate) fn land_from(
    config: &Config,
    cwd: &Path,
    from: &str,
    workspace: Option<&Path>,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    swl: &Path,
    opts: &Options,
) -> Result<Ended> {
    let (consumer, n) = start::parse_from(from)?;
    let from_mr = MrRef::new(&consumer, n);
    let held = |why: &str| {
        let report = Report::new(CMD);
        report.section_mr(&from_mr, &[]);
        Ok(ended(&report, Waits::Anyone, why))
    };
    if let Some(why) = reader
        .pr(&consumer, n)?
        .and_then(|info| info.landing_hold(&from_mr.link()))
    {
        return held(&why);
    }
    let fetcher = Fetcher::new(true);
    let rows = status::collect_from(config, from, reader, &fetcher)?;
    if let Some(why) = status::landing_hold(&rows) {
        return held(why);
    }
    // Common's MR of a running experiment, the consumer MR's entry or
    // common's own: refused before a workspace is made for it.
    for row in &rows {
        let mr = row.mr().unwrap_or_else(|| from_mr.clone());
        if let Some(Step::Stop(waits, msg)) = refuse_experiment(&mr.link(), row, None) {
            let report = Report::new(CMD);
            report.section_mr(&mr, &[]);
            return Ok(ended(&report, waits, &msg));
        }
    }
    for row in &rows {
        let (Some((_, MrRead::Open { info, .. })), Some(mr)) = (row.mr_read(), row.mr()) else {
            continue;
        };
        if let Some(why) = next_forks_hold(config, None, &mr.repo, mr.number, &info.head_sha)? {
            let report = Report::new(CMD);
            report.section_mr(&mr, &[]);
            return Ok(ended(&report, Waits::Anyone, &why));
        }
    }
    let row = rows
        .iter()
        .find(|r| r.name == consumer && r.follows.is_none());
    // An MR in its base but open was pushed there without the forge's merge
    // (by an earlier `--direct` run that did not mark it merged): not landed;
    // the workspace's run marks it with `--direct`, or says to.
    let mr_open = row.is_some_and(|r| {
        matches!(
            &r.facts,
            RowFacts::Consumer(ConsumerFacts {
                mr: MrFacts::Read {
                    read: MrRead::Open { .. },
                    ..
                },
                ..
            })
        )
    });
    let landed = row.is_some_and(|r| r.verdict.stage == Stage::Landed) && !mr_open;
    let promoting =
        row.is_some_and(|r| matches!(&r.facts, RowFacts::Consumer(f) if f.promotion.is_some()));
    let resolved = || {
        workspace
            .map(|w| crate::workspace_location::resolve(config, cwd, Some(w)))
            .transpose()
    };
    if promoting && !landed {
        return match resolved()?.as_deref().filter(|w| w.exists()) {
            Some(ws) => land(ws, config, reader, writer, opts),
            None => promote_from(config, from, rows, reader, writer, opts),
        };
    }
    if landed {
        let workspace = resolved()?;
        return match workspace.as_deref().filter(|w| w.exists()) {
            Some(ws) => land(ws, config, reader, writer, opts),
            None => {
                let lander = Lander::new(CMD, config, reader, writer, opts);
                lander.cancel_merged_rows(&rows);
                lander.report.say(
                    Tone::Good,
                    format!("{} has landed: nothing left to do", from_mr.mention()),
                );
                Ok(Ended::Done)
            }
        };
    }
    // A row that could not be read, its head in its base: joining it would
    // find no branch to join, or land a change that may have landed.
    if let Some(Stage::Unknown(why)) = row.map(|r| &r.verdict.stage)
        && head_in_base(config, &from_mr)?
    {
        let lander = Lander::new(CMD, config, reader, writer, opts);
        lander.report.section_mr(&from_mr, &[]);
        let msg = format!(
            "{}: its head is in {}, but its status is unknown ({why}){}",
            from_mr.link(),
            config.base_for(&consumer),
            lander.rerun_tail(";")
        );
        return Ok(ended(&lander.report, Waits::Nobody, &msg));
    }
    if opts.dry_run {
        let mr = start::read_consumer_mr(config, &consumer, n, &fetcher, reader)?;
        let dir = land_from_workspace(config, cwd, &from_mr, &mr.branch, workspace, reader)?;
        if dir.exists() {
            return land(&dir, config, reader, writer, opts);
        }
        let lander = Lander::new(CMD, config, reader, writer, opts);
        let report = &lander.report;
        report.say(
            Tone::Plain,
            format!(
                "would run swl start --from {} (the workspace {})",
                from_mr.mention(),
                dir.display()
            ),
        );
        let entries: Vec<Entry> = mr.manifest.inputs.values().cloned().collect();
        let shared = shared_entries(&[(consumer.clone(), mr.manifest)]);
        let steps = shared
            .iter()
            .map(|mr| lander.shared(&rows, None, mr, false))
            .chain(std::iter::once_with(|| {
                lander.consumer_gate(&rows, None, &consumer, &entries)
            }))
            .chain(shared.iter().map(|mr| lander.shared(&rows, None, mr, true)));
        for step in steps {
            match step? {
                Step::Done => {}
                Step::Progress => unreachable!("a dry run writes nothing"),
                Step::Planned(then) => return Ok(ended_planned(report, &then)),
                Step::Stop(waits, msg) => return Ok(ended(report, waits, &msg)),
            }
        }
        report.say(
            Tone::Plain,
            format!(
                "then, in the workspace, finalize, push and merge {}",
                from_mr.mention()
            ),
        );
        return Ok(Ended::Done);
    }
    let mr = start::read_consumer_mr(config, &consumer, n, &fetcher, reader)?;
    let dir = land_from_workspace(config, cwd, &from_mr, &mr.branch, workspace, reader)?;
    let root = start::run_from(config, cwd, from, Some(&dir), &fetcher, reader, swl)?.root;
    land(&root, config, reader, writer, opts)
}

/// Whether the head of `land --from`'s MR `mr` (`refs/pull/N/head` on the
/// forge) is in its base, as its source has the base fetched.
fn head_in_base(config: &Config, mr: &MrRef) -> Result<bool> {
    let (source, remote) = start::source_remote(config, &mr.repo)?;
    let pull = format!("refs/pull/{}/head", mr.number);
    let refs = git(&source, &["ls-remote", &remote, &pull])
        .with_context(|| format!("reading {} from {remote}", mr.mention()))?;
    let Some((head, _)) = start::parse_ls_remote(&refs)
        .into_iter()
        .find(|(_, r)| *r == pull)
    else {
        return Ok(false);
    };
    let base = config.base_for(&mr.repo);
    Ok(git_ok(&source, &["merge-base", "--is-ancestor", &head, base]).is_some())
}

/// The workspace in which `land --from` lands `mr`, whose branch is
/// `branch`: [`crate::workspace_location::for_land_from`]'s. But for an MR
/// of common without `--workspace`, a workspace found by its branch that
/// holds consumers other than common, which a consumer checkout of common
/// would not fit: refused, nothing changed, when one of them names the MR
/// in its `swl.toml`, since the MR lands with that consumer's change (a
/// [`LastingRefusal`]); else the MR gets a workspace of its own beside it,
/// `<branch>-<repo>`.
fn land_from_workspace(
    config: &Config,
    cwd: &Path,
    mr: &MrRef,
    branch: &str,
    workspace: Option<&Path>,
    reader: &dyn PrReader,
) -> Result<PathBuf> {
    let dir = crate::workspace_location::for_land_from(config, cwd, branch, workspace)?;
    if workspace.is_some() || mr.repo != COMMON_REPO || !dir.is_dir() {
        return Ok(dir);
    }
    let ws = Workspace::scan(&dir)?;
    let consumers: Vec<&Checkout> = ws.checkouts.iter().filter(|c| c.is_consumer()).collect();
    if consumers.is_empty() || consumers.iter().any(|c| c.name == mr.repo) {
        return Ok(dir);
    }
    let name = workspace_link::name(&dir);
    for c in consumers {
        let names_it = Manifest::read(&c.dir)?.is_some_and(|m| {
            m.inputs
                .values()
                .any(|e| e.repo == mr.repo && e.mr == mr.number)
        });
        if !names_it {
            continue;
        }
        let instead = match consumer_mr_of(config, c, reader) {
            Some(consumer) => format!(
                "{} lands with {}, whose swl.toml names it, in the workspace {name}: land {} \
                 instead",
                mr.mention(),
                consumer.mention(),
                consumer.link()
            ),
            None => format!(
                "{} lands with the change of the workspace {name}, whose {} names it in its \
                 swl.toml: land that workspace instead (swl land {})",
                mr.mention(),
                c.name,
                workspace_link::name_of(&dir)
            ),
        };
        return Err(LastingRefusal(format!("{instead}; nothing was changed")).into());
    }
    let own = config.workspaces()?.join(format!("{branch}-{}", mr.repo));
    crate::style::say(
        CMD,
        Tone::Plain,
        format!(
            "the workspace {name} of branch {branch} holds other consumers: {} lands in {}",
            mr.link(),
            own.display()
        ),
    );
    Ok(own)
}

/// The MR of the consumer checkout `c`, from its branch; `None` when it is
/// detached or the forge does not say.
fn consumer_mr_of(config: &Config, c: &Checkout, reader: &dyn PrReader) -> Option<MrRef> {
    let branch = git_ok(&c.dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let base = crate::bump::base_branch(config.base_for(&c.name));
    let info = reader.pr_of_branch(&c.name, base, &branch).ok()??;
    Some(MrRef::new(&c.name, info.number))
}

/// `land --from` common's merged MR without a workspace: its promotion,
/// which needs none, until it has landed. `rows` are the first pass's.
fn promote_from(
    config: &Config,
    from: &str,
    mut rows: Vec<Row>,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    opts: &Options,
) -> Result<Ended> {
    let lander = Lander::new(CMD, config, reader, writer, opts);
    let report = &lander.report;
    lander.cancel_merged_rows(&rows);
    let (consumer, n) = start::parse_from(from)?;
    let from_mr = MrRef::new(&consumer, n);
    report.section_mr(&from_mr, &[]);
    for pass in 0..MAX_STEPS {
        let _span = tracing::debug_span!("land", pass).entered();
        if pass > 0 {
            rows = status::collect_from(config, from, reader, &Fetcher::new(true))?;
        }
        let Some(row) = rows
            .iter()
            .find(|r| r.name == consumer && r.follows.is_none())
        else {
            bail!("{}: no status", from_mr.mention());
        };
        let step = match &row.facts {
            _ if row.verdict.stage == Stage::Landed => Step::Done,
            RowFacts::Consumer(ConsumerFacts {
                promotion: Some(p), ..
            }) => match lander.promote_consumer(&from_mr.link(), p) {
                Err(e) => match e.downcast_ref::<Repeated>() {
                    Some(r) => Step::Stop(Waits::Nobody, r.0.clone()),
                    None => return Err(e),
                },
                Ok(step) => step,
            },
            _ => stop_at(row)?,
        };
        match step {
            Step::Progress => continue,
            Step::Planned(then) => return Ok(ended_planned(report, &then)),
            Step::Stop(waits, msg) => return Ok(ended(report, waits, &msg)),
            Step::Done => {
                report.end(
                    Tone::Good,
                    format!("{} has landed: nothing left to do", from_mr.link()),
                );
                return Ok(Ended::Done);
            }
        }
    }
    report.leave();
    Ok(ended(
        report,
        Waits::Nobody,
        &format!("too many steps in one run{}", lander.rerun_tail(";")),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The forge of a merge: an open MR whose head's CI is `ci`, with an
    /// unfinished Actions run at the head when `run_pending`, and every
    /// merge request answered `outcome`. The forge shows `shown`, if set,
    /// as the MR, and answers marking it merged `mark`.
    struct MergeForge {
        ci: CiState,
        run_pending: bool,
        outcome: crate::forge::MergeOutcome,
        shown: Option<PrInfo>,
        mark: Option<MarkOutcome>,
    }

    impl PrReader for MergeForge {
        fn pr(&self, _: &str, number: u64) -> Result<Option<PrInfo>> {
            Ok(Some(self.shown.clone().unwrap_or_else(|| open_mr(number))))
        }

        fn commit_status(&self, _: &str, _: &str) -> Result<Option<CiState>> {
            Ok(Some(self.ci.clone()))
        }

        fn head_runs(&self, _: &str, head: &str) -> Result<Vec<crate::forge::ActionRun>> {
            Ok(self
                .run_pending
                .then(|| crate::forge::ActionRun {
                    id: 1,
                    workflow: "pr.yaml".into(),
                    event: "pull_request".into(),
                    status: "running".into(),
                    prettyref: Some("#7".into()),
                    commit_sha: head.into(),
                    number: 0,
                    html_url: String::new(),
                    created: None,
                })
                .into_iter()
                .collect())
        }
    }

    impl ForgeWriter for MergeForge {
        fn set_title(&self, _: &str, _: u64, _: &str) -> Result<()> {
            bail!("not in this test")
        }

        fn set_body(&self, _: &str, _: u64, _: &str) -> Result<()> {
            bail!("not in this test")
        }

        fn request_merge(
            &self,
            _: &str,
            _: u64,
            _: &str,
            _: crate::forge::MergeWhen,
            _: bool,
        ) -> Result<crate::forge::MergeOutcome> {
            Ok(self.outcome.clone())
        }

        fn create_pr(&self, _: &str, _: &str, _: &str, _: &str, _: &str) -> Result<PrInfo> {
            bail!("not in this test")
        }

        fn comment(&self, _: &str, _: u64, _: &str) -> Result<()> {
            bail!("not in this test")
        }

        fn close_pr(&self, _: &str, _: u64) -> Result<CloseOutcome> {
            bail!("not in this test")
        }

        fn reopen_pr(&self, _: &str, _: u64) -> Result<Option<String>> {
            bail!("not in this test")
        }

        fn cancel_scheduled_merge(&self, _: &str, _: u64) -> Result<CancelOutcome> {
            bail!("not in this test")
        }

        fn mark_merged(&self, _: &str, _: u64, _: &str) -> Result<MarkOutcome> {
            self.mark.clone().context("not in this test")
        }

        fn cancel_run(&self, _: &str, _: u64) -> Result<()> {
            bail!("not in this test")
        }
    }

    fn open_mr(number: u64) -> PrInfo {
        PrInfo {
            agit: None,
            number,
            state: PrState::Open,
            head_sha: "1".repeat(40),
            head_ref: "swl-bump-common".into(),
            title: "swl: bump common".into(),
            draft: false,
            base_ref: Some("master".into()),
            head_repo: None,
            merge_base: None,
        }
    }

    #[test]
    fn a_merge_records_where_it_stopped_as_a_typed_stage() {
        use crate::forge::MergeOutcome as O;
        // No source to fetch the base from: the merge does not check it.
        let config = Config::parse("[repos.c]\nsource = \"/nonexistent/c\"\n").unwrap();
        let opts = Options {
            dry_run: false,
            keep: false,
            direct: false,
            force: false,
            follow: true,
            timeout: Duration::ZERO,
            interval: Duration::ZERO,
        };
        let merge_with = |ci: CiState, run_pending: bool, outcome: O| {
            let forge = MergeForge {
                ci,
                run_pending,
                outcome,
                shown: None,
                mark: None,
            };
            let lander = Lander::new(CMD, &config, &forge, &forge, &opts);
            let step = lander.merge("c#7", "c", &open_mr(7), "").unwrap();
            let waits = match step {
                Step::Stop(waits, _) => waits,
                other => panic!("not a stop: {other:?}"),
            };
            (lander.merge_stage("c", 7), waits)
        };
        let merge = |ci: CiState, outcome: O| merge_with(ci, true, outcome);
        let green = || CiState::Green;
        assert_eq!(
            merge(CiState::Failing("build".into()), O::Merged),
            (Some(MergeStage::CiFailing), Waits::Anyone)
        );
        // Scheduled on pending checks, or the forge's answer to a merge now.
        assert_eq!(
            merge(CiState::Pending, O::Scheduled),
            (Some(MergeStage::Scheduled), Waits::Nobody)
        );
        assert_eq!(
            merge(green(), O::Scheduled),
            (Some(MergeStage::Scheduled), Waits::Nobody)
        );
        assert_eq!(
            merge(green(), O::ChecksPending("ci".into())),
            (Some(MergeStage::CiPending), Waits::Nobody)
        );
        // A required check refused, none pending: no run will report it.
        assert_eq!(
            merge_with(green(), false, O::ChecksPending("ci".into())),
            (None, Waits::Owner)
        );
        // Waiting for an approval or a rebase: open, no further.
        assert_eq!(
            merge(green(), O::NeedsApproval("1 approval".into())),
            (None, Waits::Owner)
        );
        assert_eq!(
            merge(CiState::Pending, O::NotFastForward("behind".into())),
            (None, Waits::Anyone)
        );
        // Merged already, says the forge, but the MR reads back open.
        assert_eq!(merge(green(), O::AlreadyMerged), (None, Waits::Nobody));
    }

    #[test]
    fn an_agit_mr_the_forge_merged_already_is_merged_when_its_marking_is_refused() {
        let config = Config::parse("[repos.c]\nsource = \"/nonexistent/c\"\n").unwrap();
        let opts = Options {
            dry_run: false,
            keep: false,
            direct: true,
            force: false,
            follow: true,
            timeout: Duration::ZERO,
            interval: Duration::ZERO,
        };
        let agit = |state: PrState| PrInfo {
            agit: Some(crate::forge::AgitHead {
                pusher: "bot".into(),
                topic: "sl-1-x".into(),
            }),
            state,
            head_ref: "refs/pull/7/head".into(),
            head_repo: Some("owner/c".into()),
            ..open_mr(7)
        };
        let forge = MergeForge {
            ci: CiState::Green,
            run_pending: false,
            outcome: crate::forge::MergeOutcome::Merged,
            shown: Some(agit(PrState::Merged {
                merge_commit: "2".repeat(40),
            })),
            mark: Some(MarkOutcome::Refused("HTTP 405".into())),
        };
        let base = FetchedBase {
            src: PathBuf::from("/nonexistent/c"),
            remote: "origin".into(),
            branch: "master".into(),
            tip: "1".repeat(40),
        };
        let lander = Lander::new(CMD, &config, &forge, &forge, &opts);
        let step = lander
            .mark_merged("c#7", "c", &agit(PrState::Open), &base)
            .unwrap();
        assert!(matches!(step, Step::Progress), "{step:?}");
    }

    #[test]
    fn a_marking_answered_already_merged_that_reads_back_open_waits_for_nobody() {
        let config = Config::parse("[repos.c]\nsource = \"/nonexistent/c\"\n").unwrap();
        let opts = Options {
            dry_run: false,
            keep: false,
            direct: true,
            force: false,
            follow: true,
            timeout: Duration::ZERO,
            interval: Duration::ZERO,
        };
        let forge = MergeForge {
            ci: CiState::Green,
            run_pending: false,
            outcome: crate::forge::MergeOutcome::Merged,
            shown: None,
            mark: Some(MarkOutcome::AlreadyMerged),
        };
        let base = FetchedBase {
            src: PathBuf::from("/nonexistent/c"),
            remote: "origin".into(),
            branch: "master".into(),
            tip: "1".repeat(40),
        };
        let lander = Lander::new(CMD, &config, &forge, &forge, &opts);
        let step = lander.mark_merged("c#7", "c", &open_mr(7), &base).unwrap();
        match step {
            Step::Stop(Waits::Nobody, text) => assert_eq!(
                text,
                "the forge says c#7 is already merged, but reading it back does not show it"
            ),
            other => panic!("not a stop for nobody: {other:?}"),
        }
    }

    fn manifest(text: &str) -> Manifest {
        Manifest::parse(text).unwrap()
    }

    #[test]
    fn push_rejections() {
        assert_eq!(
            push_rejection(" ! [rejected]        abc -> current (non-fast-forward)"),
            Some(Rejection::Moved)
        );
        assert_eq!(
            push_rejection(" ! [rejected]        abc -> current (fetch first)"),
            Some(Rejection::Moved)
        );
        assert_eq!(
            push_rejection(
                "git push failed: remote: current is protected\n ! [remote rejected] abc -> current (pre-receive hook declined)"
            ),
            Some(Rejection::Refused(
                "remote: current is protected; ! [remote rejected] abc -> current (pre-receive hook declined)".into()
            ))
        );
        assert_eq!(
            push_rejection("fatal: unable to access 'https://x/': Could not resolve host"),
            None
        );
    }

    #[test]
    fn refused_marking_names_the_setting_only_for_a_merge_style() {
        let msg = |why: &str| refused_marking("c#1", "c", "master", why, "swl land --direct");
        assert_eq!(
            msg(
                "HTTP 405: manually-merged is not allowed an allowed merge style for this repository"
            ),
            "c#1 is in master, but the forge refused to mark it merged (HTTP 405: manually-merged \
             is not allowed an allowed merge style for this repository): enable \"Allow manual \
             merge\" in the settings of c, then rerun swl land --direct, which marks it"
        );
        assert!(msg("HTTP 405: Invalid merge style").contains("Allow manual merge"));
        assert_eq!(
            msg("HTTP 405: User not allowed to merge PR"),
            "c#1 is in master, but the forge refused to mark it merged (HTTP 405: User not \
             allowed to merge PR); once it allows that, rerun swl land --direct, which marks it"
        );
        assert!(!msg("HTTP 404: not found").contains("Allow manual merge"));
    }

    #[test]
    fn under_follow_a_refused_marking_says_nothing_to_rerun() {
        // An empty `rerun` is a follow run's ([`Lander::rerun_hint`]): its
        // loop reruns the command on its own, so the message leaves the
        // hint out.
        let msg = |why: &str| refused_marking("c#1", "c", "master", why, "");
        assert_eq!(
            msg(
                "HTTP 405: manually-merged is not allowed an allowed merge style for this repository"
            ),
            "c#1 is in master, but the forge refused to mark it merged (HTTP 405: manually-merged \
             is not allowed an allowed merge style for this repository): enable \"Allow manual \
             merge\" in the settings of c, then it is marked"
        );
        assert_eq!(
            msg("HTTP 405: User not allowed to merge PR"),
            "c#1 is in master, but the forge refused to mark it merged (HTTP 405: User not \
             allowed to merge PR); once it allows that, it is marked"
        );
    }

    #[test]
    fn branch_users_are_open_mrs_with_it_as_head_or_base() {
        let pr = |head_ref: &str, head_repo: Option<&str>, base_ref: &str| PrInfo {
            agit: None,
            number: 3,
            state: PrState::Open,
            head_sha: "abc".into(),
            head_ref: head_ref.into(),
            title: "t".into(),
            draft: false,
            base_ref: Some(base_ref.into()),
            head_repo: head_repo.map(str::to_string),
            merge_base: None,
        };
        assert!(uses_branch(&pr("x", Some("binarin/c"), "master"), "c", "x"));
        assert!(uses_branch(&pr("x", None, "master"), "c", "x"));
        assert!(uses_branch(&pr("y", Some("binarin/c"), "x"), "c", "x"));
        assert!(uses_branch(&pr("y", Some("other/c"), "x"), "c", "x"));
        assert!(!uses_branch(&pr("x", Some("other/c"), "master"), "c", "x"));
        assert!(!uses_branch(
            &pr("y", Some("binarin/c"), "master"),
            "c",
            "x"
        ));
    }

    #[test]
    fn shared_entries_nested_first_and_once() {
        let a = manifest(
            "[inputs.common]\nrepo = \"swan-lake-common\"\nmr = 24\n\
             [inputs.\"common/zwanenzang\"]\nrepo = \"zwanenzang\"\nmr = 7\n\
             [inputs.common-next]\nrepo = \"swan-lake-common\"\nmr = 30\n",
        );
        let b = manifest("[inputs.common]\nrepo = \"swan-lake-common\"\nmr = 24\n");
        let got: Vec<String> = shared_entries(&[("a".into(), a), ("b".into(), b)])
            .into_iter()
            .map(|(c, p, e)| format!("{c}: {p} {}#{}", e.repo, e.mr))
            .collect();
        assert_eq!(
            got,
            [
                "a: common/zwanenzang zwanenzang#7",
                "a: common swan-lake-common#24",
                "a: common-next swan-lake-common#30",
            ]
        );
    }

    #[test]
    fn a_running_experiment_is_refused_for_the_owner() {
        let row = |stage: Stage, under: &[(&str, &str)]| Row {
            name: "swan-lake-common@lib".into(),
            follows: Some("swan-lake-common#1".into()),
            under: under
                .iter()
                .map(|(c, p)| (c.to_string(), p.to_string()))
                .collect(),
            verdict: status::Verdict {
                stage,
                next: "-".into(),
                waits: Waits::Owner,
                landable: false,
                base_lock_moved: false,
            },
            details: Vec::new(),
            facts: RowFacts::Entry {
                repo: COMMON_REPO.into(),
                read: MrRead::Closed { info: open_mr(1) },
            },
        };
        let experiment = || {
            Stage::Experiment(vec![crate::experiment::ExperimentInput {
                consumer: "swan-lake".into(),
                input: "common-next".into(),
                rev: None,
                starting: false,
            }])
        };
        assert_eq!(
            refuse_experiment("swan-lake-common#1", &row(experiment(), &[]), None),
            Some(Step::Stop(
                Waits::Owner,
                "swan-lake-common#1 is the running experiment common-next of swan-lake: swl land \
                 does not merge or promote it; swl experiment promote lands it"
                    .into()
            ))
        );
        // Named by an entry: remove it.
        assert_eq!(
            refuse_experiment(
                "swan-lake-common#1",
                &row(experiment(), &[("swan-lake", "lib")]),
                None
            ),
            Some(Step::Stop(
                Waits::Owner,
                "swan-lake-common#1 is the running experiment common-next of swan-lake: swl land \
                 does not merge or promote it; swl experiment promote lands it; remove its \
                 swl.toml entry (swan-lake lib): swl publish writes none for it"
                    .into()
            ))
        );
        let plain = row(Stage::Ci(CiState::Green), &[("swan-lake", "lib")]);
        assert_eq!(refuse_experiment("swan-lake-common#1", &plain, None), None);
    }
}
