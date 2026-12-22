//! `report`: time per project per day, computed from the event log. Nothing
//! is stored; changing a rule here and running the report again recomputes
//! history.
//!
//! The rules, applied to the events in time order:
//!
//! - The project at any moment is the one named by the last project event.
//! - Idle (from an idle start, dated at the last input, to the idle end)
//!   that is followed by the human back at the keyboard counts toward the
//!   project if it lasted at most the idle cap; a longer stretch is shown
//!   separately as idle and not counted.
//! - Idle that ends in a lock or a suspend is away from the last input.
//! - From lock to unlock and from suspend to resume is away.
//! - Time is unknown, never attributed, when the tracker is not running
//!   (before its first start, between a stop and the next start), and over
//!   a gap that the log cannot account for: from the last event to a start
//!   without a stop (a crash), to the first event of another boot, to an
//!   unlock without a lock or a resume without a suspend.
//! - Idle still open when tracking stops or a gap begins is not counted.

use std::collections::BTreeMap;

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone};
use serde_json::{Value, json};

use crate::event::Event;
use crate::show::{at, local};

#[derive(Debug, Clone, Copy)]
pub struct Rules {
    /// The longest idle stretch that still counts toward the project.
    pub idle_cap_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    /// At the desk on the project; `idle` marks a stretch under the cap.
    Project {
        project: Option<String>,
        idle: bool,
    },
    /// Idle not counted toward the project.
    Idle {
        project: Option<String>,
    },
    Away,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub class: Class,
}

/// An idle stretch while present, waiting for what ends it to decide how
/// it counts.
struct Pending {
    pieces: Vec<(i64, i64, Option<String>)>,
}

#[derive(Default)]
struct State {
    tracking: bool,
    locked: bool,
    suspended: bool,
    project: Option<String>,
    boot: Option<String>,
    /// When the current idle stretch began, away time included.
    idle_since: Option<i64>,
    pending: Option<Pending>,
}

impl State {
    fn away(&self) -> bool {
        self.locked || self.suspended
    }

    fn settle(&mut self, out: &mut Vec<Segment>, how: impl Fn(Option<String>) -> Class) {
        if let Some(pending) = self.pending.take() {
            for (start_ms, end_ms, project) in pending.pieces {
                push(
                    out,
                    Segment {
                        start_ms,
                        end_ms,
                        class: how(project),
                    },
                );
            }
        }
    }

    fn settle_back(&mut self, out: &mut Vec<Segment>, rules: &Rules) {
        let Some(pending) = &self.pending else { return };
        let length: i64 = pending.pieces.iter().map(|(s, e, _)| e - s).sum();
        let counted = length <= rules.idle_cap_ms;
        self.settle(out, |project| {
            if counted {
                Class::Project {
                    project,
                    idle: true,
                }
            } else {
                Class::Idle { project }
            }
        });
    }

    fn settle_uncounted(&mut self, out: &mut Vec<Segment>) {
        self.settle(out, |project| Class::Idle { project });
    }

    /// Classifies `[start, end)`, during which nothing was recorded.
    fn span(&mut self, out: &mut Vec<Segment>, start_ms: i64, end_ms: i64) {
        if end_ms <= start_ms {
            return;
        }
        let class = if !self.tracking {
            Class::Unknown
        } else if self.away() {
            Class::Away
        } else if self.idle_since.is_some() {
            let project = self.project.clone();
            self.pending
                .get_or_insert(Pending { pieces: Vec::new() })
                .pieces
                .push((start_ms, end_ms, project));
            return;
        } else {
            Class::Project {
                project: self.project.clone(),
                idle: false,
            }
        };
        push(
            out,
            Segment {
                start_ms,
                end_ms,
                class,
            },
        );
    }
}

