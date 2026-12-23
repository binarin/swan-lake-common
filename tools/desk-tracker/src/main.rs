//! Records where attention goes on the desk: niri-desk project switches,
//! idle stretches, screen locks and suspends, as raw events in an
//! append-only SQLite log.

mod desk;
mod event;
mod lockwatch;
mod report;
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
    /// Time per project per day, computed from the events.
    Report {
        /// The day: today, yesterday, 2026-12-01, 3d (three days ago); today by default.
        #[arg(long, conflicts_with = "since")]
        day: Option<String>,
        /// First day of a range, in the same forms.
        #[arg(long)]
        since: Option<String>,
        /// Last day of the range, included; today by default.
        #[arg(long, requires = "since")]
        until: Option<String>,
        /// Longest idle stretch, in minutes, that counts toward the project.
        #[arg(long, value_name = "MINUTES", default_value_t = 15)]
        idle_cap: u32,
        /// One JSON object.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let level = match cli.command {
        Command::Events { .. } | Command::Report { .. } => LevelFilter::Warn,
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
        Command::Report {
            day,
            since,
            until,
            idle_cap,
            json,
        } => {
            let (first, last) = match (day, since) {
                (Some(day), _) => (day.clone(), day),
                (None, Some(since)) => (since, until.unwrap_or_else(|| "today".into())),
                (None, None) => ("today".into(), "today".into()),
            };
            let rules = report::Rules {
                idle_cap_ms: i64::from(idle_cap) * 60_000,
            };
            report(&db, &first, &last, &rules, json)
        }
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

fn report(db: &Path, first: &str, last: &str, rules: &report::Rules, json: bool) -> Result<()> {
    let now = Local::now();
    let first = show::parse_time(first, now)?.date_naive();
    let last = show::parse_time(last, now)?.date_naive();
    if last < first {
        bail!("--until {last} is before --since {first}");
    }
    // Replaying the whole log gives the exact state at the first day's start:
    // project, lock, whether the tracker runs. The log is small enough.
    let events: Vec<Event> = Store::open(db)?
        .events(i64::MIN, i64::MAX)?
        .into_iter()
        .map(|stored| stored.event)
        .collect();
    let days = report::days(&events, first, last, &now, rules)?;
    let total = (days.len() > 1).then(|| report::total(&days)).flatten();
    let mut stdout = std::io::stdout().lock();
    if json {
        let value = json!({
            "idle_cap_ms": rules.idle_cap_ms,
            "days": days.iter().map(|(date, summary)| {
                let mut value = report::summary_json(summary, &Local);
                value["date"] = json!(date.to_string());
                value
            }).collect::<Vec<_>>(),
            "total": total.as_ref().map(|summary| report::summary_json(summary, &Local)),
        });
        writeln!(stdout, "{value}")?;
        return Ok(());
    }
    let mut sections: Vec<String> = days
        .iter()
        .map(|(date, summary)| {
            let title = date.format("%a %Y-%m-%d").to_string();
            report::table(&title, summary, rules)
        })
        .collect();
    if let Some(total) = &total {
        let title = format!("Total {} to {}", days[0].0, days[days.len() - 1].0);
        sections.push(report::table(&title, total, rules));
    }
    write!(stdout, "{}", sections.join("\n"))?;
    Ok(())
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
