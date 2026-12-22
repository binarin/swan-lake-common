//! The lander's queue: `queue.json` in the lander's directory, the
//! entries in the order they land in their lanes, each with what it lands
//! (the [`Item`] that `swl land` read for it), its flags and how it
//! stands; the bump due when the queue drains; the entry whose run is in
//! flight; the entries that left the queue lately.
//!
//! Every change is a read, change and write under the queue's lock
//! ([`update`]), by `swl land` (queueing, `--drop`, `--bump`) and by the
//! lander (how its entries stand), so that neither loses the other's. The
//! file is replaced whole (written aside, then renamed), so that a reader
//! without the lock ([`read`]) sees one or the other.
//!
//! An entry is live while it is queued, waits for nobody, lands with
//! another live entry, or rides a train; the lander runs those. One that
//! stopped (waiting for the owner or anyone), failed or was skipped stays
//! in the queue, parked, until `swl land` of it queues it again
//! ([`Queue::enqueue`]) or `--drop` removes it. One that landed leaves it.
//!
//! Beside the entries, the merge train that runs, one at a time, across
//! every repo ([`super::train`]). A queue written by an older swl reads:
//! its per-repo trains (`trains`) are dropped, their entries board the
//! next train, and a bump it made due after a landing is dropped.
//!
//! The file names its [`FORMAT`]; one without reads as this swl's. A swl
//! that finds a newer format than its own reads nothing and writes nothing
//! ([`NewerQueue`]): it says to update swl.

use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    follow::{
        Flags, Item, State, Target,
        display::{TableRow, duration_text},
        plan,
    },
    mr_ref::MrRef,
    status::Waits,
    style::Tone,
};

use super::{
    paths::Paths,
    train::{self, Train},
};

/// How many of the entries that left the queue it keeps, for `land --follow`.
const FINISHED_KEPT: usize = 50;

/// The format of the queue file that this swl writes. Raise it when a
/// queue that this swl writes would not read right in a swl of the format
/// before (a new kind of state, a field whose meaning changes), so that
/// such a swl says to update instead of misreading it.
pub(crate) const FORMAT: u32 = 2;

/// The queue file is from a newer swl, of format `format`, which this one
/// cannot read.
#[derive(Debug)]
pub(crate) struct NewerQueue {
    pub(crate) format: u32,
}

impl std::fmt::Display for NewerQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "the lander queue is from a newer swl (format {}): update swl",
            self.format
        )
    }
}

impl std::error::Error for NewerQueue {}

/// The lander's queue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Queue {
    /// In the order they land in their lanes.
    #[serde(default)]
    pub(crate) entries: Vec<Entry>,
    /// The bump due once no other entry is live: asked for (`--bump`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "asked_bump"
    )]
    pub(crate) bump: Option<BumpDue>,
    /// The entry whose run is in flight; `views` while the lander updates
    /// the views after a landing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) running: Option<String>,
    /// The entries that left the queue lately, the newest last.
    #[serde(default)]
    pub(crate) finished: Vec<Finished>,
    /// The trains that landed lately, the newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) landed_trains: Vec<LandedTrain>,
    /// The train that runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) train: Option<Train>,
    /// How many trains the lander has formed: the last one's number.
    #[serde(default)]
    pub(crate) trains_formed: u64,
}

/// A bump that is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum BumpDue {
    /// `swl land --bump`: also when no consumer is behind.
    Forced,
}

/// The bump due as a queue has it: one asked for; the one an older swl
/// made due after a landing (`if-behind`) is none, the train relocking the
/// consumers instead.
fn asked_bump<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<BumpDue>, D::Error> {
    let due: Option<String> = Option::deserialize(d)?;
    Ok(due.filter(|d| d == "forced").map(|_| BumpDue::Forced))
}

/// One entry of the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    /// The MR, `repo#N`, or the workspace's name; `bump` for the bump.
    pub(crate) name: String,
    pub(crate) target: EntryTarget,
    /// The consumer repos whose MRs it merges: its lanes.
    #[serde(default)]
    pub(crate) consumers: BTreeSet<String>,
    /// The MRs, `repo#N`, that its `swl.toml` entries name.
    #[serde(default)]
    pub(crate) manifest: BTreeSet<String>,
    /// Its own MR, `repo#N`, when it is one.
    #[serde(default)]
    pub(crate) own: Option<String>,
    /// The entry it lands with ([`plan::fold`]).
    #[serde(default)]
    pub(crate) lands_with: Option<String>,
    #[serde(default)]
    pub(crate) direct: bool,
    #[serde(default)]
    pub(crate) force: bool,
    #[serde(default)]
    pub(crate) keep: bool,
    pub(crate) state: EntryState,
    /// Counts the changes `swl land` made to it, so that the lander takes
    /// them up.
    #[serde(default)]
    pub(crate) generation: u64,
    /// Seconds since the epoch.
    pub(crate) queued_at: u64,
    /// When its first run since it was queued began.
    #[serde(default)]
    pub(crate) began_at: Option<u64>,
    /// When it was parked.
    #[serde(default)]
    pub(crate) settled_at: Option<u64>,
}

/// What an entry lands, as [`Target`] names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum EntryTarget {
    Workspace {
        path: PathBuf,
    },
    Mr {
        from: String,
        #[serde(default)]
        workspace: Option<PathBuf>,
    },
    Bump {
        only_if_behind: bool,
    },
}

/// How an entry stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum EntryState {
    /// Not run yet, or to run again.
    Queued,
    /// Its next step waits for nobody: the message of its last run.
    Waiting { message: String },
    /// It lands with this entry.
    LandsWith { with: String },
    /// Its next step waits for the owner or for anyone: parked.
    Stopped { waits: Stopper, reason: String },
    /// Its runs failed: parked.
    Failed { error: String },
    /// Not run: it needs an MR of an entry that did not land, or lands
    /// with one that did not; parked.
    Skipped { reason: String },
    /// It rides the train, which says `message`.
    InTrain { message: String },
}

