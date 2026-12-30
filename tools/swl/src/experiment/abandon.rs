//! `swl experiment abandon [<experiment>]`: a running (or starting) experiment
//! is given up. Each run reads the state, does what it can, and stops at the
//! first step it cannot do; rerun it, naming the experiment once no consumer
//! runs it any more.
//!
//! 0. Checks: the experiment, named by its MR or branch, or the one that is
//!    running; its common MR open while a consumer's base or start branch
//!    locks its branch, or closed on a rerun of one a base once locked. A
//!    merged MR is refused: it landed.
//! 1. Common's MR closed (the forge refusing it waits for the owner).
//! 2. Each consumer: a start branch that starts it closed and deleted
//!    ([`ConsumerMrs::drop_start`]); where its base locks it, its abandon MR
//!    ([`ConsumerMrs::abandon_experiment`]), which the owner merges.
//! 3. Once its MR is closed: the experiment's branch and the `swan-lake-next…`
//!    fork branches its commits declare (those of its MR's head not in master)
//!    deleted once no base lock references them ([`Forks::cleanup`]); the
//!    others are left, for a later run.
//!
//! The fork branches are not moved, nor the machines: deploying them back
//! on `common` is the owner's.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, anyhow, bail};

use super::{
    RunningExperiments, START_BRANCH_PREFIX,
    cleanup::{fork_key, without_kept_forks},
    consumer_mr::ConsumerMrs,
};
use crate::{
    ancestry, check,
    config::Config,
    consumers::{COMMON_REPO, Consumer, experiments_of, mirrors},
    forge::{CloseOutcome, ForgeWriter, PrInfo, PrReader, PrState},
    fork::{Candidate, CommonState, Forks, ForksOutcome, NEXT, Repo, declared_fork_branches},
    git::{base_branch, git, git_ok, rev_parse, short, valid_branch},
    github::GitHub,
    mr_ref::MrRef,
    report::Report,
    status::Waits,
    step::{Options, Step, exit, planned, say_waits, settle, waits_code},
    style::{self, Tone},
    ws_add::{Fetcher, base_remote},
};

const CMD: &str = "swl experiment abandon";

/// The `swan-lake-next/<X>` fork branches that `flake.lock` declares at
/// any commit of `base..tip` in the repo at `src`, once each.
fn next_branches_in(src: &Path, base: &str, tip: &str) -> Result<Vec<(Repo, String)>> {
    let revs = git(src, &["rev-list", &format!("{base}..{tip}")])?;
    let mut blobs = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for rev in revs.lines() {
        let Some(blob) = git_ok(
            src,
            &["rev-parse", "--verify", "-q", &format!("{rev}:flake.lock")],
        ) else {
            continue;
        };
        if !blobs.insert(blob) {
            continue;
        }
        let Some(lock) = check::lock_at(src, rev)? else {
            continue;
        };
        for fb in declared_fork_branches(&lock)? {
            if fb.1.strip_prefix(NEXT).is_some_and(|x| x.len() > 1) && seen.insert(fork_key(&fb)) {
                out.push(fb);
            }
        }
    }
    Ok(out)
}

/// One run on common's source.
pub(super) struct Abandon<'a> {
    pub(super) mrs: ConsumerMrs<'a>,
    pub(super) src: PathBuf,
    pub(super) remote: String,
    master: String,
}

impl<'a> Abandon<'a> {
    fn new(
        config: &'a Config,
        reader: &'a dyn PrReader,
        writer: &'a dyn ForgeWriter,
        opts: &'a Options,
    ) -> Result<Self> {
        let rc = config.repo(COMMON_REPO)?;
        let base = rc.base();
        let remote = base_remote(&rc.source, base)?.with_context(|| {
            format!(
                "{COMMON_REPO}: its base {base} names no remote of {}",
                rc.source.display()
            )
        })?;
        Ok(Self {
            mrs: ConsumerMrs::new(CMD, config, reader, writer, opts),
            src: rc.source.clone(),
            remote,
            master: base_branch(base).to_string(),
        })
    }

    pub(super) fn report(&self) -> &Report {
        &self.mrs.steps.report
    }

