//! The lander's merge train: the entries that [`boards`] takes land
//! together in every repo at once, one CI round per repo, without
//! rebasing an MR. One train runs at a time, across every repo.
//!
//! A train ([`Train`]) has a leg ([`Leg`]) per repo: common, each consumer
//! (a repo whose base locks common), and any other repo with an MR aboard.
//! A leg is the branch `swl-train/<repo>` ([`branch`]): the repo's base
//! branch (master), then a `--no-ff` merge of each MR head aboard in queue
//! order, `Merge <repo>#<n>: <title>`, then for a consumer the closing
//! commit `swl: train <n>: relock …`, which relocks `common` and an idle
//! `common-next…` (one declared at common's promotion branch) to common's
//! head in the train ([`bump::train_moves`], as `swl check` relocks), each
//! running experiment's input to its experiment leg's head (below,
//! [`bump::train_next_moves`]), and deletes the `swl.toml` the merges
//! brought in (in any leg). An add/add conflict on `swl.toml` is no
//! conflict: the merge drops it. swl
//! force-pushes each leg and keeps one draft MR of it per repo, `WIP: swl:
//! train <repo>`, opened when missing, its body listing the leg; that MR's
//! CI is the leg's. A leg whose head has its base's tree (no MR aboard,
//! nothing to relock) has nothing to test: no branch, no MR, no CI, and
//! counts as green. A leg whose head has the tree of its lone MR's head
//! (one current with its base, nothing to relock) was tested by that MR's
//! own CI: no branch, no MR, its CI is the MR's ([`Leg::rider_ci`]).
//! When a consumer's closing commit relocks common to a head that the
//! declared source (common's GitHub mirror) does not have yet, the
//! consumers' legs wait for it.
//!
//! Zwanenzang is common's provider: its leg comes first, its MRs aboard
//! merged onto its master, and common's closing commit relocks common's
//! input of it to that leg's head whenever common's lock is not there
//! (so a zwanenzang MR merged by hand reaches the consumers with the next
//! train). Its leg is in the train only then, or with MRs aboard. Its head
//! is pushed as its [`branch`] before common's closing commit is made,
//! which waits for zwanenzang's declared source (its GitHub mirror) to
//! have it there; the consumers' legs wait for common's. A zwanenzang MR
//! boards alone, or named by the `swl.toml` of common's MR; a consumer's
//! nested entry (`common/zwanenzang`) leaves its change out.
//!
//! Beside the repos' legs, each running experiment whose branch lacks
//! common's head in the train has an [`ExperimentLeg`]: its branch with that
//! head merged in as `swl bump` merges it, which the consumers relock to.
//! It gates nothing: no CI of its own, and an experiment that does not
//! merge so is left out (its inputs stay), the owner notified once, while
//! the train goes on. Its branch moving rebuilds the train, as a master
//! moving does.
//!
//! A change boards whole or not at all ([`changes`]): an entry with the
//! common MRs its `swl.toml` names (as its MR's head has it now,
//! [`named_now`]), and the entries that share an MR with it or land with
//! it. One MR of it left out (a draft without a `WIP:` title, its own CI
//! failing, closed, into another branch, waiting for a publish, conflicting
//! with master or an MR ahead of it in its repo, its head declaring a
//! `swan-lake-next…` fork branch: [`land::next_forks_hold`]) leaves the
//! whole change out, parked for anyone, in one notification; the train
//! goes on without it. An MR whose own CI is still pending boards. A draft
//! with a `WIP:` title (as `swl publish` opens common's MRs) boards, and is
//! marked ready as it boards: its title without the prefix, also in its
//! merge commit; it stays ready whatever becomes of the train.
//!
//! While the legs' CI runs, each look reads every repo's master and the
//! MRs: when common's master moved, an MR's head moved or it closed, or an
//! entry left the queue, the train is built again (with whatever was
//! queued meanwhile), and a leg that comes out as it was (its base, MRs
//! and relock unchanged) keeps its head and its CI; so a consumer's master
//! that moved rebuilds that leg alone, common's every consumer's too (their
//! relock moved). A leg's head that a rebuild or a roll forward (below)
//! replaces has its train MR's unfinished CI runs cancelled, of the
//! workflows the config lists for its repo, as a landed MR's are; a failure
//! is a warning. Red, in any leg: a train of one change parks it for
//! anyone; of several, parks them all for the owner, in one notification
//! naming the red repos.
//!
//! Green in every leg: zwanenzang's master is pushed to its leg's head,
//! fast-forward, before anything of common, so that common never locks a
//! rev only its leg has; then common's master and its promotion branch
//! (`swan-lake-current`) are pushed to common's head, and each levelled
//! experiment's branch to its leg's head, in one atomic push, then each
//! other leg's master, fast-forward only. A master that moved
//! before common's push rebuilds the train, nothing pushed. A leg whose
//! push meets a master moved after common's is rolled forward: rebuilt on
//! that master, its CI run again, then pushed; the legs pushed stay
//! landed. Each MR of a landed leg is then marked merged at its head
//! ([`Lander::mark_merged`]: its unfinished CI runs cancelled, its branch
//! deleted), and an entry whose MRs are all merged leaves the queue, its
//! workspace removed when clean, unless `--keep`. The leg's train MR is
//! marked merged at the leg's head too, its branch kept, or closed when
//! the forge refuses that ([`mark_train_mr`]); the next train opens a new
//! one. No bump follows.
//!
//! A look that fails (a fetch, the forge, nix) is tried again at the next
//! one; after [`ERRORS_TO_FAIL`] in a row the train's entries fail, but for
//! a landing train, which goes on until every leg has landed.
//!
//! [`Trains`] takes up the queue's entries and train before each look,
//! looks, and writes back what the looks did, as the engine does for its
//! entries. Only one of them runs at a time ([`super::engine`]): the
//! entries that land on their own wait while a train runs, and no train
//! forms while one of those runs.
//!
//! An entry queued with `--direct` or `--force` does not wait: a train that
//! has not begun landing is cancelled for it ([`give_way`]), its entries
//! queued again, and the next train forms on the master that entry leaves.
//! A landing train goes on; that entry waits for it.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    ancestry::{self, History},
    bump::{self, COMMON_REPO, PromotionTarget, Scratch, ZWANENZANG_REPO},
    config::Config,
    experiment::{ExperimentInput, RunningExperiments},
    follow::{
        ERRORS_TO_FAIL,
        display::{LineSink, TableRow, duration_text},
    },
    forge::{
        CiState, CloseOutcome, ForgeWriter, MarkOutcome, PrInfo, PrReader, PrState, has_wip_title,
        ready_title,
    },
    git::{git, git_ok, short},
    land::{self, FetchedBase, Lander, Rejection, Step, push_rejection},
    manifest::{MANIFEST_FILE, Manifest},
    mr_ref::MrRef,
    nix::Nix,
    report::Report,
    run_lock::RunLock,
    start,
    status::{self, Waits},
    style::{self, Tone},
    tempdir::TempDir,
    workspace::Workspace,
    workspace_location,
    ws_add::Fetcher,
};

use super::{
    engine::Event,
    queue::{Entry, EntryState, EntryTarget, LandedTrain, Queue, Stopper},
};

/// The branch of the train's leg in `repo`.
pub(crate) fn branch(repo: &str) -> String {
    format!("swl-train/{repo}")
}

/// The branch of the train's leg of the running experiment whose branch of
/// common is `experiment`: what a consumer's closing commit relocks that
/// experiment's input to, which `swl check` reads.
pub(crate) fn experiment_branch(experiment: &str) -> String {
    format!("swl-train-next/{experiment}")
}

/// The train MR's title: a draft.
fn mr_title(repo: &str) -> String {
    format!("WIP: swl: train {repo}")
}

/// What the lines of the train itself are tagged with.
const TAG: &str = "train";

/// Whether the entry `e` of the queue `q` boards the train: one queued
/// without `--direct` or `--force`, not the bump, whose `swl.toml` entries
/// name MRs of common only (or, common's own, of zwanenzang), and that
/// lands with no entry that lands on its own.
pub(crate) fn boards(q: &Queue, e: &Entry) -> bool {
    boards_alone(e)
        && e.lands_with
            .as_ref()
            .and_then(|with| q.entries.iter().find(|c| c.name == *with))
            .is_none_or(boards_alone)
}

/// [`boards`] for `e` alone.
fn boards_alone(e: &Entry) -> bool {
    if e.direct || e.force || e.consumers.is_empty() {
        return false;
    }
    let common_own = e.consumers.contains(COMMON_REPO);
    let named = |m: &String| is_common_mr(m) || (common_own && is_mr_of(m, ZWANENZANG_REPO));
    if !e.manifest.iter().all(named) {
        return false;
    }
    match &e.target {
        EntryTarget::Mr { from, .. } => {
            start::parse_from(from).is_ok_and(|(repo, _)| e.consumers.contains(&repo))
        }
        EntryTarget::Workspace { .. } => true,
        EntryTarget::Bump { .. } => false,
    }
}

/// The MR `number` of `repo` as the queue names it, `repo#N`.
fn mr_name(repo: &str, number: u64) -> String {
    format!("{repo}#{number}")
}

/// Whether `mr`, `repo#N`, is an MR of common.
fn is_common_mr(mr: &str) -> bool {
    is_mr_of(mr, COMMON_REPO)
}

/// Whether `mr`, `repo#N`, is an MR of `repo`.
fn is_mr_of(mr: &str, repo: &str) -> bool {
    mr.rsplit_once('#').is_some_and(|(r, _)| r == repo)
}

/// The train that runs, as the queue keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Train {
    /// Its number: the lander's count of the trains it formed.
    pub(crate) number: u64,
    /// The changes aboard, in the order they boarded: the names of the
    /// entries of each, which board and land together.
    pub(crate) changes: Vec<Vec<String>>,
    /// Its legs: common's first, then the other repos by name.
    pub(crate) legs: Vec<Leg>,
    /// Common's head in the train: what the consumers' closing commits
    /// relock to, and common's master and promotion branch land at.
    pub(crate) common_head: String,
    /// How often it was built: once, and again each time it was rebuilt.
    pub(crate) builds: u32,
    /// Common's master was pushed: its legs land, its MRs are marked merged.
    #[serde(default)]
    pub(crate) landing: bool,
    /// What it waits for.
    pub(crate) message: String,
    /// When it was first built, in seconds since the epoch; a rebuild keeps
    /// it.
    pub(crate) began_at: u64,
    /// When the last of its masters was pushed so far, in seconds since the
    /// epoch: common's as it begins landing, then each other leg's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pushed_at: Option<u64>,
    /// A leg per running experiment that lacks common's head: its branch
    /// with that head merged in, which lands with common's master.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) experiments: Vec<ExperimentLeg>,
    /// The running experiments that do not come level by a merge, which the
    /// train leaves as they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) left_out: Vec<LeftOutExperiment>,
}

/// A running experiment's part of a train: its branch of common brought
/// level with common's head in the train, as `swl bump` levels it, or
/// fast-forwarded to it. Pushed as [`experiment_branch`] for the consumers'
/// closing commits to relock its inputs to; its branch is pushed to its
/// head in the atomic push of common's master.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExperimentLeg {
    /// The experiment's branch of common.
    pub(crate) branch: String,
    /// The branch's tip it is built on.
    pub(crate) base: String,
    /// Common's head in the train that it is level with.
    pub(crate) level_with: String,
    /// Its head: a merge of `level_with` into `base`, or `level_with`
    /// itself when that has `base`.
    pub(crate) head: String,
    /// The consumers' inputs that run it: `common-next of swan-lake`.
    pub(crate) inputs: Vec<String>,
    /// The declared sources of those inputs (common's mirror), which must
    /// have its head before a closing commit relocks to it.
    #[serde(default)]
    pub(crate) mirrors: BTreeSet<String>,
    /// Its branch was pushed to its head.
    #[serde(default)]
    pub(crate) landed: bool,
}

/// A running experiment that the train does not level: its branch and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LeftOutExperiment {
    pub(crate) branch: String,
    pub(crate) reason: String,
}

/// One repo's part of a train.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Leg {
    pub(crate) repo: String,
    /// The base branch's tip it is built on.
    pub(crate) base: String,
    /// The base and a merge of each rider's head.
    pub(crate) merged: String,
    /// Its head, pushed as [`branch`]: `merged`, then its closing commit
    /// when it has one; empty while that waits for the mirror.
    #[serde(default)]
    pub(crate) head: String,
    /// Its MRs, in the order it merges them.
    pub(crate) riders: Vec<Rider>,
    /// The rev its closing commit relocks common to.
    #[serde(default)]
    pub(crate) relock: Option<String>,
    /// The running experiments' inputs its closing commit relocks to their
    /// legs' heads, by input.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) relock_next: BTreeMap<String, String>,
    /// Common's: the rev its closing commit relocks zwanenzang to, the
    /// head of zwanenzang's leg.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) relock_provider: Option<String>,
    /// Its closing commit deletes the `swl.toml` that the merges brought.
    #[serde(default)]
    pub(crate) drops_manifest: bool,
    /// Its MR, whose CI is the leg's; 0 until it is opened, and for a leg
    /// with nothing to test or with [`Leg::rider_ci`].
    #[serde(default)]
    pub(crate) mr: u64,
    pub(crate) ci: LegCi,
    /// Its head has its lone rider's tree: the rider's own CI, at the
    /// rider's head, is the leg's, which has no branch or MR of its own.
    #[serde(default)]
    pub(crate) rider_ci: bool,
    /// Its base branch was pushed to its head.
    #[serde(default)]
    pub(crate) landed: bool,
    /// Landed, its MR is marked merged, or closed ([`mark_train_mr`]).
    #[serde(default)]
    pub(crate) mr_done: bool,
}

/// How a leg's CI stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum LegCi {
    /// Not built yet: its closing commit waits for the mirror.
    Unbuilt,
    /// Its head has its base's tree: no CI runs, it counts as green.
    NothingToTest,
    Pending,
    Green,
}

/// An MR in a leg.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Rider {
    /// The entry it lands with.
    pub(crate) entry: String,
    pub(crate) mr: u64,
    /// Its head, which the leg merges.
    pub(crate) head: String,
    /// Its MR's branch, as it boarded.
    #[serde(default)]
    pub(crate) branch: String,
    pub(crate) title: String,
    /// Marked merged once its leg landed.
    #[serde(default)]
    pub(crate) done: bool,
}

impl Leg {
    /// Whether it has a closing commit.
    fn closes(&self) -> bool {
        self.relocks() || self.relock_provider.is_some() || self.drops_manifest
    }

    /// Whether its closing commit relocks an input of common (in a
    /// consumer), which waits for common's mirror.
    fn relocks(&self) -> bool {
        self.relock.is_some() || !self.relock_next.is_empty()
    }

    /// Whether its CI runs on its own branch and MR, which are pushed and
    /// opened when it is built.
    fn train_ci(&self) -> bool {
        self.ci == LegCi::Pending && !self.rider_ci
    }

    /// The commit whose CI is the leg's: its lone rider's head with
    /// [`Leg::rider_ci`], else its own head.
    fn ci_rev(&self) -> &str {
        match (self.rider_ci, self.riders.as_slice()) {
            (true, [r]) => &r.head,
            _ => &self.head,
        }
    }

    /// What its CI is named by: its lone rider with [`Leg::rider_ci`],
    /// `swan-lake#1`, else its repo.
    fn ci_name(&self) -> String {
        match (self.rider_ci, self.riders.as_slice()) {
            (true, [r]) => mr_name(&self.repo, r.mr),
            _ => self.repo.clone(),
        }
    }

    /// Its MRs, `swan-lake#1, swan-lake#2`.
    fn names(&self) -> Vec<String> {
        self.riders
            .iter()
            .map(|r| mr_name(&self.repo, r.mr))
            .collect()
    }

    /// Whether it is what a rebuild would make again: the same base, MRs
    /// and closing commit, and built.
    fn same_as(&self, other: &Leg) -> bool {
        let heads = |l: &Leg| -> Vec<(u64, String)> {
            l.riders.iter().map(|r| (r.mr, r.head.clone())).collect()
        };
        self.base == other.base
            && heads(self) == heads(other)
            && self.relock == other.relock
            && self.relock_next == other.relock_next
            && self.relock_provider == other.relock_provider
            && self.drops_manifest == other.drops_manifest
            && !other.head.is_empty()
    }

    /// Its sub-row in `swl ls` and `land --follow`, under the train's: named by
    /// its MR, a link ([`MrRef::link`]), by its [`branch`] until the MR is
    /// opened, by its repo when it has nothing to test, or by its lone
    /// rider with [`Leg::rider_ci`].
    fn row(&self) -> TableRow {
        let (stage, tone) = match (self.landed, self.ci) {
            (true, _) => ("landed", Tone::Good),
            (false, LegCi::Unbuilt) => ("waits: nobody", Tone::Nobody),
            (false, LegCi::NothingToTest) => ("nothing to test", Tone::Plain),
            (false, LegCi::Pending) => ("CI pending", Tone::Nobody),
            (false, LegCi::Green) => ("CI green", Tone::Good),
        };
        let name = match (self.mr, self.ci) {
            (_, LegCi::NothingToTest) => self.repo.clone(),
            (0, _) if self.rider_ci => match self.riders.as_slice() {
                [r] => MrRef::new(&self.repo, r.mr).link(),
                _ => self.repo.clone(),
            },
            (0, _) => branch(&self.repo),
            (n, _) => MrRef::new(&self.repo, n).link(),
        };
        let mut said = self.names();
        if self.rider_ci {
            said.push("its own CI".to_string());
        }
        if let Some(rev) = &self.relock {
            said.push(format!("relock to {}", short(rev)));
        }
        for (input, rev) in &self.relock_next {
            said.push(format!("{input} to {}", short(rev)));
        }
        if let Some(rev) = &self.relock_provider {
            said.push(format!("relock {ZWANENZANG_REPO} to {}", short(rev)));
        }
        if self.ci == LegCi::Unbuilt {
            said.push("waits for the mirror".to_string());
        }
        TableRow {
            name,
            lane: String::new(),
            stage: stage.to_string(),
            tone,
            message: said.join(", "),
            elapsed: None,
            change: false,
            sub: true,
        }
    }
}

