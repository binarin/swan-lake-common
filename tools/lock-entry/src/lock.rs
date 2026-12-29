//! A `flake.lock` as the graph it means.
//!
//! Node keys (`nixpkgs_2`) are arbitrary: Nix numbers them in the order it
//! writes them, so that an unrelated change renames them. Here a lock is a
//! tree of inputs without keys, which can be compared and merged input by
//! input, and is written with the keys Nix would choose.
//!
//! The text may come from anybody. Parsing it is bounded in size, depth and
//! number of nodes, and refuses unknown attributes and unused nodes.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Map, Value, json};

/// The largest `flake.lock` that is read, in bytes.
pub const MAX_BYTES: u64 = 4 << 20;
/// Limits the expanded tree: a small file whose nodes share inputs can stand
/// for exponentially many paths.
const MAX_NODES: usize = 4096;
const MAX_DEPTH: usize = 32;
/// Steps allowed to resolve one `follows`; a cycle uses them up.
const MAX_FOLLOWS_STEPS: usize = 1024;

const VERSION: u64 = 7;

pub type Inputs = BTreeMap<String, Edge>;
/// Input names from the root of the lock.
pub type InputPath = Vec<String>;

#[derive(Debug, Clone, PartialEq)]
pub enum Edge {
    /// The path of the input that is used instead.
    Follows(InputPath),
    Node(Node),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Node {
    /// The node as written, without its inputs: `locked`, `original` and,
    /// where present, `flake` and `parent`.
    pub attrs: Map<String, Value>,
    pub inputs: Inputs,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Lock {
    pub inputs: Inputs,
}

impl Node {
    /// A string of the node's `original` or `locked`.
    pub fn attr(&self, set: &str, name: &str) -> Option<&str> {
        self.attrs.get(set)?.get(name)?.as_str()
    }
}

impl Lock {
    pub fn parse(text: &[u8]) -> Result<Self> {
        ensure!(text.len() as u64 <= MAX_BYTES, "the lock is too large");
        let lock: Value = serde_json::from_slice(text).context("the lock is not valid JSON")?;
        let lock = object(&lock, "the lock")?;
        only_keys(lock, &["nodes", "root", "version"], "the lock")?;
        ensure!(
            lock.get("version").and_then(Value::as_u64) == Some(VERSION),
            "the lock's version is not {VERSION}"
        );
        let nodes = object(lock.get("nodes").unwrap_or(&Value::Null), "nodes")?;
        let root = lock.get("root").and_then(Value::as_str);
        let mut parser = Parser {
            nodes,
            seen: BTreeSet::new(),
            count: 0,
        };
        let root = parser.node(root.context("the lock names no root")?, 0)?;
        ensure!(root.attrs.is_empty(), "the root node is locked itself");
        if let Some(key) = nodes.keys().find(|k| !parser.seen.contains(k.as_str())) {
            bail!("node {key:?} is not used by any input");
        }
        Ok(Lock {
            inputs: root.inputs,
        })
    }

    /// The lock as Nix writes it, node keys included.
    pub fn to_text(&self) -> Result<String> {
        let mut nodes = Map::new();
        let root = Node {
            attrs: Map::new(),
            inputs: self.inputs.clone(),
        };
        write_node("root", &root, &mut nodes);
        let lock = json!({ "nodes": nodes, "root": "root", "version": VERSION });
        Ok(serde_json::to_string_pretty(&lock)? + "\n")
    }

    /// Checks that every `follows` leads to an input.
    pub fn check_follows(&self) -> Result<()> {
        let mut todo: Vec<&Inputs> = vec![&self.inputs];
        while let Some(inputs) = todo.pop() {
            for edge in inputs.values() {
                match edge {
                    Edge::Follows(path) => self.resolve(path)?,
                    Edge::Node(node) => todo.push(&node.inputs),
                }
            }
        }
        Ok(())
    }

    fn resolve(&self, path: &[String]) -> Result<()> {
        let mut at = &self.inputs;
        let mut rest: VecDeque<&String> = path.iter().collect();
        let mut steps = 0;
        while let Some(name) = rest.pop_front() {
            steps += 1;
            ensure!(
                steps + rest.len() <= MAX_FOLLOWS_STEPS,
                "follows {path:?} is cyclic or too long"
            );
            match at.get(name) {
                Some(Edge::Node(node)) => at = &node.inputs,
                Some(Edge::Follows(target)) => {
                    at = &self.inputs;
                    for name in target.iter().rev() {
                        rest.push_front(name);
                    }
                }
                None => bail!("follows {path:?} leads to no input"),
            }
        }
        Ok(())
    }
}

struct Parser<'a> {
    nodes: &'a Map<String, Value>,
    seen: BTreeSet<&'a str>,
    count: usize,
}

impl Parser<'_> {
    fn node(&mut self, key: &str, depth: usize) -> Result<Node> {
        // A cycle of nodes ends here too.
        ensure!(depth <= MAX_DEPTH, "the lock's inputs nest too deeply");
        self.count += 1;
        ensure!(self.count <= MAX_NODES, "the lock has too many inputs");
        let (key, value) = self
            .nodes
            .get_key_value(key)
            .ok_or_else(|| anyhow!("the lock has no node {key:?}"))?;
        self.seen.insert(key);
        let mut attrs = object(value, "a node")?.clone();
        only_keys(
            &attrs,
            &["flake", "inputs", "locked", "original", "parent"],
            "a node",
        )?;
        let mut inputs = Inputs::new();
        if let Some(edges) = attrs.remove("inputs") {
            for (name, edge) in object(&edges, "inputs")? {
                let edge = match edge {
                    Value::String(key) => Edge::Node(self.node(key, depth + 1)?),
                    path => Edge::Follows(input_path(path)?),
                };
                inputs.insert(name.clone(), edge);
            }
        }
        if depth > 0 {
            object(attrs.get("locked").unwrap_or(&Value::Null), "locked")?;
            object(attrs.get("original").unwrap_or(&Value::Null), "original")?;
        }
        Ok(Node { attrs, inputs })
    }
}

