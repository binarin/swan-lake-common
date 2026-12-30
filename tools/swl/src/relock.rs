//! Relocking: the lock nix makes when some root inputs move and nothing
//! else does.

use std::{fs, path::Path};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::{git::short, lock_change, lock_rules, nix::Nix, pin_policy, tempdir::TempDir};

/// The locked rev at an input path of a lock.
pub(crate) fn locked_rev(lock: &Value, path: &str) -> Option<String> {
    let key = lock_change::resolve_path(lock, path).ok()?;
    lock.pointer(&format!("/nodes/{key}/locked/rev"))?
        .as_str()
        .map(str::to_string)
}

/// Whether the root input `name` of `lock` follows `common`, as an idle
/// experiment input does.
pub(crate) fn follows_common(lock: &Value, name: &str) -> bool {
    lock_change::root_inputs(lock).is_ok_and(|i| i.get(name).is_some_and(pin_policy::is_idle_edge))
}

/// A relock: the lock nix makes for the flake in `dir` from `old` with each
/// moved input `(name, its locked source, the new rev)` locked at that rev,
/// as `swl check` relocks to compare; the bytes nix wrote. Nothing else may
/// change, and each input must be at its new rev.
pub(crate) fn relock(
    nix: &Nix,
    dir: &Path,
    old: &Value,
    moves: &[(String, Value, String)],
) -> Result<Vec<u8>> {
    relock_with(nix, dir, old, moves, &[])
}

/// [`relock`], with the inputs `idle`, which the flake in `dir` has follow
/// `common`, following it in the new lock too.
pub(crate) fn relock_with(
    nix: &Nix,
    dir: &Path,
    old: &Value,
    moves: &[(String, Value, String)],
    idle: &[String],
) -> Result<Vec<u8>> {
    let mut reference = old.clone();
    let root = old["root"].as_str().unwrap_or("root").to_string();
    if let Some(inputs) = reference["nodes"][&root]["inputs"].as_object_mut() {
        for name in moves.iter().map(|(n, _, _)| n).chain(idle) {
            inputs.remove(name);
        }
    }
    let mut overrides = Vec::new();
    for (name, locked, rev) in moves {
        let mut at = locked.clone();
        at["rev"] = rev.as_str().into();
        let flake_ref = lock_rules::locked_ref(&at).map_err(|e| anyhow!("{name}: {e}"))?;
        overrides.push((name.clone(), flake_ref));
    }
    let tmp = TempDir::new("swl-relock")?;
    let (reference_path, output) = (
        tmp.path().join("reference.lock"),
        tmp.path().join("flake.lock"),
    );
    fs::write(&reference_path, serde_json::to_vec_pretty(&reference)?)?;
    nix.lock_from(dir, &reference_path, &overrides, &output)?;
    let bytes = fs::read(&output).context("nix wrote no lock")?;
    let new: Value = serde_json::from_slice(&bytes).context("parsing the lock nix wrote")?;
    for (name, _, rev) in moves {
        let got = locked_rev(&new, name);
        if got.as_deref() != Some(rev.as_str()) {
            bail!(
                "{name} was locked at {}, not at {}",
                got.as_deref().map_or("(nothing)", short),
                short(rev)
            );
        }
    }
    if let Some(name) = idle.iter().find(|n| !follows_common(&new, n)) {
        bail!("{name} does not follow common in the new lock");
    }
    let names: Vec<String> = moves
        .iter()
        .map(|(n, _, _)| n)
        .chain(idle)
        .cloned()
        .collect();
    lock_change::verify(old, &new, &names)
        .context("the relock changed more than the moved inputs")?;
    Ok(bytes)
}
