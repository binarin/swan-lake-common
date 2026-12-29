//! The `flake.lock` entry of an input whose repository is at hand.
//!
//! Everything in such an entry follows from the locked commit, except for
//! two choices of the consumer's `flake.nix`: where the input comes from
//! (`original`), and which of the input's own inputs follow one of the
//! consumer's. Those two are taken from the entry, the rest is built from
//! the commit.

use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use crate::{
    lock::{Edge, InputPath, Inputs, Lock, Node, difference, input_path},
    source::{self, Source},
};

/// Inputs below the entry that the consumer makes follow an input outside
/// it: their path in the entry, and what they follow.
pub type Overrides = BTreeMap<InputPath, InputPath>;

/// The owner and repository that the entry is declared with.
pub fn declared(node: &Node) -> Result<(&str, &str)> {
    let original = node.attrs.get("original").and_then(Value::as_object);
    let original = original.context("the input has no declaration")?;
    if let Some(key) = original
        .keys()
        .find(|k| !matches!(k.as_str(), "type" | "owner" | "repo" | "ref"))
    {
        bail!("the input is declared with the unexpected attribute {key:?}");
    }
    ensure!(
        node.attr("original", "type") == Some("github"),
        "the input is not declared as a github: URL"
    );
    Ok((
        node.attr("original", "owner").context("no owner")?,
        node.attr("original", "repo").context("no repo")?,
    ))
}

/// The commit that the entry locks. The entry may come from anybody, so only
/// a full commit ID is accepted.
pub fn locked_rev(node: &Node) -> Result<&str> {
    let rev = node.attr("locked", "rev").context("the entry has no rev")?;
    ensure!(source::is_rev(rev), "the entry's rev is not a commit ID");
    Ok(rev)
}

/// Finds the overrides by where they lead: an input cannot refer to anything
/// outside itself, so such an edge is the consumer's. An override that leads
/// back into the entry, or that names another source, is not recognised; an
/// entry with one does not equal the one that is built here, and is refused.
pub fn overrides(name: &str, node: &Node) -> Overrides {
    fn collect(name: &str, inputs: &Inputs, at: &mut InputPath, out: &mut Overrides) {
        for (input, edge) in inputs {
            at.push(input.clone());
            match edge {
                Edge::Node(node) => collect(name, &node.inputs, at, out),
                Edge::Follows(path) if path.first().is_none_or(|first| first != name) => {
                    out.insert(at.clone(), path.clone());
                }
                Edge::Follows(_) => {}
            }
            at.pop();
        }
    }
    let mut out = Overrides::new();
    collect(name, &node.inputs, &mut Vec::new(), &mut out);
    out
}

/// The entry for `source` as the input `name`, declared as `original`.
pub fn build(name: &str, original: &Value, overrides: &Overrides, source: &Source) -> Result<Node> {
    let lock = source
        .tree
        .file("flake.lock")
        .context("the commit has no flake.lock")?;
    let lock = Lock::parse(lock).context("the commit's own flake.lock")?;
    let mut inputs = lock.inputs;
    nest(name, &mut inputs)?;
    for (path, target) in overrides {
        apply(&mut inputs, path, target);
    }
    let attrs = Map::from_iter([
        ("original".to_string(), original.clone()),
        (
            "locked".to_string(),
            json!({
                "lastModified": source.last_modified,
                "narHash": source.tree.nar_hash(),
                "owner": original["owner"],
                "repo": original["repo"],
                "rev": source.rev,
                "type": "github",
            }),
        ),
    ]);
    Ok(Node { attrs, inputs })
}

/// The entry that `node` should be, from the commit it locks.
pub fn rebuild(name: &str, node: &Node, repo: &Path) -> Result<Node> {
    declared(node)?;
    let source = source::read(repo, locked_rev(node)?)?;
    build(
        name,
        &node.attrs["original"],
        &overrides(name, node),
        &source,
    )
}

