//! The consumers: the repos of the config whose base branch locks common,
//! read at that base, and the experiments they run or start.

use std::{collections::BTreeSet, path::PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::{
    ancestry, check,
    common_next::{CommonRoot, common_roots},
    config::{Config, RepoConfig},
    experiment::{RunningExperiments, START_BRANCH_PREFIX},
    git::{base_branch, git, is_ancestor, is_rev, rev_parse},
    lock_change, pin_policy,
    relock::follows_common,
    start,
    ws_add::{Fetcher, base_remote},
};

/// The shared repo that the consumers lock.
pub const COMMON_REPO: &str = "swan-lake-common";

/// The repo below common, which common locks.
pub const ZWANENZANG_REPO: &str = "zwanenzang";

/// One of a consumer's root inputs of common.
#[derive(Debug)]
pub(crate) struct CommonInput {
    pub(crate) name: String,
    pub(crate) rev: String,
    /// The declared ref; `None` for the default branch.
    branch: Option<String>,
    /// The declared source's git URL (the GitHub mirror).
    declared_source: Option<String>,
}

/// A repo of the config that pins common: its source, the head of its base
/// branch on the forge, and its lock there.
#[derive(Debug)]
pub(crate) struct Consumer {
    pub(crate) name: String,
    pub(crate) source: PathBuf,
    pub(crate) remote: String,
    pub(crate) branch: String,
    pub(crate) head: String,
    pub(crate) lock: Value,
    pub(crate) inputs: Vec<CommonInput>,
    /// Its experiment inputs (`common-next…`) declared at a branch of
    /// common: a running experiment's, or the idle slot.
    next: Vec<CommonInput>,
}

impl Consumer {
    /// The branch of common that its base declares the experiment input
    /// `input` at; `None` without one.
    pub(crate) fn next_branch(&self, input: &str) -> Option<&str> {
        self.next
            .iter()
            .find(|i| i.name == input)
            .and_then(|i| i.branch.as_deref())
    }

    /// Whether its base declares the experiment input `input` as an idle
    /// slot: it follows `common`, or is declared at common's master as
    /// `common` is.
    pub(crate) fn idle(&self, config: &Config, input: &str) -> bool {
        follows_common(&self.lock, input)
            || self.next_branch(input) == Some(base_branch(config.base_for(COMMON_REPO)))
    }

    /// Its start branches ([`START_BRANCH_PREFIX`]) that its base does not
    /// have: `(the input, the branch's tip)`, each tip fetched when not
    /// known here. Asked of its remote (`ls-remote`, through `fetcher`) when
    /// `fetcher` fetches, else read from the refs already known.
    pub(crate) fn start_branches(&self, fetcher: &Fetcher) -> Result<Vec<(String, String)>> {
        let pattern = format!("refs/heads/{START_BRANCH_PREFIX}*");
        let listed: Vec<(String, String)> = match fetcher.enabled() {
            true => {
                let out = fetcher.ls_remote(&self.source, &self.remote, &pattern)?;
                start::parse_ls_remote(&out)
                    .into_iter()
                    .filter_map(|(sha, r)| {
                        let b = r.strip_prefix("refs/heads/")?;
                        Some((b.to_string(), sha.to_string()))
                    })
                    .collect()
            }
            false => {
                let prefix = format!("refs/remotes/{}/", self.remote);
                let out = git(
                    &self.source,
                    &[
                        "for-each-ref",
                        "--format=%(objectname)%09%(refname)",
                        &format!("{prefix}{START_BRANCH_PREFIX}*"),
                    ],
                )?;
                start::parse_ls_remote(&out)
                    .into_iter()
                    .filter_map(|(sha, r)| {
                        let b = r.strip_prefix(&prefix)?;
                        Some((b.to_string(), sha.to_string()))
                    })
                    .collect()
            }
        };
        let mut out = Vec::new();
        for (branch, tip) in listed {
            let Some(input) = branch.strip_prefix(START_BRANCH_PREFIX) else {
                continue;
            };
            if !pin_policy::is_next_name(input) {
                continue;
            }
            if rev_parse(&self.source, &tip).is_none() {
                let refspec = format!("refs/heads/{branch}");
                git(&self.source, &["fetch", "--quiet", &self.remote, &refspec])?;
            }
            if !is_ancestor(&self.source, &tip, &self.head) {
                out.push((input.to_string(), tip));
            }
        }
        Ok(out)
    }

    /// Its experiment inputs (`common-next…`) that `flake.nix` declares at
    /// common's `branch`, as its base locks them.
    pub(crate) fn inputs_at(&self, branch: &str) -> Vec<String> {
        self.next
            .iter()
            .filter(|i| i.branch.as_deref() == Some(branch))
            .map(|i| i.name.clone())
            .collect()
    }
}

/// The root inputs of `lock` that are common: direct nodes of the repo by
/// both their sources, other than the experiment inputs (`common-next…`).
fn common_inputs(config: &Config, lock: &Value) -> Result<Vec<CommonInput>> {
    let mut out = Vec::new();
    for (name, edge) in lock_change::root_inputs(lock)? {
        let Some(key) = edge.as_str() else { continue };
        if pin_policy::is_next_name(&name) {
            continue;
        }
        let node = &lock["nodes"][key];
        if !check::node_names_repo(config, node, COMMON_REPO) {
            continue;
        }
        let rev = node
            .pointer("/locked/rev")
            .and_then(Value::as_str)
            .filter(|r| is_rev(r))
            .ok_or_else(|| anyhow!("{name}: no full locked rev"))?;
        let original = &node["original"];
        out.push(CommonInput {
            name,
            rev: rev.to_string(),
            branch: original
                .get("ref")
                .and_then(Value::as_str)
                .map(str::to_string),
            declared_source: ancestry::git_url(original),
        });
    }
    Ok(out)
}

/// The branch of common that `lock` declares its root input `input` at
/// (by its node's `original` ref).
pub(crate) fn locked_branch(config: &Config, lock: &Value, input: &str) -> Option<String> {
    common_roots(config, lock)
        .into_iter()
        .find(|r| !r.follows && r.name == input)
        .and_then(|r| {
            r.node
                .pointer("/original/ref")?
                .as_str()
                .map(str::to_string)
        })
}

/// The root inputs of `lock` that are experiment inputs (`common-next…`)
/// of common declared at a branch, with a full locked rev.
fn next_inputs(config: &Config, lock: &Value) -> Vec<CommonInput> {
    common_roots(config, lock)
        .into_iter()
        .filter(|r| !r.follows && pin_policy::is_next_name(&r.name))
        .filter_map(|CommonRoot { name, node, .. }| {
            let original = &node["original"];
            let rev = node
                .pointer("/locked/rev")
                .and_then(Value::as_str)
                .filter(|r| is_rev(r))?;
            if original.get("rev").is_some() {
                return None;
            }
            Some(CommonInput {
                name,
                rev: rev.to_string(),
                branch: Some(original.get("ref")?.as_str()?.to_string()),
                declared_source: ancestry::git_url(original),
            })
        })
        .collect()
}

/// The repos of the config other than common whose base branch locks
/// common, each fetched.
pub(crate) fn consumers(config: &Config, fetcher: &Fetcher) -> Result<Vec<Consumer>> {
    Ok(consumers_and_unread(config, fetcher)?.0)
}

/// The [`consumers`], and the repos of the config whose base could not be
/// read (it names no remote), with why.
fn consumers_and_unread(
    config: &Config,
    fetcher: &Fetcher,
) -> Result<(Vec<Consumer>, Vec<String>)> {
    let mut out = Vec::new();
    let mut unread = Vec::new();
    for (name, rc) in config.repos() {
        if name == COMMON_REPO {
            continue;
        }
        match consumer_at_base(config, fetcher, name, rc)? {
            Ok(consumer) => out.extend(consumer),
            Err(why) => unread.push(why),
        }
    }
    Ok((out, unread))
}

/// The repo `name` as a consumer at its base, fetched: `None` when it is
/// not one; `Err` with why when its base names no remote, so that it is
/// not read.
fn consumer_at_base(
    config: &Config,
    fetcher: &Fetcher,
    name: &str,
    rc: &RepoConfig,
) -> Result<Result<Option<Consumer>, String>> {
    let base = rc.base();
    let Some(remote) = base_remote(&rc.source, base)? else {
        tracing::debug!(%name, %base, "not a consumer: its base names no remote");
        return Ok(Err(format!(
            "{name}: its base {base} names no remote of {}",
            rc.source.display()
        )));
    };
    fetcher.fetch(&rc.source, &remote)?;
    consumer_of(config, name, rc, remote).map(Ok)
}

/// The repo `name` as a consumer at its base's remote-tracking branch of
/// `remote`, as fetched; `None` when that does not lock common.
pub(crate) fn consumer_of(
    config: &Config,
    name: &str,
    rc: &RepoConfig,
    remote: String,
) -> Result<Option<Consumer>> {
    let base = rc.base();
    let branch = base_branch(base).to_string();
    let Some(head) = rev_parse(&rc.source, &format!("refs/remotes/{remote}/{branch}")) else {
        bail!("{name}: {base} is not known in {}", rc.source.display());
    };
    let Some(lock) = check::lock_at(&rc.source, &head)? else {
        tracing::debug!(%name, "not a consumer: no flake.lock");
        return Ok(None);
    };
    let inputs = common_inputs(config, &lock).with_context(|| format!("{name}'s flake.lock"))?;
    if inputs.is_empty() {
        tracing::debug!(%name, "not a consumer: no common input");
        return Ok(None);
    }
    let next = next_inputs(config, &lock);
    Ok(Some(Consumer {
        name: name.to_string(),
        source: rc.source.clone(),
        remote,
        branch,
        head,
        lock,
        inputs,
        next,
    }))
}

/// The names of the [`consumers`]: the repos of the config other than
/// common whose base branch locks common, each fetched.
pub(crate) fn consumer_names(config: &Config, fetcher: &Fetcher) -> Result<Vec<String>> {
    Ok(consumers(config, fetcher)?
        .into_iter()
        .map(|c| c.name)
        .collect())
}

/// One consumer's base branch as `swl fork` and `swl ls` read it: its
/// name, the base branch and its head, and its `flake.lock` there.
pub(crate) struct BaseLock {
    pub(crate) repo: String,
    pub(crate) branch: String,
    pub(crate) head: String,
    pub(crate) lock: Value,
}

/// The consumers' base locks, as `swl fork` reads what they reference.
pub(crate) struct ConsumerBaseLocks {
    pub(crate) locks: Vec<BaseLock>,
    /// The repos of the config whose base could not be read, with why: a
    /// consumer among them would go unseen.
    pub(crate) unread: Vec<String>,
}

/// The base `flake.lock` of each of the [`consumers`] (each fetched); for
/// `swl fork`.
pub(crate) fn consumer_base_locks(config: &Config, fetcher: &Fetcher) -> Result<ConsumerBaseLocks> {
    let (consumers, unread) = consumers_and_unread(config, fetcher)?;
    let locks = consumers
        .into_iter()
        .map(|c| BaseLock {
            repo: c.name,
            branch: c.branch,
            head: c.head,
            lock: c.lock,
        })
        .collect();
    Ok(ConsumerBaseLocks { locks, unread })
}

/// For each repo of the config other than common, in the order of
/// [`consumers`], its base fetched: its base lock when it locks common,
/// `None` when it is not a consumer, or why it cannot be read (as
/// [`consumers_and_unread`] says, or its own error); for `swl ls`, which
/// reads the others.
pub(crate) fn base_locks_by_repo(
    config: &Config,
    fetcher: &Fetcher,
) -> Vec<(String, Result<Option<BaseLock>>)> {
    config
        .repos()
        .filter(|(name, _)| *name != COMMON_REPO)
        .map(|(name, _)| (name.to_string(), base_lock(config, fetcher, name)))
        .collect()
}

/// The repo `name`'s base fetched: its base lock when it locks common,
/// `None` when it is not a consumer (common is none), or why it cannot be
/// read, as [`base_locks_by_repo`] reads each.
pub(crate) fn base_lock(
    config: &Config,
    fetcher: &Fetcher,
    name: &str,
) -> Result<Option<BaseLock>> {
    if name == COMMON_REPO {
        return Ok(None);
    }
    let rc = config.repo(name)?;
    consumer_at_base(config, fetcher, name, rc)
        .and_then(|r| r.map_err(anyhow::Error::msg))
        .map(|c| {
            c.map(|c| BaseLock {
                repo: c.name,
                branch: c.branch,
                head: c.head,
                lock: c.lock,
            })
        })
}

/// The running experiments that the [`consumers`]' base locks run (each
/// fetched), and those their start branches start
/// ([`RunningExperiments::add_starting`]).
pub(crate) fn running_experiments(
    config: &Config,
    fetcher: &Fetcher,
) -> Result<RunningExperiments> {
    experiments_of(config, &consumers(config, fetcher)?, fetcher)
}

/// [`running_experiments`] of `consumers`.
pub(crate) fn experiments_of(
    config: &Config,
    consumers: &[Consumer],
    fetcher: &Fetcher,
) -> Result<RunningExperiments> {
    let bases = consumers.iter().map(|c| (c.name.as_str(), &c.lock));
    let mut running = RunningExperiments::of(config, bases);
    for c in consumers {
        for (input, tip) in c.start_branches(fetcher)? {
            if let Some(lock) = check::lock_at(&c.source, &tip)? {
                running.add_starting(config, &c.name, &input, &lock);
            }
        }
    }
    Ok(running)
}

/// The sources that `consumers` declare common at (the GitHub mirror).
pub(crate) fn mirrors(consumers: &[Consumer]) -> BTreeSet<String> {
    let inputs = consumers.iter().flat_map(|c| &c.inputs);
    inputs.filter_map(|i| i.declared_source.clone()).collect()
}