impl Train {
    /// `train 3`.
    fn label(&self) -> String {
        format!("train {}", self.number)
    }

    /// The names of the entries aboard.
    fn entries(&self) -> Vec<String> {
        self.changes.iter().flatten().cloned().collect()
    }

    /// Its MRs, `swan-lake-common#1, swan-lake#2`.
    fn names(&self) -> String {
        self.legs
            .iter()
            .flat_map(Leg::names)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The leg of `repo`.
    fn leg(&self, repo: &str) -> Option<&Leg> {
        self.legs.iter().find(|l| l.repo == repo)
    }

    /// Whether it carries one MR only, of the entry `name`: that entry's
    /// row in `swl ls` and `land --follow` stands for the train too.
    pub(crate) fn only_mr_of(&self, name: &str) -> bool {
        let mut riders = self.legs.iter().flat_map(|l| &l.riders);
        matches!((riders.next(), riders.next()), (Some(r), None) if r.entry == name)
    }

    /// Its rows in `swl ls` and `land --follow`, at `now`: its own, then a
    /// sub-row per leg.
    pub(crate) fn rows(&self, now: u64) -> Vec<TableRow> {
        let stage = match self.landing {
            true => "landing",
            false => "waits: nobody",
        };
        let repos: Vec<&str> = self.legs.iter().map(|l| l.repo.as_str()).collect();
        let mut out = vec![TableRow {
            name: self.label(),
            lane: repos.join(", "),
            stage: stage.to_string(),
            tone: match self.landing {
                true => Tone::Plain,
                false => Tone::Nobody,
            },
            message: format!("{}; {}", self.message, self.names()),
            elapsed: Some(Duration::from_secs(now.saturating_sub(self.began_at))),
            change: false,
            sub: false,
        }];
        out.extend(self.legs.iter().map(Leg::row));
        out.extend(self.experiments.iter().map(ExperimentLeg::row));
        out.extend(self.left_out.iter().map(|l| TableRow {
            name: l.branch.clone(),
            lane: String::new(),
            stage: "not levelled".to_string(),
            tone: Tone::Warn,
            message: l.reason.clone(),
            elapsed: None,
            change: false,
            sub: true,
        }));
        out
    }

    /// The heads of its experiment legs, by branch.
    fn experiment_heads(&self) -> BTreeMap<String, String> {
        self.experiments
            .iter()
            .map(|e| (e.branch.clone(), e.head.clone()))
            .collect()
    }
}

impl ExperimentLeg {
    /// Its sub-row in `swl ls` and `land --follow`, under the train's.
    fn row(&self) -> TableRow {
        let (stage, tone) = match self.landed {
            true => ("landed", Tone::Good),
            false => ("levelled", Tone::Plain),
        };
        TableRow {
            name: self.branch.clone(),
            lane: String::new(),
            stage: stage.to_string(),
            tone,
            message: format!(
                "at {}, level with {}; {}; no CI gate",
                short(&self.head),
                short(&self.level_with),
                self.inputs.join(", ")
            ),
            elapsed: None,
            change: false,
            sub: true,
        }
    }
}

/// What a look did to an entry, for [`Trains::write_back`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// It landed (or had landed already): why, when not by the train.
    Landed(String),
    /// Parked: left out of the train, or its train stopped.
    Park(EntryState),
    /// Parked with the other entries of `with`, the label of their train
    /// (empty for the entries of a change left out of it), which one
    /// notification tells.
    ParkWith { with: String, state: EntryState },
    /// Queued again, for the next train.
    Requeue,
}

/// What a train's work reads and writes with.
struct Work<'a> {
    config: &'a Config,
    /// Where `swl start --from` makes a workspace: the umbrella.
    cwd: &'a Path,
    reader: &'a dyn PrReader,
    writer: &'a dyn ForgeWriter,
    /// Whether an input's rev descends from another, for an experiment's
    /// lock merge.
    history: &'a dyn History,
}

/// The lines a look says, each about an entry or the train (its tag).
#[derive(Debug, Default)]
struct Said(Vec<(String, String)>);

impl Said {
    fn say(&mut self, tag: &str, tone: Tone, text: impl AsRef<str>) {
        let line = style::line(&format!("swl land: {tag}"), tone, text.as_ref());
        self.0.push((tag.to_string(), line));
    }

    /// A line about the train itself.
    fn train(&mut self, tone: Tone, text: impl AsRef<str>) {
        let line = style::line("swl land", tone, text.as_ref());
        self.0.push((TAG.to_string(), line));
    }

    fn lines(&mut self, tag: &str, lines: Vec<String>) {
        self.0
            .extend(lines.into_iter().map(|l| (tag.to_string(), l)));
    }
}

/// The train as the looks change it, and the entries that board.
#[derive(Debug, Default)]
struct Line {
    /// The train that runs, as the queue had it and the looks changed it.
    train: Option<Train>,
    /// The live entries that board, in queue order, as taken up.
    candidates: Vec<Entry>,
    /// Why the train is to be built again.
    stale: Option<String>,
    /// Failed looks in a row, and the last error.
    failing: Option<(u32, String)>,
    /// The entries said to wait for a landing train, with its number.
    waits_for_landing: BTreeSet<(u64, String)>,
    /// The repos' locks, held by another run: what was said of it.
    blocked: Option<String>,
    /// What the looks did to entries, by name.
    outcomes: Vec<(String, Outcome)>,
    /// How many trains the lander has formed.
    formed: u64,
    /// The trains that landed.
    landed: Vec<LandedTrain>,
    /// What to notify the owner of that is no entry's: `(summary, body)`.
    notices: Vec<(String, String)>,
}

impl Line {
    fn outcome(&mut self, name: &str, outcome: Outcome) {
        self.outcomes.push((name.to_string(), outcome));
    }

    /// Parks the entries `names` in `state`: one alone, several together
    /// in one notification, with `with` ([`Outcome::ParkWith`]).
    fn park(&mut self, names: &[String], with: &str, state: EntryState) {
        match names {
            [one] => self.outcome(one, Outcome::Park(state)),
            names => {
                for name in names {
                    let (with, state) = (with.to_string(), state.clone());
                    self.outcome(name, Outcome::ParkWith { with, state });
                }
            }
        }
    }
}

/// The lander's merge train.
pub(crate) struct Trains<'a> {
    work: Work<'a>,
    /// The lander's run lock, shared with its follow engine.
    lock: RunLock,
    /// Set while the lander restarts for another swl: nothing begins.
    restart: &'a AtomicBool,
    sink: Box<dyn LineSink>,
    line: Line,
}

impl<'a> Trains<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        config: &'a Config,
        cwd: &'a Path,
        reader: &'a dyn PrReader,
        writer: &'a dyn ForgeWriter,
        history: &'a dyn History,
        lock: RunLock,
        restart: &'a AtomicBool,
        sink: Box<dyn LineSink>,
    ) -> Self {
        Self {
            work: Work {
                config,
                cwd,
                reader,
                writer,
                history,
            },
            lock,
            restart,
            sink,
            line: Line::default(),
        }
    }

    /// Whether a train runs or an entry waits to board one.
    pub(crate) fn live(&self) -> bool {
        self.runs() || !self.line.candidates.is_empty()
    }

    /// Whether a train runs.
    pub(crate) fn runs(&self) -> bool {
        self.line.train.is_some()
    }

    /// Gives way to a live entry of `q` queued with `--direct` or
    /// `--force` ([`give_way`]), and says so.
    pub(crate) fn give_way(&mut self, q: &mut Queue) {
        let line = &mut self.line;
        let text = match give_way(q) {
            GiveWay::Nothing => return,
            GiveWay::Cancelled {
                train,
                by,
                requeued,
            } => {
                line.stale = None;
                line.failing = None;
                let text = format!("{train} is cancelled for {by}, which lands on its own first");
                match requeued.is_empty() {
                    true => text,
                    false => format!("{text}; queued again: {}", requeued.join(", ")),
                }
            }
            GiveWay::Waits { train, number, by } => {
                if !line.waits_for_landing.insert((number, by.clone())) {
                    return;
                }
                format!("{by} waits for {train}, which has begun landing")
            }
        };
        self.sink
            .line(Some(TAG), &style::line("swl land", Tone::Plain, text));
    }

    /// Takes up the queue `q`: its train, and the live entries that board.
    /// A train whose entry left the queue (dropped) or no longer boards is
    /// built again.
    pub(crate) fn take_up(&mut self, q: &Queue) {
        let line = &mut self.line;
        line.formed = line.formed.max(q.trains_formed);
        line.train = q.train.clone();
        line.candidates = q
            .entries
            .iter()
            .filter(|e| e.state.live() && boards(q, e))
            .cloned()
            .collect();
        if let Some(t) = line.train.as_ref().filter(|t| !t.landing)
            && let Some(gone) = t
                .entries()
                .into_iter()
                .find(|n| !line.candidates.iter().any(|c| c.name == *n))
        {
            line.stale
                .get_or_insert(format!("{gone} left the queue or lands on its own now"));
        }
    }

    /// One look at the train; whether it was built, landed or stopped, or
    /// an entry was left out, so that the next look comes without a wait.
    pub(crate) fn look(&mut self) -> bool {
        if self.restart.load(Ordering::SeqCst) {
            return false;
        }
        let Trains {
            work,
            lock,
            sink,
            line,
            ..
        } = self;
        if line.train.is_none() && line.candidates.is_empty() {
            return false;
        }
        let repos: BTreeSet<String> = work.config.repos().map(|(r, _)| r.to_string()).collect();
        if let Err(e) = lock.extend(work.config, &repos) {
            let why = format!("{e:#}");
            if line.blocked.as_deref() != Some(why.as_str()) {
                let text = format!("waits: {why}");
                sink.line(Some(TAG), &style::line("swl land", Tone::Nobody, text));
            }
            line.blocked = Some(why);
            return false;
        }
        line.blocked = None;
        let mut said = Said::default();
        let (ran, told) = captured(|| step(work, line, &mut said));
        said.lines(TAG, told);
        let moved = match ran {
            Ok(moved) => {
                line.failing = None;
                moved
            }
            Err(e) => {
                let e = format!("{e:#}");
                let n = line.failing.as_ref().map_or(0, |(n, _)| *n) + 1;
                let landing = line.train.as_ref().is_some_and(|t| t.landing);
                match n >= ERRORS_TO_FAIL && !landing {
                    // Common has landed: the train goes on until every leg
                    // has, however long the forge or a fetch fails.
                    false if landing => {
                        said.train(
                            Tone::Error,
                            format!(
                                "error: {e} ({n} in a row; common has landed, the landing goes \
                                 on at the next look)"
                            ),
                        );
                        line.failing = Some((n, e));
                        false
                    }
                    true => {
                        said.train(
                            Tone::Error,
                            format!("error: {e} ({n} in a row: its entries fail)"),
                        );
                        fail(line, &e);
                        true
                    }
                    false => {
                        said.train(
                            Tone::Error,
                            format!(
                                "error: {e} ({n} of {ERRORS_TO_FAIL} in a row; tries again at \
                                 the next look)"
                            ),
                        );
                        line.failing = Some((n, e));
                        false
                    }
                }
            }
        };
        for (tag, text) in said.0 {
            sink.line(Some(&tag), &text);
        }
        moved
    }

    /// Writes what the looks did into the queue `q`, at `now`: the train
    /// as it stands (or gone), its entries' state, and each entry that
    /// landed (it leaves the queue), was parked (or, changed by `swl land`
    /// meanwhile, queued again) or queued again.
    pub(crate) fn write_back(&mut self, q: &mut Queue, now: u64) -> Vec<Event> {
        let line = &mut self.line;
        q.trains_formed = q.trains_formed.max(line.formed);
        q.train = line.train.clone();
        for landed in std::mem::take(&mut line.landed) {
            q.train_landed(landed);
        }
        let mut events: Vec<Event> = std::mem::take(&mut line.notices)
            .into_iter()
            .map(|(summary, body)| Event::Notice { summary, body })
            .collect();
        let mut together: BTreeMap<(String, String), (Vec<String>, EntryState)> = BTreeMap::new();
        for (name, outcome) in std::mem::take(&mut line.outcomes) {
            let Some(i) = q.entries.iter().position(|e| e.name == name) else {
                continue;
            };
            let taken = line.candidates.iter().find(|c| c.name == name);
            let changed = taken.map(|c| c.generation) != Some(q.entries[i].generation);
            let (state, with) = match outcome {
                Outcome::Landed(message) => {
                    let e = q.entries.remove(i);
                    // Landed by the train; with a message, merged before.
                    let queued_at = message.is_empty().then_some(e.queued_at);
                    q.finish_landed(&e, "landed", &message, queued_at, now);
                    events.push(Event::Left {
                        name,
                        outcome: "landed".to_string(),
                        message,
                    });
                    continue;
                }
                Outcome::Requeue => {
                    requeue(&mut q.entries[i]);
                    continue;
                }
                Outcome::Park(state) => (state, None),
                Outcome::ParkWith { with, state } => (state, Some(with)),
            };
            let e = &mut q.entries[i];
            if changed {
                requeue(e);
                e.generation += 1;
                events.push(Event::Requeued { name });
                continue;
            }
            e.state = state.clone();
            e.settled_at = Some(now);
            match with {
                Some(with) => together
                    .entry((with, state.text()))
                    .or_insert_with(|| (Vec::new(), state))
                    .0
                    .push(name),
                None => events.push(Event::Parked { name, state }),
            }
        }
        for ((train, _), (names, state)) in together {
            events.push(Event::ParkedTogether {
                train,
                names,
                state,
            });
        }
        if let Some(t) = &line.train {
            for name in t.entries() {
                let Some(e) = q.entries.iter_mut().find(|e| e.name == name) else {
                    continue;
                };
                if e.state.live() {
                    e.state = EntryState::InTrain {
                        message: format!("{}: {}", t.label(), t.message),
                    };
                    e.began_at.get_or_insert(now);
                }
            }
        }
        events
    }
}

/// What [`give_way`] did.
#[derive(Debug, PartialEq, Eq)]
enum GiveWay {
    /// No live entry lands on its own at once, or no train runs.
    Nothing,
    /// The train `train` was cancelled for the entry `by`; its other
    /// entries `requeued` are queued again.
    Cancelled {
        train: String,
        by: String,
        requeued: Vec<String>,
    },
    /// The train `train`, number `number`, lands already: `by` waits.
    Waits {
        train: String,
        number: u64,
        by: String,
    },
}

/// Cancels the train of `q` for its first live entry queued with
/// `--direct` or `--force`, unless the train has begun landing (common's
/// master is pushed, so it must finish). Its train MRs stay open; the next
/// train's legs reuse them.
fn give_way(q: &mut Queue) -> GiveWay {
    let Some(by) = q
        .entries
        .iter()
        .find(|e| e.state.live() && (e.direct || e.force))
        .map(|e| e.name.clone())
    else {
        return GiveWay::Nothing;
    };
    let Some(t) = q.train.take_if(|t| !t.landing) else {
        return match &q.train {
            Some(t) => GiveWay::Waits {
                train: t.label(),
                number: t.number,
                by,
            },
            None => GiveWay::Nothing,
        };
    };
    let mut requeued = Vec::new();
    for name in t.entries() {
        if let Some(e) = q.entries.iter_mut().find(|e| e.name == name)
            && e.state.live()
        {
            requeue(e);
            if name != by {
                requeued.push(name);
            }
        }
    }
    GiveWay::Cancelled {
        train: t.label(),
        by,
        requeued,
    }
}

/// The entry `e` queued again: not begun.
fn requeue(e: &mut Entry) {
    e.state = EntryState::Queued;
    e.began_at = None;
    e.settled_at = None;
}

/// The train and the entries that board it fail with `error`: parked, the
/// train gone.
fn fail(line: &mut Line, error: &str) {
    let mut names: Vec<String> = line.candidates.iter().map(|c| c.name.clone()).collect();
    if let Some(t) = line.train.take() {
        names.extend(t.entries());
    }
    names.sort();
    names.dedup();
    for name in names {
        let state = EntryState::Failed {
            error: error.to_string(),
        };
        line.outcome(&name, Outcome::Park(state));
    }
    line.failing = None;
    line.stale = None;
}

/// `f`'s answer and every line it wrote or told, as the follow engine's
/// driver captures a run's.
fn captured<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    let (((answer, told), progress), mut lines) =
        style::captured_at_once(|| style::captured_stdout(|| style::captured(f)));
    lines.extend(progress);
    lines.extend(told);
    (answer, lines)
}

