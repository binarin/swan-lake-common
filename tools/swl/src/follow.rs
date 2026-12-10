//! `swl land --follow`: lands as `swl land` does, but keeps going instead of
//! stopping where the next step waits for nobody (CI, a mirror, the forge),
//! up to a deadline (`--timeout`).
//!
//! Land is stateless, so following is running it again in-process: one
//! run of [`land::land`] (or [`land::land_from`]) per attempt, with its
//! own waits for the mirror and the forge cut to a single look
//! ([`inner_options`]), so that the waiting is done here. While an item
//! waits for nobody, each `--interval` its state is read as `swl status`
//! reads it ([`Driver::probe`]); land runs again when that changed, and at
//! least every [`RERUN_PERIOD`] also when it did not. A stop that waits for
//! the owner or for anyone ends the item: it is reported, never prompted.
//!
//! What it shows ([`display`]): on a terminal a table redrawn in place,
//! with the lines of the runs under it; else the lines as they come. Then
//! the lines and the final table, as the summary.
//!
//! Ctrl-C just stops: rerunning the same command line goes on from where
//! the change stands.

mod display;
pub(crate) mod plan;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;

use crate::{
    bump::COMMON_REPO,
    config::Config,
    forge::{ForgeWriter, PrReader},
    land::{self, EXIT_NOBODY, Ended, waits_code},
    status::{self, Row, Waits},
    style::{self, Tone},
    workspace::Workspace,
    ws_add::Fetcher,
};

use display::{Display, TableRow};

/// A waiting item is landed again at least this often, also when its
/// status reads the same: a change that the status does not show (a
/// required check the forge counts differently) is not waited for to the
/// deadline.
const RERUN_PERIOD: Duration = Duration::from_secs(60);

/// What a follow run waits for, and how often it looks.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Options {
    /// The deadline, from the start.
    pub(crate) timeout: Duration,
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
        }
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
    /// Its next step waits for the owner or for anyone: it ends here.
    Stuck(Waits, String),
    /// Its run failed: the error.
    Failed(String),
    /// The deadline came while it waited for nobody (or before it began).
    TimedOut(String),
    /// Not landed: it needs an MR of an item that did not land.
    Skipped(String),
}

impl State {
    /// Whether the run is over for the item.
    fn settled(&self) -> bool {
        !matches!(self, State::Queued | State::Waiting(_))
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
            // Its cause counts.
            State::Landed | State::Skipped(_) => continue,
        };
        if code == 0 || c < code {
            code = c;
        }
    }
    code
}

/// How the engine lands and reads items: [`LandDriver`], or a test's.
pub(crate) trait Driver {
    /// One run of `swl land` for `item`: how it ended, and the lines it
    /// wrote (stdout's, then stderr's).
    fn land(&mut self, item: &Item) -> (Result<Ended>, Vec<String>);
    /// The item's state as `swl status` reads it, as a text that changes
    /// when it does; `None` when it cannot be read.
    fn probe(&mut self, item: &Item) -> Option<String>;
}

/// The time, and waiting: the system's, or a test's.
pub(crate) trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&mut self, d: Duration);
}

