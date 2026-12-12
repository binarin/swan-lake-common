//! `swl status --follow` and `swl ls --follow`: the follow run of `swl land
//! --follow` without the landing. Each `--interval` it reads what `swl
//! status` (or `swl ls`) reads, anew ([`Source::look`]), and shows it: on a
//! terminal the picture that `status` (or `ls`) prints, redrawn in place,
//! with a log of what changed under it; elsewhere a line per change
//! ([`changes`]). It acts on nothing, takes no lock and writes nothing.
//!
//! On a terminal it runs until Ctrl-C, or `--timeout`; with
//! `--until-settled` it ends once nothing can move on its own: no row
//! waits for nobody ([`settled`]). Without a terminal `--until-settled` is
//! implied, and `swl land --follow`'s deadline unless `--timeout`
//! ([`Options::of`]). A look that fails is tried again at the next
//! `--interval`; the run fails after [`ERRORS_TO_FAIL`] in a row, or when
//! the deadline comes while it fails, or at once when no look has read
//! anything yet. A followed workspace that is gone ends it at once
//! ([`Source::gone`]): landing removes it, as `swl land --follow` takes it.
//!
//! Its exit status, when it ends by itself, is `swl land --follow`'s
//! ([`exit_code`]) over every row: 0 when nothing waits, 3 when one waits
//! for the owner, else 4 for anyone, else 5 when the deadline came while
//! one waited for nobody; 2 when it failed; 0 when the workspace is gone.

use std::{
    path::PathBuf,
    process::ExitCode,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;

use super::{
    Clock, ERRORS_TO_FAIL, MIN_INTERVAL, State, SystemClock,
    display::{self, Display},
    exit_code, repeats, whole_seconds,
};
use crate::{
    config::Config,
    forge::ForgeReader,
    ls, remote_hosts,
    status::{self, Stage, Verdict, Waits},
    status_tree::one_line,
    style::{self, Tone},
    workspace::Workspace,
    ws_add::Fetcher,
};

/// One look at what is followed.
#[derive(Debug, Clone, Default)]
pub(crate) struct Picture {
    /// What `swl status` or `swl ls` prints of it, styled.
    pub(crate) lines: Vec<String>,
    /// The rows whose changes the log says, by name: `status`'s rows,
    /// `ls`'s workspaces.
    pub(crate) rows: Vec<(String, Verdict)>,
    /// The verdicts that tell whether it settled, and the exit status:
    /// `status`'s rows; every row of each workspace for `ls`.
    pub(crate) verdicts: Vec<Verdict>,
    /// What the look told meanwhile (warnings), which the log says when it
    /// differs from the last look's.
    pub(crate) told: Vec<String>,
}

/// What a follow run reads: [`StatusSource`], [`LsSource`], or a test's.
pub(crate) trait Source {
    /// One look, anew: fetched and asked again.
    fn look(&mut self) -> Result<Picture>;

    /// Why what it follows is gone for good, when it is: asked after a look
    /// that failed, which is then not tried again.
    fn gone(&self) -> Option<String> {
        None
    }
}

/// Where a verdict stands, for whether a follow run settled and its exit
/// status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// Nothing left to do (`next: -`).
    Done,
    /// Its next step waits for the owner or for anyone.
    Waits(Waits),
    /// It can move on its own: it waits for nobody (CI, a mirror, the
    /// forge), or it is unknown, which the next look may read.
    Moving,
}

fn standing(v: &Verdict) -> Standing {
    match (&v.stage, v.waits) {
        (Stage::Unknown(_), Waits::Nobody) => Standing::Moving,
        _ if v.next == "-" => Standing::Done,
        (_, Waits::Nobody) => Standing::Moving,
        (_, waits) => Standing::Waits(waits),
    }
}

/// Whether nothing of `verdicts` can move on its own.
fn settled(verdicts: &[Verdict]) -> bool {
    verdicts.iter().all(|v| standing(v) != Standing::Moving)
}

/// The exit status of a follow run that ended on `verdicts`, as `swl land
/// --follow`'s ([`exit_code`]): 3 when one waits for the owner, else 4 for
/// anyone, else 5 when one can still move (the deadline came), else 0.
fn verdicts_code(verdicts: &[Verdict]) -> u8 {
    let states: Vec<State> = verdicts
        .iter()
        .map(|v| match standing(v) {
            Standing::Done => State::Landed,
            Standing::Waits(waits) => State::Stuck(waits, String::new()),
            Standing::Moving => State::TimedOut(String::new()),
        })
        .collect();
    exit_code(&states)
}

/// The tone of a change's line: the colour that `status` gives the row.
fn tone(v: &Verdict) -> Tone {
    match (&v.stage, standing(v)) {
        (Stage::Unknown(_), _) => Tone::Error,
        (_, Standing::Done) => Tone::Good,
        (_, Standing::Waits(Waits::Owner)) => Tone::Owner,
        (_, Standing::Waits(_)) => Tone::Warn,
        (_, Standing::Moving) => Tone::Nobody,
    }
}

/// A row's state as a change says it: `<stage>, waits: <who>, next:
/// <step>`.
fn state_text(v: &Verdict) -> String {
    format!(
        "{}, waits: {}, next: {}",
        one_line(&v.stage),
        v.waits,
        one_line(&v.next)
    )
}

