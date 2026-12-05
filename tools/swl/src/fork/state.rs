//! Common as `swl fork` reads it ([`CommonState`]): its master's lock, the
//! consumers' base locks, the running experiments, and the fork branches
//! they declare.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Result, anyhow, bail};
use serde_json::Value;

use super::{Repo, follow::by_name};
use crate::{
    bump::{self, BaseLock, COMMON_REPO, base_branch, rev_parse},
    check,
    common_next::{CommonRoot, common_roots},
    config::Config,
    experiment::RunningExperiments,
    git::{is_rev, short},
    lock_change,
    report::Report,
    ws_add::{Fetcher, base_remote},
};

/// The fork branches that a lock's root inputs declare (by their
/// `original`, as `flake.nix` declares them): GitHub sources at a
/// `swan-lake-current…` or `swan-lake-next…` ref, once each.
pub(crate) fn declared_fork_branches(lock: &Value) -> Result<Vec<(Repo, String)>> {
    let mut out: BTreeMap<(String, String), (Repo, String)> = BTreeMap::new();
    for (_, edge) in lock_change::root_inputs(lock)? {
        let Some(key) = edge.as_str() else { continue };
        let original = &lock["nodes"][key]["original"];
        let Some(branch) = original.get("ref").and_then(Value::as_str) else {
            continue;
        };
        if by_name(branch).is_none() {
            continue;
        }
        let Some(fork) = Repo::of_original(original) else {
            continue;
        };
        out.entry((fork.key(), branch.to_string()))
            .or_insert_with(|| (fork, branch.to_string()));
    }
    Ok(out.into_values().collect())
}

/// Common as `swl fork` reads it: its master's lock, the consumers' base
/// locks, and the running experiments.
pub(crate) struct CommonState {
    pub(super) src: PathBuf,
    pub(super) remote: String,
    pub(super) master: String,
    master_head: String,
    master_lock: Value,
    /// The branch the consumers declare for common (`swan-lake-current`).
    pub(super) promoted: String,
    consumers: Vec<BaseLock>,
    /// The repos of the config whose base could not be read, with why.
    unread: Vec<String>,
}

impl CommonState {
    /// Fetches common's source and the consumers' and reads them.
    pub(crate) fn read(config: &Config, cmd: &str) -> Result<Self> {
        let rc = config.repo(COMMON_REPO)?;
        let src = rc.source.clone();
        let base = rc.base();
        let Some(remote) = base_remote(&src, base)? else {
            bail!(
                "{COMMON_REPO}: its base {base} names no remote of {}",
                src.display()
            );
        };
        let master = base_branch(base).to_string();
        let fetcher = Fetcher::new(true);
        fetcher.fetch(&src, &remote)?;
        let master_head = rev_parse(&src, &format!("refs/remotes/{remote}/{master}"))
            .ok_or_else(|| anyhow!("{COMMON_REPO}: {base} is not known in {}", src.display()))?;
        let master_lock = check::lock_at(&src, &master_head)?
            .ok_or_else(|| anyhow!("{COMMON_REPO} has no flake.lock at {}", short(&master_head)))?;
        let consumers = bump::consumer_base_locks(config, &fetcher, cmd)?;
        Ok(Self {
            src,
            remote,
            master,
            master_head,
            master_lock,
            promoted: consumers.promoted,
            consumers: consumers.locks,
            unread: consumers.unread,
        })
    }

    /// The running experiments ([`RunningExperiments`]), each with who
    /// locks it (`swan-lake's common-next`).
    pub(crate) fn experiments(&self, config: &Config) -> BTreeMap<String, Vec<String>> {
        let bases = self.consumers.iter().map(|b| (b.repo.as_str(), &b.lock));
        RunningExperiments::of(config, bases, &self.promoted)
            .iter()
            .map(|(branch, inputs)| {
                let by = inputs
                    .iter()
                    .map(|i| format!("{}'s {}", i.consumer, i.input))
                    .collect();
                (branch.clone(), by)
            })
            .collect()
    }

