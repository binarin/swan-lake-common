//! The lander process, `swl lander-daemon`, which `swl land` starts. It
//! needs fj's login, takes the daemon lock (waiting for a lander that
//! restarts to end its run; a lander of the same swl that runs already
//! leaves it be), listens on the socket, and runs the engine on its main
//! thread: take up the queue, look, write back, then wait for the next
//! `--interval` or a client's hello. It logs each entry's lines, updates the views after a
//! look that landed something ([`update_views`]), notifies when an entry is
//! parked and when the queue drains, lets go of the repos' locks then, and
//! exits after [`IDLE`] without work, when a client runs another swl, or
//! when its directory is gone. A queue that a newer swl wrote
//! ([`queue::NewerQueue`]) it leaves be, without work, until that swl's
//! hello restarts it. One that gives up before it listens records why
//! ([`StartFailed`]).

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result};

use crate::{
    ancestry,
    config::Config,
    follow::{self, Follow, LandDriver, Options, SystemClock, display::Display},
    forge, land, run_lock, style, views,
};

use super::{
    Hello, Reply,
    engine::{Engine, Event, LanderDriver},
    log::{self, Log},
    notify::notify,
    paths::Paths,
    queue,
    start_failed::StartFailed,
    train::Trains,
};

/// How long the lander stays without work.
pub(crate) const IDLE: Duration = Duration::from_secs(600);

/// How often the lander looks at a waiting entry.
pub(crate) const INTERVAL: Duration = Duration::from_secs(10);

/// Seconds that replace [`IDLE`], for tests.
pub(crate) const IDLE_ENV: &str = "SWL_LANDER_IDLE";

/// Seconds that replace [`INTERVAL`], for tests.
pub(crate) const INTERVAL_ENV: &str = "SWL_LANDER_INTERVAL";

/// How long a client's hello may take.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// `env`'s seconds, else `default`.
fn seconds(env: &str, default: Duration) -> Duration {
    std::env::var(env)
        .ok()
        .and_then(|s| s.parse().ok())
        .map_or(default, Duration::from_secs)
}

/// `swl lander-daemon`: the lander of `config`'s umbrella, logging to
/// `log_file` (a new log without).
pub(crate) fn run(config: &Config, log_file: Option<&Path>) -> Result<ExitCode> {
    let paths = Paths::of(config)?;
    paths.make_dir()?;
    let log_path = match log_file {
        Some(p) => p.to_path_buf(),
        None => log::new_file(&paths.logs(), log::now_secs()),
    };
    let log = Log::open(&log_path)?;
    let mine = super::version();
    // Without fj's login the lander could push and merge nothing: it gives
    // up before it waits for the lock, so that its starter hears why.
    let writer = match forge::FjWriter::from_env() {
        Ok(w) => w,
        Err(e) => {
            record_start_failed(&paths, &log, &mine, &e);
            log.line(None, &format!("error: {e:#}; exits"));
            return Ok(ExitCode::from(2));
        }
    };
    let mut lock = paths.open_daemon_lock()?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            if super::client::hello(&paths, &mine).is_ok_and(|r| r == Reply::Woken) {
                log.line(None, "another lander of this swl runs: this one exits");
                return Ok(ExitCode::SUCCESS);
            }
            log.line(None, "waiting for the lander that runs to end");
            lock.lock().context("locking the lander's daemon lock")?;
        }
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(e).context("locking the lander's daemon lock");
        }
    }
    lock.set_len(0)
        .and_then(|()| writeln!(lock, "pid {}", std::process::id()))
        .context("writing the lander's daemon lock")?;
    for gone in log::prune(&paths.logs(), SystemTime::now(), log::KEPT_FOR) {
        log.line(None, &format!("removed the old log {}", gone.display()));
    }
    log.line(
        None,
        &format!(
            "started: {mine}, pid {}, umbrella {}",
            std::process::id(),
            paths.umbrella.display()
        ),
    );
    StartFailed::clear(&paths);
    let ended = match listen(&paths, &mine, &log) {
        Ok((wake, restart)) => {
            let why = serve(config, &paths, &log, &writer, &wake, &restart);
            if let Ok(socket) = paths.socket() {
                let _ = std::fs::remove_file(socket);
            }
            why
        }
        Err(e) => {
            record_start_failed(&paths, &log, &mine, &e);
            Err(e)
        }
    };
    let code = match &ended {
        Ok(why) => {
            log.line(None, &format!("exits: {why}"));
            ExitCode::SUCCESS
        }
        Err(e) => {
            log.line(None, &format!("error: {e:#}; exits"));
            ExitCode::from(2)
        }
    };
    let _ = queue::update(&paths, |q| q.running = None);
    let _ = lock.unlock();
    Ok(code)
}

