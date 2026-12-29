//! The merge of two versions of a `flake.lock`, input by input.
//!
//! "Our" inputs are the configured ones, whose repositories are at hand.
//! When both sides moved one of them, neither commit need contain the other,
//! so the result locks the current tip of the branch it is declared with.
//! Different changes to any other input are a conflict.
//!
//! The versions may come from anybody who can open a merge request, so a
//! changed entry of our inputs has to equal the one built from the
//! repository.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    entry,
    lock::{Edge, Lock, Node},
    source,
};

/// Our inputs and where their repositories are.
#[derive(Debug, Default)]
pub struct Ours {
    /// `<owner>/<repo>.git` below it, in lower case, as Forgejo stores them.
    pub repositories: PathBuf,
    /// Input name to owner and repository.
    pub inputs: BTreeMap<String, (String, String)>,
}

impl Ours {
    /// Whether an input is ours: by its name, or by its source under any
    /// other name.
    fn has(&self, name: &str, edge: &Edge) -> bool {
        self.inputs.contains_key(name)
            || matches!(edge, Edge::Node(node) if ["original", "locked"].iter().any(|set| {
                self.inputs.values().any(|(owner, repo)| {
                    let same = |attr, value: &str| {
                        node.attr(set, attr).is_some_and(|v| v.eq_ignore_ascii_case(value))
                    };
                    same("owner", owner) && same("repo", repo)
                })
            }))
    }

    pub fn any_in(&self, lock: &Lock) -> bool {
        lock.inputs.iter().any(|(name, edge)| self.has(name, edge))
    }

    /// The repository of an input, found by the configuration alone: the
    /// lock only selects one of the configured ones.
    fn repository(&self, name: &str, node: &Node) -> Result<PathBuf> {
        let (owner, repo) = entry::declared(node)?;
        let (owner, repo) = self
            .inputs
            .iter()
            .filter(|(known, _)| *known == name || !self.inputs.contains_key(name))
            .map(|(_, source)| source)
            .find(|(o, r)| o == owner && r == repo)
            .context("the input is declared with another repository than expected")?;
        Ok(self
            .repositories
            .join(owner.to_lowercase())
            .join(repo.to_lowercase() + ".git"))
    }
}

/// Merges `a` and `b`, which both come from `base`.
pub fn merge(base: &Lock, a: &Lock, b: &Lock, ours: &Ours) -> Result<Lock> {
    let names: BTreeSet<&String> = [base, a, b].iter().flat_map(|l| l.inputs.keys()).collect();
    let mut merged = Lock::default();
    for name in names {
        let [o, a, b] = [base, a, b].map(|lock| lock.inputs.get(name));
        let is_ours = [o, a, b].iter().flatten().any(|e| ours.has(name, e));
        let edge = if is_ours {
            merge_ours(name, o, a, b, ours)
        } else {
            three_way(&o, &a, &b).map(|edge| edge.cloned())
        }
        .with_context(|| format!("input {name:?}"))?;
        if let Some(edge) = edge {
            merged.inputs.insert(name.clone(), edge);
        }
    }
    // One side may have dropped what the other follows, or the newer commit
    // may no longer have it.
    merged.check_follows()?;
    Ok(merged)
}

fn three_way<T: PartialEq + Clone>(base: &T, a: &T, b: &T) -> Result<T> {
    if a == b || b == base {
        Ok(a.clone())
    } else if a == base {
        Ok(b.clone())
    } else {
        bail!("both sides changed it differently")
    }
}

fn merge_ours(
    name: &str,
    base: Option<&Edge>,
    a: Option<&Edge>,
    b: Option<&Edge>,
    ours: &Ours,
) -> Result<Option<Edge>> {
    let (a, b) = match (a, b) {
        (None, None) => return Ok(None),
        (Some(a), Some(b)) => (a, b),
        _ => bail!("only one side has it"),
    };
    let changed: Vec<&Edge> = [a, b].into_iter().filter(|e| Some(*e) != base).collect();
    for edge in &changed {
        if let Edge::Node(node) = edge {
            entry::check(name, node, &ours.repository(name, node)?)?;
        }
    }
    match (changed[..].len(), a, b) {
        (2, Edge::Node(a), Edge::Node(b)) => {
            let base = match base {
                Some(Edge::Node(node)) => Some(node),
                _ => None,
            };
            both_changed(name, base, a, b, ours).map(|node| Some(Edge::Node(node)))
        }
        // An input that follows another has no commit of its own.
        _ => three_way(&base, &Some(a), &Some(b)).map(|edge| edge.cloned()),
    }
}

fn both_changed(name: &str, base: Option<&Node>, a: &Node, b: &Node, ours: &Ours) -> Result<Node> {
    let original = |n: &Node| n.attrs["original"].clone();
    let original = three_way(&base.map(original), &Some(original(a)), &Some(original(b)))
        .context("its declaration")?
        .context("no declaration")?;
    let overrides = |n: &Node| entry::overrides(name, n);
    let overrides = three_way(
        &base.map(overrides),
        &Some(overrides(a)),
        &Some(overrides(b)),
    )
    .context("which of its inputs follow others")?
    .unwrap_or_default();

    let declared = Node {
        attrs: [("original".to_string(), original.clone())]
            .into_iter()
            .collect(),
        ..Node::default()
    };
    let repo = ours.repository(name, &declared)?;
    let tip = tip(&repo, declared.attr("original", "ref"))?;
    entry::build(name, &original, &overrides, &source::read(&repo, &tip)?)
}

/// The tip of the branch that an input is declared with. A merge request can
/// change the declaration, so only the branches meant for it count.
fn tip(repo: &Path, declared: Option<&str>) -> Result<String> {
    let branch = declared.unwrap_or("master");
    ensure!(
        branch == "master"
            || branch
                .strip_prefix("experiment/")
                .is_some_and(|name| !name.is_empty()),
        "both sides moved it, and it is declared at {branch:?}, \
         neither master nor an experiment"
    );
    source::branch_tip(repo, branch)
}