/// One change of a row: its name, the tone and the text of its line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    name: String,
    tone: Tone,
    text: String,
}

/// What changed from the rows `before` to the rows `now`: each row of
/// `now` that is new, or whose stage or who it waits for changed (not its
/// next step alone, which follows the rows it waits for: their own changes
/// say it), with its state; then each row of `before` gone.
fn changes(before: &[(String, Verdict)], now: &[(String, Verdict)]) -> Vec<Change> {
    let mut out = Vec::new();
    for (name, v) in now {
        let was = before.iter().find(|(n, _)| n == name).map(|(_, v)| v);
        if was.is_some_and(|w| w.stage == v.stage && w.waits == v.waits) {
            continue;
        }
        out.push(Change {
            name: name.clone(),
            tone: tone(v),
            text: state_text(v),
        });
    }
    for (name, _) in before {
        if !now.iter().any(|(n, _)| n == name) {
            out.push(Change {
                name: name.clone(),
                tone: Tone::Plain,
                text: "gone".to_string(),
            });
        }
    }
    out
}

/// `--until-settled`, `--timeout` and `--interval` of `swl status` and
/// `swl ls`, as given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Flags {
    pub(crate) until_settled: bool,
    /// Seconds.
    pub(crate) timeout: Option<u64>,
    /// Seconds.
    pub(crate) interval: u64,
}

/// How long a follow run goes on, and how often it looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Options {
    /// The deadline, from the start; none: until Ctrl-C, or settled.
    pub(crate) timeout: Option<Duration>,
    pub(crate) interval: Duration,
    /// It ends once nothing can move on its own ([`settled`]).
    pub(crate) until_settled: bool,
}

impl Options {
    /// The options of `flags` on a terminal (`live`) or not. On one, as
    /// given: no deadline without `--timeout`. Without one, until settled,
    /// and up to `default_timeout` without `--timeout`, so that a script or
    /// an agent never waits for ever. The interval is at least
    /// [`MIN_INTERVAL`].
    pub(crate) fn of(flags: Flags, live: bool, default_timeout: Duration) -> Self {
        let given = flags.timeout.map(Duration::from_secs);
        Self {
            timeout: match live {
                true => given,
                false => Some(given.unwrap_or(default_timeout)),
            },
            interval: Duration::from_secs(flags.interval).max(MIN_INTERVAL),
            until_settled: flags.until_settled || !live,
        }
    }
}

/// How a follow run ended by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
enum End {
    Settled,
    Deadline,
    /// Its looks failed [`ERRORS_TO_FAIL`] times in a row, or still at the
    /// deadline: how many, and the last one's error.
    Failed(u32, String),
    /// Its first look failed: the error.
    FirstFailed(String),
    /// What it follows is gone ([`Source::gone`]): why.
    Gone(String),
}

/// The engine of `swl status --follow` and `swl ls --follow`.
pub(crate) struct ReadOnlyFollow<'a> {
    /// What it follows, as its lines name it.
    what: String,
    source: &'a mut dyn Source,
    clock: &'a mut dyn Clock,
    display: &'a mut Display,
    opts: Options,
    began: Instant,
    /// The last look that did not fail.
    shown: Option<Picture>,
    /// Its looks that failed in a row, and the last one's error; `None`
    /// after one that did not.
    failing: Option<(u32, String)>,
}

impl<'a> ReadOnlyFollow<'a> {
    pub(crate) fn new(
        what: &str,
        source: &'a mut dyn Source,
        clock: &'a mut dyn Clock,
        display: &'a mut Display,
        opts: Options,
    ) -> Self {
        let began = clock.now();
        Self {
            what: what.to_string(),
            source,
            clock,
            display,
            opts,
            began,
            shown: None,
            failing: None,
        }
    }

    /// Looks every `--interval` until it ends ([`End`]); the exit status.
    pub(crate) fn run(&mut self) -> u8 {
        let deadline = self.opts.timeout.map(|t| self.began + t);
        let following = self.following();
        self.display.begin(&following);
        let end = loop {
            self.show("reading");
            let read = self.busy();
            if read.is_err()
                && let Some(why) = self.source.gone()
            {
                break End::Gone(why);
            }
            self.take(read);
            match &self.failing {
                Some((_, e)) if self.shown.is_none() => break End::FirstFailed(e.clone()),
                Some((n, e)) if *n >= ERRORS_TO_FAIL => break End::Failed(*n, e.clone()),
                _ => {}
            }
            if self.opts.until_settled
                && self.failing.is_none()
                && self.shown.as_ref().is_some_and(|p| settled(&p.verdicts))
            {
                break End::Settled;
            }
            let now = self.clock.now();
            let wait = match deadline {
                Some(d) if now >= d => {
                    break match &self.failing {
                        Some((n, e)) => End::Failed(*n, e.clone()),
                        None => End::Deadline,
                    };
                }
                Some(d) => (d - now).min(self.opts.interval),
                None => self.opts.interval,
            };
            self.wait(wait);
        };
        let took = display::duration_text(self.clock.now() - self.began);
        let (header, code) = match end {
            End::Failed(n, e) => (
                format!("after {took}, the look failed ({n} in a row): {e}"),
                2,
            ),
            End::FirstFailed(e) => (format!("the first look failed: {e}"), 2),
            End::Gone(why) => (format!("after {took}, {why}"), 0),
            End::Settled => (format!("after {took}, settled:"), self.code()),
            End::Deadline => (format!("after {took}, at the deadline:"), self.code()),
        };
        let body = self.shown.as_ref().map(|p| p.lines.clone());
        self.display.finish_with(&header, &body.unwrap_or_default());
        code
    }

