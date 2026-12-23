//! The transcriber daemon: takes stopped recordings from the queue, has
//! whisper transcribe them into the transcript queue, then removes them
//! unless their kept audio still has to be stored (README.md,
//! "Transcriber").

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset, TimeDelta};

use crate::audio::{Chunk, Chunker, Decoder, wav};
use crate::commands::Ctx;
use crate::queue::{Meta, State};
use crate::store::seal_if_kept;
use crate::transcript::{FORMAT_VERSION, Output, Transcript, label};
use crate::whisper::{self, Whisper, language_param};

const POLL: Duration = Duration::from_secs(5);
const CHUNK_FILE: &str = ".chunk.wav";

/// Unkept audio that has no transcript this long after the recording ended
/// is deleted.
pub fn give_up_after() -> TimeDelta {
    TimeDelta::hours(24)
}

/// The wait before the next attempt, after `failures` failed ones: a
/// minute, doubling up to half an hour.
pub fn backoff(failures: u32) -> TimeDelta {
    let minutes = 1i64 << failures.saturating_sub(1).min(5);
    TimeDelta::minutes(minutes.min(30))
}

/// Failures of one recording, transcription or storing its kept audio.
/// Kept in memory: a restart tries again at once.
#[derive(Debug, Clone, Default)]
pub struct Retry {
    failures: u32,
    next_at: Option<DateTime<FixedOffset>>,
    notified: bool,
}

impl Retry {
    fn due(&self, now: DateTime<FixedOffset>) -> bool {
        self.next_at.is_none_or(|at| now >= at)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Wait,
    Transcribe,
    /// Store kept audio if needed, then remove the entry.
    Finish,
    /// Delete the entry without a transcript.
    Expire,
}

/// Whether the transcriber may remove a recording it is done with: not
/// while its keep flag is set and its audio is not stored yet.
pub fn may_remove(meta: &Meta) -> bool {
    !(meta.keep && meta.kept.is_none())
}

/// What to do with a recording now; `grace` is how long a stopped one is
/// left alone before it is transcribed.
pub fn next_action(
    meta: &Meta,
    retry: Option<&Retry>,
    now: DateTime<FixedOffset>,
    grace: TimeDelta,
) -> Action {
    let due = retry.is_none_or(|r| r.due(now));
    match meta.state {
        State::Recording | State::Processing => Action::Wait,
        State::Transcribed if due => Action::Finish,
        State::Transcribed => Action::Wait,
        State::Queued => {
            let expired = meta.ended_at.is_some_and(|e| now - e >= give_up_after());
            let in_grace = meta.transcribe_after(grace).is_some_and(|at| now < at);
            if expired && may_remove(meta) {
                Action::Expire
            } else if due && !in_grace {
                Action::Transcribe
            } else {
                Action::Wait
            }
        }
    }
}

fn describe(meta: &Meta) -> String {
    match &meta.project {
        Some(p) => format!("{} ({p})", meta.id),
        None => meta.id.clone(),
    }
}

/// Shows a desktop notification: summary, body.
pub type Notify = Box<dyn Fn(&str, &str)>;
pub type Clock = Box<dyn Fn() -> DateTime<FixedOffset>>;

pub struct Transcriber {
    pub ctx: Ctx,
    pub whisper: Box<dyn Whisper>,
    pub decoder: Box<dyn Decoder>,
    pub output: Output,
    pub notify: Notify,
    pub clock: Clock,
    retries: HashMap<String, Retry>,
}

impl Transcriber {
    pub fn new(
        ctx: Ctx,
        whisper: Box<dyn Whisper>,
        decoder: Box<dyn Decoder>,
        output: Output,
        notify: Notify,
        clock: Clock,
    ) -> Self {
        Self {
            ctx,
            whisper,
            decoder,
            output,
            notify,
            clock,
            retries: HashMap::new(),
        }
    }

    pub fn run(&mut self) -> Result<()> {
        self.reclaim()?;
        let mut last_error = None;
        loop {
            match self.tick() {
                Ok(()) => last_error = None,
                Err(e) => {
                    let message = format!("{e:#}");
                    log::error!("{message}");
                    if last_error.as_ref() != Some(&message) {
                        (self.notify)("Meeting transcriber", &message);
                    }
                    last_error = Some(message);
                }
            }
            std::thread::sleep(POLL);
        }
    }

