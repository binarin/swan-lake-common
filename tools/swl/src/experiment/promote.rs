//! `swl experiment promote [<experiment>]`: a running experiment becomes
//! current with no hand step. Stateless, like `land`: each run reads the
//! state (common's source, the consumers' bases, the forge, the forks),
//! does what it can, and stops at the first step it cannot do, saying what
//! it waits for and for whom. Rerun it to continue.
//!
//! 0. Checks: the experiment's branch and its common MR (open while a
//!    consumer's base locks the branch, or merged on a rerun), the
//!    consumers' inputs that lock it, and a warning for the machines of
//!    their `common-sets.toml` still on `common`.
//! 1. While the MR is open: master merged into the branch when it is
//!    ahead ([`Bumper::level`], its `swan-lake-next…` inputs left at their
//!    revs); the head's CI waited for.
//! 2. The fork branches the branch declares at `swan-lake-next/<X>` as
//!    `swan-lake-current/<X>` at the revs it locks ([`Forks::promote`]).
//! 3. The URL flip: a commit on the branch declaring those inputs at
//!    `swan-lake-current…`, their lock nodes moved with them at the same
//!    revs ([`flipped_lock`]); pushed fast-forward; CI waited for.
//! 4. The MR merged by fast-forward (or with `--direct`, the owner's push),
//!    keeping its branch; common promoted; its declared sources waited for.
//! 5. Each consumer, at the promoted branch's tip: an end MR where its base
//!    locks the experiment ([`Bumper::end_experiment`]), else a bump MR
//!    ([`Bumper::bump_consumer`]); merged when green, as `bump` merges.
//! 6. The experiment's branch, the `swan-lake-next…` fork branches its
//!    commits declared and the `swan-lake-current…` ones it replaced
//!    ([`Promoter::candidates`]) deleted once no base lock references them
//!    ([`Forks::cleanup`]); the others are left, for a later run.
//!
//! `land` refuses an experiment's MR ([`crate::land::experiment_refusal`]);
//! promote merges it through [`Lander::merge`], below that guard.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use super::{ExperimentInput, RunningExperiments, cleanup::without_kept_forks};
use crate::{
    ancestry::{self, History, Source},
    bump::{self, Bumper, COMMON_REPO, SETS_FILE, Scratch, base_branch, is_ancestor, rev_parse},
    check,
    config::Config,
    flake_text,
    forge::{CiState, ForgeWriter, PrInfo, PrReader, PrState},
    fork::{self, Candidate, CommonState, Forks, ForksOutcome, Repo, declared_fork_branches},
    git::{git, git_ok, record_push, short, valid_branch},
    github::GitHub,
    land::{self, Lander, Rejection, Repeated, Step, push_rejection, stop},
    lock_change,
    mr_ref::MrRef,
    nix::Nix,
    status::Waits,
    style::{self, Tone},
    ws_add::{Fetcher, base_remote},
};

const CMD: &str = "swl experiment promote";

/// Passes over common's steps before giving up in one run: each that
/// writes reads the state again.
const MAX_PASSES: usize = 20;

/// The subject of the flip commit on the experiment's `branch`.
fn flip_subject(branch: &str) -> String {
    format!(
        "swl: experiment {branch}: its {} inputs at {}",
        fork::NEXT,
        fork::CURRENT
    )
}

/// The `swan-lake-current…` ref for an experiment's `swan-lake-next…` ref
/// (`swan-lake-next` or `swan-lake-next/<X>`); `None` for another.
fn current_ref(next: &str) -> Option<String> {
    let rest = next.strip_prefix(fork::NEXT)?;
    (rest.is_empty() || rest.starts_with('/') && rest.len() > 1)
        .then(|| format!("{}{rest}", fork::CURRENT))
}

/// A root input of the experiment's lock declared at a `swan-lake-next…`
/// ref: flipped to `swan-lake-current…` at its locked rev.
#[derive(Debug, Clone)]
struct Flip {
    name: String,
    /// Its lock node's key.
    key: String,
    next: String,
    current: String,
    rev: String,
    locked: Value,
}

/// The root inputs of `lock` declared at a `swan-lake-next…` ref.
fn flips_of(lock: &Value) -> Result<Vec<Flip>> {
    let mut out = Vec::new();
    for (name, edge) in lock_change::root_inputs(lock)? {
        let Some(key) = edge.as_str() else { continue };
        let node = &lock["nodes"][key];
        let Some(next) = node.pointer("/original/ref").and_then(Value::as_str) else {
            continue;
        };
        let Some(current) = current_ref(next) else {
            continue;
        };
        let rev = node
            .pointer("/locked/rev")
            .and_then(Value::as_str)
            .filter(|r| crate::git::is_rev(r))
            .ok_or_else(|| anyhow!("{name} has no full locked rev"))?;
        out.push(Flip {
            name,
            key: key.to_string(),
            next: next.to_string(),
            current,
            rev: rev.to_string(),
            locked: node["locked"].clone(),
        });
    }
    Ok(out)
}

/// `lock` with each of `flips` declared at its `swan-lake-current…` ref:
/// its node's `original` replaced by `originals` (as nix parses the new
/// declaration), and a git source's `locked.ref` with it; the revs, and
/// everything else, unchanged. That is what `nix flake lock` locks for the
/// same revs, without fetching anything.
fn flipped_lock(
    lock: &Value,
    flips: &[Flip],
    originals: &BTreeMap<String, Value>,
) -> Result<Value> {
    let mut new = lock.clone();
    for f in flips {
        let original = originals
            .get(&f.name)
            .ok_or_else(|| anyhow!("{}: no new declaration", f.name))?;
        let mut want = lock["nodes"][&f.key]["original"].clone();
        want["ref"] = f.current.as_str().into();
        if *original != want {
            bail!(
                "{}: flake.nix now declares {original}, not {want}, its ref alone moved",
                f.name
            );
        }
        let node = &mut new["nodes"][&f.key];
        node["original"] = original.clone();
        if node["locked"].get("ref").is_some() {
            node["locked"]["ref"] = f.current.as_str().into();
        }
    }
    let names: Vec<String> = flips.iter().map(|f| f.name.clone()).collect();
    lock_change::verify(lock, &new, &names)?;
    Ok(new)
}