/// Appends, merging with the previous segment when it continues it.
fn push(out: &mut Vec<Segment>, segment: Segment) {
    if segment.end_ms <= segment.start_ms {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.end_ms == segment.start_ms
        && last.class == segment.class
    {
        last.end_ms = segment.end_ms;
        return;
    }
    out.push(segment);
}

/// Splits the time from the first event to `end_ms` by the rules. `events`
/// are in time order. Segments come out in order of when they are decided,
/// not of time.
pub fn segments(events: &[Event], end_ms: i64, rules: &Rules) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut state = State::default();
    let mut prev_ms: Option<i64> = None;

    for event in events {
        let kind = event.kind.as_str();
        let new_boot = matches!((&state.boot, &event.boot_id), (Some(a), Some(b)) if a != b);
        let gap = new_boot
            || (kind == "tracker-start" && state.tracking)
            || (kind == "unlock" && !state.locked)
            || (kind == "resume" && !state.suspended);

        if let Some(prev_ms) = prev_ms {
            if gap {
                state.settle_uncounted(&mut out);
                push(
                    &mut out,
                    Segment {
                        start_ms: prev_ms,
                        end_ms: event.ts_ms,
                        class: Class::Unknown,
                    },
                );
            } else {
                state.span(&mut out, prev_ms, event.ts_ms);
            }
        }

        if new_boot {
            state = State {
                project: state.project.take(),
                ..State::default()
            };
        }
        match kind {
            "tracker-start" => state.tracking = true,
            "tracker-stop" => {
                state.settle_uncounted(&mut out);
                state.tracking = false;
            }
            "project" => state.project = event.project.clone(),
            "idle-start" => {
                if state.idle_since.is_some() {
                    // The idle end in between is missing: when the human
                    // came back is not known.
                    state.settle(&mut out, |_| Class::Unknown);
                }
                state.idle_since = Some(event.ts_ms);
            }
            "idle-end" => {
                state.settle_back(&mut out, rules);
                state.idle_since = None;
            }
            "lock" => {
                state.settle(&mut out, |_| Class::Away);
                state.locked = true;
            }
            "suspend" => {
                state.settle(&mut out, |_| Class::Away);
                state.suspended = true;
            }
            "unlock" => state.locked = false,
            "resume" => state.suspended = false,
            _ => {}
        }
        if event.boot_id.is_some() {
            state.boot = event.boot_id.clone();
        }
        prev_ms = Some(event.ts_ms);
    }

    if let Some(prev_ms) = prev_ms {
        state.span(&mut out, prev_ms, end_ms);
    }
    state.settle_uncounted(&mut out);
    out
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProjectTime {
    /// Present and active.
    pub active_ms: i64,
    /// Idle under the cap, counted.
    pub counted_idle_ms: i64,
    /// Idle not counted.
    pub idle_ms: i64,
}

impl ProjectTime {
    pub fn counted_ms(&self) -> i64 {
        self.active_ms + self.counted_idle_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub start_ms: i64,
    /// The end of the window, or now when that is earlier.
    pub end_ms: i64,
    /// Keyed by project; `None` is time before any project event.
    pub projects: BTreeMap<Option<String>, ProjectTime>,
    pub away_ms: i64,
    pub unknown_ms: i64,
}

impl Summary {
    fn idle_ms(&self) -> i64 {
        self.projects.values().map(|p| p.idle_ms).sum()
    }

    fn counted_ms(&self) -> i64 {
        self.projects.values().map(ProjectTime::counted_ms).sum()
    }
}

/// Adds up the segments within `[start_ms, end_ms)`; time no segment covers
/// is unknown.
pub fn summarize(segments: &[Segment], start_ms: i64, end_ms: i64) -> Summary {
    let mut summary = Summary {
        start_ms,
        end_ms,
        projects: BTreeMap::new(),
        away_ms: 0,
        unknown_ms: 0,
    };
    let mut covered = 0;
    for segment in segments {
        let length = segment.end_ms.min(end_ms) - segment.start_ms.max(start_ms);
        if length <= 0 {
            continue;
        }
        covered += length;
        match &segment.class {
            Class::Project { project, idle } => {
                let time = summary.projects.entry(project.clone()).or_default();
                if *idle {
                    time.counted_idle_ms += length;
                } else {
                    time.active_ms += length;
                }
            }
            Class::Idle { project } => {
                summary.projects.entry(project.clone()).or_default().idle_ms += length;
            }
            Class::Away => summary.away_ms += length,
            Class::Unknown => summary.unknown_ms += length,
        }
    }
    summary.unknown_ms += (end_ms - start_ms).max(0) - covered;
    summary
}

/// Local midnight at the start of `date`.
pub fn midnight<Tz: TimeZone>(tz: &Tz, date: NaiveDate) -> Result<DateTime<Tz>> {
    local(tz, date.and_time(NaiveTime::MIN))
}

/// One summary per local day from `first` to `last`, both included, cut at
/// `now`; days that have not begun are left out.
pub fn days<Tz: TimeZone>(
    events: &[Event],
    first: NaiveDate,
    last: NaiveDate,
    now: &DateTime<Tz>,
    rules: &Rules,
) -> Result<Vec<(NaiveDate, Summary)>> {
    let tz = now.timezone();
    let now_ms = now.timestamp_millis();
    let segments = segments(events, now_ms, rules);
    let mut out = Vec::new();
    let mut date = first;
    while date <= last {
        let start_ms = midnight(&tz, date)?.timestamp_millis();
        if start_ms >= now_ms {
            break;
        }
        let end_ms = midnight(&tz, date + Duration::days(1))?
            .timestamp_millis()
            .min(now_ms);
        out.push((date, summarize(&segments, start_ms, end_ms)));
        date += Duration::days(1);
    }
    Ok(out)
}

/// The days' times added up.
pub fn total(days: &[(NaiveDate, Summary)]) -> Option<Summary> {
    let (first, last) = (days.first()?, days.last()?);
    let mut sum = Summary {
        start_ms: first.1.start_ms,
        end_ms: last.1.end_ms,
        projects: BTreeMap::new(),
        away_ms: 0,
        unknown_ms: 0,
    };
    for (_, day) in days {
        for (project, time) in &day.projects {
            let into = sum.projects.entry(project.clone()).or_default();
            into.active_ms += time.active_ms;
            into.counted_idle_ms += time.counted_idle_ms;
            into.idle_ms += time.idle_ms;
        }
        sum.away_ms += day.away_ms;
        sum.unknown_ms += day.unknown_ms;
    }
    Some(sum)
}

/// Rounded to the minute: `3h 05m`, `45m`.
pub fn duration(ms: i64) -> String {
    let minutes = (ms + 30_000) / 60_000;
    if minutes >= 60 {
        format!("{}h {:02}m", minutes / 60, minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

fn project_name(project: &Option<String>) -> &str {
    project.as_deref().unwrap_or("(no project)")
}

/// A table of the projects, longest counted time first, and the totals.
pub fn table(title: &str, summary: &Summary, rules: &Rules) -> String {
    let mut projects: Vec<_> = summary.projects.iter().collect();
    projects.sort_by_key(|(project, time)| (-time.counted_ms(), *project));
    let idle_header = format!("idle >{}", duration(rules.idle_cap_ms));
    let mut rows: Vec<(String, String, String)> = projects
        .iter()
        .map(|(project, time)| {
            let idle = if time.idle_ms > 0 {
                duration(time.idle_ms)
            } else {
                String::new()
            };
            (
                project_name(project).to_string(),
                duration(time.counted_ms()),
                idle,
            )
        })
        .collect();
    let totals = [
        ("counted", summary.counted_ms()),
        ("idle, not counted", summary.idle_ms()),
        ("away", summary.away_ms),
        ("unknown", summary.unknown_ms),
    ];
    let width = rows
        .iter()
        .map(|r| r.0.len())
        .chain(totals.iter().map(|t| t.0.len()))
        .max()
        .unwrap_or(0)
        .max("project".len());
    let mut out = format!("{title}\n");
    rows.insert(0, ("project".into(), "time".into(), idle_header));
    for (name, time, idle) in rows {
        out += format!("  {name:<width$}  {time:>7}  {idle:>9}").trim_end();
        out += "\n";
    }
    out += "\n";
    for (name, ms) in totals {
        out += &format!("  {name:<width$}  {:>7}\n", duration(ms));
    }
    out
}

pub fn summary_json<Tz: TimeZone>(summary: &Summary, tz: &Tz) -> Value
where
    Tz::Offset: std::fmt::Display,
{
    let projects: Vec<Value> = summary
        .projects
        .iter()
        .map(|(project, time)| {
            json!({
                "project": project,
                "counted_ms": time.counted_ms(),
                "active_ms": time.active_ms,
                "counted_idle_ms": time.counted_idle_ms,
                "idle_ms": time.idle_ms,
            })
        })
        .collect();
    json!({
        "start": at(summary.start_ms, tz).to_rfc3339(),
        "end": at(summary.end_ms, tz).to_rfc3339(),
        "projects": projects,
        "counted_ms": summary.counted_ms(),
        "idle_ms": summary.idle_ms(),
        "away_ms": summary.away_ms,
        "unknown_ms": summary.unknown_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    const MIN: i64 = 60_000;
    const RULES: Rules = Rules {
        idle_cap_ms: 15 * MIN,
    };

    /// An event `minute` minutes into the test's timeline.
    fn ev(minute: i64, kind: &str) -> Event {
        Event {
            ts_ms: minute * MIN,
            recorded_ms: minute * MIN,
            kind: kind.into(),
            project: None,
            data: None,
            boot_id: Some("boot-1".into()),
            monotonic_ms: None,
        }
    }

    fn switch(minute: i64, project: &str) -> Event {
        Event {
            project: Some(project.into()),
            ..ev(minute, "project")
        }
    }

    fn on_boot(event: Event, boot: &str) -> Event {
        Event {
            boot_id: Some(boot.into()),
            ..event
        }
    }

    /// The summary of minutes `0..end`, in minutes.
    fn minutes(events: &[Event], end: i64) -> Minutes {
        let summary = summarize(&segments(events, end * MIN, &RULES), 0, end * MIN);
        let m = |ms: i64| {
            assert_eq!(ms % MIN, 0);
            ms / MIN
        };
        Minutes {
            projects: summary
                .projects
                .iter()
                .map(|(p, t)| {
                    (
                        project_name(p).to_string(),
                        m(t.active_ms),
                        m(t.counted_idle_ms),
                        m(t.idle_ms),
                    )
                })
                .collect(),
            away: m(summary.away_ms),
            unknown: m(summary.unknown_ms),
        }
    }

    /// Projects as (name, active, counted idle, idle not counted).
    #[derive(Debug, PartialEq)]
    struct Minutes {
        projects: Vec<(String, i64, i64, i64)>,
        away: i64,
        unknown: i64,
    }

    fn p(name: &str, active: i64, counted_idle: i64, idle: i64) -> (String, i64, i64, i64) {
        (name.into(), active, counted_idle, idle)
    }

    fn started(project: &str) -> Vec<Event> {
        vec![ev(0, "tracker-start"), switch(0, project)]
    }

    #[test]
    fn time_goes_to_the_last_switched_project() {
        let mut events = started("a");
        events.push(switch(30, "b"));
        events.push(switch(50, "a"));
        assert_eq!(
            minutes(&events, 60),
            Minutes {
                projects: vec![p("a", 40, 0, 0), p("b", 20, 0, 0)],
                away: 0,
                unknown: 0,
            }
        );
    }

    #[test]
    fn short_idle_ending_at_the_keyboard_counts() {
        let mut events = started("a");
        events.push(ev(10, "idle-start"));
        events.push(ev(25, "idle-end"));
        assert_eq!(minutes(&events, 30).projects, vec![p("a", 15, 15, 0)]);
    }

    #[test]
    fn idle_over_the_cap_is_shown_apart() {
        let mut events = started("a");
        events.push(ev(10, "idle-start"));
        events.push(ev(26, "idle-end"));
        assert_eq!(minutes(&events, 30).projects, vec![p("a", 14, 0, 16)]);
    }

    #[test]
    fn the_cap_is_a_rule_parameter() {
        let mut events = started("a");
        events.push(ev(10, "idle-start"));
        events.push(ev(26, "idle-end"));
        let rules = Rules {
            idle_cap_ms: 20 * MIN,
        };
        let summary = summarize(&segments(&events, 30 * MIN, &rules), 0, 30 * MIN);
        assert_eq!(
            summary.projects[&Some("a".into())].counted_idle_ms,
            16 * MIN
        );
    }

    #[test]
    fn idle_ending_in_a_lock_is_away_from_the_last_input() {
        let mut events = started("a");
        events.push(ev(10, "idle-start"));
        events.push(ev(15, "lock"));
        events.push(ev(40, "idle-end"));
        events.push(ev(41, "unlock"));
        assert_eq!(
            minutes(&events, 60),
            Minutes {
                projects: vec![p("a", 29, 0, 0)],
                away: 31,
                unknown: 0,
            }
        );
    }

    #[test]
    fn a_lock_without_idle_is_away_from_the_lock() {
        let mut events = started("a");
        events.push(ev(10, "lock"));
        events.push(ev(20, "unlock"));
        let m = minutes(&events, 30);
        assert_eq!(m.projects, vec![p("a", 20, 0, 0)]);
        assert_eq!(m.away, 10);
    }

    #[test]
    fn idle_starting_while_locked_counts_from_the_unlock() {
        let mut events = started("a");
        events.push(ev(10, "lock"));
        events.push(ev(15, "idle-start"));
        events.push(ev(20, "unlock"));
        events.push(ev(40, "idle-end"));
        let m = minutes(&events, 40);
        assert_eq!(m.projects, vec![p("a", 10, 0, 20)]);
        assert_eq!(m.away, 10);
    }

    #[test]
    fn suspend_to_resume_is_away() {
        let mut events = started("a");
        events.push(ev(10, "suspend"));
        events.push(ev(70, "resume"));
        let m = minutes(&events, 80);
        assert_eq!(m.projects, vec![p("a", 20, 0, 0)]);
        assert_eq!(m.away, 60);
    }

    #[test]
    fn suspend_during_idle_is_away_from_the_last_input() {
        let mut events = started("a");
        events.push(ev(10, "idle-start"));
        events.push(ev(12, "suspend"));
        events.push(ev(60, "resume"));
        events.push(ev(61, "idle-end"));
        let m = minutes(&events, 70);
        // From the resume to the first input is idle under the cap.
        assert_eq!(m.projects, vec![p("a", 19, 1, 0)]);
        assert_eq!(m.away, 50);
    }

    #[test]
    fn idle_lock_suspend_resume_unlock() {
        let mut events = started("a");
        events.push(ev(10, "idle-start"));
        events.push(ev(15, "lock"));
        events.push(ev(20, "suspend"));
        events.push(ev(80, "resume"));
        events.push(ev(81, "idle-end"));
        events.push(ev(82, "unlock"));
        let m = minutes(&events, 90);
        assert_eq!(m.projects, vec![p("a", 18, 0, 0)]);
        assert_eq!(m.away, 72);
        assert_eq!(m.unknown, 0);
    }

    #[test]
    fn an_unlock_without_a_lock_makes_the_time_before_it_unknown() {
        let mut events = started("a");
        events.push(switch(10, "b"));
        events.push(ev(30, "unlock"));
        let m = minutes(&events, 40);
        assert_eq!(m.projects, vec![p("a", 10, 0, 0), p("b", 10, 0, 0)]);
        assert_eq!(m.unknown, 20);
        assert_eq!(m.away, 0);
    }

    #[test]
    fn a_resume_without_a_suspend_makes_the_time_before_it_unknown() {
        let mut events = started("a");
        events.push(ev(30, "resume"));
        let m = minutes(&events, 40);
        assert_eq!(m.projects, vec![p("a", 10, 0, 0)]);
        assert_eq!(m.unknown, 30);
    }

    #[test]
    fn time_before_the_tracker_and_after_its_stop_is_unknown() {
        let events = vec![
            ev(10, "tracker-start"),
            switch(10, "a"),
            ev(20, "lock"),
            ev(25, "unlock"),
            ev(30, "tracker-stop"),
            ev(40, "lock"),
            ev(45, "unlock"),
            ev(50, "tracker-start"),
        ];
        assert_eq!(
            minutes(&events, 60),
            Minutes {
                projects: vec![p("a", 25, 0, 0)],
                away: 5,
                unknown: 30,
            }
        );
    }

    #[test]
    fn a_start_without_a_stop_makes_the_crash_gap_unknown() {
        let mut events = started("a");
        events.push(switch(20, "b"));
        events.push(ev(90, "tracker-start"));
        events.push(switch(90, "b"));
        assert_eq!(
            minutes(&events, 100),
            Minutes {
                projects: vec![p("a", 20, 0, 0), p("b", 10, 0, 0)],
                away: 0,
                unknown: 70,
            }
        );
    }

    #[test]
    fn a_new_boot_without_a_stop_is_a_gap() {
        let mut events = started("a");
        events.push(ev(10, "lock"));
        // Power lost while locked; the next boot locks again at login.
        events.push(on_boot(ev(50, "lock"), "boot-2"));
        events.push(on_boot(ev(55, "unlock"), "boot-2"));
        events.push(on_boot(ev(60, "tracker-start"), "boot-2"));
        events.push(on_boot(switch(60, "b"), "boot-2"));
        assert_eq!(
            minutes(&events, 70),
            Minutes {
                projects: vec![p("a", 10, 0, 0), p("b", 10, 0, 0)],
                away: 0,
                unknown: 50,
            }
        );
    }

    #[test]
    fn idle_open_at_a_stop_or_now_is_not_counted() {
        let mut events = started("a");
        events.push(ev(10, "idle-start"));
        events.push(ev(12, "tracker-stop"));
        events.push(ev(13, "idle-end"));
        events.push(ev(20, "tracker-start"));
        events.push(ev(25, "idle-start"));
        let m = minutes(&events, 30);
        assert_eq!(m.projects, vec![p("a", 15, 0, 7)]);
        assert_eq!(m.unknown, 8);
    }

    #[test]
    fn a_second_idle_start_makes_the_unended_idle_unknown() {
        let mut events = started("a");
        events.push(ev(10, "idle-start"));
        events.push(ev(30, "idle-start"));
        events.push(ev(35, "idle-end"));
        let m = minutes(&events, 40);
        assert_eq!(m.projects, vec![p("a", 15, 5, 0)]);
        assert_eq!(m.unknown, 20);
    }

    #[test]
    fn an_idle_end_without_a_start_changes_nothing() {
        let mut events = started("a");
        events.push(ev(10, "idle-end"));
        assert_eq!(minutes(&events, 20).projects, vec![p("a", 20, 0, 0)]);
    }

    #[test]
    fn time_before_any_project_has_no_project() {
        let events = vec![ev(0, "tracker-start"), switch(5, "a")];
        assert_eq!(
            minutes(&events, 10).projects,
            vec![p("(no project)", 5, 0, 0), p("a", 5, 0, 0)]
        );
    }

    #[test]
    fn unknown_kinds_are_ignored() {
        let mut events = started("a");
        events.push(ev(5, "screenshot"));
        assert_eq!(minutes(&events, 10).projects, vec![p("a", 10, 0, 0)]);
    }

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(3600).unwrap()
    }

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn at_local(s: &str) -> i64 {
        DateTime::parse_from_rfc3339(s).unwrap().timestamp_millis()
    }

    fn timed(time: &str, kind: &str) -> Event {
        Event {
            ts_ms: at_local(time),
            recorded_ms: at_local(time),
            ..ev(0, kind)
        }
    }

    #[test]
    fn days_split_at_local_midnight() {
        let mut work = timed("2026-12-21T23:00:00+01:00", "project");
        work.project = Some("a".into());
        let events = vec![
            timed("2026-12-21T22:00:00+01:00", "tracker-start"),
            work,
            timed("2026-12-21T23:50:00+01:00", "idle-start"),
            timed("2026-12-22T00:20:00+01:00", "lock"),
            timed("2026-12-22T00:59:00+01:00", "idle-end"),
            timed("2026-12-22T01:00:00+01:00", "unlock"),
        ];
        let now = DateTime::parse_from_rfc3339("2026-12-22T02:00:00+01:00")
            .unwrap()
            .with_timezone(&tz());
        let days = days(
            &events,
            date("2026-12-21"),
            date("2026-12-23"),
            &now,
            &RULES,
        )
        .unwrap();
        assert_eq!(days.len(), 2, "a day that has not begun is left out");
        let (day1, day2) = (&days[0].1, &days[1].1);
        let none = &day1.projects[&None];
        let a1 = &day1.projects[&Some("a".into())];
        assert_eq!(none.active_ms, 60 * MIN);
        assert_eq!(a1.active_ms, 50 * MIN);
        // The idle stretch ends in a lock after midnight: its first ten
        // minutes are the first day's, away.
        assert_eq!(day1.away_ms, 10 * MIN);
        assert_eq!(day1.unknown_ms, 22 * 60 * MIN);
        assert_eq!(day2.away_ms, 60 * MIN);
        assert_eq!(day2.projects[&Some("a".into())].active_ms, 60 * MIN);
        assert_eq!(day2.end_ms, now.timestamp_millis(), "today ends now");
        assert_eq!(day2.unknown_ms, 0);

        let sum = total(&days).unwrap();
        assert_eq!(sum.away_ms, 70 * MIN);
        assert_eq!(sum.projects[&Some("a".into())].active_ms, 110 * MIN);
    }

    #[test]
    fn durations_round_to_the_minute() {
        assert_eq!(duration(0), "0m");
        assert_eq!(duration(29_999), "0m");
        assert_eq!(duration(30_000), "1m");
        assert_eq!(duration(59 * MIN), "59m");
        assert_eq!(duration(185 * MIN), "3h 05m");
    }

    #[test]
    fn the_table_lists_projects_by_time_and_the_totals() {
        let mut events = started("a");
        events.push(switch(10, "b"));
        events.push(ev(20, "idle-start"));
        events.push(ev(40, "idle-end"));
        events.push(ev(50, "lock"));
        events.push(ev(60, "unlock"));
        let summary = summarize(&segments(&events, 90 * MIN, &RULES), 0, 90 * MIN);
        assert_eq!(
            table("Tue 2026-12-22", &summary, &RULES),
            "Tue 2026-12-22
  project               time  idle >15m
  b                      50m        20m
  a                      10m

  counted             1h 00m
  idle, not counted      20m
  away                   10m
  unknown                 0m
"
        );
        let value = summary_json(&summary, &tz());
        assert_eq!(value["counted_ms"], 60 * MIN);
        assert_eq!(value["projects"][1]["project"], "b");
        assert_eq!(value["projects"][1]["idle_ms"], 20 * MIN);
    }
}