    /// The exit status of the last look ([`verdicts_code`]).
    fn code(&self) -> u8 {
        self.shown
            .as_ref()
            .map_or(0, |p| verdicts_code(&p.verdicts))
    }

    /// What the plain display says first: what it follows, until when, how
    /// often.
    fn following(&self) -> String {
        let until = match (self.opts.until_settled, self.opts.timeout) {
            (true, Some(t)) => format!(" until settled, for up to {}", text(t)),
            (true, None) => " until settled".to_string(),
            (false, Some(t)) => format!(" for {}", text(t)),
            (false, None) => String::new(),
        };
        format!(
            "following {}{until}, looking every {}",
            self.what,
            text(self.opts.interval)
        )
    }

    /// A look's outcome, logged: the changes since the last look that did
    /// not fail (none for the first one on a terminal, which shows it whole;
    /// each of its rows elsewhere), and what it told when that is new; or
    /// its error, counted. A first look that fails is not tried again: it
    /// would most likely fail again (a repo not in the config).
    fn take(&mut self, read: Result<Picture>) {
        let picture = match read {
            Ok(p) => p,
            Err(e) => {
                let n = self.failing.as_ref().map_or(0, |(n, _)| *n) + 1;
                let e = format!("{e:#}");
                let then = match (self.shown.is_none(), n >= ERRORS_TO_FAIL) {
                    (true, _) => "the first look: it fails".to_string(),
                    (false, true) => format!("{n} in a row: it fails"),
                    (false, false) => format!(
                        "{n} of {ERRORS_TO_FAIL} in a row; tries again in {}",
                        text(self.opts.interval)
                    ),
                };
                let line = self
                    .display
                    .line(Tone::Error, &format!("error: {e} ({then})"));
                self.display.log(&[line]);
                self.failing = Some((n, e));
                return;
            }
        };
        self.failing = None;
        let before = self.shown.take();
        let last_told = before.as_ref().map(|p| p.told.as_slice()).unwrap_or(&[]);
        let mut lines = Vec::new();
        if !repeats(&picture.told, last_told) {
            lines.extend(picture.told.iter().cloned());
        }
        let after = display::duration_text(self.clock.now() - self.began);
        let found = match &before {
            Some(b) => changes(&b.rows, &picture.rows),
            None if self.display.live() => Vec::new(),
            None => changes(&[], &picture.rows),
        };
        for c in found {
            let text = match before.is_some() {
                true => format!("{} (after {after})", c.text),
                false => c.text,
            };
            lines.push(self.display.note_line(&c.name, c.tone, &text));
        }
        self.display.log(&lines);
        self.shown = Some(picture);
    }

    /// The live header: what it follows, how often, and the deadline.
    fn header(what: &str, opts: &Options, left: Option<Duration>) -> String {
        let until = match left {
            Some(left) => format!("deadline in {}", text(whole_seconds(left))),
            None => "no deadline (Ctrl-C stops)".to_string(),
        };
        let settled = match opts.until_settled {
            true => ", until settled",
            false => "",
        };
        format!(
            "{what}, looking every {}; {until}{settled}",
            text(opts.interval)
        )
    }

    /// Time left before the deadline at `now`, when there is one.
    fn left(began: Instant, opts: &Options, now: Instant) -> Option<Duration> {
        opts.timeout
            .map(|t| (began + t).saturating_duration_since(now))
    }

    /// Redraws the last look, saying what the run is `doing`.
    fn show(&mut self, doing: &str) {
        let left = Self::left(self.began, &self.opts, self.clock.now());
        let header = self
            .display
            .line(Tone::Plain, &Self::header(&self.what, &self.opts, left));
        let body = self.shown.as_ref().map_or(&[][..], |p| &p.lines[..]);
        self.display.screen(&header, body, doing);
    }

    /// One look. On a terminal the last one is redrawn meanwhile each
    /// [`display::TICK`], from another thread, saying the command that runs
    /// now ([`crate::logging::doing`]), as `swl land --follow` does.
    fn busy(&mut self) -> Result<Picture> {
        if !self.display.live() {
            return self.source.look();
        }
        let body = self.shown.as_ref().map_or(&[][..], |p| &p.lines[..]);
        let (display, source) = (&mut *self.display, &mut *self.source);
        let (what, opts, began) = (self.what.as_str(), self.opts, self.began);
        thread::scope(|scope| {
            let (done, wait_done) = mpsc::channel::<()>();
            scope.spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    wait_done.recv_timeout(display::TICK)
                {
                    let left = Self::left(began, &opts, Instant::now());
                    let header = display.line(Tone::Plain, &Self::header(what, &opts, left));
                    let doing = match crate::logging::doing() {
                        Some(command) => format!("reading: {command}"),
                        None => "reading".to_string(),
                    };
                    display.screen(&header, body, &doing);
                }
            });
            let answer = source.look();
            drop(done);
            answer
        })
    }

    /// Waits `d`: on a terminal redrawn each [`display::TICK`], saying when
    /// the next look comes.
    fn wait(&mut self, d: Duration) {
        let until = self.clock.now() + d;
        let step = match self.display.live() {
            true => display::TICK,
            false => d,
        };
        loop {
            let now = self.clock.now();
            if now >= until {
                return;
            }
            self.clock.sleep((until - now).min(step));
            let next = until.saturating_duration_since(self.clock.now());
            self.show(&format!("next look in {}", text(whole_seconds(next))));
        }
    }
}