/// Adds `node` and what is below it to `nodes` and returns its key. Nix
/// numbers a taken key and visits the inputs in the order of their names,
/// a node before its inputs.
fn write_node(name: &str, node: &Node, nodes: &mut Map<String, Value>) -> String {
    let key = std::iter::once(name.to_string())
        .chain((2..).map(|n| format!("{name}_{n}")))
        .find(|key| !nodes.contains_key(key))
        .expect("there is always a next number");
    nodes.insert(key.clone(), Value::Null);
    let mut value = node.attrs.clone();
    if !node.inputs.is_empty() {
        let mut inputs = Map::new();
        for (name, edge) in &node.inputs {
            let edge = match edge {
                Edge::Follows(path) => json!(path),
                Edge::Node(node) => Value::String(write_node(name, node, nodes)),
            };
            inputs.insert(name.clone(), edge);
        }
        value.insert("inputs".into(), Value::Object(inputs));
    }
    nodes.insert(key.clone(), Value::Object(value));
    key
}

pub fn input_path(value: &Value) -> Result<InputPath> {
    value
        .as_array()
        .and_then(|names| names.iter().map(|n| n.as_str().map(String::from)).collect())
        .context("an input is neither a node nor a path")
}

fn object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>> {
    value
        .as_object()
        .with_context(|| format!("{what}: not an object"))
}

fn only_keys(map: &Map<String, Value>, known: &[&str], what: &str) -> Result<()> {
    match map.keys().find(|k| !known.contains(&k.as_str())) {
        Some(key) => bail!("{what} has the unknown attribute {key:?}"),
        None => Ok(()),
    }
}