    /// Puts recordings left `processing` by an earlier run back in the
    /// queue.
    pub fn reclaim(&self) -> Result<()> {
        let queue = &self.ctx.queue;
        let lock = queue.lock()?;
        for mut meta in queue.list()? {
            if meta.state == State::Processing {
                log::info!("{} was left processing; queueing it again", meta.id);
                meta.state = State::Queued;
                queue.write(&lock, &meta)?;
            }
        }
        Ok(())
    }

    /// Does what is due, oldest recording first.
    pub fn tick(&mut self) -> Result<()> {
        let metas = {
            let _lock = self.ctx.queue.lock()?;
            self.ctx.queue.list()?
        };
        self.retries
            .retain(|id, _| metas.iter().any(|m| &m.id == id));
        let grace = self.ctx.config.transcriber.grace();
        for meta in metas {
            match next_action(&meta, self.retries.get(&meta.id), (self.clock)(), grace) {
                Action::Wait => {}
                Action::Transcribe => self.transcribe(&meta.id)?,
                Action::Finish => self.finish(&meta.id)?,
                Action::Expire => self.expire(&meta.id)?,
            }
        }
        Ok(())
    }

    fn failed(&mut self, meta: &Meta, summary: &str, error: anyhow::Error) {
        let now = (self.clock)();
        let retry = self.retries.entry(meta.id.clone()).or_default();
        retry.failures += 1;
        let wait = backoff(retry.failures);
        retry.next_at = Some(now + wait);
        log::warn!(
            "{} failed {} time(s), next try in {} min: {error:#}",
            meta.id,
            retry.failures,
            wait.num_minutes()
        );
        if !retry.notified {
            retry.notified = true;
            let body = format!("{}: {error:#}\nRetrying.", describe(meta));
            (self.notify)(summary, &body);
        }
    }

    fn transcribe(&mut self, id: &str) -> Result<()> {
        let queue = &self.ctx.queue;
        let meta = {
            let lock = queue.lock()?;
            let mut meta = queue.read(id)?;
            if meta.state != State::Queued {
                return Ok(());
            }
            meta.state = State::Processing;
            queue.write(&lock, &meta)?;
            meta
        };
        log::info!("transcribing {}", describe(&meta));
        let result = self.transcript(&meta).and_then(|t| self.output.write(&t));
        let _ = fs::remove_file(queue.dir(id).join(CHUNK_FILE));
        let lock = queue.lock()?;
        let mut current = queue.read(id)?;
        match result {
            Ok(path) => {
                log::info!("transcribed {id} into {}", path.display());
                current.state = State::Transcribed;
                queue.write(&lock, &current)?;
                drop(lock);
                if self.retries.remove(id).is_some_and(|r| r.notified) {
                    (self.notify)(
                        "Meeting transcribed",
                        &format!("{}: {}", describe(&meta), path.display()),
                    );
                }
                self.finish(id)
            }
            Err(e) => {
                current.state = State::Queued;
                queue.write(&lock, &current)?;
                drop(lock);
                self.failed(&meta, "Meeting not transcribed yet", e);
                Ok(())
            }
        }
    }

