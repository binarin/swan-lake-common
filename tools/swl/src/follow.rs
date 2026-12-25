//! `swl land --follow`, and `swl land A B C`: lands as `swl land` does,
//! but keeps going instead of stopping where the next step waits for
//! nobody (CI, a mirror, the forge), up to a deadline (`--timeout`).
//!
//! Several items land in their order ([`plan::order`]), in lanes, one per
//! consumer repo: one item after another in a lane, the lanes side by side
//! on one thread ([`runnable`]); an item that lands an MR of common holds
//! the later lanes until that is promoted. An item that stops does not
//! stop the others, but those not begun yet that need its MR are skipped
//! (one already running in another lane goes on, and stops at that MR
//! itself if it must). Last, the bump
//! ([`Target::Bump`]): `swl bump`, followed as the items are, once every
//! item has landed and a consumer locks common behind its promotion branch
//! (or always, with `--bump`); `swl bump --follow` is that alone.
//!
//! Land is stateless, so following is running it again in-process: one
//! run of [`land::land`] (or [`land::land_from`]) per attempt, with its
//! own waits for the mirror and the forge cut to a single look
//! ([`inner_options`]), so that the waiting is done here. While an item
//! waits for nobody, each `--interval` its state is read as `swl status`
//! reads it ([`Driver::probe`]); land runs again when that changed, and at
//! least every [`RERUN_PERIOD`] also when it did not. A stop that waits for
//! the owner or for anyone ends the item: it is reported, never prompted.
//! A run that fails (a fetch, the forge) waits for nobody too, and runs
//! again at the next `--interval`: the item fails after
//! [`ERRORS_TO_FAIL`] failed runs in a row, or when the deadline comes
//! while it fails; a run that does not fail starts the count over. A
//! [`LastingRefusal`], which another run would meet as it is, fails the
//! item at once.
//!
//! An MR of common that another item's `swl.toml` names lands with that
//! item ([`plan::fold`]): nothing runs for it, and its row stands as that
//! item does.
//!
//! An argument whose workspace is gone, but whose branch has a merged MR
//! ([`Target::Gone`]), is taken as landed: a landing removes the
//! workspace, and rerunning the same command line resumes. An argument
//! that names nothing fails the run before it lands anything
//! ([`plan::target`]).
//!
//! What it shows ([`display`]): on a terminal a table redrawn in place,
//! with the lines of the runs under it; else the lines as they come. Then
//! the lines and the final table, as the summary.
//!
//! Ctrl-C just stops: rerunning the same command line goes on from where
//! the change stands.

pub(crate) mod display;
pub(crate) mod plan;
pub(crate) mod read_only;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, bail};

use crate::{
    ancestry::History,
    behind_promoted,
    bump::{self, COMMON_REPO},
    config::Config,
    forge::{ForgeWriter, PrInfo, PrReader, PrState},
    git::{git, short},
    land::{self, EXIT_NOBODY, Ended, waits_code},
    mr_ref::MrRef,
    run_lock::RunLock,
    status::{self, Row, Waits},
    style::{self, Tone},
    workspace::Workspace,
    ws_add::{Fetcher, LastingRefusal, base_remote},
};

use display::{Display, TableRow};

/// A waiting item is landed again at least this often, also when its
/// status reads the same: a change that the status does not show (a
/// required check the forge counts differently) is not waited for to the
/// deadline.
const RERUN_PERIOD: Duration = Duration::from_secs(60);

/// An item whose runs fail this many times in a row fails ([`State::Failed`]);
/// before that, each failure waits for nobody.
pub(crate) const ERRORS_TO_FAIL: u32 = 3;

/// The shortest `--interval` of a follow run, so that it never spins.
const MIN_INTERVAL: Duration = Duration::from_secs(1);

/// What a follow run waits for, and how often it looks.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Options {
    /// The deadline, from the start; none for a run that follows each item
    /// until it settles (the lander's, [`crate::lander`]).
    pub(crate) timeout: Option<Duration>,
    pub(crate) interval: Duration,
}

/// What an item lands, as `swl land` takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// The change of the workspace at this directory.
    Workspace(PathBuf),
    /// A published MR, `<repo>#<N>` (`swl land --from`), in the workspace
    /// `workspace` when given.
    Mr {
        from: String,
        workspace: Option<PathBuf>,
    },
    /// `swl bump`, after every other item has landed: the end of a follow
    /// run of `land`, when `only_if_behind` only for a consumer whose base
    /// locks common behind its promotion branch; or `swl bump --follow`.
    Bump { only_if_behind: bool },
    /// The argument `arg`, a workspace name, ticket or path, names no
    /// workspace that exists, but its branch has the merged MR `mr`
    /// (`repo#N`): taken as landed, which removed the workspace, so that
    /// rerunning a batch goes on past it. Nothing runs for it.
    Gone { arg: String, mr: String },
}

/// One thing to land, and what it lands ([`plan::item`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    /// How the table and the lines name it: the MR, or the workspace.
    pub(crate) name: String,
    pub(crate) target: Target,
    /// The consumer repos whose MRs it merges (common for a change of
    /// common alone).
    pub(crate) consumers: BTreeSet<String>,
    /// The MRs, `repo#N`, that its consumers' `swl.toml` entries name: it
    /// lands them first.
    pub(crate) entries: BTreeSet<String>,
    /// Its own MR, `repo#N`, when it is one.
    pub(crate) own: Option<String>,
    /// The item it lands with, by name ([`plan::fold`]): an MR of common
    /// that another item's `swl.toml` entries name. Nothing runs for it.
    pub(crate) lands_with: Option<String>,
    /// How it lands, besides the run's own options.
    pub(crate) flags: Flags,
}

/// How one item lands, on top of the options of the run: the lander's
/// entries each have their own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Flags {
    /// `--direct`.
    pub(crate) direct: bool,
    /// `--force` (which implies `--direct`).
    pub(crate) force: bool,
    /// `--keep`.
    pub(crate) keep: bool,
}

impl Flags {
    /// `opts` with these flags added.
    pub(crate) fn apply(self, opts: &land::Options) -> land::Options {
        land::Options {
            dry_run: opts.dry_run,
            keep: opts.keep || self.keep,
            direct: opts.direct || self.direct || self.force,
            force: opts.force || self.force,
            follow: opts.follow,
            timeout: opts.timeout,
            interval: opts.interval,
        }
    }
}

impl Item {
    /// The item of the workspace at `root`, before [`plan::item`] reads
    /// what it lands.
    pub(crate) fn workspace(root: &Path) -> Self {
        Self {
            name: crate::workspace_link::name_of(root),
            target: Target::Workspace(root.to_path_buf()),
            consumers: BTreeSet::new(),
            entries: BTreeSet::new(),
            own: None,
            lands_with: None,
            flags: Flags::default(),
        }
    }

    /// The item of the published MR `from` (`<repo>#<N>`), before
    /// [`plan::item`] reads what it lands.
    pub(crate) fn mr(from: &str, workspace: Option<PathBuf>) -> Self {
        Self {
            name: from.to_string(),
            target: Target::Mr {
                from: from.to_string(),
                workspace,
            },
            consumers: BTreeSet::new(),
            entries: BTreeSet::new(),
            own: None,
            lands_with: None,
            flags: Flags::default(),
        }
    }

    /// The item of `swl bump` ([`Target::Bump`]).
    pub(crate) fn bump(only_if_behind: bool) -> Self {
        Self {
            name: "bump".to_string(),
            target: Target::Bump { only_if_behind },
            consumers: BTreeSet::new(),
            entries: BTreeSet::new(),
            own: None,
            lands_with: None,
            flags: Flags::default(),
        }
    }

    /// The item of the argument `arg`, whose workspace is gone and whose
    /// branch has the merged MR `mr` ([`Target::Gone`]).
    pub(crate) fn gone(arg: &str, mr: &str) -> Self {
        Self {
            name: arg.to_string(),
            target: Target::Gone {
                arg: arg.to_string(),
                mr: mr.to_string(),
            },
            consumers: BTreeSet::new(),
            entries: BTreeSet::new(),
            own: None,
            lands_with: None,
            flags: Flags::default(),
        }
    }

    /// Its name as the table shows it: an MR's a link to it with colour
    /// ([`MrRef::link`]).
    pub(crate) fn shown_name(&self) -> String {
        match self.target_mr() {
            Some(mr) => mr.link(),
            None => self.name.clone(),
        }
    }

    /// The MR it is, `--from`'s.
    fn target_mr(&self) -> Option<MrRef> {
        match &self.target {
            Target::Mr { from, .. } => {
                let (repo, n) = crate::start::parse_from(from).ok()?;
                Some(MrRef::new(repo, n))
            }
            _ => None,
        }
    }

    pub(crate) fn is_bump(&self) -> bool {
        matches!(self.target, Target::Bump { .. })
    }

    /// The MRs it lands: its own and its entries'.
    pub(crate) fn lands(&self) -> impl Iterator<Item = &String> {
        self.own.iter().chain(&self.entries)
    }

    /// Whether it lands an MR of common, which it then promotes.
    pub(crate) fn lands_common(&self) -> bool {
        self.consumers.contains(COMMON_REPO)
            || self
                .lands()
                .any(|m| m.rsplit_once('#').is_some_and(|(r, _)| r == COMMON_REPO))
    }
}

/// Where an item stands in the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum State {
    /// Not landed yet in this run.
    Queued,
    /// Its next step waits for nobody: the message of its last run.
    Waiting(String),
    Landed,
    /// Not run: its workspace is gone ([`Target::Gone`]); why it counts as
    /// landed.
    LandedBefore(String),
    /// Its run found nothing to land: why.
    NothingToLand(String),
    /// Its next step waits for the owner or for anyone: it ends here.
    Stuck(Waits, String),
    /// Its run failed: the error.
    Failed(String),
    /// The deadline came while it waited for nobody (or before it began).
    TimedOut(String),
    /// Not landed: it needs an MR of an item that did not land.
    Skipped(String),
    /// Not run: it lands with this item ([`Item::lands_with`]), and stands
    /// as that one does.
    LandsWith(String),
}

impl State {
    /// Whether the run is over for the item.
    pub(crate) fn settled(&self) -> bool {
        !matches!(self, State::Queued | State::Waiting(_))
    }

