//! `swl experiment opt-in`/`opt-out <consumer> <machine>...`: the
//! consumer's MR moving the machines' lines of `common-sets.toml` to the
//! input, a running experiment of its base, or back to `common`
//! ([`ConsumerMrs::opt_machines`]); nothing when they are so already.

use std::process::ExitCode;

use anyhow::{Result, anyhow, bail};

use super::{consumer_mr::ConsumerMrs, machines::Opt};
use crate::{
    config::Config,
    consumers::COMMON_REPO,
    forge::{ForgeWriter, PrReader},
    pin_policy,
    step::{Options, Step, exit, planned, settle},
};

const OPT_IN: &str = "swl experiment opt-in";
const OPT_OUT: &str = "swl experiment opt-out";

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
    config: &Config,
    args: &OptArgs,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    opts: &Options,
) -> Result<ExitCode> {
    let (consumer, input) = (args.consumer, args.input);
    if !pin_policy::is_next_name(input) {
        bail!("{input:?} is not an experiment input: common-next or common-next-<label>");
    }
    let cmd = match args.opt {
        Opt::In => OPT_IN,
        Opt::Out => OPT_OUT,
    };
    let mrs = ConsumerMrs::new(cmd, config, reader, writer, opts);
    mrs.steps.set_rerun(args.rerun.clone());
    let report = &mrs.steps.report;
    let consumers = mrs.consumers()?;
    let c = consumers
        .iter()
        .find(|c| c.name == consumer)
        .ok_or_else(|| {
            anyhow!("{consumer} is not a repo of the swl config whose base locks {COMMON_REPO}")
        })?;
    report.section(consumer);
    let step = settle(mrs.opt_machines(c, input, args.machines, args.opt))?;
    Ok(match step {
        Step::Done => ExitCode::SUCCESS,
        Step::Planned(then) => planned(report, &then),
        Step::Stop(waits, msg) => exit(report, waits, &msg, opts.dry_run),
    })
}
