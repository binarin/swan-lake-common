//! `swl fork`: the branches of the owner's GitHub forks that common's
//! inputs point at (`github:binarin/nixpkgs/swan-lake-current/nixos-26.05`,
//! an experiment's `swan-lake-next/nixos-26.11`).
//!
//! - `set <fork> <branch> <upstream-ref>[@rev]` creates or fast-forwards one
//!   fork branch to an upstream ref's head (or a rev of it).
//! - `set --auto` fast-forwards every fork branch that common's master and
//!   its running experiment branches declare to the upstream branch it
//!   follows by name ([`follow::by_name`]), or as the config's exceptions say
//!   ([`crate::config::ForkConfig`]); it never creates a branch.
//! - `promote <common-rev>`: each `swan-lake-next/<X>` that the rev declares
//!   becomes `swan-lake-current/<X>` at the rev the rev's lock pins
//!   ([`Forks::promote`]).
//! - `cleanup`: deletes the fork branches (and common's experiment
//!   branches) that no base branch's lock references ([`Forks::cleanup`]).
//!
//! Fork branches are written with GitHub's git-refs API, never forced (a
//! fork has its parent's commits, so no history is fetched), with
//! `SWL_GITHUB_TOKEN`; without one, or refused, the write waits for the
//! owner with the `gh api` command. Every write is checked with `ls-remote`.
//! Ancestry is asked of GitHub's compare API in the fork.

mod follow;
mod state;

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::Path,
    process::ExitCode,
    thread,
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use serde_json::Value;

pub(crate) use self::state::{CommonState, declared_fork_branches};
use self::{
    follow::{Follow, by_name, ref_sha, upstream_head},
    state::{declared_by_common, find_fork},
};
use crate::{
    ancestry::{self, Source, valid_github_name},
    bump::{COMMON_REPO, rev_parse},
    check,
    config::Config,
    forge::{ForgeReader, PrReader, slug},
    git::{git_no_prompt, is_rev, short, valid_branch},
    github::{self, Compare, GitHub, RefWrite, TOKEN_ENV},
    land::{self, Rejection, push_rejection},
    lock_change,
    report::Report,
    status::Waits,
    style::{self, Tone},
    ws_add::{Fetcher, base_remote},
};

/// The fork branches that common's inputs point at.
pub const CURRENT: &str = "swan-lake-current";
/// An experiment's fork branches.
pub const NEXT: &str = "swan-lake-next";

/// Whether `r` is a `swan-lake-next` fork branch: the bare one or one below
/// it (`swan-lake-next/<X>`).
pub(crate) fn is_next_ref(r: &str) -> bool {
    r.strip_prefix(NEXT)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The `swan-lake-next` branch that pairs with the `swan-lake-current`
/// branch `current`, with the same `/<X>` or none: `None` for any other ref.
pub(crate) fn next_of_current(current: &str) -> Option<String> {
    let rest = current.strip_prefix(CURRENT)?;
    (rest.is_empty() || rest.starts_with('/') && rest.len() > 1).then(|| format!("{NEXT}{rest}"))
}

/// The root inputs of `lock` whose `original` declares a `swan-lake-next`
/// fork branch, with that ref, by name.
pub(crate) fn next_fork_inputs(lock: &Value) -> Vec<(String, String)> {
    let Ok(inputs) = lock_change::root_inputs(lock) else {
        return Vec::new();
    };
    inputs
        .iter()
        .filter_map(|(name, edge)| {
            let r = lock["nodes"][edge.as_str()?]
                .pointer("/original/ref")?
                .as_str()?;
            is_next_ref(r).then(|| (name.clone(), r.to_string()))
        })
        .collect()
}

/// Why master must not get `lock` when its root inputs declare
/// `swan-lake-next` fork branches; `None` when none does. `what` names the
/// lock's commit for the message.
pub(crate) fn next_forks_refusal(what: &str, lock: &Value) -> Option<String> {
    let inputs = next_fork_inputs(lock);
    if inputs.is_empty() {
        return None;
    }
    let listed: Vec<String> = inputs.iter().map(|(n, r)| format!("{n} at {r}")).collect();
    Some(format!(
        "{what} declares {} in flake.lock: {NEXT} fork branches are an experiment's, and master \
         never locks them; an experiment lands through swl experiment promote, which declares \
         them at {CURRENT} first",
        listed.join(", ")
    ))
}

/// A repo on GitHub, `owner/repo`; names compare case-insensitively.
#[derive(Debug, Clone)]
pub(crate) struct Repo {
    pub(crate) owner: String,
    pub(crate) repo: String,
}

impl Repo {
    /// `owner/repo`.
    pub(crate) fn parse(s: &str) -> Result<Self> {
        match s.split_once('/') {
            Some((owner, repo)) if valid_github_name(owner) && valid_github_name(repo) => {
                Ok(Self {
                    owner: owner.to_string(),
                    repo: repo.to_string(),
                })
            }
            _ => bail!("{s:?} is not a GitHub repo (<owner>/<repo>)"),
        }
    }

    /// The name lower-cased, to compare.
    fn key(&self) -> String {
        self.to_string().to_ascii_lowercase()
    }

    fn git_url(&self) -> String {
        github::git_url(&self.owner, &self.repo)
    }

    /// The GitHub repo of a lock node's `original`, if it is one.
    fn of_original(original: &Value) -> Option<Self> {
        match Source::of(original).ok()? {
            Source::GitHub { owner, repo } => Some(Self { owner, repo }),
            Source::Git { .. } => None,
        }
    }
}

impl fmt::Display for Repo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.repo)
    }
}