    /// Whether the item is through: landed, before or now, or with nothing
    /// to land; or it lands with another item, which counts instead.
    pub(crate) fn through(&self) -> bool {
        matches!(
            self,
            State::Landed | State::LandedBefore(_) | State::NothingToLand(_) | State::LandsWith(_)
        )
    }
}

/// The exit status of a follow run whose items ended in `states`: 2 when
/// one failed, else the most actionable stop: 3 (the owner), 4 (anyone),
/// then 5 (the deadline came while one waited for nobody); 0 when all
/// landed. A skipped item counts through the one it needs.
pub(crate) fn exit_code<'a>(states: impl IntoIterator<Item = &'a State>) -> u8 {
    let mut code = 0;
    for s in states {
        let c = match s {
            State::Failed(_) => return 2,
            State::Stuck(waits, _) => waits_code(*waits),
            State::TimedOut(_) | State::Queued | State::Waiting(_) => EXIT_NOBODY,
            // A skipped one's cause counts, and the item another lands with.
            State::Skipped(_)
            | State::LandsWith(_)
            | State::Landed
            | State::LandedBefore(_)
            | State::NothingToLand(_) => continue,
        };
        if code == 0 || c < code {
            code = c;
        }
    }
    code
}

/// How the engine lands and reads items: [`LandDriver`], or a test's.
pub(crate) trait Driver {
    /// One run of `swl land` for `item`: how it ended, what the follow
    /// table shows of the bump ([`bump::View`], `None` for an item that is
    /// no bump), and the lines it wrote (stdout's, then stderr's).
    fn land(&mut self, item: &Item) -> (Result<Ended>, Option<bump::View>, Vec<String>);
    /// The item's state as `swl status` reads it, as a text that changes
    /// when it does; `None` when it cannot be read.
    fn probe(&mut self, item: &Item) -> Option<String>;
    /// Whether each MR of common that `item` lands is merged and promoted
    /// (on the forge's promotion branch); not when that cannot be told.
    fn common_promoted(&mut self, item: &Item) -> bool;
    /// Before each look: an error when no run can go on, the current
    /// directory being gone; it ends the follow run.
    fn before_look(&mut self) -> Result<()>;
    /// Every item has settled, and more may come (the lander's): let go
    /// of what the runs hold.
    fn idle(&mut self) {}
}

/// The time, and waiting: the system's, or a test's.
pub(crate) trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&mut self, d: Duration);
}

/// The system clock.
pub(crate) struct SystemClock;

/// A clock that moves only when slept on, for tests.
#[cfg(test)]
pub(crate) struct FakeClock {
    pub(crate) now: Instant,
}

#[cfg(test)]
impl Clock for FakeClock {
    fn now(&self) -> Instant {
        self.now
    }

    fn sleep(&mut self, d: Duration) {
        self.now += d;
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&mut self, d: Duration) {
        thread::sleep(d);
    }
}

/// An item and how it stands.
#[derive(Debug)]
struct Followed {
    item: Item,
    state: State,
    /// When its first run began.
    began: Option<Instant>,
    /// When it settled.
    settled: Option<Instant>,
    /// The lines of its last run, which a run that says nothing new does
    /// not repeat ([`repeats`]).
    last_lines: Vec<String>,
    /// [`Driver::probe`] before its last run.
    fingerprint: Option<String>,
    /// When its last run began.
    last_run: Option<Instant>,
    /// Whether what it lands of common is promoted: the other lanes wait
    /// for that ([`runnable`]). From the start for an item that lands
    /// nothing of common.
    common_done: bool,
    /// Its runs that failed in a row, and the last one's error; `None`
    /// after one that did not.
    failing: Option<(u32, String)>,
    /// The bump's parts from its last run that reported them
    /// ([`bump::bump`]'s view), for the sub-rows under its row; `None` for
    /// an item that is no bump, and before its first such run.
    bump: Option<bump::View>,
    /// When each part of the bump's sub-rows began (left "queued") and
    /// settled (merged, done or failed), by its name, for its elapsed.
    part_times: BTreeMap<String, (Instant, Option<Instant>)>,
}

impl Followed {
    /// `item` as it stands at `now`, before its first run: queued; settled
    /// at once when it lands with another or its workspace is gone.
    fn new(item: Item, now: Instant) -> Self {
        let (state, settled) = match (&item.target, &item.lands_with) {
            (_, Some(with)) => (State::LandsWith(with.clone()), Some(now)),
            (Target::Gone { arg, mr }, None) => (State::LandedBefore(gone(arg, mr)), Some(now)),
            (_, None) => (State::Queued, None),
        };
        Followed {
            common_done: !item.lands_common(),
            item,
            state,
            began: None,
            settled,
            last_lines: Vec::new(),
            fingerprint: None,
            last_run: None,
            failing: None,
            bump: None,
            part_times: BTreeMap::new(),
        }
    }

    /// Its lanes: the consumer repos whose MRs it merges; its name for a
    /// workspace without a consumer (which `land` refuses).
    fn lanes(&self) -> Vec<&str> {
        match self.item.consumers.is_empty() {
            true => vec![self.item.name.as_str()],
            false => self.item.consumers.iter().map(String::as_str).collect(),
        }
    }
}

/// The first item that is landing an MR of common and has not promoted it:
/// the barrier, which the items after it wait for.
fn barrier(items: &[Followed]) -> Option<usize> {
    items
        .iter()
        .position(|f| !f.common_done && !f.state.settled())
}

/// What an item that may not run waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Blocked {
    /// This item, before it in one of its lanes (or, for the bump, any
    /// other).
    Lane(usize),
    /// This item's promotion of common.
    Promotion(usize),
}

/// Why item `i` may not run now; `None` when it may. An item runs when it is the first of each of its
/// lanes (one lane per consumer repo) that has not settled, and the
/// barrier ([`barrier`]) is not before it, unless it promoted its own part
/// of common already: lanes progress side by side, and a landing of common
/// holds the later ones until it is promoted.
fn blocked(items: &[Followed], i: usize) -> Option<Blocked> {
    let f = &items[i];
    if f.item.is_bump()
        && let Some(j) = (0..items.len()).find(|&j| j != i && !items[j].state.settled())
    {
        return Some(Blocked::Lane(j));
    }
    for lane in f.lanes() {
        if let Some(j) = items[..i]
            .iter()
            .position(|g| !g.state.settled() && g.lanes().contains(&lane))
        {
            return Some(Blocked::Lane(j));
        }
    }
    match barrier(items) {
        Some(b) if b < i && !(f.item.lands_common() && f.common_done) => {
            Some(Blocked::Promotion(b))
        }
        _ => None,
    }
}

/// The items that may run now ([`blocked`]), in their order.
fn runnable(items: &[Followed]) -> Vec<usize> {
    (0..items.len())
        .filter(|&i| !items[i].state.settled() && blocked(items, i).is_none())
        .collect()
}

/// The engine: the items in the order they land.
pub(crate) struct Follow<'a> {
    items: Vec<Followed>,
    driver: &'a mut dyn Driver,
    clock: &'a mut dyn Clock,
    display: &'a mut Display,
    opts: Options,
    /// When the run began.
    began: Instant,
}

impl<'a> Follow<'a> {
    pub(crate) fn new(
        items: Vec<Item>,
        driver: &'a mut dyn Driver,
        clock: &'a mut dyn Clock,
        display: &'a mut Display,
        opts: Options,
    ) -> Self {
        let began = clock.now();
        let opts = Options {
            interval: opts.interval.max(MIN_INTERVAL),
            ..opts
        };
        Self {
            items: items
                .into_iter()
                .map(|item| Followed::new(item, began))
                .collect(),
            driver,
            clock,
            display,
            opts,
            began,
        }
    }

    /// The items' states, in their order.
    pub(crate) fn states(&self) -> Vec<&State> {
        self.items.iter().map(|f| &f.state).collect()
    }

    /// The items, and how each stands, in their order.
    pub(crate) fn items(&self) -> impl Iterator<Item = (&Item, &State)> {
        self.items.iter().map(|f| (&f.item, &f.state))
    }

    /// Adds `item` after the others, queued (or landing with another).
    pub(crate) fn add(&mut self, item: Item) {
        let now = self.clock.now();
        self.items.push(Followed::new(item, now));
        self.announce(self.items.len() - 1);
    }

    /// Removes the item named `name`, wherever it stands; its item, `None`
    /// when there is none.
    pub(crate) fn remove(&mut self, name: &str) -> Option<Item> {
        let i = self.items.iter().position(|f| f.item.name == name)?;
        Some(self.items.remove(i).item)
    }

    /// Replaces the item of `item`'s name by `item` (its flags changed),
    /// how it stands kept; nothing when there is none.
    pub(crate) fn replace(&mut self, item: Item) {
        if let Some(f) = self.items.iter_mut().find(|f| f.item.name == item.name) {
            f.item = item;
        }
    }

    /// Puts the items in the order of `names`; those it does not name
    /// after them, in their order.
    pub(crate) fn order_by(&mut self, names: &[&str]) {
        let rank = |f: &Followed| {
            names
                .iter()
                .position(|n| *n == f.item.name)
                .unwrap_or(names.len())
        };
        self.items.sort_by_key(rank);
    }

    /// Says what item `i` does without a run: that it landed before, or
    /// lands with another.
    fn announce(&mut self, i: usize) {
        match &self.items[i].state {
            State::LandedBefore(why) => {
                let why = why.clone();
                self.note(i, Tone::Good, &format!("landed: {why}"));
            }
            State::LandsWith(with) => {
                let line = lands_with(with);
                self.note(i, Tone::Plain, &line);
            }
            _ => {}
        }
    }

    /// When the deadline comes, with one.
    fn deadline(&self) -> Option<Instant> {
        self.opts.timeout.map(|t| self.began + t)
    }

    /// Every item has settled, and the run waits for more
    /// ([`Driver::idle`]).
    pub(crate) fn idle(&mut self) {
        self.driver.idle();
    }

