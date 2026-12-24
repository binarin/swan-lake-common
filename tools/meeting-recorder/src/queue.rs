//! The recordings on tmpfs: a directory per recording holding its audio and
//! `meta.json`, the format the transcriber reads (README.md, "Queue").
//! Every change goes through [`Queue::lock`]; readers rely on files being
//! replaced by rename.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, FixedOffset, TimeDelta};
use serde::{Deserialize, Serialize};

pub const FORMAT_VERSION: u32 = 1;
pub const AUDIO_FILE: &str = "audio.flac";
pub const META_FILE: &str = "meta.json";
/// What each channel of the audio file holds, in order.
pub const CHANNELS: [&str; 2] = ["me", "them"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Recording,
    Queued,
    /// Set by the transcriber while it works on the recording.
    Processing,
    /// Transcribed; the entry stays only until its kept audio is stored.
    Transcribed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    /// The PipeWire node captured.
    pub node: String,
    #[serde(default)]
    pub echo_cancel: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    pub version: u32,
    pub id: String,
    /// niri-desk's project at the start; null when niri-desk did not answer.
    pub project: Option<String>,
    pub started_at: DateTime<FixedOffset>,
    pub ended_at: Option<DateTime<FixedOffset>>,
    pub state: State,
    pub keep: bool,
    /// File name in the recording's directory.
    pub audio: String,
    pub sample_rate: u32,
    pub channels: Vec<String>,
    /// Filled in once capture is set up.
    #[serde(default)]
    pub mic: Option<Source>,
    #[serde(default)]
    pub monitor: Option<Source>,
    /// The encrypted copy, once written.
    #[serde(default)]
    pub kept: Option<PathBuf>,
}

impl Meta {
    /// Stopped and still in the queue: the keep flag may still change.
    pub fn is_pending(&self) -> bool {
        matches!(
            self.state,
            State::Queued | State::Processing | State::Transcribed
        )
    }

    /// When the transcriber may take the recording: `grace` after its end.
    pub fn transcribe_after(&self, grace: TimeDelta) -> Option<DateTime<FixedOffset>> {
        self.ended_at.map(|end| end + grace)
    }
}

/// Held while changing the queue: an exclusive flock on `lock`.
#[derive(Debug)]
pub struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[derive(Debug, Clone)]
pub struct Queue {
    root: PathBuf,
}