/// A branch for [`Forks::cleanup`] to delete when no base lock references it.
#[derive(Debug, Clone)]
pub(crate) enum Candidate {
    /// A fork's `swan-lake-next/*` or `swan-lake-current/*`.
    Fork(Repo, String),
    /// A branch of common (an experiment's).
    Common(String),
}

/// How long to wait before reading a written branch with `ls-remote` again
/// when the first read does not show the write yet.
const RECHECK_AFTER: Duration = Duration::from_secs(2);

/// A fork branch to promote.
struct Promotion {
    fork: Repo,
    /// `swan-lake-current/<X>`.
    current: String,
    /// The rev that the lock pins `swan-lake-next/<X>` at.
    rev: String,
    /// The root inputs that declare it.
    inputs: Vec<String>,
}

/// How a run went, for its exit status.
#[derive(Debug, Default)]
struct Tally {
    stops: Vec<Waits>,
    errors: Vec<String>,
    wrote: bool,
    /// A dry run reached a write.
    planned: bool,
    /// The branches cleanup left, referenced.
    left: usize,
}

/// How the fork steps of a run went so far ([`Forks::outcome`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ForksOutcome {
    /// Errors, which the run ends with.
    Failed(Vec<String>),
    /// A step waits, the most urgent for this one, said already.
    Stopped(Waits),
    /// A dry run would write.
    Planned,
    /// Everything is done (or was already).
    Done,
}

/// The fork steps of one run of `cmd`, which SL-146's `swl experiment
/// promote` shares: what they find and do goes to `report`.
pub(crate) struct Forks<'a> {
    cmd: &'static str,
    config: &'a Config,
    github: GitHub,
    pub(crate) report: Report,
    dry_run: bool,
    /// The fork's upstream, by fork, once asked.
    parents: RefCell<BTreeMap<String, Result<Repo, String>>>,
    tally: RefCell<Tally>,
}

impl<'a> Forks<'a> {
    pub(crate) fn new(
        cmd: &'static str,
        config: &'a Config,
        github: GitHub,
        dry_run: bool,
    ) -> Self {
        Self {
            cmd,
            config,
            github,
            report: Report::new(cmd),
            dry_run,
            parents: RefCell::default(),
            tally: RefCell::default(),
        }
    }

    /// The current section ends waiting for `waits`.
    fn stop(&self, waits: Waits, msg: impl Into<String>) {
        land::say_waits(&self.report, waits, &msg.into());
        self.tally.borrow_mut().stops.push(waits);
    }

    /// The current section ends in an error; the others go on.
    fn fail(&self, msg: impl Into<String>) {
        let msg = msg.into();
        self.report.end(Tone::Error, format!("error: {msg}"));
        self.tally.borrow_mut().errors.push(msg);
    }

    /// The upstream of `branch` of `fork`: the config's, else the fork's
    /// GitHub parent.
    fn upstream(&self, fork: &Repo, branch: &str) -> Result<Repo, String> {
        let fc = self.config.fork(&fork.to_string());
        let configured = fc
            .and_then(|fc| fc.branches.get(branch))
            .and_then(|bc| bc.upstream.as_deref())
            .or_else(|| fc.and_then(|fc| fc.upstream.as_deref()));
        if let Some(up) = configured {
            return Repo::parse(up).map_err(|e| format!("{e:#}"));
        }
        self.parents
            .borrow_mut()
            .entry(fork.key())
            .or_insert_with(|| match self.github.parent(&fork.owner, &fork.repo) {
                Ok(Some(p)) => Repo::parse(&p).map_err(|e| format!("{e:#}")),
                Ok(None) => Err(format!(
                    "{fork} is no fork on GitHub: set its upstream in the swl config \
                     ([forks.\"{fork}\"] upstream = \"<owner>/<repo>\")"
                )),
                Err(e) => Err(format!("cannot read {fork}'s parent: {e}")),
            })
            .clone()
    }

