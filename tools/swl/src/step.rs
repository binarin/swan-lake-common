//! What the commands that go forward step by step share (`swl experiment`,
//! `swl fork`): a run reads the state, does what it can, and stops at the
//! first step it cannot do, saying what that waits for and for whom. Rerun
//! it to continue.

use std::{
    cell::RefCell,
    collections::BTreeSet,
    path::Path,
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, bail};

use crate::{
    ancestry,
    forge::{CloseOutcome, ForgeWriter, PrInfo},
    git::{git, short},
    report::Report,
    status::Waits,
    style::Tone,
};

/// Exit status when the next step waits for the owner.
pub const EXIT_OWNER: u8 = 3;
/// Exit status when the next step waits for whoever works on the change.
pub const EXIT_ANYONE: u8 = 4;
/// Exit status when the next step waits for nobody (CI, a mirror, the
/// forge): rerun later.
pub const EXIT_NOBODY: u8 = 5;

pub struct Options {
    pub dry_run: bool,
    /// How long to wait for the mirror and the forge, and how often to look.
    pub timeout: Duration,
    pub interval: Duration,
}

/// A write that this run did already is due again: the forge lags.
#[derive(Debug)]
pub(crate) struct Repeated(pub(crate) String);

impl std::fmt::Display for Repeated {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Repeated {}

/// Where a run stopped.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Nothing is left to do for this item.
    Done,
    /// A dry run reached a write; what follows depends on it.
    Planned(String),
    /// The next step waits for someone.
    Stop(Waits, String),
}

pub(crate) fn stop(waits: Waits, msg: impl Into<String>) -> Result<Step> {
    Ok(Step::Stop(waits, msg.into()))
}

/// `step` with a [`Repeated`] error as a stop that waits for nobody.
pub(crate) fn settle(step: Result<Step>) -> Result<Step> {
    step.or_else(|e| match e.downcast_ref::<Repeated>() {
        Some(r) => stop(Waits::Nobody, r.0.clone()),
        None => Err(e),
    })
}

/// Why the forge refused a push.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Rejection {
    /// Not a fast-forward of the branch as the forge has it now: it moved.
    Moved,
    /// Refused (a protected branch, a hook), with the forge's words.
    Refused(String),
}

/// The rejection in git's error output of a push; `None` for another
/// failure (offline, no such remote).
pub(crate) fn push_rejection(msg: &str) -> Option<Rejection> {
    let lower = msg.to_ascii_lowercase();
    if ["non-fast-forward", "fetch first", "stale info"]
        .iter()
        .any(|m| lower.contains(m))
    {
        return Some(Rejection::Moved);
    }
    if !["rejected", "denied", "protected", "declined", "not allowed"]
        .iter()
        .any(|m| lower.contains(m))
    {
        return None;
    }
    // The forge's own words: `remote:` lines and the rejection.
    let reason: Vec<&str> = msg
        .lines()
        .filter_map(|l| match l.find("remote:") {
            Some(i) => Some(l[i..].trim()),
            None => l.contains("rejected").then(|| l.trim()),
        })
        .collect();
    Some(Rejection::Refused(match reason.as_slice() {
        [] => msg.lines().last().unwrap_or("").trim().to_string(),
        lines => lines.join("; "),
    }))
}

/// The steps of one run of a command: its report, and the writes it did.
pub(crate) struct Steps<'a> {
    /// The command, for the messages.
    pub(crate) cmd: &'static str,
    pub(crate) report: Report,
    opts: &'a Options,
    /// What the messages say to rerun.
    rerun: RefCell<String>,
    /// The writes done in this run.
    done: RefCell<BTreeSet<String>>,
}

impl<'a> Steps<'a> {
    pub(crate) fn new(cmd: &'static str, opts: &'a Options) -> Self {
        Self {
            cmd,
            report: Report::new(cmd),
            opts,
            rerun: RefCell::new(cmd.to_string()),
            done: RefCell::default(),
        }
    }

    /// What the messages say to rerun.
    pub(crate) fn rerun(&self) -> String {
        self.rerun.borrow().clone()
    }

    pub(crate) fn set_rerun(&self, rerun: String) {
        *self.rerun.borrow_mut() = rerun;
    }

    /// Says what is (or with `--dry-run` would be) done. `Ok(false)` in a dry
    /// run; a [`Repeated`] error when this run did the same already.
    pub(crate) fn act(&self, key: &str, what: &str) -> Result<bool> {
        if self.opts.dry_run {
            self.report.step(format!("would {what}"));
            return Ok(false);
        }
        if !self.done.borrow_mut().insert(key.to_string()) {
            return Err(Repeated(format!(
                "{what}: done once in this run already, but the forge does not show it yet; \
                 rerun {}",
                self.rerun()
            ))
            .into());
        }
        self.report.step(what);
        Ok(true)
    }

