//! The commands behind the hotkeys and the waybar click: start and stop a
//! recording through its systemd unit, change the keep flag.

use std::process::Command;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, FixedOffset, Local};

use crate::config::Config;
use crate::queue::{Queue, State};
use crate::store::{Sealer, Store, seal_if_kept, set_keep};

/// Starts and stops the capture unit of a recording.
pub trait Units {
    fn start(&self, unit: &str) -> Result<()>;
    /// Returns once the unit has stopped.
    fn stop(&self, unit: &str) -> Result<()>;
}

pub struct Systemd;

fn systemctl(args: &[&str]) -> Result<()> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .context("running systemctl")?;
    if !status.success() {
        bail!("systemctl --user {}: {status}", args.join(" "));
    }
    Ok(())
}

impl Units for Systemd {
    fn start(&self, unit: &str) -> Result<()> {
        systemctl(&["start", unit])
    }

    fn stop(&self, unit: &str) -> Result<()> {
        systemctl(&["stop", unit])
    }
}

pub struct Ctx {
    pub queue: Queue,
    pub store: Store,
    pub config: Config,
    pub units: Box<dyn Units>,
    pub sealer: Box<dyn Sealer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum KeepMode {
    On,
    Off,
    Toggle,
}

pub fn now() -> DateTime<FixedOffset> {
    Local::now().fixed_offset()
}

impl Ctx {
    fn unit(&self, id: &str) -> String {
        format!("{}@{id}.service", self.config.unit)
    }

    /// Starts a recording tagged with `project`; returns its id.
    pub fn start(&self, project: Option<String>, at: DateTime<FixedOffset>) -> Result<String> {
        let lock = self.queue.lock()?;
        let meta = self.queue.create(
            &lock,
            project,
            at,
            self.config.keep,
            self.config.sample_rate,
        )?;
        drop(lock);
        if let Err(e) = self.units.start(&self.unit(&meta.id)) {
            let lock = self.queue.lock()?;
            self.queue.remove(&lock, &meta.id)?;
            return Err(e);
        }
        Ok(meta.id)
    }

    pub fn stop(&self, id: &str) -> Result<()> {
        // The unit ends the recording and stores kept audio itself.
        if let Err(e) = self.units.stop(&self.unit(id)) {
            log::warn!("{e:#}");
        }
        // A unit that died earlier left it recording: end it at the
        // audio's last write.
        let lock = self.queue.lock()?;
        let meta = self.queue.read(id)?;
        if meta.state == State::Recording {
            let ended = std::fs::metadata(self.queue.audio_path(&meta))
                .and_then(|m| m.modified())
                .map(|t| DateTime::<Local>::from(t).fixed_offset())
                .unwrap_or_else(|_| now());
            self.queue.finish(&lock, id, ended)?;
        }
        drop(lock);
        seal_if_kept(&self.queue, &self.store, self.sealer.as_ref(), id)?;
        Ok(())
    }

    pub fn active_id(&self) -> Result<Option<String>> {
        let _lock = self.queue.lock()?;
        Ok(self.queue.active()?.map(|m| m.id))
    }

    /// Stops the recording in progress, else starts one with the project
    /// `project` gives.
    pub fn toggle(&self, project: impl FnOnce() -> Option<String>) -> Result<()> {
        match self.active_id()? {
            Some(id) => self.stop(&id),
            None => self.start(project(), now()).map(drop),
        }
    }

