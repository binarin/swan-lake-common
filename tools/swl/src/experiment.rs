//! The running `common-next…` experiments, derived, with no marker: a
//! branch of common is one while a consumer's base locks it as a
//! `common-next…` root input (by its `original` ref), other than the
//! promotion branch (`swan-lake-current`) and master. Its common MR is
//! landed by `swl experiment promote`, not by `swl land`, and no consumer's
//! `swl.toml` names it: the consumers lock the branch itself, so `swl
//! publish` writes no entry for it, and `swl experiment start` (SL-147) must
//! not use one either (before its consumer MR lands, no base locks the
//! branch, so `land` would merge and promote it).

pub(crate) mod promote;

use std::{collections::BTreeMap, fmt};

use serde_json::Value;

use crate::{
    bump::{COMMON_REPO, base_branch},
    check,
    config::Config,
    git::is_rev,
    lock_change, pin_policy,
};

/// A consumer's input that runs an experiment: `swan-lake`'s `common-next`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperimentInput {
    pub consumer: String,
    pub input: String,
    /// The rev the consumer's base locks it at; `None` without a full one.
    pub rev: Option<String>,
}

/// `common-next of swan-lake`.
impl fmt::Display for ExperimentInput {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} of {}", self.input, self.consumer)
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
        let master = base_branch(config.base_for(COMMON_REPO));
        let mut out: BTreeMap<String, Vec<ExperimentInput>> = BTreeMap::new();
        for (consumer, lock) in bases {
            for (input, node) in common_roots(config, lock) {
                if !pin_policy::is_next_name(&input) {
                    continue;
                }
                let Some(branch) = node.pointer("/original/ref").and_then(Value::as_str) else {
                    continue;
                };
                if branch != promoted && branch != master {
                    out.entry(branch.to_string())
                        .or_default()
                        .push(ExperimentInput {
                            consumer: consumer.to_string(),
                            input,
                            rev: node
                                .pointer("/locked/rev")
                                .and_then(Value::as_str)
                                .filter(|r| is_rev(r))
                                .map(str::to_string),
                        });
                }
            }
        }
        Self(out)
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

    /// The experiments' branches, with their inputs.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Vec<ExperimentInput>)> {
        self.0.iter()
    }
}

/// The root inputs of `lock` that are common (`common`, `common-next…`):
/// nodes of the repo by both their sources.
pub(crate) fn common_roots<'a>(config: &Config, lock: &'a Value) -> Vec<(String, &'a Value)> {
    let Ok(inputs) = lock_change::root_inputs(lock) else {
        return Vec::new();
    };
    inputs
        .into_iter()
        .filter_map(|(name, edge)| {
            let node = &lock["nodes"][edge.as_str()?];
            check::node_names_repo(config, node, COMMON_REPO).then_some((name, node))
        })
        .collect()
}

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
    }
}