/// The train's repos as one look reads them: each one's base branch
/// fetched (zwanenzang's too, when configured: common's provider joins
/// every train), common's consumers, where common is promoted, and the
/// running experiments.
struct Repos {
    bases: BTreeMap<String, FetchedBase>,
    /// The repos whose base locks common, by name.
    consumers: Vec<String>,
    /// Common's promotion branch (`swan-lake-current`) and the declared
    /// sources (its GitHub mirror); none without a consumer.
    promotion: Option<PromotionTarget>,
    /// The experiments that the consumers' bases run, by branch.
    experiments: Vec<Running>,
}

/// A running experiment as one look reads it.
struct Running {
    /// Its branch of common.
    branch: String,
    /// The consumers' inputs that run it.
    inputs: Vec<ExperimentInput>,
    /// Their declared sources (common's mirror).
    mirrors: BTreeSet<String>,
    /// Its branch's tip, fetched; `None` when common's remote lacks it.
    tip: Option<String>,
}

impl Repos {
    /// Common, its consumers and the repos `more`, each base fetched.
    fn read(config: &Config, more: impl IntoIterator<Item = String>) -> Result<Self> {
        let consumers = bump::consumers(config, &Fetcher::new(true))?;
        let promotion = match consumers.is_empty() {
            true => None,
            false => Some(bump::target_of(config, &consumers, "swl land")?),
        };
        let running = match &promotion {
            Some(p) => {
                let bases = consumers.iter().map(|c| (c.name.as_str(), c.lock()));
                RunningExperiments::of(config, bases, &p.branch)
            }
            None => RunningExperiments::default(),
        };
        let mut names: BTreeSet<String> = consumers.iter().map(|c| c.name.clone()).collect();
        names.insert(COMMON_REPO.to_string());
        if config.repo(ZWANENZANG_REPO).is_ok() {
            names.insert(ZWANENZANG_REPO.to_string());
        }
        names.extend(more);
        let mut bases = BTreeMap::new();
        for repo in names {
            let base = FetchedBase::fetch(config, &repo)?;
            bases.insert(repo, base);
        }
        let common = &bases[COMMON_REPO];
        let mut experiments = Vec::new();
        for (branch, inputs) in running.iter() {
            let mirrors = consumers
                .iter()
                .flat_map(|c| c.next_sources(branch))
                .collect();
            experiments.push(Running {
                branch: branch.clone(),
                inputs: inputs.clone(),
                mirrors,
                tip: experiment_tip(common, branch),
            });
        }
        Ok(Self {
            bases,
            consumers: consumers.into_iter().map(|c| c.name).collect(),
            promotion,
            experiments,
        })
    }

    /// The tip of the running experiment `branch` as this look fetched it.
    fn experiment_tip(&self, branch: &str) -> Option<&str> {
        self.experiments
            .iter()
            .find(|e| e.branch == branch)
            .and_then(|e| e.tip.as_deref())
    }

    fn base(&self, repo: &str) -> Result<&FetchedBase> {
        self.bases
            .get(repo)
            .with_context(|| format!("{repo}'s base was not fetched"))
    }

    /// The legs' repos: zwanenzang (common's provider) first, common next,
    /// then the others by name.
    fn order(&self) -> Vec<String> {
        let first = [ZWANENZANG_REPO, COMMON_REPO];
        let mut out: Vec<String> = first
            .iter()
            .filter(|r| self.bases.contains_key(**r) || **r == COMMON_REPO)
            .map(|r| r.to_string())
            .collect();
        out.extend(
            self.bases
                .keys()
                .filter(|r| !first.contains(&r.as_str()))
                .cloned(),
        );
        out
    }
}

/// The tip of common's `branch`, fetched from common's remote into
/// common's source `common`; `None` when the remote lacks it.
fn experiment_tip(common: &FetchedBase, branch: &str) -> Option<String> {
    let tracking = format!("refs/remotes/{}/{branch}", common.remote);
    let refspec = format!("+refs/heads/{branch}:{tracking}");
    git_ok(&common.src, &["fetch", "--quiet", &common.remote, &refspec])?;
    bump::rev_parse(&common.src, &tracking)
}

/// The train goes on: built when there is none; else built again when it
/// is stale, a master moved, or an MR moved or closed; else its legs built
/// that wait for the mirror, its CI read, and the train parked when red
/// or landed when green. A landing goes on until each MR is marked merged.
fn step(work: &Work, line: &mut Line, said: &mut Said) -> Result<bool> {
    let mut more: BTreeSet<String> = line
        .candidates
        .iter()
        .flat_map(|c| c.consumers.iter().cloned())
        .collect();
    if let Some(t) = &line.train {
        more.extend(t.legs.iter().map(|l| l.repo.clone()));
    }
    let mut repos = Repos::read(work.config, more)?;
    let Some(train) = line.train.clone() else {
        return build(work, &repos, line, said);
    };
    if train.landing {
        return land(work, &mut repos, line, said);
    }
    let again = |said: &mut Said, why: String| {
        said.train(
            Tone::Plain,
            format!("{why}: {} is built again", train.label()),
        );
    };
    if let Some(why) = line.stale.take() {
        again(said, why);
        return build(work, &repos, line, said);
    }
    for leg in &train.legs {
        let base = repos.base(&leg.repo)?;
        if base.tip != leg.base {
            let why = format!(
                "{} of {} moved to {}",
                base.branch,
                leg.repo,
                short(&base.tip)
            );
            again(said, why);
            return build(work, &repos, line, said);
        }
    }
    if let Some(why) = experiment_moved(&repos, &train) {
        again(said, why);
        return build(work, &repos, line, said);
    }
    if let Some(why) = mr_moved(work, &train)? {
        again(said, why);
        return build(work, &repos, line, said);
    }
    if let Some(common) = train.leg(COMMON_REPO).filter(|l| l.ci == LegCi::Unbuilt)
        && provider_lacks(work, &repos, common)?.is_none()
    {
        return build(work, &repos, line, said);
    }
    if train.legs.iter().any(|l| l.ci == LegCi::Unbuilt) {
        return finish(work, &repos, line, said);
    }
    let mut red = Vec::new();
    let mut pending = Vec::new();
    let mut legs = train.legs.clone();
    for leg in legs.iter_mut().filter(|l| l.ci == LegCi::Pending) {
        match work.reader.commit_status(&leg.repo, leg.ci_rev())? {
            Some(CiState::Green) => leg.ci = LegCi::Green,
            Some(CiState::Failing(s)) => red.push((leg.ci_name(), s)),
            _ => pending.push(leg.ci_name()),
        }
    }
    if !red.is_empty() {
        stop_red(line, &train, &red, said);
        return Ok(true);
    }
    let mut train = train;
    train.legs = legs;
    if !pending.is_empty() {
        train.message = format!("CI pending in {}", pending.join(", "));
        line.train = Some(train);
        return Ok(false);
    }
    said.train(
        Tone::Good,
        format!(
            "{}: CI green in every repo: common's master and {} land at {}",
            train.label(),
            repos
                .promotion
                .as_ref()
                .map_or("its promotion branch", |p| p.branch.as_str()),
            short(&train.common_head)
        ),
    );
    line.train = Some(train);
    land(work, &mut repos, line, said)
}

/// Why the train is built again: the branch of an experiment it levels
/// moved, or is gone, or stopped running (a consumer's base moved, which
/// rebuilds it anyway).
fn experiment_moved(repos: &Repos, train: &Train) -> Option<String> {
    train
        .experiments
        .iter()
        .find_map(|e| match repos.experiment_tip(&e.branch) {
            Some(tip) if tip == e.base => None,
            Some(tip) => Some(format!(
                "experiment {} of {COMMON_REPO} moved to {}",
                e.branch,
                short(tip)
            )),
            None => Some(format!(
                "experiment {} of {COMMON_REPO} is gone or no longer runs",
                e.branch
            )),
        })
}

/// Why the train is built again: an MR aboard whose head moved, or that
/// closed or merged.
fn mr_moved(work: &Work, train: &Train) -> Result<Option<String>> {
    for leg in &train.legs {
        for r in &leg.riders {
            let which = mr_name(&leg.repo, r.mr);
            let info = work.reader.pr(&leg.repo, r.mr)?;
            if let Some(why) = info.as_ref().and_then(|i| i.landing_hold(&which)) {
                return Ok(Some(why));
            }
            let why = match info {
                Some(info) if info.state == PrState::Open && info.head_sha == r.head => continue,
                Some(info) if info.state == PrState::Open => {
                    format!("{which}'s head moved to {}", short(&info.head_sha))
                }
                Some(info) => format!("{which} is {}", info.state.describe()),
                None => format!("{which}: {}", work.reader.not_found()),
            };
            return Ok(Some(why));
        }
    }
    Ok(None)
}

/// The train's CI is red in the repos `red` (with each one's status): a
/// train of one change parks it for anyone; of several, parks them all
/// for the owner, said in one notification naming the red repos.
fn stop_red(line: &mut Line, train: &Train, red: &[(String, String)], said: &mut Said) {
    let repos: Vec<&str> = red.iter().map(|(r, _)| r.as_str()).collect();
    let statuses: BTreeSet<&str> = red.iter().map(|(_, s)| s.as_str()).collect();
    let statuses: Vec<&str> = statuses.into_iter().collect();
    let what = format!(
        "train CI red in {} ({})",
        repos.join(", "),
        statuses.join(", ")
    );
    let entries = train.entries();
    said.train(
        Tone::Error,
        format!("{}: {what}: {} parked", train.label(), entries.join(", ")),
    );
    match train.changes.as_slice() {
        [one] => {
            let state = EntryState::Stopped {
                waits: Stopper::Anyone,
                reason: format!("{what}; fix it, then swl land it again"),
            };
            line.park(one, &train.label(), state);
        }
        _ => {
            let state = EntryState::Stopped {
                waits: Stopper::Owner,
                reason: format!(
                    "{what} with {}: swl land them again for another train, or each alone",
                    entries.join(", ")
                ),
            };
            for name in &entries {
                let (with, state) = (train.label(), state.clone());
                line.outcome(name, Outcome::ParkWith { with, state });
            }
        }
    }
    line.train = None;
}

/// What becomes of a change as the train is built.
enum Boarding {
    /// It boards: the heads of the repos it merges into, its riders, and
    /// those of them (repo and number) that are `WIP:` drafts, to be
    /// marked ready.
    Boards {
        heads: BTreeMap<String, String>,
        riders: Vec<(String, Rider)>,
        wip: BTreeSet<(String, u64)>,
    },
    /// Left out, parked so.
    LeftOut(EntryState),
    /// Its MRs merged already.
    Landed(String),
}

/// A stop for anyone: why the change is left out.
fn left_out(reason: impl Into<String>) -> Boarding {
    Boarding::LeftOut(EntryState::Stopped {
        waits: Stopper::Anyone,
        reason: reason.into(),
    })
}

/// The `candidates` grouped into the changes that board whole, in queue
/// order: entries that share an MR (their own, one their `swl.toml` names)
/// or that land with one another.
fn changes(candidates: &[Entry]) -> Vec<Vec<Entry>> {
    let keys = |e: &Entry| -> BTreeSet<String> {
        let mut k: BTreeSet<String> = e.manifest.clone();
        k.insert(e.name.clone());
        k.extend(e.own.clone());
        k.extend(e.lands_with.clone());
        k
    };
    let keyed: Vec<BTreeSet<String>> = candidates.iter().map(keys).collect();
    let mut group: Vec<usize> = (0..candidates.len()).collect();
    for i in 0..candidates.len() {
        for j in 0..i {
            if !keyed[i].is_disjoint(&keyed[j]) {
                let (from, to) = (group[i], group[j]);
                for g in group.iter_mut().filter(|g| **g == from) {
                    *g = to;
                }
            }
        }
    }
    let mut out: Vec<(usize, Vec<Entry>)> = Vec::new();
    for (i, e) in candidates.iter().enumerate() {
        match out.iter_mut().find(|(g, _)| *g == group[i]) {
            Some((_, es)) => es.push(e.clone()),
            None => out.push((group[i], vec![e.clone()])),
        }
    }
    out.into_iter().map(|(_, es)| es).collect()
}

/// The `candidates`, each MR's with the MRs its `swl.toml` names as its
/// head has it now (republished since it was queued), where that can be
/// read; else as queued; and with the zwanenzang MRs named by the
/// `swl.toml` of each common MR among them. What [`changes`] groups them
/// by, as [`board`] boards them.
fn named_now(work: &Work, repos: &Repos, candidates: &[Entry]) -> Vec<Entry> {
    let named_by = |mr: &str| -> Option<BTreeSet<String>> {
        let (repo, n) = start::parse_from(mr).ok()?;
        let base = repos.base(&repo).ok()?;
        let info = work.reader.pr(&repo, n).ok()??;
        if info.state != PrState::Open {
            return None;
        }
        base.fetch_head(&repo, n, &info.head_sha).ok()?;
        let named = manifest_at(&base.src, &info.head_sha).ok()?;
        Some(named.iter().map(|(_, m)| mr_name(&m.repo, m.mr)).collect())
    };
    candidates
        .iter()
        .map(|e| {
            let mut e = e.clone();
            if let EntryTarget::Mr { from, .. } = &e.target
                && let Some(named) = named_by(from)
            {
                e.manifest = named;
            }
            let commons: Vec<String> = e
                .manifest
                .iter()
                .filter(|m| is_common_mr(m))
                .cloned()
                .collect();
            for mr in commons {
                e.manifest.extend(named_by(&mr).unwrap_or_default());
            }
            e
        })
        .collect()
}

/// Builds the train on `repos`' bases, again when one runs: each change
/// that boards, in queue order, merged onto the legs so far; the others
/// left out ([`board`]). Then the legs ([`legs`]) and what they wait for
/// ([`finish`]). No train when none boards.
fn build(work: &Work, repos: &Repos, line: &mut Line, said: &mut Said) -> Result<bool> {
    let before = line.train.clone();
    line.stale = None;
    let mut heads: BTreeMap<String, String> = BTreeMap::new();
    let mut riders: BTreeMap<String, Vec<Rider>> = BTreeMap::new();
    let mut aboard: Vec<Vec<String>> = Vec::new();
    let mut wip: BTreeSet<(String, u64)> = BTreeSet::new();
    for change in changes(&named_now(work, repos, &line.candidates)) {
        let names: Vec<String> = change.iter().map(|e| e.name.clone()).collect();
        match board(work, repos, &change, &heads, &riders)? {
            Boarding::Landed(why) => {
                for name in &names {
                    said.say(name, Tone::Good, format!("landed: {why}"));
                    line.outcome(name, Outcome::Landed(why.clone()));
                }
            }
            Boarding::LeftOut(state) => {
                for name in &names {
                    said.say(name, Tone::Warn, "left out of the train");
                }
                line.park(&names, "", state);
            }
            Boarding::Boards {
                heads: moved,
                riders: boarded,
                wip: drafts,
            } => {
                heads.extend(moved);
                wip.extend(drafts);
                for (repo, r) in boarded {
                    riders.entry(repo).or_default().push(r);
                }
                aboard.push(names);
            }
        }
    }
    if aboard.is_empty() {
        if let Some(t) = &before {
            said.train(
                Tone::Plain,
                format!(
                    "{}: none of its changes boards any more; it ends",
                    t.label()
                ),
            );
            cancel_old_heads(work, t, None, said);
        }
        line.train = None;
        return Ok(true);
    }
    let number = before.as_ref().map_or(line.formed + 1, |t| t.number);
    let mut train = Train {
        number,
        changes: aboard,
        legs: Vec::new(),
        common_head: String::new(),
        builds: before.as_ref().map_or(1, |t| t.builds + 1),
        landing: false,
        message: "CI pending".to_string(),
        began_at: before
            .as_ref()
            .map_or_else(super::log::now_secs, |t| t.began_at),
        pushed_at: None,
        experiments: Vec::new(),
        left_out: Vec::new(),
    };
    let built = legs(work, repos, &train, &heads, &mut riders, before.as_ref())?;
    train.legs = built.legs;
    train.experiments = built.experiments;
    train.left_out = built.left_out;
    train.common_head = train
        .leg(COMMON_REPO)
        .map(|l| l.head.clone())
        .context("the train has no leg of common")?;
    line.formed = line.formed.max(number);
    for l in &train.left_out {
        let told = before.as_ref().is_some_and(|t| t.left_out.contains(l));
        if !told {
            said.train(
                Tone::Warn,
                format!(
                    "{}: experiment {} is not levelled: {}",
                    train.label(),
                    l.branch,
                    l.reason
                ),
            );
            line.notices.push((
                format!(
                    "swl land: {}: experiment {} not levelled",
                    train.label(),
                    l.branch
                ),
                l.reason.clone(),
            ));
        }
    }
    if let Some(t) = &before {
        cancel_old_heads(work, t, Some(&train), said);
    }
    for leg in &train.legs {
        for r in &leg.riders {
            let new = before
                .as_ref()
                .is_none_or(|t| !t.entries().contains(&r.entry));
            if new {
                said.say(
                    &r.entry,
                    Tone::Plain,
                    format!(
                        "boards {} with {} at {}",
                        train.label(),
                        mr_name(&leg.repo, r.mr),
                        short(&r.head)
                    ),
                );
            }
            // As the old lander did: the title without its `WIP:`.
            if wip.contains(&(leg.repo.clone(), r.mr)) {
                let which = mr_name(&leg.repo, r.mr);
                work.writer.set_title(&leg.repo, r.mr, &r.title)?;
                said.say(
                    &r.entry,
                    Tone::Plain,
                    format!("{which} is marked ready: {:?}", r.title),
                );
            }
        }
    }
    line.train = Some(train);
    finish(work, repos, line, said)?;
    Ok(true)
}

