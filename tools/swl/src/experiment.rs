//! The running `common-next…` experiments, derived, with no marker: a
//! branch of common is one while a consumer's base locks it as a
//! `common-next…` root input (by its `original` ref), other than the
//! promotion branch (`swan-lake-current`) and master. Its common MR is
//! landed by `swl experiment promote`, not by `swl land`, and no consumer's
//! `swl.toml` names it: the consumers lock the branch itself, so `swl
//! publish` writes no entry for it, and `swl experiment start` uses none
//! either. Before start's consumer MR lands, no base locks the branch: so
//! that `land` does not merge and promote it meanwhile, a branch that a
//! consumer's start branch ([`START_BRANCH_PREFIX`], not in its base) locks
//! so counts too, as starting ([`RunningExperiments::add_starting`]).

pub(crate) mod abandon;
mod cleanup;
pub(crate) mod opt;
pub(crate) mod promote;
pub(crate) mod start;

use std::{collections::BTreeMap, fmt, path::Path};

use serde_json::Value;

use crate::{
    bump::{COMMON_REPO, base_branch},
    common_next::{CommonRoot, common_roots},
    config::Config,
    git::{git_ok, is_rev},
    pin_policy,
};

/// The branch of a consumer's start MR (`swl experiment start`) is this,
/// then the input it retargets.
pub(crate) const START_BRANCH_PREFIX: &str = "swl-experiment-start-";

/// A consumer's input that runs an experiment: `swan-lake`'s `common-next`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperimentInput {
    pub consumer: String,
    pub input: String,
    /// The rev the consumer's base locks it at; `None` without a full one.
    /// For a starting one, the rev its start branch locks.
    pub rev: Option<String>,
    /// Not in the consumer's base yet: its start branch locks it.
    pub starting: bool,
}

/// `common-next of swan-lake`, and for a starting one `common-next of
/// swan-lake, starting in swl-experiment-start-common-next`.
impl fmt::Display for ExperimentInput {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} of {}", self.input, self.consumer)?;
        if self.starting {
            write!(f, ", starting in {START_BRANCH_PREFIX}{}", self.input)?;
        }
        Ok(())
    }
}

/// The running experiments: each branch of common, with the consumers'
/// inputs that lock it.
#[derive(Debug, Default)]
pub(crate) struct RunningExperiments(BTreeMap<String, Vec<ExperimentInput>>);

