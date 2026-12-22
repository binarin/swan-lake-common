//! `events`: the time range it takes and how it prints events.

use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use serde_json::{Value, json};

use crate::store::Stored;

/// A point in time given on the command line, read in `tz`: `now`, `today`,
/// `yesterday`, an age (`90m`, `2h`, `3d`), a time today (`HH:MM`), a date
/// (`YYYY-MM-DD`), a date and time (`YYYY-MM-DD HH:MM[:SS]`, or with `T`),
/// or RFC 3339.
pub fn parse_time<Tz: TimeZone>(s: &str, now: DateTime<Tz>) -> Result<DateTime<Tz>> {
    let tz = now.timezone();
    let s = s.trim();
    let midnight = |date: NaiveDate| local(&tz, date.and_time(NaiveTime::MIN));
    match s {
        "now" => return Ok(now),
        "today" => return midnight(now.date_naive()),
        "yesterday" => return midnight(now.date_naive() - Duration::days(1)),
        _ => {}
    }
    if let Some(age) = parse_age(s) {
        return Ok(now - age);
    }
    if let Ok(time) = NaiveTime::parse_from_str(s, "%H:%M") {
        return local(&tz, now.date_naive().and_time(time));
    }
    if let Ok(date) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return midnight(date);
    }
    for format in [
        "%Y-%m-%d %H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(datetime) = NaiveDateTime::parse_from_str(s, format) {
            return local(&tz, datetime);
        }
    }
    if let Ok(datetime) = DateTime::parse_from_rfc3339(s) {
        return Ok(datetime.with_timezone(&tz));
    }
    bail!("can't read {s:?} as a time")
}

