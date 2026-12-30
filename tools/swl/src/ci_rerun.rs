//! `swl ci rerun-landing`: reruns the consumers' failed landing checks that
//! started before common's master had the commit they wait for.
//!
//! All is read from the forge, so that any run does what is left to do,
//! whichever push started it. The log is public and the consumers are not: a
//! message names repos, MRs and jobs, and errors go to `SWL_LOG=debug`.

use std::{
    cell::OnceCell,
    collections::BTreeMap,
    process::ExitCode,
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::{
    common_input,
    common_repo::CommonRepo,
    config::Config,
    consumers::COMMON_REPO,
    forge::{ActionJob, ActionRun, FjWriter, ForgeReader, PrInfo, PrReader, PrState, has_token},
    mr_ref::MrRef,
    status::LANDING_JOB,
    style::{self, Tone},
};

const CMD: &str = "swl ci rerun-landing";

pub struct Options {
    pub dry_run: bool,
    /// How long to wait for running landing jobs.
    pub timeout: Duration,
    pub interval: Duration,
}

/// An MR's landing jobs that started before common's master had the commit
/// that the MR locks.
#[derive(Default)]
struct Outdated {
    failed: Vec<ActionJob>,
    running: Vec<ActionJob>,
}

struct Rerunner<'a> {
    config: &'a Config,
    reader: ForgeReader,
    /// `None` in a dry run.
    writer: Option<FjWriter>,
    common: CommonRepo,
    master: String,
    pushes: OnceCell<Vec<ActionRun>>,
}

fn warn(what: String) {
    style::tell(CMD, Tone::Warn, format!("warning: {what}"));
}

fn say(what: String) {
    style::say(CMD, Tone::Plain, what);
}

fn debug(mr: &MrRef, e: &anyhow::Error) {
    tracing::debug!(mr = %mr.link(), error = %format!("{e:#}"), "{CMD}");
}

/// The jobs' names on one line: they come from the MR's workflow.
fn names(jobs: &[ActionJob]) -> String {
    let names: Vec<String> = jobs
        .iter()
        .map(|j| j.name.replace(char::is_control, " "))
        .collect();
    names.join(", ")
}

/// Whether a job that started at `started` may have read common's master
/// before the push at `landed`. An unknown time counts as before: a needless
/// rerun is better than a missed one.
fn before_landing(started: Option<i64>, landed: Option<i64>) -> bool {
    match (started, landed) {
        (Some(started), Some(landed)) => started <= landed,
        _ => true,
    }
}

/// The newest run of each workflow for the MR at its head.
fn newest_runs(runs: Vec<ActionRun>, pr: &PrInfo) -> Vec<ActionRun> {
    let mut newest: BTreeMap<String, ActionRun> = BTreeMap::new();
    for run in runs {
        if run.for_mr(pr.number, &pr.head_sha)
            && newest.get(&run.workflow).is_none_or(|n| n.id < run.id)
        {
            newest.insert(run.workflow.clone(), run);
        }
    }
    newest.into_values().collect()
}

impl Rerunner<'_> {
    /// The commit of common that the MR's head locks, when the consumer
    /// declares common at its master and that master has the commit.
    fn landed_commit(&self, repo: &str, pr: &PrInfo) -> Result<Option<String>> {
        let Some(text) = self.reader.file_at(repo, "flake.lock", &pr.head_sha)? else {
            return Ok(None);
        };
        let lock: Value = serde_json::from_str(&text).context("flake.lock is not JSON")?;
        Ok(common_input::common(self.config, &lock)
            .map(|c| c.rev)
            .filter(|rev| self.common.contains(&self.master, rev)))
    }

    /// When common's master got `rev`: when the CI run of the oldest listed
    /// push that has it was created. That may be late, which costs a needless
    /// rerun; an early time would miss one.
    fn landed_at(&self, rev: &str) -> Result<Option<i64>> {
        if self.pushes.get().is_none() {
            let _ = self.pushes.set(self.reader.push_runs(COMMON_REPO)?);
        }
        let pushes = self.pushes.get().into_iter().flatten();
        Ok(pushes
            .filter(|p| self.common.contains(&p.commit_sha, rev))
            .filter_map(|p| p.created)
            .min())
    }

    fn outdated(&self, repo: &str, pr: &PrInfo) -> Result<Outdated> {
        let mut out = Outdated::default();
        let Some(rev) = self.landed_commit(repo, pr)? else {
            return Ok(out);
        };
        for run in newest_runs(self.reader.head_runs(repo, &pr.head_sha)?, pr) {
            let jobs = self
                .reader
                .run_jobs(repo, run.id)?
                .with_context(|| format!("no jobs of run {}", run.id))?;
            for job in jobs {
                let list = match job.status.as_str() {
                    "failure" => &mut out.failed,
                    "running" => &mut out.running,
                    // Passed, or not started yet: that one will read the new
                    // master.
                    _ => continue,
                };
                if job.name.to_lowercase().contains(LANDING_JOB)
                    && before_landing(
                        self.reader.job_started(repo, job.id)?,
                        self.landed_at(&rev)?,
                    )
                {
                    list.push(job);
                }
            }
        }
        Ok(out)
    }

    /// [`Rerunner::outdated`] of the MR as it is now.
    fn outdated_now(&self, mr: &MrRef) -> Result<Outdated> {
        match self.reader.pr(&mr.repo, mr.number)? {
            Some(pr) if pr.state == PrState::Open => self.outdated(&mr.repo, &pr),
            _ => Ok(Outdated::default()),
        }
    }

    /// Reruns the failed jobs; false when one could not be rerun and may
    /// still need it.
    fn rerun(&self, mr: &MrRef, failed: &[ActionJob]) -> bool {
        let mut done = true;
        for job in failed {
            let name = names(std::slice::from_ref(job));
            let Some(writer) = &self.writer else {
                say(format!("{}: would rerun {name}", mr.link()));
                continue;
            };
            let Err(e) = writer.rerun_job(&mr.repo, job.id) else {
                say(format!("{}: reran {name}", mr.link()));
                continue;
            };
            debug(mr, &e);
            // Someone else may have rerun it meanwhile.
            let left = self.outdated_now(mr);
            if left.is_ok_and(|o| o.failed.iter().all(|j| j.id != job.id)) {
                say(format!("{}: {name} was rerun already", mr.link()));
            } else {
                warn(format!("{}: could not rerun {name}", mr.link()));
                done = false;
            }
        }
        done
    }
}