impl RunningExperiments {
    /// The experiments that the consumers' base locks `bases` (`(consumer,
    /// lock)`) run, given the branch they declare for common (`promoted`).
    pub(crate) fn of<'a>(
        config: &Config,
        bases: impl IntoIterator<Item = (&'a str, &'a Value)>,
        promoted: &str,
    ) -> Self {
        let mut out = Self::default();
        for (consumer, lock) in bases {
            out.add(config, consumer, lock, None, promoted);
        }
        out
    }

    /// Adds what `consumer`'s `lock` runs: every `common-next…` input, or
    /// with `only` that one, as starting.
    fn add(
        &mut self,
        config: &Config,
        consumer: &str,
        lock: &Value,
        only: Option<&str>,
        promoted: &str,
    ) {
        let master = base_branch(config.base_for(COMMON_REPO));
        for CommonRoot {
            name: input, node, ..
        } in common_roots(config, lock)
            .into_iter()
            .filter(|r| !r.follows)
        {
            if !pin_policy::is_next_name(&input) || only.is_some_and(|o| o != input) {
                continue;
            }
            let Some(branch) = node.pointer("/original/ref").and_then(Value::as_str) else {
                continue;
            };
            if branch == promoted || branch == master {
                continue;
            }
            let inputs = self.0.entry(branch.to_string()).or_default();
            if only.is_some()
                && inputs
                    .iter()
                    .any(|i| i.consumer == consumer && i.input == input)
            {
                continue;
            }
            inputs.push(ExperimentInput {
                consumer: consumer.to_string(),
                input,
                rev: node
                    .pointer("/locked/rev")
                    .and_then(Value::as_str)
                    .filter(|r| is_rev(r))
                    .map(str::to_string),
                starting: only.is_some(),
            });
        }
    }

    /// Adds the experiment that `consumer`'s start branch for `input`
    /// starts: `lock`, at the branch's tip (not in the consumer's base),
    /// locking `input` at a branch of common other than `promoted` and
    /// master; that input is starting. Nothing when the base runs it
    /// there already.
    pub(crate) fn add_starting(
        &mut self,
        config: &Config,
        consumer: &str,
        input: &str,
        lock: &Value,
        promoted: &str,
    ) {
        self.add(config, consumer, lock, Some(input), promoted);
    }

    /// The inputs that run the MR of `repo` with the head branch `branch`
    /// as an experiment: empty unless `repo` is common and a running
    /// experiment's branch is `branch`.
    pub(crate) fn of_mr(&self, repo: &str, branch: &str) -> &[ExperimentInput] {
        match repo == COMMON_REPO {
            true => self.0.get(branch).map_or(&[], Vec::as_slice),
            false => &[],
        }
    }

    /// The inputs that the consumers' bases lock common's `branch` as, the
    /// starting ones left out: those `swl start` joins the experiment
    /// through. Empty when `branch` is no running experiment's.
    pub(crate) fn locked_by_bases(&self, branch: &str) -> Vec<&ExperimentInput> {
        self.of_mr(COMMON_REPO, branch)
            .iter()
            .filter(|i| !i.starting)
            .collect()
    }

    /// Running experiments of `branch` alone, for tests: `(consumer, input,
    /// starting)` each.
    #[cfg(test)]
    pub(crate) fn of_branch(branch: &str, inputs: &[(&str, &str, bool)]) -> Self {
        let inputs = inputs
            .iter()
            .map(|(consumer, input, starting)| ExperimentInput {
                consumer: consumer.to_string(),
                input: input.to_string(),
                rev: None,
                starting: *starting,
            })
            .collect();
        Self(BTreeMap::from([(branch.to_string(), inputs)]))
    }

    /// The experiments' branches, with their inputs.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Vec<ExperimentInput>)> {
        self.0.iter()
    }

    /// The running experiment that the checkout of common in `dir`, on
    /// `branch` (`None` when detached), is on or was made from: its branch
    /// is `branch`, or the merge base of HEAD and `<remote>/<experiment>`
    /// is not in `base` (`origin/master`). Nothing when `base` is not known
    /// here.
    pub(crate) fn under(
        &self,
        dir: &Path,
        branch: Option<&str>,
        remote: &str,
        base: &str,
    ) -> Option<UnderExperiment> {
        let tip = |b: &str| format!("refs/remotes/{remote}/{b}");
        let known = |r: &str| {
            git_ok(
                dir,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{r}^{{commit}}"),
                ],
            )
            .is_some()
        };
        let ahead = |b: &str| {
            let tip = tip(b);
            !known(&tip) || git_ok(dir, &["merge-base", "--is-ancestor", "HEAD", &tip]).is_none()
        };
        let found = |b: &str, inputs: &[ExperimentInput], forked| UnderExperiment {
            branch: b.to_string(),
            remote_branch: format!("{remote}/{b}"),
            inputs: inputs.to_vec(),
            forked,
            ahead: ahead(b),
        };
        if let Some((b, inputs)) = branch.and_then(|b| self.0.get_key_value(b)) {
            return Some(found(b, inputs, false));
        }
        if !known(base) {
            return None;
        }
        self.0.iter().find_map(|(b, inputs)| {
            let tip = tip(b);
            if !known(&tip) {
                return None;
            }
            let mb = git_ok(dir, &["merge-base", "HEAD", &tip])?;
            git_ok(dir, &["merge-base", "--is-ancestor", &mb, base])
                .is_none()
                .then(|| found(b, inputs, true))
        })
    }
}

/// A checkout of common on a running experiment's branch, or on a branch
/// made from it ([`RunningExperiments::under`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnderExperiment {
    /// The experiment's branch.
    pub(crate) branch: String,
    /// The experiment's branch on the remote: `<remote>/<branch>`.
    pub(crate) remote_branch: String,
    pub(crate) inputs: Vec<ExperimentInput>,
    /// On another branch, made from the experiment's.
    pub(crate) forked: bool,
    /// HEAD has commits that the experiment's branch on the remote lacks
    /// (all of them when that branch is not known here).
    pub(crate) ahead: bool,
}

