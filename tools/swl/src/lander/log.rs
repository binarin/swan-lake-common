//! The lander's log: one file per lander lifetime in the lander's `log/`
//! directory, `<start, UTC>-<pid>.log`, each line `<UTC time> [<tag>]
//! <text>`, the tag the name of the entry the line is about, or
//! [`LANDER_TAG`]. The lander's stdout and stderr go to the same file. Files
//! older than [`KEPT_FOR`] are removed when a lander starts.

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};

use crate::follow::display::LineSink;

/// The tag of a line about no entry.
pub(crate) const LANDER_TAG: &str = "lander";

/// How long a log is kept.
pub(crate) const KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 3600);

/// The seconds since the epoch, now.
pub(crate) fn now_secs() -> u64 {
    secs(SystemTime::now())
}

/// The seconds since the epoch at `t`.
pub(crate) fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The year, month and day of `days` since the epoch (the proleptic
/// Gregorian calendar).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The fields of the UTC time `secs` since the epoch.
fn utc(secs: u64) -> (i64, i64, i64, u64, u64, u64) {
    let (year, month, day) = civil((secs / 86_400) as i64);
    let s = secs % 86_400;
    (year, month, day, s / 3600, s % 3600 / 60, s % 60)
}

/// `2026-12-13T18:03:00Z`.
pub(crate) fn timestamp(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = utc(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// A new log's path in `logs`: `20261213T180300Z-<pid>.log`, by the time
/// `secs` and the pid of the process that makes it.
pub(crate) fn new_file(logs: &Path, secs: u64) -> PathBuf {
    let (y, mo, d, h, mi, s) = utc(secs);
    logs.join(format!(
        "{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z-{}.log",
        std::process::id()
    ))
}

/// The logs in `logs`, oldest first (by name, which starts with the time).
fn files(logs: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = fs::read_dir(logs)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "log"))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// The newest log in `logs`.
pub(crate) fn latest(logs: &Path) -> Option<PathBuf> {
    files(logs).pop()
}

/// Removes the logs in `logs` last written more than `kept_for` before
/// `now`; those it removed.
pub(crate) fn prune(logs: &Path, now: SystemTime, kept_for: Duration) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for f in files(logs) {
        let old = fs::metadata(&f)
            .and_then(|m| m.modified())
            .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > kept_for));
        if old && fs::remove_file(&f).is_ok() {
            removed.push(f);
        }
    }
    removed
}

/// A line's tag and text, `None` for a line that is not `<time> [<tag>]
/// <text>` (the lander's stderr).
pub(crate) fn parse(line: &str) -> Option<(&str, &str)> {
    let (_, rest) = line.split_once(' ')?;
    let rest = rest.strip_prefix('[')?;
    let (tag, text) = rest.split_once("] ")?;
    Some((tag, text))
}

/// The lines of `swl land --log`: the newest log whole without `name`;
/// with it, the lines about the entry `name` in every log, oldest first.
pub(crate) fn read(logs: &Path, name: Option<&str>) -> Result<Vec<String>> {
    let files = match name {
        None => latest(logs).into_iter().collect(),
        Some(_) => files(logs),
    };
    let mut out = Vec::new();
    for f in files {
        let text =
            fs::read_to_string(&f).with_context(|| format!("reading the log {}", f.display()))?;
        out.extend(
            text.lines()
                .filter(|l| name.is_none_or(|n| parse(l).is_some_and(|(tag, _)| tag == n)))
                .map(str::to_string),
        );
    }
    Ok(out)
}

/// A log open for appending, shared by the lander's threads.
#[derive(Debug, Clone)]
pub(crate) struct Log {
    file: Arc<Mutex<File>>,
}

impl Log {
    /// Opens the log at `path` for appending, made when missing.
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("opening the log {}", path.display()))?;
        Ok(Self {
            file: Arc::new(Mutex::new(file)),
        })
    }

    /// A line about the entry `tag` (or none), stamped with the time; its
    /// styles stripped.
    pub(crate) fn line(&self, tag: Option<&str>, text: &str) {
        let text = anstream::adapter::strip_str(text).to_string();
        let line = format!(
            "{} [{}] {text}\n",
            timestamp(now_secs()),
            tag.unwrap_or(LANDER_TAG)
        );
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = file.write_all(line.as_bytes());
    }

    /// The display's lines, logged.
    pub(crate) fn sink(&self) -> Box<dyn LineSink> {
        Box::new(self.clone())
    }
}

impl LineSink for Log {
    fn line(&mut self, item: Option<&str>, line: &str) {
        Log::line(self, item, line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::TempDir;

    #[test]
    fn times_are_utc_as_rfc3339() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(timestamp(1_797_184_980), "2026-12-13T18:03:00Z");
        let name = new_file(Path::new("/l"), 1_797_184_980);
        assert_eq!(
            name,
            Path::new(&format!("/l/20261213T180300Z-{}.log", std::process::id()))
        );
    }

    #[test]
    fn a_line_is_tagged_with_its_entry_and_read_back_by_it() {
        let tmp = TempDir::new("swl-lander-log").unwrap();
        let old = tmp.path().join("20261101T000000Z-1.log");
        let new = tmp.path().join("20261213T000000Z-2.log");
        let log = Log::open(&old).unwrap();
        log.line(Some("swan-lake#2"), "swl land: swan-lake#2: waits: CI");
        log.line(None, "\x1b[1mstarted\x1b[0m");
        let log = Log::open(&new).unwrap();
        log.line(Some("swan-lake#2"), "swl land: swan-lake#2: landed");
        log.line(Some("swan-lake#20"), "swl land: swan-lake#20: queued");
        let text = |lines: Vec<String>| {
            lines
                .iter()
                .map(|l| parse(l).map(|(t, x)| format!("[{t}] {x}")).unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            text(read(tmp.path(), Some("swan-lake#2")).unwrap()),
            [
                "[swan-lake#2] swl land: swan-lake#2: waits: CI",
                "[swan-lake#2] swl land: swan-lake#2: landed"
            ]
        );
        assert_eq!(
            text(read(tmp.path(), None).unwrap()),
            [
                "[swan-lake#2] swl land: swan-lake#2: landed",
                "[swan-lake#20] swl land: swan-lake#20: queued"
            ]
        );
        assert_eq!(
            text(
                fs::read_to_string(&old)
                    .unwrap()
                    .lines()
                    .map(String::from)
                    .collect()
            )[1],
            "[lander] started"
        );
        assert_eq!(parse("thread 'main' panicked"), None);
        // Thirty days after the last write, a log goes.
        let later = SystemTime::now() + KEPT_FOR + Duration::from_secs(60);
        assert_eq!(
            prune(tmp.path(), SystemTime::now(), KEPT_FOR),
            Vec::<PathBuf>::new()
        );
        assert_eq!(prune(tmp.path(), later, KEPT_FOR), [old, new]);
        assert_eq!(latest(tmp.path()), None);
    }
}