/// Whom a stopped entry waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Stopper {
    Owner,
    Anyone,
}

/// An entry that left the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Finished {
    pub(crate) name: String,
    /// `landed`, `nothing to land`, `done` (the bump), `dropped`.
    pub(crate) outcome: String,
    /// What it said, if anything.
    #[serde(default)]
    pub(crate) message: String,
    pub(crate) at: u64,
    /// When it was queued (last), for one that the lander landed: none for
    /// one that landed before, or did not land.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) queued_at: Option<u64>,
    /// The MRs, `repo#N`, that its `swl.toml` entries named, for one that
    /// the lander landed.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) manifest: BTreeSet<String>,
}

/// A train that landed. Times in seconds since the epoch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LandedTrain {
    pub(crate) number: u64,
    /// Its legs' repos.
    pub(crate) repos: Vec<String>,
    /// The MRs it landed, `repo#N`.
    pub(crate) mrs: Vec<String>,
    /// Its first build.
    pub(crate) began_at: u64,
    /// The push of its last master.
    pub(crate) pushed_at: u64,
    /// When it ended, its MRs marked merged.
    pub(crate) at: u64,
}

impl EntryState {
    /// Whether the lander runs the entry.
    pub(crate) fn live(&self) -> bool {
        matches!(
            self,
            EntryState::Queued
                | EntryState::Waiting { .. }
                | EntryState::LandsWith { .. }
                | EntryState::InTrain { .. }
        )
    }

    /// `stopped (owner): <reason>`, as `swl land` says it.
    pub(crate) fn text(&self) -> String {
        let (stage, _, message) = self.stage();
        match message.is_empty() {
            true => stage.to_string(),
            false => format!("{stage}: {message}"),
        }
    }

    /// Its stage, tone and message, for a row.
    pub(crate) fn stage(&self) -> (&'static str, Tone, String) {
        match self {
            EntryState::Queued => ("queued", Tone::Plain, String::new()),
            EntryState::Waiting { message } => ("waits: nobody", Tone::Nobody, message.clone()),
            EntryState::LandsWith { with } => ("lands with", Tone::Plain, with.clone()),
            EntryState::Stopped {
                waits: Stopper::Owner,
                reason,
            } => ("stopped (owner)", Tone::Owner, reason.clone()),
            EntryState::Stopped {
                waits: Stopper::Anyone,
                reason,
            } => ("stopped (anyone)", Tone::Warn, reason.clone()),
            EntryState::Failed { error } => ("failed", Tone::Error, error.clone()),
            EntryState::Skipped { reason } => ("skipped", Tone::Warn, reason.clone()),
            EntryState::InTrain { message } => ("in train", Tone::Plain, message.clone()),
        }
    }

    /// The follow engine's state that it stands for, for an exit status
    /// ([`crate::follow::exit_code`]).
    pub(crate) fn follow_state(&self) -> State {
        match self {
            EntryState::Queued => State::Queued,
            EntryState::Waiting { message } => State::Waiting(message.clone()),
            EntryState::LandsWith { with } => State::LandsWith(with.clone()),
            EntryState::Stopped { waits, reason } => {
                let waits = match waits {
                    Stopper::Owner => Waits::Owner,
                    Stopper::Anyone => Waits::Anyone,
                };
                State::Stuck(waits, reason.clone())
            }
            EntryState::Failed { error } => State::Failed(error.clone()),
            EntryState::Skipped { reason } => State::Skipped(reason.clone()),
            EntryState::InTrain { message } => State::Waiting(message.clone()),
        }
    }
}

impl Entry {
    /// The entry of `item`, queued at `now`.
    pub(crate) fn new(item: &Item, now: u64) -> Self {
        let mut entry = Self {
            name: item.name.clone(),
            target: EntryTarget::Bump {
                only_if_behind: true,
            },
            consumers: BTreeSet::new(),
            manifest: BTreeSet::new(),
            own: None,
            lands_with: None,
            direct: false,
            force: false,
            keep: false,
            state: EntryState::Queued,
            generation: 0,
            queued_at: now,
            began_at: None,
            settled_at: None,
        };
        entry.take(item);
        entry
    }

    /// Takes what `item` lands and its flags; whether that changed.
    fn take(&mut self, item: &Item) -> bool {
        let target = match &item.target {
            Target::Workspace(path) => EntryTarget::Workspace { path: path.clone() },
            Target::Mr { from, workspace } => EntryTarget::Mr {
                from: from.clone(),
                workspace: workspace.clone(),
            },
            Target::Bump { only_if_behind } => EntryTarget::Bump {
                only_if_behind: *only_if_behind,
            },
            // Never queued: `swl land` says it landed.
            Target::Gone { .. } => return false,
        };
        let before = self.clone();
        self.target = target;
        self.consumers = item.consumers.clone();
        self.manifest = item.entries.clone();
        self.own = item.own.clone();
        self.direct = item.flags.direct;
        self.force = item.flags.force;
        self.keep = item.flags.keep;
        *self != before
    }

    /// The item it lands.
    pub(crate) fn item(&self) -> Item {
        let target = match &self.target {
            EntryTarget::Workspace { path } => Target::Workspace(path.clone()),
            EntryTarget::Mr { from, workspace } => Target::Mr {
                from: from.clone(),
                workspace: workspace.clone(),
            },
            EntryTarget::Bump { only_if_behind } => Target::Bump {
                only_if_behind: *only_if_behind,
            },
        };
        Item {
            name: self.name.clone(),
            target,
            consumers: self.consumers.clone(),
            entries: self.manifest.clone(),
            own: self.own.clone(),
            lands_with: self.lands_with.clone(),
            flags: self.flags(),
        }
    }