/// Records why this lander, of the swl `mine`, did not start: `e`.
fn record_start_failed(paths: &Paths, log: &Log, mine: &str, e: &anyhow::Error) {
    let failed = StartFailed {
        version: mine.to_string(),
        pid: std::process::id(),
        at: log::now_secs(),
        error: format!("{e:#}"),
    };
    if let Err(w) = failed.write(paths) {
        log.line(None, &format!("warning: {w:#}"));
    }
}

/// Listens on the socket, on a thread of its own: each hello wakes the
/// engine; one of another swl also makes it restart. The engine's end of
/// the wakes, and the restart flag.
fn listen(paths: &Paths, mine: &str, log: &Log) -> Result<(mpsc::Receiver<()>, Arc<AtomicBool>)> {
    let socket = paths.socket()?;
    let _ = std::fs::remove_file(socket);
    let listener =
        UnixListener::bind(socket).with_context(|| format!("listening on {}", socket.display()))?;
    let (wake, woken) = mpsc::channel();
    let restart = Arc::new(AtomicBool::new(false));
    let (mine, log, flag) = (mine.to_string(), log.clone(), restart.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                continue;
            };
            match answer(stream, &mine) {
                Ok(Some(theirs)) => {
                    if !flag.swap(true, Ordering::SeqCst) {
                        log.line(
                            None,
                            &format!(
                                "a client runs {theirs}: the lander restarts as that one once \
                                 the run in flight ends"
                            ),
                        );
                    }
                }
                Ok(None) => {}
                Err(e) => log.line(None, &format!("warning: a client's hello: {e:#}")),
            }
            let _ = wake.send(());
        }
    });
    Ok((woken, restart))
}

/// Answers the hello on `stream`; the client's version when it is not
/// `mine`.
fn answer(stream: UnixStream, mine: &str) -> Result<Option<String>> {
    stream.set_read_timeout(Some(HELLO_TIMEOUT))?;
    stream.set_write_timeout(Some(HELLO_TIMEOUT))?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    let hello: Hello = serde_json::from_str(&line).context("reading a hello")?;
    let (reply, other) = match hello.version == mine {
        true => (Reply::Woken, None),
        false => (
            Reply::Restart {
                version: mine.to_string(),
            },
            Some(hello.version),
        ),
    };
    let mut stream = stream;
    writeln!(stream, "{}", serde_json::to_string(&reply)?)?;
    Ok(other)
}

/// The engine's loop until the lander exits; why it does.
fn serve(
    config: &Config,
    paths: &Paths,
    log: &Log,
    writer: &forge::FjWriter,
    woken: &mpsc::Receiver<()>,
    restart: &AtomicBool,
) -> Result<String> {
    std::env::set_current_dir(&paths.umbrella)
        .with_context(|| format!("entering {}", paths.umbrella.display()))?;
    let interval = seconds(INTERVAL_ENV, INTERVAL);
    let idle = seconds(IDLE_ENV, IDLE);
    let reader = forge::ForgeReader::from_env();
    let history = ancestry::RemoteHistory::from_env();
    let swl = crate::swl_exe()?;
    let opts = land::Options {
        dry_run: false,
        keep: false,
        direct: false,
        force: false,
        follow: true,
        timeout: Duration::ZERO,
        interval,
    };
    let mut inner = LandDriver::new(
        config,
        &paths.umbrella,
        &reader,
        writer,
        &history,
        &swl,
        follow::inner_options(&opts),
    );
    let what = format!("the lander, pid {}", std::process::id());
    let lock = run_lock::acquire(config, &BTreeSet::new(), &what)?;
    let trains_lock = lock.share();
    inner.lock = Some(lock);
    let mut driver = LanderDriver::new(inner, config, paths, restart);
    let mut clock = SystemClock;
    let mut display = Display::sink("swl land", log.sink());
    let follow_opts = Options {
        timeout: None,
        interval,
    };
    let follow = Follow::new(
        Vec::new(),
        &mut driver,
        &mut clock,
        &mut display,
        follow_opts,
    );
    let trains = Trains::new(
        config,
        &paths.umbrella,
        &reader,
        writer,
        &history,
        trains_lock,
        restart,
        log.sink(),
    );
    let mut engine = Engine::new(follow).with_trains(trains);
    let mut busy = false;
    let mut idle_since = Instant::now();
    let mut first = true;
    let mut told_newer = false;
    loop {
        if restart.load(Ordering::SeqCst) {
            return Ok("a client runs another swl, which starts as the next lander".into());
        }
        if !paths.dir.is_dir() {
            return Ok(format!("{} is gone", paths.dir.display()));
        }
        let looked = (|| -> Result<(bool, queue::Queue)> {
            queue::update(paths, |q| {
                if std::mem::take(&mut first) {
                    q.running = None;
                }
                engine.take_up(q, log::now_secs());
            })?;
            let mut moved = false;
            if engine.live() {
                busy = true;
                moved = engine.look();
                // A landing marks the views' update in flight with what it
                // writes back, so that `swl land --follow` waits for it.
                let (events, landed) = queue::update(paths, |q| {
                    let events = engine.write_back(q, log::now_secs());
                    let landed = events.iter().any(Event::landed);
                    if landed {
                        q.running = Some(VIEWS_TAG.to_string());
                    }
                    (events, landed)
                })?;
                events.into_iter().for_each(|e| report(log, e));
                if landed {
                    update_views(config, log);
                    queue::update(paths, |q| {
                        if q.running.as_deref() == Some(VIEWS_TAG) {
                            q.running = None;
                        }
                    })?;
                }
            }
            Ok((moved, queue::read(paths)?))
        })();
        // A queue of a newer swl: this lander leaves it be, and waits for
        // that swl's hello to restart it.
        let (moved, q) = match looked {
            Ok(looked) => looked,
            Err(e) => match e.downcast_ref::<queue::NewerQueue>() {
                Some(newer) => {
                    if idle_since.elapsed() >= idle {
                        return Ok(format!(
                            "no work it can read for {}: {newer}",
                            follow::display::duration_text(idle)
                        ));
                    }
                    if !std::mem::replace(&mut told_newer, true) {
                        log.line(
                            None,
                            &format!("{newer}; this lander waits for that swl to restart it"),
                        );
                    }
                    let _ = woken.recv_timeout(idle.saturating_sub(idle_since.elapsed()));
                    continue;
                }
                None => return Err(e),
            },
        };
        if engine.live() || q.has_work() {
            idle_since = Instant::now();
            if moved || !engine.live() {
                continue;
            }
        } else {
            if std::mem::take(&mut busy) {
                engine.idle();
                drained(log, &q);
            }
            if idle_since.elapsed() >= idle {
                return Ok(format!(
                    "no work for {}",
                    follow::display::duration_text(idle)
                ));
            }
        }
        let wait = match engine.live() {
            true => interval,
            false => idle.saturating_sub(idle_since.elapsed()),
        };
        let _ = woken.recv_timeout(wait);
    }
}