impl UnderExperiment {
    /// `common-next of swan-lake, …`.
    pub(crate) fn inputs_text(&self) -> String {
        self.inputs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// What a checkout on `branch` with commits of its own (or `dirty`
    /// with uncommitted changes) is: `<branch> is the running experiment
    /// …`, or `<branch> is made from <experiment>, the running experiment
    /// …`, and what HEAD has.
    pub(crate) fn local_work(&self, branch: Option<&str>, dirty: bool) -> String {
        let what = match (self.forked, branch) {
            (false, _) => format!(
                "{} is the running experiment {}",
                self.branch,
                self.inputs_text()
            ),
            (true, b) => format!(
                "{} is made from {}, the running experiment {}",
                b.unwrap_or("HEAD"),
                self.branch,
                self.inputs_text()
            ),
        };
        let r = &self.remote_branch;
        let has = match (self.ahead, dirty) {
            (true, true) => format!("commits not on {r} and uncommitted changes"),
            (true, false) => format!("commits not on {r}"),
            (false, _) => "uncommitted changes".to_string(),
        };
        format!("{what}, and has {has}")
    }
}

/// Why work on a running experiment's branch is not published: the
/// experiment's branch holds only what swl writes, and fixes go to master.
pub(crate) const FIX_ON_MASTER: &str = "an experiment's branch holds only what swl writes: make \
     the fix on master instead, in a workspace off master, conditional where the experiment's \
     dependencies differ; the next merge train brings it into the experiment";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn experiments_are_common_next_branches_other_than_promoted_and_master() {
        let config = Config::parse("[repos.swan-lake-common]\nsource = \"/src/common\"\n").unwrap();
        let node = |r: &str| {
            serde_json::json!({
                "original": { "type": "github", "owner": "binarin", "repo": "swan-lake-common", "ref": r },
                "locked": { "type": "github", "owner": "binarin", "repo": "swan-lake-common", "rev": "0".repeat(40) },
            })
        };
        let lock = |inputs: &[(&str, &str)]| {
            let mut nodes = serde_json::Map::new();
            let mut root = serde_json::Map::new();
            for (name, r) in inputs {
                nodes.insert(name.to_string(), node(r));
                root.insert(name.to_string(), (*name).into());
            }
            nodes.insert("root".into(), serde_json::json!({ "inputs": root }));
            serde_json::json!({ "root": "root", "version": 7, "nodes": nodes })
        };
        let sl = lock(&[
            ("common", "current"),
            ("common-next", "sl-0108-exp"),
            ("common-next-x", "current"),
            ("other", "sl-0099-not-next"),
        ]);
        let nc = lock(&[("common", "current"), ("common-next-y", "master")]);
        let both = lock(&[
            ("common-next", "sl-0108-exp"),
            ("common-next-z", "exp/sl-0110/z"),
        ]);
        let running = RunningExperiments::of(
            &config,
            [("swan-lake", &sl), ("nixos-config", &nc), ("zw", &both)],
            "current",
        );
        let got: Vec<String> = running
            .of_mr(COMMON_REPO, "sl-0108-exp")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(got, ["common-next of swan-lake", "common-next of zw"]);
        assert_eq!(running.iter().count(), 2);
        // A branch with slashes is the whole ref, not a prefix of it.
        let z: Vec<String> = running
            .of_mr(COMMON_REPO, "exp/sl-0110/z")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(z, ["common-next-z of zw"]);
        assert!(running.of_mr(COMMON_REPO, "exp/sl-0110").is_empty());
        assert!(running.of_mr(COMMON_REPO, "z").is_empty());
        assert!(running.of_mr("swan-lake", "sl-0108-exp").is_empty());
        assert!(running.of_mr(COMMON_REPO, "current").is_empty());
        assert!(running.of_mr(COMMON_REPO, "sl-0099-not-next").is_empty());

        // A start branch's lock adds its input alone, as starting; an input
        // the base runs there already stays as it is.
        let mut running = running;
        let start = lock(&[
            ("common", "current"),
            ("common-next", "sl-0147-new"),
            ("common-next-q", "sl-0147-other"),
        ]);
        running.add_starting(&config, "swan-lake", "common-next", &start, "current");
        running.add_starting(&config, "zw", "common-next", &both, "current");
        let got: Vec<String> = running
            .of_mr(COMMON_REPO, "sl-0147-new")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            got,
            ["common-next of swan-lake, starting in swl-experiment-start-common-next"]
        );
        assert!(running.of_mr(COMMON_REPO, "sl-0147-other").is_empty());
        assert!(running.locked_by_bases("sl-0147-new").is_empty());
        assert_eq!(running.locked_by_bases("sl-0108-exp").len(), 2);
        let exp: Vec<String> = running
            .of_mr(COMMON_REPO, "sl-0108-exp")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(exp, ["common-next of swan-lake", "common-next of zw"]);
    }
}