    pub(crate) fn flags(&self) -> Flags {
        Flags {
            direct: self.direct,
            force: self.force,
            keep: self.keep,
        }
    }

    pub(crate) fn is_bump(&self) -> bool {
        matches!(self.target, EntryTarget::Bump { .. })
    }

    /// Its lanes: its consumer repos; its name without one.
    pub(crate) fn lanes(&self) -> Vec<&str> {
        match self.consumers.is_empty() {
            true => vec![self.name.as_str()],
            false => self.consumers.iter().map(String::as_str).collect(),
        }
    }

    /// Queued again: its runs and how it stood forgotten.
    fn rearm(&mut self, now: u64) {
        self.state = match &self.lands_with {
            Some(with) => EntryState::LandsWith { with: with.clone() },
            None => EntryState::Queued,
        };
        self.queued_at = now;
        self.began_at = None;
        self.settled_at = None;
        self.generation += 1;
    }

    /// Its flags, said as the command line gives them.
    fn flags_text(&self) -> String {
        let mut out = Vec::new();
        if self.force {
            out.push("--force");
        } else if self.direct {
            out.push("--direct");
        }
        if self.keep {
            out.push("--keep");
        }
        out.join(" ")
    }
}

impl Queue {
    /// Whether the lander has work: a live entry, or a bump due.
    pub(crate) fn has_work(&self) -> bool {
        self.bump.is_some() || self.entries.iter().any(|e| e.state.live())
    }