/// Logs what a look did to an entry; notifies a parked one.
fn report(log: &Log, event: Event) {
    match event {
        Event::Left {
            name,
            outcome,
            message,
        } => {
            let text = match message.is_empty() {
                true => format!("left the queue: {outcome}"),
                false => format!("left the queue: {outcome}: {message}"),
            };
            log.line(Some(&name), &text);
        }
        Event::Parked { name, state } => {
            log.line(Some(&name), &format!("parked: {}", state.text()));
            let (stage, _, reason) = state.stage();
            notify(log, &format!("swl land: {name} {stage}"), &reason);
        }
        Event::ParkedTogether {
            train,
            names,
            state,
        } => {
            for name in &names {
                log.line(Some(name), &format!("parked: {}", state.text()));
            }
            let (stage, _, reason) = state.stage();
            let summary = match train.is_empty() {
                true => format!("swl land: {} {stage}", names.join(", ")),
                false => format!("swl land: {train}: {} {stage}", names.join(", ")),
            };
            notify(log, &summary, &reason);
        }
        Event::Requeued { name } => log.line(
            Some(&name),
            "queued again: swl land changed it while its run was in flight",
        ),
        Event::Notice { summary, body } => {
            log.line(Some("train"), &format!("notified: {summary}: {body}"));
            notify(log, &summary, &body);
        }
    }
}

/// What [`update_views`]'s lines are tagged with in the log, and the
/// queue's run in flight while it runs.
const VIEWS_TAG: &str = "views";

/// After a look that landed entries (a train's, or one landed on its
/// own): `swl views`, quietly, as a foreground `swl land` runs it at its
/// end ([`views::after_landing`]). What moved and each problem, a warning,
/// go to the log, tagged [`VIEWS_TAG`], which `swl land --follow` shows
/// (`running views` meanwhile); no entry's state changes.
fn update_views(config: &Config, log: &Log) {
    let ((lines, progress), told) =
        style::captured(|| style::captured_stdout(|| views::after_landing(config)));
    for line in progress.into_iter().chain(told).chain(lines) {
        log.line(Some(VIEWS_TAG), &line);
    }
}

/// The queue `q` drained: said, and notified.
fn drained(log: &Log, q: &queue::Queue) {
    let body = match q.entries.len() {
        0 => "everything queued has landed".to_string(),
        n => format!(
            "{n} {} parked: swl ls shows {}",
            match n {
                1 => "entry is",
                _ => "entries are",
            },
            match n {
                1 => "it",
                _ => "them",
            }
        ),
    };
    log.line(None, &format!("the queue is drained: {body}"));
    notify(log, "swl land: the queue is drained", &body);
}