    /// The experiment that `arg` names (`swan-lake-common#N`, or a branch
    /// of common), else the one running experiment: its branch and its MR
    /// into master, which it must have.
    fn resolve(&self, arg: Option<&str>, running: &RunningExperiments) -> Result<(String, PrInfo)> {
        let cmd = CMD;
        let (branch, info) = match arg {
            None => {
                let all: Vec<&String> = running.iter().map(|(b, _)| b).collect();
                let branch = match all.as_slice() {
                    [one] => (*one).clone(),
                    [] => bail!(
                        "no experiment is running (no consumer's base locks a branch of \
                         {COMMON_REPO} as common-next…): name it, {cmd} <{COMMON_REPO}#MR or \
                         branch>"
                    ),
                    many => bail!(
                        "{} experiments are running ({}): name one, {cmd} <branch>",
                        many.len(),
                        many.iter()
                            .map(|b| b.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                };
                let info = self
                    .mrs
                    .reader
                    .pr_of_branch(COMMON_REPO, &self.master, &branch)?;
                (branch, info)
            }
            Some(arg) => match arg.split_once('#') {
                Some((repo, n)) => {
                    let n: u64 = n
                        .parse()
                        .ok()
                        .filter(|n| *n > 0 && repo == COMMON_REPO)
                        .ok_or_else(|| {
                            anyhow!("{arg:?} is not {COMMON_REPO}#<MR> or a branch of it")
                        })?;
                    let info = self
                        .mrs
                        .reader
                        .pr(COMMON_REPO, n)?
                        .ok_or_else(|| anyhow!("{arg}: {}", self.mrs.reader.not_found()))?;
                    if info.head_ref.starts_with("refs/") {
                        bail!(
                            "{arg}: its branch is gone, and the forge does not say its name: \
                             name the branch, {cmd} <branch>"
                        );
                    }
                    (info.head_ref.clone(), Some(info))
                }
                None => {
                    if !valid_branch(arg) || arg == self.master {
                        bail!("{arg:?} is not an experiment branch of {COMMON_REPO}");
                    }
                    let info = self
                        .mrs
                        .reader
                        .pr_of_branch(COMMON_REPO, &self.master, arg)?;
                    (arg.to_string(), info)
                }
            },
        };
        let Some(info) = info else {
            bail!(
                "{branch} has no MR into {}: open one (swl experiment start does), then rerun \
                 {cmd}",
                self.master
            );
        };
        if info.base_ref.as_deref() != Some(self.master.as_str()) {
            bail!(
                "{} merges into {}, not {}",
                MrRef::new(COMMON_REPO, info.number).mention(),
                info.base_ref
                    .as_deref()
                    .unwrap_or("a branch the forge does not name"),
                self.master
            );
        }
        Ok((branch, info))
    }

    /// Whether a consumer's base ever locked `branch` as a `common-next…`
    /// input: a commit of its history (by `git log -S`, from its base
    /// head) that adds or removes `"ref": "<branch>"` in `flake.lock`, at
    /// which (or at whose parent) the lock runs it as an experiment.
    fn was_experiment(&self, branch: &str, consumers: &[Consumer]) -> Result<bool> {
        let needle = format!("-S\"ref\": \"{branch}\"");
        for c in consumers {
            let commits = git(
                &c.source,
                &["log", "--format=%H", &needle, &c.head, "--", "flake.lock"],
            )?;
            for commit in commits.lines() {
                for rev in [commit.to_string(), format!("{commit}^")] {
                    let Some(lock) = check::lock_at(&c.source, &rev).ok().flatten() else {
                        continue;
                    };
                    let running =
                        RunningExperiments::of(self.mrs.config, [(c.name.as_str(), &lock)]);
                    if !running.of_mr(COMMON_REPO, branch).is_empty() {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    /// After cleanup: a deleted experiment branch that a declared source
    /// (the GitHub mirror) still has is reported; its push mirror deletes it
    /// on its next sync.
    fn mirror_check(&self, branch: &str, mirrors: &BTreeSet<String>) {
        let refname = format!("refs/heads/{branch}");
        match ancestry::remote_refs(&self.remote_url(), &[&refname]) {
            Ok(refs) if refs.is_empty() => {}
            _ => return,
        }
        for url in mirrors {
            if let Ok(refs) = ancestry::remote_refs(url, &[&refname])
                && !refs.is_empty()
            {
                self.report().warn(format!(
                    "{url} still has {branch}, which {} does not: its mirror deletes it on its \
                     next sync, or delete it there by hand",
                    self.remote
                ));
            }
        }
    }

    /// The URL of common's remote.
    fn remote_url(&self) -> String {
        git(&self.src, &["remote", "get-url", &self.remote]).unwrap_or_default()
    }
}

/// `swl experiment abandon [<experiment>]`.
pub fn run(
    config: &Config,
    experiment: Option<&str>,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    opts: &Options,
) -> Result<ExitCode> {
    let dry_run = opts.dry_run;
    let p = Abandon::new(config, reader, writer, opts)?;
    let fetcher = Fetcher::new(true);
    fetcher.fetch(&p.src, &p.remote)?;
    let consumers = p.mrs.consumers()?;
    let running = experiments_of(config, &consumers, &fetcher)?;
    let (branch, info) = p.resolve(experiment, &running)?;
    let mr = MrRef::new(COMMON_REPO, info.number);
    let which = mr.link();
    let inputs = running.of_mr(COMMON_REPO, &branch).to_vec();
    match &info.state {
        PrState::Merged { merge_commit } => bail!(
            "{} ({branch}) is merged as {}: it landed, there is nothing to abandon",
            mr.mention(),
            short(merge_commit)
        ),
        PrState::Open if inputs.is_empty() => bail!(
            "{} ({branch}) is not a running experiment: no consumer's base or start branch \
             locks {branch} as common-next…; {CMD} abandons only that (close an ordinary MR on \
             the forge)",
            mr.mention()
        ),
        PrState::ClosedUnmerged
            if inputs.is_empty() && !p.was_experiment(&branch, &consumers)? =>
        {
            bail!(
                "{} ({branch}) was never a running experiment: no consumer's base ever locked \
                 {branch} as common-next…; {CMD} cleans up only after an experiment",
                mr.mention()
            )
        }
        _ => {}
    }
    let rerun = format!("{CMD} {branch}");
    p.mrs.steps.set_rerun(rerun.clone());
    let report = p.report();
    report.section(format!("experiment {branch}"));
    report.introduce(&mr);
    report.step(format!("its MR: {which} ({})", info.state.describe()));
    if inputs.is_empty() {
        report.step("no consumer's base or start branch locks it any more");
    }
    for i in &inputs {
        let at = i.rev.as_deref().map_or("(no full rev)", short);
        report.step(format!("locked by {i} at {at}"));
    }
    let master_tip = rev_parse(&p.src, &format!("refs/remotes/{}/{}", p.remote, p.master))
        .ok_or_else(|| anyhow!("{}/{} is not known", p.remote, p.master))?;
    if rev_parse(&p.src, &info.head_sha).is_none() {
        let refspec = format!("refs/pull/{}/head", info.number);
        let _ = git(&p.src, &["fetch", "--quiet", &p.remote, &refspec]);
    }
    let head = rev_parse(&p.src, &info.head_sha);
    let mut candidates = vec![Candidate::Common(branch.clone())];
    match &head {
        Some(h) => {
            for (repo, b) in next_branches_in(&p.src, &master_tip, h)? {
                candidates.push(Candidate::Fork(repo, b));
            }
        }
        None => report.warn(format!(
            "{which}'s head {} is not known here: its fork branches are not candidates (swl fork \
             cleanup takes them by name)",
            short(&info.head_sha)
        )),
    }
    if dry_run {
        report.section("plan");
        report.introduce(&mr);
        report.step(format!("1. close {which}"));
        let mut mrs = Vec::new();
        for c in &consumers {
            let ins = c.inputs_at(&branch);
            if !ins.is_empty() {
                mrs.push(format!("{} ({})", c.name, ins.join(", ")));
            }
            for (input, _) in p.mrs.starts_of(c, &branch)? {
                mrs.push(format!("{}'s start MR of {input} closed", c.name));
            }
        }
        report.step(format!(
            "2. abandon MRs, which the owner merges: {}",
            match mrs.is_empty() {
                true => "none".to_string(),
                false => mrs.join(", "),
            }
        ));
        let names: Vec<String> =
            without_kept_forks(&p, &consumers, info.number, &branch, candidates.clone())?
                .iter()
                .map(|c| match c {
                    Candidate::Common(b) => b.clone(),
                    Candidate::Fork(r, b) => format!("{r} {b}"),
                })
                .collect();
        report.end(
            Tone::Plain,
            format!(
                "3. delete, once no base lock references them: {}",
                names.join(", ")
            ),
        );
    }
    let mut stops = Vec::new();
    let mut writes_planned = false;
    let mut errors = Vec::new();
    // 1. Common's MR.
    report.section_mr(&mr);
    let closed = match info.state {
        PrState::Open => {
            let what = format!("close {which} without merging it ({branch} stays until cleanup)");
            match p.mrs.steps.act(&format!("close {which}"), &what)? {
                false => {
                    writes_planned = true;
                    false
                }
                true => match writer.close_pr(COMMON_REPO, info.number)? {
                    CloseOutcome::Closed => {
                        report.outcome(Tone::Good, format!("closed {which}"));
                        true
                    }
                    CloseOutcome::Refused(why) => {
                        let msg = format!(
                            "close {} on the forge (the forge refused: {why}); then rerun \
                             {rerun}, which then abandons it in the consumers",
                            mr.mention()
                        );
                        return Ok(exit(report, Waits::Owner, &msg, dry_run));
                    }
                },
            }
        }
        _ => {
            report.step(format!("{which} is closed"));
            true
        }
    };
    // 2. The consumers. Their start branches must be gone before the
    // cleanup: their locks are no references, and one merged later would
    // lock deleted branches.
    let mut starts_left = Vec::new();
    for c in &consumers {
        let starts = p.mrs.starts_of(c, &branch)?;
        let locks = !c.inputs_at(&branch).is_empty();
        if starts.is_empty() && !locks {
            continue;
        }
        report.section(&c.name);
        let mut steps = Vec::new();
        for (input, tip) in &starts {
            let step = p.mrs.drop_start(c, input, &branch, tip);
            if !matches!(step, Ok(Step::Done)) {
                starts_left.push(format!("{}'s {START_BRANCH_PREFIX}{input}", c.name));
            }
            steps.push(step);
        }
        if locks {
            steps.push(p.mrs.abandon_experiment(c, &branch));
        }
        for step in steps {
            match settle(step) {
                Err(e) => errors.push(format!("{}: {e:#}", c.name)),
                Ok(Step::Done) => {}
                Ok(Step::Planned(then)) => {
                    planned(report, &then);
                    writes_planned = true;
                }
                Ok(Step::Stop(waits, msg)) => {
                    say_waits(report, waits, &msg);
                    stops.push(waits);
                }
            }
        }
    }
    // 3. Cleanup, once common's MR is closed (an open MR's branch stays)
    // and no start branch starts it.
    report.section("cleanup");
    report.introduce(&mr);
    let mut left = 0;
    if !closed {
        report.end(
            Tone::Plain,
            format!("waits for {which} to be closed: the branch of an open MR stays"),
        );
    } else if !starts_left.is_empty() {
        report.end(
            Tone::Plain,
            format!(
                "waits for {} to be closed and deleted: a start MR merged later would lock \
                 deleted branches",
                starts_left.join(", ")
            ),
        );
    } else {
        let candidates = without_kept_forks(&p, &consumers, info.number, &branch, candidates)?;
        report.close();
        let common = CommonState::read(config)?;
        let forks = Forks::new(CMD, config, GitHub::from_env(), dry_run);
        forks.cleanup(&common, reader, &candidates)?;
        forks.report.close();
        left = forks.left();
        match forks.outcome() {
            ForksOutcome::Failed(e) => errors.extend(e),
            ForksOutcome::Stopped(w) => stops.push(w),
            ForksOutcome::Planned => writes_planned = true,
            ForksOutcome::Done => {}
        }
        if !dry_run {
            report.section(format!("{COMMON_REPO} {branch}"));
            p.mirror_check(&branch, &mirrors(&consumers));
        }
    }
    report.close();
    for e in &errors {
        style::tell(CMD, Tone::Error, format!("error: {e}"));
    }
    if !errors.is_empty() {
        return Ok(ExitCode::from(2));
    }
    if left > 0 {
        report.say(
            Tone::Plain,
            format!("{left} branch(es) still referenced are left: a later {rerun} deletes them"),
        );
    }
    if dry_run {
        if !writes_planned {
            report.say(Tone::Plain, "dry run, nothing was written");
        }
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(code) = stops.iter().map(|w| waits_code(*w)).min() {
        return Ok(ExitCode::from(code));
    }
    report.say(Tone::Good, format!("done: {branch} abandoned"));
    Ok(ExitCode::SUCCESS)
}
