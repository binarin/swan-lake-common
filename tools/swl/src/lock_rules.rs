//! The `flake.lock` changes `swl check` accepts on an MR, against the merge
//! base. Per root input whose locked graph changed, one of:
//!
//! - (i) a landing: the input is the root of a removed `swl.toml` entry (named
//!   at the merge base or a commit since, and not at HEAD) whose MR is merged;
//!   each such merge commit is in the rev now locked at its input path; and
//!   the input moved as in (ii), or is new and names the entry's repo;
//! - (ii) a forward move: the input's source is unchanged (its `original`,
//!   and its `locked` but for the rev and its metadata), and the new rev
//!   descends from the old one and is in the branch `flake.nix` declares
//!   (the default branch without a ref).
//! - (iii) a retarget of an experiment input (`common-next`,
//!   `common-next-<label>`) whose `flake.nix` declaration changed, or that is
//!   new: the declaration is exactly a URL of swan-lake-common at any branch
//!   or rev, and the lock node matches it (`pin_policy::check_next_node`),
//!   at a rev in the declared branch (the default branch without one; not
//!   asked for a declared rev). An experiment input with a label may also be
//!   removed, with its declaration; `common-next` stays, as the idle slot.
//!   An idle one may follow `common` (`follows = "common"`): a move to that
//!   form, or from it to a URL, is a retarget too.
//! - (iv) a merge train's relock: on an MR whose head branch is this repo's
//!   own train leg (`swl-train/<repo>`), an input of swan-lake-common
//!   (`common`, or an idle `common-next…`: declared at `common`'s branch and
//!   locked at the merge base as `common` is) moved as in (ii), but to the
//!   head of common's leg (`swl-train/swan-lake-common`) instead of a rev in
//!   its declared branch: the closing commit of the train, which lands
//!   common with it. On the leg, another rev is refused. A running
//!   experiment's input (`common-next…` declared at another branch of
//!   common) may move so to the head of that experiment's leg in the train
//!   (`swl-train-next/<branch>`), which lands on its branch with common;
//!   another rev of it is judged as in (ii). On common's own leg, its
//!   input of zwanenzang may move so to the head of zwanenzang's leg
//!   (`swl-train/zwanenzang`), which lands before common; another rev of
//!   it is judged as in (ii).
//! - (v) a fork input onto an experiment's fork branch: the input's
//!   `original` changed only in its ref, from `swan-lake-current` to
//!   `swan-lake-next` or from `swan-lake-current/<X>` to
//!   `swan-lake-next/<X>` (so the same type, owner and repo, and the same
//!   `<X>`); its `locked` source changed only in that ref, the rev and its
//!   metadata; its `flake.nix` declaration changed to that `original`; and
//!   the new rev is in the newly declared branch. It holds on any MR: CI
//!   cannot tell an experiment's branch from another, so the landing path
//!   (`swl land`, the lander's train) refuses a head that declares a
//!   `swan-lake-next…` branch, and `swl check` on master fails on one.
//!   `swl experiment promote` declares them at `swan-lake-current…` again
//!   before it merges.
//!
//! Besides: no other root input was removed, only a landing or a retarget
//! adds one, nothing else in the lock changed (`lock_change::verify`), and
//! the lock below the moved inputs is exactly what nix locks for them at
//! their new revisions (the caller's `relock`). The pin policy of HEAD's
//! lock is checked by the caller.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::{
    ancestry::{History, Source, valid_github_name},
    bump::{COMMON_REPO, ZWANENZANG_REPO},
    forge::{PrReader, PrState},
    fork,
    git::{git, git_ok, is_rev, short},
    lander::train,
    lock_change,
    manifest::{Entry, MANIFEST_FILE, Manifest},
    mr_ref::MrRef,
    pin_policy,
};

/// What a retarget whose lock node breaks the experiment pin policy fails
/// with, before the policy's reason.
pub const NOT_A_RETARGET: &str = "not a retarget of the experiment input";

/// The lock changes an MR may make, for messages.
const ACCEPTED: &str = "a landing, forward moves or experiment retargets";
const ACCEPTED_ONE: &str = "a landing, a forward move or an experiment retarget";

fn root_of(path: &str) -> &str {
    path.split('/').next().unwrap_or(path)
}