    /// The entry named `name`: by its name, else ignoring case.
    pub(crate) fn find(&self, name: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.name == name)
            .or_else(|| {
                self.entries
                    .iter()
                    .position(|e| e.name.eq_ignore_ascii_case(name))
            })
    }

    /// Queues `items` (in their order, which [`plan::order`] gave them),
    /// at `now`, each with its flags: a new one after the others, the end
    /// of its lanes; a parked one queued again, after the others too, with
    /// the flags given now, and so the entries that landed with it; a live
    /// one takes the flags given besides its own, effective at its next
    /// run. With `--direct` (or `--force`), each goes first in its lanes.
    /// What it did with each: the entry's name, the tone and the text.
    pub(crate) fn enqueue(&mut self, items: &[Item], now: u64) -> Vec<(String, Tone, String)> {
        let mut said = Vec::new();
        for item in items {
            let jumps = item.flags.direct || item.flags.force;
            let (i, tone, text) = match self.find(&item.name) {
                None => {
                    self.entries.push(Entry::new(item, now));
                    (self.entries.len() - 1, Tone::Good, "queued".to_string())
                }
                Some(i) if self.entries[i].state.live() => {
                    let e = &mut self.entries[i];
                    let mut wanted = item.clone();
                    wanted.flags = Flags {
                        direct: e.direct || item.flags.direct,
                        force: e.force || item.flags.force,
                        keep: e.keep || item.flags.keep,
                    };
                    let flags_before = e.flags();
                    if e.take(&wanted) {
                        e.generation += 1;
                    }
                    let text = match e.flags() == flags_before {
                        true => format!("already queued ({})", e.state.text()),
                        false => format!("already queued; {} from its next run", e.flags_text()),
                    };
                    (i, Tone::Plain, text)
                }
                Some(i) => {
                    let mut e = self.entries.remove(i);
                    let was = e.state.text();
                    e.take(item);
                    e.rearm(now);
                    let name = e.name.clone();
                    self.entries.push(e);
                    for other in &mut self.entries {
                        if other.lands_with.as_deref() == Some(name.as_str()) && !other.state.live()
                        {
                            other.rearm(now);
                        }
                    }
                    let text = format!("queued again (it was {was})");
                    (self.entries.len() - 1, Tone::Good, text)
                }
            };
            let text = match jumps && self.move_to_lane_front(i) {
                true => format!("{text}; first in its lanes"),
                false => text,
            };
            said.push((item.name.clone(), tone, text));
        }
        self.fold();
        said
    }

    /// Moves entry `i` before the first live entry that shares a lane with
    /// it; whether it moved.
    fn move_to_lane_front(&mut self, i: usize) -> bool {
        let lanes: Vec<String> = self.entries[i]
            .lanes()
            .into_iter()
            .map(String::from)
            .collect();
        let first = (0..i).find(|&j| {
            let e = &self.entries[j];
            e.state.live() && !e.is_bump() && e.lanes().iter().any(|l| lanes.iter().any(|m| m == l))
        });
        let Some(j) = first else {
            return false;
        };
        let e = self.entries.remove(i);
        self.entries.insert(j, e);
        true
    }

    /// Folds each live MR of common that has not begun into the first
    /// live entry whose `swl.toml` names it ([`plan::fold`]); one that no
    /// longer lands with another is queued on its own.
    fn fold(&mut self) {
        let live: Vec<usize> = (0..self.entries.len())
            .filter(|&i| self.entries[i].state.live() && !self.entries[i].is_bump())
            .collect();
        let mut items: Vec<Item> = live
            .iter()
            .map(|&i| {
                let mut item = self.entries[i].item();
                if self.entries[i].began_at.is_none() {
                    item.lands_with = None;
                }
                item
            })
            .collect();
        plan::fold(&mut items);
        for (k, &i) in live.iter().enumerate() {
            let e = &mut self.entries[i];
            if e.began_at.is_some() || e.lands_with == items[k].lands_with {
                continue;
            }
            e.lands_with = items[k].lands_with.clone();
            e.state = match &e.lands_with {
                Some(with) => EntryState::LandsWith { with: with.clone() },
                None => EntryState::Queued,
            };
            e.generation += 1;
        }
    }

    /// Removes the entry named `name` (`--drop`), at `now`; how it stood,
    /// `None` when there is none. Those that landed with it are queued on
    /// their own; dropping the bump drops the bump due too.
    pub(crate) fn drop_entry(&mut self, name: &str, now: u64) -> Option<String> {
        let i = self.find(name)?;
        let e = self.entries.remove(i);
        if e.is_bump() {
            self.bump = None;
        }
        for other in &mut self.entries {
            if other.lands_with.as_deref() == Some(e.name.as_str()) {
                other.lands_with = None;
                other.rearm(now);
            }
        }
        self.fold();
        self.finish(&e.name, "dropped", "", None, now);
        Some(e.state.text())
    }

    /// `swl land --bump`: the bump runs once no other entry is live, also
    /// when no consumer is behind. What it says.
    pub(crate) fn request_bump(&mut self) -> String {
        match self.entries.iter().position(Entry::is_bump) {
            Some(i) if self.entries[i].state.live() => {
                let e = &mut self.entries[i];
                if e.target
                    != (EntryTarget::Bump {
                        only_if_behind: false,
                    })
                {
                    e.target = EntryTarget::Bump {
                        only_if_behind: false,
                    };
                    e.generation += 1;
                }
                "already queued; it bumps also when no consumer is behind".to_string()
            }
            parked => {
                if let Some(i) = parked {
                    self.entries.remove(i);
                }
                self.bump = Some(BumpDue::Forced);
                "queued: swl bump once no other entry is live, also when no consumer is behind"
                    .to_string()
            }
        }
    }

    /// Records that the entry `name`, queued at `queued_at` when it
    /// landed, left the queue with `outcome` at `now`.
    pub(crate) fn finish(
        &mut self,
        name: &str,
        outcome: &str,
        message: &str,
        queued_at: Option<u64>,
        now: u64,
    ) {
        self.finished.push(Finished {
            name: name.to_string(),
            outcome: outcome.to_string(),
            message: message.to_string(),
            at: now,
            queued_at,
            manifest: BTreeSet::new(),
        });
        let over = self.finished.len().saturating_sub(FINISHED_KEPT);
        self.finished.drain(..over);
    }

    /// Records that the entry `e` landed at `now`, as [`Queue::finish`]
    /// does, with the MRs its `swl.toml` named.
    pub(crate) fn finish_landed(
        &mut self,
        e: &Entry,
        outcome: &str,
        message: &str,
        queued_at: Option<u64>,
        now: u64,
    ) {
        self.finish(&e.name, outcome, message, queued_at, now);
        if let Some(f) = self.finished.last_mut() {
            f.manifest = e.manifest.clone();
        }
    }

    /// Records that the train `landed` landed.
    pub(crate) fn train_landed(&mut self, landed: LandedTrain) {
        self.landed_trains.push(landed);
        let over = self.landed_trains.len().saturating_sub(FINISHED_KEPT);
        self.landed_trains.drain(..over);
    }

    /// The entry that lands on its own and holds back the next train: the
    /// first live one that does not board it, which the lander runs before
    /// any train forms.
    fn holding_trains(&self) -> Option<&str> {
        self.entries
            .iter()
            .find(|o| {
                o.state.live()
                    && !matches!(o.state, EntryState::LandsWith { .. })
                    && !train::boards(self, o)
            })
            .map(|o| o.name.as_str())
    }

    /// The rows of the entries at `now` (seconds since the epoch), for
    /// `swl ls` and `land --follow`: first, with `since`, those that left the
    /// queue at `since` or later (one that landed with the time from its
    /// queueing to its landing), and the trains that landed since then
    /// (with the time from their first build to the push of their last
    /// master); then the train that runs, but for a train of one queued
    /// MR, whose row says how the train stands. Each MR that an entry's
    /// `swl.toml` names and that is no entry of its own follows that entry,
    /// as it stands. A parked entry that was parked before `since` (any,
    /// without `since`) says how long ago, so that its reason is not read
    /// as the outcome of the run being followed.
    pub(crate) fn rows(&self, now: u64, since: Option<u64>) -> Vec<TableRow> {
        let mut out: Vec<TableRow> = Vec::new();
        let shown: Vec<&Finished> = match since {
            Some(since) => self.finished.iter().filter(|f| f.at >= since).collect(),
            None => Vec::new(),
        };
        let mut own_rows: BTreeSet<&str> = shown.iter().map(|f| f.name.as_str()).collect();
        for e in &self.entries {
            own_rows.insert(&e.name);
            own_rows.extend(e.own.as_deref());
        }
        if let Some(since) = since {
            for f in &shown {
                let tone = match f.outcome.as_str() {
                    "dropped" => Tone::Plain,
                    _ => Tone::Good,
                };
                let queued_at = f.queued_at;
                let message = match (queued_at, f.message.is_empty()) {
                    (Some(_), true) => "from queued to landed".to_string(),
                    (Some(_), false) => format!("from queued to landed; {}", f.message),
                    (None, _) => f.message.clone(),
                };
                out.push(TableRow {
                    name: f.name.clone(),
                    lane: String::new(),
                    stage: f.outcome.clone(),
                    tone,
                    message,
                    elapsed: queued_at.map(|q| Duration::from_secs(f.at.saturating_sub(q))),
                    change: f.name != BUMP,
                    sub: false,
                });
                let by = out[out.len() - 1].clone();
                let why = match queued_at {
                    Some(_) => "; from queued to landed",
                    None => "",
                };
                out.extend(brought_in(&by, why, &f.manifest, &mut own_rows));
            }
            for t in self.landed_trains.iter().filter(|t| t.at >= since) {
                out.push(TableRow {
                    name: format!("train {}", t.number),
                    lane: t.repos.join(", "),
                    stage: "landed".to_string(),
                    tone: Tone::Good,
                    message: format!(
                        "from its first build to the push of master, landing {}",
                        t.mrs.join(", ")
                    ),
                    elapsed: Some(Duration::from_secs(t.pushed_at.saturating_sub(t.began_at))),
                    change: false,
                    sub: false,
                });
            }
        }
        for e in &self.entries {
            let (stage, tone, message) = match (&self.running, &e.state) {
                (Some(r), state) if *r == e.name => {
                    let (_, _, message) = state.stage();
                    ("running", Tone::Plain, message)
                }
                (_, EntryState::Queued) => match (&self.train, train::boards(self, e)) {
                    (Some(t), true) => (
                        "queued",
                        Tone::Plain,
                        format!("for the train after train {}", t.number),
                    ),
                    (None, true) => match self.holding_trains() {
                        Some(holder) => ("queued", Tone::Plain, format!("waits for {holder}")),
                        None => ("queued", Tone::Plain, e.flags_text()),
                    },
                    _ => ("queued", Tone::Plain, e.flags_text()),
                },
                (_, state) => {
                    let (stage, tone, message) = state.stage();
                    let before = |&at: &u64| !state.live() && since.is_none_or(|s| at < s);
                    match e.settled_at.filter(before) {
                        Some(at) => (stage, tone, parked_ago(now, at, &message)),
                        None => (stage, tone, message),
                    }
                }
            };
            let elapsed = e
                .began_at
                .map(|b| Duration::from_secs(e.settled_at.unwrap_or(now).saturating_sub(b)));
            out.push(TableRow {
                name: e.item().shown_name(),
                lane: match e.is_bump() {
                    true => "every repo".to_string(),
                    false => e.lanes().join(", "),
                },
                stage: stage.to_string(),
                tone,
                message,
                elapsed,
                change: !e.is_bump(),
                sub: false,
            });
            let by = out[out.len() - 1].clone();
            out.extend(brought_in(&by, "", &e.manifest, &mut own_rows));
        }
        if let Some(t) = &self.train
            && !self.entries.iter().any(|e| t.only_mr_of(&e.name))
        {
            out.extend(t.rows(now));
        }
        out
    }
}