/// Where two edges differ, as an input path and what differs there.
pub fn difference(name: &str, a: &Edge, b: &Edge) -> Option<String> {
    let (Edge::Node(x), Edge::Node(y)) = (a, b) else {
        return (a != b).then(|| format!("{name:?}: what it follows"));
    };
    let keys: BTreeSet<_> = x.attrs.keys().chain(y.attrs.keys()).collect();
    if let Some(key) = keys
        .into_iter()
        .find(|k| x.attrs.get(*k) != y.attrs.get(*k))
    {
        let value = |n: &Node| n.attrs.get(key).unwrap_or(&Value::Null).to_string();
        return Some(format!("{name:?}: {key} is {} and {}", value(x), value(y)));
    }
    let names: BTreeSet<_> = x.inputs.keys().chain(y.inputs.keys()).collect();
    names.into_iter().find_map(|input| {
        let path = format!("{name}/{input}");
        match (x.inputs.get(input), y.inputs.get(input)) {
            (Some(a), Some(b)) => difference(&path, a, b),
            _ => Some(format!("{path:?}: in one of them only")),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(rev: &str) -> Value {
        json!({ "locked": { "rev": rev }, "original": { "id": "x" } })
    }

    fn text(nodes: Value) -> Vec<u8> {
        json!({ "nodes": nodes, "root": "root", "version": 7 })
            .to_string()
            .into_bytes()
    }

    fn error(text: &[u8]) -> String {
        format!("{:#}", Lock::parse(text).unwrap_err())
    }

    #[test]
    fn node_keys_do_not_matter_and_are_written_as_nix_does() {
        let mut a = json!({
            "root": { "inputs": { "a": "zzz", "nixpkgs": "other" } },
            "zzz": node("1"), "nested": node("2"), "other": node("3"),
        });
        a["zzz"]["inputs"] = json!({ "nixpkgs": "nested", "self": ["a", "nixpkgs"] });
        let lock = Lock::parse(&text(a)).unwrap();
        let written: Value = serde_json::from_str(&lock.to_text().unwrap()).unwrap();
        assert_eq!(
            written["nodes"]["root"]["inputs"],
            json!({ "a": "a", "nixpkgs": "nixpkgs_2" })
        );
        assert_eq!(written["nodes"]["nixpkgs"]["locked"]["rev"], "2");
        assert_eq!(
            Lock::parse(lock.to_text().unwrap().as_bytes()).unwrap(),
            lock
        );
    }

    #[test]
    fn malformed_locks_are_refused() {
        let root = json!({ "inputs": { "a": "a" } });
        for (nodes, expected) in [
            (json!({}), "no node"),
            (json!({ "root": root }), "no node"),
            (json!({ "root": [] }), "not an object"),
            (json!({ "root": { "inputs": { "a": 1 } } }), "neither"),
            (json!({ "root": { "inputs": { "a": [1] } } }), "neither"),
            (json!({ "root": {}, "a": node("1") }), "not used"),
            (json!({ "root": root, "a": {} }), "locked"),
            (
                json!({ "root": root, "a": { "locked": {}, "original": {}, "x": 1 } }),
                "unknown attribute",
            ),
            (json!({ "root": { "locked": {} } }), "locked itself"),
        ] {
            let e = error(&text(nodes.clone()));
            assert!(e.contains(expected), "{nodes}: {e}");
        }
        assert!(error(b"").contains("JSON"));
        assert!(error(b"<<<<<<< ours\n").contains("JSON"));
        assert!(error(br#"{"nodes":{"root":{}},"root":"root","version":8}"#).contains("version"));
        assert!(error(&vec![b' '; MAX_BYTES as usize + 1]).contains("too large"));
        // Deeper than serde_json's own limit.
        assert!(error("[".repeat(100_000).as_bytes()).contains("JSON"));
    }

    #[test]
    fn cyclic_nodes_and_deep_nesting_are_refused() {
        let mut a = node("1");
        a["inputs"] = json!({ "a": "a" });
        let nodes = json!({ "root": { "inputs": { "a": "a" } }, "a": a });
        assert!(error(&text(nodes)).contains("too deeply"));
    }

    #[test]
    fn exponentially_shared_nodes_are_refused() {
        let mut nodes = json!({ "root": { "inputs": { "n": "0" } }, "25": node("x") });
        for i in 0..25 {
            let next = (i + 1).to_string();
            let mut n = node("x");
            n["inputs"] = json!({ "a": next, "b": next });
            nodes[i.to_string()] = n;
        }
        assert!(error(&text(nodes)).contains("too many"));
    }

    #[test]
    fn follows_must_lead_to_an_input() {
        let lock = |inputs: Value| {
            let mut a = node("1");
            a["inputs"] = json!({ "x": ["b"] });
            let nodes = json!({ "root": { "inputs": inputs }, "a": a, "b": node("2") });
            Lock::parse(&text(nodes)).unwrap().check_follows()
        };
        lock(json!({ "a": "a", "b": "b", "c": ["a", "x"], "d": ["c"], "e": [] })).unwrap();
        for bad in [
            json!({ "a": "a", "b": "b", "c": ["a", "nope"] }),
            json!({ "a": "a", "b": "b", "c": ["c"] }),
            json!({ "a": "a", "b": "b", "c": ["d"], "d": ["c"] }),
            // Grows with every step.
            json!({ "a": "a", "b": "b", "c": ["c", "x", "x"] }),
        ] {
            assert!(lock(bad.clone()).is_err(), "{bad}");
        }
    }
}
