//! The lander's merge trains: the entries of a repo that [`boards`] takes
//! land together, one CI round for them all, without rebasing their MRs.
//!
//! An entry boards when it changes one consumer repo, not common, and its
//! `swl.toml` names no MR: a consumer MR, or the workspace of one, queued
//! without `--direct` or `--force`. The others land one by one, through
//! the follow engine ([`super::engine`]). Each repo has one train at a
//! time; the trains of several repos run side by side, each landing on its
//! own.
//!
//! A train ([`Train`]) is the branch `swl-train/<repo>` ([`branch`]): the
//! repo's base branch (master), then a `--no-ff` merge of each entry's MR
//! head in queue order, `Merge <repo>#<n>: <title>`. swl force-pushes it at
//! each build and keeps one draft MR of it per repo, `WIP: swl: train
//! <repo>`, opened when missing and left open between trains, its body
//! listing the train's MRs; that MR's CI is the train's.
//!
//! Building takes the repo's live entries that board, in queue order. One
//! that is a draft, whose own CI is failing, or that waits for a publish
//! (its workspace has commits or changes that its MR lacks) is left out,
//! parked for anyone, and so is one that does not merge cleanly onto the
//! train so far, naming master or the MR it conflicts with; the train goes
//! on without it. An MR whose own CI is still pending boards.
//!
//! While the train's CI runs, each look reads master and the MRs: when
//! master moved (another landing, a bump, `--direct`, any push), an MR's
//! head moved or it closed, or an entry left the queue, the train is built
//! again on the current master with its entries and whatever was queued
//! meanwhile, and its CI runs again. Green: master is fast-forwarded to the
//! train's head by a push (the owner's, as `--direct` does), then each MR
//! is marked merged at its head ([`Lander::mark_merged`]: its unfinished
//! CI runs cancelled, its branch deleted) and its workspace removed when
//! clean, unless `--keep`. Red: a train of one MR parks it for anyone; of
//! several, parks them all for the owner, in one notification.
//!
//! A look that fails (a fetch, the forge) is tried again at the next one;
//! after [`ERRORS_TO_FAIL`] in a row the train's entries fail.
//!
//! [`Trains`] takes up the queue's entries and trains before each look,
//! looks, and writes back what the looks did, as the engine does for its
//! entries.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    bump::COMMON_REPO,
    config::Config,
    follow::{
        ERRORS_TO_FAIL,
        display::{LineSink, TableRow},
    },
    forge::{CiState, ForgeWriter, PrInfo, PrReader, PrState},
    git::{git, short},
    land::{self, FetchedBase, Lander, Rejection, Step, push_rejection},
    mr_ref::MrRef,
    report::Report,
    run_lock::RunLock,
    start,
    status::{self, Waits},
    style::{self, Tone},
    workspace::Workspace,
    workspace_location,
    ws_add::Fetcher,
};

use super::{
    engine::Event,
    queue::{BumpDue, Entry, EntryState, EntryTarget, Queue, Stopper},
};

/// The branch of the train of `repo`.
pub(crate) fn branch(repo: &str) -> String {
    format!("swl-train/{repo}")
}

/// The train MR's title: a draft.
fn mr_title(repo: &str) -> String {
    format!("WIP: swl: train {repo}")
}

/// The repo of the trains that the entry `e` boards; `None` for one that
/// lands on its own: the bump, common's, one with `swl.toml` entries or of
/// several consumers, one that lands with another, or one queued with
/// `--direct` or `--force`.
pub(crate) fn boards(e: &Entry) -> Option<&str> {
    if e.direct || e.force || e.lands_with.is_some() || !e.manifest.is_empty() {
        return None;
    }
    let mut consumers = e.consumers.iter();
    let (Some(repo), None) = (consumers.next(), consumers.next()) else {
        return None;
    };
    if repo == COMMON_REPO {
        return None;
    }
    match &e.target {
        EntryTarget::Mr { from, .. } => start::parse_from(from)
            .ok()
            .filter(|(r, _)| r == repo)
            .map(|_| repo.as_str()),
        EntryTarget::Workspace { .. } => Some(repo.as_str()),
        EntryTarget::Bump { .. } => None,
    }
}

/// A train that runs, as the queue keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Train {
    pub(crate) repo: String,
    /// Its number: the lander's count of the trains it formed.
    pub(crate) number: u64,
    /// The base branch's tip it is built on.
    pub(crate) base: String,
    /// Its head, pushed as [`branch`].
    pub(crate) head: String,
    /// Its MRs, in the order it merges them.
    pub(crate) riders: Vec<Rider>,
    /// Its MR, whose CI is the train's; 0 until it is opened.
    pub(crate) mr: u64,
    /// How often it was built: once, and again each time it was rebuilt.
    pub(crate) builds: u32,
    /// The base branch was pushed to its head: its MRs are being marked
    /// merged.
    #[serde(default)]
    pub(crate) landing: bool,
    /// What it waits for.
    pub(crate) message: String,
    /// Seconds since the epoch.
    pub(crate) began_at: u64,
}