/// The system clock.
pub(crate) struct SystemClock;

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
        Self {
            items: items
                .into_iter()
                .map(|item| Followed {
                    item,
                    state: State::Queued,
                    began: None,
                    settled: None,
                    last_lines: Vec::new(),
                    fingerprint: None,
                    last_run: None,
                })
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

    /// Follows the items until each has settled or the deadline comes;
    /// the exit status ([`exit_code`]).
    pub(crate) fn run(&mut self) -> u8 {
        let deadline = self.began + self.opts.timeout;
        self.show(None);
        loop {
            let moved = self.tick();
            if self.items.iter().all(|f| f.state.settled()) {
                break;
            }
            let now = self.clock.now();
            if now >= deadline {
                self.time_out();
                break;
            }
            if !moved {
                self.wait((deadline - now).min(self.opts.interval));
            }
        }
        let now = self.clock.now();
        self.display.finish(&self.rows(now, None), now - self.began);
        exit_code(self.states())
    }

    /// One look at each item that may go on: the first that has not
    /// settled, in their order. Whether one began or settled, so that the
    /// next look comes without a wait.
    fn tick(&mut self) -> bool {
        let Some(i) = self.items.iter().position(|f| !f.state.settled()) else {
            return false;
        };
        self.step(i)
    }

    /// Item `i`: landed when it is new, or when it waits and its status
    /// changed (or [`RERUN_PERIOD`] passed); whether it began or settled.
    fn step(&mut self, i: usize) -> bool {
        let now = self.clock.now();
        let fresh = self.items[i].state == State::Queued;
        if !fresh {
            let fingerprint = self.driver.probe(&self.items[i].item);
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
        self.show(Some(i));
        let (ended, lines) = self.driver.land(&self.items[i].item);
        let now = self.clock.now();
        let f = &mut self.items[i];
        let mut lines = lines;
        f.state = match ended {
            Ok(Ended::Done | Ended::Planned) => State::Landed,
            Ok(Ended::Waits(Waits::Nobody, msg)) => State::Waiting(msg),
            Ok(Ended::Waits(waits, msg)) => State::Stuck(waits, msg),
            Err(e) => {
                let e = format!("{e:#}");
                lines.push(style::line(
                    &format!("swl land: {}", f.item.name),
                    Tone::Error,
                    format!("error: {e}"),
                ));
                State::Failed(e)
            }
        };
        if f.state.settled() {
            f.settled = Some(now);
        }
        if !repeats(&lines, &f.last_lines) {
            self.display.log(&lines);
        }
        f.last_lines = lines;
        let settled = f.state.settled();
        if settled && f.state != State::Landed {
            self.skip_dependents(i);
        }
        self.show(None);
        fresh || settled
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
            self.items[j].state = State::Skipped(why);
            self.items[j].settled = Some(now);
            self.skip_dependents(j);
        }
    }

    /// Waits `d`, the table's times going on.
    fn wait(&mut self, d: Duration) {
        let until = self.clock.now() + d;
        loop {
            let now = self.clock.now();
            if now >= until {
                return;
            }
            self.clock.sleep((until - now).min(Duration::from_secs(1)));
            self.show(None);
        }
    }

    /// The deadline: each item that has not settled timed out.
    fn time_out(&mut self) {
        let now = self.clock.now();
        for f in &mut self.items {
            let msg = match &f.state {
                State::Waiting(msg) => msg.clone(),
                State::Queued => "not begun".to_string(),
                _ => continue,
            };
            f.state = State::TimedOut(msg);
            f.settled = Some(now);
        }
    }

    /// Redraws the table, item `running` (if any) as running now.
    fn show(&mut self, running: Option<usize>) {
        let now = self.clock.now();
        let left = (self.began + self.opts.timeout).saturating_duration_since(now);
        // In whole seconds, up: the first look says the timeout as given.
        let left = Duration::from_secs(left.as_secs() + u64::from(left.subsec_nanos() > 0));
        let rows = self.rows(now, running);
        self.display.table(&rows, left, self.opts.interval);
    }

    fn rows(&self, now: Instant, running: Option<usize>) -> Vec<TableRow> {
        self.items
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let elapsed = f.began.map(|b| f.settled.unwrap_or(now) - b);
                let (stage, tone, msg) = match &f.state {
                    _ if running == Some(i) => ("running", Tone::Plain, String::new()),
                    State::Queued => ("queued", Tone::Plain, String::new()),
                    State::Waiting(msg) => ("waits: nobody", Tone::Nobody, msg.clone()),
                    State::Landed => (display::LANDED, Tone::Good, String::new()),
                    State::Stuck(Waits::Owner, msg) => ("waits: owner", Tone::Owner, msg.clone()),
                    State::Stuck(_, msg) => ("waits: anyone", Tone::Warn, msg.clone()),
                    State::Failed(e) => ("error", Tone::Error, e.clone()),
                    State::TimedOut(msg) => ("timed out", Tone::Nobody, msg.clone()),
                    State::Skipped(why) => ("skipped", Tone::Warn, why.clone()),
                };
                TableRow {
                    name: f.item.name.clone(),
                    stage: stage.to_string(),
                    tone,
                    message: msg,
                    elapsed,
                }
            })
            .collect()
    }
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
/// follow run does the waiting.
pub(crate) fn inner_options(opts: &land::Options) -> land::Options {
    land::Options {
        dry_run: opts.dry_run,
        keep: opts.keep,
        direct: opts.direct,
        force: opts.force,
        timeout: Duration::ZERO,
        interval: opts.interval,
    }
}

/// The [`Driver`] of `swl land`: [`land::land`] for a workspace,
/// [`land::land_from`] for an MR; the status from [`status::collect`] or
/// [`status::collect_from`].
pub(crate) struct LandDriver<'a> {
    pub(crate) config: &'a Config,
    pub(crate) cwd: &'a Path,
    pub(crate) reader: &'a dyn PrReader,
    pub(crate) writer: &'a dyn ForgeWriter,
    pub(crate) swl: &'a Path,
    /// As [`inner_options`] makes them.
    pub(crate) opts: land::Options,
}

