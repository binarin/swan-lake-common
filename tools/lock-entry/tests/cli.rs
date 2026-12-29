//! The commands on throwaway git repositories. The expected entries are put
//! together here from git's and Nix's own output, not with the tool.

use std::{
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::{Value, json};

const HASH: &str = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

fn run(command: &mut Command) -> String {
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    run(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.org"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null"))
}

/// An input that is not ours.
fn other(rev: &str) -> Value {
    json!({
        "locked": { "lastModified": 1, "narHash": HASH, "rev": rev, "type": "tarball", "url": "https://example.org" },
        "original": { "type": "tarball", "url": "https://example.org" },
    })
}

fn lock(nodes: Value) -> Value {
    json!({ "nodes": nodes, "root": "root", "version": 7 })
}

/// The forge's repositories: `org/shared.git`, with commits on master and on
/// two experiments.
struct Forge {
    dir: tempfile::TempDir,
    /// Commits of master, the last being its tip.
    master: Vec<String>,
    /// A commit of a merge request, which is not on master.
    proposed: String,
    /// Two commits of `experiment/x`.
    experiment: Vec<String>,
}

impl Forge {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("org/shared.git");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "master"]);
        let mut forge = Forge {
            dir,
            master: vec![],
            proposed: String::new(),
            experiment: vec![],
        };
        for n in 0..3 {
            let rev = forge.commit(n);
            forge.master.push(rev);
        }
        git(&repo, &["switch", "-qc", "proposed", "HEAD~1"]);
        forge.proposed = forge.commit(10);
        git(&repo, &["switch", "-qc", "experiment/x", "master"]);
        forge.experiment = vec![forge.commit(20), forge.commit(21)];
        git(&repo, &["switch", "-q", "master"]);
        forge
    }

    fn repo(&self) -> PathBuf {
        self.dir.path().join("org/shared.git")
    }

    /// Commits a flake whose nested inputs are at version `n`.
    fn commit(&self, n: u32) -> String {
        let mut dep = other("dep");
        dep["inputs"] = json!({ "pkgs": ["pkgs"] });
        self.commit_lock(
            n,
            lock(json!({
                "root": { "inputs": { "dep": "dep", "pkgs": "pkgs" } },
                "dep": dep, "pkgs": other(&format!("pkgs{n}")),
            })),
        )
    }

    fn commit_lock(&self, n: u32, lock: Value) -> String {
        let repo = self.repo();
        fs::write(repo.join("flake.lock"), lock.to_string()).unwrap();
        git(&repo, &["add", "-A"]);
        let date = format!("{} +0100", 1_700_000_000 + n);
        run(Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.org"])
            .args(["commit", "-qm", "change"])
            .env("GIT_COMMITTER_DATE", date));
        git(&repo, &["rev-parse", "HEAD"])
    }

    /// The node of the input `name` at `rev`, and the nodes below it.
    fn entry(&self, name: &str, declared: Option<&str>, rev: &str) -> (Value, Value, Value) {
        let repo = self.repo();
        let own: Value =
            serde_json::from_str(&git(&repo, &["show", &format!("{rev}:flake.lock")])).unwrap();
        let mut dep = own["nodes"]["dep"].clone();
        dep["inputs"] = json!({ "pkgs": [name, "pkgs"] });
        let mut original = json!({ "type": "github", "owner": "org", "repo": "shared" });
        if let Some(declared) = declared {
            original["ref"] = json!(declared);
        }
        let time: i64 = git(&repo, &["log", "-1", "--format=%ct", rev])
            .parse()
            .unwrap();
        let node = json!({
            "inputs": { "dep": format!("{name}-dep"), "pkgs": format!("{name}-pkgs") },
            "locked": {
                "type": "github", "owner": "org", "repo": "shared", "rev": rev,
                "lastModified": time, "narHash": self.nix_hash(rev),
            },
            "original": original,
        });
        (node, dep, own["nodes"]["pkgs"].clone())
    }

    fn nix_hash(&self, rev: &str) -> String {
        let out = tempfile::tempdir().unwrap();
        run(Command::new("sh")
            .args(["-c", r#"git -C "$1" archive "$2" | tar -x -C "$3""#, "sh"])
            .arg(self.repo())
            .arg(rev)
            .arg(out.path()));
        run(Command::new("nix-hash")
            .args(["--type", "sha256", "--sri"])
            .arg(out.path()))
    }

    /// A consumer's lock with the input `shared` at `rev`, and another input.
    fn consumer(&self, rev: &str) -> Value {
        let mut l = lock(json!({ "root": { "inputs": { "tool": "tool" } }, "tool": other("t1") }));
        self.set(&mut l, "shared", Some("master"), rev);
        l
    }

    fn set(&self, lock: &mut Value, name: &str, declared: Option<&str>, rev: &str) {
        let (node, dep, pkgs) = self.entry(name, declared, rev);
        let nodes = &mut lock["nodes"];
        nodes["root"]["inputs"][name] = json!(name);
        nodes[name] = node;
        nodes[format!("{name}-dep")] = dep;
        nodes[format!("{name}-pkgs")] = pkgs;
    }

    fn driver(&self) -> Vec<String> {
        let repositories = self.dir.path().to_str().unwrap();
        ["merge", "--repositories", repositories]
            .into_iter()
            .chain(["--ours", "shared=org/shared"])
            .chain(["--ours", "shared-next=org/shared"])
            .map(String::from)
            .collect()
    }

    /// Runs the driver; the merged lock, or its message on a conflict.
    fn merge(&self, base: &Value, a: &Value, b: &Value) -> Result<Value, String> {
        self.merge_text([base, a, b].map(pretty))
            .map(|text| serde_json::from_str(&text).unwrap())
    }

    fn merge_text(&self, [base, a, b]: [String; 3]) -> Result<String, String> {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [("o", &base), ("a", &a), ("b", &b)] {
            fs::write(dir.path().join(name), text).unwrap();
        }
        let out = Command::new(env!("CARGO_BIN_EXE_lock-entry"))
            .args(self.driver())
            .args(["o", "a", "b"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let text = fs::read_to_string(dir.path().join("a")).unwrap();
        if out.status.success() {
            return Ok(text);
        }
        assert_eq!(out.status.code(), Some(1), "git takes 1 as a conflict");
        assert!(text.contains("<<<<<<< ours"), "no conflict left: {text}");
        Err(message(&out))
    }
}

fn message(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn pretty(lock: &Value) -> String {
    serde_json::to_string_pretty(lock).unwrap() + "\n"
}

/// The lock without its node keys.
fn graph(lock: &Value) -> Value {
    fn expand(lock: &Value, key: &str) -> Value {
        let mut node = lock["nodes"][key].clone();
        if let Some(inputs) = node.get_mut("inputs").and_then(Value::as_object_mut) {
            for edge in inputs.values_mut() {
                if let Some(key) = edge.as_str() {
                    *edge = expand(lock, key);
                }
            }
        }
        node
    }
    expand(lock, lock["root"].as_str().unwrap())
}

#[track_caller]
fn merged(result: Result<Value, String>, expected: &Value) {
    assert_eq!(graph(&result.unwrap()), graph(expected));
}

#[track_caller]
fn conflict(result: Result<Value, String>, reason: &str) {
    let message = result.unwrap_err();
    assert!(message.contains(reason), "{message}");
}

#[test]
fn both_sides_moved_ours() {
    let f = Forge::new();
    let base = f.consumer(&f.master[0]);
    let mut a = f.consumer(&f.master[1]);
    // The other input moves on one side, which does not disturb.
    a["nodes"]["tool"] = other("t2");
    let mut expected = f.consumer(&f.master[2]);
    expected["nodes"]["tool"] = other("t2");
    // Whether the merge request's commit has landed does not matter.
    for b in [&f.proposed, &f.master[1], &f.master[2]] {
        merged(f.merge(&base, &a, &f.consumer(b)), &expected);
        merged(f.merge(&base, &f.consumer(b), &a), &expected);
    }
}

#[test]
fn one_side_moved_ours() {
    let f = Forge::new();
    let base = f.consumer(&f.master[0]);
    let mut a = base.clone();
    a["nodes"]["tool"] = other("t2");
    let mut expected = f.consumer(&f.proposed);
    expected["nodes"]["tool"] = other("t2");
    merged(f.merge(&base, &a, &f.consumer(&f.proposed)), &expected);
    merged(f.merge(&base, &f.consumer(&f.proposed), &a), &expected);
}

#[test]
fn changed_entries_have_to_be_what_their_commit_gives() {
    let f = Forge::new();
    let base = f.consumer(&f.master[0]);
    for a in [base.clone(), f.consumer(&f.master[1])] {
        let with = |path: &str, value: Value| {
            let mut b = f.consumer(&f.proposed);
            *b.pointer_mut(path).unwrap() = value;
            f.merge(&base, &a, &b)
        };
        conflict(with("/nodes/shared/locked/narHash", json!(HASH)), "differ");
        conflict(
            with("/nodes/shared/locked/lastModified", json!(5)),
            "differ",
        );
        conflict(with("/nodes/shared/locked/owner", json!("evil")), "differ");
        conflict(
            with("/nodes/shared-pkgs/locked/rev", json!("evil")),
            "differ",
        );
        let unknown = "0123456789".repeat(4);
        conflict(
            with("/nodes/shared/locked/rev", json!(unknown)),
            "is not in",
        );
        for bad in ["--output=/tmp/x", "master", "../../x", ""] {
            let result = with("/nodes/shared/locked/rev", json!(bad));
            conflict(result, "not a commit ID");
        }
        let tree = git(&f.repo(), &["rev-parse", "HEAD^{tree}"]);
        conflict(
            with("/nodes/shared/locked/rev", json!(tree)),
            "not a commit",
        );
    }
}

#[test]
fn other_inputs() {
    let f = Forge::new();
    let base = f.consumer(&f.master[0]);
    let tool = |rev: &str| {
        let mut l = base.clone();
        l["nodes"]["tool"] = other(rev);
        l
    };
    merged(f.merge(&base, &tool("t2"), &tool("t2")), &tool("t2"));
    conflict(f.merge(&base, &tool("t2"), &tool("t3")), "\"tool\"");

    let mut declared = base.clone();
    declared["nodes"]["tool"]["original"]["url"] = json!("https://example.org/new");
    merged(f.merge(&base, &declared, &base), &declared);
    conflict(f.merge(&base, &declared, &tool("t2")), "\"tool\"");

    let mut removed = base.clone();
    removed["nodes"]["root"]["inputs"] = json!({ "shared": "shared" });
    removed["nodes"].as_object_mut().unwrap().remove("tool");
    merged(f.merge(&base, &removed, &base), &removed);
    conflict(f.merge(&base, &removed, &tool("t2")), "\"tool\"");

    // One side drops an input that the other makes something follow.
    let mut follows = base.clone();
    follows["nodes"]["root"]["inputs"]["alias"] = json!(["tool"]);
    conflict(f.merge(&base, &removed, &follows), "leads to no input");
}

#[test]
fn ours_on_one_side_only() {
    let f = Forge::new();
    let with = f.consumer(&f.master[0]);
    let without = lock(json!({ "root": { "inputs": { "tool": "tool" } }, "tool": other("t1") }));
    for base in [&with, &without] {
        conflict(f.merge(base, &with, &without), "only one side");
        conflict(f.merge(base, &without, &with), "only one side");
    }
    // Only the merge base has it: not a file for the text merge.
    let mut a = without.clone();
    a["nodes"]["tool"] = other("t2");
    merged(f.merge(&with, &without, &without), &without);
    merged(f.merge(&with, &a, &without), &a);
    // Added on both sides.
    let b = f.consumer(&f.proposed);
    merged(f.merge(&without, &with, &b), &f.consumer(&f.master[2]));
    let empty = [String::new(), pretty(&with), pretty(&b)];
    let result = f.merge_text(empty).unwrap();
    merged(
        Ok(serde_json::from_str(&result).unwrap()),
        &f.consumer(&f.master[2]),
    );
}

#[test]
fn declarations_of_ours() {
    let f = Forge::new();
    let at = |declared: Option<&str>, rev: &str| {
        let mut l = f.consumer(rev);
        f.set(&mut l, "shared", declared, rev);
        l
    };
    let base = at(Some("old"), &f.master[0]);
    // One side declares master, the other only moves the lock.
    merged(
        f.merge(
            &base,
            &at(Some("master"), &f.master[1]),
            &at(Some("old"), &f.proposed),
        ),
        &at(Some("master"), &f.master[2]),
    );
    merged(
        f.merge(&base, &at(None, &f.master[1]), &at(None, &f.proposed)),
        &at(None, &f.master[2]),
    );
    conflict(
        f.merge(
            &base,
            &at(None, &f.master[1]),
            &at(Some("master"), &f.master[1]),
        ),
        "declaration",
    );
    // Not a branch that the driver may pick.
    for branch in ["old", "proposed", "experiment/", "../x", "refs/pull/1/head"] {
        let base = at(Some(branch), &f.master[0]);
        let (a, b) = (
            at(Some(branch), &f.master[1]),
            at(Some(branch), &f.proposed),
        );
        conflict(f.merge(&base, &a, &b), "neither master nor an experiment");
    }
    conflict(
        f.merge(
            &base,
            &at(Some("experiment/no"), &f.master[1]),
            &at(Some("experiment/no"), &f.proposed),
        ),
        "no branch",
    );
    // Another repository under our name.
    let mut evil = f.consumer(&f.master[1]);
    evil["nodes"]["shared"]["original"]["repo"] = json!("evil");
    evil["nodes"]["shared"]["locked"]["repo"] = json!("evil");
    let base = f.consumer(&f.master[0]);
    conflict(f.merge(&base, &base, &evil), "another repository");
}

#[test]
fn experiments() {
    let f = Forge::new();
    let base = f.consumer(&f.master[0]);
    let mut idle = base.clone();
    idle["nodes"]["root"]["inputs"]["shared-next"] = json!(["shared"]);
    let running = |rev: &str| {
        let mut l = base.clone();
        f.set(&mut l, "shared-next", Some("experiment/x"), rev);
        l
    };
    let [first, last] = [&f.experiment[0], &f.experiment[1]];
    let start = running(&f.master[1]);
    merged(
        f.merge(&start, &running(first), &running(&f.master[2])),
        &running(last),
    );
    // Started on one side while the other moves the main input.
    let mut a = f.consumer(&f.master[1]);
    a["nodes"]["root"]["inputs"]["shared-next"] = json!(["shared"]);
    let mut expected = running(first);
    f.set(&mut expected, "shared", Some("master"), &f.master[1]);
    merged(f.merge(&idle, &a, &running(first)), &expected);
    merged(f.merge(&idle, &idle, &idle), &idle);
    // Finished on one side, moved on the other.
    conflict(f.merge(&start, &idle, &running(first)), "\"shared-next\"");
}

#[test]
fn inputs_that_follow_the_consumers() {
    let f = Forge::new();
    let own = |rev: &str| {
        let mut l = f.consumer(rev);
        l["nodes"]["shared"]["inputs"]["pkgs"] = json!(["tool"]);
        l["nodes"].as_object_mut().unwrap().remove("shared-pkgs");
        l
    };
    let [old, new, tip] = [&f.master[0], &f.master[1], &f.master[2]];
    merged(f.merge(&own(old), &own(new), &own(&f.proposed)), &own(tip));
    merged(f.merge(&own(old), &own(old), &own(new)), &own(new));
    // Declared on one side while the other moves the lock.
    let (base, b) = (f.consumer(old), f.consumer(&f.proposed));
    merged(f.merge(&base, &own(new), &b), &own(tip));

    // One that leads back into the entry is not recognised, so not dropped.
    let mut inner = f.consumer(new);
    inner["nodes"]["shared-dep"]["inputs"]["pkgs"] = json!(["shared", "dep"]);
    conflict(f.merge(&base, &inner, &b), "differ");
}

#[test]
fn the_tip_lacks_an_input_that_is_followed() {
    let f = Forge::new();
    let follows = |rev: &str| {
        let mut l = f.consumer(rev);
        l["nodes"]["root"]["inputs"]["pkgs"] = json!(["shared", "pkgs"]);
        l
    };
    let versions = [&f.master[0], &f.master[1], &f.proposed].map(|rev| follows(rev));
    f.commit_lock(5, lock(json!({ "root": {} })));
    let [base, a, b] = &versions;
    conflict(f.merge(base, a, b), "leads to no input");
}

#[test]
fn locks_without_ours_are_merged_as_text() {
    let f = Forge::new();
    let text = |first: &str, last: &str| {
        let inputs = json!({ "a": "a", "b": "b", "c": "c" });
        pretty(&lock(json!({
            "root": { "inputs": inputs },
            "a": other(first), "b": other("same"), "c": other(last),
        })))
    };
    let base = text("1", "1");
    let result = f.merge_text([base.clone(), text("2", "1"), text("1", "2")]);
    assert_eq!(result.unwrap(), text("2", "2"));
    let result = f.merge_text([base.clone(), text("2", "1"), text("3", "1")]);
    assert!(result.unwrap_err().contains("text merge"));

    // Ours under another name: the text merge would be clean.
    let renamed = |first: &str, last: &str| {
        text(first, last).replacen(
            "https://example.org\"",
            "x\", \"owner\": \"Org\", \"repo\": \"shared\"",
            1,
        )
    };
    let result = f.merge_text([renamed("1", "1"), renamed("2", "1"), renamed("1", "2")]);
    assert!(result.unwrap_err().contains("\"a\""));
}

#[test]
fn malformed_versions_are_conflicts() {
    let f = Forge::new();
    let good = pretty(&f.consumer(&f.master[0]));
    let mut cycle = f.consumer(&f.master[0]);
    cycle["nodes"]["shared-pkgs"]["inputs"] = json!({ "x": "shared" });
    let mut follows = f.consumer(&f.master[0]);
    follows["nodes"]["root"]["inputs"]["x"] = json!(["x"]);
    let mut version = f.consumer(&f.master[0]);
    version["version"] = json!(8);
    for bad in [
        String::new(),
        "{".into(),
        "[]".into(),
        "[".repeat(1 << 20),
        " ".repeat(5 << 20),
        good.replace("\"shared-dep\",", "\"nowhere\","),
        pretty(&cycle),
        pretty(&version),
    ] {
        f.merge_text([good.clone(), good.clone(), bad.clone()])
            .unwrap_err();
        f.merge_text([good.clone(), bad.clone(), good.clone()])
            .unwrap_err();
        if !bad.is_empty() {
            f.merge_text([bad, good.clone(), good.clone()]).unwrap_err();
        }
    }
    conflict(
        f.merge(
            &f.consumer(&f.master[0]),
            &follows,
            &f.consumer(&f.master[0]),
        ),
        "cyclic",
    );
}

/// Two merges of the same two branches, each resolved by hand, have two merge
/// bases, which git merges first. A conflict there must not become a base
/// that makes the final merge look clean.
#[test]
fn git_runs_it_also_for_merge_bases() {
    let f = Forge::new();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "a"]);
    let quoted: Vec<String> = [env!("CARGO_BIN_EXE_lock-entry").to_string()]
        .into_iter()
        .chain(f.driver())
        .map(|arg| format!("'{arg}'"))
        .collect();
    let driver = quoted.join(" ") + " %O %A %B";
    git(repo, &["config", "merge.flakelock.driver", &driver]);
    fs::write(
        repo.join(".git/info/attributes"),
        "flake.lock merge=flakelock\n",
    )
    .unwrap();
    let commit = |lock: &Value| {
        fs::write(repo.join("flake.lock"), pretty(lock)).unwrap();
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-qm", "change"]);
        git(repo, &["rev-parse", "HEAD"])
    };
    let tool = |rev: &str, shared: &str| {
        let mut l = f.consumer(shared);
        l["nodes"]["tool"] = other(rev);
        l
    };
    let old = &f.master[0];
    commit(&tool("t1", old));
    git(repo, &["branch", "b"]);
    let a1 = commit(&tool("t2", old));
    git(repo, &["switch", "-q", "b"]);
    let b1 = commit(&tool("t3", old));
    let resolve = |branch: &str, with: &str, lock: &Value| {
        git(repo, &["switch", "-q", branch]);
        git(repo, &["merge", "-q", "-s", "ours", "--no-commit", with]);
        commit(lock);
    };
    resolve("a", &b1, &tool("t2", old));
    resolve("b", &a1, &tool("t3", old));
    let merge = |a: &str, b: &str| {
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["merge-tree", "--write-tree", a, b])
            .output()
            .unwrap()
    };
    let out = merge("a", "b");
    assert_eq!(out.status.code(), Some(1), "{}", message(&out));

    // And an ordinary merge through git, which sets variables for its own
    // repository when it runs the driver.
    git(repo, &["switch", "-qc", "c", "a"]);
    commit(&tool("t2", &f.master[1]));
    git(repo, &["switch", "-qc", "d", "a"]);
    commit(&tool("t2", &f.proposed));
    git(repo, &["-c", "core.editor=true", "merge", "-q", "c"]);
    let result: Value =
        serde_json::from_slice(&fs::read(repo.join("flake.lock")).unwrap()).unwrap();
    merged(Ok(result), &tool("t2", &f.master[2]));
}

struct File {
    dir: tempfile::TempDir,
}

impl File {
    fn new(lock: &Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("flake.lock"), pretty(lock)).unwrap();
        File { dir }
    }

    fn run(&self, f: &Forge, command: &str, input: &str, rev: &[&str]) -> Result<Value, String> {
        let out = Command::new(env!("CARGO_BIN_EXE_lock-entry"))
            .current_dir(self.dir.path())
            .args([command, "--input", input, "--repo"])
            .arg(f.repo())
            .args(rev)
            .output()
            .unwrap();
        let text = fs::read(self.dir.path().join("flake.lock")).unwrap();
        match out.status.success() {
            true => Ok(serde_json::from_slice(&text).unwrap()),
            false => Err(message(&out)),
        }
    }

    fn check(&self, f: &Forge) -> Result<Value, String> {
        self.run(f, "check", "shared", &[])
    }
}

