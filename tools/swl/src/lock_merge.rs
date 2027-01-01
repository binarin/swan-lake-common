//! The merge of common's `master` into an experiment's `flake.lock`, root
//! input by root input.

use anyhow::Result;
use serde_json::Value;

use crate::lock_change::{root_changes, root_inputs, set_input};

/// Where `flake.nix` has the root input `name`, as `lock` records it: its
/// source, or the input it follows.
fn declared(lock: &Value, name: &str) -> Result<Option<Value>> {
    Ok(root_inputs(lock)?.remove(name).map(|edge| match &edge {
        Value::String(key) => lock["nodes"][key]["original"].clone(),
        _ => edge,
    }))
}

/// Merges `experiment` and `master`, which both come from `base`. An input
/// that one side changed is that side's. An input that both changed is the
/// experiment's if the experiment changed its declaration to one unlike
/// master's, else master's.
///
/// The result may have nodes that nothing leads to, and nested inputs that
/// do not fit a merged `flake.nix`: nix has to lock from it.
pub fn merge(base: &Value, experiment: &Value, master: &Value) -> Result<Value> {
    let by_master = root_changes(base, master)?.all();
    let mut out = master.clone();
    for name in root_changes(base, experiment)?.all() {
        if by_master.contains(&name) {
            let at = declared(experiment, &name)?;
            if at == declared(master, &name)? || at == declared(base, &name)? {
                continue;
            }
        }
        set_input(&mut out, experiment, &name)?;
    }
    Ok(out)
}

/// The root inputs that `lock` does not lock as `wanted` does, nested inputs
/// aside.
pub fn unlike(wanted: &Value, lock: &Value) -> Result<Vec<String>> {
    let (a, b) = (root_inputs(wanted)?, root_inputs(lock)?);
    let mut names: Vec<&String> = a.keys().chain(b.keys()).collect();
    names.sort();
    names.dedup();
    let source = |lock: &Value, edge: Option<&Value>| match edge {
        Some(Value::String(key)) => Some(lock["nodes"][key]["locked"].clone()),
        edge => edge.cloned(),
    };
    Ok(names
        .into_iter()
        .filter(|n| source(wanted, a.get(*n)) != source(lock, b.get(*n)))
        .cloned()
        .collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A lock of inputs `(name, declared ref, rev)`, each with a nested `dep`.
    fn lock(inputs: &[(&str, &str, &str)]) -> Value {
        let mut l = json!({ "version": 7, "root": "root", "nodes": { "root": { "inputs": {} } } });
        for (name, at, rev) in inputs {
            l["nodes"]["root"]["inputs"][name] = json!(name);
            let dep = format!("{name}-dep");
            l["nodes"][name] = json!({
                "original": { "ref": at }, "locked": { "rev": rev }, "inputs": { "dep": dep },
            });
            l["nodes"][dep] = json!({ "locked": { "rev": format!("{rev}-dep") } });
        }
        l
    }

    /// The merged inputs, in the form of [`lock`]'s.
    fn merged(base: &Value, experiment: &Value, master: &Value) -> Vec<(String, String, String)> {
        let l = merge(base, experiment, master).unwrap();
        let text = |v: &Value| v.as_str().unwrap().to_string();
        root_inputs(&l)
            .unwrap()
            .into_iter()
            .map(|(name, edge)| {
                let node = &l["nodes"][text(&edge)];
                let dep = &l["nodes"][text(&node["inputs"]["dep"])];
                let rev = text(&node["locked"]["rev"]);
                assert_eq!(dep["locked"]["rev"], json!(format!("{rev}-dep")));
                (name, text(&node["original"]["ref"]), rev)
            })
            .collect()
    }

    fn owned(inputs: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
        inputs
            .iter()
            .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
            .collect()
    }

    #[test]
    fn each_input_is_taken_from_the_side_that_decides_it() {
        let base = lock(&[("a", "cur", "a1")]);
        for (experiment, master, want) in [
            (("cur", "a1"), ("cur", "a2"), ("cur", "a2")),
            (("cur", "a2"), ("cur", "a1"), ("cur", "a2")),
            (("next", "a2"), ("cur", "a1"), ("next", "a2")),
            (("next", "a2"), ("cur", "a3"), ("next", "a2")),
            (("cur", "a2"), ("cur", "a3"), ("cur", "a3")),
            (("cur", "a2"), ("new", "a3"), ("new", "a3")),
        ] {
            let of = |(at, rev)| lock(&[("a", at, rev)]);
            assert_eq!(
                merged(&base, &of(experiment), &of(master)),
                owned(&[("a", want.0, want.1)]),
                "{experiment:?} {master:?}"
            );
        }
    }

    #[test]
    fn inputs_come_and_go_on_either_side() {
        let base = lock(&[("a", "cur", "a1"), ("b", "cur", "b1"), ("c", "cur", "c1")]);
        let experiment = lock(&[("b", "cur", "b1"), ("c", "cur", "c2"), ("x", "cur", "x1")]);
        let master = lock(&[("a", "cur", "a2"), ("b", "cur", "b2"), ("m", "cur", "m1")]);
        assert_eq!(
            merged(&base, &experiment, &master),
            owned(&[("b", "cur", "b2"), ("m", "cur", "m1"), ("x", "cur", "x1")])
        );
    }

    #[test]
    fn an_input_that_follows_another() {
        let base = lock(&[("a", "cur", "a1"), ("b", "cur", "b1")]);
        let mut experiment = base.clone();
        experiment["nodes"]["root"]["inputs"]["b"] = json!(["a"]);
        let master = lock(&[("a", "cur", "a2"), ("b", "cur", "b2")]);
        let l = merge(&base, &experiment, &master).unwrap();
        assert_eq!(l["nodes"]["root"]["inputs"]["b"], json!(["a"]));
        assert_eq!(unlike(&experiment, &l).unwrap(), ["a"]);
    }
}
