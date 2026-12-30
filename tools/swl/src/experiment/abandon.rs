//! `swl experiment abandon [<experiment>]`: a running (or starting)
//! experiment is given up. Stateless, like `land`: each run reads the
//! state, does what it can, and stops at the first step it cannot do; rerun
//! it, naming the experiment once no consumer runs it any more.
//!
//! 0. Checks: the experiment, named as `swl experiment promote` names it;
//!    its common MR open while a consumer's base or start branch locks its
//!    branch, or closed on a rerun of one a base once locked. A merged MR
//!    is refused: it landed.
//! 1. Common's MR closed (the forge refusing it waits for the owner).
//! 2. Each consumer: a start branch that starts it closed and deleted
//!    ([`Bumper::drop_start`]); where its base locks it, its abandon MR
//!    ([`Bumper::abandon_experiment`]): the inputs back to the idle slot
//!    (following `common` where that is declared at master, else at its
//!    rev), their machines in `common-sets.toml` back on `common`, merged
//!    when green.
//! 3. Once its MR is closed: the experiment's branch and the
//!    `swan-lake-next…` fork branches its commits declare (those of its
//!    MR's head not in master) deleted once no base lock references them
//!    ([`Forks::cleanup`]), as promote's cleanup; the others are left, for
//!    a later run.
//!
//! The fork branches are not moved, nor the machines: deploying them back
//! on `common` is the owner's.

use std::process::ExitCode;

use anyhow::{Result, bail};

use super::{
    RunningExperiments, START_BRANCH_PREFIX,
    cleanup::without_kept_forks,
    promote::{Promoter, next_branches_in},
};
use crate::{
    ancestry::History,
    bump::{self, COMMON_REPO, rev_parse},
    config::Config,
    forge::{CloseOutcome, ForgeWriter, PrReader, PrState},
    fork::{Candidate, CommonState, Forks, ForksOutcome},
    git::{git, short},
    github::GitHub,
    land::{self, Repeated, Step},
    mr_ref::MrRef,
    status::Waits,
    style::{self, Tone},
    ws_add::Fetcher,
};

const CMD: &str = "swl experiment abandon";

/// `swl experiment abandon [<experiment>]`.
pub fn run(
    config: &Config,
    experiment: Option<&str>,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    history: &dyn History,
    opts: &bump::Options,
) -> Result<ExitCode> {
    let dry_run = opts.land.dry_run;
    let p = Promoter::new(CMD, config, reader, writer, history, opts, false)?;
    p.fetch()?;
    let consumers = p.bumper.consumers()?;
    let target = p.bumper.experiment_target(&consumers)?;
    let bases = consumers.iter().map(|c| (c.name.as_str(), c.lock()));
    let mut running = RunningExperiments::of(config, bases, &target.branch);
    bump::add_starting(
        config,
        &consumers,
        &Fetcher::new(true),
        &target.branch,
        &mut running,
    )?;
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
            if inputs.is_empty() && !p.was_experiment(&branch, &consumers, &target.branch)? =>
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
    p.lander().set_rerun(rerun.clone());
    let report = &p.lander().report;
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
    let master_tip = p
        .tracking(&p.master)
        .ok_or_else(|| anyhow::anyhow!("{}/{} is not known", p.remote, p.master))?;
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
            for (input, _) in p.bumper.starts_of(c, &branch)? {
                mrs.push(format!("{}'s start MR of {input} closed", c.name));
            }
        }
        report.step(format!(
            "2. abandon MRs, each merged when green: {}",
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
    let mut planned = false;
    let mut errors = Vec::new();
    // 1. Common's MR.
    report.section_mr(&mr, &[]);
    let closed = match info.state {
        PrState::Open => {
            let what = format!("close {which} without merging it ({branch} stays until cleanup)");
            match p.lander().act(&format!("close {which}"), &what)? {
                false => {
                    planned = true;
                    false
                }
                true => match writer.close_pr(COMMON_REPO, info.number)? {
                    CloseOutcome::Closed => {
                        report.outcome(Tone::Good, format!("closed {which}"));
                        true
                    }
                    CloseOutcome::Refused(why) => {
                        // The consumers' steps wait: with their MRs merged
                        // and this one open, nothing would guard it from
                        // `swl land` any more.
                        let msg = format!(
                            "close {} on the forge (the forge refused: {why}); then rerun \
                             {rerun}, which then abandons it in the consumers",
                            mr.mention()
                        );
                        return Ok(land::exit(report, Waits::Owner, &msg, dry_run));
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
        let starts = p.bumper.starts_of(c, &branch)?;
        let locks = !c.inputs_at(&branch).is_empty();
        if starts.is_empty() && !locks {
            continue;
        }
        report.section(&c.name);
        let mut steps = Vec::new();
        for (input, tip) in &starts {
            let step = p.bumper.drop_start(c, input, &branch, tip);
            if !matches!(step, Ok(Step::Done | Step::Progress)) {
                starts_left.push(format!("{}'s {START_BRANCH_PREFIX}{input}", c.name));
            }
            steps.push(step);
        }
        if locks {
            steps.push(p.bumper.abandon_experiment(c, &branch, &p.src));
        }
        for step in steps {
            let step = match step {
                Err(e) => match e.downcast_ref::<Repeated>() {
                    Some(r) => Step::Stop(Waits::Nobody, r.0.clone()),
                    None => {
                        errors.push(format!("{}: {e:#}", c.name));
                        continue;
                    }
                },
                Ok(step) => step,
            };
            match step {
                Step::Done | Step::Progress => {}
                Step::Planned(then) => {
                    land::planned(report, &then);
                    planned = true;
                }
                Step::Stop(waits, msg) => {
                    land::say_waits(report, waits, &msg);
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
        let common = CommonState::read(config, CMD)?;
        let forks = Forks::new(CMD, config, GitHub::from_env(), dry_run);
        forks.cleanup(&common, reader, &candidates)?;
        forks.report.close();
        left = forks.left();
        match forks.outcome() {
            ForksOutcome::Failed(e) => errors.extend(e),
            ForksOutcome::Stopped(w) => stops.push(w),
            ForksOutcome::Planned => planned = true,
            ForksOutcome::Done => {}
        }
        if !dry_run {
            report.section(format!("{COMMON_REPO} {branch}"));
            p.mirror_check(&branch, &target.mirrors);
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
        if !planned {
            report.say(Tone::Plain, "dry run, nothing was written");
        }
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(code) = stops.iter().map(|w| land::waits_code(*w)).min() {
        return Ok(ExitCode::from(code));
    }
    report.say(Tone::Good, format!("done: {branch} abandoned"));
    Ok(ExitCode::SUCCESS)
}