    /// What `branch` of `fork` follows: the config's `ref` or `follow`,
    /// else [`by_name`].
    fn follow(&self, fork: &Repo, branch: &str) -> Option<Follow> {
        let bc = self
            .config
            .fork(&fork.to_string())
            .and_then(|fc| fc.branches.get(branch));
        if let Some(r) = bc.and_then(|bc| bc.upstream_ref.as_ref()) {
            return Some(Follow::Ref(r.clone()));
        }
        if let Some(glob) = bc
            .and_then(|bc| bc.follow.as_deref())
            .and_then(|f| f.strip_prefix("tag:"))
        {
            return Some(Follow::Tag(glob.to_string()));
        }
        by_name(branch)
    }

    /// `swl fork set <fork> <branch> <upstream-ref>[@rev]`: `branch` of
    /// `fork` created or fast-forwarded to the head of `upstream_ref` (a
    /// branch, else a tag) of the fork's upstream, or to `rev`, which must be
    /// in it.
    pub(crate) fn set(&self, fork: &Repo, branch: &str, upstream_ref: &str, rev: Option<&str>) {
        self.report.section(format!("{fork} {branch}"));
        let upstream = match self.upstream(fork, branch) {
            Ok(u) => u,
            Err(e) => return self.fail(e),
        };
        let (head, name) =
            match upstream_head(&upstream.git_url(), &Follow::Ref(upstream_ref.into())) {
                Ok(h) => h,
                Err(e) => return self.fail(format!("{upstream}: {e}")),
            };
        let what = format!("{upstream} {name}");
        let target = match rev {
            None => head,
            Some(r) if r == head => head,
            Some(r) => match self
                .github
                .compare(&upstream.owner, &upstream.repo, r, &head)
            {
                Ok(c) if c.contains_base() => r.to_string(),
                Ok(_) => {
                    return self.fail(format!(
                        "{} is not in {what} (at {}): swl fork set takes a rev of the ref only",
                        short(r),
                        short(&head)
                    ));
                }
                Err(e) => {
                    return self.fail(format!(
                        "cannot tell whether {} is in {what}: {e}",
                        short(r)
                    ));
                }
            },
        };
        let what = match rev {
            Some(_) => format!("{} of {what}", short(&target)),
            None => what,
        };
        self.move_branch(fork, branch, &target, &what, true, false);
    }

    /// `swl fork set --auto`: each fork branch of `branches` fast-forwarded
    /// to the head of what it follows upstream ([`Forks::follow`]); a branch
    /// that is missing, or whose upstream head does not descend from it, is
    /// left for the owner.
    pub(crate) fn set_auto(&self, branches: &[(Repo, String)]) {
        for (fork, branch) in branches {
            self.report.section(format!("{fork} {branch}"));
            let Some(follow) = self.follow(fork, branch) else {
                self.fail(format!("{branch} follows nothing upstream"));
                continue;
            };
            let upstream = match self.upstream(fork, branch) {
                Ok(u) => u,
                Err(e) => {
                    self.fail(e);
                    continue;
                }
            };
            match upstream_head(&upstream.git_url(), &follow) {
                Ok((head, name)) => {
                    let what = format!("{upstream} {name}");
                    self.move_branch(fork, branch, &head, &what, false, false);
                }
                Err(e) => self.fail(format!("{upstream}: {e}")),
            }
        }
    }