/// What [`legs`] builds.
struct Built {
    legs: Vec<Leg>,
    experiments: Vec<ExperimentLeg>,
    left_out: Vec<LeftOutExperiment>,
}

/// The legs of `train`: zwanenzang's first, when it has MRs aboard or
/// common's lock is not at its head; then common's, its head settled (its
/// closing commit made, which relocks zwanenzang to its leg's head and
/// deletes the merges' `swl.toml`), unless zwanenzang's leg is not on
/// common's declared source of it yet ([`provider_lacks`]): common's leg
/// then waits, unbuilt, and the train has no other legs yet. Then a leg of
/// each running experiment that lacks common's head ([`experiment_legs`]);
/// then each consumer's and each other repo's with MRs aboard, its closing
/// commit to come ([`finish`]): a consumer's relocks common to common's
/// head when its lock is behind it, and each running experiment's input
/// to its leg's head; any one's deletes the merges' `swl.toml`. A leg that
/// comes out as in the train `before` keeps its head, MR and CI.
fn legs(
    work: &Work,
    repos: &Repos,
    train: &Train,
    heads: &BTreeMap<String, String>,
    riders: &mut BTreeMap<String, Vec<Rider>>,
    before: Option<&Train>,
) -> Result<Built> {
    let mut out = Vec::new();
    let mut common_head = String::new();
    let mut experiments = Vec::new();
    let mut left_out = Vec::new();
    let mut next_heads = BTreeMap::new();
    let mut provider: Option<Leg> = None;
    for repo in repos.order() {
        let aboard = riders.get(&repo).is_some_and(|r| !r.is_empty());
        if repo != COMMON_REPO
            && repo != ZWANENZANG_REPO
            && !repos.consumers.contains(&repo)
            && !aboard
        {
            continue;
        }
        let base = repos.base(&repo)?;
        let merged = heads
            .get(&repo)
            .cloned()
            .unwrap_or_else(|| base.tip.clone());
        let (relock, relock_next) = match repos.consumers.contains(&repo) {
            true => {
                let lock = crate::check::lock_at(&base.src, &merged)?;
                let promoted = repos.promotion.as_ref().map(|p| p.branch.as_str());
                let common_src = &repos.base(COMMON_REPO)?.src;
                match (lock, promoted) {
                    (Some(lock), Some(promoted)) => {
                        let moves = bump::train_moves(
                            work.config,
                            &lock,
                            &common_head,
                            promoted,
                            common_src,
                        )?;
                        let next =
                            bump::train_next_moves(work.config, &lock, &next_heads, common_src)?;
                        (
                            (!moves.is_empty()).then(|| common_head.clone()),
                            next.into_iter().map(|(n, _, rev)| (n, rev)).collect(),
                        )
                    }
                    _ => (None, BTreeMap::new()),
                }
            }
            false => (None, BTreeMap::new()),
        };
        let relock_provider = match (repo == COMMON_REPO, &provider) {
            (true, Some(p)) => {
                let zw = repos.base(ZWANENZANG_REPO)?;
                let moves = crate::check::lock_at(&base.src, &merged)?.map(|lock| {
                    bump::provider_moves(work.config, &lock, &p.head, &zw.branch, &zw.src)
                });
                moves.is_some_and(|m| !m.is_empty()).then(|| p.head.clone())
            }
            _ => None,
        };
        let mut leg = Leg {
            repo: repo.clone(),
            base: base.tip.clone(),
            merged: merged.clone(),
            head: String::new(),
            riders: riders.remove(&repo).unwrap_or_default(),
            relock,
            relock_next,
            relock_provider,
            drops_manifest: has_manifest(&base.src, &merged),
            mr: 0,
            ci: LegCi::Unbuilt,
            rider_ci: false,
            landed: false,
            mr_done: false,
        };
        match before.and_then(|t| t.leg(&repo)).filter(|b| leg.same_as(b)) {
            Some(b) => {
                leg.merged = b.merged.clone();
                leg.head = b.head.clone();
                leg.mr = b.mr;
                leg.ci = b.ci;
                leg.rider_ci = b.rider_ci;
            }
            None if !leg.closes() => {
                leg.head = merged;
                tested(&base.src, &mut leg)?;
            }
            None => {}
        }
        if repo == ZWANENZANG_REPO {
            if leg.head.is_empty() {
                close(work, repos, train, &mut leg)?;
            }
            provider = Some(leg);
            continue;
        }
        if repo == COMMON_REPO {
            if let Some(p) = provider.take()
                && (!p.riders.is_empty() || leg.relock_provider.is_some())
            {
                out.push(p);
            }
            if leg.head.is_empty() {
                if let Some(rev) = &leg.relock_provider {
                    push_provider_leg(repos, train, rev)?;
                    if provider_lacks(work, repos, &leg)?.is_some() {
                        out.push(leg);
                        break;
                    }
                }
                close(work, repos, train, &mut leg)?;
            }
            common_head = leg.head.clone();
            (experiments, left_out) = experiment_legs(work, repos, train, &common_head, before)?;
            next_heads = experiments
                .iter()
                .map(|e: &ExperimentLeg| (e.branch.clone(), e.head.clone()))
                .collect();
        }
        out.push(leg);
    }
    Ok(Built {
        legs: out,
        experiments,
        left_out,
    })
}

/// A leg of each running experiment whose branch lacks `common_head`,
/// common's head in `train`: the branch fast-forwarded to it when it has
/// the branch, else merged with it in a scratch worktree of common's
/// source, its `flake.lock` merged as `swl bump` merges it
/// ([`bump::levelling`], [`bump::merge_level`]). One whose branch is gone,
/// does not contain a rev a consumer locks it at, or does not merge so
/// (a conflict outside `flake.lock`, locks that do not merge) is left out,
/// with why. A leg as in the train `before` (the same tip, level with the
/// same head) keeps its head: a merge made again would be another commit,
/// and the consumers' relocks to it would change.
fn experiment_legs(
    work: &Work,
    repos: &Repos,
    train: &Train,
    common_head: &str,
    before: Option<&Train>,
) -> Result<(Vec<ExperimentLeg>, Vec<LeftOutExperiment>)> {
    let common = repos.base(COMMON_REPO)?;
    let src = &common.src;
    let master = &common.branch;
    let t = short(common_head);
    let common_leg = branch(COMMON_REPO);
    let mut legs = Vec::new();
    let mut left_out = Vec::new();
    let by_hand = |branch: &str| {
        format!(
            "it stays as it is, and so do the consumers' inputs of it: once {} has landed, merge \
             {master} into {branch} by hand and push it, then swl bump",
            train.label()
        )
    };
    for running in &repos.experiments {
        let branch = &running.branch;
        let inputs: Vec<String> = running.inputs.iter().map(ToString::to_string).collect();
        let mut leave = |reason: String| {
            left_out.push(LeftOutExperiment {
                branch: branch.clone(),
                reason,
            })
        };
        let Some(tip) = running.tip.clone() else {
            leave(format!(
                "{branch} is not on {}'s {}, but {} lock it",
                COMMON_REPO,
                common.remote,
                inputs.join(", ")
            ));
            continue;
        };
        let h = short(&tip);
        if let Some(i) = running.inputs.iter().find(|i| {
            i.rev
                .as_ref()
                .is_some_and(|r| !bump::is_ancestor(src, r, &tip))
        }) {
            let rev = i.rev.as_deref().unwrap_or_default();
            leave(format!(
                "{branch} at {h} does not contain {}, which {i} locks: a train levels an \
                 experiment by merging only",
                short(rev)
            ));
            continue;
        }
        let kept = before
            .into_iter()
            .flat_map(|t| &t.experiments)
            .find(|e| e.branch == *branch && e.base == tip && e.level_with == common_head);
        if let Some(e) = kept {
            legs.push(ExperimentLeg {
                inputs,
                mirrors: running.mirrors.clone(),
                landed: false,
                ..e.clone()
            });
            continue;
        }
        let Some(ours) = crate::check::lock_at(src, &tip)? else {
            leave(format!("{branch} has no flake.lock at {h}"));
            continue;
        };
        let head = match bump::levelling(src, &tip, &ours, common_head, work.history)? {
            Ok(bump::Levelling::Level) => continue,
            Ok(bump::Levelling::FastForward) => common_head.to_string(),
            Ok(bump::Levelling::Merge(merge)) => {
                let scratch = Scratch::new(src, COMMON_REPO, &tip)?;
                let subject = format!("Merge {master} ({t}) into {branch}");
                let mut body = format!(
                    "Keeps {branch} level with {COMMON_REPO}'s {master}: {t} is the head of {} in \
                     {}, which lands as {master} with this merge. A merge, not a rebase: the \
                     consumers' locks pin revs of {branch}, which must stay on it.",
                    common_leg,
                    train.label()
                );
                let lines = bump::merge_lines(&ours, &merge, master);
                if !lines.is_empty() {
                    body.push_str("\n\n");
                    body.push_str(&lines.join("\n"));
                }
                let nix = Nix::find()?;
                let message = [subject.as_str(), body.as_str()];
                match bump::merge_level(
                    &nix,
                    &scratch.dir,
                    &ours,
                    common_head,
                    &merge,
                    false,
                    &message,
                )? {
                    Ok(sha) => sha,
                    Err(why) => {
                        leave(format!(
                            "{}; {}",
                            not_level(branch, &why, t, h),
                            by_hand(branch)
                        ));
                        continue;
                    }
                }
            }
            Err(why) => {
                leave(format!(
                    "{}; {}",
                    not_level(branch, &why, t, h),
                    by_hand(branch)
                ));
                continue;
            }
        };
        legs.push(ExperimentLeg {
            branch: branch.clone(),
            base: tip,
            level_with: common_head.to_string(),
            head,
            inputs,
            mirrors: running.mirrors.clone(),
            landed: false,
        });
    }
    Ok((legs, left_out))
}

/// Why the experiment `branch` at `h` does not come level with common's
/// head `t` by a merge.
fn not_level(branch: &str, why: &bump::NotLevel, t: &str, h: &str) -> String {
    match why {
        bump::NotLevel::Conflicts(files) => format!(
            "merging common's head {t} into {branch} at {h} conflicts in {}, beside flake.lock",
            files.join(", ")
        ),
        bump::NotLevel::Locks(why) => format!(
            "the flake.lock of common's head {t} and of {branch} at {h} do not merge: {why}"
        ),
        bump::NotLevel::Relock(e) => format!(
            "the merge of common's head {t} into {branch} at {h} does not relock with common's \
             inputs and the branch's own: {e}"
        ),
    }
}

/// Cancels the unfinished CI runs of each leg of `before` that `after`,
/// the train built again (none when it ended), does not keep at its head
/// ([`cancel_leg_runs`]). A leg kept as it was keeps its CI.
fn cancel_old_heads(work: &Work, before: &Train, after: Option<&Train>, said: &mut Said) {
    for old in &before.legs {
        let kept = after
            .and_then(|t| t.leg(&old.repo))
            .is_some_and(|l| l.head == old.head);
        if !kept {
            cancel_leg_runs(work, before, old, said);
        }
    }
}

/// Cancels the unfinished runs of `leg`'s train MR at its head, of the
/// workflows the config lists for its repo ([`Config::cancel_after_merge`]),
/// as `swl land` cancels a landed MR's: nothing for a leg never pushed or
/// a repo without such workflows. A failure is a warning in the log.
fn cancel_leg_runs(work: &Work, train: &Train, leg: &Leg, said: &mut Said) {
    let workflows = work.config.cancel_after_merge(&leg.repo);
    if leg.mr == 0 || leg.head.is_empty() || leg.landed || workflows.is_empty() {
        return;
    }
    let which = format!(
        "{} at {}",
        MrRef::new(&leg.repo, leg.mr).link(),
        short(&leg.head)
    );
    for workflow in workflows {
        let runs = match work.reader.mr_runs(&leg.repo, leg.mr, &leg.head, workflow) {
            Ok(runs) => runs,
            Err(e) => {
                said.train(
                    Tone::Warn,
                    format!(
                        "{}: the CI runs of {workflow} of {which} are not cancelled: they \
                         cannot be listed: {e:#}",
                        train.label()
                    ),
                );
                continue;
            }
        };
        for run in runs.iter().filter(|r| !r.finished()) {
            match work.writer.cancel_run(&leg.repo, run.id) {
                Ok(()) => said.train(
                    Tone::Plain,
                    format!(
                        "{}: CI run {} ({}) of {which} is cancelled",
                        train.label(),
                        run.id,
                        run.workflow
                    ),
                ),
                Err(e) => said.train(
                    Tone::Warn,
                    format!(
                        "{}: CI run {} ({}) of {which} is not cancelled: {e:#}",
                        train.label(),
                        run.id,
                        run.workflow
                    ),
                ),
            }
        }
    }
}

/// Whether the commit `rev` has a `swl.toml`.
fn has_manifest(src: &Path, rev: &str) -> bool {
    git_ok(src, &["cat-file", "-e", &format!("{rev}:{MANIFEST_FILE}")]).is_some()
}

/// Sets whether `leg`'s head needs CI: [`LegCi::NothingToTest`] when it
/// has its base's tree; else [`LegCi::Pending`], with [`Leg::rider_ci`]
/// when it has its lone rider's tree, which that rider's own CI tests.
fn tested(src: &Path, leg: &mut Leg) -> Result<()> {
    let tree = |rev: &str| git(src, &["rev-parse", &format!("{rev}^{{tree}}")]);
    let head = tree(&leg.head)?;
    leg.rider_ci = false;
    leg.ci = match head == tree(&leg.base)? {
        true => LegCi::NothingToTest,
        false => LegCi::Pending,
    };
    if let (LegCi::Pending, [r]) = (leg.ci, leg.riders.as_slice()) {
        leg.rider_ci = tree(&r.head)? == head;
    }
    Ok(())
}

/// Makes `leg`'s closing commit on its merges, in a scratch worktree of
/// its repo's source: `flake.lock` relocked as [`bump::relock`] does (the
/// moves of [`bump::train_moves`] and [`bump::train_next_moves`]),
/// `swl.toml` deleted; its head set, and whether it needs CI.
fn close(work: &Work, repos: &Repos, train: &Train, leg: &mut Leg) -> Result<()> {
    let src = &repos.base(&leg.repo)?.src;
    let scratch = Scratch::new(src, &leg.repo, &leg.merged)?;
    let dir = &scratch.dir;
    let mut said = Vec::new();
    let mut body = Vec::new();
    if let Some(rev) = &leg.relock_provider {
        let lock = crate::check::lock_at(dir, "HEAD")?.context("no flake.lock to relock")?;
        let zw = repos.base(ZWANENZANG_REPO)?;
        let moves = bump::provider_moves(work.config, &lock, rev, &zw.branch, &zw.src);
        if !moves.is_empty() {
            let names: Vec<&str> = moves.iter().map(|(n, _, _)| n.as_str()).collect();
            let relocked = format!("{} to {}", names.join(", "), short(rev));
            let nix = Nix::find()?;
            let bytes = bump::relock(&nix, dir, &lock, &moves)
                .with_context(|| format!("relocking {}", leg.repo))?;
            std::fs::write(dir.join("flake.lock"), bytes).context("writing flake.lock")?;
            git(dir, &["add", "flake.lock"])?;
            said.push(format!("relock {relocked}"));
            body.push(format!(
                "{rev} is the head of {} in {}, which lands before it.",
                branch(ZWANENZANG_REPO),
                train.label()
            ));
        }
    }
    if let (true, Some(promotion)) = (leg.relocks(), &repos.promotion) {
        let lock = crate::check::lock_at(dir, "HEAD")?.context("no flake.lock to relock")?;
        let common_src = &repos.base(COMMON_REPO)?.src;
        let mut moves = match &leg.relock {
            Some(rev) => bump::train_moves(work.config, &lock, rev, &promotion.branch, common_src)?,
            None => Vec::new(),
        };
        let mut relocked = Vec::new();
        if let (Some(rev), false) = (&leg.relock, moves.is_empty()) {
            let names: Vec<&str> = moves.iter().map(|(n, _, _)| n.as_str()).collect();
            relocked.push(format!("{} to {}", names.join(", "), short(rev)));
            body.push(format!(
                "{rev} is the head of {} in {}, which lands with it.",
                branch(COMMON_REPO),
                train.label()
            ));
        }
        if !leg.relock_next.is_empty() {
            let heads = train.experiment_heads();
            for (input, locked, rev) in
                bump::train_next_moves(work.config, &lock, &heads, common_src)?
            {
                let declared = bump::locked_branch(work.config, &lock, &input);
                let Some(e) = train
                    .experiments
                    .iter()
                    .find(|e| Some(&e.branch) == declared.as_ref())
                else {
                    continue;
                };
                relocked.push(format!("{input} to {}", short(&rev)));
                body.push(format!(
                    "{rev} is the head of {}: {} level with it, which lands with it.",
                    experiment_branch(&e.branch),
                    e.branch
                ));
                moves.push((input, locked, rev));
            }
        }
        if !moves.is_empty() {
            let nix = Nix::find()?;
            let bytes = bump::relock(&nix, dir, &lock, &moves)
                .with_context(|| format!("relocking {}", leg.repo))?;
            std::fs::write(dir.join("flake.lock"), bytes).context("writing flake.lock")?;
            git(dir, &["add", "flake.lock"])?;
            said.push(format!("relock {}", relocked.join(", ")));
        }
    }
    if leg.drops_manifest {
        git(dir, &["rm", "--quiet", MANIFEST_FILE])?;
        said.push(format!("remove {MANIFEST_FILE}"));
    }
    if said.is_empty() {
        leg.head = leg.merged.clone();
        tested(src, leg)?;
        return Ok(());
    }
    let subject = format!("swl: {}: {}", train.label(), said.join("; "));
    let body = match body.is_empty() {
        false => body.join("\n"),
        true => format!("The merges of {} brought {MANIFEST_FILE}.", train.label()),
    };
    git(
        dir,
        &[
            "commit",
            "--quiet",
            "--no-verify",
            "-m",
            &subject,
            "-m",
            &body,
        ],
    )?;
    leg.head = git(dir, &["rev-parse", "HEAD"])?;
    tested(src, leg)?;
    Ok(())
}

