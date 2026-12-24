//! The lander's engine: the follow engine ([`Follow`]) run over the
//! queue's live entries, one live plan. Before each look it takes up the
//! queue ([`Engine::take_up`]): a new entry joins the engine at the end of
//! its lanes, one changed by `swl land` (its flags) is replaced, one
//! dropped leaves it, and the engine's order is the queue's. After the look
//! it writes how each stands back into the queue ([`Engine::write_back`]):
//! an entry that landed leaves the queue; one that stopped, failed or was
//! skipped is parked there and leaves the engine. Once no other entry is
//! live, a bump asked for (`swl land --bump`) joins as the last entry; a
//! landing makes none due.
//!
//! With trains ([`Engine::with_trains`]), the entries that board the
//! train ([`train::boards`]) land through it instead ([`Trains`]), which
//! takes up the queue, looks and writes back beside the follow engine.
//! The two never run at once: while a train runs, the follow engine's
//! entries wait, but one queued with `--direct` or `--force` cancels a train
//! that has not begun landing ([`Trains::give_way`]); while one of those
//! has not settled, no train forms.
//!
//! [`LanderDriver`] is the follow engine's driver: `swl land`'s
//! ([`LandDriver`]), which before a run locks the repos of the entry
//! ([`crate::run_lock`]) and marks it running in the queue.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::Result;

use crate::{
    bump,
    config::Config,
    follow::{self, Driver, Follow, Item, LandDriver, State},
    land::Ended,
    status::Waits,
};

use super::{
    paths::Paths,
    queue::{self, Entry, EntryState, EntryTarget, Queue, Stopper},
    train::{self, Trains},
};

/// What a look did to an entry, for the log and the notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    /// It left the queue: `landed`, `nothing to land`, or `done` (the
    /// bump), and what it said.
    Left {
        name: String,
        outcome: String,
        message: String,
    },
    /// It stopped, failed or was skipped: parked.
    Parked { name: String, state: EntryState },
    /// The entries `names` stopped together: parked, told once; those of
    /// the train `train`, or of a change left out of it (`train` empty).
    ParkedTogether {
        train: String,
        names: Vec<String>,
        state: EntryState,
    },
    /// It stopped while `swl land` changed it: queued again.
    Requeued { name: String },
    /// Something of the train that is no entry's, for the owner: notified.
    Notice { summary: String, body: String },
}

impl Event {
    /// Whether it is an entry that landed: in a train, on its own, or with
    /// another (not the bump, which is `done`).
    pub(crate) fn landed(&self) -> bool {
        matches!(self, Event::Left { outcome, .. } if outcome == "landed")
    }
}

/// The follow engine over the queue's live entries, and the trains.
pub(crate) struct Engine<'a> {
    follow: Follow<'a>,
    /// The generation of each entry in the engine, as it was taken up.
    synced: BTreeMap<String, u64>,
    /// The trains of the entries that board one; without, every entry
    /// lands through the follow engine.
    trains: Option<Trains<'a>>,
}

impl<'a> Engine<'a> {
    /// The engine of `follow`, which has no items yet.
    pub(crate) fn new(follow: Follow<'a>) -> Self {
        Self {
            follow,
            synced: BTreeMap::new(),
            trains: None,
        }
    }

    /// The engine, whose entries that board a train land in it.
    pub(crate) fn with_trains(self, trains: Trains<'a>) -> Self {
        Self {
            trains: Some(trains),
            ..self
        }
    }

    /// Whether the follow engine follows `e` of the queue `q`: a live
    /// entry that does not board the train.
    fn follows(&self, q: &Queue, e: &Entry) -> bool {
        e.state.live() && (self.trains.is_none() || !train::boards(q, e))
    }

    /// Whether an entry in the engine has not settled, or a train runs or
    /// waits to be formed.
    pub(crate) fn live(&self) -> bool {
        self.follow.items().any(|(_, s)| !s.settled())
            || self.trains.as_ref().is_some_and(Trains::live)
    }