#[test]
fn check_and_write() {
    let f = Forge::new();
    let old = f.consumer(&f.master[0]);
    merged(File::new(&old).check(&f), &old);
    let write =
        |lock: &Value, rev: &str| File::new(lock).run(&f, "write", "shared", &["--rev", rev]);
    merged(write(&old, &f.proposed), &f.consumer(&f.proposed));

    let mut wrong = old.clone();
    wrong["nodes"]["shared"]["locked"]["narHash"] = json!(HASH);
    conflict(File::new(&wrong).check(&f), "differ");
    merged(write(&wrong, &f.master[1]), &f.consumer(&f.master[1]));

    let mut inner = old.clone();
    inner["nodes"]["shared-dep"]["inputs"]["pkgs"] = json!(["shared", "dep"]);
    conflict(File::new(&inner).check(&f), "shared/dep/pkgs");
    conflict(write(&inner, &f.master[1]), "shared/dep/pkgs");

    let mut source_only = old.clone();
    source_only["nodes"]["shared"]["flake"] = json!(false);
    conflict(write(&source_only, &f.master[1]), "flake is false");

    conflict(write(&old, "master"), "not a full commit ID");
    conflict(File::new(&old).run(&f, "check", "nope", &[]), "no input");
    let mut idle = old.clone();
    idle["nodes"]["root"]["inputs"]["next"] = json!(["shared"]);
    conflict(File::new(&idle).run(&f, "check", "next", &[]), "follows");
}