/// Finishes the train's legs: common's pushed first, as [`branch`], which
/// carries common's head (to its mirror too) also when it has nothing to
/// test or its CI is its MR's own, once a consumer's closing commit
/// relocks to it; each consumer's
/// closing commit made once the declared sources (common's mirror) have
/// that head; then each leg that needs CI pushed, its MR found or opened
/// and its body set. Waits (for nobody) while a mirror lacks the head, or
/// while common's leg waits for zwanenzang's ([`provider_lacks`]).
fn finish(work: &Work, repos: &Repos, line: &mut Line, said: &mut Said) -> Result<bool> {
    let mut train = line.train.clone().context("no train to finish")?;
    if let Some(common) = train.leg(COMMON_REPO).filter(|l| l.ci == LegCi::Unbuilt) {
        let why = provider_lacks(work, repos, common)?
            .unwrap_or_else(|| format!("{ZWANENZANG_REPO}'s leg on its declared source"));
        let message = format!("waits for {why}");
        if train.message != message {
            said.train(Tone::Plain, format!("{}: {message}", train.label()));
        }
        train.message = message;
        line.train = Some(train);
        return Ok(false);
    }
    let mut pushed = Vec::new();
    let common = train
        .legs
        .iter()
        .position(|l| l.repo == COMMON_REPO)
        .context("the train has no leg of common")?;
    if train.legs[common].train_ci() && train.legs[common].mr == 0 {
        pushed.push(push_leg(work, repos, &mut train, common)?);
    }
    let unbuilt: Vec<usize> = (0..train.legs.len())
        .filter(|&i| train.legs[i].ci == LegCi::Unbuilt)
        .collect();
    if unbuilt.iter().any(|&i| train.legs[i].relocks()) {
        let base = repos.base(COMMON_REPO)?;
        let mut refspecs = Vec::new();
        if !train.legs[common].train_ci() {
            refspecs.push(format!(
                "+{}:refs/heads/{}",
                train.common_head,
                branch(COMMON_REPO)
            ));
        }
        for e in &train.experiments {
            refspecs.push(format!(
                "+{}:refs/heads/{}",
                e.head,
                experiment_branch(&e.branch)
            ));
        }
        if !refspecs.is_empty() {
            let mut args = vec!["push", "--quiet", base.remote.as_str()];
            args.extend(refspecs.iter().map(String::as_str));
            git(&base.src, &args)
                .with_context(|| format!("pushing {}'s legs of {}", COMMON_REPO, train.label()))?;
        }
        if let Some(why) = mirror_lacks(repos, &train) {
            let message = format!("waits for {why}");
            if train.message != message {
                said.train(Tone::Plain, format!("{}: {message}", train.label()));
            }
            train.message = message;
            line.train = Some(train);
            return Ok(!pushed.is_empty());
        }
    }
    for i in unbuilt {
        let mut leg = train.legs[i].clone();
        close(work, repos, &train, &mut leg)?;
        train.legs[i] = leg;
    }
    for i in 0..train.legs.len() {
        if train.legs[i].train_ci() && train.legs[i].mr == 0 {
            pushed.push(push_leg(work, repos, &mut train, i)?);
        }
    }
    let testing: Vec<String> = train
        .legs
        .iter()
        .filter(|l| l.ci == LegCi::Pending)
        .map(Leg::ci_name)
        .collect();
    train.message = match testing.is_empty() {
        true => "nothing to test".to_string(),
        false => format!("CI pending in {}", testing.join(", ")),
    };
    let quiet: Vec<&str> = train
        .legs
        .iter()
        .filter(|l| l.ci == LegCi::NothingToTest)
        .map(|l| l.repo.as_str())
        .collect();
    let mut text = format!(
        "{} built: common at {}: {}",
        train.label(),
        short(&train.common_head),
        train.names()
    );
    if !pushed.is_empty() {
        text.push_str(&format!("; its CI runs in {}", pushed.join(", ")));
    }
    if !quiet.is_empty() {
        text.push_str(&format!("; nothing to test in {}", quiet.join(", ")));
    }
    let levelled: Vec<String> = train
        .experiments
        .iter()
        .map(|e| format!("{} at {}", e.branch, short(&e.head)))
        .collect();
    if !levelled.is_empty() {
        text.push_str(&format!(
            "; experiments levelled, without a CI gate: {}",
            levelled.join(", ")
        ));
    }
    let own: Vec<String> = train
        .legs
        .iter()
        .filter(|l| l.rider_ci)
        .map(Leg::ci_name)
        .collect();
    if !own.is_empty() {
        text.push_str(&format!(
            "; no train CI for {}, its own CI tested that tree",
            own.join(", ")
        ));
    }
    said.train(Tone::Plain, text);
    line.train = Some(train);
    Ok(true)
}

/// Pushes the leg `i` of `train` as [`branch`] and finds or opens its MR,
/// setting its body; what the log says of it: its MR and head.
fn push_leg(work: &Work, repos: &Repos, train: &mut Train, i: usize) -> Result<String> {
    let repo = train.legs[i].repo.clone();
    let base = repos.base(&repo)?;
    let refspec = format!("+{}:refs/heads/{}", train.legs[i].head, branch(&repo));
    git(&base.src, &["push", "--quiet", &base.remote, &refspec])
        .with_context(|| format!("pushing {}", branch(&repo)))?;
    let body = mr_body(train, &train.legs[i], &base.branch);
    train.legs[i].mr = train_mr(work, &repo, &base.branch, &body)?;
    Ok(format!(
        "{} at {}",
        MrRef::new(&repo, train.legs[i].mr).link(),
        short(&train.legs[i].head)
    ))
}

/// What a declared source of common (its mirror) lacks of the train's
/// common head, or of an experiment leg's head, which a consumer's closing
/// commit relocks to: common's leg ([`branch`]) or the experiment's
/// ([`experiment_branch`]) at that head exactly, as `swl check` wants it (a
/// tip that has it, left by an earlier train, is not it): `<url> to have
/// <rev>`; `None` when each has it.
fn mirror_lacks(repos: &Repos, train: &Train) -> Option<String> {
    let promotion = repos.promotion.as_ref()?;
    let mut wanted: Vec<(&BTreeSet<String>, &str, String)> =
        vec![(&promotion.mirrors, &train.common_head, branch(COMMON_REPO))];
    for e in &train.experiments {
        wanted.push((&e.mirrors, &e.head, experiment_branch(&e.branch)));
    }
    wanted.into_iter().find_map(|(mirrors, rev, on)| {
        let refname = format!("refs/heads/{on}");
        mirrors.iter().find_map(|url| {
            let tip = ancestry::remote_head(url, &refname);
            (tip.as_deref() != Ok(rev)).then(|| format!("{url} to have {} on {on}", short(rev)))
        })
    })
}

/// Pushes `rev`, the head of zwanenzang's leg in `train`, as its
/// [`branch`], which common's closing commit relocks to and `swl check`
/// reads; also when that leg has no CI of its own.
fn push_provider_leg(repos: &Repos, train: &Train, rev: &str) -> Result<()> {
    let base = repos.base(ZWANENZANG_REPO)?;
    let refspec = format!("+{rev}:refs/heads/{}", branch(ZWANENZANG_REPO));
    git(&base.src, &["push", "--quiet", &base.remote, &refspec])
        .with_context(|| format!("pushing {}'s leg of {}", ZWANENZANG_REPO, train.label()))?;
    Ok(())
}

/// What a declared source of zwanenzang in common's lock (its mirror)
/// lacks of the head of zwanenzang's leg, which `common`, common's leg,
/// relocks to: that leg's [`branch`] at that head exactly, `<url> to have
/// <rev> on swl-train/zwanenzang`; `None` when each has it, or common's
/// leg relocks no zwanenzang.
fn provider_lacks(work: &Work, repos: &Repos, common: &Leg) -> Result<Option<String>> {
    let Some(rev) = &common.relock_provider else {
        return Ok(None);
    };
    let src = &repos.base(COMMON_REPO)?.src;
    let Some(lock) = crate::check::lock_at(src, &common.merged)? else {
        return Ok(None);
    };
    let zw = repos.base(ZWANENZANG_REPO)?;
    let on = branch(ZWANENZANG_REPO);
    let refname = format!("refs/heads/{on}");
    Ok(bump::provider_sources(work.config, &lock, &zw.branch)
        .into_iter()
        .find_map(|url| {
            let tip = ancestry::remote_head(&url, &refname);
            (tip.as_deref() != Ok(rev.as_str()))
                .then(|| format!("{url} to have {} on {on}", short(rev)))
        }))
}

/// Whether the `change` boards the train whose legs' heads so far are
/// `heads` (their bases' tips without), after `riders`: each MR read (and
/// for a workspace, found by its status), with its own CI, its
/// workspace's publish, the common MRs its `swl.toml` names, and its
/// merge onto its leg. Common's MRs merge first, then the others.
fn board(
    work: &Work,
    repos: &Repos,
    change: &[Entry],
    heads: &BTreeMap<String, String>,
    riders: &BTreeMap<String, Vec<Rider>>,
) -> Result<Boarding> {
    // (repo, number, entry), consumers' then common's, each once.
    let mut mrs: Vec<(String, u64, String)> = Vec::new();
    for e in change {
        let (repo, number, workspace) = match &e.target {
            EntryTarget::Mr { from, workspace } => {
                let (repo, n) = start::parse_from(from)?;
                (repo, n, workspace.clone())
            }
            EntryTarget::Workspace { path } => {
                let rows = status_rows(work, path)?;
                if let Some(why) = status::landing_hold(&rows) {
                    return Ok(left_out(why));
                }
                if let Some(why) = waits_for_publish(&rows) {
                    return Ok(left_out(format!("{}: {why}", e.name)));
                }
                for repo in &e.consumers {
                    let row = rows.iter().find(|r| r.name == *repo && r.follows.is_none());
                    match row.and_then(|r| r.mr_read()) {
                        Some((n, _)) => mrs.push((repo.clone(), n, e.name.clone())),
                        None => {
                            return Ok(left_out(format!(
                                "{repo} has no MR: swl publish {repo}, then swl land it again"
                            )));
                        }
                    }
                }
                continue;
            }
            EntryTarget::Bump { .. } => bail!("the bump boards no train"),
        };
        let workspace = match workspace {
            Some(w) => Some(w),
            None => {
                let info = work.reader.pr(&repo, number)?;
                info.and_then(|i| {
                    workspace_location::for_land_from(work.config, work.cwd, i.branch(), None)
                        .ok()
                        .filter(|w| w.is_dir())
                })
            }
        };
        if let Some(dir) = workspace {
            let rows = status_rows(work, &dir)?;
            if let Some(why) = status::landing_hold(&rows) {
                return Ok(left_out(why));
            }
            if let Some(why) = waits_for_publish(&rows) {
                return Ok(left_out(why));
            }
        }
        mrs.push((repo, number, e.name.clone()));
    }
    let mut read: Vec<(String, PrInfo, String)> = Vec::new();
    let mut i = 0;
    while i < mrs.len() {
        let (repo, number, entry) = mrs[i].clone();
        i += 1;
        if read
            .iter()
            .any(|(r, info, _)| *r == repo && info.number == number)
        {
            continue;
        }
        let base = repos.base(&repo)?;
        let info = match usable(work, &repo, number, base)? {
            Ok(info) => info,
            Err(why) => return Ok(left_out(why)),
        };
        if let PrState::Open = info.state {
            base.fetch_head(&repo, number, &info.head_sha)?;
            if let Some(why) =
                land::next_forks_hold(work.config, Some(&base.src), &repo, number, &info.head_sha)?
            {
                return Ok(left_out(why));
            }
            let which = mr_name(&repo, number);
            let manifest = manifest_of(&base.src, &info.head_sha)?;
            if let Some(why) = manifest.nested_refusal() {
                return Ok(left_out(format!("{which}: {why}")));
            }
            // A consumer's MR names common's; common's names zwanenzang's.
            let provider = match repo.as_str() {
                ZWANENZANG_REPO => None,
                COMMON_REPO => Some(ZWANENZANG_REPO),
                _ => Some(COMMON_REPO),
            };
            for (_, named) in manifest.inputs {
                let mr = format!("{}#{}", named.repo, named.mr);
                if Some(named.repo.as_str()) != provider {
                    return Ok(left_out(format!(
                        "{which}: its {MANIFEST_FILE} names {mr}, which no train lands with it: \
                         swl land it again, to land it on its own"
                    )));
                }
                // Aboard already, with a change before this one.
                if riders
                    .get(&named.repo)
                    .is_some_and(|rs| rs.iter().any(|r| r.mr == named.mr))
                {
                    continue;
                }
                let entry = change
                    .iter()
                    .find(|e| e.own.as_deref() == Some(mr.as_str()))
                    .map_or(entry.clone(), |e| e.name.clone());
                mrs.push((named.repo, named.mr, entry));
            }
        }
        read.push((repo, info, entry));
    }
    let open: Vec<&(String, PrInfo, String)> = read
        .iter()
        .filter(|(_, info, _)| info.state == PrState::Open)
        .collect();
    if open.is_empty() {
        let merged: Vec<String> = read
            .iter()
            .map(|(repo, info, _)| {
                let at = match &info.state {
                    PrState::Merged { merge_commit } => short(merge_commit).to_string(),
                    _ => String::new(),
                };
                format!("{} as {at}", mr_name(repo, info.number))
            })
            .collect();
        return Ok(Boarding::Landed(format!(
            "merged already: {}",
            merged.join(", ")
        )));
    }
    // Zwanenzang's MRs merge first, then common's, then the others.
    let mut ordered = open.clone();
    ordered.sort_by_key(|(repo, _, _)| match repo.as_str() {
        ZWANENZANG_REPO => 0,
        COMMON_REPO => 1,
        _ => 2,
    });
    let mut moved: BTreeMap<String, String> = BTreeMap::new();
    let mut boarded: Vec<(String, Rider)> = Vec::new();
    let mut wip: BTreeSet<(String, u64)> = BTreeSet::new();
    for (repo, info, entry) in ordered {
        // A `WIP:` draft merges, and rides, under the title it gets as it
        // boards.
        let title = ready_title(&info.title).trim().to_string();
        if info.draft {
            wip.insert((repo.clone(), info.number));
        }
        let base = repos.base(repo)?;
        let head = moved
            .get(repo)
            .or_else(|| heads.get(repo))
            .cloned()
            .unwrap_or_else(|| base.tip.clone());
        let which = mr_name(repo, info.number);
        let new_head = match bump::is_ancestor(&base.src, &info.head_sha, &head) {
            true => head,
            false => match merge_tree(&base.src, &head, &info.head_sha)? {
                Some(tree) => {
                    let mr = MrRef::new(repo, info.number);
                    let subject = format!("Merge {which}: {title}");
                    commit_tree(
                        &base.src,
                        &tree,
                        &head,
                        &info.head_sha,
                        &[&subject, &mr.url()],
                    )?
                }
                None => {
                    let mut ahead: Vec<Rider> = riders.get(repo).cloned().unwrap_or_default();
                    ahead.extend(
                        boarded
                            .iter()
                            .filter(|(r, _)| r == repo)
                            .map(|(_, r)| r.clone()),
                    );
                    let with = conflicts_with(base, repo, &ahead, &info.head_sha)?;
                    return Ok(left_out(format!(
                        "{which} conflicts with {with}: merge or rebase it so that it does not, \
                         then swl land it again"
                    )));
                }
            },
        };
        moved.insert(repo.clone(), new_head);
        boarded.push((
            repo.clone(),
            Rider {
                entry: entry.clone(),
                mr: info.number,
                head: info.head_sha.clone(),
                branch: info.branch().to_string(),
                title,
                done: false,
            },
        ));
    }
    Ok(Boarding::Boards {
        heads: moved,
        riders: boarded,
        wip,
    })
}

/// The MR `number` of `repo` read, when it may board the train on `base`:
/// open, ready or a draft with a `WIP:` title ([`has_wip_title`]), into
/// the base, its own CI not failing; or merged, which boards nothing. Why
/// not, for the change's stop.
fn usable(
    work: &Work,
    repo: &str,
    number: u64,
    base: &FetchedBase,
) -> Result<Result<PrInfo, String>> {
    let which = mr_name(repo, number);
    let Some(info) = work.reader.pr(repo, number)? else {
        return Ok(Err(format!("{which}: {}", work.reader.not_found())));
    };
    if let Some(why) = info.landing_hold(&which) {
        return Ok(Err(why));
    }
    match &info.state {
        PrState::Merged { .. } => return Ok(Ok(info)),
        PrState::ClosedUnmerged => {
            return Ok(Err(format!(
                "{which} is closed without merging: reopen it, then swl land it again"
            )));
        }
        PrState::Open => {}
    }
    if info.base_ref.as_deref() != Some(base.branch.as_str()) {
        return Ok(Err(format!(
            "{which} merges into {}, not {}: a train lands into {} only",
            info.base_ref
                .as_deref()
                .unwrap_or("a branch the forge does not name"),
            base.branch,
            base.branch
        )));
    }
    if info.draft && !has_wip_title(&info) {
        return Ok(Err(format!(
            "{which} is a draft: mark it ready, then swl land it again"
        )));
    }
    if let Some(CiState::Failing(s)) = work.reader.commit_status(repo, &info.head_sha)? {
        return Ok(Err(format!(
            "{which}: its CI is failing ({s}): fix it, then swl land it again"
        )));
    }
    Ok(Ok(info))
}