    /// Takes up the queue `q` at `now`: first the bump, when one is due and
    /// no other entry is live; then each live entry the engine does not
    /// have, or has at another generation, but those that board the train,
    /// which the trains take up; the engine's entries no longer live in the
    /// queue (or boarding) leave it; and the engine's order is the queue's.
    /// The trains give way to an entry queued with `--direct` or `--force`.
    pub(crate) fn take_up(&mut self, q: &mut Queue, now: u64) {
        if q.bump.is_some() && !q.entries.iter().any(|e| e.state.live() && !e.is_bump()) {
            let forced = EntryTarget::Bump {
                only_if_behind: false,
            };
            match q.entries.iter().position(Entry::is_bump) {
                Some(i) if q.entries[i].state.live() => {
                    let e = &mut q.entries[i];
                    if e.target != forced {
                        e.target = forced;
                        e.generation += 1;
                    }
                }
                parked => {
                    if let Some(i) = parked {
                        q.entries.remove(i);
                    }
                    q.entries.push(Entry::new(&Item::bump(false), now));
                }
            }
            q.bump = None;
        }
        let live: Vec<&Entry> = q.entries.iter().filter(|e| self.follows(q, e)).collect();
        for e in &live {
            match self.synced.get(&e.name) {
                Some(g) if *g == e.generation => continue,
                Some(_) => {
                    let item = e.item();
                    let refold = self
                        .follow
                        .items()
                        .any(|(i, _)| i.name == e.name && i.lands_with != item.lands_with);
                    match refold {
                        true => {
                            self.follow.remove(&e.name);
                            self.follow.add(item);
                        }
                        false => self.follow.replace(item),
                    }
                }
                None => self.follow.add(e.item()),
            }
            self.synced.insert(e.name.clone(), e.generation);
        }
        let gone: Vec<String> = self
            .follow
            .items()
            .map(|(i, _)| i.name.clone())
            .filter(|n| !live.iter().any(|e| e.name == *n))
            .collect();
        for name in gone {
            self.follow.remove(&name);
            self.synced.remove(&name);
        }
        let order: Vec<&str> = live.iter().map(|e| e.name.as_str()).collect();
        self.follow.order_by(&order);
        if let Some(trains) = &mut self.trains {
            trains.give_way(q);
            trains.take_up(q);
        }
    }

    /// Every entry has settled: the driver lets go of what it holds.
    pub(crate) fn idle(&mut self) {
        self.follow.idle();
    }

    /// One look: at the train while one runs or no entry of the follow
    /// engine is unsettled ([`Trains::look`], which forms one), else at the
    /// follow engine's entries ([`Follow::look`]); whether something moved.
    pub(crate) fn look(&mut self) -> bool {
        let unsettled = self.follow.items().any(|(_, s)| !s.settled());
        match &mut self.trains {
            Some(trains) if trains.runs() || !unsettled => trains.look(),
            _ => self.follow.look(),
        }
    }

    /// Writes how the engine's entries stand into the queue `q`, at `now`:
    /// one that landed leaves it; one that stopped, failed or was skipped is parked, or queued
    /// again when `swl land` changed it meanwhile; either leaves the
    /// engine. An entry that lands with another stands as that one does.
    /// Then what the trains did ([`Trains::write_back`]).
    pub(crate) fn write_back(&mut self, q: &mut Queue, now: u64) -> Vec<Event> {
        let states: BTreeMap<String, State> = self
            .follow
            .items()
            .map(|(i, s)| (i.name.clone(), s.clone()))
            .collect();
        let items: Vec<(Item, State)> = self
            .follow
            .items()
            .map(|(i, s)| (i.clone(), s.clone()))
            .collect();
        let mut events = Vec::new();
        let mut leave = Vec::new();
        for (item, state) in items {
            let name = item.name.clone();
            let Some(i) = q.entries.iter().position(|e| e.name == name) else {
                leave.push(name);
                continue;
            };
            let state = match state {
                State::LandsWith(with) => with_carrier(q, &states, &with),
                state => state,
            };
            let changed = self.synced.get(&name) != Some(&q.entries[i].generation);
            let parked = match state {
                State::Queued => None,
                State::Waiting(message) | State::TimedOut(message) => {
                    q.entries[i].state = EntryState::Waiting { message };
                    None
                }
                State::LandsWith(with) => {
                    q.entries[i].state = EntryState::LandsWith { with };
                    None
                }
                State::Landed | State::LandedBefore(_) | State::NothingToLand(_) => {
                    let landed_now = matches!(state, State::Landed) && !item.is_bump();
                    let (outcome, message) = match state {
                        State::Landed if item.is_bump() => ("done", String::new()),
                        State::Landed => ("landed", String::new()),
                        State::LandedBefore(why) => ("landed", why),
                        State::NothingToLand(why) => ("nothing to land", why),
                        _ => unreachable!("matched above"),
                    };
                    let e = q.entries.remove(i);
                    let queued_at = landed_now.then_some(e.queued_at);
                    q.finish_landed(&e, outcome, &message, queued_at, now);
                    events.push(Event::Left {
                        name: name.clone(),
                        outcome: outcome.to_string(),
                        message,
                    });
                    leave.push(name);
                    continue;
                }
                State::Stuck(Waits::Owner, reason) => Some(EntryState::Stopped {
                    waits: Stopper::Owner,
                    reason,
                }),
                State::Stuck(_, reason) => Some(EntryState::Stopped {
                    waits: Stopper::Anyone,
                    reason,
                }),
                State::Failed(error) => Some(EntryState::Failed { error }),
                State::Skipped(reason) => Some(EntryState::Skipped { reason }),
            };
            let Some(parked) = parked else {
                continue;
            };
            let e = &mut q.entries[i];
            match changed {
                true => {
                    e.state = EntryState::Queued;
                    e.began_at = None;
                    e.generation += 1;
                    events.push(Event::Requeued { name: name.clone() });
                }
                false => {
                    e.state = parked.clone();
                    e.settled_at = Some(now);
                    events.push(Event::Parked {
                        name: name.clone(),
                        state: parked,
                    });
                }
            }
            leave.push(name);
        }
        for name in leave {
            self.follow.remove(&name);
            self.synced.remove(&name);
        }
        if let Some(trains) = &mut self.trains {
            events.extend(trains.write_back(q, now));
        }
        events
    }
}