/// `owner/repo branch`, lower-cased, to compare fork branches.
pub(super) fn fork_key((repo, branch): &(Repo, String)) -> String {
    format!("{repo} {branch}").to_ascii_lowercase()
}

/// Whether `branch` is `<prefix>/<X>`: the fork branches that cleanup
/// deletes (a bare `swan-lake-current` is the forks' own, never deleted).
fn below(prefix: &str, branch: &str) -> bool {
    branch
        .strip_prefix(prefix)
        .and_then(|r| r.strip_prefix('/'))
        .is_some_and(|x| !x.is_empty())
}

/// The fork branches that the experiment replaced: those at a
/// `swan-lake-current/<X>` ref that common's master declared before it
/// (`before`) and `after` (the landed or flipped lock) does not.
fn replaced_branches(before: &Value, after: &Value) -> Result<Vec<(Repo, String)>> {
    let keep: BTreeSet<String> = declared_fork_branches(after)?
        .iter()
        .map(fork_key)
        .collect();
    Ok(declared_fork_branches(before)?
        .into_iter()
        .filter(|(_, b)| below(fork::CURRENT, b))
        .filter(|fb| !keep.contains(&fork_key(fb)))
        .collect())
}

/// The `swan-lake-next/<X>` fork branches that `flake.lock` declares at
/// any commit of `base..tip` in the repo at `src`, once each.
pub(super) fn next_branches_in(src: &Path, base: &str, tip: &str) -> Result<Vec<(Repo, String)>> {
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
            if below(fork::NEXT, &fb.1) && seen.insert(fork_key(&fb)) {
                out.push(fb);
            }
        }
    }
    Ok(out)
}

/// The experiment as read at the start: its branch, its MR, and the
/// consumers' inputs that lock it.
struct Experiment {
    branch: String,
    number: u64,
    inputs: Vec<ExperimentInput>,
}

impl Experiment {
    fn mr(&self) -> MrRef {
        MrRef::new(COMMON_REPO, self.number)
    }

    /// Its MR, as [`MrRef::link`] says it.
    fn which(&self) -> String {
        self.mr().link()
    }
}

/// The experiment's MR merged, promoted and in the declared sources.
struct Landed {
    /// Its merge commit.
    merged: String,
    /// The promoted branch's tip, which has it: what the consumers move to.
    target: String,
    /// Where the experiment's commits begin, as the forge says (its MR's
    /// merge base) or the branch's last levelling tells.
    base: Option<String>,
}

/// Where common's steps (1 to 4) ended in a pass.
enum Pass {
    Step(Step),
    /// The fork step stopped, and said so already.
    Said(Waits),
    Landed(Landed),
}

pub(super) struct Promoter<'a> {
    /// The command, which the messages name.
    pub(super) cmd: &'static str,
    config: &'a Config,
    pub(super) reader: &'a dyn PrReader,
    history: &'a dyn History,
    dry_run: bool,
    /// `--direct`: common's MR is landed by the owner's push.
    direct: bool,
    pub(super) bumper: Bumper<'a>,
    pub(super) src: PathBuf,
    pub(super) remote: String,
    pub(super) master: String,
}

impl<'a> Promoter<'a> {
    /// The steps of one run of `cmd` (`swl experiment promote` or
    /// `abandon`) on common's source; `direct` lands common's MR by the
    /// owner's push.
    pub(super) fn new(
        cmd: &'static str,
        config: &'a Config,
        reader: &'a dyn PrReader,
        writer: &'a dyn ForgeWriter,
        history: &'a dyn History,
        opts: &'a bump::Options,
        direct: bool,
    ) -> Result<Self> {
        let rc = config.repo(COMMON_REPO)?;
        let base = rc.base();
        let Some(remote) = base_remote(&rc.source, base)? else {
            bail!(
                "{COMMON_REPO}: its base {base} names no remote of {}",
                rc.source.display()
            );
        };
        Ok(Self {
            cmd,
            config,
            reader,
            history,
            dry_run: opts.land.dry_run,
            direct,
            bumper: Bumper::new(cmd, config, reader, writer, history, opts),
            src: rc.source.clone(),
            remote,
            master: base_branch(base).to_string(),
        })
    }