    pub fn keep(&self, mode: KeepMode, id: Option<String>) -> Result<bool> {
        let id = match id {
            Some(id) => id,
            None => self.queue.keep_target()?.id,
        };
        let meta = {
            let lock = self.queue.lock()?;
            let keep = match mode {
                KeepMode::On => true,
                KeepMode::Off => false,
                KeepMode::Toggle => !self.queue.read(&id)?.keep,
            };
            set_keep(&self.queue, &self.store, &lock, &id, keep)?
        };
        if meta.keep && meta.is_pending() {
            seal_if_kept(&self.queue, &self.store, self.sealer.as_ref(), &id)?;
        }
        Ok(meta.keep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::tests::{TempDir, at};
    use std::cell::RefCell;
    use std::fs;
    use std::path::Path;
    use std::rc::Rc;

    /// Records unit calls. With `queue` set, a stop ends the recording as
    /// the capture unit would; without, it is a unit that died.
    #[derive(Default)]
    struct FakeUnits {
        calls: Rc<RefCell<Vec<String>>>,
        queue: Option<Queue>,
        fail_start: bool,
    }

    impl Units for FakeUnits {
        fn start(&self, unit: &str) -> Result<()> {
            self.calls.borrow_mut().push(format!("start {unit}"));
            if self.fail_start {
                bail!("no such unit");
            }
            Ok(())
        }

        fn stop(&self, unit: &str) -> Result<()> {
            self.calls.borrow_mut().push(format!("stop {unit}"));
            if let Some(queue) = &self.queue {
                let id = unit
                    .trim_start_matches("meeting-recorder@")
                    .trim_end_matches(".service");
                let lock = queue.lock()?;
                queue.finish(&lock, id, at("2026-12-22T15:00:00Z"))?;
            }
            Ok(())
        }
    }

    struct CopySealer;

    impl Sealer for CopySealer {
        fn seal(&self, src: &Path, dst: &Path) -> Result<()> {
            fs::copy(src, dst)?;
            Ok(())
        }
    }

    fn ctx(tmp: &TempDir, keep: bool, units: FakeUnits) -> Ctx {
        Ctx {
            queue: Queue::new(tmp.0.join("run")),
            store: Store {
                dir: tmp.0.join("store"),
            },
            config: Config {
                keep,
                ..Config::default()
            },
            units: Box::new(units),
            sealer: Box::new(CopySealer),
        }
    }

    fn write_audio(ctx: &Ctx, id: &str) {
        let meta = ctx.queue.read(id).unwrap();
        fs::write(ctx.queue.audio_path(&meta), b"audio").unwrap();
    }

    #[test]
    fn toggle_starts_then_stops() {
        let tmp = TempDir::new();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let units = FakeUnits {
            calls: Rc::clone(&calls),
            queue: Some(Queue::new(tmp.0.join("run"))),
            ..FakeUnits::default()
        };
        let ctx = ctx(&tmp, true, units);

        ctx.toggle(|| Some("work".into())).unwrap();
        let active = ctx.queue.active().unwrap().expect("recording");
        assert_eq!(active.project.as_deref(), Some("work"));
        assert!(active.keep, "keep comes from the config");
        write_audio(&ctx, &active.id);

        ctx.toggle(|| panic!("no project lookup when stopping"))
            .unwrap();
        let unit = format!("meeting-recorder@{}.service", active.id);
        assert_eq!(
            *calls.borrow(),
            [format!("start {unit}"), format!("stop {unit}")]
        );
        let after = ctx.queue.read(&active.id).unwrap();
        assert_eq!(after.state, State::Queued);
        assert_eq!(after.ended_at, Some(at("2026-12-22T15:00:00Z")));
        assert_eq!(after.kept, Some(ctx.store.audio_path(&active.id)));

        // The next toggle starts a new recording.
        ctx.toggle(|| None).unwrap();
        let next = ctx.queue.active().unwrap().expect("recording");
        assert_ne!(next.id, active.id);
        assert_eq!(next.project, None);
    }

    #[test]
    fn stop_ends_a_recording_whose_unit_died() {
        let tmp = TempDir::new();
        let ctx = ctx(&tmp, false, FakeUnits::default());
        let id = ctx.start(Some("work".into()), now()).unwrap();
        write_audio(&ctx, &id);
        ctx.stop(&id).unwrap();
        let after = ctx.queue.read(&id).unwrap();
        assert_eq!(after.state, State::Queued);
        assert!(after.ended_at.is_some());
        assert_eq!(after.kept, None);
        assert!(!ctx.store.dir.exists());
    }

    #[test]
    fn a_failed_unit_start_leaves_no_recording() {
        let tmp = TempDir::new();
        let units = FakeUnits {
            fail_start: true,
            ..FakeUnits::default()
        };
        let ctx = ctx(&tmp, true, units);
        assert!(ctx.toggle(|| None).is_err());
        assert!(ctx.queue.list().unwrap().is_empty());
    }

    #[test]
    fn keep_toggles_the_active_then_the_latest_waiting() {
        let tmp = TempDir::new();
        let units = FakeUnits {
            queue: Some(Queue::new(tmp.0.join("run"))),
            ..FakeUnits::default()
        };
        let ctx = ctx(&tmp, false, units);
        let id = ctx.start(None, at("2026-12-22T14:00:00Z")).unwrap();
        write_audio(&ctx, &id);

        assert!(ctx.keep(KeepMode::Toggle, None).unwrap());
        assert!(!ctx.keep(KeepMode::Toggle, None).unwrap());
        ctx.stop(&id).unwrap();
        assert!(!ctx.store.audio_path(&id).exists());

        // After the stop the flag still changes; setting it stores the audio.
        assert!(ctx.keep(KeepMode::Toggle, None).unwrap());
        assert!(ctx.store.audio_path(&id).exists());
        assert!(ctx.keep(KeepMode::On, Some(id.clone())).unwrap());
        assert!(!ctx.keep(KeepMode::Off, None).unwrap());
        assert!(!ctx.store.audio_path(&id).exists());

        // Not once the transcriber is done with it.
        {
            let lock = ctx.queue.lock().unwrap();
            ctx.queue.remove(&lock, &id).unwrap();
        }
        assert!(ctx.keep(KeepMode::Toggle, None).is_err());
    }
}