    /// One look at the items ([`Follow::tick`]), after
    /// [`Driver::before_look`], which fails each item that has not settled
    /// when it fails. Whether something moved, so that the next look comes
    /// without a wait.
    pub(crate) fn look(&mut self) -> bool {
        if let Err(e) = self.driver.before_look() {
            self.fail_all(&format!("{e:#}"));
            return true;
        }
        self.tick()
    }

    /// Follows the items until each has settled or the deadline comes;
    /// the exit status ([`exit_code`]).
    pub(crate) fn run(&mut self) -> u8 {
        self.show(None, "starting");
        for i in 0..self.items.len() {
            self.announce(i);
        }
        loop {
            let moved = self.look();
            if self.items.iter().all(|f| f.state.settled()) {
                break;
            }
            let now = self.clock.now();
            let deadline = self.deadline();
            if deadline.is_some_and(|d| now >= d) {
                self.time_out();
                break;
            }
            if !moved {
                let wait =
                    deadline.map_or(self.opts.interval, |d| (d - now).min(self.opts.interval));
                self.wait(wait);
            }
        }
        let now = self.clock.now();
        self.display
            .finish(&table_rows(&self.items, now, None), now - self.began);
        exit_code(self.states())
    }

    /// One look at each item that may go on ([`runnable`]), in their order.
    /// Whether one began, settled or promoted common, so that the next look
    /// comes without a wait.
    fn tick(&mut self) -> bool {
        let mut moved = false;
        for i in runnable(&self.items) {
            if !self.items[i].state.settled() {
                moved |= self.step(i);
            }
        }
        moved
    }

    /// Item `i`: landed when it is new, when its last run failed, or when
    /// it waits and its status changed (or [`RERUN_PERIOD`] passed);
    /// whether it began (and did not fail), settled or promoted common.
    fn step(&mut self, i: usize) -> bool {
        let now = self.clock.now();
        let fresh = self.items[i].state == State::Queued;
        if fresh
            && self.items[i].item.is_bump()
            && self
                .items
                .iter()
                .any(|f| !f.item.is_bump() && !f.state.through())
        {
            let why = "not every change landed; swl bump moves the consumers once they have";
            let f = &mut self.items[i];
            f.state = State::Skipped(why.into());
            f.settled = Some(now);
            self.note(i, Tone::Warn, &format!("skipped: {why}"));
            return true;
        }
        if !fresh && self.items[i].failing.is_some() {
            self.items[i].fingerprint = None;
        } else if !fresh {
            let item = self.items[i].item.clone();
            let doing = format!("reading the status of {}", item.name);
            let fingerprint = self.busy(None, &doing, |d| d.probe(&item));
            let f = &mut self.items[i];
            let quiet = fingerprint.is_some()
                && fingerprint == f.fingerprint
                && f.last_run.is_some_and(|t| now - t < RERUN_PERIOD);
            if quiet {
                return false;
            }
            f.fingerprint = fingerprint;
        }
        let f = &mut self.items[i];
        f.began.get_or_insert(now);
        f.last_run = Some(now);
        let item = self.items[i].item.clone();
        let doing = match item.is_bump() {
            true => "bumping".to_string(),
            false => format!("landing {}", item.name),
        };
        self.show(Some(i), &doing);
        let (ended, bump, mut lines) = self.busy(Some(i), &doing, |d| d.land(&item));
        let now = self.clock.now();
        let (state, failed) = match ended {
            Ok(Ended::Done | Ended::Planned) => (State::Landed, false),
            Ok(Ended::NothingToLand(why)) => (State::NothingToLand(why), false),
            Ok(Ended::Waits(Waits::Nobody, msg)) => (State::Waiting(msg), false),
            Ok(Ended::Waits(waits, msg)) => (State::Stuck(waits, msg), false),
            // The bump said its errors.
            Ok(Ended::Failed(e)) => (self.failed_run(i, e, true, false, &mut lines), true),
            Err(e) => {
                let lasting = LastingRefusal::is_in(&e);
                let state = self.failed_run(i, format!("{e:#}"), false, lasting, &mut lines);
                (state, true)
            }
        };
        {
            let f = &mut self.items[i];
            f.state = state;
            // A run that reports no view (a failed one) keeps the last.
            if let Some(mut view) = bump {
                if let Some(before) = &f.bump {
                    view.carry_merged(before);
                }
                f.bump = Some(view);
            }
            if !failed {
                f.failing = None;
            }
            if f.state.settled() {
                f.settled = Some(now);
            }
            if !repeats(&lines, &f.last_lines) {
                self.display.log_of(&f.item.name, &lines);
            }
            f.last_lines = lines;
        }
        self.part_times(i, now);
        let settled = self.items[i].state.settled();
        let promoted = !self.items[i].common_done
            && match &self.items[i].state {
                s if s.through() => true,
                State::Waiting(_) if !failed => self.busy(
                    None,
                    &format!("reading the promotion of common by {}", item.name),
                    |d| d.common_promoted(&item),
                ),
                _ => false,
            };
        if promoted {
            self.items[i].common_done = true;
        }
        if settled && !self.items[i].state.through() {
            self.skip_dependents(i);
        }
        self.show(None, "");
        // A failed run is tried again after a wait, as one that waits.
        (fresh && !failed) || settled || promoted
    }

    /// Item `i`'s run failed with `e`, which it `said` or not: counted, and
    /// said in a line added to `lines`. Its state: failed after
    /// [`ERRORS_TO_FAIL`] in a row, or at once when `e` is `lasting` (a
    /// [`LastingRefusal`], which another run would meet again), else a
    /// wait for nobody, until the next `--interval`.
    fn failed_run(
        &mut self,
        i: usize,
        e: String,
        said: bool,
        lasting: bool,
        lines: &mut Vec<String>,
    ) -> State {
        let f = &mut self.items[i];
        let n = f.failing.as_ref().map_or(0, |(n, _)| *n) + 1;
        f.failing = Some((n, e.clone()));
        let what = match said {
            true => "failed".to_string(),
            false => format!("error: {e}"),
        };
        let fails = lasting || n >= ERRORS_TO_FAIL;
        let then = match (lasting, fails) {
            (true, _) => "running it again would not clear it: it fails".to_string(),
            (false, true) => format!("{n} in a row: it fails"),
            (false, false) => format!(
                "{n} of {ERRORS_TO_FAIL} in a row; tries again in {}",
                display::duration_text(self.opts.interval)
            ),
        };
        lines.push(
            self.display
                .note_line(&f.item.name, Tone::Error, &format!("{what} ({then})")),
        );
        match fails {
            true => State::Failed(e),
            false => State::Waiting(format!("error: {e}")),
        }
    }

    /// The items not begun that need the MR of item `i`, which did not
    /// land, are skipped; and theirs in turn.
    fn skip_dependents(&mut self, i: usize) {
        let items: Vec<Item> = self.items.iter().map(|f| f.item.clone()).collect();
        let now = self.clock.now();
        for j in 0..self.items.len() {
            let Some(mr) = plan::needs(&items, j, i) else {
                continue;
            };
            if self.items[j].state != State::Queued {
                continue;
            }
            let why = match items[i].name == mr {
                true => format!("it needs {mr}, which did not land"),
                false => format!("it needs {mr}, which did not land with {}", items[i].name),
            };
            self.note(j, Tone::Warn, &format!("skipped: {why}"));
            self.items[j].state = State::Skipped(why);
            self.items[j].settled = Some(now);
            self.skip_dependents(j);
        }
    }

    /// Waits `d`, the table's times going on: each second, or on a
    /// terminal each [`display::TICK`], saying when the next look comes.
    fn wait(&mut self, d: Duration) {
        let until = self.clock.now() + d;
        let step = match self.display.live() {
            true => display::TICK,
            false => Duration::from_secs(1),
        };
        loop {
            let now = self.clock.now();
            if now >= until {
                return;
            }
            self.clock.sleep((until - now).min(step));
            let next = until.saturating_duration_since(self.clock.now());
            let next = format!(
                "next look in {}",
                display::duration_text(whole_seconds(next))
            );
            self.show(None, &next);
        }
    }

    /// `work` with the driver. On a terminal the table is redrawn meanwhile
    /// each [`display::TICK`], from another thread, item `running` (if any)
    /// as running and saying `doing` and the command that runs now
    /// ([`crate::logging::doing`]): so that a long run (a fetch, a relock)
    /// shows that it is busy, and with what. The live display has the
    /// system clock ([`run`]), which the redraws read.
    fn busy<T>(
        &mut self,
        running: Option<usize>,
        doing: &str,
        work: impl FnOnce(&mut dyn Driver) -> T,
    ) -> T {
        if !self.display.live() {
            return work(&mut *self.driver);
        }
        let (deadline, interval) = (self.deadline(), self.opts.interval);
        let (items, display, driver) = (&self.items, &mut *self.display, &mut *self.driver);
        thread::scope(|scope| {
            let (done, wait_done) = mpsc::channel::<()>();
            scope.spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    wait_done.recv_timeout(display::TICK)
                {
                    let now = Instant::now();
                    let rows = table_rows(items, now, running);
                    let left = whole_seconds(
                        deadline.map_or(Duration::ZERO, |d| d.saturating_duration_since(now)),
                    );
                    let doing = match crate::logging::doing() {
                        Some(command) => format!("{doing}: {command}"),
                        None => doing.to_string(),
                    };
                    display.table(&rows, left, interval, &doing);
                }
            });
            let answer = work(driver);
            drop(done);
            answer
        })
    }

    /// No run can go on, for `e`: each item that has not settled fails,
    /// said once.
    fn fail_all(&mut self, e: &str) {
        let now = self.clock.now();
        let line = self.display.line(Tone::Error, &format!("error: {e}"));
        self.display.log(&[line]);
        for f in self.items.iter_mut().filter(|f| !f.state.settled()) {
            f.state = State::Failed(e.to_string());
            f.settled = Some(now);
        }
    }

    /// The deadline: each item that has not settled timed out; one whose
    /// last run failed fails.
    fn time_out(&mut self) {
        let now = self.clock.now();
        for i in 0..self.items.len() {
            let f = &self.items[i];
            let (state, tone, note) = match (&f.state, &f.failing) {
                (State::Waiting(_), Some((_, e))) => (
                    State::Failed(e.clone()),
                    Tone::Error,
                    format!("error: {e} (still at the deadline: it fails)"),
                ),
                (State::Waiting(msg), None) => (
                    State::TimedOut(msg.clone()),
                    Tone::Nobody,
                    format!("timed out: {msg}"),
                ),
                (State::Queued, _) => (
                    State::TimedOut("not begun".to_string()),
                    Tone::Nobody,
                    "timed out: not begun".to_string(),
                ),
                _ => continue,
            };
            self.note(i, tone, &note);
            let f = &mut self.items[i];
            f.state = state;
            f.settled = Some(now);
        }
    }

    /// A line of the run about item `i`, logged.
    fn note(&mut self, i: usize, tone: Tone, text: &str) {
        let name = &self.items[i].item.name;
        let line = self.display.note_line(name, tone, text);
        self.display.log_of(name, &[line]);
    }

    /// The bump item `i`'s sub-rows' times, from its last run's view: a
    /// part that left "queued" began with that run (which began before the
    /// part did), and one that is through — merged, done, or failed —
    /// settled now, its time frozen at that; one that is not any more,
    /// after a failed part was retried, unsettles.
    fn part_times(&mut self, i: usize, now: Instant) {
        let Some(view) = self.items[i].bump.clone() else {
            return;
        };
        let run = self.items[i].last_run.unwrap_or(now);
        let times = &mut self.items[i].part_times;
        for p in view.parts() {
            if p.stage == bump::PartStage::Queued {
                continue;
            }
            let through = matches!(
                p.stage,
                bump::PartStage::Merged | bump::PartStage::Done | bump::PartStage::Failed
            );
            let (_, settled) = times.entry(p.name.clone()).or_insert((run, None));
            *settled = match through {
                true => (*settled).or(Some(now)),
                false => None,
            };
        }
    }

    /// Redraws the table, item `running` (if any) as running now, saying
    /// what the run is `doing`.
    fn show(&mut self, running: Option<usize>, doing: &str) {
        let now = self.clock.now();
        let left = self
            .deadline()
            .map_or(Duration::ZERO, |d| d.saturating_duration_since(now));
        // The first look says the timeout as given.
        let left = whole_seconds(left);
        let rows = table_rows(&self.items, now, running);
        self.display.table(&rows, left, self.opts.interval, doing);
    }
}