    /// The lock of common's `branch` on its remote, as fetched; `None` when
    /// the branch or its lock is missing.
    fn branch_lock(&self, branch: &str) -> Result<Option<(String, Value)>> {
        let Some(head) = rev_parse(&self.src, &format!("refs/remotes/{}/{branch}", self.remote))
        else {
            return Ok(None);
        };
        Ok(check::lock_at(&self.src, &head)?.map(|lock| (head, lock)))
    }

    /// The locks that count as references for cleanup, labelled: common's
    /// master, each consumer's base, common's lock at the head of each
    /// running experiment's branch, and common's own lock at each rev
    /// that a base locks common (`common`, `common-next…`) at, so that a
    /// fork branch an experiment declares counts also when a consumer's
    /// lock lacks common's nested nodes (a `follows`). An error when a
    /// configured repo's base could not be read, or common's lock at a
    /// locked rev cannot be: the references would be incomplete.
    pub(super) fn reference_locks(&self, config: &Config) -> Result<Vec<(String, Value)>> {
        if !self.unread.is_empty() {
            bail!(
                "cannot read every configured repo's base lock, so what references a branch is \
                 not known: {}",
                self.unread.join("; ")
            );
        }
        let mut out = vec![(
            format!("{COMMON_REPO} {} {}", self.master, short(&self.master_head)),
            self.master_lock.clone(),
        )];
        let mut seen = BTreeSet::from([self.master_head.clone()]);
        for base in &self.consumers {
            let label = format!("{} {} {}", base.repo, base.branch, short(&base.head));
            out.push((label.clone(), base.lock.clone()));
            for CommonRoot { name, node, .. } in common_roots(config, &base.lock)
                .into_iter()
                .filter(|r| !r.follows)
            {
                let Some(rev) = node
                    .pointer("/locked/rev")
                    .and_then(Value::as_str)
                    .filter(|r| is_rev(r))
                else {
                    bail!("{label}: {name} has no full locked rev");
                };
                if !seen.insert(rev.to_string()) {
                    continue;
                }
                let Some(lock) = check::lock_at(&self.src, rev).ok().flatten() else {
                    bail!(
                        "cannot read {COMMON_REPO}'s flake.lock at {}, which {label} locks as \
                         {name}, in {}",
                        short(rev),
                        self.src.display()
                    );
                };
                out.push((
                    format!("{COMMON_REPO} {} ({label}'s {name})", short(rev)),
                    lock,
                ));
            }
        }
        // A running experiment's head may declare a fork branch that the
        // rev its consumers lock does not yet (it was levelled or moved on
        // since): its lock counts too.
        for branch in self.experiments(config).into_keys() {
            let Some((head, lock)) = self.branch_lock(&branch)? else {
                continue;
            };
            if seen.insert(head.clone()) {
                out.push((
                    format!(
                        "{COMMON_REPO} {branch} {} (a running experiment)",
                        short(&head)
                    ),
                    lock,
                ));
            }
        }
        Ok(out)
    }
}

