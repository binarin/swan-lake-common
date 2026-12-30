//! The `flake.lock` changes `swl check` accepts on an MR, against the merge
//! base. Per root input whose locked graph changed, one of:
//!
//! - (i) a forward move: the input's source is unchanged (its `original`,
//!   and its `locked` but for the rev and its metadata), and the new rev
//!   descends from the old one and is in the branch `flake.nix` declares
//!   (the default branch without a ref).
//! - (ii) a retarget of an experiment input (`common-next`,
//!   `common-next-<label>`) whose `flake.nix` declaration changed, or that is
//!   new: the declaration is exactly a URL of swan-lake-common at any branch
//!   or rev, and the lock node matches it (`pin_policy::check_next_node`), at
//!   a rev in the declared branch (the default branch without one; not asked
//!   for a declared rev). An experiment input with a label may also be
//!   removed, with its declaration; `common-next` stays, as the idle slot. An
//!   idle one may follow `common` (`follows = "common"`): a move to that form,
//!   or from it to a URL, is a retarget too.
//! - (iii) a fork input onto an experiment's fork branch: the input's
//!   `original` changed only in its ref, from `swan-lake-current` to
//!   `swan-lake-next` or from `swan-lake-current/<X>` to `swan-lake-next/<X>`
//!   (so the same type, owner and repo, and the same `<X>`); its `locked`
//!   source changed only in that ref, the rev and its metadata; its
//!   `flake.nix` declaration changed to that `original`; and the new rev is in
//!   the newly declared branch. It holds on any MR: CI cannot tell an
//!   experiment's branch from another. `swl check` on master fails on a
//!   `swan-lake-next…` branch, so an experiment declares them at
//!   `swan-lake-current…` again (`swl fork promote`) before it merges.
//!
//! Besides: no other root input was removed, only a retarget adds
//! one, nothing else in the lock changed (`lock_change::verify`), and
//! the lock below the moved inputs is exactly what nix locks for them at
//! their new revisions (the caller's `relock`). The pin policy of HEAD's
//! lock is checked by the caller.

use anyhow::Result;
use serde_json::Value;

use crate::{
    ancestry::{History, Source, valid_github_name},
    fork,
    git::{is_rev, short},
    lock_change, pin_policy,
    relock::follows_common,
};

/// What a retarget whose lock node breaks the experiment pin policy fails
/// with, before the policy's reason.
pub const NOT_A_RETARGET: &str = "not a retarget of the experiment input";

/// The lock changes an MR may make, for messages.
const ACCEPTED: &str = "forward moves or experiment retargets";
const ACCEPTED_ONE: &str = "a forward move or an experiment retarget";

/// What the rules found: failures and informational lines.
#[derive(Debug, Default)]
pub struct Judgement {
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

/// What `flake.nix` declares for a root input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    /// The ref; `None` for the default branch.
    pub branch: Option<String>,
    /// HEAD's declaration differs from the merge base's: also absent there,
    /// but for a new input.
    pub changed: bool,
    /// An experiment input declared idle, as `follows = "common"`.
    pub idle: bool,
    /// The attribute form of its URL when the declaration is exactly a URL
    /// (no `flake` attribute, nested overrides or follows): what an
    /// experiment input may be retargeted to.
    ///
    /// `check` computes it with the real nix (`builtins.parseFlakeRef`).
    /// No offline test covers that end to end: a retarget must name
    /// swan-lake-common on GitHub or Forgejo (`check_next_original` refuses
    /// the `git+file` repos the integration tests use), and locking those
    /// needs the network.
    pub plain_original: Option<Value>,
    /// The attribute form of its URL, when it has one, whatever else it
    /// declares: what nix writes as the lock node's `original`.
    pub url_attrs: Option<Value>,
}

/// The declaration of a root input in HEAD's `flake.nix`, for an input new
/// in the lock or not (`None`: not declared), or why it cannot be read.
pub type Declared<'a> = &'a dyn Fn(&str, bool) -> Result<Option<Declaration>, String>;

/// The lock nix makes from a reference lock with `(input, flake ref)`
/// overrides, or why it cannot.
pub type Relock<'a> = &'a dyn Fn(&Value, &[(String, String)]) -> Result<Value, String>;

pub struct Rules<'a> {
    pub old: &'a Value,
    pub new: &'a Value,
    pub declared: Declared<'a>,
    pub history: &'a dyn History,
    pub relock: Relock<'a>,
}

/// The locked source and rev of the node at an input path.
fn locked_at(lock: &Value, path: &str) -> Result<(Source, String), String> {
    let key = lock_change::resolve_path(lock, path).map_err(|e| format!("{e:#}"))?;
    let locked = lock
        .pointer(&format!("/nodes/{key}/locked"))
        .ok_or_else(|| format!("{path} has no locked source"))?;
    let source = Source::of(locked).map_err(|e| format!("{path}: {e}"))?;
    let rev = locked
        .get("rev")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{path} has no locked rev"))?;
    if !is_rev(rev) {
        return Err(format!(
            "{path}: its locked rev {rev:?} is not a full revision"
        ));
    }
    Ok((source, rev.to_string()))
}

/// The lock node of a root input.
fn root_node<'v>(lock: &'v Value, name: &str) -> Option<&'v Value> {
    let key = lock_change::resolve_path(lock, name).ok()?;
    lock.pointer(&format!("/nodes/{key}"))
}

/// The `locked` attributes that may change when an input moves: the rev and
/// what nix derives from it.
const MOVING: [&str; 4] = ["rev", "narHash", "lastModified", "revCount"];

/// Whether the root input `name` is a direct node in `lock`, or not in it.
fn is_direct(lock: &Value, name: &str) -> bool {
    lock_change::root_inputs(lock).is_ok_and(|i| i.get(name).is_none_or(Value::is_string))
}

fn without_moving(locked: Option<&Value>) -> Value {
    let mut v = locked.cloned().unwrap_or(Value::Null);
    if let Some(m) = v.as_object_mut() {
        for k in MOVING {
            m.remove(k);
        }
    }
    v
}

/// A flake reference to the source `locked` names, at its rev: what nix
/// fetches to lock the input as HEAD's lock has it.
pub fn locked_ref(locked: &Value) -> Result<String, String> {
    let obj = locked.as_object().ok_or("no locked attributes")?;
    let s = |k: &str| obj.get(k).and_then(Value::as_str);
    let rev = s("rev").filter(|r| is_rev(r)).ok_or("no full locked rev")?;
    let encode = |v: &str| {
        v.bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"._/-".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect::<String>()
    };
    let (base, params): (String, &[&str]) = match s("type") {
        Some("github") => {
            let (Some(owner), Some(repo)) = (s("owner"), s("repo")) else {
                return Err("a GitHub source without owner or repo".into());
            };
            if !valid_github_name(owner) || !valid_github_name(repo) {
                return Err(format!(
                    "{owner:?}/{repo:?} is not a GitHub repository name"
                ));
            }
            (format!("github:{owner}/{repo}/{rev}"), &["host", "dir"])
        }
        Some("git") => {
            let url = s("url").ok_or("a git source without a url")?;
            if url.contains(['?', '#']) {
                return Err(format!("{url:?} has a query"));
            }
            (
                format!("git+{url}?rev={rev}"),
                &["ref", "dir", "submodules", "shallow"],
            )
        }
        _ => return Err("not a github or git source".into()),
    };
    let mut query = Vec::new();
    for (k, v) in obj {
        if k == "type"
            || MOVING.contains(&k.as_str())
            || ["owner", "repo", "url"].contains(&k.as_str())
        {
            continue;
        }
        if !params.contains(&k.as_str()) {
            return Err(format!("the locked attribute {k:?} cannot be reproduced"));
        }
        let v = match v {
            Value::String(v) => encode(v),
            Value::Bool(b) => (if *b { "1" } else { "0" }).to_string(),
            _ => {
                return Err(format!(
                    "the locked attribute {k:?} is not a string or a boolean"
                ));
            }
        };
        query.push(format!("{k}={v}"));
    }
    if query.is_empty() {
        return Ok(base);
    }
    let sep = if base.contains('?') { '&' } else { '?' };
    Ok(format!("{base}{sep}{}", query.join("&")))
}