/// Checks that `node` is exactly what its commit gives.
pub fn check(name: &str, node: &Node, repo: &Path) -> Result<()> {
    let expected = rebuild(name, node, repo)?;
    match difference(name, &Edge::Node(node.clone()), &Edge::Node(expected)) {
        Some(d) => bail!("the entry and its commit differ: {d}"),
        None => Ok(()),
    }
}

/// Paths in a lock start at its root, which is `name` in the consumer's.
fn nest(name: &str, inputs: &mut Inputs) -> Result<()> {
    for edge in inputs.values_mut() {
        match edge {
            Edge::Follows(path) => path.insert(0, name.to_string()),
            Edge::Node(node) => {
                if let Some(parent) = node.attrs.get_mut("parent") {
                    let mut path = input_path(parent)?;
                    path.insert(0, name.to_string());
                    *parent = json!(path);
                }
                nest(name, &mut node.inputs)?;
            }
        }
    }
    Ok(())
}

/// An override for an input that is no longer there does nothing, as in Nix.
fn apply(inputs: &mut Inputs, path: &[String], target: &InputPath) {
    match path {
        [] => {}
        [last] => {
            if let Some(edge) = inputs.get_mut(last) {
                *edge = Edge::Follows(target.clone());
            }
        }
        [first, rest @ ..] => {
            if let Some(Edge::Node(node)) = inputs.get_mut(first) {
                apply(&mut node.inputs, rest, target);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(inputs: &[(&str, Edge)]) -> Node {
        Node {
            attrs: Map::new(),
            inputs: inputs
                .iter()
                .map(|(n, e)| (n.to_string(), e.clone()))
                .collect(),
        }
    }

    fn follows(path: &[&str]) -> Edge {
        Edge::Follows(path.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn nesting_moves_paths_below_the_input() {
        let mut child = node(&[("x", follows(&["y"])), ("z", follows(&[]))]);
        child.attrs.insert("parent".into(), json!([]));
        let mut inputs = node(&[("child", Edge::Node(child))]).inputs;
        nest("dep", &mut inputs).unwrap();
        let Edge::Node(child) = &inputs["child"] else {
            panic!()
        };
        assert_eq!(child.inputs["x"], follows(&["dep", "y"]));
        assert_eq!(child.inputs["z"], follows(&["dep"]));
        assert_eq!(child.attrs["parent"], json!(["dep"]));
    }

    #[test]
    fn overrides_are_the_edges_that_leave_the_entry() {
        let deep = node(&[
            ("pkgs", follows(&["pkgs"])),
            ("own", follows(&["dep", "a"])),
        ]);
        let entry = node(&[("deep", Edge::Node(deep)), ("gone", follows(&[]))]);
        let found = overrides("dep", &entry);
        let path = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<InputPath>();
        assert_eq!(
            found,
            Overrides::from([
                (path(&["deep", "pkgs"]), path(&["pkgs"])),
                (path(&["gone"]), path(&[])),
            ])
        );

        let fresh = node(&[("pkgs", Edge::Node(node(&[])))]);
        let mut inputs = node(&[("deep", Edge::Node(fresh))]).inputs;
        for (path, target) in &found {
            apply(&mut inputs, path, target);
        }
        let deep = node(&[("pkgs", follows(&["pkgs"]))]);
        assert_eq!(inputs, node(&[("deep", Edge::Node(deep))]).inputs);
    }

    #[test]
    fn unexpected_declarations_are_refused() {
        let declared_as = |original: Value| {
            let mut n = node(&[]);
            n.attrs.insert("original".into(), original);
            declared(&n).map(|_| ())
        };
        declared_as(json!({ "type": "github", "owner": "o", "repo": "r", "ref": "x" })).unwrap();
        for bad in [
            json!({ "type": "git", "url": "https://example.org/r" }),
            json!({ "type": "github", "owner": "o" }),
            json!({ "type": "github", "owner": "o", "repo": "r", "host": "example.org" }),
            json!({ "type": "github", "owner": "o", "repo": "r", "rev": "x" }),
        ] {
            assert!(declared_as(bad.clone()).is_err(), "{bad}");
        }
    }
}