/// The open MRs of the consumers, and whether all could be listed.
fn open_mrs(reader: &ForgeReader, consumers: &[String]) -> (Vec<(MrRef, PrInfo)>, bool) {
    let mut all = Vec::new();
    let mut complete = true;
    for repo in consumers {
        match reader.open_prs(repo) {
            Ok(Some(prs)) => all.extend(
                prs.into_iter()
                    .map(|p| (MrRef::new(repo.as_str(), p.number), p)),
            ),
            other => {
                let why = other.err().map(|e| format!("{e:#}"));
                tracing::debug!(repo, error = why, "{CMD}");
                warn(format!("{repo}: cannot list its MRs"));
                complete = false;
            }
        }
    }
    (all, complete)
}

pub fn run(consumers: &[String], options: &Options, config: &Config) -> Result<ExitCode> {
    if let Some(repo) = consumers.iter().find(|r| r.contains(['/', '#'])) {
        bail!("{repo:?} is not a repo's name");
    }
    let by_env = has_token();
    let reader = match by_env {
        true => ForgeReader::from_token_env()?,
        false => ForgeReader::from_env(),
    };
    let writer = match (options.dry_run, by_env) {
        (true, _) => None,
        (false, true) => Some(FjWriter::from_token_env()?),
        (false, false) => Some(FjWriter::from_env()?),
    };
    let common = CommonRepo::scratch()?;
    let master = common.master()?;
    let r = Rerunner {
        config,
        reader,
        writer,
        common,
        master,
        pushes: OnceCell::new(),
    };

    let (mrs, mut complete) = open_mrs(&r.reader, consumers);
    let mut found = false;
    let mut waiting: Vec<(MrRef, String)> = Vec::new();
    for (mr, pr) in mrs {
        match r.outdated(&mr.repo, &pr) {
            Ok(o) => {
                found |= !o.failed.is_empty() || !o.running.is_empty();
                complete &= r.rerun(&mr, &o.failed);
                if !o.running.is_empty() {
                    let jobs = names(&o.running);
                    say(format!("{}: {jobs} still runs", mr.link()));
                    waiting.push((mr, jobs));
                }
            }
            Err(e) => {
                debug(&mr, &e);
                warn(format!("{}: cannot read it", mr.link()));
                complete = false;
            }
        }
    }
    if options.dry_run {
        waiting.clear();
    }

    let deadline = Instant::now() + options.timeout;
    while !waiting.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        sleep(options.interval.min(left));
        waiting.retain(|(mr, _)| match r.outdated_now(mr) {
            Ok(o) => {
                complete &= r.rerun(mr, &o.failed);
                !o.running.is_empty()
            }
            Err(e) => {
                debug(mr, &e);
                true
            }
        });
    }
    for (mr, jobs) in &waiting {
        warn(format!(
            "{}: gave up waiting for {jobs}; rerun it if it fails",
            mr.link()
        ));
        complete = false;
    }
    if complete && !found {
        say("nothing to rerun".into());
    }
    Ok(ExitCode::from(u8::from(!complete)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_job_that_started_after_the_landing_judged_the_new_master() {
        assert!(before_landing(Some(1), Some(2)));
        assert!(before_landing(Some(2), Some(2)));
        assert!(!before_landing(Some(3), Some(2)));
        assert!(before_landing(None, Some(2)));
        assert!(before_landing(Some(3), None));
    }

    #[test]
    fn a_job_name_stays_on_its_line() {
        let job = |name: &str| ActionJob {
            id: 1,
            name: name.into(),
            status: String::new(),
            attempt: 1,
        };
        assert_eq!(
            names(&[job("landing\n::add-path::/x"), job("b")]),
            "landing ::add-path::/x, b"
        );
    }
}