impl Rules<'_> {
    pub fn judge(&self) -> Result<Judgement> {
        let mut out = Judgement::default();
        if self.old == self.new {
            out.errors.push(format!(
                "flake.lock differs from the merge base only in its formatting: an MR must not \
                 change flake.lock except by {ACCEPTED}"
            ));
            return Ok(out);
        }
        let changes = lock_change::root_changes(self.old, self.new)?;
        let moved: Vec<String> = changes
            .changed
            .iter()
            .chain(&changes.added)
            .cloned()
            .collect();
        if changes.all().is_empty() {
            out.errors.push(format!(
                "flake.lock changes without moving a root input: an MR must not change \
                 flake.lock except by {ACCEPTED}"
            ));
            return Ok(out);
        }
        for name in &changes.removed {
            self.removed_input(name, &mut out);
        }
        for name in &changes.added {
            if pin_policy::is_next_name(name) {
                match (self.declared)(name, true) {
                    Ok(Some(d)) if d.idle => self.idle(name, &mut out),
                    decl => self.retarget(name, decl, &mut out),
                }
            } else {
                out.errors.push(format!(
                    "{name}: the root input was added to flake.lock; an MR may only move inputs or \
                     add an experiment input common-next-<label>"
                ));
            }
        }
        for name in &changes.changed {
            let next_decl = pin_policy::is_next_name(name).then(|| (self.declared)(name, false));
            if matches!(&next_decl, Some(Ok(Some(d))) if d.idle) {
                self.idle(name, &mut out);
                continue;
            }
            // A retarget may start from a follows, so only its new lock must
            // be a direct node.
            let retargeted = matches!(&next_decl, Some(Ok(Some(d))) if d.changed);
            if !is_direct(self.new, name) || !retargeted && !is_direct(self.old, name) {
                out.errors.push(format!(
                    "{name}: its follows changed in flake.lock; not {ACCEPTED_ONE}"
                ));
                continue;
            }
            // An experiment input whose declaration changed, or cannot be
            // read (which retarget reports), is a retarget.
            if let Some(decl) = next_decl
                .as_ref()
                .filter(|d| !matches!(d, Ok(Some(d)) if !d.changed))
            {
                self.retarget(name, decl.clone(), &mut out);
            } else if let Some((from, to)) = self.fork_swap_of(name) {
                self.fork_swap(name, &from, &to, &mut out);
            } else if self.same_source(name, &mut out) {
                self.forward(name, next_decl, &mut out);
            }
        }
        if !out.errors.is_empty() {
            return Ok(out);
        }
        // A removed input is gone from both locks for the comparisons: what
        // it alone reached may go, nothing else may change.
        let mut old = self.old.clone();
        if let Some(inputs) = old
            .get("root")
            .and_then(Value::as_str)
            .map(str::to_string)
            .and_then(|root| old["nodes"][&root]["inputs"].as_object_mut())
        {
            for name in &changes.removed {
                inputs.remove(name);
            }
        }
        if let Err(e) = lock_change::verify(&old, self.new, &moved) {
            let what = if moved.is_empty() {
                format!("the removed inputs {}", changes.removed.join(", "))
            } else {
                format!("the moved inputs {}", moved.join(", "))
            };
            out.errors
                .push(format!("flake.lock changes more than {what}: {e:#}"));
            return Ok(out);
        }
        if !moved.is_empty() {
            self.compare_relock(&old, &moved, &mut out);
        }
        Ok(out)
    }

    /// A root input gone from the lock: only an experiment input with a
    /// label (rule (ii)), whose `flake.nix` declaration went with it.
    fn removed_input(&self, name: &str, out: &mut Judgement) {
        if name == "common-next" {
            out.errors.push(
                "common-next: the root input was removed from flake.lock; it stays as the idle \
                 slot: declare it as common is, or as follows = \"common\""
                    .into(),
            );
            return;
        }
        if !pin_policy::is_next_name(name) {
            out.errors.push(format!(
                "{name}: the root input was removed from flake.lock; an MR may only move inputs \
                 or remove an experiment input common-next-<label>"
            ));
            return;
        }
        match (self.declared)(name, false) {
            Ok(None) => out.notes.push(format!(
                "{name}: the experiment input was removed with its flake.nix declaration"
            )),
            Ok(Some(_)) => out.errors.push(format!(
                "{name}: the root input was removed from flake.lock, but flake.nix still declares \
                 it; remove both, or run nix flake lock"
            )),
            Err(e) => out.errors.push(format!(
                "{name}: cannot read its flake.nix declaration: {e}"
            )),
        }
    }

    /// A moved input keeps its source: the same `original` and `flake`, and
    /// the same `locked` but for the rev and its metadata.
    fn same_source(&self, name: &str, out: &mut Judgement) -> bool {
        let (Some(old), Some(new)) = (root_node(self.old, name), root_node(self.new, name)) else {
            out.errors.push(format!("{name}: not a node in both locks"));
            return false;
        };
        let what = if old.get("original") != new.get("original") {
            "original"
        } else if old.get("flake") != new.get("flake") {
            "flake attribute"
        } else if without_moving(old.get("locked")) != without_moving(new.get("locked")) {
            "locked source (beyond its rev, narHash, lastModified and revCount)"
        } else {
            return true;
        };
        out.errors.push(format!(
            "{name}: its {what} changed in flake.lock; an MR may only move an input along its \
             source"
        ));
        false
    }

    /// The refs of rule (iii) when the input `name` moved so in `original`:
    /// from a `swan-lake-current…` ref to the `swan-lake-next…` one with the
    /// same suffix, nothing else changed.
    fn fork_swap_of(&self, name: &str) -> Option<(String, String)> {
        let original = |lock| root_node(lock, name)?.get("original");
        let (old, new) = (original(self.old)?, original(self.new)?);
        let from = old.get("ref")?.as_str()?;
        let to = new.get("ref")?.as_str()?;
        if fork::next_of_current(from).as_deref() != Some(to) {
            return None;
        }
        let mut want = old.clone();
        want["ref"] = to.into();
        (want == *new).then(|| (from.to_string(), to.to_string()))
    }

    /// Rule (iii) for the input `name`, whose `original` moved from the fork
    /// branch `from` to `to` ([`Rules::fork_swap_of`]).
    fn fork_swap(&self, name: &str, from: &str, to: &str, out: &mut Judgement) {
        let (Some(old), Some(new)) = (root_node(self.old, name), root_node(self.new, name)) else {
            out.errors.push(format!("{name}: not a node in both locks"));
            return;
        };
        let source_of = |node: &Value| {
            let mut v = without_moving(node.get("locked"));
            let r = v.as_object_mut().and_then(|m| m.remove("ref"));
            (v, r)
        };
        let ((old_locked, _), (new_locked, new_ref)) = (source_of(old), source_of(new));
        let what = if old.get("flake") != new.get("flake") {
            Some("flake attribute")
        } else if old_locked != new_locked || new_ref.is_some_and(|r| r != to) {
            Some("locked source (beyond its ref, rev, narHash, lastModified and revCount)")
        } else {
            None
        };
        if let Some(what) = what {
            out.errors.push(format!(
                "{name}: its {what} changed in flake.lock; moving it from {from} to {to} changes \
                 only the ref"
            ));
            return;
        }
        match (self.declared)(name, false) {
            Ok(Some(d)) if d.changed && d.url_attrs.as_ref() == new.get("original") => {}
            Ok(Some(_)) => {
                out.errors.push(format!(
                    "{name}: flake.lock moves it from {from} to {to}, but flake.nix does not \
                     declare it so; change both"
                ));
                return;
            }
            Ok(None) => {
                out.errors
                    .push(format!("{name}: flake.nix does not declare {name}"));
                return;
            }
            Err(e) => {
                out.errors.push(format!(
                    "{name}: cannot read its flake.nix declaration: {e}"
                ));
                return;
            }
        }
        let (source, rev) = match locked_at(self.new, name) {
            Ok(x) => x,
            Err(e) => {
                out.errors.push(format!("{name}: {e}"));
                return;
            }
        };
        out.notes.push(format!(
            "{name}: moved from {from} to {to} of {source} at {}",
            short(&rev)
        ));
        let hint = "relock it with nix flake lock, or push the branch";
        self.in_branch(name, Some(to), &rev, &source, hint, out);
    }

    /// The new rev of `root` is in the branch its `flake.nix` declaration
    /// `decl` names.
    fn declared_branch(
        &self,
        root: &str,
        decl: Result<Option<Declaration>, String>,
        rev: &str,
        source: &Source,
        out: &mut Judgement,
    ) {
        let decl = match decl
            .and_then(|d| d.ok_or_else(|| format!("flake.nix does not declare {root}")))
        {
            Ok(d) => d,
            Err(e) => {
                out.errors.push(format!(
                    "{root}: cannot read its flake.nix declaration: {e}"
                ));
                return;
            }
        };
        if decl.changed {
            out.errors.push(format!(
                "flake.nix changes the declaration of {root}; change the declaration and the lock \
                 in separate MRs"
            ));
            return;
        }
        let hint = "lock a commit of that branch";
        self.in_branch(root, decl.branch.as_deref(), rev, source, hint, out);
    }

    /// The rev locked for `root` is in `branch` (the default branch for
    /// `None`) of its source; `hint` says what to do when it is not.
    fn in_branch(
        &self,
        root: &str,
        branch: Option<&str>,
        rev: &str,
        source: &Source,
        hint: &str,
        out: &mut Judgement,
    ) {
        let which = branch.map_or_else(|| "the default branch".to_string(), str::to_string);
        match self.history.in_branch(source, rev, branch) {
            Ok(true) => out
                .notes
                .push(format!("{root}: {} is in {which} of {source}", short(rev))),
            Ok(false) => out.errors.push(format!(
                "{root}: {} is not in {which} of {source}, which flake.nix declares; {hint}",
                short(rev)
            )),
            Err(e) => out.errors.push(format!(
                "{root}: cannot determine whether {} is in {which} of {source}: {e}",
                short(rev)
            )),
        }
    }

    /// Rule (ii) for the experiment input `name`, declared idle: the lock
    /// has it follow `common`.
    fn idle(&self, name: &str, out: &mut Judgement) {
        if follows_common(self.new, name) {
            out.notes.push(format!("{name}: idle, it follows common"));
        } else {
            out.errors.push(format!(
                "{name}: flake.nix has it follow common, but flake.lock does not; run nix flake \
                 lock"
            ));
        }
    }

    /// Rule (ii): the experiment input `name`, whose HEAD declaration is
    /// `decl`, is declared exactly as a URL of swan-lake-common, its lock
    /// node is that source, and the locked rev is in the declared branch.
    fn retarget(&self, name: &str, decl: Result<Option<Declaration>, String>, out: &mut Judgement) {
        let decl = match decl
            .and_then(|d| d.ok_or_else(|| format!("flake.nix does not declare {name}")))
        {
            Ok(d) => d,
            Err(e) => {
                out.errors.push(format!(
                    "{name}: cannot read its flake.nix declaration: {e}"
                ));
                return;
            }
        };
        let Some(original) = decl.plain_original else {
            out.errors.push(format!(
                "{name}: a retargeted experiment input must be declared exactly as a url (no \
                 follows or options)"
            ));
            return;
        };
        if !is_direct(self.new, name) {
            out.errors.push(format!(
                "{name}: a retargeted experiment input must be direct, not follows"
            ));
            return;
        }
        let Some(node) = root_node(self.new, name) else {
            out.errors.push(format!("{name}: not a node in flake.lock"));
            return;
        };
        let policy = pin_policy::check_next_original(name, &original)
            .and_then(|()| pin_policy::check_next_node(name, &original, node));
        if let Err(e) = policy {
            out.errors.push(format!("{name}: {NOT_A_RETARGET}: {e:#}"));
            return;
        }
        let (source, rev) = match locked_at(self.new, name) {
            Ok(x) => x,
            Err(e) => {
                out.errors.push(format!("{name}: {e}"));
                return;
            }
        };
        let target = match (decl.branch.as_deref(), original.get("rev")) {
            (_, Some(_)) => "its declared rev".to_string(),
            (Some(branch), None) => branch.to_string(),
            (None, None) => "the default branch".to_string(),
        };
        out.notes.push(format!(
            "{name}: retargeted to {target} of {source} at {}",
            short(&rev)
        ));
        if original.get("rev").is_none() {
            let hint = "relock it with nix flake lock, or push the branch";
            self.in_branch(name, decl.branch.as_deref(), &rev, &source, hint, out);
        }
    }

    /// Rule (i) for the root input `root`; `decl` is its declaration when
    /// already read.
    fn forward(
        &self,
        root: &str,
        decl: Option<Result<Option<Declaration>, String>>,
        out: &mut Judgement,
    ) {
        let (source, new_rev) = match locked_at(self.new, root) {
            Ok(x) => x,
            Err(e) => {
                out.errors.push(format!("{root}: {e}"));
                return;
            }
        };
        let old_rev = match locked_at(self.old, root) {
            Ok((_, r)) => r,
            Err(e) => {
                out.errors
                    .push(format!("{root}: in the merge base's lock, {e}"));
                return;
            }
        };
        let moved = format!("{} -> {}", short(&old_rev), short(&new_rev));
        if old_rev != new_rev {
            match self.history.contains(&source, &old_rev, &new_rev) {
                Ok(true) => out.notes.push(format!("{root}: forward move {moved}")),
                Ok(false) => {
                    out.errors.push(format!(
                        "{root}: {moved} is not a forward move: the new rev does not descend \
                         from the old one"
                    ));
                    return;
                }
                Err(e) => {
                    out.errors.push(format!(
                        "{root}: cannot determine whether {moved} is a forward move: {e}"
                    ));
                    return;
                }
            }
        }
        let decl = decl.unwrap_or_else(|| (self.declared)(root, false));
        self.declared_branch(root, decl, &new_rev, &source, out);
    }

    /// The lock below the moved inputs is what nix locks for them at their
    /// new revisions: the merge base's lock `old` (without removed inputs)
    /// without them, relocked with each overridden to its new locked source
    /// (but for one that follows `common`, which has none), equals HEAD's.
    fn compare_relock(&self, old: &Value, moved: &[String], out: &mut Judgement) {
        let mut reference = old.clone();
        let root = old["root"].as_str().unwrap_or("root").to_string();
        if let Some(inputs) = reference["nodes"][&root]["inputs"].as_object_mut() {
            for name in moved {
                inputs.remove(name);
            }
        }
        let mut overrides = Vec::new();
        for name in moved.iter().filter(|n| !follows_common(self.new, n)) {
            let locked = root_node(self.new, name).and_then(|n| n.get("locked"));
            match locked.map(locked_ref) {
                Some(Ok(r)) => overrides.push((name.clone(), r)),
                Some(Err(e)) => {
                    out.errors.push(format!("{name}: cannot relock it: {e}"));
                    return;
                }
                None => {
                    out.errors.push(format!("{name}: no locked source"));
                    return;
                }
            }
        }
        let names = moved.join(", ");
        match (self.relock)(&reference, &overrides) {
            Err(e) => out.errors.push(format!(
                "cannot relock {names} to compare with flake.lock: {e}"
            )),
            Ok(relocked) => match lock_change::first_difference(&relocked, self.new) {
                Err(e) => out.errors.push(format!("{e:#}")),
                Ok(Some(at)) => out.errors.push(format!(
                    "flake.lock is not what nix locks for {names} at the new revisions: it \
                     differs at {at}"
                )),
                Ok(None) => out.notes.push(format!(
                    "below {names}, flake.lock is what nix locks at the new revisions"
                )),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        collections::{BTreeMap, BTreeSet},
    };

    use serde_json::json;

    use super::*;

    const HASH: &str = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    fn rev(c: char) -> String {
        c.to_string().repeat(40)
    }

    /// common (github, with a nested zwanenzang on git) and nixpkgs.
    fn lock() -> Value {
        json!({"version": 7, "root": "root", "nodes": {
            "root": {"inputs": {"common": "common", "nixpkgs": "nixpkgs", "zw": ["common", "zwanenzang"]}},
            "common": {"locked": {"type": "github", "owner": "binarin", "repo": "swan-lake-common",
                                  "rev": rev('a'), "narHash": HASH},
                       "original": {"type": "github", "owner": "binarin", "repo": "swan-lake-common", "ref": "master"},
                       "inputs": {"zwanenzang": "zwanenzang"}},
            "zwanenzang": {"locked": {"type": "git", "url": "https://forgejo.example/binarin/zwanenzang",
                                      "rev": rev('d'), "narHash": HASH},
                           "original": {"type": "git", "url": "https://forgejo.example/binarin/zwanenzang"}},
            "nixpkgs": {"locked": {"type": "github", "owner": "NixOS", "repo": "nixpkgs",
                                   "rev": rev('1'), "narHash": HASH},
                        "original": {"type": "github", "owner": "NixOS", "repo": "nixpkgs", "ref": "nixos-unstable"}},
        }})
    }

    fn set_rev(lock: &mut Value, node: &str, r: char) {
        lock["nodes"][node]["locked"]["rev"] = json!(rev(r));
    }

    /// Ancestry by explicit `(ancestor, descendant)` pairs; branch tips by
    /// `(source, branch)`. Anything else cannot be determined.
    #[derive(Default)]
    struct FakeHistory {
        pairs: Vec<(String, String)>,
        tips: BTreeMap<(String, String), String>,
        asked: RefCell<Vec<String>>,
    }

    impl FakeHistory {
        fn known(&self, a: &str, d: &str) -> Result<bool, String> {
            if a == d || self.pairs.iter().any(|(x, y)| x == a && y == d) {
                return Ok(true);
            }
            let revs: BTreeSet<&str> = self
                .pairs
                .iter()
                .flat_map(|(x, y)| [x.as_str(), y.as_str()])
                .collect();
            if revs.contains(a) && revs.contains(d) {
                Ok(false)
            } else {
                Err("offline".into())
            }
        }
    }

    impl History for FakeHistory {
        fn contains(&self, source: &Source, a: &str, d: &str) -> Result<bool, String> {
            self.asked
                .borrow_mut()
                .push(format!("contains {source} {} {}", short(a), short(d)));
            self.known(a, d)
        }

        fn in_branch(
            &self,
            source: &Source,
            r: &str,
            branch: Option<&str>,
        ) -> Result<bool, String> {
            let branch = branch.unwrap_or("HEAD").to_string();
            self.asked
                .borrow_mut()
                .push(format!("in_branch {source} {} {branch}", short(r)));
            let tip = self
                .tips
                .get(&(source.to_string(), branch))
                .ok_or("rate limited")?;
            self.known(r, tip)
        }
    }

    fn history() -> FakeHistory {
        let mut h = FakeHistory::default();
        // common: a -> c (the merge of #24) -> b; current is at b. nixpkgs
        // 1 -> 2, unstable at 2; 3 diverged. zwanenzang d -> e.
        for (a, d) in [('a', 'c'), ('c', 'b'), ('a', 'b'), ('1', '2'), ('d', 'e')] {
            h.pairs.push((rev(a), rev(d)));
        }
        h.pairs.push((rev('3'), rev('3')));
        h.tips.insert(
            ("github:binarin/swan-lake-common".into(), "master".into()),
            rev('b'),
        );
        h.tips.insert(
            ("github:NixOS/nixpkgs".into(), "nixos-unstable".into()),
            rev('2'),
        );
        h
    }

    fn declared(name: &str, _new: bool) -> Result<Option<Declaration>, String> {
        let (owner, repo, branch) = match name {
            "common" | "common-next" => ("binarin", "swan-lake-common", "master"),
            "nixpkgs" => ("NixOS", "nixpkgs", "nixos-unstable"),
            _ => return Err(format!("{name} is not declared")),
        };
        Ok(Some(Declaration {
            branch: Some(branch.into()),
            changed: false,
            idle: false,
            plain_original: Some(
                json!({"type": "github", "owner": owner, "repo": repo, "ref": branch}),
            ),
            url_attrs: Some(json!({"type": "github", "owner": owner, "repo": repo, "ref": branch})),
        }))
    }

    /// The rules with `relocked` as what nix locks (HEAD's lock when
    /// `None`: a faithful lock), and what relock was asked.
    struct Case<'a> {
        old: &'a Value,
        new: &'a Value,
        relocked: Option<Value>,
    }

    /// The reference locks and overrides relock was asked for.
    type Asked = Vec<(Value, Vec<(String, String)>)>;

    fn run(c: Case, h: &FakeHistory) -> (Judgement, Asked) {
        run_declared(c, h, &declared)
    }

    fn run_declared(c: Case, h: &FakeHistory, declared: Declared) -> (Judgement, Asked) {
        let asked = RefCell::new(Vec::new());
        let relock = |reference: &Value, overrides: &[(String, String)]| {
            asked
                .borrow_mut()
                .push((reference.clone(), overrides.to_vec()));
            Ok(c.relocked.clone().unwrap_or_else(|| c.new.clone()))
        };
        let j = Rules {
            old: c.old,
            new: c.new,
            declared,
            history: h,
            relock: &relock,
        }
        .judge()
        .unwrap();
        (j, asked.into_inner())
    }

    fn judge(old: &Value, new: &Value, h: &FakeHistory) -> Judgement {
        run(case(old, new), h).0
    }

    fn ok(j: &Judgement) {
        assert!(j.errors.is_empty(), "{:?}", j.errors);
    }

    fn fails(j: &Judgement, needle: &str) {
        assert!(
            j.errors.iter().any(|e| e.contains(needle)),
            "want {needle:?} in {:?}",
            j.errors
        );
    }

    #[test]
    fn forward_moves_only() {
        let old = lock();
        let h = history();
        // Backwards and diverged are refused.
        let mut back = lock();
        set_rev(&mut back, "common", 'b');
        let j = judge(&back, &old, &h);
        fails(
            &j,
            "common: bbbbbbbbbbbb -> aaaaaaaaaaaa is not a forward move",
        );
        let mut diverged = lock();
        set_rev(&mut diverged, "nixpkgs", '3');
        let j = judge(&old, &diverged, &h);
        fails(&j, "nixpkgs: 111111111111 -> 333333333333");
        // Forward, but not in the declared branch.
        let mut h2 = history();
        h2.tips.insert(
            ("github:NixOS/nixpkgs".into(), "nixos-unstable".into()),
            rev('1'),
        );
        let mut fwd = lock();
        set_rev(&mut fwd, "nixpkgs", '2');
        fails(
            &judge(&old, &fwd, &h2),
            "is not in nixos-unstable of github:NixOS/nixpkgs",
        );
    }

    /// Review repro: a forward rev with another source must not pass.
    #[test]
    fn a_moved_input_keeps_its_source() {
        let old = lock();
        let h = history();
        let moved = || {
            let mut l = lock();
            set_rev(&mut l, "nixpkgs", '2');
            l
        };
        let mut host = moved();
        host["nodes"]["nixpkgs"]["locked"]["host"] = json!("evil.example");
        fails(&judge(&old, &host, &h), "nixpkgs: its locked source");
        let mut fork = moved();
        fork["nodes"]["nixpkgs"]["locked"]["owner"] = json!("evil");
        fails(&judge(&old, &fork, &h), "nixpkgs: its locked source");
        let mut original = moved();
        original["nodes"]["nixpkgs"]["original"]["ref"] = json!("nixos-24.05");
        fails(&judge(&old, &original, &h), "nixpkgs: its original changed");
        let mut not_flake = moved();
        not_flake["nodes"]["nixpkgs"]["flake"] = json!(false);
        fails(&judge(&old, &not_flake, &h), "its flake attribute");
        // The metadata nix writes for a rev may change.
        let mut meta = moved();
        meta["nodes"]["nixpkgs"]["locked"]["lastModified"] = json!(1);
        meta["nodes"]["nixpkgs"]["locked"]["narHash"] = json!("sha256-B");
        ok(&judge(&old, &meta, &h));
        // A rev that is not a full revision is refused before any fetch.
        let mut short_rev = lock();
        short_rev["nodes"]["nixpkgs"]["locked"]["rev"] = json!("--upload-pack=x");
        fails(&judge(&old, &short_rev, &h), "is not a full revision");
    }

    /// Review repro: churn below a forward-moved input must not pass.
    #[test]
    fn the_lock_below_a_moved_input_is_what_nix_locks() {
        let old = lock();
        let mut legit = lock();
        set_rev(&mut legit, "common", 'b');
        set_rev(&mut legit, "zwanenzang", 'e');
        let mut tampered = legit.clone();
        tampered["nodes"]["zwanenzang"]["locked"]["url"] = json!("https://evil.example/x");
        set_rev(&mut tampered, "zwanenzang", '9');
        let h = history();
        let case = |new| Case {
            old: &old,
            new,
            relocked: Some(legit.clone()),
        };
        let (j, asked) = run(case(&tampered), &h);
        fails(
            &j,
            "flake.lock is not what nix locks for common at the new revisions: it differs at \
             common/zwanenzang (its locked)",
        );
        // nix was asked to lock the merge base's lock without common, with
        // common at its new rev.
        let (reference, overrides) = &asked[0];
        assert!(reference.pointer("/nodes/root/inputs/common").is_none());
        assert_eq!(
            reference.pointer("/nodes/root/inputs/nixpkgs"),
            Some(&json!("nixpkgs"))
        );
        assert_eq!(
            overrides,
            &[(
                "common".to_string(),
                format!("github:binarin/swan-lake-common/{}", rev('b'))
            )]
        );
        // A narHash under common.
        let mut hash = legit.clone();
        hash["nodes"]["zwanenzang"]["locked"]["narHash"] = json!("sha256-B");
        fails(&run(case(&hash), &h).0, "differs at common/zwanenzang");
        let (j, _) = run(case(&legit), &h);
        ok(&j);
        assert!(
            j.notes.iter().any(|n| n.contains("what nix locks")),
            "{:?}",
            j.notes
        );
        // No relock when an earlier rule already failed.
        let mut back = lock();
        set_rev(&mut back, "common", 'b');
        let (_, asked) = run(
            Case {
                old: &back,
                new: &old,
                relocked: None,
            },
            &h,
        );
        assert!(asked.is_empty());
    }

    #[test]
    fn a_moved_input_keeps_its_declaration() {
        let old = lock();
        let mut new = lock();
        set_rev(&mut new, "nixpkgs", '2');
        let changed = |name: &str, new: bool| {
            declared(name, new).map(|d| {
                d.map(|d| Declaration {
                    changed: name == "nixpkgs",
                    idle: false,
                    ..d
                })
            })
        };
        let relock = |_: &Value, _: &[(String, String)]| Ok(new.clone());
        let j = Rules {
            old: &old,
            new: &new,
            declared: &changed,
            history: &history(),
            relock: &relock,
        }
        .judge()
        .unwrap();
        fails(
            &j,
            "flake.nix changes the declaration of nixpkgs; change the declaration and the lock in \
             separate MRs",
        );
    }

    /// Only an input new in the lock is asked for as new: a moved one that
    /// the merge base did not declare must count as changed.
    #[test]
    fn declarations_are_asked_for_as_new_only_for_added_inputs() {
        let old = lock();
        let mut new = lock();
        set_rev(&mut new, "nixpkgs", '2');
        new["nodes"]["root"]["inputs"]["common-next"] = json!("next");
        new["nodes"]["next"] = new["nodes"]["common"].clone();
        new["nodes"]["next"]["locked"]["rev"] = json!(rev('b'));
        let asked = RefCell::new(Vec::new());
        let declared = |name: &str, is_new: bool| {
            asked.borrow_mut().push(format!("{name} {is_new}"));
            declared(name, is_new)
        };
        let relock = |_: &Value, _: &[(String, String)]| Ok(new.clone());
        let j = Rules {
            old: &old,
            new: &new,
            declared: &declared,
            history: &history(),
            relock: &relock,
        }
        .judge()
        .unwrap();
        ok(&j);
        assert_eq!(*asked.borrow(), ["common-next true", "nixpkgs false"]);
    }

    #[test]
    fn cannot_determine_is_a_failure() {
        let old = lock();
        let mut new = lock();
        set_rev(&mut new, "nixpkgs", '9');
        let j = judge(&old, &new, &history());
        fails(
            &j,
            "cannot determine whether 111111111111 -> 999999999999 is a forward move: offline",
        );
        let mut new = lock();
        set_rev(&mut new, "nixpkgs", '2');
        let mut h = history();
        h.tips.clear();
        fails(
            &judge(&old, &new, &h),
            "cannot determine whether 222222222222 is in nixos-unstable",
        );
    }

    #[test]
    fn inputs_added_or_removed_are_refused() {
        let old = lock();
        let h = history();
        let mut added = lock();
        added["nodes"]["root"]["inputs"]["extra"] = json!("nixpkgs");
        fails(&judge(&old, &added, &h), "extra: the root input was added");
        let mut removed = lock();
        removed["nodes"]["root"]["inputs"]
            .as_object_mut()
            .unwrap()
            .remove("nixpkgs");
        removed["nodes"].as_object_mut().unwrap().remove("nixpkgs");
        fails(
            &judge(&old, &removed, &h),
            "nixpkgs: the root input was removed",
        );
        // An experiment input at a branch of common is a retarget.
        let mut next = lock();
        next["nodes"]["root"]["inputs"]["common-next"] = json!("next");
        next["nodes"]["next"] = next["nodes"]["common"].clone();
        next["nodes"]["next"]["locked"]["rev"] = json!(rev('b'));
        ok(&judge(&old, &next, &h));
        // Locked elsewhere, though its original is common.
        next["nodes"]["next"]["locked"]["repo"] = json!("evil");
        fails(&judge(&old, &next, &h), NOT_A_RETARGET);
    }

    #[test]
    fn other_churn_and_formatting_are_refused() {
        let old = lock();
        let h = history();
        fails(&judge(&old, &old, &h), "only in its formatting");
        let mut stray = lock();
        stray["nodes"]["stray"] = json!({"locked": {"rev": "s"}});
        fails(&judge(&old, &stray, &h), "without moving a root input");
        // A follows path that changes is neither rule.
        let mut follows = lock();
        follows["nodes"]["root"]["inputs"]["zw"] = json!(["nixpkgs"]);
        fails(&judge(&old, &follows, &h), "zw: its follows changed");
        // A shared node moved under common, which keeps its rev.
        let mut shared = lock();
        set_rev(&mut shared, "zwanenzang", 'e');
        fails(&judge(&old, &shared, &h), "same revision changed");
    }

    const FORGEJO: &str = "https://forgejo.lynx-lizard.ts.net/binarin/swan-lake-common";

    fn common_at(branch: &str) -> Value {
        json!({"type": "github", "owner": "binarin", "repo": "swan-lake-common", "ref": branch})
    }

    /// `l` with the experiment input `name` declared as `original`, locked
    /// at `r` with a dependency `dep` locked at `dep`.
    fn with_next(mut l: Value, name: &str, original: &Value, r: char, dep: char) -> Value {
        let mut locked = original.clone();
        locked.as_object_mut().unwrap().remove("ref");
        locked["rev"] = json!(rev(r));
        locked["narHash"] = json!(HASH);
        let (key, dep_key) = (format!("{name}-node"), format!("{name}-dep"));
        l["nodes"]["root"]["inputs"][name] = json!(key);
        l["nodes"][&key] =
            json!({"original": original, "locked": locked, "inputs": {"dep": dep_key}});
        l["nodes"][&dep_key] = json!({"locked": {"type": "github", "owner": "o", "repo": "dep",
                                                 "rev": rev(dep), "narHash": HASH}});
        l
    }

    /// The fixture's declarations, but `targets` as declared now: changed
    /// from the merge base, or new.
    fn retargeted<'a>(
        targets: &'a [(&'a str, Value)],
    ) -> impl Fn(&str, bool) -> Result<Option<Declaration>, String> + 'a {
        move |name, new| match targets.iter().find(|(n, _)| *n == name) {
            Some((_, original)) => Ok(Some(Declaration {
                branch: original
                    .get("ref")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                changed: !new,
                idle: pin_policy::is_idle_declaration(original),
                plain_original: Some(original.clone()),
                url_attrs: Some(original.clone()),
            })),
            None => declared(name, new),
        }
    }

    fn judge_retarget(
        old: &Value,
        new: &Value,
        targets: &[(&str, Value)],
        h: &FakeHistory,
        relocked: Option<Value>,
    ) -> (Judgement, Asked) {
        let declared = retargeted(targets);
        let case = Case { old, new, relocked };
        run_declared(case, h, &declared)
    }

    /// The experiment branch `sl-0106-x` at f, on GitHub and on Forgejo,
    /// branched from common's a.
    fn experiment_history() -> FakeHistory {
        let mut h = history();
        h.pairs.push((rev('a'), rev('f')));
        for source in ["github:binarin/swan-lake-common", FORGEJO] {
            h.tips.insert((source.into(), "sl-0106-x".into()), rev('f'));
        }
        h
    }

    #[test]
    fn an_experiment_starts_by_retargeting_the_idle_slot() {
        let h = experiment_history();
        // The idle slot: master at common's rev.
        let old = with_next(lock(), "common-next", &common_at("master"), 'a', '4');
        let forgejo = json!({"type": "git", "url": FORGEJO, "ref": "sl-0106-x"});
        let github_git = json!({"type": "git", "url": "https://github.com/binarin/swan-lake-common",
                                "ref": "sl-0106-x"});
        for target in [common_at("sl-0106-x"), forgejo, github_git] {
            let new = with_next(lock(), "common-next", &target, 'f', '5');
            let targets = [("common-next", target.clone())];
            let (j, asked) = judge_retarget(&old, &new, &targets, &h, None);
            ok(&j);
            assert!(
                j.notes
                    .iter()
                    .any(|n| n.starts_with("common-next: retargeted to sl-0106-x of")),
                "{:?}",
                j.notes
            );
            // Relocked like a forward move: without it, overridden to its
            // new locked source.
            let (reference, overrides) = &asked[0];
            assert!(
                reference
                    .pointer("/nodes/root/inputs/common-next")
                    .is_none()
            );
            assert_eq!(overrides.len(), 1);
            assert_eq!(overrides[0].0, "common-next");
            assert!(overrides[0].1.contains(&rev('f')), "{overrides:?}");
        }
        // A labelled experiment, new in the lock, starts the same way.
        let target = common_at("sl-0106-x");
        let new = with_next(lock(), "common-next-x", &target, 'f', '5');
        let targets = [("common-next-x", target.clone())];
        let (j, _) = judge_retarget(&lock(), &new, &targets, &h, None);
        ok(&j);
        // Not yet in the experiment branch.
        let new = with_next(lock(), "common-next-x", &target, '3', '5');
        let (j, _) = judge_retarget(&lock(), &new, &targets, &h, None);
        fails(
            &j,
            "common-next-x: 333333333333 is not in sl-0106-x of github:binarin/swan-lake-common, \
             which flake.nix declares; relock it with nix flake lock, or push the branch",
        );
    }

    #[test]
    fn an_experiment_ends_back_in_the_idle_slot_with_common_moved_forward() {
        let h = experiment_history();
        let old = with_next(lock(), "common-next", &common_at("sl-0106-x"), 'f', '5');
        // common moves a -> b, the experiment's merged rev; common-next back to
        // master at b.
        let mut new = with_next(lock(), "common-next", &common_at("master"), 'b', '4');
        set_rev(&mut new, "common", 'b');
        let targets = [("common-next", common_at("master"))];
        let (j, asked) = judge_retarget(&old, &new, &targets, &h, None);
        ok(&j);
        for note in [
            "common: forward move",
            "common-next: retargeted to master of github:binarin/swan-lake-common",
        ] {
            assert!(
                j.notes.iter().any(|n| n.starts_with(note)),
                "{note:?} in {:?}",
                j.notes
            );
        }
        let names: Vec<&str> = asked[0].1.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["common", "common-next"]);
        // A rev the declaration pins needs no branch.
        let pinned = json!({"type": "github", "owner": "binarin", "repo": "swan-lake-common",
                            "rev": rev('9')});
        let new = with_next(lock(), "common-next", &pinned, '9', '4');
        let (j, _) = judge_retarget(&old, &new, &[("common-next", pinned)], &h, None);
        ok(&j);
    }

    #[test]
    fn a_retarget_must_stay_in_swan_lake_common() {
        let h = experiment_history();
        let old = with_next(lock(), "common-next", &common_at("master"), 'a', '4');
        let elsewhere = json!({"type": "github", "owner": "binarin", "repo": "swan-lake",
                               "ref": "sl-0106-x"});
        let new = with_next(lock(), "common-next", &elsewhere, 'f', '5');
        let (j, asked) = judge_retarget(&old, &new, &[("common-next", elsewhere)], &h, None);
        fails(
            &j,
            "common-next: not a retarget of the experiment input: common-next must point at the \
             swan-lake-common repository",
        );
        assert!(asked.is_empty());
        // Declared there, but locked elsewhere.
        let target = common_at("sl-0106-x");
        let mut new = with_next(lock(), "common-next", &target, 'f', '5');
        new["nodes"]["common-next-node"]["locked"]["owner"] = json!("evil");
        let targets = [("common-next", target.clone())];
        fails(
            &judge_retarget(&old, &new, &targets, &h, None).0,
            "common-next locked source must match its original repository",
        );
        // A lock node that is not the declaration.
        let new = with_next(lock(), "common-next", &common_at("other"), 'f', '5');
        fails(
            &judge_retarget(&old, &new, &targets, &h, None).0,
            "common-next declaration/lock mismatch",
        );
        // A declaration with more than a url.
        let new = with_next(lock(), "common-next", &target, 'f', '5');
        let declared = |name: &str, new: bool| {
            retargeted(&targets)(name, new).map(|d| {
                d.map(|d| Declaration {
                    plain_original: None,
                    ..d
                })
            })
        };
        let case = Case {
            old: &old,
            new: &new,
            relocked: None,
        };
        fails(
            &run_declared(case, &h, &declared).0,
            "common-next: a retargeted experiment input must be declared exactly as a url",
        );
    }

    #[test]
    fn only_experiment_inputs_are_retargeted() {
        let h = experiment_history();
        // common itself to the experiment branch.
        let target = common_at("sl-0106-x");
        let mut new = lock();
        new["nodes"]["common"]["original"] = target.clone();
        set_rev(&mut new, "common", 'f');
        let (j, _) = judge_retarget(&lock(), &new, &[("common", target.clone())], &h, None);
        fails(&j, "common: its original changed in flake.lock");
        // A name that is not common-next or common-next-<label>.
        let old = with_next(lock(), "common-nextish", &common_at("master"), 'a', '4');
        let new = with_next(lock(), "common-nextish", &target, 'f', '5');
        let (j, _) = judge_retarget(&old, &new, &[("common-nextish", target.clone())], &h, None);
        fails(&j, "common-nextish: its original changed in flake.lock");
        // Added.
        let new = with_next(lock(), "common-nextish", &target, 'f', '5');
        let (j, _) = judge_retarget(&lock(), &new, &[("common-nextish", target)], &h, None);
        fails(&j, "common-nextish: the root input was added");
    }

    #[test]
    fn a_retarget_moves_nothing_else() {
        let h = experiment_history();
        let old = with_next(lock(), "common-next", &common_at("master"), 'a', '4');
        let target = common_at("sl-0106-x");
        let targets = [("common-next", target.clone())];
        let legit = with_next(lock(), "common-next", &target, 'f', '5');
        // Another input's graph changed.
        let mut churn = legit.clone();
        set_rev(&mut churn, "zwanenzang", 'e');
        fails(
            &judge_retarget(&old, &churn, &targets, &h, None).0,
            "same revision changed",
        );
        // A node no input reaches.
        let mut stray = legit.clone();
        stray["nodes"]["stray"] = json!({"locked": {"rev": "s"}});
        fails(
            &judge_retarget(&old, &stray, &targets, &h, None).0,
            "flake.lock changes more than the moved inputs common-next: unexpected new lock node \
             stray",
        );
        // Below the retargeted input, not what nix locks for it.
        let mut below = legit.clone();
        below["nodes"]["common-next-dep"]["locked"]["rev"] = json!(rev('6'));
        let (j, _) = judge_retarget(&old, &below, &targets, &h, Some(legit.clone()));
        fails(
            &j,
            "flake.lock is not what nix locks for common-next at the new revisions: it differs at \
             common-next/dep (its locked)",
        );
        ok(&judge_retarget(&old, &legit, &targets, &h, Some(legit.clone())).0);
    }

    /// `lock()` with the experiment input `name` following `path`.
    fn with_follows(name: &str, path: &[&str]) -> Value {
        let mut l = lock();
        l["nodes"]["root"]["inputs"][name] = json!(path);
        l
    }

    #[test]
    fn an_idle_slot_may_follow_common() {
        let h = experiment_history();
        let follows = json!({"follows": "common"});
        let branch = common_at("sl-0106-x");
        for name in ["common-next", "common-next-x"] {
            let idle = with_follows(name, &["common"]);
            let running = with_next(lock(), name, &branch, 'f', '5');
            let current = with_next(lock(), name, &common_at("master"), 'a', '4');
            // Into the idle form: from an experiment, from the other idle
            // form at common's own rev, and as a new input.
            for old in [&running, &current, &lock()] {
                let (j, asked) = judge_retarget(old, &idle, &[(name, follows.clone())], &h, None);
                ok(&j);
                let want = format!("{name}: idle, it follows common");
                assert!(j.notes.contains(&want), "{:?}", j.notes);
                // Relocked without it, and with nothing to override.
                let (reference, overrides) = &asked[0];
                assert!(reference["nodes"]["root"]["inputs"].get(name).is_none());
                assert!(overrides.is_empty(), "{overrides:?}");
            }
            // Out of it, to an experiment.
            let (j, asked) = judge_retarget(&idle, &running, &[(name, branch.clone())], &h, None);
            ok(&j);
            assert_eq!(asked[0].1.len(), 1);
        }
    }

    #[test]
    fn only_a_declared_follows_of_common_is_idle() {
        let h = experiment_history();
        let idle = with_follows("common-next", &["common"]);
        let running = with_next(lock(), "common-next", &common_at("sl-0106-x"), 'f', '5');
        let follows = [("common-next", json!({"follows": "common"}))];
        // The lock follows something else, or nothing.
        for path in [&["nixpkgs"][..], &["common", "zwanenzang"]] {
            let new = with_follows("common-next", path);
            fails(
                &judge_retarget(&running, &new, &follows, &h, None).0,
                "common-next: flake.nix has it follow common, but flake.lock does not",
            );
        }
        let current = with_next(lock(), "common-next", &common_at("master"), 'a', '4');
        fails(
            &judge_retarget(&running, &current, &follows, &h, None).0,
            "common-next: flake.nix has it follow common, but flake.lock does not",
        );
        // The lock alone changes, either way.
        for (old, new) in [(&current, &idle), (&idle, &running)] {
            fails(
                &judge_retarget(old, new, &[], &h, None).0,
                "common-next: its follows changed in flake.lock",
            );
        }
        // Not to a rev outside the declared branch.
        let stray = with_next(lock(), "common-next", &common_at("sl-0106-x"), '3', '5');
        let target = [("common-next", common_at("sl-0106-x"))];
        assert!(
            !judge_retarget(&idle, &stray, &target, &h, None)
                .0
                .errors
                .is_empty()
        );
        // Nothing else moves with it, and the rest is what nix locks.
        let mut churn = idle.clone();
        set_rev(&mut churn, "nixpkgs", '2');
        let j = judge_retarget(&running, &idle, &follows, &h, Some(churn)).0;
        fails(&j, "flake.lock is not what nix locks for common-next");
        // No other input.
        let new = with_follows("nixpkgs", &["common"]);
        fails(
            &judge_retarget(&lock(), &new, &[], &h, None).0,
            "nixpkgs: its follows changed in flake.lock",
        );
    }

    fn case<'a>(old: &'a Value, new: &'a Value) -> Case<'a> {
        Case {
            old,
            new,
            relocked: None,
        }
    }

    /// The fixture's declarations, but none for experiment inputs.
    fn undeclared_next(name: &str, new: bool) -> Result<Option<Declaration>, String> {
        if pin_policy::is_next_name(name) {
            Ok(None)
        } else {
            declared(name, new)
        }
    }

    /// A lock-only change to an experiment input, its declaration
    /// kept, is not a retarget.
    #[test]
    fn an_experiment_input_is_retargeted_only_with_its_declaration() {
        let h = experiment_history();
        let old = with_next(lock(), "common-next", &common_at("master"), 'a', '4');
        let new = with_next(lock(), "common-next", &common_at("sl-0106-x"), 'f', '5');
        // The fixture declares common-next at master, unchanged.
        fails(
            &judge_retarget(&old, &new, &[], &h, None).0,
            "common-next: its original changed in flake.lock",
        );
        // A declaration that cannot be read, or none, says so.
        let unreadable = |name: &str, new: bool| match name {
            "common-next" => Err("no eval".to_string()),
            _ => declared(name, new),
        };
        fails(
            &run_declared(case(&old, &new), &h, &unreadable).0,
            "common-next: cannot read its flake.nix declaration: no eval",
        );
        fails(
            &run_declared(case(&old, &new), &h, &undeclared_next).0,
            "common-next: cannot read its flake.nix declaration: flake.nix does not declare \
             common-next",
        );
    }

    #[test]
    fn a_retargeted_experiment_input_is_a_direct_flake() {
        let h = experiment_history();
        let target = common_at("sl-0106-x");
        let targets = [("common-next-x", target.clone())];
        let mut follows = lock();
        follows["nodes"]["root"]["inputs"]["common-next-x"] = json!(["common"]);
        fails(
            &judge_retarget(&lock(), &follows, &targets, &h, None).0,
            "common-next-x: a retargeted experiment input must be direct, not follows",
        );
        let new = with_next(lock(), "common-next-x", &target, 'f', '5');
        let mut not_flake = new.clone();
        not_flake["nodes"]["common-next-x-node"]["flake"] = json!(false);
        fails(
            &judge_retarget(&lock(), &not_flake, &targets, &h, None).0,
            "common-next-x: not a retarget of the experiment input: common-next-x must be a flake",
        );
    }

    /// The experiment branch deleted, or GitHub not answering.
    #[test]
    fn a_retarget_whose_branch_cannot_be_asked_fails() {
        let h = experiment_history();
        let old = with_next(lock(), "common-next", &common_at("master"), 'a', '4');
        let target = common_at("gone");
        let new = with_next(lock(), "common-next", &target, 'f', '5');
        fails(
            &judge_retarget(&old, &new, &[("common-next", target)], &h, None).0,
            "common-next: cannot determine whether ffffffffffff is in gone of \
             github:binarin/swan-lake-common: rate limited",
        );
    }

    #[test]
    fn a_labelled_experiment_input_is_removed_with_its_declaration() {
        let h = experiment_history();
        let old = with_next(lock(), "common-next-x", &common_at("sl-0106-x"), 'f', '5');
        let (j, asked) = run_declared(case(&old, &lock()), &h, &undeclared_next);
        ok(&j);
        assert!(
            j.notes.iter().any(|n| n
                == "common-next-x: the experiment input was removed with its flake.nix declaration"),
            "{:?}",
            j.notes
        );
        // Nothing moved: nothing to relock.
        assert!(asked.is_empty());
        // Together with common's forward move, which alone is relocked.
        let mut moved = lock();
        set_rev(&mut moved, "common", 'b');
        let (j, asked) = run_declared(case(&old, &moved), &h, &undeclared_next);
        ok(&j);
        let (reference, overrides) = &asked[0];
        assert!(
            reference
                .pointer("/nodes/root/inputs/common-next-x")
                .is_none()
        );
        let names: Vec<&str> = overrides.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["common"]);
        // Still declared.
        let targets = [("common-next-x", common_at("sl-0106-x"))];
        fails(
            &run_declared(case(&old, &lock()), &h, &retargeted(&targets)).0,
            "common-next-x: the root input was removed from flake.lock, but flake.nix still \
             declares it",
        );
        // Anything else the removal does not drop.
        let mut stray = lock();
        stray["nodes"]["stray"] = json!({"locked": {"rev": "s"}});
        fails(
            &run_declared(case(&old, &stray), &h, &undeclared_next).0,
            "flake.lock changes more than the removed inputs common-next-x: unexpected new lock \
             node stray",
        );
        let mut churn = lock();
        set_rev(&mut churn, "zwanenzang", 'e');
        fails(
            &run_declared(case(&old, &churn), &h, &undeclared_next).0,
            "same revision changed",
        );
        // The idle slot stays.
        let idle = with_next(lock(), "common-next", &common_at("master"), 'a', '4');
        fails(
            &run_declared(case(&idle, &lock()), &h, &undeclared_next).0,
            "common-next: the root input was removed from flake.lock; it stays as the idle slot",
        );
    }

    #[test]
    fn locked_refs_reproduce_the_source() {
        let r = rev('a');
        let gh = json!({"type": "github", "owner": "NixOS", "repo": "nixpkgs", "rev": r,
                        "narHash": HASH, "lastModified": 1});
        assert_eq!(
            locked_ref(&gh).unwrap(),
            format!("github:NixOS/nixpkgs/{r}")
        );
        let git = json!({"type": "git", "url": "https://f.example/binarin/zw", "ref": "current",
                         "rev": r, "revCount": 3, "narHash": HASH, "lastModified": 1});
        assert_eq!(
            locked_ref(&git).unwrap(),
            format!("git+https://f.example/binarin/zw?rev={r}&ref=current")
        );
        let mut sub = git.clone();
        sub["submodules"] = json!(true);
        sub["ref"] = json!("a&b");
        assert_eq!(
            locked_ref(&sub).unwrap(),
            format!("git+https://f.example/binarin/zw?rev={r}&ref=a%26b&submodules=1")
        );
        for bad in [
            json!({"type": "github", "owner": "..", "repo": "x", "rev": r}),
            json!({"type": "github", "owner": "o", "repo": "x", "rev": "abc"}),
            json!({"type": "github", "owner": "o", "repo": "x", "rev": r, "extra": "1"}),
            json!({"type": "git", "url": "https://f/x?ref=y", "rev": r}),
            json!({"type": "tarball", "url": "https://f/x.tar.gz", "rev": r}),
        ] {
            assert!(locked_ref(&bad).is_err(), "{bad}");
        }
    }

    /// The fixture with nixpkgs on a branch `r` of binarin's fork, locked
    /// at `c`.
    fn with_fork(r: &str, c: char) -> Value {
        let mut l = lock();
        l["nodes"]["nixpkgs"] = json!({
            "locked": {"type": "github", "owner": "binarin", "repo": "nixpkgs",
                       "rev": rev(c), "narHash": HASH},
            "original": {"type": "github", "owner": "binarin", "repo": "nixpkgs", "ref": r},
        });
        l
    }

    /// The fixture's declarations, but nixpkgs declared as `original`,
    /// changed from the merge base when `changed`.
    fn fork_declared(
        original: Value,
        changed: bool,
    ) -> impl Fn(&str, bool) -> Result<Option<Declaration>, String> {
        move |name, new| match name {
            "nixpkgs" => Ok(Some(Declaration {
                branch: original["ref"].as_str().map(str::to_string),
                changed,
                idle: false,
                plain_original: Some(original.clone()),
                url_attrs: Some(original.clone()),
            })),
            other => declared(other, new),
        }
    }

    /// The fork's `swan-lake-next/nixos-26.11` and `swan-lake-next` at 5;
    /// 6 is in neither.
    fn fork_history() -> FakeHistory {
        let mut h = history();
        h.pairs.push((rev('5'), rev('5')));
        h.pairs.push((rev('6'), rev('6')));
        for branch in ["swan-lake-next/nixos-26.11", "swan-lake-next"] {
            h.tips
                .insert(("github:binarin/nixpkgs".into(), branch.into()), rev('5'));
        }
        h
    }

    fn judge_fork(old: &Value, new: &Value, declared: Declared) -> (Judgement, Asked) {
        let c = Case {
            old,
            new,
            relocked: None,
        };
        run_declared(c, &fork_history(), declared)
    }

    #[test]
    fn a_fork_input_moves_onto_the_experiments_branch_of_the_same_fork() {
        for (from, to) in [
            (
                "swan-lake-current/nixos-26.11",
                "swan-lake-next/nixos-26.11",
            ),
            ("swan-lake-current", "swan-lake-next"),
        ] {
            let old = with_fork(from, '1');
            let new = with_fork(to, '5');
            let declared = fork_declared(new["nodes"]["nixpkgs"]["original"].clone(), true);
            let (j, asked) = judge_fork(&old, &new, &declared);
            ok(&j);
            let moved = format!(
                "nixpkgs: moved from {from} to {to} of github:binarin/nixpkgs at 555555555555"
            );
            assert!(j.notes.contains(&moved), "{:?}", j.notes);
            assert!(
                j.notes.contains(&format!(
                    "nixpkgs: 555555555555 is in {to} of github:binarin/nixpkgs"
                )),
                "{:?}",
                j.notes
            );
            // The rest of the lock is checked against a relock at the new rev.
            assert_eq!(
                asked[0].1,
                [(
                    "nixpkgs".to_string(),
                    format!("github:binarin/nixpkgs/{}", rev('5'))
                )]
            );
        }
    }

    #[test]
    fn a_fork_input_moves_to_no_other_fork_suffix_or_branch_family() {
        let old = with_fork("swan-lake-current/nixos-26.11", '1');
        let elsewhere = |owner: &str, repo: &str, r: &str| {
            let mut new = with_fork(r, '5');
            for part in ["locked", "original"] {
                new["nodes"]["nixpkgs"][part]["owner"] = json!(owner);
                new["nodes"]["nixpkgs"][part]["repo"] = json!(repo);
            }
            new
        };
        for new in [
            elsewhere("other", "nixpkgs", "swan-lake-next/nixos-26.11"),
            elsewhere("binarin", "nixpkgs-2", "swan-lake-next/nixos-26.11"),
            elsewhere("binarin", "nixpkgs", "swan-lake-next/nixos-26.05"),
            elsewhere("binarin", "nixpkgs", "swan-lake-next"),
            elsewhere("binarin", "nixpkgs", "feature/nixos-26.11"),
            elsewhere("binarin", "nixpkgs", "swan-lake-nextish/nixos-26.11"),
        ] {
            let declared = fork_declared(new["nodes"]["nixpkgs"]["original"].clone(), true);
            fails(
                &judge_fork(&old, &new, &declared).0,
                "nixpkgs: its original changed in flake.lock; an MR may only move an input along \
                 its source",
            );
        }
        // Nor back from an experiment's branch.
        let old = with_fork("swan-lake-next/nixos-26.11", '1');
        let new = with_fork("swan-lake-current/nixos-26.11", '5');
        let declared = fork_declared(new["nodes"]["nixpkgs"]["original"].clone(), true);
        fails(
            &judge_fork(&old, &new, &declared).0,
            "nixpkgs: its original changed",
        );
    }

    #[test]
    fn a_fork_input_moves_to_a_rev_of_its_new_branch_with_its_declaration() {
        let old = with_fork("swan-lake-current/nixos-26.11", '1');
        let to = "swan-lake-next/nixos-26.11";
        let original = with_fork(to, '5')["nodes"]["nixpkgs"]["original"].clone();
        let new = with_fork(to, '6');
        fails(
            &judge_fork(&old, &new, &fork_declared(original.clone(), true)).0,
            "nixpkgs: 666666666666 is not in swan-lake-next/nixos-26.11 of \
             github:binarin/nixpkgs, which flake.nix declares",
        );
        // flake.nix not changed with the lock, or declaring another branch.
        let new = with_fork(to, '5');
        let stale = old["nodes"]["nixpkgs"]["original"].clone();
        for declared in [
            fork_declared(original.clone(), false),
            fork_declared(stale, true),
        ] {
            fails(
                &judge_fork(&old, &new, &declared).0,
                "nixpkgs: flake.lock moves it from swan-lake-current/nixos-26.11 to \
                 swan-lake-next/nixos-26.11, but flake.nix does not declare it so",
            );
        }
        // The locked source changed beyond its ref.
        let mut other = new.clone();
        other["nodes"]["nixpkgs"]["locked"]["owner"] = json!("other");
        fails(
            &judge_fork(&old, &other, &fork_declared(original, true)).0,
            "nixpkgs: its locked source (beyond its ref, rev, narHash, lastModified and revCount) \
             changed",
        );
    }
}