/// The fork branches that common's master and its running experiment
/// branches declare, said under `common`, with where.
pub(super) fn declared_by_common(
    config: &Config,
    common: &CommonState,
    report: &Report,
) -> Result<Vec<(Repo, String)>> {
    let mut sources = vec![(
        format!("{} {}", common.master, short(&common.master_head)),
        common.master_lock.clone(),
    )];
    report.section("common");
    for (branch, by) in common.experiments(config) {
        match common.branch_lock(&branch)? {
            Some((head, lock)) => sources.push((
                format!("experiment {branch} {} ({})", short(&head), by.join(", ")),
                lock,
            )),
            None => report.warn(format!(
                "the experiment {branch} ({}) has no flake.lock on {}: its fork branches are not \
                 covered",
                by.join(", "),
                common.remote
            )),
        }
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (label, lock) in &sources {
        let declared = declared_fork_branches(lock)?;
        let names: Vec<String> = declared
            .iter()
            .map(|(fork, branch)| format!("{fork} {branch}"))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        report.list(&format!("{label} declares"), &names);
        for (fork, branch) in declared {
            if seen.insert((fork.key(), branch.clone())) {
                out.push((fork, branch));
            }
        }
    }
    Ok(out)
}

/// The fork among `declared` that `name` (`owner/repo`, or a repo name
/// that only one of them has) names.
pub(super) fn find_fork(declared: &[(Repo, String)], name: &str) -> Result<Repo> {
    let forks: BTreeMap<String, &Repo> = declared.iter().map(|(f, _)| (f.key(), f)).collect();
    if name.contains('/') {
        let want = Repo::parse(name)?;
        return forks
            .get(&want.key())
            .map(|f| (*f).clone())
            .ok_or_else(|| anyhow!("{name} is not a fork that common declares a branch of"));
    }
    let matching: Vec<&&Repo> = forks
        .values()
        .filter(|f| f.repo.eq_ignore_ascii_case(name))
        .collect();
    match matching.as_slice() {
        [one] => Ok((**one).clone()),
        [] => bail!("{name} is not a fork that common declares a branch of"),
        many => bail!(
            "{name} names several forks ({}): name one as <owner>/<repo>",
            many.iter()
                .map(|f| f.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_fork_branches_of_a_lock() {
        let lock = serde_json::json!({
            "root": "root",
            "version": 7,
            "nodes": {
                "root": { "inputs": {
                    "nixpkgs": "nixpkgs", "nixpkgs-unstable": "nixpkgs_2", "z-again": "nixpkgs_3",
                    "zw": "zw", "plain": "plain", "follows": ["nixpkgs"],
                } },
                "nixpkgs": { "original": { "type": "github", "owner": "binarin", "repo": "nixpkgs", "ref": "swan-lake-current/nixos-26.05" } },
                "nixpkgs_2": { "original": { "type": "github", "owner": "binarin", "repo": "nixpkgs", "ref": "swan-lake-next/nixpkgs-unstable" } },
                "nixpkgs_3": { "original": { "type": "github", "owner": "BinArin", "repo": "nixpkgs", "ref": "swan-lake-next/nixpkgs-unstable" } },
                "zw": { "original": { "type": "git", "url": "https://forgejo.example/zw", "ref": "swan-lake-current" } },
                "plain": { "original": { "type": "github", "owner": "binarin", "repo": "x" } },
            }
        });
        let got: Vec<String> = declared_fork_branches(&lock)
            .unwrap()
            .into_iter()
            .map(|(f, b)| format!("{f} {b}"))
            .collect();
        assert_eq!(
            got,
            [
                "binarin/nixpkgs swan-lake-current/nixos-26.05",
                "binarin/nixpkgs swan-lake-next/nixpkgs-unstable",
            ]
        );
    }

    #[test]
    fn forks_by_name() {
        let declared = vec![
            (Repo::parse("binarin/nixpkgs").unwrap(), "a".to_string()),
            (Repo::parse("binarin/disko").unwrap(), "a".to_string()),
            (Repo::parse("other/disko").unwrap(), "a".to_string()),
        ];
        assert_eq!(
            find_fork(&declared, "nixpkgs").unwrap().to_string(),
            "binarin/nixpkgs"
        );
        assert_eq!(
            find_fork(&declared, "BinArin/NixPkgs").unwrap().to_string(),
            "binarin/nixpkgs"
        );
        let e = find_fork(&declared, "disko").unwrap_err().to_string();
        assert!(e.contains("several forks"), "{e}");
        assert!(find_fork(&declared, "home-manager").is_err());
        assert!(Repo::parse("binarin").is_err());
        assert!(Repo::parse("binarin/../x").is_err());
    }
}