/// `d` in whole seconds, rounded up.
fn whole_seconds(d: Duration) -> Duration {
    Duration::from_secs(d.as_secs() + u64::from(d.subsec_nanos() > 0))
}

/// What queued item `i` waits for, for its row.
fn queued_for(items: &[Followed], i: usize) -> String {
    match blocked(items, i) {
        Some(Blocked::Promotion(j)) => {
            format!("after the promotion of common by {}", items[j].item.name)
        }
        Some(Blocked::Lane(j)) => format!("after {}", items[j].item.name),
        None => String::new(),
    }
}

/// The table's rows of `items` at `now`, item `running` (if any) as
/// running now: the bump's row followed by its parts' sub-rows, its
/// message the progress summary its runs report.
fn table_rows(items: &[Followed], now: Instant, running: Option<usize>) -> Vec<TableRow> {
    let mut out = Vec::new();
    for (i, f) in items.iter().enumerate() {
        let elapsed = f.began.map(|b| f.settled.unwrap_or(now) - b);
        let (stage, tone, msg) = match &f.state {
            _ if running == Some(i) => ("running", Tone::Plain, String::new()),
            State::Queued => ("queued", Tone::Plain, queued_for(items, i)),
            State::Waiting(msg) => ("waits: nobody", Tone::Nobody, msg.clone()),
            State::Landed if f.item.is_bump() => ("done", Tone::Good, String::new()),
            State::Landed => (display::LANDED, Tone::Good, String::new()),
            State::LandedBefore(why) => (display::LANDED, Tone::Good, why.clone()),
            State::NothingToLand(why) => (display::NOTHING_TO_LAND, Tone::Plain, why.clone()),
            State::Stuck(Waits::Owner, msg) => ("waits: owner", Tone::Owner, msg.clone()),
            State::Stuck(_, msg) => ("waits: anyone", Tone::Warn, msg.clone()),
            State::Failed(e) => ("error", Tone::Error, e.clone()),
            State::TimedOut(msg) => ("timed out", Tone::Nobody, msg.clone()),
            State::Skipped(why) => ("skipped", Tone::Warn, why.clone()),
            State::LandsWith(with) => {
                let landed = items
                    .iter()
                    .any(|g| g.item.name == *with && g.state.through());
                match landed {
                    true => (display::LANDED, Tone::Good, format!("with {with}")),
                    false => ("lands with", Tone::Plain, with.clone()),
                }
            }
        };
        // The bump's row says its progress summary, naming the part it
        // waits for: its sub-rows carry the parts' own messages.
        let msg = match (&f.bump, &f.state) {
            (
                Some(view),
                State::Waiting(_)
                | State::Stuck(..)
                | State::Failed(_)
                | State::TimedOut(_)
                | State::Landed,
            ) => view.summary.clone(),
            _ => msg,
        };
        out.push(TableRow {
            name: f.item.shown_name(),
            lane: match f.item.is_bump() {
                true => "every repo".to_string(),
                false => f.lanes().join(", "),
            },
            stage: stage.to_string(),
            tone,
            message: msg,
            elapsed,
            change: !f.item.is_bump(),
            sub: false,
        });
        if let Some(view) = &f.bump {
            out.extend(sub_rows(view, &f.part_times, now));
        }
    }
    out
}

/// The bump's sub-rows, one per part of `view`, indented under its own
/// row (`name`, `stage`, `elapsed`, `message`; no lane), the columns
/// aligned with the other rows: the consumer's MR a link once it has one,
/// its plain repo name while still queued; the tone good through, error
/// failed, else the owner's or anyone's when the part waits for them, plain
/// (muted) otherwise. Counted in no "N of M landed".
fn sub_rows(
    view: &bump::View,
    times: &BTreeMap<String, (Instant, Option<Instant>)>,
    now: Instant,
) -> Vec<TableRow> {
    view.parts()
        .map(|p| {
            let stage = match p.stage {
                bump::PartStage::Queued => "queued",
                bump::PartStage::Running => "running",
                bump::PartStage::Opened => "opened",
                bump::PartStage::CiPending => "CI pending",
                bump::PartStage::Scheduled => "merge scheduled",
                bump::PartStage::Merged => "merged",
                bump::PartStage::Done => "done",
                bump::PartStage::Failed => "failed",
            };
            // As the rows' waits are toned; muted waiting for nobody.
            let tone = match (p.stage, p.waits) {
                (bump::PartStage::Merged | bump::PartStage::Done, _) => Tone::Good,
                (bump::PartStage::Failed, _) => Tone::Error,
                (_, Some(Waits::Owner)) => Tone::Owner,
                (_, Some(Waits::Anyone)) => Tone::Warn,
                _ => Tone::Plain,
            };
            let name = match p.mr {
                Some(n) => MrRef::new(&p.name, n).link(),
                None => p.name.clone(),
            };
            TableRow {
                name: format!("  {name}"),
                lane: String::new(),
                stage: stage.to_string(),
                tone,
                message: p.message.clone(),
                elapsed: times
                    .get(&p.name)
                    .map(|(b, settled)| settled.unwrap_or(now) - *b),
                change: false,
                sub: true,
            }
        })
        .collect()
}

/// Whether a run's `lines` say nothing that the run before did not: each
/// of them, in their order, among the lines `before`. A run that reached
/// the same wait again (requesting a merge already scheduled, say) does.
fn repeats(lines: &[String], before: &[String]) -> bool {
    let mut before = before.iter();
    lines.iter().all(|l| before.any(|b| b == l))
}

/// The options of the runs of `land` that a follow run makes: as given,
/// but each wait for the mirror and the forge a single look, so that the
/// follow run does the waiting, and a run of the follow loop
/// ([`land::Options::follow`]), whose messages say nothing to rerun.
pub(crate) fn inner_options(opts: &land::Options) -> land::Options {
    land::Options {
        dry_run: opts.dry_run,
        keep: opts.keep,
        direct: opts.direct,
        force: opts.force,
        follow: true,
        timeout: Duration::ZERO,
        interval: opts.interval,
    }
}

/// The [`Driver`] of `swl land`: [`land::land`] for a workspace,
/// [`land::land_from`] for an MR, the status from [`status::collect`] or
/// [`status::collect_from`]; [`bump::bump`] for the bump.
pub(crate) struct LandDriver<'a> {
    config: &'a Config,
    cwd: &'a Path,
    reader: &'a dyn PrReader,
    writer: &'a dyn ForgeWriter,
    history: &'a dyn History,
    swl: &'a Path,
    /// As [`inner_options`] makes them.
    opts: land::Options,
    /// `bump --check`.
    pub(crate) check: bool,
    /// The run's lock, which the bump extends to every repo.
    pub(crate) lock: Option<RunLock>,
    /// Whether a run of the bump began: the next ones run it again,
    /// behind or not.
    bump_begun: bool,
}

impl<'a> LandDriver<'a> {
    /// The driver of `swl land` with `opts` ([`inner_options`]); without
    /// `--check` for the bump, and without a lock.
    pub(crate) fn new(
        config: &'a Config,
        cwd: &'a Path,
        reader: &'a dyn PrReader,
        writer: &'a dyn ForgeWriter,
        history: &'a dyn History,
        swl: &'a Path,
        opts: land::Options,
    ) -> Self {
        Self {
            config,
            cwd,
            reader,
            writer,
            history,
            swl,
            opts,
            check: false,
            lock: None,
            bump_begun: false,
        }
    }

    /// One run of `swl land` for `item`, with its flags, its lines where
    /// they go.
    fn land_now(&self, item: &Item, opts: &land::Options) -> Result<Ended> {
        let opts = &item.flags.apply(opts);
        match &item.target {
            Target::Bump { .. } => {
                bail!("the bump is no change to land")
            }
            Target::Gone { arg, .. } => bail!("no workspace {arg}: nothing to land"),
            Target::Workspace(root) => {
                land::land(root, self.config, self.reader, self.writer, opts)
            }
            Target::Mr { from, workspace } => land::land_from(
                self.config,
                self.cwd,
                from,
                workspace.as_deref(),
                self.reader,
                self.writer,
                self.swl,
                opts,
            ),
        }
    }
}

