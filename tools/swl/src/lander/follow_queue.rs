//! `swl land --follow` without `--foreground`: the lander's queue, live,
//! read from its files: on a terminal a table of the entries (and those that left the
//! queue since following began) redrawn in place, with the newest lines of
//! the lander's log under it; elsewhere the log's lines as they come. It
//! ends once the queue has no work and no run is in flight, with the table
//! as the summary; Ctrl-C only ends the view. A lander that is gone while
//! the queue has work is started again ([`client::ensure_running`]).

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

use anyhow::Result;

use crate::{
    config::Config,
    follow::{
        self,
        display::{self, Display, table_lines},
    },
    style::{self, Tone},
};

use super::{
    client,
    log::{self, now_secs},
    paths::Paths,
    queue::{self, Queue},
};

/// How often a lander that is gone is started again.
const ENSURE_PERIOD: Duration = Duration::from_secs(5);

/// `swl land --follow`, after queueing `followed` (none: the whole queue);
/// the exit status of the entries followed, as `swl land --foreground`'s
/// ([`follow::exit_code`]).
pub(crate) fn run(config: &Config, paths: &Paths, followed: &[String]) -> Result<ExitCode> {
    let began = now_secs();
    let mut display = Display::stdout("swl land");
    let mut tail = Tail::at_end(&paths.logs());
    let mut ensured = Instant::now();
    let pause = match display.live() {
        true => display::TICK,
        false => Duration::from_secs(1),
    };
    display.begin("following the lander's queue (Ctrl-C ends the view, not the landings)");
    loop {
        let q = queue::read(paths)?;
        if ensured.elapsed() >= ENSURE_PERIOD {
            client::ensure_running(config);
            ensured = Instant::now();
        }
        display.log(&tail.lines());
        let rows = q.rows(now_secs(), Some(began));
        // A run in flight that no lander runs any more was a killed one's.
        let running = q.running.is_some() && paths.lander_runs();
        if !q.has_work() && !running {
            let header = match rows.is_empty() {
                true => "the lander's queue is empty".to_string(),
                false => "the lander's queue has no work:".to_string(),
            };
            display.finish_with(&header, &table_lines(&rows, None, true));
            return Ok(ExitCode::from(exit_code(&q, followed, began)));
        }
        let cols = display::terminal_size().map(|(_, cols)| cols);
        let header = style::line("swl land", Tone::Plain, heading(&q));
        let doing = match &q.running {
            Some(name) => format!("running {name}"),
            None => "waiting".to_string(),
        };
        display.screen(
            &header,
            &table_lines(&rows, cols, style::stdout_colored()),
            &doing,
        );
        std::thread::sleep(pause);
    }
}

/// `the lander's queue: 2 live, 1 parked`.
fn heading(q: &Queue) -> String {
    let live = q.entries.iter().filter(|e| e.state.live()).count();
    let parked = q.entries.len() - live;
    let mut text = format!("the lander's queue: {live} live");
    if parked > 0 {
        text.push_str(&format!(", {parked} parked"));
    }
    if q.bump.is_some() {
        text.push_str(", then swl bump");
    }
    text
}

/// The exit status of the entries `followed` (none: every entry in `q`,
/// and those that left it since `began`): as [`follow::exit_code`] takes
/// their states, an entry that left the queue landed.
fn exit_code(q: &Queue, followed: &[String], began: u64) -> u8 {
    let left = q.finished.iter().filter(|f| f.at >= began);
    let states: Vec<follow::State> = match followed.is_empty() {
        true => q
            .entries
            .iter()
            .map(|e| e.state.follow_state())
            .chain(left.map(|_| follow::State::Landed))
            .collect(),
        false => followed
            .iter()
            .filter_map(|name| match q.find(name) {
                Some(i) => Some(q.entries[i].state.follow_state()),
                None => q
                    .finished
                    .iter()
                    .any(|f| f.name == *name)
                    .then_some(follow::State::Landed),
            })
            .collect(),
    };
    follow::exit_code(&states)
}

