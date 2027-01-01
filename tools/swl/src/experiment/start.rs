//! `swl experiment start <consumer> [<machine>...]`: each run reads the
//! state, does what it can, and stops at the first step it cannot do,
//! saying what it waits for and for whom.
//!
//! From a workspace whose common checkout is on the experiment's branch,
//! `experiment/<name>`:
//!
//! 1. Checks, before anything is written: the consumer's input (`common-next`,
//!    or `--input common-next-<label>`) is the idle slot (it follows `common`,
//!    or is declared at the branch common is) or runs this branch already; the
//!    machines are in its `common-sets.toml`. Another experiment in the slot
//!    is refused, so is a start branch of the input that starts another, and
//!    so is an input that `flake.nix` does not declare (start adds none).
//! 2. The branch pushed fast-forward.
//! 3. The declared sources of common (the GitHub mirror) waited for, to
//!    have the branch's head.
//! 4. The consumer's start MR ([`ConsumerMrs::start_experiment`]), which the
//!    owner merges. While it is open, its branch makes common's MR a
//!    starting experiment ([`crate::experiment`]).
//! 5. Common's draft MR found, or opened (titled as `swl publish` titles
//!    it) once a consumer's start branch or base locks the branch. Whatever
//!    step 4 ended with.

use std::{path::Path, process::ExitCode};

use anyhow::{Result, anyhow, bail};

use super::{
    BRANCH_PREFIX,
    abandon_mr::SETS_FILE,
    consumer_mr::ConsumerMrs,
    machines::{Opt, set_machines},
};
use crate::{
    config::Config,
    consumers::{COMMON_REPO, mirrors, running_experiments},
    forge::{ForgeWriter, PrExists, PrReader},
    git::{base_branch, git, git_ok, is_ancestor, record_push, short, valid_branch},
    mr_ref::MrRef,
    pin_policy, publish,
    status::Waits,
    step::{
        Options, Rejection, Step, exit, planned, push_rejection, say_waits, settle, waits_code,
    },
    style::Tone,
    workspace::{Checkout, Workspace},
    ws_add::Fetcher,
};

const START: &str = "swl experiment start";