/// The awkward parts of a tree, compared with what `nix-hash` makes of the
/// files that `git archive` gives.
#[test]
fn trees_are_hashed_as_nix_does() {
    let f = Forge::new();
    let repo = f.repo();
    let write = |name: &str, data: &str| {
        let path = repo.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    };
    // Git and Nix sort these differently.
    for name in ["a.b", "a/x", "a-b", "a0"] {
        write(name, name);
    }
    write(
        &format!("{}/{}", "long".repeat(30), "name".repeat(50)),
        "long path",
    );
    write("run", "#!/bin/sh\n");
    fs::set_permissions(repo.join("run"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("a/x", repo.join("link")).unwrap();
    symlink("t".repeat(300), repo.join("long-link")).unwrap();
    fs::write(repo.join(std::ffi::OsStr::from_bytes(b"caf\xe9")), "latin1").unwrap();
    write("ignored/file", "not in the archive");
    write("ignored-file", "not in the archive");
    write("subst", "$Format:%H$\n");
    write("crlf", "line\n");
    write(
        ".gitattributes",
        "ignored export-ignore\nignored-file export-ignore\nsubst export-subst\ncrlf text eol=crlf\nrun filter=shout\n",
    );
    let rev = f.commit(30);
    let lock = f.consumer(&rev);
    File::new(&lock).check(&f).unwrap();

    // The repository's own settings do not change the hash.
    git(&repo, &["config", "filter.shout.smudge", "tr a-z A-Z"]);
    git(&repo, &["config", "tar.umask", "0777"]);
    fs::write(repo.join(".git/info/attributes"), "a0 export-ignore\n").unwrap();
    File::new(&lock).check(&f).unwrap();
}