/// The `swl.toml` at `rev`; an empty one without one.
fn manifest_of(src: &Path, rev: &str) -> Result<Manifest> {
    if !has_manifest(src, rev) {
        return Ok(Manifest::default());
    }
    let text = git(src, &["show", &format!("{rev}:{MANIFEST_FILE}")])?;
    Manifest::parse(&text).with_context(|| format!("{MANIFEST_FILE} at {}", short(rev)))
}

/// The entries of the `swl.toml` at `rev`, by input path; none without one.
fn manifest_at(src: &Path, rev: &str) -> Result<Vec<(String, crate::manifest::Entry)>> {
    Ok(manifest_of(src, rev)?.inputs.into_iter().collect())
}

/// The rows of `swl status` of the workspace at `dir`.
fn status_rows(work: &Work, dir: &Path) -> Result<Vec<status::Row>> {
    let ws = Workspace::scan(dir)?;
    status::collect(&ws, work.config, work.reader, &Fetcher::new(true))
}

/// Why the change of `rows` waits for a publish: the first row whose next
/// step is `swl publish`.
fn waits_for_publish(rows: &[status::Row]) -> Option<String> {
    rows.iter()
        .find(|r| r.verdict.next.contains("swl publish"))
        .map(|r| {
            format!(
                "waits for a publish ({}: {}), then swl land it again",
                r.name, r.verdict.next
            )
        })
}

/// What the MR at `head` conflicts with, onto the leg of `repo` with
/// `riders` on `base`: the base branch, else the first rider that it
/// conflicts with alone on the base, else the riders together.
fn conflicts_with(base: &FetchedBase, repo: &str, riders: &[Rider], head: &str) -> Result<String> {
    let src = &base.src;
    if merge_tree(src, &base.tip, head)?.is_none() {
        return Ok(base.branch.clone());
    }
    for r in riders {
        let Some(tree) = merge_tree(src, &base.tip, &r.head)? else {
            continue;
        };
        let alone = commit_tree(src, &tree, &base.tip, &r.head, &["probe"])?;
        if merge_tree(src, &alone, head)?.is_none() {
            let which = mr_name(repo, r.mr);
            return Ok(format!("{which}, ahead of it in the train"));
        }
    }
    let names: Vec<String> = riders.iter().map(|r| mr_name(repo, r.mr)).collect();
    Ok(format!("{} together", names.join(", ")))
}

