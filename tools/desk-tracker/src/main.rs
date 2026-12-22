//! Records where attention goes on the desk: niri-desk project switches,
//! idle stretches, screen locks and suspends, as raw events in an
//! append-only SQLite log.

mod desk;
mod event;
mod lockwatch;
mod show;
mod store;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, bail};
use chrono::Local;
use clap::{Parser, Subcommand};
use log::LevelFilter;
use serde_json::json;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::event::{Event, Kind, Stamp};
use crate::store::Store;

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// The event log.
    #[arg(long, global = true, value_name = "PATH")]
    db: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Record niri-desk's project switches, and this daemon's start and stop.
    Daemon,
    /// Record an event; run by the idle, sleep and resume hooks.
    Event {
        #[arg(value_enum)]
        kind: Kind,
        /// idle-start only: seconds without input before the hook ran.
        #[arg(long, value_name = "SECONDS")]
        idle_for: Option<f64>,
    },
    /// Record lock and unlock from the lock script's pipe on stdin.
    WatchLock,
    /// Print the events.
    Events {
        /// From: today, yesterday, 2h, 09:15, 2026-12-01, "2026-12-01 09:15".
        #[arg(long, default_value = "today")]
        since: String,
        /// Until, in the same forms; now by default.
        #[arg(long, default_value = "now")]
        until: String,
        /// One JSON object per line.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let level = match cli.command {
        Command::Events { .. } => LevelFilter::Warn,
        _ => LevelFilter::Info,
    };
    pretty_env_logger::formatted_timed_builder()
        .filter_level(level)
        .parse_default_env()
        .init();
    let db = cli.db.unwrap_or_else(store::default_path);

    match cli.command {
        Command::Daemon => daemon(&db),
        Command::Event { kind, idle_for } => {
            let stamp = Stamp::now();
            let event = match (kind, idle_for) {
                (Kind::IdleStart, Some(seconds)) if seconds.is_finite() && seconds >= 0.0 => {
                    Event::idle_start(stamp, Duration::from_secs_f64(seconds))
                }
                (Kind::IdleStart, _) => bail!("idle-start needs --idle-for SECONDS"),
                (_, Some(_)) => bail!("--idle-for is for idle-start only"),
                (kind, None) => Event::new(kind, stamp),
            };
            record(&Store::open(&db)?, &event)
        }
        Command::WatchLock => {
            lockwatch::watch(std::io::stdin().lock(), |kind| {
                let event = Event::new(kind, Stamp::now());
                if let Err(e) = Store::open(&db).and_then(|store| record(&store, &event)) {
                    log::error!("recording {}: {e:#}", kind.as_str());
                }
            });
            Ok(())
        }
        Command::Events { since, until, json } => events(&db, &since, &until, json),
    }
}

/// Writes the event and logs it, so the journal shows recent activity too.
fn record(store: &Store, event: &Event) -> Result<()> {
    store.insert(event)?;
    match &event.project {
        Some(project) => log::info!("{} {project}", event.kind),
        None => log::info!("{}", event.kind),
    }
    Ok(())
}

fn daemon(db: &Path) -> Result<()> {
    let store = Store::open(db)?;
    record(
        &store,
        &Event::new(Kind::TrackerStart, Stamp::now()).with_data(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "pid": std::process::id(),
        })),
    )?;

    // A stop is recorded on the way out, so a gap without one is a crash or
    // a power loss.
    let mut signals = Signals::new([SIGTERM, SIGINT, SIGHUP])?;
    let stop_db = db.to_path_buf();
    std::thread::spawn(move || {
        if let Some(signal) = signals.forever().next() {
            let name = match signal {
                SIGTERM => "SIGTERM",
                SIGINT => "SIGINT",
                _ => "SIGHUP",
            };
            let event =
                Event::new(Kind::TrackerStop, Stamp::now()).with_data(json!({ "signal": name }));
            if let Err(e) = Store::open(&stop_db).and_then(|store| record(&store, &event)) {
                log::error!("recording the stop: {e:#}");
            }
            std::process::exit(0);
        }
    });

    desk::follow(|current| {
        let event = Event::project(Stamp::now(), &current.project, current.key);
        if let Err(e) = record(&store, &event) {
            log::error!("recording the switch to {}: {e:#}", current.project);
        }
    })
}

fn events(db: &Path, since: &str, until: &str, json: bool) -> Result<()> {
    let now = Local::now();
    let since = show::parse_time(since, now)?;
    let until = show::parse_time(until, now)?;
    let store = Store::open(db)?;
    let mut stdout = std::io::stdout().lock();
    // Includes events at `until` itself.
    for stored in store.events(since.timestamp_millis(), until.timestamp_millis() + 1)? {
        if json {
            writeln!(stdout, "{}", show::json(&stored, &Local))?;
        } else {
            writeln!(stdout, "{}", show::line(&stored, &Local))?;
        }
    }
    Ok(())
}