impl LandDriver<'_> {
    /// A new bump: its first run looks again whether a consumer is
    /// behind.
    pub(crate) fn new_bump(&mut self) {
        self.bump_begun = false;
    }

    /// One run of `swl bump`, with every repo locked, and what the follow
    /// table shows of it; when `only_if_behind`, none when no consumer is
    /// behind the promotion branch and common's master is not ahead of it
    /// with `swl bump`'s own commits alone (a bump relocked on master but
    /// not promoted, which a rerun finishes; other commits are `swl
    /// promote`'s, said only) — no view then, for a bump that ran nothing.
    fn bump_now(&mut self, only_if_behind: bool) -> Result<(Ended, Option<bump::View>)> {
        if only_if_behind && !self.bump_begun {
            let (tip, behind) =
                behind_promoted::consumers_behind(self.config, &Fetcher::new(true), "swl land")?;
            let unpromoted = tip.unpromoted();
            if let Some(u) = &unpromoted {
                style::say("swl land", Tone::Plain, &u.line);
            }
            if behind.is_empty() && !unpromoted.as_ref().is_some_and(|u| u.by_bump) {
                style::say(
                    "swl land",
                    Tone::Plain,
                    format!(
                        "no consumer is behind {} at {}: nothing to bump",
                        tip.branch,
                        short(&tip.rev)
                    ),
                );
                return Ok((Ended::Done, None));
            }
            if !behind.is_empty() {
                style::say("swl land", Tone::Plain, behind_promoted::heading(&tip));
                behind.iter().for_each(style::out);
            }
        }
        if let Some(lock) = &mut self.lock {
            let all = self.config.repos().map(|(r, _)| r.to_string()).collect();
            if let Err(e) = lock.extend(self.config, &all) {
                return Ok((Ended::Waits(Waits::Nobody, format!("{e:#}")), None));
            }
        }
        self.bump_begun = true;
        let opts = bump::Options {
            land: inner_options(&self.opts),
            check: self.check,
        };
        let (ended, view) = bump::bump(self.config, self.reader, self.writer, self.history, &opts)?;
        Ok((ended, Some(view)))
    }

    /// What the bump waits for, as a text that changes when it does:
    /// common's master and promotion branch on the forge, and each
    /// consumer's bump MR, its head and CI.
    fn bump_probe(&self) -> Option<String> {
        let fetcher = Fetcher::new(true);
        let target = bump::promotion_target(self.config, &fetcher, "swl bump").ok()?;
        let rc = self.config.repo(COMMON_REPO).ok()?;
        let base = self.config.base_for(COMMON_REPO);
        let remote = base_remote(&rc.source, base).ok()??;
        let master = bump::base_branch(base);
        let tips = git(
            &rc.source,
            &[
                "ls-remote",
                &remote,
                &format!("refs/heads/{master}"),
                &format!("refs/heads/{}", target.branch),
            ],
        )
        .ok()?;
        let mut out = vec![tips];
        for (repo, _) in self.config.repos().filter(|(r, _)| *r != COMMON_REPO) {
            let base = bump::base_branch(self.config.base_for(repo));
            let mr = match self.reader.pr_of_branch(repo, base, bump::BUMP_BRANCH) {
                Ok(Some(info)) => {
                    let ci = self.reader.commit_status(repo, &info.head_sha);
                    format!("{repo}: {:?} {} {ci:?}", info.state, info.head_sha)
                }
                other => format!("{repo}: {:?}", other.map(|_| ())),
            };
            out.push(mr);
        }
        Some(out.join("\n"))
    }
}

impl Driver for LandDriver<'_> {
    /// The run's lines: what it told at once (from any thread, the forge
    /// readers' warnings), which the display would otherwise redraw over,
    /// then its progress, then what it told.
    fn land(&mut self, item: &Item) -> (Result<Ended>, Option<bump::View>, Vec<String>) {
        let (((run, told), progress), mut lines) = style::captured_at_once(|| {
            style::captured_stdout(|| {
                style::captured(|| match item.target {
                    Target::Bump { only_if_behind } => self
                        .bump_now(only_if_behind)
                        .map(|(ended, view)| (Ok(ended), view)),
                    _ => self
                        .land_now(item, &self.opts)
                        .map(|ended| (Ok(ended), None)),
                })
            })
        });
        let (ended, view) = match run {
            Ok((ended, view)) => (ended, view),
            Err(e) => (Err(e), None),
        };
        lines.extend(progress);
        lines.extend(told);
        (ended, view, lines)
    }

    fn probe(&mut self, item: &Item) -> Option<String> {
        let fetcher = Fetcher::new(true);
        let (rows, _) = style::captured(|| match &item.target {
            Target::Bump { .. } | Target::Gone { .. } => Err(anyhow::anyhow!("not a change")),
            Target::Workspace(root) => Workspace::scan(root)
                .and_then(|ws| status::collect(&ws, self.config, self.reader, &fetcher)),
            Target::Mr { from, .. } => {
                status::collect_from(self.config, from, self.reader, &fetcher)
            }
        });
        match &item.target {
            Target::Bump { .. } => style::captured(|| self.bump_probe()).0,
            _ => rows.ok().map(|rows| fingerprint(&rows)),
        }
    }

    fn common_promoted(&mut self, item: &Item) -> bool {
        let numbers: Vec<u64> = item
            .lands()
            .filter_map(|m| m.rsplit_once('#'))
            .filter(|(repo, _)| *repo == COMMON_REPO)
            .filter_map(|(_, n)| n.parse().ok())
            .collect();
        if numbers.is_empty() {
            return false;
        }
        let fetcher = Fetcher::new(true);
        let (tip, _) =
            style::captured(|| behind_promoted::promoted_tip(self.config, &fetcher, "swl land"));
        let Ok(tip) = tip else {
            return false;
        };
        numbers
            .into_iter()
            .all(|n| match self.reader.pr(COMMON_REPO, n) {
                Ok(Some(PrInfo {
                    agit: None,
                    state: PrState::Merged { merge_commit },
                    ..
                })) => tip.has(&merge_commit),
                _ => false,
            })
    }

    fn before_look(&mut self) -> Result<()> {
        crate::workspace_location::current_dir().map(|_| ())
    }
}

/// The repos that landing `items` writes to, which its run locks
/// ([`crate::run_lock`]): each one's consumers and the repos of its
/// entries, and common when it lands an MR of common.
pub(crate) fn repos(items: &[Item]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for item in items {
        out.extend(item.consumers.iter().cloned());
        out.extend(
            item.entries
                .iter()
                .filter_map(|e| e.rsplit_once('#'))
                .map(|(repo, _)| repo.to_string()),
        );
        if item.lands_common() {
            out.insert(COMMON_REPO.to_string());
        }
    }
    out
}

/// Why the argument `arg`, whose workspace is gone and whose branch has
/// the merged MR `mr`, counts as landed.
fn gone(arg: &str, mr: &str) -> String {
    format!("no workspace {arg}: the MR of its branch, {mr}, is merged")
}

/// What an item that lands with the item `with` ([`Item::lands_with`])
/// says of it.
fn lands_with(with: &str) -> String {
    format!("lands with {with}, whose swl.toml names it")
}