/// The lander's log, read as it grows: the newest file, from where the
/// view began; then the next one, once a new lander writes one.
struct Tail {
    logs: PathBuf,
    file: Option<PathBuf>,
    offset: u64,
    /// The end of the last read, before its line ended.
    partial: String,
}

impl Tail {
    /// At the end of the newest log in `logs`.
    fn at_end(logs: &Path) -> Self {
        let file = log::latest(logs);
        let offset = file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map_or(0, |m| m.len());
        Self {
            logs: logs.to_path_buf(),
            file,
            offset,
            partial: String::new(),
        }
    }

    /// The lines written since the last call: `[<entry>] <text>`, or the
    /// text of a line about no entry.
    fn lines(&mut self) -> Vec<String> {
        let mut raw = self.read();
        let newest = log::latest(&self.logs);
        if newest != self.file {
            self.file = newest;
            self.offset = 0;
            self.partial.clear();
            raw.extend(self.read());
        }
        raw.into_iter()
            .map(|l| match log::parse(&l) {
                Some((log::LANDER_TAG, text)) => text.to_string(),
                Some((tag, text)) => format!("[{tag}] {text}"),
                None => l,
            })
            .collect()
    }

    /// The whole lines added to the current file.
    fn read(&mut self) -> Vec<String> {
        let Some(path) = &self.file else {
            return Vec::new();
        };
        let mut text = String::new();
        let read = File::open(path).and_then(|mut f| {
            f.seek(SeekFrom::Start(self.offset))?;
            f.read_to_string(&mut text)
        });
        let Ok(n) = read else {
            return Vec::new();
        };
        self.offset += n as u64;
        let text = std::mem::take(&mut self.partial) + &text;
        let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        self.partial = lines.pop().unwrap_or_default();
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        follow::Item,
        lander::queue::{EntryState, Stopper},
        tempdir::TempDir,
    };

    #[test]
    fn the_tail_reads_whole_lines_and_moves_to_a_new_log() {
        let tmp = TempDir::new("swl-lander-tail").unwrap();
        let first = tmp.path().join("20261213T000000Z-1.log");
        std::fs::write(&first, "before\n").unwrap();
        let mut tail = Tail::at_end(tmp.path());
        assert_eq!(tail.lines(), Vec::<String>::new());
        let log = log::Log::open(&first).unwrap();
        log.line(Some("swan-lake#2"), "swl land: swan-lake#2: waits: CI");
        log.line(None, "the queue is drained");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&first)
            .and_then(|mut f| std::io::Write::write_all(&mut f, b"half"))
            .unwrap();
        assert_eq!(
            tail.lines(),
            [
                "[swan-lake#2] swl land: swan-lake#2: waits: CI",
                "the queue is drained"
            ]
        );
        std::fs::write(tmp.path().join("20261213T010000Z-2.log"), "panicked\n").unwrap();
        assert_eq!(tail.lines(), ["panicked"]);
    }

    #[test]
    fn the_exit_status_is_the_followed_entries_most_actionable_stop() {
        let mut q = Queue::default();
        q.enqueue(
            &[Item::mr("swan-lake#1", None), Item::mr("swan-lake#2", None)],
            10,
        );
        q.entries[0].state = EntryState::Stopped {
            waits: Stopper::Anyone,
            reason: "rebase it".into(),
        };
        q.entries.remove(1);
        q.finish("swan-lake#2", "landed", "", Some(10), 20);
        assert_eq!(exit_code(&q, &[], 5), 4);
        assert_eq!(exit_code(&q, &["swan-lake#2".into()], 5), 0);
        assert_eq!(exit_code(&q, &["swan-lake#1".into()], 5), 4);
        q.entries[0].state = EntryState::Failed { error: "x".into() };
        assert_eq!(exit_code(&q, &[], 5), 2);
        assert_eq!(heading(&q), "the lander's queue: 0 live, 1 parked");
    }
}