    fn transcript(&self, meta: &Meta) -> Result<Transcript> {
        let settings = &self.ctx.config.transcriber;
        let languages = settings.languages_of(meta.project.as_deref()).to_vec();
        let language = language_param(&languages);
        let chunk_path = self.ctx.queue.dir(&meta.id).join(CHUNK_FILE);
        let send = |chunk: &Chunk| -> Result<(f64, Vec<whisper::Segment>)> {
            fs::write(&chunk_path, wav(&chunk.samples))
                .with_context(|| format!("writing {}", chunk_path.display()))?;
            let segments = self
                .whisper
                .transcribe(&chunk_path, language)
                .with_context(|| format!("transcribing from {:.0} s", chunk.offset))?;
            Ok((chunk.offset, segments))
        };
        let mut chunker = Chunker::new(settings.chunk_secs);
        let mut answers = Vec::new();
        self.decoder
            .decode(&self.ctx.queue.audio_path(meta), &mut |samples| {
                for chunk in chunker.push(samples) {
                    answers.push(send(&chunk)?);
                }
                Ok(())
            })?;
        let (tail, levels) = chunker.finish();
        if let Some(chunk) = tail {
            answers.push(send(&chunk)?);
        }
        let segments = answers
            .iter()
            .flat_map(|(offset, segments)| label(segments, *offset, &levels))
            .collect();
        Ok(Transcript {
            version: FORMAT_VERSION,
            id: meta.id.clone(),
            project: meta.project.clone(),
            started_at: meta.started_at,
            ended_at: meta.ended_at,
            languages,
            model: settings.model.clone(),
            transcribed_at: (self.clock)(),
            segments,
        })
    }

    /// Removes a transcribed recording, storing its audio first if it is
    /// to be kept. The keep flag is read now: it may have changed since
    /// the transcription started.
    fn finish(&mut self, id: &str) -> Result<()> {
        let ctx = &self.ctx;
        let meta = {
            let _lock = ctx.queue.lock()?;
            ctx.queue.read(id)?
        };
        if meta.state != State::Transcribed {
            return Ok(());
        }
        if !may_remove(&meta)
            && let Err(e) = seal_if_kept(&ctx.queue, &ctx.store, ctx.sealer.as_ref(), id)
        {
            self.failed(&meta, "Kept audio not stored", e);
            return Ok(());
        }
        let lock = ctx.queue.lock()?;
        let meta = ctx.queue.read(id)?;
        if meta.state == State::Transcribed && may_remove(&meta) {
            ctx.queue.remove(&lock, id)?;
            self.retries.remove(id);
        }
        Ok(())
    }

