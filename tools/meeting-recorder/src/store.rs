//! The keep flag and the encrypted store of kept audio. A kept recording's
//! audio is encrypted into the store when it stops, or when the flag is set
//! after that; clearing the flag while the recording still waits for the
//! transcriber deletes that copy again.

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::queue::{Lock, Meta, Queue, State};

/// Encrypts `src` into `dst`.
pub trait Sealer {
    fn seal(&self, src: &Path, dst: &Path) -> Result<()>;
}

/// age, to public recipients only; a YubiKey recipient needs
/// age-plugin-yubikey on PATH, not the key itself.
pub struct Age {
    pub recipients: Vec<String>,
}

impl Sealer for Age {
    fn seal(&self, src: &Path, dst: &Path) -> Result<()> {
        if self.recipients.is_empty() {
            bail!("no age recipients configured");
        }
        let mut cmd = Command::new("age");
        for r in &self.recipients {
            cmd.arg("--recipient").arg(r);
        }
        let status = cmd
            .arg("--output")
            .arg(dst)
            .arg(src)
            .status()
            .context("running age")?;
        if !status.success() {
            bail!("age failed: {status}");
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    pub fn default_dir() -> Result<PathBuf> {
        let data = match std::env::var_os("XDG_DATA_HOME") {
            Some(d) if !d.is_empty() => PathBuf::from(d),
            _ => PathBuf::from(
                std::env::var_os("HOME").context("neither XDG_DATA_HOME nor HOME is set")?,
            )
            .join(".local/share"),
        };
        Ok(data.join("meeting-recorder"))
    }

    pub fn audio_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.flac.age"))
    }

    /// Plaintext metadata beside the audio: project and times, for finding
    /// a recording without the key.
    pub fn meta_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn remove(&self, id: &str) -> Result<()> {
        for path in [self.audio_path(id), self.meta_path(id)] {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
            }
        }
        Ok(())
    }
}

/// Sets the keep flag. Clearing it removes the encrypted copy; setting it
/// leaves the encryption to [`seal_if_kept`], which runs without the lock.
pub fn set_keep(queue: &Queue, store: &Store, lock: &Lock, id: &str, keep: bool) -> Result<Meta> {
    let mut meta = queue.read(id)?;
    if meta.state != State::Recording && !meta.is_pending() {
        bail!("{id} is no longer waiting");
    }
    meta.keep = keep;
    if !keep && meta.kept.take().is_some() {
        store.remove(id)?;
    }
    queue.write(lock, &meta)?;
    Ok(meta)
}