impl LandDriver<'_> {
    /// One run of `swl land` for `item`, its lines where they go.
    fn land_now(&self, item: &Item, opts: &land::Options) -> Result<Ended> {
        match &item.target {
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

impl Driver for LandDriver<'_> {
    fn land(&mut self, item: &Item) -> (Result<Ended>, Vec<String>) {
        let ((ended, told), mut lines) =
            style::captured_stdout(|| style::captured(|| self.land_now(item, &self.opts)));
        lines.extend(told);
        (ended, lines)
    }

    fn probe(&mut self, item: &Item) -> Option<String> {
        let fetcher = Fetcher::new(true);
        let (rows, _) = style::captured(|| match &item.target {
            Target::Workspace(root) => Workspace::scan(root)
                .and_then(|ws| status::collect(&ws, self.config, self.reader, &fetcher)),
            Target::Mr { from, .. } => {
                status::collect_from(self.config, from, self.reader, &fetcher)
            }
        });
        rows.ok().map(|rows| fingerprint(&rows))
    }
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

/// `swl land --follow`: follows `items` with `driver`, on stdout; the exit
/// status.
pub(crate) fn run(items: Vec<Item>, driver: &mut dyn Driver, opts: Options) -> ExitCode {
    let mut display = Display::stdout("swl land");
    let mut clock = SystemClock;
    let code = Follow::new(items, driver, &mut clock, &mut display, opts).run();
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, VecDeque};

    use anyhow::anyhow;

    use super::*;

    /// A clock that moves only when slept on.
    struct FakeClock {
        now: Instant,
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.now
        }

        fn sleep(&mut self, d: Duration) {
            self.now += d;
        }
    }

    /// What each run of an item ends with, in turn (the last one again
    /// once they are used up), and the status it reads: the same until the
    /// probe that `changes_after` names, then another at each probe.
    #[derive(Default)]
    struct Script {
        runs: BTreeMap<String, VecDeque<Result<Ended, String>>>,
        /// Item names in the order of their runs.
        ran: Vec<String>,
        /// Each item's probes so far.
        probes: BTreeMap<String, usize>,
        changes: BTreeMap<String, usize>,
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
    }

    impl Driver for Script {
        fn land(&mut self, item: &Item) -> (Result<Ended>, Vec<String>) {
            self.ran.push(item.name.clone());
            let runs = self.runs.get_mut(&item.name).expect("scripted");
            let next = match runs.len() {
                1 => runs[0].clone(),
                _ => runs.pop_front().expect("one run at least"),
            };
            let lines = vec![format!("{}: {next:?}", item.name)];
            (next.map_err(|e| anyhow!(e)), lines)
        }

        fn probe(&mut self, item: &Item) -> Option<String> {
            let n = self.probes.entry(item.name.clone()).or_default();
            *n += 1;
            let changed = self.changes.get(&item.name).is_some_and(|c| *n >= *c);
            Some(format!("{} {}", item.name, if changed { *n } else { 0 }))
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
        let mut clock = FakeClock {
            now: Instant::now(),
        };
        let began = clock.now;
        let mut display = Display::captured();
        let opts = Options {
            timeout: Duration::from_secs(timeout),
            interval: Duration::from_secs(10),
        };
        let (code, states) = {
            let mut f = Follow::new(items, script, &mut clock, &mut display, opts);
            let code = f.run();
            (code, f.states().into_iter().cloned().collect())
        };
        (code, states, clock.now - began)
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
        let mut script = Script::default().with("a#1", vec![Err("offline".into())]);
        let (code, states, _) = follow(&mut script, &["a#1"], 3600);
        assert_eq!(code, 2);
        assert_eq!(states, [State::Failed("offline".into())]);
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
    fn items_land_one_after_another_in_their_order() {
        let mut script = Script::default()
            .with("a#1", vec![nobody("CI"), Ok(Ended::Done)])
            .changes_after("a#1", 1)
            .with("b#2", vec![Ok(Ended::Done)]);
        let (code, states, _) = follow(&mut script, &["a#1", "b#2"], 3600);
        assert_eq!((code, states), (0, vec![State::Landed, State::Landed]));
        assert_eq!(script.ran, ["a#1", "a#1", "b#2"]);
    }

    #[test]
    fn the_deadline_times_out_the_items_not_begun_too() {
        let mut script = Script::default()
            .with("a#1", vec![nobody("CI")])
            .with("b#2", vec![Ok(Ended::Done)]);
        let (code, states, _) = follow(&mut script, &["a#1", "b#2"], 60);
        assert_eq!(code, 5);
        assert_eq!(
            states,
            [
                State::TimedOut("CI".into()),
                State::TimedOut("not begun".into())
            ]
        );
    }
}