    /// Fork promotion: for each fork branch `swan-lake-next/<X>` that
    /// `lock` (common's at `label`, an experiment's rev) declares,
    /// `swan-lake-current/<X>` created at the rev `lock` pins it at, or
    /// fast-forwarded there; one that has the rev already (and more) is
    /// done; one that has commits that rev lacks, and lacks the rev, is
    /// left for the owner.
    pub(crate) fn promote(&self, label: &str, lock: &Value) -> Result<()> {
        let mut targets: BTreeMap<(String, String), Promotion> = BTreeMap::new();
        for (name, edge) in lock_change::root_inputs(lock)? {
            let Some(key) = edge.as_str() else { continue };
            let node = &lock["nodes"][key];
            let original = &node["original"];
            let Some(x) = original
                .get("ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix(NEXT)?.strip_prefix('/'))
                .filter(|x| !x.is_empty())
            else {
                continue;
            };
            let Some(fork) = Repo::of_original(original) else {
                continue;
            };
            let rev = node
                .pointer("/locked/rev")
                .and_then(Value::as_str)
                .filter(|r| is_rev(r))
                .ok_or_else(|| anyhow!("{label}: {name} has no full locked rev"))?;
            let current = format!("{CURRENT}/{x}");
            let entry = targets
                .entry((fork.key(), current.clone()))
                .or_insert_with(|| Promotion {
                    fork,
                    current,
                    rev: rev.to_string(),
                    inputs: Vec::new(),
                });
            if entry.rev != rev {
                bail!(
                    "{label}: {} and {name} lock {} {NEXT}/{x} at different revs ({} and {})",
                    entry.inputs.join(", "),
                    entry.fork,
                    short(&entry.rev),
                    short(rev)
                );
            }
            entry.inputs.push(name);
        }
        if targets.is_empty() {
            self.report.say(
                Tone::Plain,
                format!("{label} declares no {NEXT}/* fork branch: nothing to promote"),
            );
        }
        for p in targets.into_values() {
            self.report.section(format!("{} {}", p.fork, p.current));
            let what = format!("{label}'s lock of {}", p.inputs.join(", "));
            self.move_branch(&p.fork, &p.current, &p.rev, &what, true, true);
        }
        Ok(())
    }

    /// Unreferenced-branch cleanup: each candidate deleted (with a lease on
    /// the head read) unless a base branch's lock references it
    /// ([`CommonState::reference_locks`]: common's master, each consumer's
    /// base, common's lock at each rev they lock it at and at each running
    /// experiment's head); a referenced
    /// one is reported and left for a later run. A branch of common that is
    /// the head of an open MR is refused. The locks are read once, at the
    /// start.
    ///
    /// A fork branch just set for an experiment (`swl fork set
    /// swan-lake-next/<X>` before the experiment's start MR lands) is
    /// referenced by no base lock yet: callers must not pass it.
    pub(crate) fn cleanup(
        &self,
        common: &CommonState,
        reader: &dyn PrReader,
        candidates: &[Candidate],
    ) -> Result<()> {
        let locks = common.reference_locks(self.config)?;
        let labels: Vec<&str> = locks.iter().map(|(label, _)| label.as_str()).collect();
        self.report.section("references");
        self.report.list("the locks read", &labels);
        let mut open_mrs = None;
        for candidate in candidates {
            match candidate {
                Candidate::Fork(fork, branch) => {
                    self.report.section(format!("{fork} {branch}"));
                    let ours = [CURRENT, NEXT].iter().any(|p| {
                        branch
                            .strip_prefix(p)
                            .and_then(|r| r.strip_prefix('/'))
                            .is_some_and(|x| !x.is_empty())
                    });
                    if !ours {
                        self.fail(format!(
                            "{branch}: swl deletes only the {NEXT}/* and {CURRENT}/* branches of a \
                             fork"
                        ));
                        continue;
                    }
                    let refs = referencing(&locks, |node| {
                        let original = &node["original"];
                        original.get("ref").and_then(Value::as_str) == Some(branch.as_str())
                            && Repo::of_original(original).is_some_and(|r| r.key() == fork.key())
                    });
                    if self.referenced(branch, &refs) {
                        continue;
                    }
                    let url = fork.git_url();
                    let refname = format!("refs/heads/{branch}");
                    match ancestry::remote_refs(&url, &[&refname]) {
                        Err(e) => self.fail(format!("cannot read {branch} of {fork}: {e}")),
                        Ok(r) => match ref_sha(&r, &refname) {
                            None => self.report.end(
                                Tone::Good,
                                format!("{branch} is not on {fork}: gone already"),
                            ),
                            Some(head) => self.delete(&common.src, &url, branch, &head),
                        },
                    }
                }
                Candidate::Common(branch) => {
                    self.report.section(format!("{COMMON_REPO} {branch}"));
                    if *branch == common.master
                        || *branch == common.promoted
                        || !valid_branch(branch)
                    {
                        self.fail(format!(
                            "{branch}: swl deletes only experiment branches of {COMMON_REPO}"
                        ));
                        continue;
                    }
                    let refs = referencing(&locks, |node| {
                        node.pointer("/original/ref").and_then(Value::as_str)
                            == Some(branch.as_str())
                            && check::node_names_repo(self.config, node, COMMON_REPO)
                    });
                    if self.referenced(branch, &refs) {
                        continue;
                    }
                    let open = open_mrs.get_or_insert_with(|| match reader.open_prs(COMMON_REPO) {
                        Ok(Some(prs)) => Ok(prs),
                        Ok(None) => Err(reader.not_found().to_string()),
                        Err(e) => Err(format!("{e:#}")),
                    });
                    let prs = match open {
                        Ok(prs) => prs,
                        Err(why) => {
                            self.fail(format!(
                                "{branch}: the open MRs of {COMMON_REPO}, which must not have it \
                                 as their head, cannot be listed: {why}"
                            ));
                            continue;
                        }
                    };
                    let own = slug(COMMON_REPO);
                    if let Some(pr) = prs.iter().find(|p| {
                        p.head_ref == *branch
                            && p.head_repo
                                .as_deref()
                                .is_none_or(|r| r.eq_ignore_ascii_case(&own))
                    }) {
                        self.fail(format!(
                            "{branch} is the head of the open MR {}: swl deletes the branch of a \
                             merged or closed MR only",
                            crate::mr_ref::MrRef::new(COMMON_REPO, pr.number).mention()
                        ));
                        continue;
                    }
                    match rev_parse(
                        &common.src,
                        &format!("refs/remotes/{}/{branch}", common.remote),
                    ) {
                        None => self.report.end(
                            Tone::Good,
                            format!("{branch} is not on {}: gone already", common.remote),
                        ),
                        Some(head) => self.delete(&common.src, &common.remote, branch, &head),
                    }
                }
            }
        }
        Ok(())
    }

    /// Says that `branch` is left when `refs` (the base locks that
    /// reference it) is not empty.
    fn referenced(&self, branch: &str, refs: &[String]) -> bool {
        if refs.is_empty() {
            return false;
        }
        self.tally.borrow_mut().left += 1;
        self.report.end(
            Tone::Plain,
            format!(
                "{branch} is referenced by {}: left for a later run",
                refs.join("; ")
            ),
        );
        true
    }

    /// Deletes `branch` at `head` on `target` (a remote of the repo at `src`,
    /// or a URL), with a lease on `head`.
    fn delete(&self, src: &Path, target: &str, branch: &str, head: &str) {
        let lease = format!("--force-with-lease=refs/heads/{branch}:{head}");
        let refname = format!("refs/heads/{branch}");
        let cmd = format!(
            "git -C {} push {lease} {target} --delete {refname}",
            src.display()
        );
        let action = format!("delete {branch} at {}", short(head));
        if self.dry_run {
            self.tally.borrow_mut().planned = true;
            self.report.step(format!("would {action}"));
            self.report.detail(&cmd);
            return;
        }
        self.report.step(&action);
        self.report.detail(&cmd);
        match git_no_prompt(
            src,
            &["push", "--quiet", &lease, target, "--delete", &refname],
        ) {
            Ok(_) => {
                self.tally.borrow_mut().wrote = true;
                self.report.end(Tone::Good, format!("deleted {branch}"));
            }
            Err(e) => {
                let e = format!("{e:#}");
                let why = match push_rejection(&e) {
                    Some(Rejection::Moved) => {
                        return self.stop(
                            Waits::Nobody,
                            format!("{branch} moved since it was read; rerun {}", self.cmd),
                        );
                    }
                    Some(Rejection::Refused(reason)) => reason,
                    None => e.trim().lines().last().unwrap_or("").to_string(),
                };
                self.stop(
                    Waits::Owner,
                    format!("{action}: {cmd} (the push failed: {why})"),
                );
            }
        }
    }

    /// Moves `branch` of `fork` to `target` (`what` says where it comes
    /// from): created when missing and `create`, else left for the owner;
    /// fast-forwarded when `target` descends from its head; one that has
    /// `target` already is done when `contained` (a promotion needs the rev
    /// in the branch, which `fork set --auto` may have moved past it); else
    /// (commits that `target` lacks: patches) left for the owner, with both
    /// revs.
    fn move_branch(
        &self,
        fork: &Repo,
        branch: &str,
        target: &str,
        what: &str,
        create: bool,
        contained: bool,
    ) {
        let refname = format!("refs/heads/{branch}");
        let head = match ancestry::remote_refs(&fork.git_url(), &[&refname]) {
            Ok(refs) => ref_sha(&refs, &refname),
            Err(e) => return self.fail(format!("cannot read {branch} of {fork}: {e}")),
        };
        let Some(head) = head else {
            if create {
                return self.write(fork, branch, target, None, what);
            }
            return self.stop(
                Waits::Owner,
                format!(
                    "{branch} is not on {fork}, and swl fork set --auto creates no branch: create it \
                     with swl fork set {fork} {branch} <upstream-ref>"
                ),
            );
        };
        if head == target {
            return self.report.end(
                Tone::Good,
                format!("{branch} is at {} already ({what})", short(target)),
            );
        }
        match self.github.compare(&fork.owner, &fork.repo, &head, target) {
            Ok(Compare::Ahead) => self.write(fork, branch, target, Some(&head), what),
            Ok(Compare::Identical) => self.report.end(
                Tone::Good,
                format!("{branch} is at {} already ({what})", short(target)),
            ),
            Ok(Compare::Behind) if contained => self.report.end(
                Tone::Good,
                format!(
                    "{branch} is at {}, which has {} already ({what})",
                    short(&head),
                    short(target)
                ),
            ),
            Ok(Compare::Behind | Compare::Diverged) => self.stop(
                Waits::Owner,
                format!(
                    "{branch} is left at {}: {what} at {} does not descend from it (the branch has \
                     commits that it lacks, patches maybe); swl moves fork branches by \
                     fast-forward only",
                    short(&head),
                    short(target)
                ),
            ),
            Err(e) => self.fail(format!(
                "cannot tell whether {branch} {} -> {} is a fast-forward: {e}",
                short(&head),
                short(target)
            )),
        }
    }

    /// Creates (`old` is `None`) or fast-forwards `branch` of `fork` to
    /// `target` with GitHub's API, then checks it with `ls-remote`. Without
    /// a token, or refused, it waits for the owner with the `gh api`
    /// command.
    fn write(&self, fork: &Repo, branch: &str, target: &str, old: Option<&str>, what: &str) {
        let (action, cmd) = match old {
            None => (
                format!("create {branch} at {} ({what})", short(target)),
                format!(
                    "gh api -X POST repos/{fork}/git/refs -f ref=refs/heads/{branch} -f \
                     sha={target}"
                ),
            ),
            Some(old) => (
                format!(
                    "fast-forward {branch} {} -> {} ({what})",
                    short(old),
                    short(target)
                ),
                format!(
                    "gh api -X PATCH repos/{fork}/git/refs/heads/{branch} -f sha={target} -F \
                     force=false"
                ),
            ),
        };
        if self.dry_run {
            self.tally.borrow_mut().planned = true;
            self.report.step(format!("would {action}"));
            self.report.detail(&cmd);
            return;
        }
        if !self.github.has_write_token() {
            return self.stop(
                Waits::Owner,
                format!(
                    "{action}: {cmd} (or rerun with {TOKEN_ENV}, a token that may write to {fork}; \
                     it is not set)"
                ),
            );
        }
        self.report.step(&action);
        let answer = match old {
            None => self
                .github
                .create_branch(&fork.owner, &fork.repo, branch, target),
            Some(_) => self
                .github
                .fast_forward_branch(&fork.owner, &fork.repo, branch, target),
        };
        match answer {
            Err(e) => self.fail(format!("{action}: {e}")),
            Ok(RefWrite::Refused { code, message })
                if code == 422 && message.contains("Object does not exist") =>
            {
                self.stop(
                    Waits::Owner,
                    format!(
                        "{action}: GitHub does not know {target} in {fork} (a fork has its \
                         parent's commits, not others'): push it from a clone that has it, git \
                         push {} {target}:refs/heads/{branch}",
                        fork.git_url()
                    ),
                )
            }
            Ok(RefWrite::Refused { code, message }) => self.stop(
                Waits::Owner,
                format!("{action}: {cmd} (GitHub refused it: HTTP {code} {message})"),
            ),
            Ok(RefWrite::Written) => {
                let refname = format!("refs/heads/{branch}");
                let read = || ancestry::remote_refs(&fork.git_url(), &[&refname]);
                let mut shown = read();
                if !matches!(&shown, Ok(refs) if ref_sha(refs, &refname).as_deref() == Some(target))
                {
                    // A replica may lag behind the API: once more, a little later.
                    thread::sleep(RECHECK_AFTER);
                    shown = read();
                }
                match shown {
                    Ok(refs) if ref_sha(&refs, &refname).as_deref() == Some(target) => {
                        self.tally.borrow_mut().wrote = true;
                        let done = match old {
                            None => "created",
                            Some(_) => "fast-forwarded",
                        };
                        self.report.end(
                            Tone::Good,
                            format!("{done} {branch} at {} (ls-remote shows it)", short(target)),
                        );
                    }
                    Ok(refs) => self.fail(format!(
                        "{action}: GitHub accepted it, but ls-remote shows {branch} at {}",
                        ref_sha(&refs, &refname).as_deref().map_or("nothing", short)
                    )),
                    Err(e) => self.fail(format!(
                        "{action}: GitHub accepted it, but ls-remote cannot read it: {e}"
                    )),
                }
            }
        }
    }

    /// How the steps so far went: their errors, else the most urgent wait,
    /// else whether a dry run would write; for a caller that goes on.
    pub(crate) fn outcome(&self) -> ForksOutcome {
        let tally = self.tally.borrow();
        if !tally.errors.is_empty() {
            return ForksOutcome::Failed(tally.errors.clone());
        }
        let urgent = tally.stops.iter().min_by_key(|w| land::waits_code(**w));
        match (urgent, tally.planned) {
            (Some(w), _) => ForksOutcome::Stopped(*w),
            (None, true) => ForksOutcome::Planned,
            (None, false) => ForksOutcome::Done,
        }
    }

    /// How many branches [`Forks::cleanup`] left, referenced.
    pub(crate) fn left(&self) -> usize {
        self.tally.borrow().left
    }

    /// The end of the run: the errors, then the exit status: 2 with an
    /// error, else the most urgent wait's (none for a dry run), else 0.
    pub(crate) fn finish(&self) -> ExitCode {
        let tally = self.tally.borrow();
        self.report.close();
        for e in &tally.errors {
            style::tell(self.cmd, Tone::Error, format!("error: {e}"));
        }
        if !tally.errors.is_empty() {
            return ExitCode::from(2);
        }
        if self.dry_run {
            self.report.say(Tone::Plain, "dry run, nothing was written");
            return ExitCode::SUCCESS;
        }
        if let Some(code) = tally.stops.iter().map(|w| land::waits_code(*w)).min() {
            return ExitCode::from(code);
        }
        let msg = match tally.wrote {
            true => "done",
            false => "nothing to do",
        };
        self.report.say(Tone::Good, msg);
        ExitCode::SUCCESS
    }
}

/// The base locks of `locks` with nodes that `matches`, as `<label>
/// (<node>, …)`.
fn referencing(locks: &[(String, Value)], matches: impl Fn(&Value) -> bool) -> Vec<String> {
    locks
        .iter()
        .filter_map(|(label, lock)| {
            let nodes: Vec<&str> = lock["nodes"]
                .as_object()?
                .iter()
                .filter(|(_, node)| matches(node))
                .map(|(key, _)| key.as_str())
                .collect();
            (!nodes.is_empty()).then(|| format!("{label} ({})", nodes.join(", ")))
        })
        .collect()
}

const SET: &str = "swl fork set";
const PROMOTE: &str = "swl fork promote";
const CLEANUP: &str = "swl fork cleanup";

/// `swl fork set <fork> <branch> <upstream-ref>[@rev]`.
pub fn run_set(config: &Config, args: &[String], dry_run: bool) -> Result<ExitCode> {
    let [fork, branch, upstream] = args else {
        bail!("swl fork set takes <fork> <branch> <upstream-ref>[@rev] (or --auto [<fork>...])");
    };
    let (upstream_ref, rev) = match upstream.split_once('@') {
        Some((r, rev)) => (r, Some(rev)),
        None => (upstream.as_str(), None),
    };
    if !valid_branch(branch) || by_name(branch).is_none() {
        bail!(
            "{branch:?} is not a fork branch swl sets: {CURRENT}, {CURRENT}/<X>, {NEXT} or \
             {NEXT}/<X>"
        );
    }
    if !valid_branch(upstream_ref) {
        bail!("{upstream_ref:?} is not a branch or tag name");
    }
    if let Some(rev) = rev
        && !is_rev(rev)
    {
        bail!("{rev:?} is not a full revision (40 hex digits)");
    }
    let forks = Forks::new(SET, config, GitHub::from_env(), dry_run);
    let fork = if fork.contains('/') {
        Repo::parse(fork)?
    } else {
        let common = CommonState::read(config, SET)?;
        find_fork(&declared_by_common(config, &common, &forks.report)?, fork)?
    };
    forks.set(&fork, branch, upstream_ref, rev);
    Ok(forks.finish())
}

/// `swl fork set --auto [<fork>...]`: a dry run when no fork is named,
/// unless `apply`.
pub fn run_set_auto(
    config: &Config,
    only: &[String],
    apply: bool,
    dry_run: bool,
) -> Result<ExitCode> {
    let dry_run = dry_run || (only.is_empty() && !apply);
    let forks = Forks::new(SET, config, GitHub::from_env(), dry_run);
    let common = CommonState::read(config, SET)?;
    let mut declared = declared_by_common(config, &common, &forks.report)?;
    if !only.is_empty() {
        let wanted = only
            .iter()
            .map(|name| find_fork(&declared, name).map(|f| f.key()))
            .collect::<Result<BTreeSet<_>>>()?;
        declared.retain(|(fork, _)| wanted.contains(&fork.key()));
    }
    if dry_run && only.is_empty() && !apply {
        forks
            .report
            .step("a dry run: with no fork named, swl fork set --auto writes only with --apply");
    }
    forks.set_auto(&declared);
    Ok(forks.finish())
}

/// `swl fork promote <common-rev>`.
pub fn run_promote(config: &Config, common_rev: &str, dry_run: bool) -> Result<ExitCode> {
    let rc = config.repo(COMMON_REPO)?;
    if let Some(remote) = base_remote(&rc.source, rc.base())? {
        Fetcher::new(true).fetch(&rc.source, &remote)?;
    }
    let Some(rev) = rev_parse(&rc.source, common_rev) else {
        bail!(
            "{common_rev} is not a commit of {COMMON_REPO} ({})",
            rc.source.display()
        );
    };
    let Some(lock) = check::lock_at(&rc.source, &rev)? else {
        bail!("{COMMON_REPO} has no flake.lock at {}", short(&rev));
    };
    let forks = Forks::new(PROMOTE, config, GitHub::from_env(), dry_run);
    forks.promote(&format!("{COMMON_REPO} {}", short(&rev)), &lock)?;
    Ok(forks.finish())
}

/// `swl fork cleanup [<fork>:<branch>...] [--common-branch <branch>...]`.
pub fn run_cleanup(
    config: &Config,
    fork_branches: &[String],
    common_branches: &[String],
    dry_run: bool,
) -> Result<ExitCode> {
    let mut candidates = Vec::new();
    for item in fork_branches {
        let Some((fork, branch)) = item.split_once(':') else {
            bail!("{item:?} is not <owner>/<repo>:<branch>");
        };
        if !valid_branch(branch) {
            bail!("{branch:?} is not a branch name");
        }
        candidates.push(Candidate::Fork(Repo::parse(fork)?, branch.to_string()));
    }
    candidates.extend(common_branches.iter().cloned().map(Candidate::Common));
    if candidates.is_empty() {
        bail!(
            "swl fork cleanup takes the branches to delete: <owner>/<repo>:<branch>, or --common-branch <branch>"
        );
    }
    let forks = Forks::new(CLEANUP, config, GitHub::from_env(), dry_run);
    let common = CommonState::read(config, CLEANUP)?;
    forks.cleanup(&common, &ForgeReader::from_env(), &candidates)?;
    Ok(forks.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::TempDir;

    fn g(dir: &Path, args: &[&str]) -> String {
        let out = crate::git::command()
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn a_current_fork_branch_pairs_with_the_next_one_of_its_suffix() {
        assert_eq!(
            next_of_current("swan-lake-current").as_deref(),
            Some("swan-lake-next")
        );
        assert_eq!(
            next_of_current("swan-lake-current/nixos-26.11").as_deref(),
            Some("swan-lake-next/nixos-26.11")
        );
        for other in [
            "swan-lake-current/",
            "swan-lake-currently",
            "swan-lake-next",
            "x",
        ] {
            assert_eq!(next_of_current(other), None, "{other}");
        }
    }

    #[test]
    fn a_lock_with_root_inputs_on_next_fork_branches_is_refused_by_name() {
        let node = |r: &str| {
            serde_json::json!({"original": {"type": "github", "owner": "binarin",
                                            "repo": "nixpkgs", "ref": r}})
        };
        let lock = serde_json::json!({"version": 7, "root": "root", "nodes": {
            "root": {"inputs": {"nixpkgs": "nixpkgs", "disko": "disko", "hm": "hm",
                                "follows": ["hm", "nixpkgs"]}},
            "nixpkgs": node("swan-lake-next/nixos-26.11"),
            "disko": node("swan-lake-current"),
            "hm": {"inputs": {"nixpkgs": "nixpkgs_2"}, "original": node("swan-lake-next")["original"]},
            "nixpkgs_2": node("swan-lake-next/nested"),
        }});
        assert_eq!(
            next_fork_inputs(&lock),
            [
                ("hm".to_string(), "swan-lake-next".to_string()),
                (
                    "nixpkgs".to_string(),
                    "swan-lake-next/nixos-26.11".to_string()
                ),
            ]
        );
        let why = next_forks_refusal("master", &lock).unwrap();
        assert!(
            why.starts_with(
                "master declares hm at swan-lake-next, nixpkgs at swan-lake-next/nixos-26.11 in \
                 flake.lock: "
            ),
            "{why}"
        );
        assert!(why.contains("swl experiment promote"), "{why}");
        let mut flipped = lock.clone();
        for key in ["nixpkgs", "hm"] {
            flipped["nodes"][key]["original"]["ref"] = "swan-lake-current".into();
        }
        assert_eq!(next_forks_refusal("master", &flipped), None);
    }

    #[test]
    fn a_delete_whose_lease_fails_waits_for_nobody() {
        let tmp = TempDir::new("swl-fork-test").unwrap();
        let (remote, src) = (tmp.path().join("remote.git"), tmp.path().join("src"));
        std::fs::create_dir_all(&src).unwrap();
        g(
            tmp.path(),
            &["init", "-q", "--bare", &remote.display().to_string()],
        );
        g(&src, &["init", "-q", "-b", "master"]);
        g(&src, &["commit", "-q", "--allow-empty", "-m", "a"]);
        let a = g(&src, &["rev-parse", "HEAD"]);
        g(&src, &["commit", "-q", "--allow-empty", "-m", "b"]);
        let url = format!("file://{}", remote.display());
        let branch = "swan-lake-next/x";
        g(
            &src,
            &["push", "-q", &url, &format!("HEAD:refs/heads/{branch}")],
        );
        let config = Config::default();
        let forks = Forks::new(
            CLEANUP,
            &config,
            GitHub::new("http://127.0.0.1:9".into(), None),
            false,
        );
        // Read at a, but at b on the remote: moved since it was read.
        forks.delete(&src, &url, branch, &a);
        assert_eq!(forks.tally.borrow().stops, [Waits::Nobody]);
        assert!(forks.tally.borrow().errors.is_empty());
        assert!(!g(&remote, &["branch", "--list", branch]).is_empty());
    }
}