impl Queue {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn default_root() -> Result<PathBuf> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .ok_or_else(|| anyhow!("XDG_RUNTIME_DIR is not set"))?;
        Ok(PathBuf::from(runtime).join("meeting-recorder"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn queue_dir(&self) -> PathBuf {
        self.root.join("queue")
    }

    pub fn dir(&self, id: &str) -> PathBuf {
        self.queue_dir().join(id)
    }

    pub fn audio_path(&self, meta: &Meta) -> PathBuf {
        self.dir(&meta.id).join(&meta.audio)
    }

    fn ensure_dirs(&self) -> Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(self.queue_dir())
            .with_context(|| format!("creating {}", self.queue_dir().display()))
    }

    pub fn lock(&self) -> Result<Lock> {
        self.ensure_dirs()?;
        let path = self.root.join("lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("locking {}", path.display()));
        }
        Ok(Lock(file))
    }

    pub fn read(&self, id: &str) -> Result<Meta> {
        let path = self.dir(id).join(META_FILE);
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// Every recording, oldest first. Directories still being created
    /// (dot names) and unreadable ones are skipped.
    pub fn list(&self) -> Result<Vec<Meta>> {
        let mut metas = Vec::new();
        let entries = match fs::read_dir(self.queue_dir()) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(metas),
            Err(e) => return Err(e).context("listing the queue"),
        };
        for entry in entries {
            let name = entry?.file_name();
            let Some(id) = name.to_str() else { continue };
            if id.starts_with('.') {
                continue;
            }
            match self.read(id) {
                Ok(meta) => metas.push(meta),
                Err(e) => log::debug!("skipping {id}: {e:#}"),
            }
        }
        metas.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
        Ok(metas)
    }

    fn write_in(&self, dir: &Path, meta: &Meta) -> Result<()> {
        let tmp = dir.join(format!(".{META_FILE}.tmp"));
        let mut file = File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        file.write_all(serde_json::to_string_pretty(meta)?.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&tmp, dir.join(META_FILE))?;
        Ok(())
    }

    pub fn write(&self, _lock: &Lock, meta: &Meta) -> Result<()> {
        self.write_in(&self.dir(&meta.id), meta)
    }

    /// A new recording in state `recording`, with an id from its start
    /// time. The directory appears complete, by rename.
    pub fn create(
        &self,
        _lock: &Lock,
        project: Option<String>,
        now: DateTime<FixedOffset>,
        keep: bool,
        sample_rate: u32,
    ) -> Result<Meta> {
        if let Some(active) = self.active()? {
            bail!("already recording {}", active.id);
        }
        self.ensure_dirs()?;
        let base = now.format("%Y%m%d-%H%M%S").to_string();
        let id = (1..)
            .map(|n| match n {
                1 => base.clone(),
                n => format!("{base}-{n}"),
            })
            .find(|id| !self.dir(id).exists())
            .expect("an unused id");
        let meta = Meta {
            version: FORMAT_VERSION,
            id: id.clone(),
            project,
            started_at: now,
            ended_at: None,
            state: State::Recording,
            keep,
            audio: AUDIO_FILE.into(),
            sample_rate,
            channels: CHANNELS.iter().map(|c| c.to_string()).collect(),
            mic: None,
            monitor: None,
            kept: None,
        };
        let tmp = self.queue_dir().join(format!(".{id}.tmp"));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        self.write_in(&tmp, &meta)?;
        fs::rename(&tmp, self.dir(&id))?;
        Ok(meta)
    }

    /// The recording in progress, if any.
    pub fn active(&self) -> Result<Option<Meta>> {
        Ok(self
            .list()?
            .into_iter()
            .rfind(|m| m.state == State::Recording))
    }

    /// Ends a recording: it waits for the transcriber from now on.
    pub fn finish(&self, lock: &Lock, id: &str, ended_at: DateTime<FixedOffset>) -> Result<Meta> {
        let mut meta = self.read(id)?;
        if meta.state != State::Recording {
            return Ok(meta);
        }
        meta.state = State::Queued;
        meta.ended_at = Some(ended_at);
        self.write(lock, &meta)?;
        Ok(meta)
    }

    /// The recording a keep change without an id applies to: the one in
    /// progress, else the latest one still waiting.
    pub fn keep_target(&self) -> Result<Meta> {
        let metas = self.list()?;
        metas
            .iter()
            .rfind(|m| m.state == State::Recording)
            .or_else(|| metas.iter().rfind(|m| m.is_pending()))
            .cloned()
            .ok_or_else(|| anyhow!("no recording in progress or waiting"))
    }

    pub fn remove(&self, _lock: &Lock, id: &str) -> Result<()> {
        let dir = self.dir(id);
        fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A fresh directory under the system temp dir, removed on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "meeting-recorder-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    #[test]
    fn create_writes_metadata_and_refuses_a_second_recording() {
        let tmp = TempDir::new();
        let queue = Queue::new(&tmp.0);
        let lock = queue.lock().unwrap();
        let meta = queue
            .create(
                &lock,
                Some("work".into()),
                at("2026-12-22T14:05:12+01:00"),
                true,
                48000,
            )
            .unwrap();
        assert_eq!(meta.id, "20261222-140512");
        assert_eq!(meta.state, State::Recording);
        assert_eq!(queue.read(&meta.id).unwrap(), meta);
        assert_eq!(queue.active().unwrap(), Some(meta.clone()));

        let err = queue
            .create(&lock, None, at("2026-12-22T14:06:00+01:00"), true, 48000)
            .unwrap_err();
        assert!(err.to_string().contains("already recording"), "{err}");
    }

    #[test]
    fn metadata_is_the_documented_json() {
        let tmp = TempDir::new();
        let queue = Queue::new(&tmp.0);
        let lock = queue.lock().unwrap();
        let meta = queue
            .create(
                &lock,
                Some("work".into()),
                at("2026-12-22T14:05:12+01:00"),
                false,
                48000,
            )
            .unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(queue.dir(&meta.id).join(META_FILE)).unwrap())
                .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "version": 1,
                "id": "20261222-140512",
                "project": "work",
                "started_at": "2026-12-22T14:05:12+01:00",
                "ended_at": null,
                "state": "recording",
                "keep": false,
                "audio": "audio.flac",
                "sample_rate": 48000,
                "channels": ["me", "them"],
                "mic": null,
                "monitor": null,
                "kept": null,
            })
        );
    }

    #[test]
    fn same_second_ids_get_a_suffix() {
        let tmp = TempDir::new();
        let queue = Queue::new(&tmp.0);
        let lock = queue.lock().unwrap();
        let now = at("2026-12-22T14:05:12+01:00");
        let first = queue.create(&lock, None, now, true, 48000).unwrap();
        queue.finish(&lock, &first.id, now).unwrap();
        let second = queue.create(&lock, None, now, true, 48000).unwrap();
        assert_eq!(second.id, "20261222-140512-2");
    }

    #[test]
    fn finish_queues_once() {
        let tmp = TempDir::new();
        let queue = Queue::new(&tmp.0);
        let lock = queue.lock().unwrap();
        let meta = queue
            .create(&lock, None, at("2026-12-22T14:00:00Z"), true, 48000)
            .unwrap();
        let done = queue
            .finish(&lock, &meta.id, at("2026-12-22T15:00:00Z"))
            .unwrap();
        assert_eq!(done.state, State::Queued);
        assert_eq!(done.ended_at, Some(at("2026-12-22T15:00:00Z")));
        assert_eq!(queue.active().unwrap(), None);

        // A second stop keeps the first end time.
        let again = queue
            .finish(&lock, &meta.id, at("2026-12-22T16:00:00Z"))
            .unwrap();
        assert_eq!(again, done);
    }

    #[test]
    fn keep_target_prefers_the_recording_in_progress() {
        let tmp = TempDir::new();
        let queue = Queue::new(&tmp.0);
        let lock = queue.lock().unwrap();
        assert!(queue.keep_target().is_err());

        let old = queue
            .create(&lock, None, at("2026-12-22T09:00:00Z"), true, 48000)
            .unwrap();
        queue
            .finish(&lock, &old.id, at("2026-12-22T10:00:00Z"))
            .unwrap();
        let newer = queue
            .create(&lock, None, at("2026-12-22T11:00:00Z"), true, 48000)
            .unwrap();
        queue
            .finish(&lock, &newer.id, at("2026-12-22T12:00:00Z"))
            .unwrap();
        assert_eq!(queue.keep_target().unwrap().id, newer.id);

        let current = queue
            .create(&lock, None, at("2026-12-22T13:00:00Z"), true, 48000)
            .unwrap();
        assert_eq!(queue.keep_target().unwrap().id, current.id);
    }

    #[test]
    fn list_skips_partial_and_foreign_entries() {
        let tmp = TempDir::new();
        let queue = Queue::new(&tmp.0);
        let lock = queue.lock().unwrap();
        fs::create_dir_all(queue.queue_dir().join(".20261222-000000.tmp")).unwrap();
        fs::create_dir_all(queue.queue_dir().join("junk")).unwrap();
        let meta = queue
            .create(&lock, None, at("2026-12-22T13:00:00Z"), true, 48000)
            .unwrap();
        assert_eq!(queue.list().unwrap(), vec![meta]);
    }
}