/// An MR in a train.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Rider {
    /// Its entry's name.
    pub(crate) name: String,
    pub(crate) mr: u64,
    /// Its head, which the train merges.
    pub(crate) head: String,
    pub(crate) title: String,
    /// Settled while the train lands: marked merged, or parked.
    #[serde(default)]
    pub(crate) done: bool,
}

impl Train {
    /// `train 3 of swan-lake`.
    fn label(&self) -> String {
        format!("train {} of {}", self.number, self.repo)
    }

    /// Its MRs, `swan-lake#1, swan-lake#2`.
    fn names(&self) -> String {
        self.riders
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Its row in `swl ls` and `--watch`, at `now`: named by its MR, a
    /// link ([`MrRef::link`]), or by its [`branch`] until the MR is opened.
    pub(crate) fn row(&self, now: u64) -> TableRow {
        let stage = match self.landing {
            true => "landing",
            false => "waits: nobody",
        };
        let name = match self.mr {
            0 => branch(&self.repo),
            n => MrRef::new(&self.repo, n).link(),
        };
        TableRow {
            name,
            lane: self.repo.clone(),
            stage: stage.to_string(),
            tone: match self.landing {
                true => Tone::Plain,
                false => Tone::Nobody,
            },
            message: format!("train {}: {}; {}", self.number, self.message, self.names()),
            elapsed: Some(Duration::from_secs(now.saturating_sub(self.began_at))),
            change: false,
            sub: false,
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
    /// Parked with the other MRs of its train, which one notification
    /// tells.
    ParkWith { train: String, state: EntryState },
    /// Queued again, for the next train.
    Requeue,
}

/// One repo's train, and the entries that board it.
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
    /// The repo's lock, held by another run: what was said of it.
    blocked: Option<String>,
    /// What the looks did to entries, by name.
    outcomes: Vec<(String, Outcome)>,
}

impl Line {
    fn outcome(&mut self, name: &str, outcome: Outcome) {
        self.outcomes.push((name.to_string(), outcome));
    }
}

/// What a train's work reads and writes with.
struct Work<'a> {
    config: &'a Config,
    /// Where `swl start --from` makes a workspace: the umbrella.
    cwd: &'a Path,
    reader: &'a dyn PrReader,
    writer: &'a dyn ForgeWriter,
}

/// The lines a look says, each about an entry or a train (its tag).
#[derive(Debug, Default)]
struct Said(Vec<(String, String)>);

impl Said {
    fn say(&mut self, tag: &str, tone: Tone, text: impl AsRef<str>) {
        let line = style::line(&format!("swl land: {tag}"), tone, text.as_ref());
        self.0.push((tag.to_string(), line));
    }

    fn lines(&mut self, tag: &str, lines: Vec<String>) {
        self.0
            .extend(lines.into_iter().map(|l| (tag.to_string(), l)));
    }
}

/// The trains of the lander, a [`Line`] per repo.
pub(crate) struct Trains<'a> {
    work: Work<'a>,
    /// The lander's run lock, shared with its follow engine.
    lock: RunLock,
    /// Set while the lander restarts for another swl: nothing begins.
    restart: &'a AtomicBool,
    sink: Box<dyn LineSink>,
    /// How many trains the lander has formed.
    formed: u64,
    lines: BTreeMap<String, Line>,
}