/// The rows' stages, steps, waits and details, as one text.
fn fingerprint(rows: &[Row]) -> String {
    rows.iter()
        .map(|r| {
            format!(
                "{} {:?} {} | {} | {} | {}",
                r.name,
                r.follows,
                r.verdict.stage,
                r.verdict.next,
                r.verdict.waits,
                r.details.join("; ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `swl land --dry-run` of several items: a dry run of each in their
/// order, as `swl land --dry-run` of each prints it; an item whose run
/// fails is said so, and the others are run. Exit status 0, 2 after a
/// failure.
pub(crate) fn dry_run(items: &[Item], driver: &LandDriver, opts: &land::Options) -> ExitCode {
    let mut failed = false;
    for item in items {
        if let Some(with) = &item.lands_with {
            style::say(
                &format!("swl land: {}", item.name),
                Tone::Plain,
                lands_with(with),
            );
            continue;
        }
        if let Target::Gone { arg, mr } = &item.target {
            style::say(
                &format!("swl land: {arg}"),
                Tone::Good,
                format!("landed: {}", gone(arg, mr)),
            );
            continue;
        }
        style::say("swl land", Tone::Plain, format!("dry run of {}", item.name));
        if let Err(e) = driver.land_now(item, opts) {
            style::tell("swl land", Tone::Error, format!("{}: {e:#}", item.name));
            failed = true;
        }
    }
    match failed {
        true => ExitCode::from(2),
        false => ExitCode::SUCCESS,
    }
}

/// `cmd --follow` (`swl land`, `swl bump`): follows `items` with
/// `driver`, on stdout; the exit status.
pub(crate) fn run(
    cmd: &'static str,
    items: Vec<Item>,
    driver: &mut dyn Driver,
    opts: Options,
) -> ExitCode {
    let mut display = Display::stdout(cmd);
    let mut clock = SystemClock;
    let code = Follow::new(items, driver, &mut clock, &mut display, opts).run();
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, VecDeque};

    use anyhow::anyhow;

    use super::*;

    /// What each run of an item ends with, in turn (the last one again
    /// once they are used up), and the status it reads: the same until the
    /// probe that `changes_after` names, then another at each probe.
    #[derive(Default)]
    struct Script {
        runs: BTreeMap<String, VecDeque<Result<Ended, String>>>,
        /// Item names in the order of their runs.
        ran: Vec<String>,
        /// The runs after which an item's part of common is promoted.
        promoted_after: BTreeMap<String, usize>,
        /// Each item's probes so far.
        probes: BTreeMap<String, usize>,
        changes: BTreeMap<String, usize>,
        /// The look before which the current directory is gone.
        cwd_gone_at: Option<usize>,
        /// Each run lasts until this holds, a git fetch running meanwhile.
        run_until: Option<Box<dyn Fn() -> bool>>,
        looks: usize,
        /// The errors of runs that are a [`LastingRefusal`].
        lasting: BTreeSet<String>,
        /// The bump's view, per item name: what its runs report for the
        /// table's sub-rows.
        bumps: BTreeMap<String, bump::View>,
    }

    impl Script {
        fn with(mut self, name: &str, runs: Vec<Result<Ended, String>>) -> Self {
            self.runs.insert(name.into(), runs.into());
            self
        }

        fn changes_after(mut self, name: &str, probes: usize) -> Self {
            self.changes.insert(name.into(), probes);
            self
        }

        fn promoted_after(mut self, name: &str, runs: usize) -> Self {
            self.promoted_after.insert(name.into(), runs);
            self
        }
    }

    impl Driver for Script {
        fn land(&mut self, item: &Item) -> (Result<Ended>, Option<bump::View>, Vec<String>) {
            self.ran.push(item.name.clone());
            if let Some(until) = &self.run_until {
                let fetch =
                    crate::logging::Running::start(std::process::Command::new("git").args([
                        "-C",
                        "/s/swan-lake.git",
                        "fetch",
                    ]));
                // Only stops a hung test: the redraws come from another
                // thread, which a loaded machine may run late.
                let backstop = Instant::now() + Duration::from_secs(60);
                while !until() && Instant::now() < backstop {
                    thread::sleep(display::TICK);
                }
                drop(fetch);
            }
            let runs = self.runs.get_mut(&item.name).expect("scripted");
            let next = match runs.len() {
                1 => runs[0].clone(),
                _ => runs.pop_front().expect("one run at least"),
            };
            let lines = vec![format!("{}: {next:?}", item.name)];
            let view = self.bumps.get(&item.name).cloned();
            let next = next.map_err(|e| match self.lasting.contains(&e) {
                true => LastingRefusal(e).into(),
                false => anyhow!(e),
            });
            (next, view, lines)
        }

        fn common_promoted(&mut self, item: &Item) -> bool {
            let runs = self.ran.iter().filter(|n| **n == item.name).count();
            self.promoted_after
                .get(&item.name)
                .is_some_and(|after| runs >= *after)
        }

        fn probe(&mut self, item: &Item) -> Option<String> {
            let n = self.probes.entry(item.name.clone()).or_default();
            *n += 1;
            let changed = self.changes.get(&item.name).is_some_and(|c| *n >= *c);
            Some(format!("{} {}", item.name, if changed { *n } else { 0 }))
        }

        fn before_look(&mut self) -> Result<()> {
            self.looks += 1;
            match self.cwd_gone_at.is_some_and(|at| self.looks >= at) {
                true => Err(anyhow!("the current directory is gone")),
                false => Ok(()),
            }
        }
    }

    fn nobody(msg: &str) -> Result<Ended, String> {
        Ok(Ended::Waits(Waits::Nobody, msg.into()))
    }

    /// The item of the MR `from` (`repo#N`), whose `swl.toml` names
    /// `entries`.
    fn item(from: &str, entries: &[&str]) -> Item {
        let mut item = Item::mr(from, None);
        item.consumers
            .insert(from.split_once('#').unwrap().0.to_string());
        item.own = Some(from.to_string());
        item.entries = entries.iter().map(|e| e.to_string()).collect();
        item
    }

    fn follow(script: &mut Script, names: &[&str], timeout: u64) -> (u8, Vec<State>, Duration) {
        let items = names.iter().map(|n| item(n, &[])).collect();
        follow_items(script, items, timeout)
    }

    fn follow_items(
        script: &mut Script,
        items: Vec<Item>,
        timeout: u64,
    ) -> (u8, Vec<State>, Duration) {
        let (code, states, took, _) = follow_lines(script, items, timeout, 10);
        (code, states, took)
    }

    /// [`follow_items`], looking every `interval` seconds, with the lines
    /// it showed.
    fn follow_lines(
        script: &mut Script,
        items: Vec<Item>,
        timeout: u64,
        interval: u64,
    ) -> (u8, Vec<State>, Duration, Vec<String>) {
        let mut clock = FakeClock {
            now: Instant::now(),
        };
        let began = clock.now;
        let mut display = Display::captured();
        let opts = Options {
            timeout: Some(Duration::from_secs(timeout)),
            interval: Duration::from_secs(interval),
        };
        let (code, states) = {
            let mut f = Follow::new(items, script, &mut clock, &mut display, opts);
            let code = f.run();
            (code, f.states().into_iter().cloned().collect())
        };
        (code, states, clock.now - began, display.lines())
    }

    #[test]
    fn a_run_that_says_nothing_new_is_not_repeated() {
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let first = lines(&[
            "a#1",
            "├─ merged",
            "b#2",
            "├─ request merge",
            "└─ waits: CI",
        ]);
        assert!(repeats(
            &lines(&["b#2", "├─ request merge", "└─ waits: CI"]),
            &first
        ));
        assert!(repeats(&first, &first));
        assert!(repeats(&[], &first));
        assert!(!repeats(&lines(&["b#2", "└─ waits: mirror"]), &first));
        // In their order only.
        assert!(!repeats(&lines(&["b#2", "a#1"]), &first));
        assert!(!repeats(&first, &[]));
    }

    #[test]
    fn exit_status_is_the_most_actionable_stop() {
        let stuck = |w| State::Stuck(w, "x".into());
        let timed = State::TimedOut("x".into());
        assert_eq!(exit_code(&[State::Landed, State::Landed]), 0);
        assert_eq!(exit_code(&[State::Landed, timed.clone()]), 5);
        assert_eq!(exit_code(&[timed.clone(), stuck(Waits::Anyone)]), 4);
        assert_eq!(
            exit_code(&[stuck(Waits::Anyone), stuck(Waits::Owner), timed.clone()]),
            3
        );
        assert_eq!(
            exit_code(&[stuck(Waits::Owner), State::Failed("e".into())]),
            2
        );
        assert_eq!(exit_code(&[]), 0);
    }

    #[test]
    fn waiting_for_nobody_is_absorbed_until_it_lands() {
        let mut script = Script::default()
            .with(
                "a#1",
                vec![
                    nobody("CI"),
                    nobody("CI"),
                    nobody("mirror"),
                    Ok(Ended::Done),
                ],
            )
            .changes_after("a#1", 3);
        let (code, states, took) = follow(&mut script, &["a#1"], 3600);
        assert_eq!(code, 0);
        assert_eq!(states, [State::Landed]);
        // Run once new, once more after its own writes; then only when the
        // status changed (the third look), and again after that.
        assert_eq!(script.ran.len(), 4, "{:?}", script.ran);
        assert!(took < Duration::from_secs(60), "{took:?}");
    }

    #[test]
    fn a_steady_status_is_landed_again_at_least_every_period() {
        let mut script =
            Script::default().with("a#1", vec![nobody("CI"), nobody("CI"), Ok(Ended::Done)]);
        let (code, states, took) = follow(&mut script, &["a#1"], 3600);
        assert_eq!((code, states), (0, vec![State::Landed]));
        // The status never changes: the third run comes after the period.
        assert_eq!(script.ran.len(), 3);
        assert!(took >= RERUN_PERIOD, "{took:?}");
    }

    #[test]
    fn the_deadline_ends_a_wait_for_nobody_with_5() {
        let mut script = Script::default().with("a#1", vec![nobody("CI pending")]);
        let (code, states, took) = follow(&mut script, &["a#1"], 300);
        assert_eq!(code, 5);
        assert_eq!(states, [State::TimedOut("CI pending".into())]);
        assert_eq!(took, Duration::from_secs(300));
    }

    #[test]
    fn a_stop_for_the_owner_or_anyone_ends_at_once() {
        let mut script = Script::default().with(
            "a#1",
            vec![Ok(Ended::Waits(Waits::Owner, "approve it".into()))],
        );
        let (code, states, took) = follow(&mut script, &["a#1"], 3600);
        assert_eq!(code, 3);
        assert_eq!(states, [State::Stuck(Waits::Owner, "approve it".into())]);
        assert_eq!(took, Duration::ZERO);
    }

    #[test]
    fn a_failing_run_is_tried_again_and_fails_the_third_time_in_a_row() {
        let mut script = Script::default().with("a#1", vec![Err("offline".into())]);
        let (code, states, took, lines) = follow_lines(
            &mut script,
            vec![item("a#1", &[]), item("a#2", &["a#1"])],
            3600,
            10,
        );
        assert_eq!(code, 2);
        assert_eq!(
            states,
            [
                State::Failed("offline".into()),
                State::Skipped("it needs a#1, which did not land".into())
            ]
        );
        // At each interval, not at once.
        assert_eq!(script.ran, ["a#1", "a#1", "a#1"]);
        assert_eq!(took, Duration::from_secs(20));
        let said: Vec<&String> = lines
            .iter()
            .filter(|l| l.starts_with("swl land: ") && !l.starts_with("swl land: after "))
            .collect();
        assert_eq!(
            said,
            [
                "swl land: following a#1, a#2 for up to 1h00m, looking every 10s",
                "swl land: a#1: error: offline (1 of 3 in a row; tries again in 10s)",
                "swl land: a#1: error: offline (2 of 3 in a row; tries again in 10s)",
                "swl land: a#1: error: offline (3 in a row: it fails)",
                "swl land: a#2: skipped: it needs a#1, which did not land",
            ]
        );
    }

    #[test]
    fn a_lasting_refusal_fails_at_once_without_being_tried_again() {
        let refusal = "the layout refuses it; name the checkout x@y";
        let mut script = Script::default().with("a#1", vec![Err(refusal.into())]);
        script.lasting.insert(refusal.into());
        let (code, states, took, lines) = follow_lines(
            &mut script,
            vec![item("a#1", &[]), item("a#2", &["a#1"])],
            3600,
            10,
        );
        assert_eq!(code, 2);
        assert_eq!(
            states,
            [
                State::Failed(refusal.into()),
                State::Skipped("it needs a#1, which did not land".into())
            ]
        );
        assert_eq!(script.ran, ["a#1"]);
        assert_eq!(took, Duration::ZERO);
        assert!(
            lines.contains(&format!(
                "swl land: a#1: error: {refusal} (running it again would not clear it: it fails)"
            )),
            "{lines:#?}"
        );
    }

    #[test]
    fn an_item_that_lands_with_another_does_not_run_and_stands_as_that_one() {
        let mut common = item("swan-lake-common#5", &[]);
        common.lands_with = Some("swan-lake#10".into());
        let items = || {
            vec![
                common.clone(),
                item("swan-lake#10", &["swan-lake-common#5"]),
            ]
        };
        let summary_of = |lines: &[String]| -> Vec<String> {
            let at = lines
                .iter()
                .position(|l| l.starts_with("swl land: after "))
                .unwrap();
            lines[at..]
                .iter()
                .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect()
        };
        let mut script = Script::default().with("swan-lake#10", vec![Ok(Ended::Done)]);
        let (code, states, _, lines) = follow_lines(&mut script, items(), 3600, 10);
        assert_eq!(code, 0);
        assert_eq!(
            states,
            [State::LandsWith("swan-lake#10".into()), State::Landed]
        );
        assert_eq!(script.ran, ["swan-lake#10"]);
        assert!(
            lines.contains(
                &"swl land: swan-lake-common#5: lands with swan-lake#10, whose swl.toml names it"
                    .to_string()
            ),
            "{lines:#?}"
        );
        let summary = summary_of(&lines);
        assert!(summary[0].ends_with(", 2 of 2 landed:"), "{lines:#?}");
        assert_eq!(
            summary[1],
            "swan-lake-common#5 swan-lake-common landed with swan-lake#10"
        );
        // While that one has not landed, it lands with it.
        let mut script = Script::default().with("swan-lake#10", vec![Err("offline".into())]);
        let (code, _, _, lines) = follow_lines(&mut script, items(), 3600, 10);
        assert_eq!(code, 2);
        let summary = summary_of(&lines);
        assert!(summary[0].ends_with(", 0 of 2 landed:"), "{lines:#?}");
        assert_eq!(
            summary[1],
            "swan-lake-common#5 swan-lake-common lands with swan-lake#10"
        );
    }

    #[test]
    fn a_run_that_does_not_fail_starts_the_count_of_failures_over() {
        let mut script = Script::default().with(
            "a#1",
            vec![
                Err("offline".into()),
                Err("offline".into()),
                nobody("CI"),
                Err("forge down".into()),
                Err("forge down".into()),
                Ok(Ended::Done),
            ],
        );
        let (code, states, _) = follow(&mut script, &["a#1"], 3600);
        assert_eq!((code, states), (0, vec![State::Landed]));
        assert_eq!(script.ran.len(), 6);
    }

    #[test]
    fn a_run_that_still_fails_at_the_deadline_fails() {
        let mut script = Script::default().with("a#1", vec![Err("offline".into())]);
        let (code, states, took, lines) = follow_lines(&mut script, vec![item("a#1", &[])], 5, 10);
        assert_eq!(code, 2);
        assert_eq!(states, [State::Failed("offline".into())]);
        // Twice: at the start, and when the deadline came.
        assert_eq!(script.ran.len(), 2);
        assert_eq!(took, Duration::from_secs(5));
        assert!(
            lines.contains(
                &"swl land: a#1: error: offline (still at the deadline: it fails)".into()
            ),
            "{lines:?}"
        );
    }

    #[test]
    fn a_follow_run_looks_every_second_at_most() {
        let mut script = Script::default().with("a#1", vec![nobody("CI")]);
        let (code, _, took, lines) = follow_lines(&mut script, vec![item("a#1", &[])], 5, 0);
        assert_eq!(code, 5);
        assert_eq!(took, Duration::from_secs(5));
        assert!(lines[0].ends_with("looking every 1s"), "{lines:?}");
        // The first run, one after its own writes, then a look each second:
        // the status never changes, so the probes alone.
        assert_eq!(script.ran.len(), 2);
        assert_eq!(script.probes["a#1"], 6);
    }

    #[test]
    fn an_argument_whose_workspace_is_gone_after_its_mr_merged_counts_as_landed() {
        let mut script = Script::default()
            .with("a#1", vec![Ok(Ended::Done)])
            .with("bump", vec![Ok(Ended::Done)]);
        let items = vec![
            Item::gone("SL-1-x", "a#9"),
            item("a#1", &[]),
            Item::bump(true),
        ];
        let (code, states, _, lines) = follow_lines(&mut script, items, 3600, 10);
        assert_eq!(code, 0);
        let why = "no workspace SL-1-x: the MR of its branch, a#9, is merged";
        assert_eq!(
            states,
            [
                State::LandedBefore(why.into()),
                State::Landed,
                State::Landed
            ]
        );
        // Never run; the bump runs after the rest.
        assert_eq!(script.ran, ["a#1", "bump"]);
        assert!(
            lines.contains(&format!("swl land: SL-1-x: landed: {why}")),
            "{lines:?}"
        );
        assert!(
            lines.contains(&format!("  SL-1-x  SL-1-x      landed      {why}")),
            "{lines:?}"
        );
    }

    #[test]
    fn nothing_to_land_is_no_landing() {
        let mut script =
            Script::default().with("a#1", vec![Ok(Ended::NothingToLand("no merged MR".into()))]);
        let (code, states, _, lines) = follow_lines(&mut script, vec![item("a#1", &[])], 3600, 10);
        assert_eq!(code, 0);
        assert_eq!(states, [State::NothingToLand("no merged MR".into())]);
        assert_eq!(
            lines[lines.len() - 2..],
            [
                "swl land: after 0s:",
                "  a#1  nothing to land  0s  no merged MR"
            ]
        );
    }

    /// A part of a bump, for [`Script`]'s views.
    fn part(name: &str, stage: bump::PartStage, message: &str) -> bump::Part {
        bump::Part {
            name: name.into(),
            mr: None,
            stage,
            waits: None,
            message: message.into(),
        }
    }

    #[test]
    fn a_sub_row_is_toned_by_its_stage_then_whom_it_waits_for() {
        let waiting = |name: &str, stage, waits| bump::Part {
            waits: Some(waits),
            ..part(name, stage, "")
        };
        let view = bump::View {
            relock: part("common relock", bump::PartStage::Done, ""),
            promotion: part("common promotion", bump::PartStage::Merged, ""),
            experiments: vec![waiting(
                "swl-next-x",
                bump::PartStage::Running,
                Waits::Anyone,
            )],
            consumers: vec![
                waiting("a", bump::PartStage::Opened, Waits::Owner),
                waiting("b", bump::PartStage::Scheduled, Waits::Nobody),
                waiting("c", bump::PartStage::Failed, Waits::Anyone),
                part("d", bump::PartStage::Queued, ""),
            ],
            summary: String::new(),
        };
        let toned: Vec<(String, Tone)> = sub_rows(&view, &BTreeMap::new(), Instant::now())
            .into_iter()
            .map(|r| (r.stage, r.tone))
            .collect();
        assert_eq!(
            toned,
            [
                ("done".to_string(), Tone::Good),
                ("merged".to_string(), Tone::Good),
                ("running".to_string(), Tone::Warn),
                ("opened".to_string(), Tone::Owner),
                ("merge scheduled".to_string(), Tone::Plain),
                ("failed".to_string(), Tone::Error),
                ("queued".to_string(), Tone::Plain),
            ]
        );
    }

    #[test]
    fn the_bumps_row_expands_into_its_parts_sub_rows() {
        let mut script = Script::default()
            .with("a#1", vec![nobody("CI"), nobody("CI"), Ok(Ended::Done)])
            .changes_after("a#1", 3)
            .with(
                "bump",
                vec![
                    nobody("the bump MRs' CI"),
                    nobody("the bump MRs' CI"),
                    Ok(Ended::Done),
                ],
            )
            .changes_after("bump", 3);
        script.bumps.insert(
            "bump".into(),
            bump::View {
                relock: part("common relock", bump::PartStage::Done, ""),
                promotion: part(
                    "common promotion",
                    bump::PartStage::CiPending,
                    "waiting for the mirror (not yet)",
                ),
                experiments: vec![part("swl-next-x", bump::PartStage::Running, "")],
                consumers: vec![
                    bump::Part {
                        name: "beaking-cove".into(),
                        mr: Some(24),
                        stage: bump::PartStage::Scheduled,
                        waits: Some(Waits::Nobody),
                        message: "beaking-cove#24 waits for CI, then it merges \
                                  (merge when checks succeed)"
                            .into(),
                    },
                    part("swan-lake", bump::PartStage::Merged, ""),
                    part("nixos-config", bump::PartStage::Queued, ""),
                ],
                summary: "1/3 consumers merged; beaking-cove#24 waits for CI".into(),
            },
        );
        let items = vec![item("a#1", &[]), Item::bump(true)];
        let (code, states, _, lines) = follow_lines(&mut script, items, 3600, 10);
        assert_eq!(code, 0);
        assert_eq!(states, [State::Landed, State::Landed]);
        let log = lines.join("\n");
        let summary: Vec<String> = log
            .rsplit_once("\nswl land: after ")
            .unwrap()
            .1
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        // The bump's row says its progress summary, its sub-rows —
        // indented under it, the consumer's MR a link — where its parts
        // stand, their times since their own work began. The bump and its
        // sub-rows count in no "N of M landed".
        assert_eq!(summary[0], "40s, 1 of 1 landed:");
        assert_eq!(summary[1], "a#1 landed 20s");
        assert_eq!(
            summary[2],
            "bump done 20s 1/3 consumers merged; beaking-cove#24 waits for CI"
        );
        assert_eq!(summary[3], "common relock done 0s");
        assert_eq!(
            summary[4],
            "common promotion CI pending 20s waiting for the mirror (not yet)"
        );
        assert_eq!(summary[5], "swl-next-x running 20s");
        assert_eq!(
            summary[6],
            "beaking-cove#24 merge scheduled 20s beaking-cove#24 waits for CI, then it merges \
             (merge when checks succeed)"
        );
        assert_eq!(summary[7], "swan-lake merged 0s");
        assert_eq!(summary[8], "nixos-config queued");
    }

    #[test]
    fn a_stuck_item_skips_those_that_need_it_and_the_rest_go_on() {
        let mut script = Script::default()
            .with(
                "swan-lake-common#5",
                vec![Ok(Ended::Waits(Waits::Owner, "approve it".into()))],
            )
            .with("swan-lake#10", vec![Ok(Ended::Done)])
            .with("nixos-config#20", vec![nobody("CI"), Ok(Ended::Done)])
            .changes_after("nixos-config#20", 1);
        let items = vec![
            item("swan-lake-common#5", &[]),
            item("swan-lake#10", &["swan-lake-common#5"]),
            item("nixos-config#20", &[]),
        ];
        let (code, states, _) = follow_items(&mut script, items, 3600);
        assert_eq!(code, 3);
        assert_eq!(
            states,
            [
                State::Stuck(Waits::Owner, "approve it".into()),
                State::Skipped("it needs swan-lake-common#5, which did not land".into()),
                State::Landed,
            ]
        );
        // One at a time, in their order; the skipped one never runs.
        assert_eq!(
            script.ran,
            ["swan-lake-common#5", "nixos-config#20", "nixos-config#20"]
        );
    }

    #[test]
    fn items_of_one_lane_land_one_after_another_and_lanes_side_by_side() {
        let mut script = Script::default()
            .with("a#1", vec![nobody("CI"), Ok(Ended::Done)])
            .changes_after("a#1", 1)
            .with("a#2", vec![Ok(Ended::Done)])
            .with("b#3", vec![nobody("CI"), Ok(Ended::Done)])
            .changes_after("b#3", 1);
        let (code, states, _) = follow(&mut script, &["a#1", "a#2", "b#3"], 3600);
        assert_eq!((code, states), (0, vec![State::Landed; 3]));
        // b#3 waits beside a#1; a#2 only after a#1, its lane's first.
        assert_eq!(script.ran, ["a#1", "b#3", "a#1", "b#3", "a#2"]);
    }

    #[test]
    fn a_landing_of_common_holds_the_later_lanes_until_it_is_promoted() {
        let mut script = Script::default()
            .with(
                "swan-lake-common#5",
                vec![nobody("CI"), nobody("mirror"), Ok(Ended::Done)],
            )
            .changes_after("swan-lake-common#5", 1)
            .promoted_after("swan-lake-common#5", 2)
            .with("nixos-config#20", vec![Ok(Ended::Done)])
            .with("swan-lake#10", vec![Ok(Ended::Done)]);
        let items = vec![
            item("swan-lake-common#5", &[]),
            item("nixos-config#20", &["swan-lake-common#5"]),
            item("swan-lake#10", &[]),
        ];
        let (code, _, _) = follow_items(&mut script, items, 3600);
        assert_eq!(code, 0);
        // Common alone until promoted (its second run); then the next
        // landing of common beside it; the rest after that one.
        assert_eq!(
            script.ran,
            [
                "swan-lake-common#5",
                "swan-lake-common#5",
                "swan-lake-common#5",
                "nixos-config#20",
                "swan-lake#10"
            ]
        );
    }

    #[test]
    fn a_queued_item_says_what_it_waits_for() {
        let items: Vec<Followed> = [
            item("swan-lake-common#5", &[]),
            item("swan-lake#10", &[]),
            item("swan-lake#11", &[]),
        ]
        .into_iter()
        .map(|item| Followed {
            common_done: !item.lands_common(),
            item,
            state: State::Queued,
            began: None,
            settled: None,
            last_lines: Vec::new(),
            fingerprint: None,
            last_run: None,
            failing: None,
            bump: None,
            part_times: BTreeMap::new(),
        })
        .collect();
        assert_eq!(runnable(&items), [0]);
        assert_eq!(blocked(&items, 1), Some(Blocked::Promotion(0)));
        assert_eq!(blocked(&items, 2), Some(Blocked::Lane(1)));
    }

    #[test]
    fn the_deadline_times_out_the_items_not_begun_too() {
        let mut script = Script::default()
            .with("a#1", vec![nobody("CI")])
            .with("a#2", vec![Ok(Ended::Done)]);
        let (code, states, _) = follow(&mut script, &["a#1", "a#2"], 60);
        assert_eq!(code, 5);
        assert_eq!(
            states,
            [
                State::TimedOut("CI".into()),
                State::TimedOut("not begun".into())
            ]
        );
    }

    #[test]
    fn the_bump_runs_once_every_change_landed_and_is_skipped_else() {
        let mut script = Script::default()
            .with("a#1", vec![nobody("CI"), Ok(Ended::Done)])
            .changes_after("a#1", 1)
            .with("b#2", vec![Ok(Ended::Done)])
            .with("bump", vec![nobody("bump MRs' CI"), Ok(Ended::Done)])
            .changes_after("bump", 1);
        let items = vec![item("a#1", &[]), item("b#2", &[]), Item::bump(true)];
        let (code, states, _) = follow_items(&mut script, items, 3600);
        assert_eq!((code, states), (0, vec![State::Landed; 3]));
        // In a lane of its own, but after every change.
        assert_eq!(script.ran, ["a#1", "b#2", "a#1", "bump", "bump"]);

        let mut script = Script::default()
            .with(
                "a#1",
                vec![Ok(Ended::Waits(Waits::Anyone, "rebase".into()))],
            )
            .with("b#2", vec![Ok(Ended::Done)]);
        let items = vec![item("a#1", &[]), item("b#2", &[]), Item::bump(true)];
        let (code, states, _) = follow_items(&mut script, items, 3600);
        assert_eq!(code, 4);
        assert_eq!(
            states[2],
            State::Skipped(
                "not every change landed; swl bump moves the consumers once they have".into()
            )
        );
        assert!(!script.ran.contains(&"bump".to_string()));
    }

    #[test]
    fn a_bump_that_fails_three_times_in_a_row_fails_the_run() {
        let mut script = Script::default().with("a#1", vec![Ok(Ended::Done)]).with(
            "bump",
            vec![Ok(Ended::Failed("nixos-config: offline".into()))],
        );
        let items = vec![item("a#1", &[]), Item::bump(true)];
        let (code, states, _, lines) = follow_lines(&mut script, items, 3600, 10);
        assert_eq!(code, 2);
        assert_eq!(states[1], State::Failed("nixos-config: offline".into()));
        assert_eq!(script.ran, ["a#1", "bump", "bump", "bump"]);
        // Its own lines said the error.
        assert!(
            lines.contains(&"swl land: bump: failed (1 of 3 in a row; tries again in 10s)".into()),
            "{lines:?}"
        );
    }

    #[test]
    fn the_plain_display_says_each_skip_and_time_out() {
        let mut script = Script::default()
            .with(
                "a#1",
                vec![Ok(Ended::Waits(Waits::Anyone, "rebase".into()))],
            )
            .with("b#2", vec![nobody("CI")]);
        let items = vec![
            item("a#1", &[]),
            item("b#2", &[]),
            item("a#3", &["a#1"]),
            Item::bump(true),
        ];
        let (code, _, _, lines) = follow_lines(&mut script, items, 30, 10);
        assert_eq!(code, 4);
        let said: Vec<&String> = lines
            .iter()
            .filter(|l| l.contains(": skipped: ") || l.contains(": timed out: "))
            .collect();
        assert_eq!(
            said,
            [
                "swl land: a#3: skipped: it needs a#1, which did not land",
                "swl land: b#2: timed out: CI",
                "swl land: bump: timed out: not begun",
            ]
        );
    }

    #[test]
    fn on_a_terminal_a_long_run_shows_what_it_does_and_a_wait_when_it_looks_next() {
        let fetching = " landing a#1: fetching swan-lake";
        let spinners = move |lines: &[String]| -> BTreeSet<char> {
            lines
                .iter()
                .filter(|l| l.ends_with(fetching))
                .filter_map(|l| l.chars().next())
                .collect()
        };
        let mut display = Display::captured_live();
        // The run lasts until the spinner has turned while it fetched, not
        // a set time: on a loaded machine the redraws come late, and the
        // list of running commands, shared with other tests, may name
        // theirs meanwhile.
        let drawn = display.lines_as_they_come();
        let mut script = Script {
            run_until: Some(Box::new(move || spinners(&drawn.lock().unwrap()).len() > 1)),
            ..Script::default()
        }
        .with("a#1", vec![nobody("CI"), nobody("CI"), Ok(Ended::Done)])
        .changes_after("a#1", 2);
        let mut clock = FakeClock {
            now: Instant::now(),
        };
        let opts = Options {
            timeout: Some(Duration::from_secs(60)),
            interval: Duration::from_secs(2),
        };
        let code = Follow::new(
            vec![item("a#1", &[])],
            &mut script,
            &mut clock,
            &mut display,
            opts,
        )
        .run();
        assert_eq!(code, 0);
        let lines = display.lines();
        let status = |text: &str| {
            lines
                .iter()
                .any(|l| l.chars().nth(1) == Some(' ') && l.ends_with(text))
        };
        assert!(status(" starting"), "{lines:?}");
        // Redrawn while the run takes, with the command it runs.
        assert!(status(fetching), "{lines:?}");
        // Between looks, when the next comes.
        assert!(
            status(" next look in 2s") && status(" next look in 1s"),
            "{lines:?}"
        );
        assert!(spinners(&lines).len() > 1, "the spinner turns: {lines:?}");
    }

    #[test]
    fn a_current_directory_gone_before_a_look_fails_the_items_left() {
        let mut script = Script {
            cwd_gone_at: Some(3),
            ..Script::default()
        }
        .with("a#1", vec![Ok(Ended::Done)])
        .with("b#2", vec![nobody("CI")])
        .with("c#3", vec![nobody("the mirror")]);
        let items = vec![item("a#1", &[]), item("b#2", &[]), item("c#3", &[])];
        let (code, states, _, lines) = follow_lines(&mut script, items, 60, 10);
        assert_eq!(code, 2);
        let gone = State::Failed("the current directory is gone".into());
        assert_eq!(states, [State::Landed, gone.clone(), gone]);
        // Two looks ran (the second ran the waiting ones again, their
        // status read for the first time); the third did not.
        assert_eq!(script.ran, ["a#1", "b#2", "c#3", "b#2", "c#3"]);
        let said: Vec<&String> = lines
            .iter()
            .filter(|l| l.starts_with("swl land: ") && l.contains("gone"))
            .collect();
        assert_eq!(said, ["swl land: error: the current directory is gone"]);
    }
}