    pub(super) fn config(&self) -> &'a Config {
        self.config
    }

    pub(super) fn lander(&self) -> &Lander<'a> {
        self.bumper.lander()
    }

    pub(super) fn fetch(&self) -> Result<()> {
        Fetcher::new(true).fetch(&self.src, &self.remote)
    }

    pub(super) fn tracking(&self, branch: &str) -> Option<String> {
        rev_parse(&self.src, &format!("refs/remotes/{}/{branch}", self.remote))
    }

    /// The experiment that `arg` names (`swan-lake-common#N`, or a branch
    /// of common), else the one running experiment: its branch and its MR
    /// into master, which it must have.
    pub(super) fn resolve(
        &self,
        arg: Option<&str>,
        running: &RunningExperiments,
    ) -> Result<(String, PrInfo)> {
        let cmd = self.cmd;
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
                        .reader
                        .pr(COMMON_REPO, n)?
                        .ok_or_else(|| anyhow!("{arg}: {}", self.reader.not_found()))?;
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
                    let info = self.reader.pr_of_branch(COMMON_REPO, &self.master, arg)?;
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

    /// Step 0: the experiment that `arg` names ([`Promoter::resolve`]),
    /// and its MR. An open MR whose branch no consumer's base locks is no
    /// running experiment: refused (`land` lands it). So is a merged one
    /// whose branch no consumer's base ever locked so
    /// ([`Promoter::was_experiment`]).
    fn experiment(
        &self,
        arg: Option<&str>,
        running: &RunningExperiments,
        starting: &RunningExperiments,
        consumers: &[bump::Consumer],
        promoted: &str,
    ) -> Result<Experiment> {
        let (branch, info) = self.resolve(arg, running)?;
        let inputs = running.of_mr(COMMON_REPO, &branch).to_vec();
        let starts = starting.of_mr(COMMON_REPO, &branch);
        if info.state == PrState::Open && inputs.is_empty() && !starts.is_empty() {
            let starts: Vec<String> = starts.iter().map(ToString::to_string).collect();
            bail!(
                "{} ({branch}) is a starting experiment ({}): no consumer's base locks it yet; \
                 its start MR lands first (swl experiment start), or abandon it (swl experiment \
                 abandon {branch})",
                MrRef::new(COMMON_REPO, info.number).mention(),
                starts.join(", ")
            );
        }
        if info.state == PrState::Open && inputs.is_empty() {
            bail!(
                "{} ({branch}) is not a running experiment: no consumer's base locks {branch} \
                 as common-next…; {CMD} lands only that (swl land lands an ordinary MR)",
                MrRef::new(COMMON_REPO, info.number).mention()
            );
        }
        if inputs.is_empty() && !self.was_experiment(&branch, consumers, promoted)? {
            bail!(
                "{} ({branch}) was never a running experiment: no consumer's base ever locked \
                 {branch} as common-next…; {CMD} finishes only an experiment's promotion (swl \
                 promote and swl bump finish an ordinary MR's)",
                MrRef::new(COMMON_REPO, info.number).mention()
            );
        }
        Ok(Experiment {
            branch,
            number: info.number,
            inputs,
        })
    }

    /// Whether a consumer's base ever locked `branch` as a `common-next…`
    /// input: a commit of its history (by `git log -S`, from its base
    /// head) that adds or removes `"ref": "<branch>"` in `flake.lock`, at
    /// which (or at whose parent) the lock runs it as an experiment.
    pub(super) fn was_experiment(
        &self,
        branch: &str,
        consumers: &[bump::Consumer],
        promoted: &str,
    ) -> Result<bool> {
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
                        RunningExperiments::of(self.config, [(c.name.as_str(), &lock)], promoted);
                    if !running.of_mr(COMMON_REPO, branch).is_empty() {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    /// Step 0's report: the experiment, who locks it, and the machines
    /// still on `common` in those consumers' `common-sets.toml`.
    fn checks(&self, exp: &Experiment, consumers: &[bump::Consumer]) -> Result<()> {
        let report = &self.lander().report;
        report.section(format!("experiment {}", exp.branch));
        report.introduce(&exp.mr());
        report.step(format!("its MR: {}", exp.which()));
        if exp.inputs.is_empty() {
            report.step("no consumer's base locks it any more");
        }
        for i in &exp.inputs {
            let at = i.rev.as_deref().map_or("(no full rev)", short);
            report.step(format!("locked by {i} at {at}"));
        }
        for c in consumers {
            if !exp.inputs.iter().any(|i| i.consumer == c.name) {
                continue;
            }
            let file = format!("{}:{SETS_FILE}", c.head);
            if git_ok(&c.source, &["cat-file", "-e", &file]).is_none() {
                continue;
            }
            let text = git(&c.source, &["show", &file])?;
            match bump::machines_on(&text, "common") {
                Ok(m) if m.is_empty() => {}
                Ok(m) => report.warn(format!(
                    "{}: {} on common in {SETS_FILE}, not on the experiment: promoting it moves \
                     them untried",
                    c.name,
                    m.join(", ")
                )),
                Err(e) => report.warn(format!("{}: its {SETS_FILE}: {e:#}", c.name)),
            }
        }
        Ok(())
    }

    /// The CI of the branch's `head` before the next step: green goes on;
    /// failing waits for anyone; pending (or unknown) for nobody. Also with
    /// `--direct`: what lands on master is built first.
    fn ci(&self, which: &str, branch: &str, head: &str) -> Option<Step> {
        let cmd = self.lander().rerun();
        let at = format!("{branch} at {}", short(head));
        let state = match self.reader.commit_status(COMMON_REPO, head) {
            Ok(Some(CiState::Green)) => return None,
            Ok(Some(CiState::Failing(s))) => {
                return Some(Step::Stop(
                    Waits::Anyone,
                    format!("{which}: CI failing for {at} ({s}); fix it, then rerun {cmd}"),
                ));
            }
            Ok(Some(CiState::Pending)) => "CI pending".to_string(),
            Ok(Some(CiState::None)) | Ok(None) => "no CI status yet".to_string(),
            Err(e) => format!("its CI status cannot be read: {e:#}"),
        };
        Some(Step::Stop(
            Waits::Nobody,
            format!("{which}: waits for CI of {at} ({state}); rerun {cmd}"),
        ))
    }

    /// Steps 1 to 4, from the state read afresh.
    fn common_pass(
        &self,
        exp: &Experiment,
        promoted: &str,
        mirrors: &BTreeSet<String>,
    ) -> Result<Pass> {
        let which = exp.which();
        let branch = exp.branch.as_str();
        let cmd = self.lander().rerun();
        let report = &self.lander().report;
        report.section_mr(&exp.mr(), &[]);
        self.fetch()?;
        let info = self
            .reader
            .pr(COMMON_REPO, exp.number)?
            .ok_or_else(|| anyhow!("{}: {}", exp.mr().mention(), self.reader.not_found()))?;
        match &info.state {
            PrState::ClosedUnmerged => {
                return Ok(Pass::Step(stop(
                    Waits::Anyone,
                    format!(
                        "{which} was closed without merging: reopen it, or abandon the experiment"
                    ),
                )?));
            }
            PrState::Merged { merge_commit } => {
                return self.landed(
                    &which,
                    merge_commit,
                    info.merge_base.as_deref(),
                    promoted,
                    mirrors,
                );
            }
            PrState::Open => {}
        }
        let Some(head) = self.tracking(branch) else {
            return Ok(Pass::Step(stop(
                Waits::Anyone,
                format!("{which}: its branch {branch} is not on {}", self.remote),
            )?));
        };
        if info.head_sha != head {
            return Ok(Pass::Step(stop(
                Waits::Nobody,
                format!(
                    "{which}: the forge has its head at {}, {} has {branch} at {}; rerun {cmd}",
                    short(&info.head_sha),
                    self.remote,
                    short(&head)
                ),
            )?));
        }
        let master_tip = self
            .tracking(&self.master)
            .ok_or_else(|| anyhow!("{}/{} is not known", self.remote, self.master))?;
        // 1. Level.
        if !is_ancestor(&self.src, &master_tip, &head) {
            let level =
                self.bumper
                    .level(branch, &exp.inputs, &master_tip, &BTreeSet::new(), false)?;
            report.section_mr(&exp.mr(), &[]);
            return match level {
                Ok(new_head) if new_head != head => {
                    let step = self.lander().await_pull_at(
                        &self.src,
                        &self.remote,
                        &which,
                        exp.number,
                        &new_head,
                    )?;
                    Ok(Pass::Step(step))
                }
                Ok(_) => bail!("{branch}: levelled, but at the same head"),
                Err(Step::Planned(_)) => Ok(Pass::Step(Step::Planned(format!(
                    "wait for the CI of the levelled {branch}, then promote its fork branches, \
                     flip it to them and land {which}"
                )))),
                Err(step) => Ok(Pass::Step(step)),
            };
        }
        if let Some(step) = self.ci(&which, branch, &head) {
            return Ok(Pass::Step(step));
        }
        let lock = check::lock_at(&self.src, &head)?
            .ok_or_else(|| anyhow!("{branch} has no flake.lock at {}", short(&head)))?;
        let flips = flips_of(&lock).with_context(|| format!("{branch}'s flake.lock"))?;
        if !flips.is_empty() {
            // 2. The fork branches.
            report.close();
            let forks = Forks::new(CMD, self.config, GitHub::from_env(), self.dry_run);
            forks.promote(&format!("{branch} {}", short(&head)), &lock)?;
            forks.report.close();
            match forks.outcome() {
                ForksOutcome::Failed(errors) => bail!("{}", errors.join("; ")),
                ForksOutcome::Stopped(waits) => return Ok(Pass::Said(waits)),
                ForksOutcome::Planned => {
                    report.section_mr(&exp.mr(), &[]);
                    return Ok(Pass::Step(Step::Planned(format!(
                        "flip {branch} to the swan-lake-current fork branches, then land {which}"
                    ))));
                }
                ForksOutcome::Done => {}
            }
            // 3. The flip.
            report.section_mr(&exp.mr(), &[]);
            return Ok(Pass::Step(self.flip(exp, &head, &lock, &flips)?));
        }
        // 4. The merge, keeping the branch.
        let lander = self.lander();
        lander.keep_branch(COMMON_REPO, exp.number);
        let rebase = format!(
            "rerun {cmd}, which merges {} into {branch} first",
            self.master
        );
        let step = match self.direct {
            true => lander.merge_direct(&which, COMMON_REPO, &info, &rebase)?,
            false => {
                let direct = format!("{CMD} --direct {branch}");
                lander.offer_direct(COMMON_REPO, exp.number, &direct);
                lander.merge(&which, COMMON_REPO, &info, &rebase)?
            }
        };
        Ok(Pass::Step(step))
    }

    /// Step 3: the commit on the experiment's branch at `head` (its lock
    /// `lock`) that declares `flips` at their `swan-lake-current…` refs,
    /// pushed fast-forward. Each of those must have its locked rev already
    /// (step 2 for a GitHub fork; the owner's for another source). An
    /// input's declaration may have more than its `url` (`inputs.nixpkgs.
    /// follows`): only the url moves.
    fn flip(&self, exp: &Experiment, head: &str, lock: &Value, flips: &[Flip]) -> Result<Step> {
        let which = exp.which();
        let branch = exp.branch.as_str();
        let cmd = self.lander().rerun();
        for f in flips {
            let source = Source::of(&f.locked).map_err(|e| anyhow!("{}: {e}", f.name))?;
            let missing = match self.history.in_branch(&source, &f.rev, Some(&f.current)) {
                Ok(true) => continue,
                Ok(false) => "does not have it".to_string(),
                Err(e) => format!("cannot tell whether it has it: {e}"),
            };
            let how = match source {
                Source::GitHub { .. } => format!("swl fork promote {}/{branch}", self.remote),
                Source::Git { ref url } => {
                    format!("git push {url} {}:refs/heads/{}", f.rev, f.current)
                }
            };
            return stop(
                Waits::Owner,
                format!(
                    "{}: {branch} locks {} at {}, and {source} {} {missing}; create or \
                     fast-forward it there ({how}), then rerun {cmd}",
                    f.name,
                    f.next,
                    short(&f.rev),
                    f.current
                ),
            );
        }
        let names: Vec<&str> = flips.iter().map(|f| f.name.as_str()).collect();
        let what = format!(
            "commit on {branch} at {}: {} declared at {}… (flake.nix and flake.lock, the revs \
             unchanged), and push it to {}'s {branch} (fast-forward)",
            short(head),
            names.join(", "),
            fork::CURRENT,
            self.remote
        );
        if !self
            .lander()
            .act(&format!("flip {branch} on {head}"), &what)?
        {
            return Ok(Step::Planned(format!(
                "wait for its CI, then land {which}, promote it, and end the experiment in the \
                 consumers"
            )));
        }
        let nix = Nix::find()?;
        let scratch = Scratch::new(&self.src, COMMON_REPO, head)?;
        let dir = &scratch.dir;
        let decls = nix.declarations(dir)?;
        let path = dir.join("flake.nix");
        let mut text = fs::read_to_string(&path).context("reading flake.nix")?;
        let by_hand = |why: String| {
            stop(
                Waits::Anyone,
                format!("{why}; declare it at swan-lake-current by hand, then rerun {cmd}"),
            )
        };
        let mut new_urls: BTreeMap<String, String> = BTreeMap::new();
        for f in flips {
            let Some(url) = decls
                .get(&f.name)
                .and_then(|d| d.get("url"))
                .and_then(Value::as_str)
            else {
                return by_hand(format!(
                    "{}: flake.nix does not declare its url as a string, which {CMD} flips",
                    f.name
                ));
            };
            if url.matches(&f.next).count() != 1 {
                return by_hand(format!(
                    "{}: its url {url:?} does not name {} once",
                    f.name, f.next
                ));
            }
            let new = url.replacen(&f.next, &f.current, 1);
            match flake_text::replace_url(&text, &f.name, url, &new) {
                Some(edited) => text = edited,
                None => return by_hand(flake_text::not_found(&f.name, url)),
            }
            new_urls.insert(f.name.clone(), new);
        }
        fs::write(&path, &text).context("writing flake.nix")?;
        let after = nix.declarations(dir)?;
        let new_url = |name: &str| new_urls[name].clone();
        let mut originals = BTreeMap::new();
        for (name, decl) in &after {
            let flipped = flips.iter().any(|f| f.name == *name);
            let mut want = decls.get(name).cloned().unwrap_or(Value::Null);
            if flipped {
                want["url"] = new_url(name).into();
            }
            if *decl != want {
                bail!("{branch}: the edit of flake.nix changed the declaration of {name}: {decl}");
            }
            if flipped {
                originals.insert(name.clone(), nix.parse_flake_ref(&new_url(name))?);
            }
        }
        if after.len() != decls.len() {
            bail!("{branch}: the edit of flake.nix changed which inputs it declares");
        }
        let new = flipped_lock(lock, flips, &originals)
            .with_context(|| format!("{branch}: flipping flake.lock"))?;
        let mut bytes = serde_json::to_string_pretty(&new)?;
        bytes.push('\n');
        fs::write(dir.join("flake.lock"), bytes).context("writing flake.lock")?;
        let body: Vec<String> = flips
            .iter()
            .map(|f| {
                format!(
                    "{}: {} -> {} at {}",
                    f.name,
                    f.next,
                    f.current,
                    short(&f.rev)
                )
            })
            .collect();
        let subject = flip_subject(branch);
        let body = body.join("\n");
        git(
            dir,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "--no-verify",
                "-m",
                &subject,
                "-m",
                &body,
                "--",
                "flake.nix",
                "flake.lock",
            ],
        )?;
        let new_head = git(dir, &["rev-parse", "HEAD"])?;
        let refspec = format!("HEAD:refs/heads/{branch}");
        if let Err(e) = git(dir, &["push", "--quiet", &self.remote, &refspec]) {
            return match push_rejection(&format!("{e:#}")) {
                None => Err(e.context(format!("pushing {branch}"))),
                Some(Rejection::Moved) => stop(
                    Waits::Nobody,
                    format!(
                        "{branch}: {}'s {branch} moved since it was fetched; rerun {cmd}",
                        self.remote
                    ),
                ),
                Some(Rejection::Refused(reason)) => stop(
                    Waits::Owner,
                    format!(
                        "push {branch}, flipped: rerun {cmd} as the owner, or git -C {} push {} \
                         {new_head}:refs/heads/{branch} (the push was refused: {reason})",
                        self.src.display(),
                        self.remote
                    ),
                ),
            };
        }
        record_push(dir, branch, &new_head)?;
        self.lander().report.outcome(
            Tone::Good,
            format!("{branch}: pushed {}: {subject}", short(&new_head)),
        );
        self.lander()
            .await_pull_at(&self.src, &self.remote, &which, exp.number, &new_head)
    }

    /// Step 4 after the merge: the merge commit promoted, and the promoted
    /// branch's tip in the declared sources. `merge_base` is the MR's, as
    /// the forge says.
    fn landed(
        &self,
        which: &str,
        merge_commit: &str,
        merge_base: Option<&str>,
        promoted: &str,
        mirrors: &BTreeSet<String>,
    ) -> Result<Pass> {
        let current = self
            .tracking(promoted)
            .ok_or_else(|| anyhow!("{}/{promoted} is not known", self.remote))?;
        if !is_ancestor(&self.src, merge_commit, &current) {
            let step = self
                .lander()
                .promote(which, COMMON_REPO, merge_commit, promoted)?;
            if step == Step::Progress {
                self.lander().report.outcome(
                    Tone::Good,
                    format!("promoted {promoted} to {}", short(merge_commit)),
                );
            }
            return Ok(Pass::Step(step));
        }
        for url in mirrors {
            match self.lander().mirror(which, url, promoted, &current)? {
                Step::Done => {}
                step => return Ok(Pass::Step(step)),
            }
        }
        let said = match current == merge_commit {
            true => format!(
                "merged as {}, in {promoted} and its declared sources",
                short(merge_commit)
            ),
            false => format!(
                "merged as {}; {promoted} at {} has it, and so do its declared sources",
                short(merge_commit),
                short(&current)
            ),
        };
        self.lander().report.step(said);
        Ok(Pass::Landed(Landed {
            merged: merge_commit.to_string(),
            target: current,
            base: self.experiment_base(merge_commit, merge_base),
        }))
    }

    /// Where the landed experiment's commits begin, below `merged`: the
    /// MR's `merge_base` as the forge says it, when it is short of `merged`
    /// and in its history (after a push to master it may say `merged`
    /// itself); else unknown. No guess from the history: a merge on
    /// master's first-parent line may be another branch's.
    fn experiment_base(&self, merged: &str, merge_base: Option<&str>) -> Option<String> {
        merge_base
            .filter(|mb| *mb != merged && is_ancestor(&self.src, mb, merged))
            .map(str::to_string)
    }

    /// Step 6's candidates: the experiment's branch, the `swan-lake-next…`
    /// fork branches that `flake.lock` declares at any of its commits
    /// (`landed.base..landed.merged`), and the `swan-lake-current…` ones
    /// that master declared at `landed.base` and not at the merge.
    fn candidates(&self, branch: &str, landed: &Landed) -> Result<Vec<Candidate>> {
        let mut out = vec![Candidate::Common(branch.to_string())];
        let Some(base) = &landed.base else {
            self.lander().report.warn(format!(
                "where {branch}'s commits begin is not known (the forge gives its MR no merge \
                 base short of its merge): its fork branches are not candidates (swl fork \
                 cleanup takes them by name)"
            ));
            return Ok(out);
        };
        for (repo, b) in next_branches_in(&self.src, base, &landed.merged)? {
            out.push(Candidate::Fork(repo, b));
        }
        if let (Some(before), Some(after)) = (
            check::lock_at(&self.src, base)?,
            check::lock_at(&self.src, &landed.merged)?,
        ) {
            for (repo, b) in replaced_branches(&before, &after)? {
                out.push(Candidate::Fork(repo, b));
            }
        }
        Ok(out)
    }

    /// After cleanup: a deleted experiment branch that a declared source
    /// (the GitHub mirror) still has is reported; its push mirror deletes it
    /// on its next sync.
    pub(super) fn mirror_check(&self, branch: &str, mirrors: &BTreeSet<String>) {
        let refname = format!("refs/heads/{branch}");
        match ancestry::remote_refs(&self.remote_url(), &[&refname]) {
            Ok(refs) if refs.is_empty() => {}
            _ => return,
        }
        for url in mirrors {
            if let Ok(refs) = ancestry::remote_refs(url, &[&refname])
                && !refs.is_empty()
            {
                self.lander().report.warn(format!(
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

    /// The plan of a dry run.
    fn plan(&self, exp: &Experiment, consumers: &[bump::Consumer], promoted: &str) -> Result<()> {
        let report = &self.lander().report;
        report.section("plan");
        report.introduce(&exp.mr());
        let which = exp.which();
        let branch = exp.branch.as_str();
        let head = self.tracking(branch);
        let lock = match &head {
            Some(h) => check::lock_at(&self.src, h)?,
            None => None,
        };
        let flips = match &lock {
            Some(l) => flips_of(l)?,
            None => Vec::new(),
        };
        let master_tip = self.tracking(&self.master);
        report.step(format!(
            "1. merge {} ({}) into {branch} when it is ahead, then wait for its CI",
            self.master,
            master_tip.as_deref().map_or("?", short)
        ));
        let forks: Vec<String> = flips
            .iter()
            .filter(|f| matches!(Source::of(&f.locked), Ok(Source::GitHub { .. })))
            .map(|f| format!("{} {} at {}", f.name, f.current, short(&f.rev)))
            .collect();
        report.step(format!(
            "2. fork branches at the revs {branch} locks: {}",
            if forks.is_empty() {
                "none".to_string()
            } else {
                forks.join(", ")
            }
        ));
        let names: Vec<String> = flips
            .iter()
            .map(|f| format!("{} {} -> {}", f.name, f.next, f.current))
            .collect();
        report.step(format!(
            "3. flip {branch}: {}, then wait for its CI",
            if names.is_empty() {
                "nothing to flip".to_string()
            } else {
                names.join(", ")
            }
        ));
        report.step(format!(
            "4. land {which} by fast-forward{}, keeping {branch}; promote {promoted}; wait for \
             its declared sources",
            if self.direct {
                " (--direct: pushed to master)"
            } else {
                ""
            }
        ));
        let mut ends = Vec::new();
        let mut bumps = Vec::new();
        for c in consumers {
            let inputs = c.inputs_at(branch);
            match inputs.is_empty() {
                true => bumps.push(c.name.clone()),
                false => ends.push(format!("{} ({})", c.name, inputs.join(", "))),
            }
        }
        let none = |v: &[String]| match v.is_empty() {
            true => "none".to_string(),
            false => v.join(", "),
        };
        report.step(format!(
            "5. end MRs: {}; bump MRs: {}; each merged when green",
            none(&ends),
            none(&bumps)
        ));
        let mut candidates = vec![Candidate::Common(branch.to_string())];
        if let (Some(h), Some(l), Some(m)) = (&head, &lock, &master_tip) {
            let base = git(&self.src, &["merge-base", h, m])?;
            for (r, b) in next_branches_in(&self.src, &base, h)? {
                candidates.push(Candidate::Fork(r, b));
            }
            if let Some(before) = check::lock_at(&self.src, m)? {
                let mut flipped = l.clone();
                for f in &flips {
                    flipped["nodes"][&f.key]["original"]["ref"] = f.current.as_str().into();
                }
                for (r, b) in replaced_branches(&before, &flipped)? {
                    candidates.push(Candidate::Fork(r, b));
                }
            }
        }
        let cleanup: Vec<String> =
            without_kept_forks(self, consumers, exp.number, branch, candidates)?
                .iter()
                .map(|c| match c {
                    Candidate::Common(b) => b.clone(),
                    Candidate::Fork(r, b) => format!("{r} {b}"),
                })
                .collect();
        report.end(
            Tone::Plain,
            format!(
                "6. delete, once no base lock references them: {}",
                cleanup.join(", ")
            ),
        );
        Ok(())
    }
}

/// Refuses the experiment that `arg` names, or the one running, when a
/// consumer that declares common at its master runs it: that one lands by
/// plain merges.
fn refuse_switched(p: &Promoter, arg: Option<&str>, consumers: &[bump::Consumer]) -> Result<()> {
    let config = p.config;
    if !consumers.iter().any(|c| c.switched(config)) {
        return Ok(());
    }
    let promoted = p.bumper.experiment_target(consumers)?.branch;
    let switched = consumers.iter().filter(|c| c.switched(config));
    let bases = switched.clone().map(|c| (c.name.as_str(), c.lock()));
    let mut running = RunningExperiments::of(config, bases, &promoted);
    for c in switched {
        let one = std::slice::from_ref(c);
        bump::add_starting(config, one, &Fetcher::new(true), &promoted, &mut running)?;
    }
    let branch = match arg {
        None => match running
            .iter()
            .map(|(b, _)| b)
            .collect::<Vec<_>>()
            .as_slice()
        {
            [one] => (*one).clone(),
            _ => return Ok(()),
        },
        Some(a) if a.contains('#') => p.resolve(arg, &running)?.0,
        Some(a) => a.to_string(),
    };
    let Some(input) = running.of_mr(COMMON_REPO, &branch).first() else {
        return Ok(());
    };
    bail!(
        "{} declares {COMMON_REPO} at {}: merge {branch}'s MR there, then an MR of {} that \
         moves common to it and restores `{}.follows = \"common\"`",
        input.consumer,
        p.master,
        input.consumer,
        input.input
    )
}

/// `swl experiment promote [<experiment>]`.
pub fn run(
    config: &Config,
    experiment: Option<&str>,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    history: &dyn History,
    opts: &bump::Options,
) -> Result<ExitCode> {
    let (dry_run, direct) = (opts.land.dry_run, opts.land.direct);
    // `--direct` lands common's MR only: the consumers' MRs merge when
    // green, as bump merges them.
    let inner = bump::Options {
        land: land::Options {
            dry_run,
            keep: false,
            direct: false,
            force: false,
            follow: false,
            timeout: opts.land.timeout,
            interval: opts.land.interval,
        },
        check: false,
    };
    let p = Promoter::new(CMD, config, reader, writer, history, &inner, direct)?;
    p.fetch()?;
    let consumers = p.bumper.consumers()?;
    refuse_switched(&p, experiment, &consumers)?;
    let target = p.bumper.promotion_target(&consumers)?;
    let bases = consumers.iter().map(|c| (c.name.as_str(), c.lock()));
    let running = RunningExperiments::of(config, bases, &target.branch);
    let bases = consumers.iter().map(|c| (c.name.as_str(), c.lock()));
    let mut starting = RunningExperiments::of(config, bases, &target.branch);
    bump::add_starting(
        config,
        &consumers,
        &Fetcher::new(true),
        &target.branch,
        &mut starting,
    )?;
    let exp = p.experiment(experiment, &running, &starting, &consumers, &target.branch)?;
    let rerun = match direct {
        true => format!("{CMD} --direct {}", exp.branch),
        false => format!("{CMD} {}", exp.branch),
    };
    p.lander().set_rerun(rerun.clone());
    p.checks(&exp, &consumers)?;
    if dry_run {
        p.plan(&exp, &consumers, &target.branch)?;
    }
    let report = &p.lander().report;
    let mut landed = None;
    for pass in 0..MAX_PASSES {
        let _span = tracing::debug_span!("promote", pass).entered();
        let step = match p.common_pass(&exp, &target.branch, &target.mirrors) {
            Err(e) => match e.downcast_ref::<Repeated>() {
                Some(r) => Pass::Step(Step::Stop(Waits::Nobody, r.0.clone())),
                None => return Err(e),
            },
            Ok(step) => step,
        };
        match step {
            Pass::Landed(l) => {
                landed = Some(l);
                break;
            }
            Pass::Step(Step::Progress) => continue,
            Pass::Step(Step::Done) => bail!("common's steps ended without a landing"),
            Pass::Step(Step::Planned(then)) => return Ok(land::planned(report, &then)),
            Pass::Step(Step::Stop(waits, msg)) => {
                return Ok(land::exit(report, waits, &msg, dry_run));
            }
            Pass::Said(waits) => {
                return Ok(match dry_run {
                    true => ExitCode::SUCCESS,
                    false => ExitCode::from(land::waits_code(waits)),
                });
            }
        }
    }
    let Some(landed) = landed else {
        report.leave();
        return Ok(land::exit(
            report,
            Waits::Nobody,
            &format!("too many steps in one run; rerun {rerun}"),
            dry_run,
        ));
    };
    // 5. The consumers, at the promoted branch's tip.
    let branch = exp.branch.as_str();
    let mut stops = Vec::new();
    let mut planned = false;
    let mut errors = Vec::new();
    for c in &consumers {
        report.section(&c.name);
        let step = match c.inputs_at(branch).is_empty() {
            false => p.bumper.end_experiment(c, branch, &landed.target, &p.src),
            true => p
                .bumper
                .bump_consumer(c, &landed.target, &target.branch, &p.src),
        };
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
    // 6. Cleanup, also while consumers wait: what they reference is left.
    report.section("cleanup");
    let candidates = p.candidates(branch, &landed)?;
    let candidates = without_kept_forks(&p, &consumers, exp.number, branch, candidates)?;
    report.close();
    let common = CommonState::read(config, CMD)?;
    let forks = Forks::new(CMD, config, GitHub::from_env(), dry_run);
    forks.cleanup(&common, reader, &candidates)?;
    forks.report.close();
    let left = forks.left();
    match forks.outcome() {
        ForksOutcome::Failed(e) => errors.extend(e),
        ForksOutcome::Stopped(w) => stops.push(w),
        ForksOutcome::Planned => planned = true,
        ForksOutcome::Done => {}
    }
    if !dry_run {
        report.section(format!("{COMMON_REPO} {branch}"));
        p.mirror_check(branch, &target.mirrors);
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
    report.say(
        Tone::Good,
        format!("done: {branch} promoted as {}", short(&landed.merged)),
    );
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lock(nodes: Value) -> Value {
        let mut root = serde_json::Map::new();
        for name in nodes.as_object().unwrap().keys() {
            root.insert(name.clone(), name.as_str().into());
        }
        let mut all = nodes.as_object().unwrap().clone();
        all.insert("root".into(), json!({ "inputs": root }));
        json!({ "root": "root", "version": 7, "nodes": all })
    }

    const REV: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn next_refs_flip_to_current_refs() {
        assert_eq!(
            current_ref("swan-lake-next").as_deref(),
            Some("swan-lake-current")
        );
        assert_eq!(
            current_ref("swan-lake-next/nixos-26.11").as_deref(),
            Some("swan-lake-current/nixos-26.11")
        );
        assert_eq!(current_ref("swan-lake-next/"), None);
        assert_eq!(current_ref("swan-lake-nextish"), None);
        assert_eq!(current_ref("swan-lake-current/x"), None);
    }

    #[test]
    fn a_flip_moves_the_declaration_and_keeps_the_revs() {
        let old = lock(json!({
            "nixpkgs": {
                "original": { "type": "github", "owner": "binarin", "repo": "nixpkgs", "ref": "swan-lake-next/nixos-26.11" },
                "locked": { "type": "github", "owner": "binarin", "repo": "nixpkgs", "rev": REV, "narHash": "h", "lastModified": 1 },
            },
            "zw": {
                "original": { "type": "git", "url": "file:///zw", "ref": "swan-lake-next/x" },
                "locked": { "type": "git", "url": "file:///zw", "ref": "swan-lake-next/x", "rev": REV, "narHash": "h", "lastModified": 1, "revCount": 3 },
            },
            "other": {
                "original": { "type": "github", "owner": "binarin", "repo": "disko", "ref": "swan-lake-current" },
                "locked": { "type": "github", "owner": "binarin", "repo": "disko", "rev": REV },
            },
        }));
        let flips = flips_of(&old).unwrap();
        let names: Vec<(&str, &str)> = flips
            .iter()
            .map(|f| (f.name.as_str(), f.current.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("nixpkgs", "swan-lake-current/nixos-26.11"),
                ("zw", "swan-lake-current/x")
            ]
        );
        let mut originals = BTreeMap::new();
        for f in &flips {
            let mut o = old["nodes"][&f.key]["original"].clone();
            o["ref"] = f.current.as_str().into();
            originals.insert(f.name.clone(), o);
        }
        let new = flipped_lock(&old, &flips, &originals).unwrap();
        assert_eq!(new["nodes"]["zw"]["locked"]["ref"], "swan-lake-current/x");
        assert_eq!(new["nodes"]["zw"]["locked"]["rev"], REV);
        assert_eq!(
            new["nodes"]["nixpkgs"]["original"]["ref"],
            "swan-lake-current/nixos-26.11"
        );
        assert_eq!(
            new["nodes"]["nixpkgs"]["locked"],
            old["nodes"]["nixpkgs"]["locked"]
        );
        assert_eq!(new["nodes"]["other"], old["nodes"]["other"]);
        // A declaration that moved more than its ref is refused.
        originals.get_mut("zw").unwrap()["url"] = "file:///elsewhere".into();
        let e = flipped_lock(&old, &flips, &originals).unwrap_err();
        assert!(format!("{e:#}").contains("its ref alone moved"), "{e:#}");

        // Master's 26.05 branch is replaced; its disko branch stays.
        let master = lock(json!({
            "nixpkgs": {
                "original": { "type": "github", "owner": "binarin", "repo": "nixpkgs", "ref": "swan-lake-current/nixos-26.05" },
                "locked": { "type": "github", "owner": "binarin", "repo": "nixpkgs", "rev": REV },
            },
            "other": old["nodes"]["other"].clone(),
            // A bare swan-lake-current the experiment dropped: the fork's
            // own, never a candidate.
            "sops": {
                "original": { "type": "github", "owner": "binarin", "repo": "sops-nix", "ref": "swan-lake-current" },
                "locked": { "type": "github", "owner": "binarin", "repo": "sops-nix", "rev": REV },
            },
        }));
        let replaced: Vec<String> = replaced_branches(&master, &new)
            .unwrap()
            .iter()
            .map(|(r, b)| format!("{r} {b}"))
            .collect();
        assert_eq!(replaced, ["binarin/nixpkgs swan-lake-current/nixos-26.05"]);
        assert!(below("swan-lake-next", "swan-lake-next/x"));
        assert!(!below("swan-lake-next", "swan-lake-next"));
        assert!(!below("swan-lake-next", "swan-lake-next/"));
        assert!(!below("swan-lake-next", "swan-lake-nextish/x"));
    }
}