/// What the rules found: failures and informational lines.
#[derive(Debug, Default)]
pub struct Judgement {
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

/// The manifest at `rev`, `None` without one.
fn manifest_at(root: &std::path::Path, rev: &str) -> Result<Option<Manifest>> {
    let file = format!("{rev}:{MANIFEST_FILE}");
    if git_ok(root, &["cat-file", "-e", &file]).is_none() {
        return Ok(None);
    }
    Manifest::parse(&git(root, &["show", &file])?)
        .map(Some)
        .with_context(|| format!("{MANIFEST_FILE} at {}", short(rev)))
}

/// The entries named in `swl.toml` at the merge base `mb` or at any commit in
/// `mb..HEAD`, minus the input paths HEAD's manifest `head` still has. For an
/// entry named with different MRs over time, the latest. A manifest that does
/// not parse at some commit is skipped, with a note.
pub fn removed_entries(
    root: &std::path::Path,
    mb: &str,
    head: &Manifest,
) -> Result<(BTreeMap<String, Entry>, Vec<String>)> {
    let range = format!("{mb}..HEAD");
    let mut commits = vec![mb.to_string()];
    commits.extend(
        git(
            root,
            &[
                "rev-list",
                "--reverse",
                "--topo-order",
                "--full-history",
                &range,
                "--",
                MANIFEST_FILE,
            ],
        )?
        .lines()
        .map(str::to_string),
    );
    let mut named = BTreeMap::new();
    let mut notes = Vec::new();
    for c in &commits {
        match manifest_at(root, c) {
            Ok(Some(m)) => named.extend(m.inputs),
            Ok(None) => {}
            Err(e) => notes.push(format!("skipping {e:#}")),
        }
    }
    named.retain(|path, _| !head.inputs.contains_key(path));
    Ok((named, notes))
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
    /// The removed entries by input path.
    pub removed: &'a BTreeMap<String, Entry>,
    pub declared: Declared<'a>,
    pub api: &'a dyn PrReader,
    pub history: &'a dyn History,
    /// Whether a lock node's URLs name a repo (`Config::url_names_repo`).
    pub names_repo: &'a dyn Fn(&Value, &str) -> bool,
    pub relock: Relock<'a>,
    /// The MR's head branch when it is this repo's own train leg
    /// (`swl-train/<repo>`, [`crate::check::own_train_leg`]): rule (iv)
    /// applies on it alone.
    pub train_leg: Option<&'a str>,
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

/// Whether the root input `name` of `lock` follows `common`.
fn follows_common(lock: &Value, name: &str) -> bool {
    lock_change::root_inputs(lock).is_ok_and(|i| i.get(name).is_some_and(pin_policy::is_idle_edge))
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
        let landed = self.landed_entries(&moved, &changes.removed, &mut out);
        let landing_roots: BTreeSet<&str> = landed.keys().map(|p| root_of(p)).collect();
        for name in &changes.added {
            if landing_roots.contains(name.as_str()) {
                self.added_landing(name, &landed, &mut out);
            } else if pin_policy::is_next_name(name) {
                match (self.declared)(name, true) {
                    Ok(Some(d)) if d.idle => self.idle(name, &mut out),
                    decl => self.retarget(name, decl, &mut out),
                }
            } else {
                out.errors.push(format!(
                    "{name}: the root input was added to flake.lock without a landed {MANIFEST_FILE} \
                     entry; an MR may only move inputs"
                ));
            }
        }
        for name in &changes.changed {
            let next_decl = pin_policy::is_next_name(name).then(|| (self.declared)(name, false));
            if matches!(&next_decl, Some(Ok(Some(d))) if d.idle) {
                if landing_roots.contains(name.as_str()) {
                    self.merged_in(name, &landed, &mut out);
                }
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
                if landing_roots.contains(name.as_str()) {
                    self.merged_in(name, &landed, &mut out);
                }
                self.retarget(name, decl.clone(), &mut out);
            } else if let Some((from, to)) = self.fork_swap_of(name) {
                self.fork_swap(name, &from, &to, &mut out);
            } else if self.same_source(name, &mut out) {
                if landing_roots.contains(name.as_str()) {
                    self.merged_in(name, &landed, &mut out);
                }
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
    /// label (rule (iii)), whose `flake.nix` declaration went with it.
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

    /// The removed entries whose root moved and whose MR is merged, with
    /// their merge commits. Others are notes: their root is a forward move,
    /// a retarget, or `gone` from the lock.
    fn landed_entries(
        &self,
        moved: &[String],
        gone: &[String],
        out: &mut Judgement,
    ) -> BTreeMap<String, String> {
        let mut landed = BTreeMap::new();
        for (path, e) in self.removed {
            let mr = MrRef::new(&e.repo, e.mr).mention();
            let which = format!("{path}: {mr}");
            if gone.iter().any(|r| r == root_of(path)) {
                out.notes.push(format!(
                    "{path}: the {MANIFEST_FILE} entry {mr} was removed with its input"
                ));
                continue;
            }
            if !moved.iter().any(|r| r == root_of(path)) {
                out.notes.push(format!(
                    "{path}: the {MANIFEST_FILE} entry {mr} was removed; the input is unchanged"
                ));
                continue;
            }
            let state = match self.api.pr(&e.repo, e.mr) {
                Err(err) => {
                    out.errors
                        .push(format!("{which}: cannot read the MR state: {err:#}"));
                    continue;
                }
                Ok(None) => crate::forge::NOT_FOUND.to_string(),
                Ok(Some(pr)) => match pr.state {
                    PrState::Merged { merge_commit } if is_rev(&merge_commit) => {
                        landed.insert(path.clone(), merge_commit);
                        continue;
                    }
                    state => state.describe(),
                },
            };
            out.notes.push(format!(
                "{which} was removed from {MANIFEST_FILE} but is {state}: not a landing; {} must \
                 be a forward move or an experiment retarget",
                root_of(path)
            ));
        }
        landed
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

    /// The refs of rule (v) when the input `name` moved so in `original`:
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

    /// Rule (v) for the input `name`, whose `original` moved from the fork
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
        let hint = "promote it first";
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

    /// Rule (iii) for the experiment input `name`, declared idle: the lock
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

    /// Rule (iii): the experiment input `name`, whose HEAD declaration is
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

    /// Rule (i): each landed entry below `root` is in the rev now locked at
    /// its input path.
    fn merged_in(&self, root: &str, landed: &BTreeMap<String, String>, out: &mut Judgement) {
        for (path, merge_commit) in landed.iter().filter(|(p, _)| root_of(p) == root) {
            let e = &self.removed[path];
            let which = format!("{path}: {}", MrRef::new(&e.repo, e.mr).mention());
            let (source, rev) = match locked_at(self.new, path) {
                Ok(x) => x,
                Err(err) => {
                    out.errors.push(format!("{which}: {err}"));
                    continue;
                }
            };
            match self.history.contains(&source, merge_commit, &rev) {
                Ok(true) => out.notes.push(format!(
                    "{which} lands: merged as {}, in {} now locked",
                    short(merge_commit),
                    short(&rev)
                )),
                Ok(false) => out.errors.push(format!(
                    "{which}: its merge commit {} is not in {}, which flake.lock now locks there",
                    short(merge_commit),
                    short(&rev)
                )),
                Err(err) => out.errors.push(format!(
                    "{which}: cannot determine whether its merge commit {} is in {}: {err}",
                    short(merge_commit),
                    short(&rev)
                )),
            }
        }
    }

    /// Rule (i) for a new root input: its entry names its repo, and it is in
    /// its declared branch.
    fn added_landing(&self, root: &str, landed: &BTreeMap<String, String>, out: &mut Judgement) {
        let node = root_node(self.new, root);
        match (landed.contains_key(root), node) {
            (true, Some(node)) if (self.names_repo)(node, &self.removed[root].repo) => {}
            (true, _) => {
                out.errors.push(format!(
                    "{root}: the new input is not the repo {:?} its {MANIFEST_FILE} entry names",
                    self.removed[root].repo
                ));
                return;
            }
            (false, _) => {
                out.errors.push(format!(
                    "{root}: the root input was added without a landed {MANIFEST_FILE} entry for \
                     it"
                ));
                return;
            }
        }
        self.merged_in(root, landed, out);
        match locked_at(self.new, root) {
            Ok((source, rev)) => {
                self.declared_branch(root, (self.declared)(root, true), &rev, &source, out)
            }
            Err(e) => out.errors.push(format!("{root}: {e}")),
        }
    }

    /// Rule (ii) for the root input `root`, and the forward part of (i);
    /// `decl` is its declaration when already read.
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
        if old_rev != new_rev
            && let Some(leg) = self.train_leg
            && root_node(self.new, root).is_some_and(|n| (self.names_repo)(n, COMMON_REPO))
            && let Ok(Some(d)) = &decl
            && !d.changed
            && self.relocks_with_common(root, d)
        {
            self.train_relock(root, leg, &new_rev, &source, out);
            return;
        }
        if old_rev != new_rev
            && let Some(leg) = self.train_leg
            && leg == train::branch(COMMON_REPO)
            && root_node(self.new, root).is_some_and(|n| (self.names_repo)(n, ZWANENZANG_REPO))
            && let Ok(Some(d)) = &decl
            && !d.changed
            && self.train_provider_relock(root, leg, &new_rev, &source, out)
        {
            return;
        }
        if old_rev != new_rev
            && let Some(leg) = self.train_leg
            && pin_policy::is_next_name(root)
            && root_node(self.new, root).is_some_and(|n| (self.names_repo)(n, COMMON_REPO))
            && let Ok(Some(d)) = &decl
            && !d.changed
            && let Some(experiment) = d.branch.as_deref()
            && self.train_next_relock(root, leg, experiment, &new_rev, &source, out)
        {
            return;
        }
        self.declared_branch(root, decl, &new_rev, &source, out);
    }

    /// Rule (iv) for a running experiment's input `root`, declared at
    /// common's `experiment` branch: whether `rev` is the head of that
    /// experiment's leg in the train, noted so.
    fn train_next_relock(
        &self,
        root: &str,
        leg: &str,
        experiment: &str,
        rev: &str,
        source: &Source,
        out: &mut Judgement,
    ) -> bool {
        let on = train::experiment_branch(experiment);
        let at_head = self
            .history
            .branch_head(source, &on)
            .is_ok_and(|head| head == rev);
        if at_head {
            out.notes.push(format!(
                "{root}: {} is the head of {on} of {source}: the train's relock on {leg}, \
                 {experiment} level with common",
                short(rev)
            ));
        }
        at_head
    }

    /// Rule (iv) on common's own leg `leg` for its input `root` of
    /// zwanenzang: whether `rev` is the head of zwanenzang's leg in the
    /// train, noted so.
    fn train_provider_relock(
        &self,
        root: &str,
        leg: &str,
        rev: &str,
        source: &Source,
        out: &mut Judgement,
    ) -> bool {
        let on = train::branch(ZWANENZANG_REPO);
        let at_head = self
            .history
            .branch_head(source, &on)
            .is_ok_and(|head| head == rev);
        if at_head {
            out.notes.push(format!(
                "{root}: {} is the head of {on} of {source}: the train's relock on {leg}",
                short(rev)
            ));
        }
        at_head
    }

    /// Whether the input `root` of common, declared as `decl`, moves with
    /// `common` in a train's relock: `common` itself, or an idle experiment
    /// input, declared at the branch a `common` input is declared at and
    /// locked at the merge base at that input's rev. A running experiment's
    /// input is not.
    fn relocks_with_common(&self, root: &str, decl: &Declaration) -> bool {
        if !pin_policy::is_next_name(root) {
            return true;
        }
        let Ok(inputs) = lock_change::root_inputs(self.old) else {
            return false;
        };
        let rev = |name: &str| locked_at(self.old, name).ok().map(|(_, r)| r);
        let at = rev(root);
        inputs.keys().any(|common| {
            !pin_policy::is_next_name(common)
                && root_node(self.old, common).is_some_and(|n| (self.names_repo)(n, COMMON_REPO))
                && at.is_some()
                && rev(common) == at
                && matches!((self.declared)(common, false), Ok(Some(c)) if c.branch == decl.branch)
        })
    }

    /// Rule (iv): on the train's leg `leg`, the input `root` of common is
    /// relocked to `rev`, the head of common's leg.
    fn train_relock(&self, root: &str, leg: &str, rev: &str, source: &Source, out: &mut Judgement) {
        let common_leg = train::branch(COMMON_REPO);
        match self.history.branch_head(source, &common_leg) {
            Ok(head) if head == rev => out.notes.push(format!(
                "{root}: {} is the head of {common_leg} of {source}: the train's relock on {leg}",
                short(rev)
            )),
            Ok(head) => out.errors.push(format!(
                "{root}: {} is not the head of {common_leg} of {source} ({}), which a train's \
                 relock on {leg} moves it to",
                short(rev),
                short(&head)
            )),
            Err(e) => out.errors.push(format!(
                "{root}: cannot read the head of {common_leg} of {source}: {e}"
            )),
        }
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
    use std::cell::RefCell;

    use serde_json::json;

    use super::*;
    use crate::forge::{CiState, PrInfo};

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
                       "original": {"type": "github", "owner": "binarin", "repo": "swan-lake-common", "ref": "swan-lake-current"},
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

        fn branch_head(&self, source: &Source, branch: &str) -> Result<String, String> {
            self.asked
                .borrow_mut()
                .push(format!("branch_head {source} {branch}"));
            self.tips
                .get(&(source.to_string(), branch.to_string()))
                .cloned()
                .ok_or_else(|| "rate limited".to_string())
        }
    }

    struct Api(BTreeMap<u64, PrState>);

    impl PrReader for Api {
        fn pr(&self, _: &str, n: u64) -> Result<Option<PrInfo>> {
            Ok(self.0.get(&n).map(|state| PrInfo {
                agit: None,
                number: n,
                state: state.clone(),
                head_sha: "h".into(),
                head_ref: "b".into(),
                title: String::new(),
                draft: false,
                base_ref: None,
                head_repo: None,
                merge_base: None,
            }))
        }

        fn commit_status(&self, _: &str, _: &str) -> Result<Option<CiState>> {
            Ok(None)
        }
    }

    fn merged(c: char) -> PrState {
        PrState::Merged {
            merge_commit: rev(c),
        }
    }

    fn entry(repo: &str, mr: u64) -> Entry {
        Entry {
            repo: repo.into(),
            mr,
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
            (
                "github:binarin/swan-lake-common".into(),
                "swan-lake-current".into(),
            ),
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
            "common" | "common-next" => ("binarin", "swan-lake-common", "swan-lake-current"),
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

    /// Like `check`'s: both `original` and `locked` name the repo.
    fn names_repo(node: &Value, repo: &str) -> bool {
        ["/original/repo", "/locked/repo"]
            .iter()
            .all(|p| node.pointer(p).and_then(Value::as_str) == Some(repo))
    }

    /// The rules with `relocked` as what nix locks (HEAD's lock when
    /// `None`: a faithful lock), and what relock was asked.
    struct Case<'a> {
        old: &'a Value,
        new: &'a Value,
        removed: Vec<(&'a str, Entry)>,
        api: Vec<(u64, PrState)>,
        relocked: Option<Value>,
    }

    /// The reference locks and overrides relock was asked for.
    type Asked = Vec<(Value, Vec<(String, String)>)>;

    fn run(c: Case, h: &FakeHistory) -> (Judgement, Asked) {
        run_declared(c, h, &declared)
    }

    fn run_declared(c: Case, h: &FakeHistory, declared: Declared) -> (Judgement, Asked) {
        let removed: BTreeMap<String, Entry> = c
            .removed
            .iter()
            .map(|(p, e)| (p.to_string(), e.clone()))
            .collect();
        let api = Api(c.api.into_iter().collect());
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
            removed: &removed,
            declared,
            api: &api,
            history: h,
            names_repo: &names_repo,
            relock: &relock,
            train_leg: None,
        }
        .judge()
        .unwrap();
        (j, asked.into_inner())
    }

    fn judge(
        old: &Value,
        new: &Value,
        removed: &[(&str, Entry)],
        api: &[(u64, PrState)],
        h: &FakeHistory,
    ) -> Judgement {
        run(
            Case {
                old,
                new,
                removed: removed.to_vec(),
                api: api.to_vec(),
                relocked: None,
            },
            h,
        )
        .0
    }

    fn ok(j: &Judgement) {
        assert!(j.errors.is_empty(), "{:?}", j.errors);
    }

    /// The page of common's MR `n`, which messages give without colour.
    fn url(n: u64) -> String {
        crate::forge::pr_url("swan-lake-common", n)
    }

    fn fails(j: &Judgement, needle: &str) {
        assert!(
            j.errors.iter().any(|e| e.contains(needle)),
            "want {needle:?} in {:?}",
            j.errors
        );
    }

    #[test]
    fn a_landing_moves_the_removed_entries_roots() {
        let old = lock();
        let mut new = lock();
        set_rev(&mut new, "common", 'b');
        let h = history();
        let removed = [("common", entry("swan-lake-common", 24))];
        let j = judge(&old, &new, &removed, &[(24, merged('c'))], &h);
        ok(&j);
        assert!(
            j.notes
                .iter()
                .any(|n| n.contains(&format!("swan-lake-common#24 ({}) lands", url(24)))),
            "{:?}",
            j.notes
        );
        // Merged elsewhere, or not promoted.
        let j = judge(&old, &new, &removed, &[(24, merged('3'))], &h);
        fails(&j, "its merge commit 333333333333 is not in bbbbbbbbbbbb");
        let mut unpromoted = lock();
        set_rev(&mut unpromoted, "common", 'c');
        let mut h2 = history();
        h2.tips.insert(
            (
                "github:binarin/swan-lake-common".into(),
                "swan-lake-current".into(),
            ),
            rev('a'),
        );
        let j = judge(&old, &unpromoted, &removed, &[(24, merged('c'))], &h2);
        fails(
            &j,
            "is not in swan-lake-current of github:binarin/swan-lake-common",
        );
    }

    #[test]
    fn a_landing_must_move_forward() {
        // The merge base is past the merge commit: going back to it is not a
        // landing, even with the entry named somewhere in the branch.
        let mut old = lock();
        set_rev(&mut old, "common", 'b');
        let mut new = lock();
        set_rev(&mut new, "common", 'c');
        let removed = [("common", entry("swan-lake-common", 24))];
        let j = judge(&old, &new, &removed, &[(24, merged('c'))], &history());
        fails(&j, "bbbbbbbbbbbb -> cccccccccccc is not a forward move");
    }

    #[test]
    fn an_abandoned_entry_leaves_its_root_to_a_forward_move() {
        let old = lock();
        let mut new = lock();
        set_rev(&mut new, "common", 'b');
        let h = history();
        for state in [
            vec![(24, PrState::Open)],
            vec![(24, PrState::ClosedUnmerged)],
            vec![],
        ] {
            let removed = [("common", entry("swan-lake-common", 24))];
            let j = judge(&old, &new, &removed, &state, &h);
            ok(&j);
            assert!(
                j.notes
                    .iter()
                    .any(|n| n.contains("not a landing; common must be a forward move")),
                "{:?}",
                j.notes
            );
        }
        // Backwards is still refused.
        let removed = [("common", entry("swan-lake-common", 24))];
        let j = judge(&new, &old, &removed, &[(24, PrState::Open)], &h);
        fails(&j, "is not a forward move");
    }

    #[test]
    fn a_nested_entry_resolves_through_the_parents_new_lock() {
        let old = lock();
        let mut new = lock();
        set_rev(&mut new, "common", 'b');
        set_rev(&mut new, "zwanenzang", 'e');
        let h = history();
        let removed = [("common/zwanenzang", entry("zwanenzang", 7))];
        let j = judge(&old, &new, &removed, &[(7, merged('e'))], &h);
        ok(&j);
        assert!(
            h.asked.borrow().contains(&format!(
                "contains https://forgejo.example/binarin/zwanenzang {} {}",
                short(&rev('e')),
                short(&rev('e'))
            )),
            "{:?}",
            h.asked.borrow()
        );
        let j = judge(&old, &new, &removed, &[(7, merged('3'))], &h);
        fails(
            &j,
            &format!(
                "common/zwanenzang: zwanenzang#7 ({}): its merge commit",
                crate::forge::pr_url("zwanenzang", 7)
            ),
        );
    }

    #[test]
    fn landing_and_forward_moves_mix_per_root() {
        let old = lock();
        let mut new = lock();
        set_rev(&mut new, "common", 'b');
        set_rev(&mut new, "nixpkgs", '2');
        let h = history();
        let removed = [("common", entry("swan-lake-common", 24))];
        let j = judge(&old, &new, &removed, &[(24, merged('c'))], &h);
        ok(&j);
        assert!(
            j.notes
                .iter()
                .any(|n| n.starts_with("nixpkgs: forward move")),
            "{:?}",
            j.notes
        );
        // Without the removed entry, common is a forward move too.
        ok(&judge(&old, &new, &[], &[], &h));
    }

    /// The rules on an MR whose own train leg is `train_leg`.
    fn judge_on(old: &Value, new: &Value, train_leg: Option<&str>, h: &FakeHistory) -> Judgement {
        let api = Api(BTreeMap::new());
        let relock = |_: &Value, _: &[(String, String)]| Ok(new.clone());
        Rules {
            old,
            new,
            removed: &BTreeMap::new(),
            declared: &declared,
            api: &api,
            history: h,
            names_repo: &names_repo,
            relock: &relock,
            train_leg,
        }
        .judge()
        .unwrap()
    }

    #[test]
    fn a_train_leg_relocks_common_to_the_head_of_commons_leg_and_nothing_else_does() {
        // common and the idle common-next at a; common's leg at f, ahead of
        // a, not in swan-lake-current (b).
        let mut old = lock();
        old["nodes"]["root"]["inputs"]["common-next"] = json!("next");
        old["nodes"]["next"] = old["nodes"]["common"].clone();
        let mut new = old.clone();
        set_rev(&mut new, "common", 'f');
        set_rev(&mut new, "next", 'f');
        let mut h = history();
        h.pairs.push((rev('a'), rev('f')));
        let leg = (
            "github:binarin/swan-lake-common".to_string(),
            "swl-train/swan-lake-common".to_string(),
        );
        h.tips.insert(leg.clone(), rev('f'));
        let j = judge_on(&old, &new, Some("swl-train/swan-lake"), &h);
        ok(&j);
        assert!(
            j.notes.iter().any(|n| n
                == "common: ffffffffffff is the head of swl-train/swan-lake-common of \
                    github:binarin/swan-lake-common: the train's relock on swl-train/swan-lake"),
            "{:?}",
            j.notes
        );
        assert!(
            j.notes
                .iter()
                .any(|n| n.starts_with("common-next: ffffffffffff is the head of ")),
            "{:?}",
            j.notes
        );
        // Not on this repo's own leg (check::own_train_leg): the rev must be
        // in swan-lake-current.
        fails(
            &judge_on(&old, &new, None, &h),
            "common: ffffffffffff is not in swan-lake-current of github:binarin/swan-lake-common",
        );
        // A running experiment (common-next locked elsewhere than common)
        // keeps its own rule on the leg too.
        let mut running = old.clone();
        set_rev(&mut running, "next", 'c');
        h.pairs.push((rev('c'), rev('f')));
        let j = judge_on(&running, &new, Some("swl-train/swan-lake"), &h);
        assert!(
            j.notes
                .iter()
                .any(|n| n.starts_with("common: ffffffffffff is the head of ")),
            "{:?}",
            j.notes
        );
        fails(
            &j,
            "common-next: ffffffffffff is not in swan-lake-current of \
             github:binarin/swan-lake-common",
        );
        // Another rev than the head of common's leg.
        h.tips.insert(leg, rev('b'));
        fails(
            &judge_on(&old, &new, Some("swl-train/swan-lake"), &h),
            "common: ffffffffffff is not the head of swl-train/swan-lake-common of \
             github:binarin/swan-lake-common (bbbbbbbbbbbb), which a train's relock on \
             swl-train/swan-lake moves it to",
        );
        // Backwards stays refused; other inputs keep their own rule.
        let back = judge_on(&new, &old, Some("swl-train/swan-lake"), &h);
        fails(
            &back,
            "common: ffffffffffff -> aaaaaaaaaaaa is not a forward move",
        );
        let mut nixpkgs = lock();
        set_rev(&mut nixpkgs, "nixpkgs", '2');
        let mut h2 = history();
        h2.tips.insert(
            ("github:NixOS/nixpkgs".into(), "nixos-unstable".into()),
            rev('1'),
        );
        fails(
            &judge_on(&lock(), &nixpkgs, Some("swl-train/swan-lake"), &h2),
            "is not in nixos-unstable of github:NixOS/nixpkgs",
        );
    }

    #[test]
    fn commons_leg_relocks_zwanenzang_to_the_head_of_its_leg_and_no_other_leg_does() {
        // Common's own lock: zwanenzang on git at d, its leg at e, ahead of
        // d and not in its default branch.
        let old = json!({"version": 7, "root": "root", "nodes": {
            "root": {"inputs": {"zwanenzang": "zwanenzang"}},
            "zwanenzang": {"locked": {"type": "github", "owner": "binarin", "repo": "zwanenzang",
                                      "rev": rev('d'), "narHash": HASH},
                           "original": {"type": "github", "owner": "binarin", "repo": "zwanenzang"}},
        }});
        let mut new = old.clone();
        set_rev(&mut new, "zwanenzang", 'e');
        let declared = |name: &str, _new: bool| -> Result<Option<Declaration>, String> {
            assert_eq!(name, "zwanenzang");
            let url = json!({"type": "github", "owner": "binarin", "repo": "zwanenzang"});
            Ok(Some(Declaration {
                branch: None,
                changed: false,
                idle: false,
                plain_original: Some(url.clone()),
                url_attrs: Some(url),
            }))
        };
        let mut h = history();
        h.pairs.push((rev('d'), rev('e')));
        let source = "github:binarin/zwanenzang".to_string();
        h.tips.insert(
            (source.clone(), "swl-train/zwanenzang".to_string()),
            rev('e'),
        );
        let api = Api(BTreeMap::new());
        let relock = |_: &Value, _: &[(String, String)]| Ok(new.clone());
        let judge = |leg: Option<&str>, h: &FakeHistory| {
            Rules {
                old: &old,
                new: &new,
                removed: &BTreeMap::new(),
                declared: &declared,
                api: &api,
                history: h,
                names_repo: &names_repo,
                relock: &relock,
                train_leg: leg,
            }
            .judge()
            .unwrap()
        };
        let j = judge(Some("swl-train/swan-lake-common"), &h);
        ok(&j);
        assert!(
            j.notes.iter().any(|n| n
                == "zwanenzang: eeeeeeeeeeee is the head of swl-train/zwanenzang of \
                    github:binarin/zwanenzang: the train's relock on swl-train/swan-lake-common"),
            "{:?}",
            j.notes
        );
        // Another repo's leg, or no leg: the rev must be in the default
        // branch, whose head is d.
        let not_in = "zwanenzang: eeeeeeeeeeee is not in the default branch of \
                      github:binarin/zwanenzang";
        h.tips
            .insert((source.clone(), "HEAD".to_string()), rev('d'));
        for leg in [Some("swl-train/swan-lake"), None] {
            fails(&judge(leg, &h), not_in);
        }
        // On common's leg, another rev than the head of zwanenzang's leg
        // keeps rule (ii).
        h.tips
            .insert((source, "swl-train/zwanenzang".to_string()), rev('b'));
        fails(&judge(Some("swl-train/swan-lake-common"), &h), not_in);
    }

    #[test]
    fn a_train_leg_relocks_a_running_experiment_to_the_head_of_its_leg() {
        // common at a; common-next runs the experiment sl-1-exp at c, whose
        // leg in the train is at e, a merge ahead of c not on sl-1-exp yet.
        let mut old = lock();
        old["nodes"]["root"]["inputs"]["common-next"] = json!("next");
        old["nodes"]["next"] = old["nodes"]["common"].clone();
        old["nodes"]["next"]["original"]["ref"] = json!("sl-1-exp");
        set_rev(&mut old, "next", 'c');
        let mut new = old.clone();
        set_rev(&mut new, "next", 'e');
        let mut h = history();
        h.pairs.push((rev('c'), rev('e')));
        let common = "github:binarin/swan-lake-common".to_string();
        h.tips.insert((common.clone(), "sl-1-exp".into()), rev('c'));
        let leg = (common, "swl-train-next/sl-1-exp".to_string());
        h.tips.insert(leg.clone(), rev('e'));
        let declared = |name: &str, new: bool| match name {
            "common-next" => Ok(Some(Declaration {
                branch: Some("sl-1-exp".into()),
                changed: false,
                idle: false,
                plain_original: None,
                url_attrs: None,
            })),
            other => declared(other, new),
        };
        let judge = |train_leg: Option<&str>, h: &FakeHistory| {
            let api = Api(BTreeMap::new());
            let relock = |_: &Value, _: &[(String, String)]| Ok(new.clone());
            Rules {
                old: &old,
                new: &new,
                removed: &BTreeMap::new(),
                declared: &declared,
                api: &api,
                history: h,
                names_repo: &names_repo,
                relock: &relock,
                train_leg,
            }
            .judge()
            .unwrap()
        };
        let j = judge(Some("swl-train/swan-lake"), &h);
        ok(&j);
        assert!(
            j.notes.iter().any(|n| n
                == "common-next: eeeeeeeeeeee is the head of swl-train-next/sl-1-exp of \
                    github:binarin/swan-lake-common: the train's relock on swl-train/swan-lake, \
                    sl-1-exp level with common"),
            "{:?}",
            j.notes
        );
        // Off this repo's own leg the rev must be in the experiment's branch.
        fails(
            &judge(None, &h),
            "common-next: eeeeeeeeeeee is not in sl-1-exp of github:binarin/swan-lake-common",
        );
        // Another rev than its leg's head: judged as a forward move alone.
        h.tips.insert(leg, rev('c'));
        fails(
            &judge(Some("swl-train/swan-lake"), &h),
            "common-next: eeeeeeeeeeee is not in sl-1-exp of github:binarin/swan-lake-common",
        );
    }

    #[test]
    fn forward_moves_only() {
        let old = lock();
        let h = history();
        // Backwards and diverged are refused.
        let mut back = lock();
        set_rev(&mut back, "common", 'b');
        let j = judge(&back, &old, &[], &[], &h);
        fails(
            &j,
            "common: bbbbbbbbbbbb -> aaaaaaaaaaaa is not a forward move",
        );
        let mut diverged = lock();
        set_rev(&mut diverged, "nixpkgs", '3');
        let j = judge(&old, &diverged, &[], &[], &h);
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
            &judge(&old, &fwd, &[], &[], &h2),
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
        fails(
            &judge(&old, &host, &[], &[], &h),
            "nixpkgs: its locked source",
        );
        let mut fork = moved();
        fork["nodes"]["nixpkgs"]["locked"]["owner"] = json!("evil");
        fails(
            &judge(&old, &fork, &[], &[], &h),
            "nixpkgs: its locked source",
        );
        let mut original = moved();
        original["nodes"]["nixpkgs"]["original"]["ref"] = json!("nixos-24.05");
        fails(
            &judge(&old, &original, &[], &[], &h),
            "nixpkgs: its original changed",
        );
        let mut not_flake = moved();
        not_flake["nodes"]["nixpkgs"]["flake"] = json!(false);
        fails(
            &judge(&old, &not_flake, &[], &[], &h),
            "its flake attribute",
        );
        // The metadata nix writes for a rev may change.
        let mut meta = moved();
        meta["nodes"]["nixpkgs"]["locked"]["lastModified"] = json!(1);
        meta["nodes"]["nixpkgs"]["locked"]["narHash"] = json!("sha256-B");
        ok(&judge(&old, &meta, &[], &[], &h));
        // A rev that is not a full revision is refused before any fetch.
        let mut short_rev = lock();
        short_rev["nodes"]["nixpkgs"]["locked"]["rev"] = json!("--upload-pack=x");
        fails(
            &judge(&old, &short_rev, &[], &[], &h),
            "is not a full revision",
        );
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
            removed: vec![],
            api: vec![],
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
        // A narHash under common, as in the owner's repro.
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
                removed: vec![],
                api: vec![],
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
        let api = Api(BTreeMap::new());
        let relock = |_: &Value, _: &[(String, String)]| Ok(new.clone());
        let j = Rules {
            old: &old,
            new: &new,
            removed: &BTreeMap::new(),
            declared: &changed,
            api: &api,
            history: &history(),
            names_repo: &names_repo,
            relock: &relock,
            train_leg: None,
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
        let removed: BTreeMap<String, Entry> =
            [("common-next".to_string(), entry("swan-lake-common", 24))].into();
        let api = Api([(24, merged('c'))].into());
        let relock = |_: &Value, _: &[(String, String)]| Ok(new.clone());
        let j = Rules {
            old: &old,
            new: &new,
            removed: &removed,
            declared: &declared,
            api: &api,
            history: &history(),
            names_repo: &names_repo,
            relock: &relock,
            train_leg: None,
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
        let j = judge(&old, &new, &[], &[], &history());
        fails(
            &j,
            "cannot determine whether 111111111111 -> 999999999999 is a forward move: offline",
        );
        let mut new = lock();
        set_rev(&mut new, "nixpkgs", '2');
        let mut h = history();
        h.tips.clear();
        fails(
            &judge(&old, &new, &[], &[], &h),
            "cannot determine whether 222222222222 is in nixos-unstable",
        );
    }

    #[test]
    fn inputs_added_or_removed_are_refused() {
        let old = lock();
        let h = history();
        let mut added = lock();
        added["nodes"]["root"]["inputs"]["extra"] = json!("nixpkgs");
        fails(
            &judge(&old, &added, &[], &[], &h),
            "extra: the root input was added",
        );
        let mut removed = lock();
        removed["nodes"]["root"]["inputs"]
            .as_object_mut()
            .unwrap()
            .remove("nixpkgs");
        removed["nodes"].as_object_mut().unwrap().remove("nixpkgs");
        fails(
            &judge(&old, &removed, &[], &[], &h),
            "nixpkgs: the root input was removed",
        );
        // A landing may add the input its entry names, of that repo.
        let mut landed = lock();
        landed["nodes"]["root"]["inputs"]["common-next"] = json!("next");
        landed["nodes"]["next"] = landed["nodes"]["common"].clone();
        landed["nodes"]["next"]["locked"]["rev"] = json!(rev('b'));
        let removed = [("common-next", entry("swan-lake-common", 24))];
        ok(&judge(&old, &landed, &removed, &[(24, merged('c'))], &h));
        // Locked elsewhere, though its original is the repo.
        let mut elsewhere = landed.clone();
        elsewhere["nodes"]["next"]["locked"]["repo"] = json!("evil");
        fails(
            &judge(&old, &elsewhere, &removed, &[(24, merged('c'))], &h),
            "common-next: the new input is not the repo",
        );
        let other = [("common-next", entry("zwanenzang", 24))];
        fails(
            &judge(&old, &landed, &other, &[(24, merged('c'))], &h),
            "common-next: the new input is not the repo \"zwanenzang\"",
        );
        // Not landed: an experiment input added as a retarget (rule (iii)).
        ok(&judge(&old, &landed, &removed, &[(24, PrState::Open)], &h));
    }

    #[test]
    fn other_churn_and_formatting_are_refused() {
        let old = lock();
        let h = history();
        fails(&judge(&old, &old, &[], &[], &h), "only in its formatting");
        let mut stray = lock();
        stray["nodes"]["stray"] = json!({"locked": {"rev": "s"}});
        fails(
            &judge(&old, &stray, &[], &[], &h),
            "without moving a root input",
        );
        // A follows path that changes is neither rule.
        let mut follows = lock();
        follows["nodes"]["root"]["inputs"]["zw"] = json!(["nixpkgs"]);
        fails(
            &judge(&old, &follows, &[], &[], &h),
            "zw: its follows changed",
        );
        // A shared node moved under common, which keeps its rev.
        let mut shared = lock();
        set_rev(&mut shared, "zwanenzang", 'e');
        fails(&judge(&old, &shared, &[], &[], &h), "same revision changed");
    }

    #[test]
    fn a_removed_entry_with_an_unchanged_input_is_a_note() {
        let old = lock();
        let mut new = lock();
        set_rev(&mut new, "nixpkgs", '2');
        let removed = [("common", entry("swan-lake-common", 24))];
        let j = judge(&old, &new, &removed, &[], &history());
        ok(&j);
        assert!(
            j.notes.iter().any(|n| n.contains("the input is unchanged")),
            "{:?}",
            j.notes
        );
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
        let case = Case {
            old,
            new,
            removed: vec![],
            api: vec![],
            relocked,
        };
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
        // The idle slot: swan-lake-current at common's rev.
        let old = with_next(
            lock(),
            "common-next",
            &common_at("swan-lake-current"),
            'a',
            '4',
        );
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
        // common moves a -> b, the promoted rev; common-next back to
        // swan-lake-current at b.
        let mut new = with_next(
            lock(),
            "common-next",
            &common_at("swan-lake-current"),
            'b',
            '4',
        );
        set_rev(&mut new, "common", 'b');
        let targets = [("common-next", common_at("swan-lake-current"))];
        let (j, asked) = judge_retarget(&old, &new, &targets, &h, None);
        ok(&j);
        for note in [
            "common: forward move",
            "common-next: retargeted to swan-lake-current of github:binarin/swan-lake-common",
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
        let old = with_next(
            lock(),
            "common-next",
            &common_at("swan-lake-current"),
            'a',
            '4',
        );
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
            removed: vec![],
            api: vec![],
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
        let old = with_next(
            lock(),
            "common-nextish",
            &common_at("swan-lake-current"),
            'a',
            '4',
        );
        let new = with_next(lock(), "common-nextish", &target, 'f', '5');
        let (j, _) = judge_retarget(&old, &new, &[("common-nextish", target.clone())], &h, None);
        fails(&j, "common-nextish: its original changed in flake.lock");
        // Added: only through a landing.
        let new = with_next(lock(), "common-nextish", &target, 'f', '5');
        let (j, _) = judge_retarget(&lock(), &new, &[("common-nextish", target)], &h, None);
        fails(&j, "common-nextish: the root input was added");
    }

    #[test]
    fn a_retarget_moves_nothing_else() {
        let h = experiment_history();
        let old = with_next(
            lock(),
            "common-next",
            &common_at("swan-lake-current"),
            'a',
            '4',
        );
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
            let current = with_next(lock(), name, &common_at("swan-lake-current"), 'a', '4');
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
        let current = with_next(
            lock(),
            "common-next",
            &common_at("swan-lake-current"),
            'a',
            '4',
        );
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
            removed: vec![],
            api: vec![],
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

    /// Review: a lock-only change to an experiment input, its declaration
    /// kept, is not a retarget.
    #[test]
    fn an_experiment_input_is_retargeted_only_with_its_declaration() {
        let h = experiment_history();
        let old = with_next(
            lock(),
            "common-next",
            &common_at("swan-lake-current"),
            'a',
            '4',
        );
        let new = with_next(lock(), "common-next", &common_at("sl-0106-x"), 'f', '5');
        // The fixture declares common-next at swan-lake-current, unchanged.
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

    #[test]
    fn a_landing_under_a_retargeted_input_is_in_its_new_rev() {
        let h = experiment_history();
        let old = with_next(
            lock(),
            "common-next",
            &common_at("swan-lake-current"),
            'a',
            '4',
        );
        let target = common_at("sl-0106-x");
        let new = with_next(lock(), "common-next", &target, 'f', '5');
        let targets = [("common-next", target)];
        let declared = retargeted(&targets);
        let landing = |merge_commit: char| Case {
            removed: vec![("common-next", entry("swan-lake-common", 24))],
            api: vec![(24, merged(merge_commit))],
            ..case(&old, &new)
        };
        let (j, _) = run_declared(landing('a'), &h, &declared);
        ok(&j);
        assert!(
            j.notes
                .iter()
                .any(|n| n.contains(&format!("swan-lake-common#24 ({}) lands", url(24)))),
            "{:?}",
            j.notes
        );
        fails(
            &run_declared(landing('3'), &h, &declared).0,
            &format!(
                "common-next: swan-lake-common#24 ({}): its merge commit 333333333333 is not in \
                 ffffffffffff",
                url(24)
            ),
        );
    }

    /// The experiment branch deleted, or GitHub not answering.
    #[test]
    fn a_retarget_whose_branch_cannot_be_asked_fails() {
        let h = experiment_history();
        let old = with_next(
            lock(),
            "common-next",
            &common_at("swan-lake-current"),
            'a',
            '4',
        );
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
        // A swl.toml entry under it goes with it.
        let without = lock();
        let entry_gone = Case {
            removed: vec![("common-next-x", entry("swan-lake-common", 24))],
            ..case(&old, &without)
        };
        let (j, _) = run_declared(entry_gone, &h, &undeclared_next);
        ok(&j);
        assert!(
            j.notes.iter().any(|n| *n
                == format!(
                    "common-next-x: the swl.toml entry swan-lake-common#24 ({}) was removed with \
                     its input",
                    url(24)
                )),
            "{:?}",
            j.notes
        );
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
        let idle = with_next(
            lock(),
            "common-next",
            &common_at("swan-lake-current"),
            'a',
            '4',
        );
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
            removed: vec![],
            api: vec![],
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
