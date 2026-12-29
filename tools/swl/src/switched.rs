//! Consumers that declare common at its `master`. Their common changes land
//! by plain merges: the consumer's MR locks the commit of common's open MR,
//! and merges after it.

use anyhow::Result;
use serde_json::Value;

use crate::{
    bump::{COMMON_REPO, ZWANENZANG_REPO, base_branch},
    check::node_names_repo,
    common_next::common_roots,
    config::Config,
    forge::{PrInfo, PrReader, slug},
    lock_change::{resolve_path, root_inputs},
    mr_ref::MrRef,
    pin_policy::is_next_name,
};

/// A consumer's direct root input of common, experiment inputs aside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Common {
    /// The input's name (`common`).
    pub input: String,
    pub rev: String,
    pub at_master: bool,
}

/// The input of common that `lock` locks; `None` for a lock without one.
pub fn common(config: &Config, lock: &Value) -> Option<Common> {
    let master = base_branch(config.base_for(COMMON_REPO));
    common_roots(config, lock)
        .into_iter()
        .find(|r| !r.follows && !is_next_name(&r.name) && r.rev().is_some())
        .map(|r| {
            let original = &r.node["original"];
            Common {
                rev: r.rev().unwrap_or_default().to_string(),
                at_master: original["type"] == "github"
                    && original.get("rev").is_none()
                    && original
                        .get("ref")
                        .is_none_or(|b| b.as_str() == Some(master)),
                input: r.name,
            }
        })
}

/// [`common`] of a consumer that declares it at common's master.
pub fn switched(config: &Config, lock: &Value) -> Option<Common> {
    common(config, lock).filter(|c| c.at_master)
}

/// The name of common's own input zwanenzang in common's lock, and the rev
/// it locks.
pub fn zwanenzang(config: &Config, common_lock: &Value) -> Result<Option<(String, String)>> {
    Ok(root_inputs(common_lock)?
        .into_iter()
        .filter_map(|(name, edge)| {
            let node = &common_lock["nodes"][edge.as_str()?];
            let rev = node.pointer("/locked/rev")?.as_str()?;
            node_names_repo(config, node, ZWANENZANG_REPO).then(|| (name, rev.to_string()))
        })
        .next())
}

/// [`zwanenzang`] as the consumer's `lock` has it below its input
/// `common`; `None` also when it follows another input.
pub fn nested_zwanenzang(config: &Config, lock: &Value, common: &str) -> Option<(String, String)> {
    let key = resolve_path(lock, common).ok()?;
    lock["nodes"][key.as_str()]["inputs"]
        .as_object()?
        .iter()
        .find_map(|(name, edge)| {
            let node = &lock["nodes"][edge.as_str()?];
            let rev = node.pointer("/locked/rev")?.as_str()?;
            node_names_repo(config, node, ZWANENZANG_REPO).then(|| (name.clone(), rev.to_string()))
        })
}

/// The open MR of common that the consumer's MR `mr` waits for: one it
/// depends on, the one of the same `branch` first, else one of the same
/// branch.
pub fn open_common_mr(reader: &dyn PrReader, mr: &MrRef, branch: &str) -> Result<Option<PrInfo>> {
    let common = slug(COMMON_REPO);
    // Who may not read the dependencies still finds it by its branch.
    let on: Vec<u64> = reader
        .dependencies(&mr.repo, mr.number)
        .unwrap_or_else(|e| {
            tracing::debug!(mr = %mr.repo, error = %format!("{e:#}"), "reading its dependencies");
            Vec::new()
        })
        .into_iter()
        .filter(|(repo, _)| repo.eq_ignore_ascii_case(&common))
        .map(|(_, n)| n)
        .collect();
    let open = reader.open_prs(COMMON_REPO)?.unwrap_or_default();
    let mut found: Vec<PrInfo> = open
        .into_iter()
        .filter(|p| on.contains(&p.number) || (on.is_empty() && p.branch() == branch))
        .collect();
    found.sort_by_key(|p| (p.branch() != branch, p.number));
    Ok(found.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const REV: &str = "1111111111111111111111111111111111111111";

    fn lock(original: Value) -> Value {
        json!({
            "nodes": {
                "common": {
                    "inputs": { "zwanenzang": "zw" },
                    "locked": { "type": "github", "owner": "binarin",
                                "repo": "swan-lake-common", "rev": REV },
                    "original": original,
                },
                "zw": {
                    "locked": { "type": "github", "owner": "binarin",
                                "repo": "zwanenzang", "rev": REV },
                    "original": { "type": "github", "owner": "binarin", "repo": "zwanenzang" },
                },
                "root": { "inputs": { "common": "common" } },
            },
            "root": "root",
            "version": 7,
        })
    }

    fn declared(more: Value) -> Value {
        let mut o = json!({ "type": "github", "owner": "binarin", "repo": "swan-lake-common" });
        for (k, v) in more.as_object().unwrap() {
            o[k] = v.clone();
        }
        o
    }

    #[test]
    fn a_consumer_is_switched_when_it_declares_master_or_no_ref() {
        let is = |more: Value| switched(&Config::default(), &lock(declared(more))).is_some();
        assert!(is(json!({})));
        assert!(is(json!({ "ref": "master" })));
        assert!(!is(json!({ "ref": "swan-lake-current" })));
        assert!(!is(json!({ "rev": REV })));
        assert!(!is(json!({ "type": "git" })));
        assert_eq!(
            common(
                &Config::default(),
                &lock(declared(json!({ "ref": "swan-lake-current" })))
            ),
            Some(Common {
                input: "common".into(),
                rev: REV.into(),
                at_master: false,
            })
        );
    }

    #[test]
    fn a_nested_zwanenzang_that_follows_another_input_has_no_rev_of_its_own() {
        let mut l = lock(declared(json!({})));
        assert_eq!(
            nested_zwanenzang(&Config::default(), &l, "common"),
            Some(("zwanenzang".into(), REV.into()))
        );
        l["nodes"]["common"]["inputs"]["zwanenzang"] = json!(["zwanenzang"]);
        assert_eq!(nested_zwanenzang(&Config::default(), &l, "common"), None);
    }
}