/// `d` as the lines say it ([`display::duration_text`]).
fn text(d: Duration) -> String {
    display::duration_text(d)
}

/// `f`'s answer, and what it told meanwhile, kept rather than written: at
/// once from any thread, on stdout, on stderr; so that it does not reach the
/// screen that the live display redraws, and the log says it.
fn quietly<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    let (((answer, told), progress), mut lines) =
        style::captured_at_once(|| style::captured_stdout(|| style::captured(f)));
    lines.extend(progress);
    lines.extend(told);
    (answer, lines)
}

/// Before each look but the first: the hosts that could not be reached
/// are asked again ([`remote_hosts::forget`]), as a new run asks them.
fn ask_hosts_again(looked: &mut bool) {
    if *looked {
        remote_hosts::forget();
    }
    *looked = true;
}

/// What `swl status --follow` follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StatusTarget {
    /// The workspace at this directory.
    Workspace(PathBuf),
    /// A published consumer MR, `<consumer>#<N>`.
    Mr(String),
}

/// The [`Source`] of `swl status --follow`: [`status::look`] or
/// [`status::look_from`], fetched (unless `--no-fetch`) and asked anew
/// each look.
pub(crate) struct StatusSource<'a> {
    config: &'a Config,
    target: StatusTarget,
    no_fetch: bool,
    looked: bool,
}

impl<'a> StatusSource<'a> {
    pub(crate) fn new(config: &'a Config, target: StatusTarget, no_fetch: bool) -> Self {
        Self {
            config,
            target,
            no_fetch,
            looked: false,
        }
    }

    /// What it follows, as the lines name it: the workspace, or the MR.
    pub(crate) fn what(&self) -> String {
        match &self.target {
            StatusTarget::Workspace(root) => crate::workspace_link::name_of(root),
            StatusTarget::Mr(from) => from.clone(),
        }
    }
}

impl Source for StatusSource<'_> {
    fn look(&mut self) -> Result<Picture> {
        ask_hosts_again(&mut self.looked);
        let (read, told) = quietly(|| {
            let fetcher = Fetcher::memoised(!self.no_fetch);
            let reader = ForgeReader::from_env().memoised();
            match &self.target {
                StatusTarget::Workspace(root) => Workspace::scan(root)
                    .and_then(|ws| status::look(&ws, self.config, &reader, &fetcher)),
                StatusTarget::Mr(from) => status::look_from(self.config, from, &reader, &fetcher),
            }
        });
        let (rows, lines) = read?;
        let rows: Vec<(String, Verdict)> = rows.into_iter().map(|r| (r.name, r.verdict)).collect();
        Ok(Picture {
            lines,
            verdicts: rows.iter().map(|(_, v)| v.clone()).collect(),
            rows,
            told,
        })
    }

    /// A followed workspace whose directory is no more: landed, or removed.
    fn gone(&self) -> Option<String> {
        match &self.target {
            StatusTarget::Workspace(root) if !root.exists() => {
                Some("the workspace is gone (landed or removed)".to_string())
            }
            _ => None,
        }
    }
}

/// The [`Source`] of `swl ls --follow`: [`ls::look`], fetched (unless
/// `--no-fetch`) and asked anew each look; a row per workspace, whose
/// every row counts. Its MR titles wrap as `swl ls`'s ([`ls::wrap_width`]
/// of `--width`), the terminal's width read again each look.
pub(crate) struct LsSource<'a> {
    config: &'a Config,
    no_fetch: bool,
    /// `--width`.
    width: Option<usize>,
    looked: bool,
}

impl<'a> LsSource<'a> {
    pub(crate) fn new(config: &'a Config, no_fetch: bool, width: Option<usize>) -> Self {
        Self {
            config,
            no_fetch,
            width,
            looked: false,
        }
    }

    /// `v` as it counts for settling and the exit status. Under
    /// `--no-fetch`, a row unknown only because the forge is not read
    /// ([`ls::unread_offline`]) would never move: it waits for anyone (to
    /// rerun without `--no-fetch`), as the MR that `swl status --no-fetch`
    /// does not look up.
    fn counted(&self, v: Verdict) -> Verdict {
        match self.no_fetch && ls::unread_offline(&v) {
            true => Verdict {
                waits: Waits::Anyone,
                ..v
            },
            false => v,
        }
    }
}