/// How an entry that lands with the entry `with` stands: landed once that
/// landed (or left the queue), skipped once that settled otherwise, else
/// still landing with it.
fn with_carrier(q: &Queue, states: &BTreeMap<String, State>, with: &str) -> State {
    let landed = || State::LandedBefore(format!("with {with}"));
    let skipped = || State::Skipped(format!("it lands with {with}, which did not land"));
    match states.get(with) {
        Some(s) if s.through() => landed(),
        Some(s) if s.settled() => skipped(),
        Some(_) => State::LandsWith(with.to_string()),
        None => match q.entries.iter().find(|e| e.name == with) {
            Some(e) if e.state.live() => State::LandsWith(with.to_string()),
            Some(_) => skipped(),
            None => landed(),
        },
    }
}

/// The follow engine's driver in the lander: `swl land`'s, which before a
/// run locks the repos of the entry and marks it running in the queue;
/// while the lander restarts for another swl, no run begins.
pub(crate) struct LanderDriver<'a> {
    pub(crate) inner: LandDriver<'a>,
    config: &'a Config,
    paths: &'a Paths,
    restart: &'a AtomicBool,
}

impl<'a> LanderDriver<'a> {
    pub(crate) fn new(
        inner: LandDriver<'a>,
        config: &'a Config,
        paths: &'a Paths,
        restart: &'a AtomicBool,
    ) -> Self {
        Self {
            inner,
            config,
            paths,
            restart,
        }
    }
}

/// What a run that does not begin ends with: a wait for nobody.
fn not_begun(why: String) -> (Result<Ended>, Option<bump::View>, Vec<String>) {
    (Ok(Ended::Waits(Waits::Nobody, why)), None, Vec::new())
}