    /// Waits for the declared source (common's GitHub mirror) to have
    /// `commit` in `branch`.
    pub(crate) fn mirror(
        &self,
        which: &str,
        url: &str,
        branch: &str,
        commit: &str,
    ) -> Result<Step> {
        let deadline = Instant::now() + self.opts.timeout;
        let refname = format!("refs/heads/{branch}");
        loop {
            let has = ancestry::remote_head(url, &refname)
                .and_then(|tip| ancestry::is_ancestor(url, commit, &tip, false));
            if has == Ok(true) {
                return Ok(Step::Done);
            }
            let why = match has {
                Err(e) => format!("cannot tell yet: {e}"),
                _ => "not yet".into(),
            };
            if self.opts.dry_run || Instant::now() + self.opts.interval > deadline {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{which}: waiting for {url} {branch} to have {} ({why}); rerun {}",
                        short(commit),
                        self.rerun()
                    ),
                );
            }
            self.report.detail(format!(
                "{which}: {url} {branch} does not have {} yet; checking again in {}s",
                short(commit),
                self.opts.interval.as_secs()
            ));
            thread::sleep(self.opts.interval);
        }
    }

    /// After a push of `dir`'s HEAD: waits until the forge has the pull ref
    /// of MR `n` there.
    pub(crate) fn await_pull_head(
        &self,
        dir: &Path,
        remote: &str,
        which: &str,
        n: u64,
    ) -> Result<Step> {
        let head = git(dir, &["rev-parse", "HEAD"])?;
        let pull = format!("refs/pull/{n}/head");
        let deadline = Instant::now() + self.opts.timeout;
        loop {
            let at = git(dir, &["ls-remote", remote, &pull])?;
            if at.split_whitespace().next() == Some(head.as_str()) {
                return Ok(Step::Done);
            }
            if Instant::now() + self.opts.interval > deadline {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{which}: waiting for the forge to update the MR to {}; rerun {}",
                        short(&head),
                        self.rerun()
                    ),
                );
            }
            thread::sleep(self.opts.interval);
        }
    }
}

/// Says what the next step waits for, `waits for <who>: <msg>`: the end of
/// the current section.
pub(crate) fn say_waits(report: &Report, waits: Waits, msg: &str) {
    let (who, tone) = match waits {
        Waits::Owner => ("the owner", Tone::Owner),
        Waits::Anyone => ("anyone", Tone::Warn),
        Waits::Nobody => ("nobody", Tone::Nobody),
    };
    report.end(tone, format!("waits for {who}: {msg}"));
}

/// The exit status of a run whose next step waits for `waits`.
pub(crate) fn waits_code(waits: Waits) -> u8 {
    match waits {
        Waits::Owner => EXIT_OWNER,
        Waits::Anyone => EXIT_ANYONE,
        Waits::Nobody => EXIT_NOBODY,
    }
}

/// The end of a run whose next step waits for `waits`: its exit status,
/// success for a dry run.
pub(crate) fn exit(report: &Report, waits: Waits, msg: &str, dry_run: bool) -> ExitCode {
    say_waits(report, waits, msg);
    if dry_run {
        return ExitCode::SUCCESS;
    }
    ExitCode::from(waits_code(waits))
}

/// The end of a dry run that reached a write.
pub(crate) fn planned(report: &Report, then: &str) -> ExitCode {
    report.end(
        Tone::Plain,
        format!("dry run, nothing was written; then: {then}"),
    );
    ExitCode::SUCCESS
}

/// The writer of a dry run: every write is an error.
pub(crate) struct DryRunWriter;

impl ForgeWriter for DryRunWriter {
    fn set_title(&self, _: &str, _: u64, _: &str) -> Result<()> {
        bail!("a dry run writes nothing")
    }

    fn set_body(&self, _: &str, _: u64, _: &str) -> Result<()> {
        bail!("a dry run writes nothing")
    }

    fn create_pr(&self, _: &str, _: &str, _: &str, _: &str, _: &str) -> Result<PrInfo> {
        bail!("a dry run writes nothing")
    }

    fn close_pr(&self, _: &str, _: u64) -> Result<CloseOutcome> {
        bail!("a dry run writes nothing")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_rejections() {
        assert_eq!(
            push_rejection(" ! [rejected]        abc -> current (non-fast-forward)"),
            Some(Rejection::Moved)
        );
        assert_eq!(
            push_rejection(" ! [rejected]        abc -> current (fetch first)"),
            Some(Rejection::Moved)
        );
        assert_eq!(
            push_rejection(
                "git push failed: remote: current is protected\n ! [remote rejected] abc -> current (pre-receive hook declined)"
            ),
            Some(Rejection::Refused(
                "remote: current is protected; ! [remote rejected] abc -> current (pre-receive hook declined)".into()
            ))
        );
        assert_eq!(
            push_rejection("fatal: unable to access 'https://x/': Could not resolve host"),
            None
        );
    }
}