/// The rows of the MRs of `manifest`, named by the `swl.toml` of the
/// entry whose row is `by`, that have no row of their own yet (not in
/// `own_rows`, which takes them): each at the left edge, linked, as `by`
/// stands, saying why it is aboard, then `more`.
fn brought_in<'a>(
    by: &TableRow,
    more: &str,
    manifest: &'a BTreeSet<String>,
    own_rows: &mut BTreeSet<&'a str>,
) -> Vec<TableRow> {
    manifest
        .iter()
        .filter(|mr| own_rows.insert(mr.as_str()))
        .map(|mr| {
            let shown = match crate::start::parse_from(mr) {
                Ok((repo, n)) => MrRef::new(repo, n).link(),
                Err(_) => mr.clone(),
            };
            TableRow {
                name: shown,
                message: format!("with {} (its swl.toml){more}", by.name),
                change: false,
                sub: true,
                ..by.clone()
            }
        })
        .collect()
}

/// `parked 1h02m ago: <message>`, for an entry parked at `at`.
fn parked_ago(now: u64, at: u64, message: &str) -> String {
    let ago = duration_text(Duration::from_secs(now.saturating_sub(at)));
    match message.is_empty() {
        true => format!("parked {ago} ago"),
        false => format!("parked {ago} ago: {message}"),
    }
}

/// The bump entry's name.
pub(crate) const BUMP: &str = "bump";

