//! Events and the clock readings they carry.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// The kinds this program records. The log stores a kind as text, so later
/// sources can add kinds without a schema change, and `events` shows kinds
/// it does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Kind {
    /// Last input before an idle stretch, dated back by the idle threshold.
    IdleStart,
    /// First input after an idle stretch.
    IdleEnd,
    /// The screen locker holds the lock.
    Lock,
    /// The screen locker exited.
    Unlock,
    Suspend,
    Resume,
    #[value(skip)]
    Project,
    #[value(skip)]
    TrackerStart,
    #[value(skip)]
    TrackerStop,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::IdleStart => "idle-start",
            Kind::IdleEnd => "idle-end",
            Kind::Lock => "lock",
            Kind::Unlock => "unlock",
            Kind::Suspend => "suspend",
            Kind::Resume => "resume",
            Kind::Project => "project",
            Kind::TrackerStart => "tracker-start",
            Kind::TrackerStop => "tracker-stop",
        }
    }
}

/// The clocks at one moment. The monotonic clock stops during suspend, so
/// within one boot the difference between wall-clock and monotonic gaps is
/// the time spent suspended.
#[derive(Debug, Clone, PartialEq)]
pub struct Stamp {
    pub wall_ms: i64,
    pub monotonic_ms: Option<i64>,
    pub boot_id: Option<String>,
}

impl Stamp {
    pub fn now() -> Stamp {
        let wall_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        Stamp {
            wall_ms,
            monotonic_ms: monotonic_ms(),
            boot_id: std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .ok()
                .map(|id| id.trim().to_string()),
        }
    }
}

fn monotonic_ms() -> Option<i64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime only writes the timespec it is given.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (rc == 0).then(|| ts.tv_sec * 1000 + ts.tv_nsec / 1_000_000)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// When it happened, in Unix milliseconds.
    pub ts_ms: i64,
    /// When it was written; later than `ts_ms` for an idle start.
    pub recorded_ms: i64,
    pub kind: String,
    pub project: Option<String>,
    /// Kind-specific details, a JSON object.
    pub data: Option<Value>,
    pub boot_id: Option<String>,
    /// CLOCK_MONOTONIC at `ts_ms`.
    pub monotonic_ms: Option<i64>,
}

impl Event {
    pub fn new(kind: Kind, stamp: Stamp) -> Event {
        Event {
            ts_ms: stamp.wall_ms,
            recorded_ms: stamp.wall_ms,
            kind: kind.as_str().to_string(),
            project: None,
            data: None,
            boot_id: stamp.boot_id,
            monotonic_ms: stamp.monotonic_ms,
        }
    }

    /// An idle start reported after `idle_for` without input: it is dated
    /// at the last input.
    pub fn idle_start(stamp: Stamp, idle_for: Duration) -> Event {
        let back = idle_for.as_millis() as i64;
        let mut event = Event::new(Kind::IdleStart, stamp);
        event.ts_ms -= back;
        event.monotonic_ms = event.monotonic_ms.map(|m| m - back);
        event.data = Some(json!({ "idle_for_ms": back }));
        event
    }

    pub fn project(stamp: Stamp, name: &str, key: Option<u8>) -> Event {
        let mut event = Event::new(Kind::Project, stamp);
        event.project = Some(name.to_string());
        event.data = key.map(|key| json!({ "key": key }));
        event
    }

    pub fn with_data(mut self, data: Value) -> Event {
        self.data = Some(data);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp() -> Stamp {
        Stamp {
            wall_ms: 1_800_000_000_000,
            monotonic_ms: Some(500_000),
            boot_id: Some("b".into()),
        }
    }

    #[test]
    fn idle_start_is_dated_at_the_last_input() {
        let event = Event::idle_start(stamp(), Duration::from_secs(60));
        assert_eq!(event.kind, "idle-start");
        assert_eq!(event.ts_ms, 1_800_000_000_000 - 60_000);
        assert_eq!(event.recorded_ms, 1_800_000_000_000);
        assert_eq!(event.monotonic_ms, Some(440_000));
        assert_eq!(event.data, Some(json!({ "idle_for_ms": 60_000 })));
    }

    #[test]
    fn other_events_are_dated_when_recorded() {
        let event = Event::new(Kind::Unlock, stamp());
        assert_eq!(event.ts_ms, event.recorded_ms);
        assert_eq!(event.kind, "unlock");
        assert_eq!(event.monotonic_ms, Some(500_000));
        let event = Event::project(stamp(), "swan-lake", Some(2));
        assert_eq!(event.project.as_deref(), Some("swan-lake"));
        assert_eq!(event.data, Some(json!({ "key": 2 })));
    }

    #[test]
    fn the_clocks_are_read() {
        let now = Stamp::now();
        assert!(now.wall_ms > 1_700_000_000_000);
        assert!(now.monotonic_ms.is_some_and(|m| m > 0));
    }
}