/// The checkout of common in `ws`: a consumer-shaped `swan-lake-common` or
/// a shared `swan-lake-common@<input>`, the one there is.
fn common_checkout(ws: &Workspace) -> Result<&Checkout> {
    let all: Vec<&Checkout> = ws
        .checkouts
        .iter()
        .filter(|c| match &c.shared {
            Some((repo, _)) => repo == COMMON_REPO,
            None => c.name == COMMON_REPO,
        })
        .collect();
    match all.as_slice() {
        [one] => Ok(one),
        [] => bail!(
            "{} has no checkout of {COMMON_REPO}, whose branch is the experiment",
            ws.root.display()
        ),
        many => bail!(
            "{} has {} checkouts of {COMMON_REPO} ({}): swl experiment start takes the one",
            ws.root.display(),
            many.len(),
            many.iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// What `swl experiment start` is asked.
pub struct StartArgs<'a> {
    pub workspace: &'a Path,
    pub consumer: &'a str,
    /// `common-next` or `common-next-<label>`.
    pub input: &'a str,
    pub machines: &'a [String],
    /// What the messages say to rerun.
    pub rerun: String,
}

/// `swl experiment start`.
pub fn run_start(
    config: &Config,
    args: &StartArgs,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    opts: &Options,
) -> Result<ExitCode> {
    let (consumer, input, machines) = (args.consumer, args.input, args.machines);
    if !pin_policy::is_next_name(input) {
        bail!("{input:?} is not an experiment input: common-next or common-next-<label>");
    }
    let ws = Workspace::scan(args.workspace)?;
    let checkout = common_checkout(&ws)?;
    let mrs = ConsumerMrs::new(START, config, reader, writer, opts);
    let steps = &mrs.steps;
    steps.set_rerun(args.rerun.clone());
    let report = &steps.report;
    let dry_run = opts.dry_run;
    let consumers = mrs.consumers()?;
    let c = consumers
        .iter()
        .find(|c| c.name == consumer)
        .ok_or_else(|| {
            anyhow!("{consumer} is not a repo of the swl config whose base locks {COMMON_REPO}")
        })?;
    let base = config.base_for(COMMON_REPO);
    let master = base_branch(base);
    publish::fetch_base(checkout, base)?;
    let b = publish::publishable(checkout, base)?;
    let branch = b.name.as_str();
    if !branch
        .strip_prefix(BRANCH_PREFIX)
        .is_some_and(|name| !name.is_empty())
        || !valid_branch(branch)
    {
        bail!(
            "{}: an experiment's branch is named {BRANCH_PREFIX}<name>, not {branch}: rename it \
             (git branch -m {BRANCH_PREFIX}<name>), then rerun",
            checkout.name
        );
    }
    if git_ok(
        &checkout.dir,
        &["merge-base", "--is-ancestor", "HEAD", base],
    )
    .is_some()
    {
        bail!(
            "{}: {branch} has nothing that {base} does not: no experiment to start",
            checkout.name
        );
    }
    publish::refuse_merged(checkout, COMMON_REPO, &b, reader, writer)?;
    // 1. The slot and the machines.
    let running = match c.next_branch(input) {
        _ if c.idle(config, input) => false,
        Some(at) if at == branch => true,
        Some(at) => bail!(
            "{consumer}'s {input} is not idle: it runs {at}; start {branch} in another slot, \
             {START} {consumer} --input common-next-<label> (an input that {consumer}'s \
             flake.nix declares as {input} is when idle)"
        ),
        None => bail!(
            "{consumer}'s flake.nix declares no {input} at a branch of {COMMON_REPO}; {START} \
             adds none: declare it as the idle slot ({input}.follows = \"common\") in an MR \
             first, then rerun"
        ),
    };
    if !machines.is_empty() {
        let file = format!("{}:{SETS_FILE}", c.head);
        let Some(text) = git_ok(&c.source, &["cat-file", "-e", &file])
            .and_then(|_| git(&c.source, &["show", &file]).ok())
        else {
            bail!("{consumer} has no {SETS_FILE}, which the machines' opt-ins are in");
        };
        set_machines(&text, machines, Opt::In, input)
            .map_err(|e| anyhow!("{consumer}'s {SETS_FILE}: {e:#}"))?;
    }
    if running {
        let locked = c
            .lock
            .pointer(&format!(
                "/nodes/{}/locked/rev",
                crate::lock_change::resolve_path(&c.lock, input)
                    .map_err(|e| anyhow!("{consumer}: {input}: {e}"))?
            ))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        if let Some(rev) = locked
            && !is_ancestor(&checkout.dir, &rev, "HEAD")
        {
            bail!(
                "{}: HEAD does not contain {}, which {consumer}'s {input} locks: pushing it \
                 would drop that rev from {branch} (merge it in first)",
                checkout.name,
                short(&rev)
            );
        }
    }
    if !running && let Some((tip, other)) = mrs.other_start(c, input, branch)? {
        bail!(
            "{consumer}'s swl-experiment-start-{input} at {} starts {other} in {input}: abandon \
             that one first (swl experiment abandon {other}), or start {branch} in another \
             slot, {START} {consumer} --input common-next-<label>",
            short(&tip)
        );
    }
    // 2. The branch.
    report.section(&checkout.name);
    if b.pushed {
        report.step(format!("{branch} is pushed at {}", short(&b.head)));
    } else {
        let what = format!(
            "push {branch} ({}) to origin (fast-forward)",
            short(&b.head)
        );
        if !steps.act(&format!("push {branch}"), &what)? {
            return Ok(planned(
                report,
                &format!("wait for its mirror, {consumer}'s start MR, then its draft MR"),
            ));
        }
        let refspec = format!("{}:refs/heads/{branch}", b.head);
        if let Err(e) = git(&checkout.dir, &["push", "--quiet", "origin", &refspec]) {
            let msg = match push_rejection(&format!("{e:#}")) {
                None => return Err(e.context(format!("pushing {branch}"))),
                Some(Rejection::Moved) => (
                    Waits::Anyone,
                    format!(
                        "origin's {branch} moved: fetch and merge it into {}, then rerun {}",
                        checkout.name,
                        steps.rerun()
                    ),
                ),
                Some(Rejection::Refused(reason)) => (
                    Waits::Owner,
                    format!("the push of {branch} was refused: {reason}"),
                ),
            };
            return Ok(exit(report, msg.0, &msg.1, dry_run));
        }
        record_push(&checkout.dir, branch, &b.head)?;
        report.outcome(Tone::Good, format!("pushed {branch} ({})", short(&b.head)));
    }
    // 3. The mirror.
    let at = format!("{COMMON_REPO} {branch}");
    for url in &mirrors(&consumers) {
        match steps.mirror(&at, url, branch, &b.head)? {
            Step::Done => report.step(format!("{url} has {branch} at {}", short(&b.head))),
            Step::Stop(waits, msg) => return Ok(exit(report, waits, &msg, dry_run)),
            step => bail!("waiting for {url}: an unexpected step {step:?}"),
        }
    }
    // 4. The consumer's start MR.
    report.section(consumer);
    let step = settle(mrs.start_experiment(c, input, branch, &b.head, machines))?;
    match &step {
        Step::Done => {}
        Step::Planned(then) => {
            planned(report, then);
        }
        Step::Stop(waits, msg) => say_waits(report, *waits, msg),
    }
    // 5. Common's draft MR, only once a consumer's base or start branch
    // locks the branch: status then shows it as an experiment's.
    report.section(&checkout.name);
    let lookup = || reader.open_pr_from(COMMON_REPO, master, branch);
    match lookup()? {
        Some(info) => report.step(format!(
            "its MR is {}",
            MrRef::new(COMMON_REPO, info.number).mention()
        )),
        None => {
            let guarded = !running_experiments(config, &Fetcher::new(true))?
                .of_mr(COMMON_REPO, branch)
                .is_empty();
            let extra = format!(
                "\nAn experiment: {consumer} runs it as {input} once its start MR has \
                 merged. To land it, merge this MR; an MR of {consumer} then moves common to it \
                 and restores `{input}.follows = \"common\"`. To give it up, run swl experiment \
                 abandon.\n"
            );
            let (title, body) = publish::title_and_body(checkout, &b, &extra)?;
            let title = format!("WIP: {title}");
            if !guarded && !dry_run {
                report.step(format!(
                    "no draft MR yet: it is opened once {consumer}'s \
                     swl-experiment-start-{input} is pushed"
                ));
            } else if steps.act(
                &format!("open {branch}"),
                &format!("open the draft MR {title:?} of {branch}"),
            )? {
                match writer.create_pr(COMMON_REPO, master, branch, &title, &body) {
                    Ok(info) => report.outcome(
                        Tone::Good,
                        format!(
                            "opened {}: {title}",
                            MrRef::new(COMMON_REPO, info.number).mention()
                        ),
                    ),
                    Err(e) if e.is::<PrExists>() => match lookup()? {
                        Some(info) => report.step(format!(
                            "its MR is {}",
                            MrRef::new(COMMON_REPO, info.number).mention()
                        )),
                        None => return Err(e),
                    },
                    Err(e) => return Err(e),
                }
            }
        }
    }
    report.close();
    Ok(match step {
        _ if dry_run => ExitCode::SUCCESS,
        Step::Done => {
            report.say(
                Tone::Good,
                format!("done: {input} of {consumer} runs {branch}"),
            );
            ExitCode::SUCCESS
        }
        Step::Planned(_) => ExitCode::SUCCESS,
        Step::Stop(waits, _) => ExitCode::from(waits_code(waits)),
    })
}