impl Source for LsSource<'_> {
    fn look(&mut self) -> Result<Picture> {
        ask_hosts_again(&mut self.looked);
        let wrap_width = ls::wrap_width(self.width);
        let (read, mut told) = quietly(|| ls::look(self.config, self.no_fetch, wrap_width));
        let read = read?;
        let mut picture = Picture::default();
        for p in read.printed {
            match p {
                ls::Printed::Out(line) => picture.lines.push(line),
                ls::Printed::Told(lines) => told.extend(lines),
            }
        }
        for (name, verdict, verdicts) in read.workspaces {
            picture.rows.push((name, verdict));
            picture
                .verdicts
                .extend(verdicts.into_iter().map(|v| self.counted(v)));
        }
        picture.told = told;
        Ok(picture)
    }
}

/// `cmd --follow` (`swl status`, `swl ls`): follows `what`, read from
/// `source`, on stdout, with `flags` ([`Options::of`]: the deadline of
/// `swl land --follow` without a terminal); the exit status.
pub(crate) fn run(
    cmd: &'static str,
    what: &str,
    source: &mut dyn Source,
    flags: Flags,
) -> ExitCode {
    let mut display = Display::stdout(cmd);
    let opts = Options::of(
        flags,
        display.live(),
        Duration::from_secs(crate::FOLLOW_TIMEOUT),
    );
    let mut clock = SystemClock;
    let code = ReadOnlyFollow::new(what, source, &mut clock, &mut display, opts).run();
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, VecDeque};

    use anyhow::anyhow;

    use super::*;
    use crate::{follow::FakeClock, forge::CiState, git::git, run_lock, tempdir::TempDir};

    fn verdict(stage: Stage, next: &str, waits: Waits) -> Verdict {
        Verdict {
            stage,
            next: next.into(),
            waits,
            landable: false,
            base_lock_moved: false,
        }
    }

    fn pending() -> Verdict {
        verdict(Stage::Ci(CiState::Pending), "wait for CI", Waits::Nobody)
    }

    fn green() -> Verdict {
        verdict(Stage::Ci(CiState::Green), "swl land", Waits::Owner)
    }

    fn failing() -> Verdict {
        verdict(
            Stage::Ci(CiState::Failing("build".into())),
            "fix it, then swl publish swan-lake",
            Waits::Anyone,
        )
    }

    fn landed() -> Verdict {
        verdict(Stage::Landed, "-", Waits::Nobody)
    }

    fn unknown() -> Verdict {
        verdict(
            Stage::Unknown("forge unreachable".into()),
            "rerun swl status",
            Waits::Nobody,
        )
    }

    fn picture(rows: &[(&str, Verdict)]) -> Picture {
        Picture {
            lines: rows
                .iter()
                .map(|(n, v)| format!("{n}  {}", v.stage))
                .collect(),
            rows: rows
                .iter()
                .map(|(n, v)| (n.to_string(), v.clone()))
                .collect(),
            verdicts: rows.iter().map(|(_, v)| v.clone()).collect(),
            told: Vec::new(),
        }
    }

    /// Each look's answer in turn, the last one again once they are used
    /// up.
    struct Script {
        looks: VecDeque<Result<Picture, String>>,
        count: usize,
        /// What it follows is gone from this look on.
        gone_from: Option<usize>,
    }

    impl Script {
        fn new(looks: Vec<Result<Picture, String>>) -> Self {
            Self {
                looks: looks.into(),
                count: 0,
                gone_from: None,
            }
        }
    }

    impl Source for Script {
        fn look(&mut self) -> Result<Picture> {
            self.count += 1;
            let next = match self.looks.len() {
                1 => self.looks[0].clone(),
                _ => self.looks.pop_front().expect("one look at least"),
            };
            next.map_err(|e| anyhow!(e))
        }

        fn gone(&self) -> Option<String> {
            self.gone_from
                .is_some_and(|n| self.count >= n)
                .then(|| "the workspace is gone (landed or removed)".to_string())
        }
    }

    fn opts(timeout: Option<u64>, until_settled: bool) -> Options {
        Options {
            timeout: timeout.map(Duration::from_secs),
            interval: Duration::from_secs(10),
            until_settled,
        }
    }

    /// A follow run of `source` on a plain display: its exit status, how
    /// long it took, and its lines.
    fn follow(source: &mut dyn Source, opts: Options) -> (u8, Duration, Vec<String>) {
        let mut clock = FakeClock {
            now: Instant::now(),
        };
        let began = clock.now;
        let mut display = Display::captured_for("swl status");
        let code = ReadOnlyFollow::new("SL-1-x", source, &mut clock, &mut display, opts).run();
        (code, clock.now - began, display.lines())
    }

    #[test]
    fn a_row_that_waits_for_nobody_or_is_unknown_can_move_on_its_own() {
        assert_eq!(standing(&pending()), Standing::Moving);
        assert_eq!(standing(&unknown()), Standing::Moving);
        assert_eq!(standing(&green()), Standing::Waits(Waits::Owner));
        assert_eq!(standing(&failing()), Standing::Waits(Waits::Anyone));
        // Nothing left: done, whoever it names.
        assert_eq!(standing(&landed()), Standing::Done);
        let no_mr = verdict(Stage::NoMrNeeded("in master".into()), "-", Waits::Nobody);
        assert_eq!(standing(&no_mr), Standing::Done);
        // A rejected login is for the user.
        let login = verdict(
            Stage::Unknown("login".into()),
            "fj auth login",
            Waits::Anyone,
        );
        assert_eq!(standing(&login), Standing::Waits(Waits::Anyone));
        assert!(settled(&[green(), failing(), landed()]));
        assert!(!settled(&[green(), pending()]));
        assert!(!settled(&[landed(), unknown()]));
        assert!(settled(&[]));
    }

    #[test]
    fn the_exit_status_is_the_most_actionable_wait() {
        assert_eq!(verdicts_code(&[landed(), landed()]), 0);
        assert_eq!(verdicts_code(&[]), 0);
        assert_eq!(verdicts_code(&[landed(), failing()]), 4);
        // The owner wins over anyone, and over what still moves.
        assert_eq!(verdicts_code(&[failing(), green(), pending()]), 3);
        assert_eq!(verdicts_code(&[failing(), pending()]), 4);
        assert_eq!(verdicts_code(&[landed(), pending()]), 5);
        assert_eq!(verdicts_code(&[unknown()]), 5);
    }

    #[test]
    fn without_a_terminal_it_runs_until_settled_up_to_the_default_deadline() {
        let hour = Duration::from_secs(3600);
        let flags = |until_settled, timeout| Flags {
            until_settled,
            timeout,
            interval: 10,
        };
        assert_eq!(
            Options::of(flags(false, None), false, hour),
            Options {
                timeout: Some(hour),
                interval: Duration::from_secs(10),
                until_settled: true
            }
        );
        // --timeout overrides the default deadline.
        assert_eq!(
            Options::of(flags(false, Some(60)), false, hour).timeout,
            Some(Duration::from_secs(60))
        );
        // On a terminal: until Ctrl-C, unless told otherwise.
        assert_eq!(
            Options::of(flags(false, None), true, hour),
            Options {
                timeout: None,
                interval: Duration::from_secs(10),
                until_settled: false
            }
        );
        let given = Options::of(flags(true, Some(60)), true, hour);
        assert_eq!(
            (given.timeout, given.until_settled),
            (Some(Duration::from_secs(60)), true)
        );
        // Never spins.
        let mut fast = flags(false, None);
        fast.interval = 0;
        assert_eq!(Options::of(fast, true, hour).interval, MIN_INTERVAL);
    }

    #[test]
    fn a_change_is_a_new_or_gone_row_or_a_new_stage_or_wait() {
        let rows = |r: &[(&str, Verdict)]| -> Vec<(String, Verdict)> {
            r.iter().map(|(n, v)| (n.to_string(), v.clone())).collect()
        };
        let before = rows(&[("a", pending()), ("b", green())]);
        assert_eq!(changes(&before, &before), []);
        // The next step alone is no change.
        let mut moved_next = green();
        moved_next.next = "wait for x#1 (merge x#1)".into();
        assert_eq!(
            changes(&before, &rows(&[("a", pending()), ("b", moved_next)])),
            []
        );
        // Nor is the order of the rows.
        assert_eq!(
            changes(&before, &rows(&[("b", green()), ("a", pending())])),
            []
        );
        let mut owner = pending();
        owner.waits = Waits::Owner;
        let found = changes(
            &before,
            &rows(&[("a", green()), ("c", failing()), ("d", owner)]),
        );
        assert_eq!(
            found,
            [
                Change {
                    name: "a".into(),
                    tone: Tone::Owner,
                    text: "CI green, waits: owner, next: swl land".into()
                },
                Change {
                    name: "c".into(),
                    tone: Tone::Warn,
                    text: "CI failing (build), waits: anyone, next: fix it, then swl publish \
                           swan-lake"
                        .into()
                },
                Change {
                    name: "d".into(),
                    tone: Tone::Owner,
                    text: "CI pending, waits: owner, next: wait for CI".into()
                },
                Change {
                    name: "b".into(),
                    tone: Tone::Plain,
                    text: "gone".into()
                },
            ]
        );
    }

    #[test]
    fn the_log_says_the_first_look_then_only_what_changed() {
        let mut moved_next = pending();
        moved_next.next = "wait for CI, or request merge".into();
        let mut source = Script::new(vec![
            Ok(picture(&[("swan-lake", pending()), ("lib", pending())])),
            Ok(picture(&[("swan-lake", pending()), ("lib", pending())])),
            Ok(picture(&[("swan-lake", moved_next), ("lib", pending())])),
            Ok(picture(&[("swan-lake", pending()), ("lib", green())])),
            Ok(picture(&[("swan-lake", green()), ("lib", green())])),
        ]);
        let (code, took, lines) = follow(&mut source, opts(Some(3600), true));
        assert_eq!(code, 3);
        assert_eq!(source.count, 5);
        assert_eq!(took, Duration::from_secs(40));
        assert_eq!(
            lines,
            [
                "swl status: following SL-1-x until settled, for up to 1h00m, looking every 10s",
                "swl status: swan-lake: CI pending, waits: nobody, next: wait for CI",
                "swl status: lib: CI pending, waits: nobody, next: wait for CI",
                "swl status: lib: CI green, waits: owner, next: swl land (after 30s)",
                "swl status: swan-lake: CI green, waits: owner, next: swl land (after 40s)",
                "",
                "swl status: after 40s, settled:",
                "swan-lake  CI green",
                "lib  CI green",
            ]
        );
    }

    #[test]
    fn what_a_look_tells_is_logged_when_it_is_new() {
        let told = |lines: &[&str]| {
            let mut p = picture(&[("a", pending())]);
            p.told = lines.iter().map(|l| l.to_string()).collect();
            p
        };
        let mut done = told(&["swl: warning: x"]);
        done.rows[0].1 = landed();
        done.verdicts[0] = landed();
        let mut source = Script::new(vec![
            Ok(told(&["swl: warning: x"])),
            Ok(told(&["swl: warning: x"])),
            Ok(told(&["swl: warning: y"])),
            Ok(done),
        ]);
        let (code, _, lines) = follow(&mut source, opts(Some(3600), true));
        assert_eq!(code, 0);
        let said: Vec<&String> = lines.iter().filter(|l| l.contains("warning")).collect();
        assert_eq!(
            said,
            ["swl: warning: x", "swl: warning: y", "swl: warning: x"]
        );
    }

    #[test]
    fn the_deadline_ends_a_wait_for_nobody_with_5() {
        let mut source = Script::new(vec![Ok(picture(&[
            ("swan-lake", pending()),
            ("lib", landed()),
        ]))]);
        let (code, took, lines) = follow(&mut source, opts(Some(25), true));
        assert_eq!(code, 5);
        assert_eq!(took, Duration::from_secs(25));
        // At the start, every 10s, and at the deadline.
        assert_eq!(source.count, 4);
        assert!(
            lines.contains(&"swl status: after 25s, at the deadline:".to_string()),
            "{lines:?}"
        );
        // Nothing changed: the first look's lines alone.
        assert_eq!(
            lines.iter().filter(|l| l.contains("wait for CI")).count(),
            1
        );
    }

    #[test]
    fn without_until_settled_a_settled_look_goes_on_to_the_deadline() {
        let mut source = Script::new(vec![Ok(picture(&[("swan-lake", green())]))]);
        let (code, took, _) = follow(&mut source, opts(Some(30), false));
        assert_eq!((code, took), (3, Duration::from_secs(30)));
        assert_eq!(source.count, 4);
    }

    #[test]
    fn a_look_that_fails_is_tried_again_and_fails_the_third_time_in_a_row() {
        let mut source = Script::new(vec![
            Ok(picture(&[("swan-lake", pending())])),
            Err("offline".into()),
            Ok(picture(&[("swan-lake", pending())])),
            Err("offline".into()),
            Err("offline".into()),
            Err("offline".into()),
        ]);
        let (code, took, lines) = follow(&mut source, opts(Some(3600), true));
        assert_eq!(code, 2);
        assert_eq!(took, Duration::from_secs(50));
        let errors: Vec<&String> = lines.iter().filter(|l| l.contains("offline")).collect();
        // A look that does not fail starts the count over.
        assert_eq!(
            errors,
            [
                "swl status: error: offline (1 of 3 in a row; tries again in 10s)",
                "swl status: error: offline (1 of 3 in a row; tries again in 10s)",
                "swl status: error: offline (2 of 3 in a row; tries again in 10s)",
                "swl status: error: offline (3 in a row: it fails)",
                "swl status: after 50s, the look failed (3 in a row): offline",
            ]
        );
        // A look that fails does not settle: the last good one waited.
        let mut source = Script::new(vec![
            Ok(picture(&[("swan-lake", pending())])),
            Err("offline".into()),
        ]);
        let (code, took, _) = follow(&mut source, opts(Some(15), true));
        assert_eq!((code, took), (2, Duration::from_secs(15)));
    }

    #[test]
    fn a_first_look_that_fails_fails_the_run_at_once() {
        let mut source = Script::new(vec![Err("no repo nosuchrepo in the swl config".into())]);
        let (code, took, lines) = follow(&mut source, opts(Some(3600), true));
        assert_eq!((code, took, source.count), (2, Duration::ZERO, 1));
        assert_eq!(
            lines[1..],
            [
                "swl status: error: no repo nosuchrepo in the swl config (the first look: it \
                 fails)",
                "",
                "swl status: the first look failed: no repo nosuchrepo in the swl config",
            ]
        );
    }

    #[test]
    fn a_followed_workspace_that_is_gone_ends_the_run_at_once_with_0() {
        let mut source = Script::new(vec![
            Ok(picture(&[("swan-lake", pending())])),
            Err("workspace SL-1-x: No such file or directory".into()),
        ]);
        source.gone_from = Some(2);
        let (code, took, lines) = follow(&mut source, opts(Some(3600), true));
        assert_eq!((code, took, source.count), (0, Duration::from_secs(10), 2));
        // Not an error, nor tried again.
        assert!(!lines.iter().any(|l| l.contains("error")), "{lines:#?}");
        assert_eq!(
            lines[lines.len() - 3..],
            [
                "",
                "swl status: after 10s, the workspace is gone (landed or removed)",
                "swan-lake  CI pending",
            ]
        );
    }

    #[test]
    fn a_status_source_of_a_workspace_is_gone_once_its_directory_is() {
        let tmp = TempDir::new("swl-read-only-gone").unwrap();
        let config = Config::parse("").unwrap();
        let root = tmp.path().join("SL-1-x");
        std::fs::create_dir(&root).unwrap();
        let source = StatusSource::new(&config, StatusTarget::Workspace(root.clone()), true);
        assert_eq!(source.gone(), None);
        std::fs::remove_dir(&root).unwrap();
        assert_eq!(
            source.gone().as_deref(),
            Some("the workspace is gone (landed or removed)")
        );
        // An MR is never gone: its look says what became of it.
        let source = StatusSource::new(&config, StatusTarget::Mr("swan-lake#1".into()), true);
        assert_eq!(source.gone(), None);
    }

    #[test]
    fn under_no_fetch_a_row_unknown_as_the_forge_is_not_read_waits_for_anyone() {
        let config = Config::parse("").unwrap();
        let unread = verdict(
            Stage::Unknown("--no-fetch: the forge is not read".into()),
            "rerun swl status",
            Waits::Nobody,
        );
        assert!(ls::unread_offline(&unread));
        let offline = LsSource::new(&config, true, None);
        assert_eq!(
            standing(&offline.counted(unread.clone())),
            Standing::Waits(Waits::Anyone)
        );
        // Another unknown row still moves: the next look may read it.
        assert_eq!(standing(&offline.counted(unknown())), Standing::Moving);
        // With the forge read, the next look reads it.
        let online = LsSource::new(&config, false, None);
        assert_eq!(standing(&online.counted(unread)), Standing::Moving);
    }

    #[test]
    fn on_a_terminal_the_picture_is_redrawn_and_the_log_says_the_changes_alone() {
        let mut source = Script::new(vec![
            Ok(picture(&[("swan-lake", pending())])),
            Ok(picture(&[("swan-lake", pending())])),
            Ok(picture(&[("swan-lake", green())])),
        ]);
        let mut clock = FakeClock {
            now: Instant::now(),
        };
        let mut display = Display::captured_live_for("swl status");
        let code = ReadOnlyFollow::new(
            "SL-1-x",
            &mut source,
            &mut clock,
            &mut display,
            opts(Some(60), true),
        )
        .run();
        assert_eq!(code, 3);
        let lines = display.lines();
        let header = "swl status: SL-1-x, looking every 10s; deadline in 1m00s, until settled";
        assert_eq!(lines[0], header, "{lines:#?}");
        assert!(lines[1].ends_with(" reading"), "{lines:#?}");
        // Then the look, under the header and what it does.
        let status = |text: &str| {
            lines
                .iter()
                .any(|l| l.chars().nth(1) == Some(' ') && l.ends_with(text))
        };
        assert!(status(" next look in 10s") && status(" next look in 1s"));
        assert!(lines.contains(&"swan-lake  CI pending".to_string()));
        // The first look is the picture, not the log; at the end, the log,
        // then the last picture.
        assert!(!lines.iter().any(|l| l.contains("waits: nobody")));
        assert_eq!(
            lines[lines.len() - 4..],
            [
                "swl status: swan-lake: CI green, waits: owner, next: swl land (after 20s)",
                "",
                "swl status: after 20s, settled:",
                "swan-lake  CI green",
            ]
        );
        // Without a deadline, the header says how it stops.
        let mut source = Script::new(vec![Ok(picture(&[("swan-lake", green())]))]);
        let mut display = Display::captured_live_for("swl status");
        let mut opts = opts(None, true);
        opts.until_settled = false;
        let mut follow = ReadOnlyFollow::new("SL-1-x", &mut source, &mut clock, &mut display, opts);
        follow.show("reading");
        assert_eq!(
            display.lines()[0],
            "swl status: SL-1-x, looking every 10s; no deadline (Ctrl-C stops)"
        );
    }

    #[test]
    fn a_follow_run_reads_beside_a_land_that_holds_every_repo() {
        let tmp = TempDir::new("swl-read-only").unwrap();
        let workspaces = tmp.path().join("workspaces");
        std::fs::create_dir_all(&workspaces).unwrap();
        let mut text = format!("workspaces = \"{}\"\n", workspaces.display());
        for r in ["swan-lake", "swan-lake-common"] {
            let source = tmp.path().join(format!("{r}.git"));
            git(
                tmp.path(),
                &["init", "-q", "--bare", &source.display().to_string()],
            )
            .unwrap();
            text.push_str(&format!("[repos.{r}]\nsource = \"{}\"\n", source.display()));
        }
        let config = Config::parse(&text).unwrap();
        let all: BTreeSet<String> = config.repos().map(|(r, _)| r.to_string()).collect();
        let land = run_lock::acquire(&config, &all, "swl land a#1").unwrap();
        let mut source = LsSource::new(&config, true, None);
        let (code, _, lines) = follow(&mut source, opts(Some(60), true));
        assert_eq!(code, 0, "{lines:#?}");
        assert!(
            lines.contains(&format!("no workspaces in {}", workspaces.display())),
            "{lines:#?}"
        );
        // The land's lock is still its own: the follow run took none.
        assert!(run_lock::acquire(&config, &all, "swl bump").is_err());
        drop(land);
    }
}