impl Driver for LanderDriver<'_> {
    fn land(&mut self, item: &Item) -> (Result<Ended>, Option<bump::View>, Vec<String>) {
        if self.restart.load(Ordering::SeqCst) {
            return not_begun("the lander restarts for another swl".to_string());
        }
        if !item.is_bump()
            && let Some(lock) = &mut self.inner.lock
            && let Err(e) = lock.extend(self.config, &follow::repos(std::slice::from_ref(item)))
        {
            return not_begun(format!("{e:#}"));
        }
        let now = super::log::now_secs();
        let fresh = queue::update(self.paths, |q| {
            q.running = Some(item.name.clone());
            let e = q.entries.iter_mut().find(|e| e.name == item.name)?;
            let fresh = e.began_at.is_none();
            e.began_at.get_or_insert(now);
            Some(fresh)
        });
        if item.is_bump() && matches!(fresh, Ok(Some(true))) {
            self.inner.new_bump();
        }
        let ran = self.inner.land(item);
        let _ = queue::update(self.paths, |q| {
            if q.running.as_deref() == Some(item.name.as_str()) {
                q.running = None;
            }
        });
        ran
    }

    fn probe(&mut self, item: &Item) -> Option<String> {
        self.inner.probe(item)
    }

    fn common_promoted(&mut self, item: &Item) -> bool {
        self.inner.common_promoted(item)
    }

    fn before_look(&mut self) -> Result<()> {
        self.inner.before_look()
    }

    /// Lets go of the repos' locks, so that a `swl land --foreground` or
    /// `swl bump` may take them while the lander has no work.
    fn idle(&mut self) {
        if let Some(lock) = &mut self.inner.lock {
            lock.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        time::{Duration, Instant},
    };

    use anyhow::anyhow;

    use super::*;
    use crate::follow::{FakeClock, Options, display::Display};

    /// What each item's runs end with, in turn, the last one again once
    /// they are used up.
    #[derive(Default)]
    struct Script {
        runs: BTreeMap<String, VecDeque<Result<Ended, String>>>,
        ran: Vec<String>,
    }

    impl Script {
        fn with(mut self, name: &str, runs: Vec<Result<Ended, String>>) -> Self {
            self.runs.insert(name.into(), runs.into());
            self
        }
    }

    impl Driver for Script {
        fn land(&mut self, item: &Item) -> (Result<Ended>, Option<bump::View>, Vec<String>) {
            self.ran.push(item.name.clone());
            let runs = self.runs.get_mut(&item.name).expect("scripted");
            let next = match runs.len() {
                1 => runs[0].clone(),
                _ => runs.pop_front().expect("one run at least"),
            };
            (next.map_err(|e| anyhow!(e)), None, Vec::new())
        }

        /// The same each time: an entry that waits for nobody runs again
        /// only after [`follow`]'s period, which the clock never reaches.
        fn probe(&mut self, item: &Item) -> Option<String> {
            Some(item.name.clone())
        }

        fn common_promoted(&mut self, _: &Item) -> bool {
            true
        }

        fn before_look(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn nobody(msg: &str) -> Result<Ended, String> {
        Ok(Ended::Waits(Waits::Nobody, msg.into()))
    }

    fn owner(msg: &str) -> Result<Ended, String> {
        Ok(Ended::Waits(Waits::Owner, msg.into()))
    }

    fn mr(from: &str, manifest: &[&str]) -> Item {
        let mut item = Item::mr(from, None);
        item.consumers
            .insert(from.split_once('#').unwrap().0.to_string());
        item.own = Some(from.to_string());
        item.entries = manifest.iter().map(|m| m.to_string()).collect();
        item
    }

    /// Takes up `q`, looks, and writes back; the events.
    fn cycle(engine: &mut Engine, q: &mut Queue, clock_now: u64) -> Vec<Event> {
        engine.take_up(q, clock_now);
        engine.look();
        engine.write_back(q, clock_now)
    }

    fn states(q: &Queue) -> Vec<(String, String)> {
        q.entries
            .iter()
            .map(|e| (e.name.clone(), e.state.text()))
            .collect()
    }

    fn with_engine(script: &mut Script, test: impl FnOnce(&mut Engine)) {
        let mut clock = FakeClock {
            now: Instant::now(),
        };
        let mut display = Display::captured();
        let opts = Options {
            timeout: None,
            interval: Duration::from_secs(10),
        };
        let follow = Follow::new(Vec::new(), script, &mut clock, &mut display, opts);
        test(&mut Engine::new(follow));
    }

    #[test]
    fn an_entry_queued_meanwhile_joins_the_live_plan_at_the_end_of_its_lane() {
        let mut script = Script::default()
            .with("swan-lake#1", vec![nobody("CI"), Ok(Ended::Done)])
            .with("nixos-config#2", vec![nobody("CI")])
            .with("swan-lake#3", vec![Ok(Ended::Done)]);
        let mut q = Queue::default();
        q.enqueue(&[mr("swan-lake#1", &[]), mr("nixos-config#2", &[])], 1);
        with_engine(&mut script, |engine| {
            assert_eq!(cycle(engine, &mut q, 2), []);
            assert_eq!(
                states(&q),
                [
                    ("swan-lake#1".into(), "waits: nobody: CI".into()),
                    ("nixos-config#2".into(), "waits: nobody: CI".into())
                ]
            );
            // swan-lake#3 waits for swan-lake#1, in its lane.
            q.enqueue(&[mr("swan-lake#3", &[])], 3);
            let events = cycle(engine, &mut q, 4);
            assert_eq!(
                events,
                [Event::Left {
                    name: "swan-lake#1".into(),
                    outcome: "landed".into(),
                    message: String::new()
                }]
            );
            assert_eq!(q.bump, None, "a landing makes no bump due");
            assert_eq!(q.finished[0].name, "swan-lake#1");
            let events = cycle(engine, &mut q, 5);
            assert_eq!(events.len(), 1, "{events:?}");
            assert_eq!(
                states(&q),
                [("nixos-config#2".into(), "waits: nobody: CI".into())]
            );
            assert!(engine.live());
        });
        assert_eq!(
            script.ran,
            [
                "swan-lake#1",
                "nixos-config#2",
                "swan-lake#1",
                "nixos-config#2",
                "swan-lake#3"
            ]
        );
    }

    #[test]
    fn a_stop_parks_the_entry_without_holding_the_others_until_queued_again() {
        let mut script = Script::default()
            .with("swan-lake#1", vec![owner("merge it"), Ok(Ended::Done)])
            .with("swan-lake#2", vec![Ok(Ended::Done)]);
        let mut q = Queue::default();
        q.enqueue(&[mr("swan-lake#1", &[]), mr("swan-lake#2", &[])], 1);
        with_engine(&mut script, |engine| {
            let events = cycle(engine, &mut q, 2);
            assert_eq!(
                events,
                [Event::Parked {
                    name: "swan-lake#1".into(),
                    state: EntryState::Stopped {
                        waits: Stopper::Owner,
                        reason: "merge it".into()
                    }
                }]
            );
            assert!(engine.live());
            // The next look runs its lane's next entry; the parked one is
            // never run again by itself.
            cycle(engine, &mut q, 3);
            assert_eq!(
                states(&q),
                [("swan-lake#1".into(), "stopped (owner): merge it".into())]
            );
            assert_eq!(q.entries[0].settled_at, Some(2));
            // The landing made no bump due: nothing joins.
            engine.take_up(&mut q, 4);
            assert_eq!(q.entries.len(), 1);
            q.enqueue(&[mr("swan-lake#1", &[])], 5);
            cycle(engine, &mut q, 6);
        });
        assert_eq!(script.ran, ["swan-lake#1", "swan-lake#2", "swan-lake#1"]);
        assert!(q.entries.is_empty());
    }

    #[test]
    fn the_bump_joins_once_no_other_entry_is_live_and_leaves_done() {
        let mut script = Script::default().with("bump", vec![Ok(Ended::Done)]);
        let mut q = Queue {
            bump: Some(queue::BumpDue::Forced),
            ..Queue::default()
        };
        with_engine(&mut script, |engine| {
            let events = cycle(engine, &mut q, 1);
            assert_eq!(
                events,
                [Event::Left {
                    name: "bump".into(),
                    outcome: "done".into(),
                    message: String::new()
                }]
            );
        });
        assert_eq!(q, {
            let mut done = Queue::default();
            done.finish("bump", "done", "", None, 1);
            done
        });
    }

    #[test]
    fn a_changed_entry_that_stops_is_queued_again_and_a_dropped_one_leaves_the_engine() {
        let mut script = Script::default()
            .with("swan-lake#1", vec![nobody("CI"), owner("CI failed")])
            .with("swan-lake#2", vec![nobody("CI")]);
        let mut q = Queue::default();
        q.enqueue(&[mr("swan-lake#1", &[]), mr("nixos-config#2", &[])], 1);
        q.entries[1].name = "swan-lake#2".into();
        q.entries[1].consumers = ["nixos-config".to_string()].into();
        with_engine(&mut script, |engine| {
            cycle(engine, &mut q, 2);
            engine.take_up(&mut q, 3);
            // `swl land --direct` while its run is in flight.
            let mut direct = mr("swan-lake#1", &[]);
            direct.flags.direct = true;
            q.enqueue(&[direct], 3);
            q.drop_entry("swan-lake#2", 3);
            engine.look();
            let events = engine.write_back(&mut q, 4);
            assert_eq!(
                events,
                [Event::Requeued {
                    name: "swan-lake#1".into()
                }]
            );
            assert_eq!(states(&q), [("swan-lake#1".into(), "queued".into())]);
            engine.take_up(&mut q, 5);
            assert_eq!(engine.follow.items().count(), 1);
            assert!(engine.follow.items().all(|(i, _)| i.flags.direct));
        });
    }
}