fn parse_age(s: &str) -> Option<Duration> {
    let (number, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: i64 = number.parse().ok()?;
    match unit {
        "m" => Some(Duration::minutes(n)),
        "h" => Some(Duration::hours(n)),
        "d" => Some(Duration::days(n)),
        _ => None,
    }
}

/// A local time that a DST change skips is taken at its later side.
pub fn local<Tz: TimeZone>(tz: &Tz, datetime: NaiveDateTime) -> Result<DateTime<Tz>> {
    match tz.from_local_datetime(&datetime) {
        LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => Ok(t),
        LocalResult::None => tz
            .from_local_datetime(&(datetime + Duration::hours(1)))
            .earliest()
            .ok_or_else(|| anyhow!("{datetime} does not exist here")),
    }
}

pub fn at<Tz: TimeZone>(ts_ms: i64, tz: &Tz) -> DateTime<Tz> {
    Utc.timestamp_millis_opt(ts_ms)
        .single()
        .unwrap_or_default()
        .with_timezone(tz)
}

/// One line per event: local time, kind and the details.
pub fn line<Tz: TimeZone>(stored: &Stored, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let event = &stored.event;
    let time = at(event.ts_ms, tz).format("%Y-%m-%d %H:%M:%S");
    let data = event.data.as_ref();
    let field = |name: &str| data.and_then(|d| d.get(name));
    let details = match event.kind.as_str() {
        "project" => match field("key") {
            Some(key) => format!("{} (F{key})", event.project.as_deref().unwrap_or("?")),
            None => event.project.clone().unwrap_or_default(),
        },
        "idle-start" => match field("idle_for_ms").and_then(Value::as_i64) {
            Some(ms) => format!("last input; reported {}s later", ms as f64 / 1000.0),
            None => String::new(),
        },
        "tracker-start" => field("version")
            .and_then(Value::as_str)
            .map(|v| format!("version {v}"))
            .unwrap_or_default(),
        "tracker-stop" => field("signal")
            .and_then(Value::as_str)
            .map(|s| format!("on {s}"))
            .unwrap_or_default(),
        "lock" | "unlock" | "idle-end" | "suspend" | "resume" => String::new(),
        _ => [event.project.clone(), data.map(Value::to_string)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" "),
    };
    format!("{time}  {:<13} {details}", event.kind)
        .trim_end()
        .to_string()
}

pub fn json<Tz: TimeZone>(stored: &Stored, tz: &Tz) -> Value
where
    Tz::Offset: std::fmt::Display,
{
    let event = &stored.event;
    json!({
        "id": stored.id,
        "time": at(event.ts_ms, tz).to_rfc3339(),
        "ts_ms": event.ts_ms,
        "recorded_ms": event.recorded_ms,
        "kind": event.kind,
        "project": event.project,
        "data": event.data,
        "boot_id": event.boot_id,
        "monotonic_ms": event.monotonic_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Event, Kind, Stamp};
    use chrono::FixedOffset;

    fn now() -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-12-22T15:30:00+01:00").unwrap()
    }

    fn parsed(s: &str) -> String {
        parse_time(s, now()).unwrap().to_rfc3339()
    }

    #[test]
    fn times_are_read_in_the_local_zone() {
        assert_eq!(parsed("today"), "2026-12-22T00:00:00+01:00");
        assert_eq!(parsed("yesterday"), "2026-12-21T00:00:00+01:00");
        assert_eq!(parsed("now"), "2026-12-22T15:30:00+01:00");
        assert_eq!(parsed("2h"), "2026-12-22T13:30:00+01:00");
        assert_eq!(parsed("90m"), "2026-12-22T14:00:00+01:00");
        assert_eq!(parsed("1d"), "2026-12-21T15:30:00+01:00");
        assert_eq!(parsed("09:15"), "2026-12-22T09:15:00+01:00");
        assert_eq!(parsed("2026-12-01"), "2026-12-01T00:00:00+01:00");
        assert_eq!(parsed("2026-12-01 08:05"), "2026-12-01T08:05:00+01:00");
        assert_eq!(parsed("2026-12-01T08:05:07"), "2026-12-01T08:05:07+01:00");
        assert_eq!(parsed("2026-12-01T07:00:00Z"), "2026-12-01T08:00:00+01:00");
        assert!(parse_time("soon", now()).is_err());
        assert!(parse_time("5w", now()).is_err());
    }

    fn stored(event: Event) -> Stored {
        Stored { id: 7, event }
    }

    fn stamp() -> Stamp {
        Stamp {
            wall_ms: now().timestamp_millis(),
            monotonic_ms: Some(1),
            boot_id: Some("b".into()),
        }
    }

    #[test]
    fn lines_show_local_time_kind_and_details() {
        let tz = FixedOffset::east_opt(3600).unwrap();
        let switch = stored(Event::project(stamp(), "swan-lake", Some(2)));
        assert_eq!(
            line(&switch, &tz),
            "2026-12-22 15:30:00  project       swan-lake (F2)"
        );
        let idle = stored(Event::idle_start(
            stamp(),
            std::time::Duration::from_secs(60),
        ));
        assert_eq!(
            line(&idle, &tz),
            "2026-12-22 15:29:00  idle-start    last input; reported 60s later"
        );
        assert_eq!(
            line(&stored(Event::new(Kind::Unlock, stamp())), &tz),
            "2026-12-22 15:30:00  unlock"
        );
        let mut other = Event::new(Kind::Lock, stamp()).with_data(json!({ "a": 1 }));
        other.kind = "agent".into();
        assert_eq!(
            line(&stored(other), &tz),
            r#"2026-12-22 15:30:00  agent         {"a":1}"#
        );
    }

    #[test]
    fn json_carries_every_field() {
        let tz = FixedOffset::east_opt(3600).unwrap();
        let value = json(&stored(Event::project(stamp(), "home", None)), &tz);
        assert_eq!(value["id"], 7);
        assert_eq!(value["time"], "2026-12-22T15:30:00+01:00");
        assert_eq!(value["kind"], "project");
        assert_eq!(value["project"], "home");
        assert_eq!(value["boot_id"], "b");
    }
}