    fn expire(&mut self, id: &str) -> Result<()> {
        let queue = &self.ctx.queue;
        let lock = queue.lock()?;
        let meta = queue.read(id)?;
        if meta.state != State::Queued || !may_remove(&meta) {
            return Ok(());
        }
        queue.remove(&lock, id)?;
        drop(lock);
        self.retries.remove(id);
        let audio = match &meta.kept {
            Some(path) => format!("The kept audio stays in {}.", path.display()),
            None => "Its audio is deleted.".into(),
        };
        log::warn!("gave up on {id}: {audio}");
        (self.notify)(
            "Meeting transcription given up",
            &format!(
                "{}: no transcript {} h after the end. {audio}",
                describe(&meta),
                give_up_after().num_hours()
            ),
        );
        Ok(())
    }
}

/// The transcript queue from the config, else the default.
pub fn output_dir(configured: Option<&PathBuf>) -> Result<PathBuf> {
    match configured {
        Some(dir) => Ok(dir.clone()),
        None => Output::default_dir(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::tests::stereo;
    use crate::commands::Units;
    use crate::config::Config;
    use crate::queue::Queue;
    use crate::queue::tests::{TempDir, at};
    use crate::store::{Sealer, Store, set_keep};
    use crate::transcript::{JSON_FILE, Speaker};
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use std::rc::Rc;

    struct NoUnits;

    impl Units for NoUnits {
        fn start(&self, _: &str) -> Result<()> {
            unreachable!()
        }
        fn stop(&self, _: &str) -> Result<()> {
            unreachable!()
        }
    }

    struct FakeSealer(Rc<Cell<bool>>);

    impl Sealer for FakeSealer {
        fn seal(&self, src: &Path, dst: &Path) -> Result<()> {
            if self.0.get() {
                anyhow::bail!("no YubiKey plugin");
            }
            fs::copy(src, dst)?;
            Ok(())
        }
    }

    /// Two seconds of me, then two of them.
    struct FakeDecoder;

    impl Decoder for FakeDecoder {
        fn decode(&self, path: &Path, sink: &mut dyn FnMut(&[i16]) -> Result<()>) -> Result<()> {
            assert!(path.exists());
            sink(&stereo(2.0, 8000, 0))?;
            sink(&stereo(2.0, 300, 6000))
        }
    }

    type Hook = Box<dyn Fn()>;

    #[derive(Default)]
    struct WhisperState {
        failures_left: Cell<u32>,
        calls: Cell<u32>,
        languages: RefCell<Vec<String>>,
        during: RefCell<Option<Hook>>,
    }

    struct FakeWhisper(Rc<WhisperState>);

    impl Whisper for FakeWhisper {
        fn transcribe(&self, wav: &Path, language: &str) -> Result<Vec<whisper::Segment>> {
            let s = &self.0;
            s.calls.set(s.calls.get() + 1);
            s.languages.borrow_mut().push(language.into());
            assert!(fs::read(wav)?.starts_with(b"RIFF"));
            if let Some(during) = s.during.borrow().as_ref() {
                during();
            }
            if s.failures_left.get() > 0 {
                s.failures_left.set(s.failures_left.get() - 1);
                anyhow::bail!("503 loading model");
            }
            let seg = |start, end, text: &str| whisper::Segment {
                start,
                end,
                text: text.into(),
            };
            Ok(vec![
                seg(0.1, 1.9, " Hello from me."),
                seg(2.1, 3.9, " Hello from them."),
            ])
        }
    }

    struct Fixture {
        tmp: TempDir,
        t: Transcriber,
        whisper: Rc<WhisperState>,
        seal_fails: Rc<Cell<bool>>,
        notes: Rc<RefCell<Vec<String>>>,
        now: Rc<Cell<DateTime<FixedOffset>>>,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = TempDir::new();
            let mut config = Config::default();
            config
                .transcriber
                .project_languages
                .insert("work".into(), vec!["ru".into(), "en".into()]);
            let seal_fails = Rc::new(Cell::new(false));
            let ctx = Ctx {
                queue: Queue::new(tmp.0.join("run")),
                store: Store {
                    dir: tmp.0.join("store"),
                },
                config,
                units: Box::new(NoUnits),
                sealer: Box::new(FakeSealer(Rc::clone(&seal_fails))),
            };
            let whisper = Rc::new(WhisperState::default());
            let notes = Rc::new(RefCell::new(Vec::new()));
            // Past the grace period of a recording that ended at 15:00.
            let now = Rc::new(Cell::new(at("2026-12-22T15:05:00Z")));
            let t = Transcriber::new(
                ctx,
                Box::new(FakeWhisper(Rc::clone(&whisper))),
                Box::new(FakeDecoder),
                Output {
                    dir: tmp.0.join("transcripts"),
                },
                Box::new({
                    let notes = Rc::clone(&notes);
                    move |summary: &str, _: &str| notes.borrow_mut().push(summary.into())
                }),
                Box::new({
                    let now = Rc::clone(&now);
                    move || now.get()
                }),
            );
            Self {
                tmp,
                t,
                whisper,
                seal_fails,
                notes,
                now,
            }
        }

        fn queue(&self) -> &Queue {
            &self.t.ctx.queue
        }

        /// A stopped recording, ended at 15:00.
        fn recording(&self, project: Option<&str>, keep: bool) -> String {
            let q = self.queue();
            let lock = q.lock().unwrap();
            let meta = q
                .create(
                    &lock,
                    project.map(Into::into),
                    at("2026-12-22T14:00:00Z"),
                    keep,
                    48000,
                )
                .unwrap();
            fs::write(q.audio_path(&meta), b"flac").unwrap();
            q.finish(&lock, &meta.id, at("2026-12-22T15:00:00Z"))
                .unwrap();
            meta.id
        }

        fn transcript(&self, id: &str) -> Option<Transcript> {
            let path = self.tmp.0.join("transcripts").join(id).join(JSON_FILE);
            let text = fs::read_to_string(path).ok()?;
            Some(serde_json::from_str(&text).unwrap())
        }

        fn later(&self, minutes: i64) {
            self.now.set(self.now.get() + TimeDelta::minutes(minutes));
        }
    }

    fn meta(state: State, keep: bool, kept: bool) -> Meta {
        Meta {
            version: 1,
            id: "a".into(),
            project: None,
            started_at: at("2026-12-22T14:00:00Z"),
            ended_at: Some(at("2026-12-22T15:00:00Z")),
            state,
            keep,
            audio: "audio.flac".into(),
            sample_rate: 48000,
            channels: vec!["me".into(), "them".into()],
            mic: None,
            monitor: None,
            kept: kept.then(|| "/store/a.flac.age".into()),
        }
    }

    #[test]
    fn actions_by_state_retry_and_age() {
        use Action::*;
        let in_grace = at("2026-12-22T15:04:59Z");
        let soon = at("2026-12-22T15:06:00Z");
        let next_day = at("2026-12-23T15:00:00Z");
        let waiting = Retry {
            failures: 1,
            next_at: Some(at("2026-12-22T15:30:00Z")),
            notified: true,
        };
        let cases = [
            (meta(State::Recording, false, false), None, next_day, Wait),
            (meta(State::Processing, false, false), None, soon, Wait),
            (meta(State::Queued, false, false), None, in_grace, Wait),
            (meta(State::Queued, false, false), None, soon, Transcribe),
            (
                meta(State::Transcribed, true, false),
                None,
                in_grace,
                Finish,
            ),
            (
                meta(State::Queued, false, false),
                Some(&waiting),
                soon,
                Wait,
            ),
            (meta(State::Queued, false, false), None, next_day, Expire),
            (meta(State::Queued, true, true), None, next_day, Expire),
            // Never delete audio that is to be kept and not stored yet.
            (meta(State::Queued, true, false), None, next_day, Transcribe),
            (meta(State::Transcribed, true, false), None, soon, Finish),
            (
                meta(State::Transcribed, true, false),
                Some(&waiting),
                soon,
                Wait,
            ),
        ];
        for (meta, retry, now, want) in cases {
            let got = next_action(&meta, retry, now, TimeDelta::minutes(5));
            assert_eq!(got, want, "{meta:?} {retry:?} {now}");
        }
    }

    #[test]
    fn a_stopped_recording_waits_out_the_grace_period() {
        let mut f = Fixture::new();
        f.now.set(at("2026-12-22T15:00:00Z"));
        let id = f.recording(None, false);
        f.t.tick().unwrap();
        f.later(4);
        f.t.tick().unwrap();
        assert_eq!(f.whisper.calls.get(), 0);
        assert_eq!(f.queue().read(&id).unwrap().state, State::Queued);

        let (queue, store) = (f.queue().clone(), f.t.ctx.store.clone());
        set_keep(&queue, &store, &queue.lock().unwrap(), &id, true).unwrap();
        f.later(1);
        f.t.tick().unwrap();
        assert!(f.transcript(&id).is_some());
        assert!(
            f.t.ctx.store.audio_path(&id).exists(),
            "kept during the wait"
        );
        assert!(!f.queue().dir(&id).exists());
    }

    #[test]
    fn backoff_doubles_up_to_half_an_hour() {
        let minutes: Vec<i64> = (1..=8).map(|n| backoff(n).num_minutes()).collect();
        assert_eq!(minutes, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn an_unkept_recording_becomes_a_labelled_transcript_and_goes() {
        let mut f = Fixture::new();
        let id = f.recording(Some("home"), false);
        f.t.tick().unwrap();
        let t = f.transcript(&id).expect("transcript");
        assert_eq!(t.project.as_deref(), Some("home"));
        assert_eq!(t.languages, ["en"]);
        let speakers: Vec<Speaker> = t.segments.iter().map(|s| s.speaker).collect();
        assert_eq!(speakers, [Speaker::Me, Speaker::Them]);
        assert!(!f.queue().dir(&id).exists());
        assert!(f.notes.borrow().is_empty());
        assert_eq!(*f.whisper.languages.borrow(), ["en"]);
    }

    #[test]
    fn several_project_languages_leave_detection_to_whisper() {
        let mut f = Fixture::new();
        let id = f.recording(Some("work"), false);
        f.t.tick().unwrap();
        assert_eq!(f.transcript(&id).unwrap().languages, ["ru", "en"]);
        assert_eq!(*f.whisper.languages.borrow(), ["auto"]);
    }

    #[test]
    fn failures_are_retried_with_backoff_and_notified_once() {
        let mut f = Fixture::new();
        let id = f.recording(None, false);
        f.whisper.failures_left.set(2);
        f.t.tick().unwrap();
        assert_eq!(f.queue().read(&id).unwrap().state, State::Queued);
        assert!(!f.queue().dir(&id).join(CHUNK_FILE).exists());
        f.t.tick().unwrap();
        assert_eq!(f.whisper.calls.get(), 1, "waits for the backoff");
        f.later(1);
        f.t.tick().unwrap();
        assert_eq!(f.whisper.calls.get(), 2);
        f.later(1);
        f.t.tick().unwrap();
        assert_eq!(f.whisper.calls.get(), 2, "the second wait is longer");
        f.later(1);
        f.t.tick().unwrap();
        assert!(f.transcript(&id).is_some());
        assert!(!f.queue().dir(&id).exists());
        assert_eq!(
            *f.notes.borrow(),
            ["Meeting not transcribed yet", "Meeting transcribed"]
        );
    }

    #[test]
    fn unkept_audio_is_deleted_a_day_after_the_end() {
        let mut f = Fixture::new();
        let unkept = f.recording(None, false);
        let stored = f.recording(None, true);
        {
            let q = f.queue();
            let lock = q.lock().unwrap();
            let mut meta = q.read(&stored).unwrap();
            meta.kept = Some("/store/x.flac.age".into());
            q.write(&lock, &meta).unwrap();
        }
        let unstored = f.recording(None, true);
        f.whisper.failures_left.set(u32::MAX);
        f.t.tick().unwrap();
        f.later(23 * 60);
        f.t.tick().unwrap();
        assert!(f.queue().dir(&unkept).exists());
        f.later(60);
        f.t.tick().unwrap();
        assert!(!f.queue().dir(&unkept).exists());
        assert!(!f.queue().dir(&stored).exists());
        assert!(f.queue().dir(&unstored).exists());
        assert_eq!(
            f.notes
                .borrow()
                .iter()
                .filter(|n| *n == "Meeting transcription given up")
                .count(),
            2
        );
    }

    #[test]
    fn the_keep_flag_is_read_when_done() {
        let mut f = Fixture::new();
        let id = f.recording(None, false);
        let (queue, store, during_id) = (f.queue().clone(), f.t.ctx.store.clone(), id.clone());
        *f.whisper.during.borrow_mut() = Some(Box::new(move || {
            let lock = queue.lock().unwrap();
            assert_eq!(queue.read(&during_id).unwrap().state, State::Processing);
            set_keep(&queue, &store, &lock, &during_id, true).unwrap();
        }));
        f.t.tick().unwrap();
        assert!(f.transcript(&id).is_some());
        assert!(f.t.ctx.store.audio_path(&id).exists(), "stored on finish");
        assert!(!f.queue().dir(&id).exists());
    }

    #[test]
    fn a_kept_recording_stays_until_its_audio_is_stored() {
        let mut f = Fixture::new();
        let id = f.recording(None, true);
        f.seal_fails.set(true);
        f.t.tick().unwrap();
        assert!(f.transcript(&id).is_some());
        assert_eq!(f.queue().read(&id).unwrap().state, State::Transcribed);
        f.later(24 * 60);
        f.t.tick().unwrap();
        assert!(f.queue().dir(&id).exists());
        assert_eq!(*f.notes.borrow(), ["Kept audio not stored"]);

        f.seal_fails.set(false);
        f.later(60);
        f.t.tick().unwrap();
        assert!(!f.queue().dir(&id).exists());
        assert!(f.t.ctx.store.audio_path(&id).exists());
        assert_eq!(f.whisper.calls.get(), 1, "transcribed once");
    }

    #[test]
    fn a_restart_requeues_what_was_processing() {
        let f = Fixture::new();
        let id = f.recording(None, false);
        {
            let q = f.queue();
            let lock = q.lock().unwrap();
            let mut meta = q.read(&id).unwrap();
            meta.state = State::Processing;
            q.write(&lock, &meta).unwrap();
        }
        f.t.reclaim().unwrap();
        assert_eq!(f.queue().read(&id).unwrap().state, State::Queued);
    }
}