impl<'a> Trains<'a> {
    pub(crate) fn new(
        config: &'a Config,
        cwd: &'a Path,
        reader: &'a dyn PrReader,
        writer: &'a dyn ForgeWriter,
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
            },
            lock,
            restart,
            sink,
            formed: 0,
            lines: BTreeMap::new(),
        }
    }

    /// Whether a train runs or an entry waits to board one.
    pub(crate) fn live(&self) -> bool {
        self.lines
            .values()
            .any(|l| l.train.is_some() || !l.candidates.is_empty())
    }

    /// Takes up the queue `q`: its trains, and the live entries that board
    /// them. A train whose entry left the queue (dropped, or queued again
    /// with `--direct`) is built again.
    pub(crate) fn take_up(&mut self, q: &Queue) {
        self.formed = self.formed.max(q.trains_formed);
        let mut repos: BTreeMap<String, Vec<Entry>> =
            q.trains.keys().map(|r| (r.clone(), Vec::new())).collect();
        for e in q.entries.iter().filter(|e| e.state.live()) {
            if let Some(repo) = boards(e) {
                repos.entry(repo.to_string()).or_default().push(e.clone());
            }
        }
        self.lines.retain(|r, _| repos.contains_key(r));
        for (repo, candidates) in repos {
            let line = self.lines.entry(repo.clone()).or_default();
            line.train = q.trains.get(&repo).cloned();
            if let Some(t) = line.train.as_ref().filter(|t| !t.landing)
                && let Some(gone) = t
                    .riders
                    .iter()
                    .find(|r| !candidates.iter().any(|c| c.name == r.name))
            {
                line.stale.get_or_insert(format!(
                    "{} left the queue or lands on its own now",
                    gone.name
                ));
            }
            line.candidates = candidates;
        }
    }

    /// One look at each repo's train; whether one was built, landed or
    /// stopped, or an entry was left out, so that the next look comes
    /// without a wait.
    pub(crate) fn look(&mut self) -> bool {
        if self.restart.load(Ordering::SeqCst) {
            return false;
        }
        let Trains {
            work,
            lock,
            sink,
            formed,
            lines,
            ..
        } = self;
        let mut moved = false;
        for (repo, line) in lines.iter_mut() {
            moved |= look_line(work, lock, sink.as_mut(), formed, repo, line);
        }
        moved
    }

    /// Writes what the looks did into the queue `q`, at `now`: each train
    /// as it stands (or gone), its riders' state, and each entry that
    /// landed (it leaves the queue, and a bump is due), was parked (or,
    /// changed by `swl land` meanwhile, queued again) or queued again.
    pub(crate) fn write_back(&mut self, q: &mut Queue, now: u64) -> Vec<Event> {
        q.trains_formed = q.trains_formed.max(self.formed);
        let mut events = Vec::new();
        for (repo, line) in &mut self.lines {
            match &line.train {
                Some(t) => q.trains.insert(repo.clone(), t.clone()),
                None => q.trains.remove(repo),
            };
            let mut together: BTreeMap<String, (Vec<String>, EntryState)> = BTreeMap::new();
            for (name, outcome) in std::mem::take(&mut line.outcomes) {
                let Some(i) = q.entries.iter().position(|e| e.name == name) else {
                    continue;
                };
                let taken = line.candidates.iter().find(|c| c.name == name);
                let changed = taken.map(|c| c.generation) != Some(q.entries[i].generation);
                let (state, with) = match outcome {
                    Outcome::Landed(message) => {
                        q.entries.remove(i);
                        q.finish(&name, "landed", &message, now);
                        q.bump.get_or_insert(BumpDue::IfBehind);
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
                    Outcome::ParkWith { train, state } => (state, Some(train)),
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
                    Some(train) => together
                        .entry(train)
                        .or_insert_with(|| (Vec::new(), state))
                        .0
                        .push(name),
                    None => events.push(Event::Parked { name, state }),
                }
            }
            for (train, (names, state)) in together {
                events.push(Event::ParkedTogether {
                    train,
                    names,
                    state,
                });
            }
            let Some(t) = &line.train else {
                continue;
            };
            for r in t.riders.iter().filter(|r| !r.done) {
                let Some(e) = q.entries.iter_mut().find(|e| e.name == r.name) else {
                    continue;
                };
                if e.state.live() && boards(e) == Some(repo.as_str()) {
                    e.state = EntryState::InTrain {
                        repo: repo.clone(),
                        message: format!("train {}: {}", t.number, t.message),
                    };
                    e.began_at.get_or_insert(now);
                }
            }
        }
        events
    }
}

/// The entry `e` queued again: not begun.
fn requeue(e: &mut Entry) {
    e.state = EntryState::Queued;
    e.began_at = None;
    e.settled_at = None;
}

