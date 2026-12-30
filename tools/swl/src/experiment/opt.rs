//! `swl experiment opt-in`/`opt-out <consumer> <machine>...`: the
//! consumer's MR moving the machines' lines of `common-sets.toml` to the
//! input, a running experiment of its base, or back to `common`
//! ([`Bumper::opt_machines`]); nothing when they are so already.
//! Stateless, like `land`.

use std::process::ExitCode;

use anyhow::{Result, anyhow, bail};

use crate::{
    ancestry::History,
    bump::{self, Bumper, COMMON_REPO, Opt},
    forge::{ForgeWriter, PrReader},
    land::{self, Repeated, Step},
    pin_policy,
    report::Report,
    status::Waits,
    style::Tone,
};

const OPT_IN: &str = "swl experiment opt-in";
const OPT_OUT: &str = "swl experiment opt-out";

/// The end of a run whose last step was `step`, as `land` ends: `done`
/// said when it is done.
fn finish(report: &Report, step: Result<Step>, dry_run: bool, done: &str) -> Result<ExitCode> {
    let step = match step {
        Err(e) => match e.downcast_ref::<Repeated>() {
            Some(r) => Step::Stop(Waits::Nobody, r.0.clone()),
            None => return Err(e),
        },
        Ok(step) => step,
    };
    Ok(match step {
        Step::Done | Step::Progress => {
            report.say(Tone::Good, done);
            ExitCode::SUCCESS
        }
        Step::Planned(then) => land::planned(report, &then),
        Step::Stop(waits, msg) => land::exit(report, waits, &msg, dry_run),
    })
}

/// What `swl experiment opt-in` or `opt-out` is asked.
pub struct OptArgs<'a> {
    pub consumer: &'a str,
    pub input: &'a str,
    pub machines: &'a [String],
    pub opt: Opt,
    /// What the messages say to rerun.
    pub rerun: String,
}

/// `swl experiment opt-in` and `opt-out`.
pub fn run_opt(
    config: &crate::config::Config,
    args: &OptArgs,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    history: &dyn History,
    opts: &bump::Options,
) -> Result<ExitCode> {
    let (consumer, input) = (args.consumer, args.input);
    if !pin_policy::is_next_name(input) {
        bail!("{input:?} is not an experiment input: common-next or common-next-<label>");
    }
    let cmd = match args.opt {
        Opt::In => OPT_IN,
        Opt::Out => OPT_OUT,
    };
    let bumper = Bumper::new(cmd, config, reader, writer, history, opts);
    bumper.lander().set_rerun(args.rerun.clone());
    let report = &bumper.lander().report;
    let consumers = bumper.consumers()?;
    let target = bumper.experiment_target(&consumers)?;
    let c = consumers
        .iter()
        .find(|c| c.name == consumer)
        .ok_or_else(|| {
            anyhow!("{consumer} is not a repo of the swl config whose base locks {COMMON_REPO}")
        })?;
    report.section(consumer);
    let step = bumper.opt_machines(c, input, &target.branch, args.machines, args.opt);
    let done = match args.opt {
        Opt::In => format!("done: {} on {input}", args.machines.join(", ")),
        Opt::Out => format!("done: {} not on {input}", args.machines.join(", ")),
    };
    finish(report, step, opts.land.dry_run, &done)
}