/// The tree of merging `theirs` into `ours` in the repo at `dir`; `None`
/// when they conflict. A conflict in `swl.toml` alone (two MRs that each
/// add one) is none: the tree has no `swl.toml`, which the closing commit
/// deletes anyway. `tools/swl/version.nix` merges with swl's driver, by
/// the `.gitattributes` of `ours` (the source is bare).
fn merge_tree(dir: &Path, ours: &str, theirs: &str) -> Result<Option<String>> {
    let mut cmd = crate::git::command();
    cmd.arg("-C").arg(dir);
    cmd.args(crate::merge_driver::git_args_with_attr_source(ours)?);
    cmd.args([
        "merge-tree",
        "--write-tree",
        "--no-messages",
        "--name-only",
        ours,
        theirs,
    ]);
    let out = crate::logging::output(&mut cmd).context("running git merge-tree")?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines();
    let tree = lines.next().map(str::to_string);
    match out.status.code() {
        Some(0) => Ok(tree),
        Some(1) => {
            let conflicted: BTreeSet<&str> = lines.take_while(|l| !l.is_empty()).collect();
            match (tree, conflicted.iter().all(|f| *f == MANIFEST_FILE)) {
                (Some(tree), true) => without_manifest(dir, &tree).map(Some),
                _ => Ok(None),
            }
        }
        _ => bail!(
            "git -C {} merge-tree {ours} {theirs} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

/// The tree `tree` without its `swl.toml`, written in the repo at `dir`
/// (a source, bare) through a scratch index and work tree, which nothing
/// is checked out into.
fn without_manifest(dir: &Path, tree: &str) -> Result<String> {
    let tmp = TempDir::new("swl-train-index")?;
    let index = tmp.path().join("index");
    let run = |args: &[&str]| -> Result<String> {
        let mut cmd = crate::git::command();
        cmd.env("GIT_INDEX_FILE", &index)
            .env("GIT_WORK_TREE", tmp.path())
            .arg("-C")
            .arg(dir)
            .args(args);
        let out = crate::logging::output(&mut cmd).context("running git")?;
        if !out.status.success() {
            bail!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    run(&["read-tree", tree])?;
    run(&["update-index", "--force-remove", MANIFEST_FILE])?;
    run(&["write-tree"])
}

/// A merge commit of `tree` with the parents `first` and `second`, its
/// message the paragraphs `message`.
fn commit_tree(
    dir: &Path,
    tree: &str,
    first: &str,
    second: &str,
    message: &[&str],
) -> Result<String> {
    let mut args = vec!["commit-tree", tree, "-p", first, "-p", second];
    for m in message {
        args.extend(["-m", m]);
    }
    git(dir, &args)
}

/// The body of `leg`'s train MR.
fn mr_body(train: &Train, leg: &Leg, base_branch: &str) -> String {
    let mut out = format!(
        "swl's {}, in {}: {base_branch} at {}",
        train.label(),
        leg.repo,
        short(&leg.base)
    );
    if leg.riders.is_empty() {
        out.push_str(", no MR merged.\n\n");
    } else {
        out.push_str(", then a merge of each MR, in this order:\n\n");
        for r in &leg.riders {
            let mr = MrRef::new(&leg.repo, r.mr);
            let name = mr_name(&leg.repo, r.mr);
            out.push_str(&format!("- [{name}]({}): {}\n", mr.url(), r.title));
        }
        out.push('\n');
    }
    if leg.closes() {
        let mut does = Vec::new();
        if let Some(rev) = &leg.relock {
            does.push(format!(
                "relocks common to {}, the head of {}",
                short(rev),
                branch(COMMON_REPO)
            ));
        }
        for (input, rev) in &leg.relock_next {
            let leg_branch = train
                .experiments
                .iter()
                .find(|e| e.head == *rev)
                .map_or_else(String::new, |e| {
                    format!(", the head of {}", experiment_branch(&e.branch))
                });
            does.push(format!("relocks {input} to {}{leg_branch}", short(rev)));
        }
        if let Some(rev) = &leg.relock_provider {
            does.push(format!(
                "relocks {ZWANENZANG_REPO} to {}, the head of {}",
                short(rev),
                branch(ZWANENZANG_REPO)
            ));
        }
        if leg.drops_manifest {
            does.push(format!("deletes {MANIFEST_FILE}"));
        }
        out.push_str(&format!(
            "Then swl's closing commit {}.\n\n",
            does.join(" and ")
        ));
    }
    let others: Vec<String> = train
        .legs
        .iter()
        .filter(|l| l.repo != leg.repo)
        .map(|l| l.repo.clone())
        .collect();
    out.push_str(&format!(
        "Its CI is one of the train's gates, beside {}: once every repo's is green, swl pushes \
         each {base_branch} to its train's head and marks each MR merged. swl force-pushes {} at \
         each build; do not merge this MR.\n",
        match others.is_empty() {
            true => "none".to_string(),
            false => others.join(", "),
        },
        branch(&leg.repo)
    ));
    out
}

/// The open train MR of `repo`, from [`branch`] into `base_branch`, with
/// `body`; opened as a draft when there is none. Found in the list of open
/// MRs: the forge's lookup by branch may answer an earlier train MR that
/// it marked merged once master reached its head.
fn train_mr(work: &Work, repo: &str, base_branch: &str, body: &str) -> Result<u64> {
    let head = branch(repo);
    if let Some(info) = work.reader.open_pr_from(repo, base_branch, &head)? {
        work.writer.set_body(repo, info.number, body)?;
        return Ok(info.number);
    }
    let info = work
        .writer
        .create_pr(repo, base_branch, &head, &mr_title(repo), body)
        .with_context(|| format!("opening the MR of {head}"))?;
    Ok(info.number)
}

/// Check again at the push boundary, including the train MRs themselves.
/// A partially landed train must stop as a unit: an unpushed leg may include
/// commits from a marked rider or depend on one in an already pushed leg.
fn train_hold(reader: &dyn PrReader, train: &Train) -> Result<Option<String>> {
    for leg in &train.legs {
        let mrs = leg
            .riders
            .iter()
            .map(|r| r.mr)
            .chain((leg.mr != 0).then_some(leg.mr));
        for n in mrs {
            if let Some(info) = reader.pr(&leg.repo, n)?
                && let Some(why) = info.landing_hold(&mr_name(&leg.repo, n))
            {
                return Ok(Some(why));
            }
        }
    }
    Ok(None)
}

/// How a rider ends as its leg lands.
enum RiderEnd {
    Landed,
    /// Parked so.
    Park(EntryState),
    /// Its head moved: queued again, for the next train.
    Requeue,
    /// The forge has not caught up: the next look goes on.
    Later,
}

/// Lands the green train: every leg's master fetched again, then common's
/// master and its promotion branch at common's head, in one atomic push;
/// then each other leg's master, fast-forward ([`land_leg`]); then each MR
/// of a landed leg marked merged, its train MR too, and each entry whose
/// MRs all are leaves the queue. A master that moved before common's push
/// makes the train stale, nothing pushed; a refused push parks its changes
/// for the owner. Goes on at the next
/// look while a leg is rolled forward or the forge lags.
fn land(work: &Work, repos: &mut Repos, line: &mut Line, said: &mut Said) -> Result<bool> {
    let mut train = line.train.clone().context("no train to land")?;
    if !train.landing {
        for leg in &train.legs {
            let now = FetchedBase::fetch(work.config, &leg.repo)?;
            if now.tip != leg.base {
                line.stale = Some(format!(
                    "{} of {} moved to {} before the train landed",
                    now.branch,
                    leg.repo,
                    short(&now.tip)
                ));
                return Ok(true);
            }
            repos.bases.insert(leg.repo.clone(), now);
        }
        let common = repos.base(COMMON_REPO)?;
        for e in &train.experiments {
            let tip = experiment_tip(common, &e.branch);
            if tip.as_deref() != Some(e.base.as_str()) {
                line.stale = Some(format!(
                    "experiment {} of {COMMON_REPO} moved to {} before the train landed",
                    e.branch,
                    tip.as_deref().map_or("nothing", short)
                ));
                return Ok(true);
            }
        }
    }
    if let Some(reason) = train_hold(work.reader, &train)? {
        let state = EntryState::Stopped {
            waits: Stopper::Anyone,
            reason,
        };
        said.train(Tone::Warn, state.text());
        line.park(&train.entries(), &train.label(), state);
        line.train = None;
        return Ok(true);
    }
    if !train.landing {
        let pushed = match land_provider(repos, &train, said)? {
            Ok(()) => land_common(repos, &train, said)?,
            Err(e) => Err(e),
        };
        match pushed {
            Ok(()) => {}
            Err(Pushed::Moved(why)) => {
                line.stale = Some(why);
                return Ok(true);
            }
            Err(Pushed::Refused(reason)) => {
                let state = EntryState::Stopped {
                    waits: Stopper::Owner,
                    reason: format!("{reason}; only the owner may push to it"),
                };
                said.train(Tone::Owner, state.text());
                line.park(&train.entries(), &train.label(), state);
                line.train = None;
                return Ok(true);
            }
        }
        train.landing = true;
        train.pushed_at = Some(super::log::now_secs());
        for leg in train
            .legs
            .iter_mut()
            .filter(|l| l.repo == COMMON_REPO || l.repo == ZWANENZANG_REPO)
        {
            leg.landed = true;
        }
        for e in &mut train.experiments {
            e.landed = true;
        }
        line.train = Some(train.clone());
    }
    let mut moved = false;
    let mut i = 0;
    while i < train.legs.len() {
        if train.legs[i].landed {
            i += 1;
            continue;
        }
        let base = repos.base(&train.legs[i].repo)?;
        let mut leg = train.legs[i].clone();
        match land_leg(work, repos, &train, &mut leg, base, said)? {
            LegEnd::Landed(leg) | LegEnd::Waits(leg) => {
                if leg.landed {
                    moved = true;
                    train.pushed_at = Some(super::log::now_secs());
                }
                train.legs[i] = leg;
                i += 1;
            }
            LegEnd::Park(reason) => {
                let leg = train.legs.remove(i);
                let entries: BTreeSet<String> =
                    leg.riders.iter().map(|r| r.entry.clone()).collect();
                let names: Vec<String> = train
                    .changes
                    .iter()
                    .filter(|c| c.iter().any(|n| entries.contains(n)))
                    .flatten()
                    .cloned()
                    .collect();
                let state = EntryState::Stopped {
                    waits: Stopper::Owner,
                    reason,
                };
                said.train(Tone::Owner, format!("{}: {}", leg.repo, state.text()));
                train
                    .changes
                    .retain(|c| !c.iter().any(|n| names.contains(n)));
                // The MRs of the legs that landed are on their master: they
                // are still marked merged.
                for l in train.legs.iter_mut().filter(|l| !l.landed) {
                    l.riders.retain(|r| !names.contains(&r.entry));
                }
                line.park(&names, &train.label(), state);
                moved = true;
            }
        }
    }
    let waiting: Vec<String> = train
        .legs
        .iter()
        .filter(|l| !l.landed)
        .map(|l| l.repo.clone())
        .collect();
    train.message = match waiting.is_empty() {
        true => "landing: its MRs are marked merged".to_string(),
        false => format!(
            "landing: CI pending in {}, rolled forward",
            waiting.join(", ")
        ),
    };
    line.train = Some(train.clone());
    let later = mark_riders(work, repos, line, &mut train, said)?;
    line.train = Some(train.clone());
    if !waiting.is_empty() || later {
        if later {
            train.message = "landing: the forge has not marked every MR merged yet".to_string();
            line.train = Some(train);
        }
        return Ok(moved);
    }
    let now = super::log::now_secs();
    let landed = LandedTrain {
        number: train.number,
        repos: train.legs.iter().map(|l| l.repo.clone()).collect(),
        mrs: train.legs.iter().flat_map(Leg::names).collect(),
        began_at: train.began_at,
        pushed_at: train.pushed_at.unwrap_or(now),
        at: now,
    };
    said.train(
        Tone::Good,
        format!(
            "{} landed: common at {}, {} from its first build to the push of master",
            train.label(),
            short(&train.common_head),
            duration_text(Duration::from_secs(
                landed.pushed_at.saturating_sub(landed.began_at)
            ))
        ),
    );
    line.landed.push(landed);
    line.train = None;
    Ok(true)
}

/// Why a push did not land.
enum Pushed {
    /// The branch moved: built again.
    Moved(String),
    /// Refused, with the forge's words: for the owner.
    Refused(String),
}

/// Pushes zwanenzang's master to the head of its leg, fast-forward, when
/// it has one not there yet: before common's master, whose closing commit
/// locks that head, so that a train that stops between the two never
/// leaves common locking a rev that only `swl-train/zwanenzang` has.
fn land_provider(repos: &Repos, train: &Train, said: &mut Said) -> Result<Result<(), Pushed>> {
    let Some(leg) = train.leg(ZWANENZANG_REPO) else {
        return Ok(Ok(()));
    };
    let base = repos.base(ZWANENZANG_REPO)?;
    if leg.landed || base.tip == leg.head {
        return Ok(Ok(()));
    }
    said.train(
        Tone::Plain,
        format!(
            "push {ZWANENZANG_REPO}'s {} to {} (fast-forward), before common's",
            base.branch,
            short(&leg.head)
        ),
    );
    let refspec = format!("{}:refs/heads/{}", leg.head, base.branch);
    match git(&base.src, &["push", "--quiet", &base.remote, &refspec]) {
        Ok(_) => Ok(Ok(())),
        Err(e) => match push_rejection(&format!("{e:#}")) {
            Some(Rejection::Moved) => Ok(Err(Pushed::Moved(format!(
                "{ZWANENZANG_REPO}'s {} moved as it was pushed",
                base.branch
            )))),
            Some(Rejection::Refused(reason)) => Ok(Err(Pushed::Refused(format!(
                "pushing {ZWANENZANG_REPO}'s {} at {} was refused ({reason})",
                base.branch,
                train.label()
            )))),
            None => Err(e.context(format!("pushing {ZWANENZANG_REPO}"))),
        },
    }
}

/// Pushes common's master and its promotion branch to common's head, and
/// each levelled experiment's branch to its leg's head, in one atomic push,
/// each a fast-forward, when not there yet: the consumers' legs lock them
/// all, so they land together or not at all.
fn land_common(repos: &Repos, train: &Train, said: &mut Said) -> Result<Result<(), Pushed>> {
    let base = repos.base(COMMON_REPO)?;
    let rev = &train.common_head;
    let mut at_head = Vec::new();
    if base.tip != *rev {
        at_head.push(base.branch.clone());
    }
    if let Some(p) = &repos.promotion {
        let tracking = format!("refs/remotes/{}/{}", base.remote, p.branch);
        let refspec = format!("+refs/heads/{}:{tracking}", p.branch);
        git(&base.src, &["fetch", "--quiet", &base.remote, &refspec])
            .with_context(|| format!("fetching {} of {COMMON_REPO}", p.branch))?;
        let tip = git(&base.src, &["rev-parse", &tracking])?;
        if tip != *rev {
            if !bump::is_ancestor(&base.src, &tip, rev) {
                return Ok(Err(Pushed::Refused(format!(
                    "pushing common's master at {} was refused ({} at {} is not an ancestor of \
                     {}, so it cannot be fast-forwarded)",
                    train.label(),
                    p.branch,
                    short(&tip),
                    short(rev)
                ))));
            }
            at_head.push(p.branch.clone());
        }
    }
    let mut refspecs: Vec<String> = at_head
        .iter()
        .map(|b| format!("{rev}:refs/heads/{b}"))
        .collect();
    let mut names = Vec::new();
    if !at_head.is_empty() {
        names.push(format!("{} to {}", at_head.join(" and "), short(rev)));
    }
    for e in train.experiments.iter().filter(|e| e.head != e.base) {
        refspecs.push(format!("{}:refs/heads/{}", e.head, e.branch));
        names.push(format!("{} to {}", e.branch, short(&e.head)));
    }
    if refspecs.is_empty() {
        return Ok(Ok(()));
    }
    said.train(
        Tone::Plain,
        format!(
            "push {}'s {} (atomic, fast-forward)",
            COMMON_REPO,
            names.join(", ")
        ),
    );
    let mut args = vec!["push", "--quiet", "--atomic", base.remote.as_str()];
    args.extend(refspecs.iter().map(String::as_str));
    match git(&base.src, &args) {
        Ok(_) => Ok(Ok(())),
        Err(e) => match push_rejection(&format!("{e:#}")) {
            Some(Rejection::Moved) => {
                let mut moved = at_head.clone();
                moved.extend(train.experiments.iter().map(|e| e.branch.clone()));
                Ok(Err(Pushed::Moved(format!(
                    "{COMMON_REPO}'s {} moved as it was pushed",
                    moved.join(" or ")
                ))))
            }
            Some(Rejection::Refused(reason)) => Ok(Err(Pushed::Refused(format!(
                "pushing common's master at {} was refused ({reason})",
                train.label()
            )))),
            None => Err(e.context(format!("pushing {COMMON_REPO}"))),
        },
    }
}

/// How a leg's landing went.
enum LegEnd {
    /// Its master is at its head.
    Landed(Leg),
    /// Rolled forward, or its CI pending again: the leg as it stands.
    Waits(Leg),
    /// It cannot land: why, for the owner.
    Park(String),
}

/// Lands `leg` of the landing `train`: its master pushed to its head,
/// fast-forward, unless there already. A master that moved rolls the leg
/// forward: rebuilt on it ([`roll_forward`]), its CI run again, then
/// pushed at a later look.
fn land_leg(
    work: &Work,
    repos: &Repos,
    train: &Train,
    leg: &mut Leg,
    base: &FetchedBase,
    said: &mut Said,
) -> Result<LegEnd> {
    if base.tip != leg.base && base.tip != leg.head {
        return roll_forward(work, repos, train, leg, base, said);
    }
    match leg.ci {
        LegCi::Pending => match work.reader.commit_status(&leg.repo, leg.ci_rev())? {
            Some(CiState::Green) => leg.ci = LegCi::Green,
            Some(CiState::Failing(s)) => {
                return Ok(LegEnd::Park(format!(
                    "{}'s CI is red ({s}) in {}, rebuilt on its master after common landed; \
                     fix it, then swl land it again",
                    leg.repo,
                    train.label()
                )));
            }
            _ => return Ok(LegEnd::Waits(leg.clone())),
        },
        LegCi::Unbuilt => return roll_forward(work, repos, train, leg, base, said),
        LegCi::Green | LegCi::NothingToTest => {}
    }
    if base.tip != leg.head {
        let refspec = format!("{}:refs/heads/{}", leg.head, base.branch);
        said.train(
            Tone::Plain,
            format!(
                "push {}'s {} to {} (fast-forward)",
                leg.repo,
                base.branch,
                short(&leg.head)
            ),
        );
        if let Err(e) = git(&base.src, &["push", "--quiet", &base.remote, &refspec]) {
            match push_rejection(&format!("{e:#}")) {
                Some(Rejection::Moved) => {
                    said.train(
                        Tone::Plain,
                        format!(
                            "{}'s {} moved as it was pushed: its leg is rolled forward",
                            leg.repo, base.branch
                        ),
                    );
                    let fresh = FetchedBase::fetch(work.config, &leg.repo)?;
                    return roll_forward(work, repos, train, leg, &fresh, said);
                }
                Some(Rejection::Refused(reason)) => {
                    return Ok(LegEnd::Park(format!(
                        "pushing {}'s {} to the head of {} was refused ({reason}); only the \
                         owner may push to it",
                        leg.repo,
                        base.branch,
                        train.label()
                    )));
                }
                None => return Err(e.context(format!("pushing {}", leg.repo))),
            }
        }
    }
    leg.landed = true;
    Ok(LegEnd::Landed(leg.clone()))
}

/// Rebuilds `leg` of the landing `train` on its master `base`, which moved
/// after common's push: its MRs merged again, its closing commit made
/// again, pushed, its CI pending. An MR that no longer merges parks the
/// leg's changes for the owner.
fn roll_forward(
    work: &Work,
    repos: &Repos,
    train: &Train,
    leg: &mut Leg,
    base: &FetchedBase,
    said: &mut Said,
) -> Result<LegEnd> {
    let old = leg.clone();
    let mut head = base.tip.clone();
    for r in &leg.riders {
        if bump::is_ancestor(&base.src, &r.head, &head) {
            continue;
        }
        let which = MrRef::new(&leg.repo, r.mr);
        let Some(tree) = merge_tree(&base.src, &head, &r.head)? else {
            return Ok(LegEnd::Park(format!(
                "{} conflicts with {}'s {} as it moved after common landed with {}: merge or \
                 rebase it, then swl land it again",
                mr_name(&leg.repo, r.mr),
                leg.repo,
                base.branch,
                train.label()
            )));
        };
        let subject = format!("Merge {}: {}", mr_name(&leg.repo, r.mr), r.title);
        head = commit_tree(&base.src, &tree, &head, &r.head, &[&subject, &which.url()])?;
    }
    leg.base = base.tip.clone();
    leg.merged = head.clone();
    leg.drops_manifest = has_manifest(&base.src, &head);
    leg.relock = match leg.relock.is_some() {
        true => Some(train.common_head.clone()),
        false => None,
    };
    if leg.closes() {
        close(work, repos, train, leg)?;
    } else {
        leg.head = head;
        tested(&base.src, leg)?;
    }
    if leg.train_ci() {
        let refspec = format!("+{}:refs/heads/{}", leg.head, branch(&leg.repo));
        git(&base.src, &["push", "--quiet", &base.remote, &refspec])
            .with_context(|| format!("pushing {}", branch(&leg.repo)))?;
        let body = mr_body(train, leg, &base.branch);
        leg.mr = train_mr(work, &leg.repo, &base.branch, &body)?;
    }
    if leg.head != old.head {
        cancel_leg_runs(work, train, &old, said);
    }
    said.train(
        Tone::Plain,
        format!(
            "{}: {}'s leg rolled forward onto {} at {}: its head {}",
            train.label(),
            leg.repo,
            base.branch,
            short(&base.tip),
            short(&leg.head)
        ),
    );
    Ok(LegEnd::Waits(leg.clone()))
}

/// Marks each MR of `train`'s landed legs merged ([`land_rider`]), and
/// each landed leg's train MR ([`mark_train_mr`]); an entry whose MRs all
/// are leaves the queue, its workspace removed. Whether the forge has not
/// caught up with one.
fn mark_riders(
    work: &Work,
    repos: &Repos,
    line: &mut Line,
    train: &mut Train,
    said: &mut Said,
) -> Result<bool> {
    let mut later = false;
    for li in 0..train.legs.len() {
        if !train.legs[li].landed {
            continue;
        }
        let repo = train.legs[li].repo.clone();
        let base = repos.base(&repo)?;
        for ri in 0..train.legs[li].riders.len() {
            let r = train.legs[li].riders[ri].clone();
            if r.done {
                continue;
            }
            let which = mr_name(&repo, r.mr);
            let (end, told) = captured(|| land_rider(work, &repo, train, &r, base));
            said.lines(&r.entry, told);
            match end? {
                RiderEnd::Landed => {
                    said.say(
                        &r.entry,
                        Tone::Good,
                        format!("{which} merged with {}", train.label()),
                    );
                }
                RiderEnd::Park(state) => {
                    said.say(&r.entry, Tone::Warn, format!("parked: {}", state.text()));
                    line.outcome(&r.entry, Outcome::Park(state));
                }
                RiderEnd::Requeue => line.outcome(&r.entry, Outcome::Requeue),
                RiderEnd::Later => {
                    later = true;
                    continue;
                }
            }
            train.legs[li].riders[ri].done = true;
            if entry_done(train, &r.entry) {
                landed_entry(work, line, train, &r.entry, said)?;
            }
        }
        let leg = &train.legs[li];
        if leg.mr != 0 && !leg.mr_done {
            match mark_train_mr(work, train, leg, base, said)? {
                true => train.legs[li].mr_done = true,
                false => later = true,
            }
        }
    }
    Ok(later)
}

/// Marks the train MR of the landed `leg` merged at the leg's head, which
/// its base branch has, as merged by hand; not as [`Lander::mark_merged`]
/// does, which deletes the branch: [`branch`] stays, for the next train.
/// One merged already (the forge may detect it on its own) is done; one
/// whose marking the forge refuses is closed, with a comment that says
/// why: the leg landed either way. One whose head the leg's head does not
/// have, as when [`roll_forward`] found nothing to test and pushed nothing,
/// is closed with a comment saying so, never marked merged: the forge
/// would mark it at any commit its base has. Whether it is done: not while
/// the forge does not find the head in the base yet, nor while it says the
/// MR is merged already but it reads back open.
fn mark_train_mr(
    work: &Work,
    train: &Train,
    leg: &Leg,
    base: &FetchedBase,
    said: &mut Said,
) -> Result<bool> {
    let (repo, number) = (leg.repo.as_str(), leg.mr);
    let which = mr_name(repo, number);
    let pr = || -> Result<PrInfo> {
        work.reader
            .pr(repo, number)?
            .with_context(|| format!("{which}: {}", work.reader.not_found()))
    };
    let state = || -> Result<PrState> { Ok(pr()?.state) };
    let merged = format!("{which}, the train MR, is merged");
    let info = pr()?;
    match info.state {
        PrState::Merged { .. } => {
            said.train(Tone::Good, merged);
            return Ok(true);
        }
        PrState::ClosedUnmerged => return Ok(true),
        PrState::Open => {}
    }
    let mr_head = info.head_sha;
    if !mr_head.is_empty()
        && mr_head != leg.head
        && !bump::is_ancestor(&base.src, &mr_head, &leg.head)
    {
        let body = format!(
            "Closed by `swl land`: {} rolled {repo}'s leg forward onto `{}`, which had moved, \
             and landed it at {}; this branch's head {mr_head} did not land.",
            train.label(),
            base.branch,
            leg.head
        );
        let why = format!(
            "{} landed its leg at {}, without its head {}",
            train.label(),
            short(&leg.head),
            short(&mr_head)
        );
        return close_train_mr(
            work,
            repo,
            number,
            &body,
            &why,
            "closed, not marked merged",
            said,
        );
    }
    let (why, conflict) = match work.writer.mark_merged(repo, number, &leg.head)? {
        MarkOutcome::Marked => {
            said.train(
                Tone::Good,
                format!(
                    "{merged} at {} ({repo}'s {} has it)",
                    short(&leg.head),
                    base.branch
                ),
            );
            return Ok(true);
        }
        MarkOutcome::Refused(why) => (why, false),
        MarkOutcome::Conflict(why) => (why, true),
        MarkOutcome::AlreadyMerged => ("the forge says it is already merged".into(), true),
    };
    // The forge may have marked it merged meanwhile, or it was closed.
    match state()? {
        PrState::Merged { .. } => {
            said.train(Tone::Good, merged);
            return Ok(true);
        }
        PrState::ClosedUnmerged => return Ok(true),
        PrState::Open if conflict => {
            tracing::debug!(
                target: "swl::lander",
                %which,
                %why,
                "the train MR reads back open; marked at the next look"
            );
            return Ok(false);
        }
        PrState::Open => {}
    }
    let body = format!(
        "Closed by `swl land`: {} landed this branch's head {} in `{}`, but marking this merge \
         request merged was refused ({why}).",
        train.label(),
        leg.head,
        base.branch
    );
    let why = format!("marking it merged was refused ({why})");
    let closed = format!("closed, as {} landed its head", train.label());
    close_train_mr(work, repo, number, &body, &why, &closed, said)
}

/// Closes the train MR `number` of `repo`, which is not to be marked
/// merged (`why`), with the comment `body`. Done either way: one the forge
/// does not let close is left open, for the next train.
fn close_train_mr(
    work: &Work,
    repo: &str,
    number: u64,
    body: &str,
    why: &str,
    closed: &str,
    said: &mut Said,
) -> Result<bool> {
    let which = mr_name(repo, number);
    work.writer.comment(repo, number, body)?;
    match work.writer.close_pr(repo, number)? {
        CloseOutcome::Closed => said.train(
            Tone::Warn,
            format!("{which}, the train MR: {why}; {closed}"),
        ),
        CloseOutcome::Refused(closing) => said.train(
            Tone::Warn,
            format!(
                "{which}, the train MR: {why}, and closing it was refused too ({closing}); left \
                 open, for the next train"
            ),
        ),
    }
    Ok(true)
}

/// Whether every MR of the entry `name` in `train` is marked merged.
fn entry_done(train: &Train, name: &str) -> bool {
    train
        .legs
        .iter()
        .flat_map(|l| &l.riders)
        .filter(|r| r.entry == name)
        .all(|r| r.done)
}

/// The entry `name` of `train` landed: it leaves the queue, its workspace
/// removed when clean ([`remove_workspace`]), unless parked meanwhile (as
/// the train landed, or by this look), its MRs of landed legs merged all
/// the same.
fn landed_entry(
    work: &Work,
    line: &mut Line,
    train: &Train,
    name: &str,
    said: &mut Said,
) -> Result<()> {
    let parked = !train.entries().iter().any(|n| n == name);
    if parked || line.outcomes.iter().any(|(n, _)| n == name) {
        return Ok(());
    }
    if let Some(e) = line.candidates.iter().find(|c| c.name == name).cloned() {
        let branch = train
            .legs
            .iter()
            .flat_map(|l| l.riders.iter().map(move |r| (l, r)))
            .find(|(l, r)| r.entry == name && e.own == Some(mr_name(&l.repo, r.mr)))
            .map(|(_, r)| r.branch.clone())
            .unwrap_or_default();
        let (removed, told) = captured(|| remove_workspace(work, &e, &branch));
        said.lines(name, told);
        removed?;
    }
    let queued = line
        .candidates
        .iter()
        .find(|c| c.name == name)
        .map(|c| {
            let took = super::log::now_secs().saturating_sub(c.queued_at);
            format!(
                ", {} after it was queued",
                duration_text(Duration::from_secs(took))
            )
        })
        .unwrap_or_default();
    said.say(
        name,
        Tone::Good,
        format!("landed with {}{queued}", train.label()),
    );
    line.outcome(name, Outcome::Landed(String::new()));
    Ok(())
}

/// Marks `rider` of the landed leg of `repo` merged at its head, as
/// `--direct` does ([`Lander::mark_merged`]). One whose head moved
/// meanwhile is queued again: the train landed only what it merged.
fn land_rider(
    work: &Work,
    repo: &str,
    train: &Train,
    rider: &Rider,
    base: &FetchedBase,
) -> Result<RiderEnd> {
    let which = mr_name(repo, rider.mr);
    let info = work
        .reader
        .pr(repo, rider.mr)?
        .with_context(|| format!("{which}: {}", work.reader.not_found()))?;
    if let Some(reason) = info.landing_hold(&which) {
        return Ok(RiderEnd::Park(EntryState::Stopped {
            waits: Stopper::Anyone,
            reason,
        }));
    }
    match &info.state {
        PrState::Merged { .. } => Ok(RiderEnd::Landed),
        PrState::ClosedUnmerged => Ok(RiderEnd::Park(EntryState::Stopped {
            waits: Stopper::Anyone,
            reason: format!(
                "{which} is closed without merging, but {} landed its head {}: reopen it, then \
                 swl land it again to mark it merged",
                train.label(),
                short(&rider.head)
            ),
        })),
        PrState::Open if info.head_sha != rider.head => {
            style::say(
                &format!("swl land: {which}"),
                Tone::Warn,
                format!(
                    "its head moved to {} after {} merged {}: queued again, for the next train",
                    short(&info.head_sha),
                    train.label(),
                    short(&rider.head)
                ),
            );
            Ok(RiderEnd::Requeue)
        }
        PrState::Open => {
            let opts = land::Options {
                dry_run: false,
                keep: false,
                direct: true,
                force: false,
                follow: true,
                timeout: Duration::ZERO,
                interval: Duration::from_secs(1),
            };
            let lander = Lander::new("swl land", work.config, work.reader, work.writer, &opts);
            match lander.mark_merged(&which, repo, &info, base)? {
                Step::Progress | Step::Done | Step::Planned(_) => Ok(RiderEnd::Landed),
                Step::Stop(Waits::Nobody, _) => Ok(RiderEnd::Later),
                Step::Stop(waits, reason) => {
                    let waits = match waits {
                        Waits::Owner => Stopper::Owner,
                        _ => Stopper::Anyone,
                    };
                    Ok(RiderEnd::Park(EntryState::Stopped { waits, reason }))
                }
            }
        }
    }
}

/// Removes the workspace of the landed entry `e` (whose own MR's branch
/// was `branch`) when it is clean, as `swl land` does; kept with `--keep`.
fn remove_workspace(work: &Work, e: &Entry, branch: &str) -> Result<()> {
    let dir: Option<PathBuf> = match &e.target {
        EntryTarget::Workspace { path } => Some(path.clone()),
        EntryTarget::Mr { workspace, .. } if !branch.is_empty() => {
            workspace_location::for_land_from(work.config, work.cwd, branch, workspace.as_deref())
                .ok()
        }
        EntryTarget::Mr { .. } | EntryTarget::Bump { .. } => None,
    };
    let Some(dir) = dir.filter(|d| d.is_dir()) else {
        return Ok(());
    };
    let report = Report::new("swl land");
    if e.keep {
        report.say(
            Tone::Plain,
            format!(
                "keeping the workspace {} (--keep)",
                crate::workspace_link::path(&dir)
            ),
        );
        return Ok(());
    }
    let ws = Workspace::scan(&dir)?;
    land::remove_workspace(&report, &ws, &[], work.config, work.reader, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{follow::Item, tempdir::TempDir};

    fn mr(from: &str, manifest: &[&str]) -> Entry {
        let mut item = Item::mr(from, None);
        item.consumers
            .insert(from.split_once('#').unwrap().0.to_string());
        item.own = Some(from.to_string());
        item.entries = manifest.iter().map(|m| m.to_string()).collect();
        Entry::new(&item, 1)
    }

    fn queue(entries: Vec<Entry>) -> Queue {
        Queue {
            entries,
            ..Queue::default()
        }
    }

    #[test]
    fn everything_boards_but_direct_force_the_bump_and_consumers_naming_zwanenzang() {
        let q = Queue::default();
        let b = |e: &Entry| boards(&q, e);
        assert!(b(&mr("swan-lake#1", &[])));
        assert!(b(&mr("nixos-config#4", &[])));
        assert!(b(&mr("swan-lake#2", &["swan-lake-common#5"])));
        assert!(b(&mr("swan-lake-common#5", &[])));
        assert!(b(&mr("zwanenzang#2", &[])));
        // Common's MR names zwanenzang's; a consumer's names common's only.
        assert!(b(&mr("swan-lake-common#6", &["zwanenzang#2"])));
        assert!(!b(&mr(
            "swan-lake#7",
            &["swan-lake-common#6", "zwanenzang#2"]
        )));
        assert!(!b(&mr("swan-lake-common#8", &["nixos-config#4"])));
        let mut direct = mr("swan-lake#3", &[]);
        direct.direct = true;
        assert!(!b(&direct));
        let mut forced = mr("swan-lake#3", &[]);
        forced.force = true;
        assert!(!b(&forced));
        assert!(!b(&Entry::new(&Item::bump(false), 1)));
        let mut ws = Item::workspace(Path::new("/w/SL-1-x"));
        ws.consumers.insert("swan-lake".into());
        ws.consumers.insert("nixos-config".into());
        ws.entries.insert("swan-lake-common#5".into());
        assert!(b(&Entry::new(&ws, 1)), "a change of two consumers boards");
        // An MR that lands with one that lands on its own does so too.
        let mut carrier = mr("swan-lake#2", &["swan-lake-common#5"]);
        carrier.direct = true;
        let mut common = mr("swan-lake-common#5", &[]);
        common.lands_with = Some("swan-lake#2".into());
        let q = queue(vec![carrier, common.clone()]);
        assert!(!boards(&q, &common));
        let q = queue(vec![
            mr("swan-lake#2", &["swan-lake-common#5"]),
            common.clone(),
        ]);
        assert!(boards(&q, &common));
    }

    #[test]
    fn a_change_is_the_entries_that_share_an_mr_in_queue_order() {
        let mut common = mr("swan-lake-common#5", &[]);
        common.lands_with = Some("swan-lake#2".into());
        let entries = vec![
            mr("nixos-config#1", &[]),
            mr("swan-lake#2", &["swan-lake-common#5"]),
            mr("swan-lake#3", &[]),
            common,
            mr("nixos-config#4", &["swan-lake-common#5"]),
        ];
        let names: Vec<Vec<String>> = changes(&entries)
            .iter()
            .map(|c| c.iter().map(|e| e.name.clone()).collect())
            .collect();
        assert_eq!(
            names,
            [
                vec!["nixos-config#1".to_string()],
                vec![
                    "swan-lake#2".into(),
                    "swan-lake-common#5".into(),
                    "nixos-config#4".into()
                ],
                vec!["swan-lake#3".into()],
            ]
        );
    }

    #[test]
    fn a_direct_entry_cancels_a_train_not_yet_landing_and_waits_for_a_landing_one() {
        let train = |landing| Train {
            number: 3,
            changes: vec![vec!["swan-lake#1".into()], vec!["swan-lake#2".into()]],
            legs: Vec::new(),
            common_head: String::new(),
            builds: 1,
            landing,
            message: "CI pending".into(),
            began_at: 1,
            pushed_at: None,
            experiments: Vec::new(),
            left_out: Vec::new(),
        };
        let in_train = EntryState::InTrain {
            message: "train 3: CI pending".into(),
        };
        let mut riders = vec![mr("swan-lake#1", &[]), mr("swan-lake#2", &[])];
        for e in &mut riders {
            e.state = in_train.clone();
            e.began_at = Some(1);
        }
        let mut q = queue(riders.clone());
        q.train = Some(train(false));
        assert_eq!(give_way(&mut q), GiveWay::Nothing, "none queued --direct");
        assert!(q.train.is_some());

        let mut direct = mr("nixos-config#4", &[]);
        direct.direct = true;
        q.entries.push(direct.clone());
        let mut landing = q.clone();
        landing.train = Some(train(true));
        assert_eq!(
            give_way(&mut landing),
            GiveWay::Waits {
                train: "train 3".into(),
                number: 3,
                by: "nixos-config#4".into()
            }
        );
        assert_eq!(landing.train, Some(train(true)));
        assert!(landing.entries.iter().take(2).all(|e| e.state == in_train));

        assert_eq!(
            give_way(&mut q),
            GiveWay::Cancelled {
                train: "train 3".into(),
                by: "nixos-config#4".into(),
                requeued: vec!["swan-lake#1".into(), "swan-lake#2".into()]
            }
        );
        assert_eq!(q.train, None);
        for e in q.entries.iter().take(2) {
            assert_eq!((&e.state, e.began_at), (&EntryState::Queued, None));
            assert!(boards(&q, e), "{} boards the next train", e.name);
        }

        // A --force entry that is parked does not cancel anything.
        let mut forced = mr("swan-lake#5", &[]);
        forced.force = true;
        forced.state = EntryState::Failed { error: "x".into() };
        let mut q = queue(vec![riders[0].clone(), forced]);
        q.train = Some(train(false));
        assert_eq!(give_way(&mut q), GiveWay::Nothing);
    }

    /// A repo with `base` and two branches off it that change `file` in
    /// `a` and `b`; their heads.
    fn repo(tmp: &TempDir, a: (&str, &str), b: (&str, &str)) -> (PathBuf, String, String, String) {
        let dir = tmp.path().join("r");
        let g = |args: &[&str]| git(&dir, args).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        g(&["init", "-q", "-b", "master"]);
        g(&["config", "user.name", "t"]);
        g(&["config", "user.email", "t@example.org"]);
        std::fs::write(dir.join("one"), "1\n").unwrap();
        std::fs::write(dir.join("two"), "2\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        let mut heads = Vec::new();
        for (name, (file, text)) in [("a", a), ("b", b)] {
            g(&["checkout", "-q", "-b", name, &base]);
            std::fs::write(dir.join(file), text).unwrap();
            g(&["add", file]);
            g(&["commit", "-qm", name]);
            heads.push(g(&["rev-parse", "HEAD"]));
        }
        let b_head = heads.pop().unwrap();
        (dir, base, heads.pop().unwrap(), b_head)
    }

    fn fetched(dir: &Path, tip: &str) -> FetchedBase {
        FetchedBase {
            src: dir.to_path_buf(),
            remote: "origin".into(),
            branch: "master".into(),
            tip: tip.to_string(),
        }
    }

    fn rider(mr: u64, head: &str) -> Rider {
        Rider {
            entry: format!("x#{mr}"),
            mr,
            head: head.into(),
            branch: "b".into(),
            title: "t".into(),
            done: false,
        }
    }

    fn leg(repo: &str, ci: LegCi, mr: u64) -> Leg {
        Leg {
            repo: repo.into(),
            base: "b".into(),
            merged: "m".into(),
            head: "h".into(),
            riders: vec![rider(1, "a")],
            relock_next: BTreeMap::new(),
            relock: None,
            relock_provider: None,
            drops_manifest: false,
            mr,
            ci,
            rider_ci: false,
            landed: false,
            mr_done: false,
        }
    }

    #[test]
    fn a_leg_with_its_lone_riders_tree_takes_the_riders_own_ci() {
        let tmp = TempDir::new("swl-train-tested").unwrap();
        let (dir, base, a, b) = repo(&tmp, ("one", "a\n"), ("two", "b\n"));
        let merged = |onto: &str, head: &str| {
            let tree = merge_tree(&dir, onto, head).unwrap().unwrap();
            commit_tree(&dir, &tree, onto, head, &["Merge x#1: t"]).unwrap()
        };
        let built = |on: &str, head: String, riders: Vec<Rider>| {
            let mut l = leg("x", LegCi::Unbuilt, 0);
            (l.base, l.head, l.riders) = (on.to_string(), head, riders);
            tested(&dir, &mut l).unwrap();
            l
        };

        // Current with master: the merge has a's tree, a's CI is the leg's.
        let current = built(&base, merged(&base, &a), vec![rider(1, &a)]);
        assert_eq!((current.ci, current.rider_ci), (LegCi::Pending, true));
        assert!(!current.train_ci());
        assert_eq!(
            (current.ci_rev(), current.ci_name()),
            (a.as_str(), "x#1".into())
        );
        assert!(
            anstream::adapter::strip_str(&current.row().message)
                .to_string()
                .ends_with("its own CI")
        );

        // Behind master (b): the merged tree is untested.
        let behind = built(&b, merged(&b, &a), vec![rider(1, &a)]);
        assert_eq!((behind.ci, behind.rider_ci), (LegCi::Pending, false));
        assert!(behind.train_ci());
        assert_eq!(
            (behind.ci_rev(), behind.ci_name()),
            (behind.head.as_str(), "x".into())
        );

        // Two riders: the train's CI, also when the last has the tree.
        let first = merged(&base, &a);
        let two = built(&base, merged(&first, &b), vec![rider(1, &a), rider(2, &b)]);
        assert!(two.train_ci());

        // Master's tree: nothing to test.
        let none = built(&base, base.clone(), vec![]);
        assert_eq!((none.ci, none.rider_ci), (LegCi::NothingToTest, false));
    }

    #[test]
    fn a_train_of_one_mr_is_shown_by_its_entrys_row() {
        let train = Train {
            number: 4,
            changes: vec![vec!["x#1".into()]],
            legs: vec![leg("x", LegCi::Pending, 0)],
            common_head: String::new(),
            builds: 1,
            landing: false,
            message: String::new(),
            began_at: 0,
            pushed_at: None,
            experiments: Vec::new(),
            left_out: Vec::new(),
        };
        assert!(train.only_mr_of("x#1"));
        assert!(!train.only_mr_of("x#2"));
        let mut two = train.clone();
        two.legs.push(leg("y", LegCi::Pending, 0));
        assert!(!two.only_mr_of("x#1"));
    }

    #[test]
    fn a_trains_rows_are_its_own_and_one_per_leg_named_by_its_mr() {
        let mut common = leg("swan-lake-common", LegCi::NothingToTest, 0);
        common.riders.clear();
        let mut consumer = leg("nixos-config", LegCi::Pending, 0);
        consumer.relock = Some("c".repeat(40));
        let train = Train {
            number: 3,
            changes: vec![vec!["x#1".into()]],
            legs: vec![common, consumer.clone()],
            common_head: "c".repeat(40),
            builds: 1,
            landing: false,
            message: "CI pending in nixos-config".into(),
            began_at: 100,
            pushed_at: None,
            experiments: Vec::new(),
            left_out: Vec::new(),
        };
        let rows = train.rows(162);
        assert_eq!(rows[0].name, "train 3");
        assert_eq!(rows[0].lane, "swan-lake-common, nixos-config");
        assert_eq!(
            rows[0].message,
            "CI pending in nixos-config; nixos-config#1"
        );
        assert_eq!(rows[0].elapsed, Some(Duration::from_secs(62)));
        assert_eq!(
            (rows[1].name.as_str(), rows[1].stage.as_str(), rows[1].sub),
            ("swan-lake-common", "nothing to test", true)
        );
        assert_eq!(rows[2].name, "swl-train/nixos-config");
        assert_eq!(rows[2].message, "nixos-config#1, relock to cccccccccccc");
        consumer.mr = 7;
        assert_eq!(
            anstream::adapter::strip_str(&consumer.row().name).to_string(),
            "nixos-config#7"
        );
    }

    #[test]
    fn a_rebuilt_leg_keeps_its_head_only_when_it_comes_out_the_same() {
        let built = leg("swan-lake", LegCi::Green, 7);
        let mut again = built.clone();
        again.head = String::new();
        again.ci = LegCi::Unbuilt;
        assert!(again.same_as(&built));
        again.base = "moved".into();
        assert!(!again.same_as(&built));
        let mut relocked = built.clone();
        relocked.relock = Some("c".into());
        assert!(!relocked.same_as(&built));
        let mut unbuilt = built.clone();
        unbuilt.head = String::new();
        assert!(!built.same_as(&unbuilt), "nothing to keep");
    }

    #[test]
    fn merges_keep_both_parents_and_a_conflict_names_the_mr_it_meets() {
        let tmp = TempDir::new("swl-train").unwrap();
        let (dir, base, a, b) = repo(&tmp, ("one", "a\n"), ("two", "b\n"));
        let tree = merge_tree(&dir, &base, &a).unwrap().unwrap();
        let first = commit_tree(&dir, &tree, &base, &a, &["Merge x#1: a", "url"]).unwrap();
        let tree = merge_tree(&dir, &first, &b).unwrap().unwrap();
        let second = commit_tree(&dir, &tree, &first, &b, &["Merge x#2: b"]).unwrap();
        let log = git(&dir, &["log", "--first-parent", "--format=%P|%s", &second]).unwrap();
        assert_eq!(
            log,
            format!("{first} {b}|Merge x#2: b\n{base} {a}|Merge x#1: a\n|base")
        );
        assert_eq!(
            git(&dir, &["log", "-1", "--format=%b", &first]).unwrap(),
            "url"
        );

        // Another change of `one`: it conflicts with a, not with master.
        let tmp = TempDir::new("swl-train-conflict").unwrap();
        let (dir, base, a, c) = repo(&tmp, ("one", "a\n"), ("one", "c\n"));
        let fb = fetched(&dir, &base);
        let tree = merge_tree(&dir, &base, &a).unwrap().unwrap();
        let head = commit_tree(&dir, &tree, &base, &a, &["Merge x#1: a"]).unwrap();
        assert_eq!(merge_tree(&dir, &head, &c).unwrap(), None);
        let with = conflicts_with(&fb, "x", &[rider(1, &a)], &c).unwrap();
        assert_eq!(with, "x#1, ahead of it in the train");
        // On a base that changed `one` too, master is the one.
        let fb = fetched(&dir, &c);
        assert_eq!(conflicts_with(&fb, "x", &[], &a).unwrap(), "master");
    }

    #[test]
    fn two_mrs_that_each_add_a_swl_toml_merge_without_it() {
        let tmp = TempDir::new("swl-train-manifest").unwrap();
        let (dir, base, a, b) = repo(
            &tmp,
            (MANIFEST_FILE, "[inputs.common]\nrepo = \"c\"\nmr = 1\n"),
            (MANIFEST_FILE, "[inputs.common]\nrepo = \"c\"\nmr = 2\n"),
        );
        let tree = merge_tree(&dir, &base, &a).unwrap().unwrap();
        let first = commit_tree(&dir, &tree, &base, &a, &["Merge x#1: a"]).unwrap();
        assert!(has_manifest(&dir, &first));
        let tree = merge_tree(&dir, &first, &b).unwrap().unwrap();
        let second = commit_tree(&dir, &tree, &first, &b, &["Merge x#2: b"]).unwrap();
        assert!(
            !has_manifest(&dir, &second),
            "the add/add conflict drops it"
        );
        assert_eq!(git(&dir, &["show", &format!("{second}:one")]).unwrap(), "1");
    }
}