/// Encrypts a stopped, kept recording into the store unless it is there
/// already. The lock is taken only around reading and committing, so a keep
/// change during encryption waits for neither; the copy is committed only
/// if the flag is still set by then. Returns whether a copy was committed.
pub fn seal_if_kept(queue: &Queue, store: &Store, sealer: &dyn Sealer, id: &str) -> Result<bool> {
    let meta = {
        let _lock = queue.lock()?;
        queue.read(id)?
    };
    if !meta.keep || meta.kept.is_some() || !meta.is_pending() {
        return Ok(false);
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&store.dir)
        .with_context(|| format!("creating {}", store.dir.display()))?;
    let final_path = store.audio_path(id);
    let tmp = store
        .dir
        .join(format!(".{id}.flac.age.{}.tmp", std::process::id()));
    let sealed = sealer.seal(&queue.audio_path(&meta), &tmp);
    let lock = queue.lock()?;
    let current = match sealed.and_then(|()| queue.read(id)) {
        Ok(current) => current,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if !current.keep || current.kept.is_some() {
        fs::remove_file(&tmp)?;
        return Ok(false);
    }
    fs::rename(&tmp, &final_path)?;
    let mut updated = current;
    updated.kept = Some(final_path);
    let mut json = serde_json::to_string_pretty(&updated)?;
    json.push('\n');
    fs::write(store.meta_path(id), json)?;
    queue.write(&lock, &updated)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::tests::{TempDir, at};
    use std::cell::Cell;

    /// Copies with a marker instead of encrypting; can run a hook in
    /// between to mimic a keep change during encryption.
    struct FakeSealer<'a> {
        calls: Cell<usize>,
        during: Option<Box<dyn Fn() + 'a>>,
        fail: bool,
    }

    impl<'a> FakeSealer<'a> {
        fn new() -> Self {
            Self {
                calls: Cell::new(0),
                during: None,
                fail: false,
            }
        }
    }

    impl Sealer for FakeSealer<'_> {
        fn seal(&self, src: &Path, dst: &Path) -> Result<()> {
            self.calls.set(self.calls.get() + 1);
            if let Some(during) = &self.during {
                during();
            }
            if self.fail {
                bail!("boom");
            }
            let mut data = b"sealed:".to_vec();
            data.extend(fs::read(src)?);
            fs::write(dst, data)?;
            Ok(())
        }
    }

    struct Fixture {
        _tmp: TempDir,
        queue: Queue,
        store: Store,
    }

    fn fixture() -> Fixture {
        let tmp = TempDir::new();
        let queue = Queue::new(tmp.0.join("run"));
        let store = Store {
            dir: tmp.0.join("store"),
        };
        Fixture {
            _tmp: tmp,
            queue,
            store,
        }
    }

    fn recording(f: &Fixture, keep: bool) -> Meta {
        let lock = f.queue.lock().unwrap();
        let meta = f
            .queue
            .create(
                &lock,
                Some("work".into()),
                at("2026-12-22T14:00:00Z"),
                keep,
                48000,
            )
            .unwrap();
        fs::write(f.queue.audio_path(&meta), b"audio").unwrap();
        meta
    }

    fn stop(f: &Fixture, id: &str) {
        let lock = f.queue.lock().unwrap();
        f.queue
            .finish(&lock, id, at("2026-12-22T15:00:00Z"))
            .unwrap();
    }

    #[test]
    fn a_kept_recording_is_sealed_once_stopped() {
        let f = fixture();
        let meta = recording(&f, true);
        let sealer = FakeSealer::new();

        // Not while recording.
        assert!(!seal_if_kept(&f.queue, &f.store, &sealer, &meta.id).unwrap());
        assert_eq!(sealer.calls.get(), 0);

        stop(&f, &meta.id);
        assert!(seal_if_kept(&f.queue, &f.store, &sealer, &meta.id).unwrap());
        assert_eq!(
            fs::read(f.store.audio_path(&meta.id)).unwrap(),
            b"sealed:audio"
        );
        let stored: Meta =
            serde_json::from_str(&fs::read_to_string(f.store.meta_path(&meta.id)).unwrap())
                .unwrap();
        assert_eq!(stored.project.as_deref(), Some("work"));
        let after = f.queue.read(&meta.id).unwrap();
        assert_eq!(after.kept, Some(f.store.audio_path(&meta.id)));
        // The tmpfs copy stays for the transcriber.
        assert!(f.queue.audio_path(&meta).exists());

        // Only once.
        assert!(!seal_if_kept(&f.queue, &f.store, &sealer, &meta.id).unwrap());
        assert_eq!(sealer.calls.get(), 1);
    }

    #[test]
    fn an_unkept_recording_stays_on_tmpfs_only() {
        let f = fixture();
        let meta = recording(&f, false);
        stop(&f, &meta.id);
        let sealer = FakeSealer::new();
        assert!(!seal_if_kept(&f.queue, &f.store, &sealer, &meta.id).unwrap());
        assert_eq!(sealer.calls.get(), 0);
        assert!(!f.store.dir.exists());
    }

    #[test]
    fn keep_flag_toggles_while_recording_and_while_waiting() {
        let f = fixture();
        let meta = recording(&f, false);
        {
            let lock = f.queue.lock().unwrap();
            assert!(
                set_keep(&f.queue, &f.store, &lock, &meta.id, true)
                    .unwrap()
                    .keep
            );
        }
        stop(&f, &meta.id);
        let sealer = FakeSealer::new();
        assert!(seal_if_kept(&f.queue, &f.store, &sealer, &meta.id).unwrap());
        assert!(f.store.audio_path(&meta.id).exists());

        // Dropping the flag before processing ends removes the stored copy.
        {
            let lock = f.queue.lock().unwrap();
            let after = set_keep(&f.queue, &f.store, &lock, &meta.id, false).unwrap();
            assert!(!after.keep);
            assert_eq!(after.kept, None);
        }
        assert!(!f.store.audio_path(&meta.id).exists());
        assert!(!f.store.meta_path(&meta.id).exists());

        // And setting it again stores it again.
        {
            let lock = f.queue.lock().unwrap();
            set_keep(&f.queue, &f.store, &lock, &meta.id, true).unwrap();
        }
        assert!(seal_if_kept(&f.queue, &f.store, &sealer, &meta.id).unwrap());
        assert!(f.store.audio_path(&meta.id).exists());
    }

    #[test]
    fn the_flag_cleared_during_encryption_discards_the_copy() {
        let f = fixture();
        let meta = recording(&f, true);
        stop(&f, &meta.id);
        let mut sealer = FakeSealer::new();
        let (queue, store, id) = (f.queue.clone(), f.store.clone(), meta.id.clone());
        sealer.during = Some(Box::new(move || {
            let lock = queue.lock().unwrap();
            set_keep(&queue, &store, &lock, &id, false).unwrap();
        }));
        assert!(!seal_if_kept(&f.queue, &f.store, &sealer, &meta.id).unwrap());
        assert!(!f.store.audio_path(&meta.id).exists());
        assert_eq!(fs::read_dir(&f.store.dir).unwrap().count(), 0);
        assert_eq!(f.queue.read(&meta.id).unwrap().kept, None);
    }

    #[test]
    fn a_failed_encryption_leaves_nothing_behind() {
        let f = fixture();
        let meta = recording(&f, true);
        stop(&f, &meta.id);
        let mut sealer = FakeSealer::new();
        sealer.fail = true;
        assert!(seal_if_kept(&f.queue, &f.store, &sealer, &meta.id).is_err());
        assert_eq!(fs::read_dir(&f.store.dir).unwrap().count(), 0);
        assert_eq!(f.queue.read(&meta.id).unwrap().kept, None);
    }

    #[test]
    fn age_refuses_without_recipients() {
        let err = Age { recipients: vec![] }
            .seal(Path::new("/nonexistent"), Path::new("/nonexistent.age"))
            .unwrap_err();
        assert!(err.to_string().contains("recipients"));
    }
}