/// The queue at `paths` as it is now; empty when there is none. A
/// [`NewerQueue`] error when a newer swl wrote it.
pub(crate) fn read(paths: &Paths) -> Result<Queue> {
    let path = paths.queue();
    match fs::read_to_string(&path) {
        Ok(text) => match parse(&text, FORMAT) {
            Err(e) if !e.is::<NewerQueue>() => {
                Err(e.context(format!("reading the lander's queue {}", path.display())))
            }
            parsed => parsed,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Queue::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The queue file's format, as it names it.
#[derive(Deserialize)]
struct FormatOf {
    #[serde(default)]
    format: Option<u32>,
}

/// The queue file as written, its format first.
#[derive(Serialize)]
struct OnDisk<'a> {
    format: u32,
    #[serde(flatten)]
    queue: &'a Queue,
}

/// The queue of the file `text`, read by a swl of format `known`: a
/// [`NewerQueue`] error, before anything else is read, when the file names
/// a newer format; one that names none is of `known`.
fn parse(text: &str, known: u32) -> Result<Queue> {
    let format = serde_json::from_str::<FormatOf>(text)?
        .format
        .unwrap_or(known);
    if format > known {
        return Err(NewerQueue { format }.into());
    }
    Ok(serde_json::from_str(text)?)
}

/// Changes the queue at `paths` with `change`, under the queue's lock;
/// written when it changed. `change`'s answer.
pub(crate) fn update<R>(paths: &Paths, change: impl FnOnce(&mut Queue) -> R) -> Result<R> {
    paths.make_dir()?;
    let lock_path = paths.queue_lock();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    lock.lock()
        .with_context(|| format!("locking {}", lock_path.display()))?;
    let answer = (|| {
        let before = read(paths)?;
        let mut queue = before.clone();
        let answer = change(&mut queue);
        if queue != before {
            write(paths, &queue)?;
        }
        Ok(answer)
    })();
    let _ = lock.unlock();
    answer
}

/// Writes `queue` at `paths`: aside, then renamed over the queue.
fn write(paths: &Paths, queue: &Queue) -> Result<()> {
    let path = paths.queue();
    let aside = path.with_extension(format!("json.{}", std::process::id()));
    let text = serde_json::to_string_pretty(&OnDisk {
        format: FORMAT,
        queue,
    })?;
    fs::write(&aside, text + "\n").with_context(|| format!("writing {}", aside.display()))?;
    fs::rename(&aside, &path).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::TempDir;

    /// The item of the MR `from`, whose `swl.toml` names `manifest`.
    pub(crate) fn mr(from: &str, manifest: &[&str]) -> Item {
        let mut item = Item::mr(from, None);
        item.consumers
            .insert(from.split_once('#').unwrap().0.to_string());
        item.own = Some(from.to_string());
        item.entries = manifest.iter().map(|m| m.to_string()).collect();
        item
    }

    fn direct(mut item: Item) -> Item {
        item.flags.direct = true;
        item
    }

    fn names(q: &Queue) -> Vec<&str> {
        q.entries.iter().map(|e| e.name.as_str()).collect()
    }

    fn texts(said: Vec<(String, Tone, String)>) -> Vec<String> {
        said.into_iter()
            .map(|(n, _, t)| format!("{n}: {t}"))
            .collect()
    }

    fn stop(q: &mut Queue, name: &str) {
        let i = q.find(name).unwrap();
        q.entries[i].state = EntryState::Stopped {
            waits: Stopper::Owner,
            reason: "merge it".into(),
        };
        q.entries[i].began_at = Some(5);
        q.entries[i].settled_at = Some(9);
    }

    #[test]
    fn a_new_entry_joins_the_end_and_direct_jumps_to_the_front_of_its_lane() {
        let mut q = Queue::default();
        let said = q.enqueue(&[mr("swan-lake#1", &[]), mr("nixos-config#2", &[])], 100);
        assert_eq!(
            texts(said),
            ["swan-lake#1: queued", "nixos-config#2: queued"]
        );
        q.enqueue(&[mr("swan-lake#3", &[])], 101);
        assert_eq!(names(&q), ["swan-lake#1", "nixos-config#2", "swan-lake#3"]);
        // --direct: first in its lane, ahead of the other lanes' entries
        // only where they come first anyway.
        let said = q.enqueue(&[direct(mr("swan-lake#4", &[]))], 102);
        assert_eq!(texts(said), ["swan-lake#4: queued; first in its lanes"]);
        assert_eq!(
            names(&q),
            [
                "swan-lake#4",
                "swan-lake#1",
                "nixos-config#2",
                "swan-lake#3"
            ]
        );
        assert!(q.entries[0].direct);
        assert!(q.has_work());
    }

    #[test]
    fn queueing_a_live_entry_again_adds_its_flags_from_its_next_run() {
        let mut q = Queue::default();
        q.enqueue(&[mr("swan-lake#1", &[]), mr("swan-lake#3", &[])], 100);
        let generation = q.entries[1].generation;
        let said = q.enqueue(&[mr("swan-lake#3", &[])], 101);
        assert_eq!(texts(said), ["swan-lake#3: already queued (queued)"]);
        assert_eq!(q.entries[1].generation, generation);
        let mut forced = mr("swan-lake#3", &[]);
        forced.flags.force = true;
        let said = q.enqueue(&[forced], 102);
        assert_eq!(
            texts(said),
            ["swan-lake#3: already queued; --force from its next run; first in its lanes"]
        );
        assert_eq!(names(&q), ["swan-lake#3", "swan-lake#1"]);
        assert!(q.entries[0].force);
        assert!(q.entries[0].generation > generation);
        // Flags given before stay.
        q.enqueue(&[mr("swan-lake#3", &[])], 103);
        assert!(q.entries[0].force);
    }

    #[test]
    fn a_parked_entry_stays_until_queued_again_with_the_flags_given_then() {
        let mut q = Queue::default();
        let mut first = mr("swan-lake#1", &[]);
        first.flags.keep = true;
        q.enqueue(&[first, mr("nixos-config#2", &[])], 100);
        stop(&mut q, "swan-lake#1");
        assert!(q.has_work());
        stop(&mut q, "nixos-config#2");
        assert!(!q.has_work(), "parked entries are no work");
        let said = q.enqueue(&[mr("swan-lake#1", &[])], 200);
        assert_eq!(
            texts(said),
            ["swan-lake#1: queued again (it was stopped (owner): merge it)"]
        );
        assert_eq!(names(&q), ["nixos-config#2", "swan-lake#1"]);
        let e = &q.entries[1];
        assert_eq!(e.state, EntryState::Queued);
        assert_eq!(
            (e.keep, e.began_at, e.settled_at, e.queued_at),
            (false, None, None, 200)
        );
        // Dropped: gone, and said so for land --follow.
        assert_eq!(
            q.drop_entry("NIXOS-CONFIG#2", 300).as_deref(),
            Some("stopped (owner): merge it")
        );
        assert_eq!(names(&q), ["swan-lake#1"]);
        assert_eq!(q.drop_entry("nixos-config#2", 300), None);
        let rows = q.rows(400, Some(300));
        assert_eq!(rows[0].name, "nixos-config#2");
        assert_eq!(rows[0].stage, "dropped");
        assert_eq!(rows[1].stage, "queued");
    }

    #[test]
    fn an_entry_parked_before_following_began_says_how_long_ago() {
        let mut q = Queue::default();
        q.enqueue(&[mr("swan-lake#1", &[]), mr("swan-lake#2", &[])], 1);
        stop(&mut q, "swan-lake#1");
        stop(&mut q, "swan-lake#2");
        q.entries[1].settled_at = Some(4000);
        let messages = |since| -> Vec<String> {
            q.rows(7209, since)
                .into_iter()
                .map(|r| format!("{} {}", r.name, r.message))
                .collect()
        };
        // Parked by the run being followed: its reason alone.
        assert_eq!(
            messages(Some(3000)),
            [
                "swan-lake#1 parked 2h00m ago: merge it",
                "swan-lake#2 merge it"
            ]
        );
        assert_eq!(
            messages(None),
            [
                "swan-lake#1 parked 2h00m ago: merge it",
                "swan-lake#2 parked 53m29s ago: merge it"
            ]
        );
    }

    #[test]
    fn what_landed_since_says_how_long_from_queued_and_a_train_from_its_first_build() {
        let mut q = Queue::default();
        q.finish("swan-lake#1", "landed", "", Some(100), 1000);
        q.finish("swan-lake#2", "landed", "merged already", None, 1000);
        q.finish("swan-lake#3", "landed", "", Some(50), 200);
        q.train_landed(LandedTrain {
            number: 4,
            repos: vec!["swan-lake-common".into(), "swan-lake".into()],
            mrs: vec!["swan-lake-common#5".into(), "swan-lake#1".into()],
            began_at: 300,
            pushed_at: 962,
            at: 1000,
        });
        let rows = q.rows(1000, Some(500));
        let said: Vec<(&str, &str, Option<u64>, &str)> = rows
            .iter()
            .map(|r| {
                let secs = r.elapsed.map(|d| d.as_secs());
                (r.name.as_str(), r.stage.as_str(), secs, r.message.as_str())
            })
            .collect();
        assert_eq!(
            said,
            [
                ("swan-lake#1", "landed", Some(900), "from queued to landed"),
                ("swan-lake#2", "landed", None, "merged already"),
                (
                    "train 4",
                    "landed",
                    Some(662),
                    "from its first build to the push of master, landing swan-lake-common#5, \
                     swan-lake#1"
                ),
            ]
        );
        assert_eq!(rows[2].lane, "swan-lake-common, swan-lake");
        // swl ls shows neither.
        assert!(q.rows(1000, None).is_empty());
    }

    #[test]
    fn a_common_mr_that_another_names_lands_with_it_and_on_its_own_once_that_is_dropped() {
        let mut q = Queue::default();
        q.enqueue(&[mr("swan-lake-common#5", &[])], 100);
        assert_eq!(q.entries[0].state, EntryState::Queued);
        q.enqueue(&[mr("swan-lake#10", &["swan-lake-common#5"])], 101);
        assert_eq!(
            q.entries[0].state,
            EntryState::LandsWith {
                with: "swan-lake#10".into()
            }
        );
        assert_eq!(
            q.entries[0].item().lands_with.as_deref(),
            Some("swan-lake#10")
        );
        // Parked with it, and queued again with it.
        stop(&mut q, "swan-lake#10");
        q.entries[0].state = EntryState::Skipped {
            reason: "it lands with swan-lake#10, which did not land".into(),
        };
        q.enqueue(&[mr("swan-lake#10", &["swan-lake-common#5"])], 200);
        assert_eq!(
            q.entries[0].state,
            EntryState::LandsWith {
                with: "swan-lake#10".into()
            }
        );
        q.drop_entry("swan-lake#10", 300);
        assert_eq!(q.entries[0].state, EntryState::Queued);
        assert_eq!(q.entries[0].lands_with, None);
    }

    #[test]
    fn an_mr_that_a_swl_toml_names_has_a_row_after_its_entry_unless_it_is_an_entry() {
        let said = |rows: Vec<TableRow>| -> Vec<(String, String, String)> {
            rows.into_iter()
                .map(|r| (r.name, r.stage, r.message))
                .collect()
        };
        let row = |name: &str, stage: &str, message: &str| {
            (name.to_string(), stage.to_string(), message.to_string())
        };
        let mut q = Queue::default();
        q.enqueue(
            &[
                mr("swan-lake-common#5", &[]),
                mr(
                    "swan-lake#10",
                    &["swan-lake-common#5", "swan-lake-common#6"],
                ),
                mr("nixos-config#11", &["swan-lake-common#6"]),
            ],
            100,
        );
        q.entries[1].state = EntryState::InTrain {
            message: "train 1: CI pending".into(),
        };
        q.entries[1].began_at = Some(110);
        let rows = q.rows(130, None);
        assert_eq!(rows[2].elapsed, Some(Duration::from_secs(20)));
        assert!(rows[2].sub && !rows[2].change);
        assert_eq!(
            said(rows),
            [
                row("swan-lake-common#5", "lands with", "swan-lake#10"),
                row("swan-lake#10", "in train", "train 1: CI pending"),
                row(
                    "swan-lake-common#6",
                    "in train",
                    "with swan-lake#10 (its swl.toml)"
                ),
                row("nixos-config#11", "queued", ""),
            ]
        );
        // Landed: in the summary with its entry's time from queued.
        let e = q.entries.remove(1);
        q.finish_landed(&e, "landed", "", Some(e.queued_at), 200);
        q.entries.remove(0);
        q.finish("swan-lake-common#5", "landed", "", Some(100), 200);
        let rows = q.rows(200, Some(150));
        assert_eq!(rows[1].elapsed, Some(Duration::from_secs(100)));
        assert_eq!(
            said(rows),
            [
                row("swan-lake#10", "landed", "from queued to landed"),
                row(
                    "swan-lake-common#6",
                    "landed",
                    "with swan-lake#10 (its swl.toml); from queued to landed"
                ),
                row("swan-lake-common#5", "landed", "from queued to landed"),
                row("nixos-config#11", "queued", ""),
            ]
        );
    }

    #[test]
    fn the_bump_is_due_forced_or_its_live_entry_bumps_also_when_none_is_behind() {
        let mut q = Queue::default();
        q.request_bump();
        assert_eq!(q.bump, Some(BumpDue::Forced));
        assert!(q.has_work());
        q.bump = None;
        q.entries.push(Entry::new(&Item::bump(true), 100));
        let said = q.request_bump();
        assert_eq!(
            said,
            "already queued; it bumps also when no consumer is behind"
        );
        assert_eq!(
            q.entries[0].target,
            EntryTarget::Bump {
                only_if_behind: false
            }
        );
        assert_eq!(q.bump, None);
        q.drop_entry(BUMP, 102);
        assert!(!q.has_work());
    }

    #[test]
    fn a_change_for_the_train_says_which_entry_landing_on_its_own_holds_it_back() {
        let mut q = Queue::default();
        q.enqueue(
            &[direct(mr("swan-lake#1", &[])), mr("swan-lake#2", &[])],
            100,
        );
        q.entries[0].state = EntryState::Waiting {
            message: "CI".into(),
        };
        let rows = q.rows(101, None);
        assert_eq!(rows[1].name, "swan-lake#2");
        assert_eq!(
            (rows[1].stage.as_str(), rows[1].message.as_str()),
            ("queued", "waits for swan-lake#1")
        );
        q.drop_entry("swan-lake#1", 102);
        assert_eq!(q.rows(103, None)[0].message, "");
    }

    #[test]
    fn an_older_swls_queue_reads_without_its_per_repo_trains_and_its_due_bump() {
        let text = r#"{
          "entries": [{"name": "swan-lake#1", "target": {"kind": "mr", "from": "swan-lake#1"},
                       "consumers": ["swan-lake"], "own": "swan-lake#1", "queued_at": 1,
                       "state": {"kind": "in-train", "repo": "swan-lake",
                                 "message": "train 1 of swan-lake: CI pending"}}],
          "bump": "if-behind",
          "trains": {"swan-lake": {"repo": "swan-lake", "number": 1}},
          "trains_formed": 1
        }"#;
        let q: Queue = serde_json::from_str(text).unwrap();
        assert_eq!(q.bump, None, "no bump follows a landing any more");
        assert_eq!(q.train, None);
        assert_eq!(q.trains_formed, 1);
        // Its rider boards the next train.
        assert!(q.entries[0].state.live());
        let asked: Queue = serde_json::from_str(r#"{"bump": "forced"}"#).unwrap();
        assert_eq!(asked.bump, Some(BumpDue::Forced));
        let again = serde_json::to_string(&asked).unwrap();
        assert_eq!(serde_json::from_str::<Queue>(&again).unwrap(), asked);
    }

    #[test]
    fn the_queue_is_kept_on_disk_and_changed_under_its_lock() {
        let tmp = TempDir::new("swl-lander-queue").unwrap();
        let paths = Paths::at(tmp.path(), None);
        assert_eq!(read(&paths).unwrap(), Queue::default());
        let said = update(&paths, |q| q.enqueue(&[mr("swan-lake#1", &[])], 100)).unwrap();
        assert_eq!(texts(said), ["swan-lake#1: queued"]);
        let q = read(&paths).unwrap();
        assert_eq!(names(&q), ["swan-lake#1"]);
        assert_eq!(q.entries[0].item(), mr("swan-lake#1", &[]));
        // Several writers at once lose nothing.
        std::thread::scope(|s| {
            for n in 2..10 {
                let paths = &paths;
                s.spawn(move || {
                    update(paths, |q| {
                        q.enqueue(&[mr(&format!("swan-lake#{n}"), &[])], 100)
                    })
                    .unwrap()
                });
            }
        });
        assert_eq!(read(&paths).unwrap().entries.len(), 9);
    }

    #[test]
    fn the_queue_names_its_format_and_a_swl_of_an_older_one_says_to_update() {
        let tmp = TempDir::new("swl-lander-queue-format").unwrap();
        let paths = Paths::at(tmp.path(), None);
        update(&paths, |q| q.enqueue(&[mr("swan-lake#1", &[])], 100)).unwrap();
        let text = fs::read_to_string(paths.queue()).unwrap();
        assert!(
            text.starts_with(&format!("{{\n  \"format\": {FORMAT},\n")),
            "{text}"
        );
        assert_eq!(names(&parse(&text, FORMAT).unwrap()), ["swan-lake#1"]);
        // A swl of the format before reads none of it.
        let older = parse(&text, FORMAT - 1).unwrap_err();
        assert_eq!(
            format!("{older:#}"),
            format!("the lander queue is from a newer swl (format {FORMAT}): update swl")
        );
        // Nor does this swl read or change a newer queue: it says so, with
        // no parse error, and leaves the file as it is.
        let newer = text.replacen(
            &format!("\"format\": {FORMAT}"),
            &format!("\"format\": {}, \"unknown\": [1]", FORMAT + 1),
            1,
        );
        fs::write(paths.queue(), &newer).unwrap();
        let said = format!("{:#}", read(&paths).unwrap_err());
        let expected = format!(
            "the lander queue is from a newer swl (format {}): update swl",
            FORMAT + 1
        );
        assert_eq!(said, expected);
        let err = update(&paths, |q| q.request_bump()).unwrap_err();
        assert_eq!(err.downcast_ref::<NewerQueue>().unwrap().format, FORMAT + 1);
        assert_eq!(fs::read_to_string(paths.queue()).unwrap(), newer);
        // A queue without a format is of this swl's.
        let unnamed: Queue = parse(r#"{"bump": "forced"}"#, FORMAT).unwrap();
        assert_eq!(unnamed.bump, Some(BumpDue::Forced));
        // A file that is no queue is still a parse error, naming the file.
        fs::write(paths.queue(), "{\"format\": \"x\"}").unwrap();
        let said = format!("{:#}", read(&paths).unwrap_err());
        assert!(said.starts_with("reading the lander's queue "), "{said}");
    }
}