/// One look at the train of `repo`, its lines said in `sink`: with the
/// repo locked, [`step`]; a failure counted, and after [`ERRORS_TO_FAIL`]
/// in a row the train and its entries fail. Whether something moved.
fn look_line(
    work: &Work,
    lock: &RunLock,
    sink: &mut dyn LineSink,
    formed: &mut u64,
    repo: &str,
    line: &mut Line,
) -> bool {
    if line.train.is_none() && line.candidates.is_empty() {
        return false;
    }
    let tag = branch(repo);
    if let Err(e) = lock.extend(work.config, &BTreeSet::from([repo.to_string()])) {
        let why = format!("{e:#}");
        if line.blocked.as_deref() != Some(why.as_str()) {
            let text = format!("waits: {why}");
            sink.line(
                Some(&tag),
                &style::line(&format!("swl land: {tag}"), Tone::Nobody, text),
            );
        }
        line.blocked = Some(why);
        return false;
    }
    line.blocked = None;
    let mut said = Said::default();
    let (ran, told) = captured(|| step(work, formed, repo, line, &mut said));
    said.lines(&tag, told);
    let moved = match ran {
        Ok(moved) => {
            line.failing = None;
            moved
        }
        Err(e) => {
            let e = format!("{e:#}");
            let n = line.failing.as_ref().map_or(0, |(n, _)| *n) + 1;
            match n >= ERRORS_TO_FAIL {
                true => {
                    said.say(
                        &tag,
                        Tone::Error,
                        format!("error: {e} ({n} in a row: its entries fail)"),
                    );
                    fail(line, &e);
                    true
                }
                false => {
                    said.say(
                        &tag,
                        Tone::Error,
                        format!(
                            "error: {e} ({n} of {ERRORS_TO_FAIL} in a row; tries again at the \
                             next look)"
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

/// The train of `line` and the entries that board it fail with `error`:
/// parked, the train gone.
fn fail(line: &mut Line, error: &str) {
    let mut names: Vec<String> = line.candidates.iter().map(|c| c.name.clone()).collect();
    if let Some(t) = line.train.take() {
        names.extend(t.riders.iter().filter(|r| !r.done).map(|r| r.name.clone()));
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

/// The train of `repo` goes on: built when there is none; else built again
/// when it is stale, the base moved, or an MR moved or closed; else its CI
/// read, and the train parked when it is red or landed when it is green.
/// A landing goes on until each MR is marked merged.
fn step(
    work: &Work,
    formed: &mut u64,
    repo: &str,
    line: &mut Line,
    said: &mut Said,
) -> Result<bool> {
    let base = FetchedBase::fetch(work.config, repo)?;
    let Some(train) = line.train.clone() else {
        return build(work, formed, repo, line, &base, said);
    };
    if train.landing {
        return land(work, repo, line, &base, said);
    }
    let tag = branch(repo);
    let again = |said: &mut Said, why: String| {
        said.say(
            &tag,
            Tone::Plain,
            format!("{why}: {} is built again", train.label()),
        );
    };
    if let Some(why) = line.stale.take() {
        again(said, why);
        return build(work, formed, repo, line, &base, said);
    }
    if base.tip != train.base {
        let why = format!("{} moved to {}", base.branch, short(&base.tip));
        again(said, why);
        return build(work, formed, repo, line, &base, said);
    }
    for r in &train.riders {
        let why = match work.reader.pr(repo, r.mr)? {
            Some(info) if info.state == PrState::Open && info.head_sha == r.head => continue,
            Some(info) if info.state == PrState::Open => {
                format!("{}'s head moved to {}", r.name, short(&info.head_sha))
            }
            Some(info) => format!("{} is {}", r.name, info.state.describe()),
            None => format!("{}: {}", r.name, work.reader.not_found()),
        };
        again(said, why);
        return build(work, formed, repo, line, &base, said);
    }
    match work.reader.commit_status(repo, &train.head)? {
        Some(CiState::Green) => {
            said.say(
                &tag,
                Tone::Good,
                format!(
                    "{}: CI green at {}: {} fast-forwards to it",
                    train.label(),
                    short(&train.head),
                    base.branch
                ),
            );
            land(work, repo, line, &base, said)
        }
        Some(CiState::Failing(s)) => {
            red(repo, line, &train, &s, said);
            Ok(true)
        }
        _ => {
            let message = format!("CI pending at {}", short(&train.head));
            if let Some(t) = &mut line.train {
                t.message = message;
            }
            Ok(false)
        }
    }
}

/// The train's CI failed with `s`: a train of one MR parks it for anyone;
/// of several, parks them all for the owner, said in one notification.
fn red(repo: &str, line: &mut Line, train: &Train, s: &str, said: &mut Said) {
    said.say(
        &branch(repo),
        Tone::Error,
        format!(
            "{}: CI red ({s}) at {}: {} parked",
            train.label(),
            short(&train.head),
            train.names()
        ),
    );
    match train.riders.as_slice() {
        [one] => {
            let state = EntryState::Stopped {
                waits: Stopper::Anyone,
                reason: format!("train CI red ({s}); fix it, then swl land it again"),
            };
            line.outcome(&one.name, Outcome::Park(state));
        }
        riders => {
            for r in riders {
                let state = EntryState::Stopped {
                    waits: Stopper::Owner,
                    reason: format!(
                        "train CI red ({s}) with {}: swl land them again for another train, \
                         or each alone",
                        train.names()
                    ),
                };
                let train = train.label();
                line.outcome(&r.name, Outcome::ParkWith { train, state });
            }
        }
    }
    line.train = None;
}

/// What becomes of an entry as a train is built.
enum Boarding {
    /// It boards with its MR's `info`; with the tree of its merge onto
    /// the train, `None` when the train has its head already.
    Boards { info: PrInfo, tree: Option<String> },
    /// Left out, parked so.
    LeftOut(EntryState),
    /// Its MR merged already.
    Landed(String),
}

/// A stop for anyone: why the entry is left out.
fn left_out(reason: impl Into<String>) -> Boarding {
    Boarding::LeftOut(EntryState::Stopped {
        waits: Stopper::Anyone,
        reason: reason.into(),
    })
}

/// Builds the train of `repo` on `base`, again when one runs: each entry
/// that boards, in queue order, merged onto the train so far; the others
/// left out ([`board`]). Pushes [`branch`], finds or opens the train's MR
/// and sets its body. No train when none boards.
fn build(
    work: &Work,
    formed: &mut u64,
    repo: &str,
    line: &mut Line,
    base: &FetchedBase,
    said: &mut Said,
) -> Result<bool> {
    let tag = branch(repo);
    let before = line.train.clone();
    line.stale = None;
    let mut head = base.tip.clone();
    let mut riders: Vec<Rider> = Vec::new();
    for e in line.candidates.clone() {
        match board(work, repo, &e, base, &head, &riders)? {
            Boarding::Landed(why) => {
                said.say(&e.name, Tone::Good, format!("landed: {why}"));
                line.outcome(&e.name, Outcome::Landed(why));
            }
            Boarding::LeftOut(state) => {
                said.say(&e.name, Tone::Warn, "left out of the train");
                line.outcome(&e.name, Outcome::Park(state));
            }
            Boarding::Boards { info, tree } => {
                if let Some(tree) = tree {
                    let mr = MrRef::new(repo, info.number);
                    let subject = format!("Merge {}: {}", e.name, info.title.trim());
                    head = commit_tree(
                        &base.src,
                        &tree,
                        &head,
                        &info.head_sha,
                        &[&subject, &mr.url()],
                    )?;
                }
                riders.push(Rider {
                    name: e.name.clone(),
                    mr: info.number,
                    head: info.head_sha,
                    title: info.title.trim().to_string(),
                    done: false,
                });
            }
        }
    }
    if riders.is_empty() {
        if let Some(t) = &before {
            said.say(
                &tag,
                Tone::Plain,
                format!("{}: none of its MRs boards any more; it ends", t.label()),
            );
        }
        line.train = None;
        return Ok(true);
    }
    let refspec = format!("+{head}:refs/heads/{tag}");
    git(&base.src, &["push", "--quiet", &base.remote, &refspec])
        .with_context(|| format!("pushing {tag}"))?;
    let number = before.as_ref().map_or(*formed + 1, |t| t.number);
    let mut train = Train {
        repo: repo.to_string(),
        number,
        base: base.tip.clone(),
        head,
        riders,
        mr: 0,
        builds: before.as_ref().map_or(1, |t| t.builds + 1),
        landing: false,
        message: "CI pending".to_string(),
        began_at: before
            .as_ref()
            .map_or_else(super::log::now_secs, |t| t.began_at),
    };
    train.mr = train_mr(work, repo, &base.branch, &mr_body(&train, &base.branch))?;
    *formed = (*formed).max(number);
    said.say(
        &tag,
        Tone::Plain,
        format!(
            "{} built on {} at {}: {}; pushed at {}, its CI runs in {}",
            train.label(),
            base.branch,
            short(&base.tip),
            train.names(),
            short(&train.head),
            MrRef::new(repo, train.mr).link()
        ),
    );
    for r in &train.riders {
        let new = before
            .as_ref()
            .is_none_or(|t| !t.riders.iter().any(|b| b.name == r.name));
        if new {
            said.say(
                &r.name,
                Tone::Plain,
                format!("boards {} at {}", train.label(), short(&r.head)),
            );
        }
    }
    line.train = Some(train);
    Ok(true)
}

/// Whether the entry `e` boards the train of `repo` whose head so far is
/// `head`, on `base`, after `riders`: its MR read (and, for a workspace,
/// found by its status), with its own CI, its workspace's publish, and its
/// merge onto `head`.
fn board(
    work: &Work,
    repo: &str,
    e: &Entry,
    base: &FetchedBase,
    head: &str,
    riders: &[Rider],
) -> Result<Boarding> {
    let (number, workspace) = match &e.target {
        EntryTarget::Mr { from, workspace } => (start::parse_from(from)?.1, workspace.clone()),
        EntryTarget::Workspace { path } => {
            let rows = status_rows(work, path)?;
            if let Some(why) = waits_for_publish(&rows) {
                return Ok(left_out(why));
            }
            let row = rows.iter().find(|r| r.name == repo && r.follows.is_none());
            match row.and_then(|r| r.mr_read()) {
                Some((n, _)) => (n, None),
                None => {
                    return Ok(left_out(format!(
                        "{repo} has no MR: swl publish {repo}, then swl land it again"
                    )));
                }
            }
        }
        EntryTarget::Bump { .. } => bail!("the bump boards no train"),
    };
    let which = format!("{repo}#{number}");
    let Some(info) = work.reader.pr(repo, number)? else {
        return Ok(left_out(format!("{which}: {}", work.reader.not_found())));
    };
    match &info.state {
        PrState::Merged { merge_commit } => {
            return Ok(Boarding::Landed(format!(
                "{which} is merged already, as {}",
                short(merge_commit)
            )));
        }
        PrState::ClosedUnmerged => {
            return Ok(left_out(format!(
                "{which} is closed without merging: reopen it, then swl land it again"
            )));
        }
        PrState::Open => {}
    }
    if info.base_ref.as_deref() != Some(base.branch.as_str()) {
        return Ok(left_out(format!(
            "{which} merges into {}, not {}: a train lands into {} only",
            info.base_ref
                .as_deref()
                .unwrap_or("a branch the forge does not name"),
            base.branch,
            base.branch
        )));
    }
    if info.draft {
        return Ok(left_out(format!(
            "{which} is a draft: mark it ready, then swl land it again"
        )));
    }
    if let Some(CiState::Failing(s)) = work.reader.commit_status(repo, &info.head_sha)? {
        return Ok(left_out(format!(
            "its CI is failing ({s}): fix it, then swl land it again"
        )));
    }
    let workspace = match workspace {
        Some(w) => Some(w),
        None if matches!(e.target, EntryTarget::Mr { .. }) => {
            workspace_location::for_land_from(work.config, work.cwd, &info.head_ref, None)
                .ok()
                .filter(|w| w.is_dir())
        }
        None => None,
    };
    if let Some(dir) = workspace
        && let Some(why) = waits_for_publish(&status_rows(work, &dir)?)
    {
        return Ok(left_out(why));
    }
    base.fetch_head(repo, number, &info.head_sha)?;
    if crate::bump::is_ancestor(&base.src, &info.head_sha, head) {
        return Ok(Boarding::Boards { info, tree: None });
    }
    if let Some(tree) = merge_tree(&base.src, head, &info.head_sha)? {
        return Ok(Boarding::Boards {
            info,
            tree: Some(tree),
        });
    }
    let with = conflicts_with(base, riders, &info.head_sha)?;
    Ok(left_out(format!(
        "conflicts with {with}: merge or rebase it so that it does not, then swl land it again"
    )))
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

/// What the MR at `head` conflicts with, onto the train of `riders` on
/// `base`: the base branch, else the first rider that it conflicts with
/// alone on the base, else the riders together.
fn conflicts_with(base: &FetchedBase, riders: &[Rider], head: &str) -> Result<String> {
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
            return Ok(format!("{}, ahead of it in the train", r.name));
        }
    }
    let names: Vec<&str> = riders.iter().map(|r| r.name.as_str()).collect();
    Ok(format!("{} together", names.join(", ")))
}

/// The tree of merging `theirs` into `ours` in the repo at `dir`; `None`
/// when they conflict.
fn merge_tree(dir: &Path, ours: &str, theirs: &str) -> Result<Option<String>> {
    let mut cmd = crate::git::command();
    cmd.arg("-C").arg(dir).args([
        "merge-tree",
        "--write-tree",
        "--no-messages",
        "--name-only",
        ours,
        theirs,
    ]);
    let out = crate::logging::output(&mut cmd).context("running git merge-tree")?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    match out.status.code() {
        Some(0) => Ok(stdout.lines().next().map(str::to_string)),
        Some(1) => Ok(None),
        _ => bail!(
            "git -C {} merge-tree {ours} {theirs} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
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

/// The train MR's body.
fn mr_body(train: &Train, base_branch: &str) -> String {
    let mut out = format!(
        "swl's {}: {base_branch} at {}, then a merge of each MR, in this order:\n\n",
        train.label(),
        short(&train.base)
    );
    for r in &train.riders {
        let mr = MrRef::new(&train.repo, r.mr);
        out.push_str(&format!("- [{}]({}): {}\n", r.name, mr.url(), r.title));
    }
    out.push_str(&format!(
        "\nIts CI is the gate: once it is green, swl fast-forwards {base_branch} to the \
         train's head and marks each MR merged. swl force-pushes {} at each build; do not \
         merge this MR.\n",
        branch(&train.repo)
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

/// How a rider ends as its train lands.
enum RiderEnd {
    Landed,
    /// Parked so.
    Park(EntryState),
    /// Its head moved: queued again, for the next train.
    Requeue,
    /// The forge has not caught up: the next look goes on.
    Later,
}

/// Lands the green train of `repo`: pushes the base branch to its head
/// (fast-forward), unless it is there already; then marks each MR merged
/// and removes its workspace ([`land_rider`]). A base that moved meanwhile
/// makes it stale; a push refused parks its MRs for the owner. Goes on at
/// the next look while the forge lags.
fn land(
    work: &Work,
    repo: &str,
    line: &mut Line,
    base: &FetchedBase,
    said: &mut Said,
) -> Result<bool> {
    let tag = branch(repo);
    let mut train = line.train.clone().context("no train to land")?;
    if !train.landing {
        if base.tip != train.head {
            let refspec = format!("{}:refs/heads/{}", train.head, base.branch);
            said.say(
                &tag,
                Tone::Plain,
                format!(
                    "push its head {} to {}/{} (fast-forward)",
                    short(&train.head),
                    base.remote,
                    base.branch
                ),
            );
            if let Err(e) = git(&base.src, &["push", "--quiet", &base.remote, &refspec]) {
                match push_rejection(&format!("{e:#}")) {
                    Some(Rejection::Moved) => {
                        line.stale = Some(format!("{} moved as it was pushed", base.branch));
                        return Ok(true);
                    }
                    Some(Rejection::Refused(reason)) => {
                        let state = EntryState::Stopped {
                            waits: Stopper::Owner,
                            reason: format!(
                                "pushing {} to the head of {} was refused ({reason}); only the \
                                 owner may push to {}",
                                base.branch,
                                train.label(),
                                base.branch
                            ),
                        };
                        said.say(&tag, Tone::Owner, state.text());
                        for r in &train.riders {
                            let (train, state) = (train.label(), state.clone());
                            line.outcome(&r.name, Outcome::ParkWith { train, state });
                        }
                        line.train = None;
                        return Ok(true);
                    }
                    None => return Err(e.context(format!("pushing {}", base.branch))),
                }
            }
        }
        train.landing = true;
        train.message = "landing: its MRs are marked merged".to_string();
        line.train = Some(train.clone());
    }
    let mut later = false;
    for i in 0..train.riders.len() {
        if train.riders[i].done {
            continue;
        }
        let entry = line
            .candidates
            .iter()
            .find(|c| c.name == train.riders[i].name);
        let (end, told) =
            captured(|| land_rider(work, repo, &train, &train.riders[i], entry, base));
        let name = train.riders[i].name.clone();
        said.lines(&name, told);
        match end? {
            RiderEnd::Landed => {
                said.say(&name, Tone::Good, format!("landed with {}", train.label()));
                line.outcome(&name, Outcome::Landed(String::new()));
            }
            RiderEnd::Park(state) => {
                said.say(&name, Tone::Warn, format!("parked: {}", state.text()));
                line.outcome(&name, Outcome::Park(state));
            }
            RiderEnd::Requeue => line.outcome(&name, Outcome::Requeue),
            RiderEnd::Later => {
                later = true;
                continue;
            }
        }
        train.riders[i].done = true;
        line.train = Some(train.clone());
    }
    if later {
        train.message = "landing: the forge has not marked every MR merged yet".to_string();
        line.train = Some(train);
        return Ok(false);
    }
    said.say(
        &tag,
        Tone::Good,
        format!(
            "{} landed: {} is at {}",
            train.label(),
            base.branch,
            short(&train.head)
        ),
    );
    line.train = None;
    Ok(true)
}

/// Marks `rider` of the landed `train` merged at its head, as `--direct`
/// does ([`Lander::mark_merged`]), and removes its workspace when clean
/// (unless its `entry` has `--keep`). One whose head moved meanwhile is
/// queued again: the train landed only what it merged.
fn land_rider(
    work: &Work,
    repo: &str,
    train: &Train,
    rider: &Rider,
    entry: Option<&Entry>,
    base: &FetchedBase,
) -> Result<RiderEnd> {
    let which = rider.name.clone();
    let info = work
        .reader
        .pr(repo, rider.mr)?
        .with_context(|| format!("{which}: {}", work.reader.not_found()))?;
    let branch_before = info.head_ref.clone();
    match &info.state {
        PrState::Merged { .. } => {}
        PrState::ClosedUnmerged => {
            return Ok(RiderEnd::Park(EntryState::Stopped {
                waits: Stopper::Anyone,
                reason: format!(
                    "{which} is closed without merging, but {} landed its head {}: reopen it, \
                     then swl land it again to mark it merged",
                    train.label(),
                    short(&rider.head)
                ),
            }));
        }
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
            return Ok(RiderEnd::Requeue);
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
                Step::Progress | Step::Done | Step::Planned(_) => {}
                Step::Stop(Waits::Nobody, _) => return Ok(RiderEnd::Later),
                Step::Stop(waits, reason) => {
                    let waits = match waits {
                        Waits::Owner => Stopper::Owner,
                        _ => Stopper::Anyone,
                    };
                    return Ok(RiderEnd::Park(EntryState::Stopped { waits, reason }));
                }
            }
        }
    }
    if let Some(e) = entry {
        remove_workspace(work, e, &branch_before)?;
    }
    Ok(RiderEnd::Landed)
}

/// Removes the workspace of the landed entry `e` (whose MR's branch was
/// `branch`) when it is clean, as `swl land` does; kept with `--keep`.
fn remove_workspace(work: &Work, e: &Entry, branch: &str) -> Result<()> {
    let dir: Option<PathBuf> = match &e.target {
        EntryTarget::Workspace { path } => Some(path.clone()),
        EntryTarget::Mr { workspace, .. } => {
            workspace_location::for_land_from(work.config, work.cwd, branch, workspace.as_deref())
                .ok()
        }
        EntryTarget::Bump { .. } => None,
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

    #[test]
    fn consumer_mrs_without_entries_board_and_the_rest_lands_on_its_own() {
        assert_eq!(boards(&mr("swan-lake#1", &[])), Some("swan-lake"));
        assert_eq!(boards(&mr("nixos-config#4", &[])), Some("nixos-config"));
        assert_eq!(boards(&mr("swan-lake#2", &["swan-lake-common#5"])), None);
        assert_eq!(boards(&mr("swan-lake-common#5", &[])), None);
        let mut direct = mr("swan-lake#3", &[]);
        direct.direct = true;
        assert_eq!(boards(&direct), None);
        let mut forced = mr("swan-lake#3", &[]);
        forced.force = true;
        assert_eq!(boards(&forced), None);
        let mut with = mr("swan-lake#3", &[]);
        with.lands_with = Some("swan-lake#9".into());
        assert_eq!(boards(&with), None);
        assert_eq!(boards(&Entry::new(&Item::bump(true), 1)), None);
        let mut ws = Item::workspace(Path::new("/w/SL-1-x"));
        ws.consumers.insert("swan-lake".into());
        assert_eq!(boards(&Entry::new(&ws, 1)), Some("swan-lake"));
        ws.consumers.insert("nixos-config".into());
        assert_eq!(boards(&Entry::new(&ws, 1)), None, "two consumers");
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
            g(&["commit", "-qam", name]);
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

    fn rider(name: &str, head: &str) -> Rider {
        Rider {
            name: name.into(),
            mr: 1,
            head: head.into(),
            title: "t".into(),
            done: false,
        }
    }

    #[test]
    fn a_trains_row_names_its_mr_or_its_branch_until_the_mr_is_opened() {
        let mut train = Train {
            repo: "nixos-config".into(),
            number: 3,
            base: "b".into(),
            head: "h".into(),
            riders: vec![rider("nixos-config#1", "a")],
            mr: 0,
            builds: 1,
            landing: false,
            message: "CI pending".into(),
            began_at: 100,
        };
        let row = train.row(162);
        assert_eq!(row.name, "swl-train/nixos-config");
        assert_eq!(row.lane, "nixos-config");
        assert_eq!(row.message, "train 3: CI pending; nixos-config#1");
        assert_eq!(row.elapsed, Some(Duration::from_secs(62)));
        train.mr = 7;
        let row = train.row(162);
        assert_eq!(row.name, MrRef::new("nixos-config", 7).link());
        assert_eq!(
            anstream::adapter::strip_str(&row.name).to_string(),
            "nixos-config#7"
        );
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
        let with = conflicts_with(&fb, &[rider("x#1", &a)], &c).unwrap();
        assert_eq!(with, "x#1, ahead of it in the train");
        // On a base that changed `one` too, master is the one.
        let fb = fetched(&dir, &c);
        assert_eq!(conflicts_with(&fb, &[], &a).unwrap(), "master");
    }
}
