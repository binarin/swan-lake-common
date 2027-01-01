//! `swl ci merge-experiments` on a disposable forge.

mod support;

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Output};

use serde_json::{Value, json};
use support::{Forge, TOKEN, failed, find_on_path, stdout, text, version_nix};

const COMMON: &str = "swan-lake-common";
const VERSION: &str = support::VERSION_FILE;

/// Common with inputs at branches of zwanenzang, and `lib`, which has
/// zwanenzang as an input of its own.
const FLAKE: &str = r#"{
  inputs.both.url = "git+file://@FORGE@/binarin/zwanenzang?ref=both";

  inputs.ours.url = "git+file://@FORGE@/binarin/zwanenzang?ref=ours";

  inputs.fork.url = "git+file://@FORGE@/binarin/zwanenzang?ref=swan-lake-current";

  inputs.lib.url = "git+file://@FORGE@/binarin/lib?ref=master";

  outputs = _: { };
}
"#;

const LIB: &str = r#"{
  inputs.zwanenzang.url = "git+file://@FORGE@/binarin/zwanenzang?ref=master";
  outputs = _: { };
}
"#;

struct World {
    f: Forge,
    clone: PathBuf,
}

impl World {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        for branch in ["both", "ours", "swan-lake-current", "swan-lake-next"] {
            f.commit_on_forge("zwanenzang", branch, &format!("{branch}-1"));
        }
        f.add_repo("lib", LIB);
        let clone = f.clone_elsewhere(COMMON, "common");
        let w = Self { f, clone };
        w.edit("flake.nix", |_| w.fill(FLAKE));
        w.edit(".gitattributes", |_| support::VERSION_ATTRIBUTES.into());
        w.edit(VERSION, |_| version_nix(1, "2026-01-01T00:00:00Z"));
        w.nix(&["flake", "lock"]);
        w.commit("master", "base");
        w
    }

    fn fill(&self, text: &str) -> String {
        text.replace("@FORGE@", &self.f.forge.display().to_string())
    }

    fn on(&self, branch: &str) {
        self.git(&["checkout", "-q", "-B", branch]);
    }

    fn edit(&self, file: &str, change: impl FnOnce(String) -> String) {
        let path = self.clone.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let old = fs::read_to_string(&path).unwrap_or_default();
        fs::write(path, change(old)).unwrap();
    }

    fn nix(&self, args: &[&str]) {
        stdout(&self.f.nix(&self.clone, args));
    }

    fn git(&self, args: &[&str]) -> String {
        self.f.git(&self.clone, args)
    }

    /// Commits everything and pushes it as `branch`.
    fn commit(&self, branch: &str, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", message]);
        self.git(&["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn on_forge(&self, args: &[&str]) -> String {
        self.f.git(&self.f.forge_repo(COMMON), args)
    }

    fn head(&self, branch: &str) -> String {
        self.on_forge(&["rev-parse", &format!("refs/heads/{branch}")])
    }

    fn merge(&self, args: &[&str], path: Option<&str>) -> Output {
        let forge = format!("file://{}", self.f.forge.display());
        let env = [
            ("SWL_FORGE_TOKEN", TOKEN),
            ("SWL_FJ_KEYS", "/none"),
            ("SWL_FORGE_GIT", forge.as_str()),
        ];
        let args = [&["ci", "merge-experiments"], args].concat();
        let path = path.unwrap_or(&self.f.base_path);
        let out = self.f.swl_path(&self.f.root, &args, path, &env);
        assert!(!text(&out).contains(TOKEN));
        out
    }
}

/// The lock node of an input path.
fn node<'a>(lock: &'a Value, path: &[&str]) -> &'a Value {
    path.iter().fold(&lock["nodes"]["root"], |n, name| {
        &lock["nodes"][n["inputs"][name].as_str().unwrap()]
    })
}

#[test]
fn master_is_merged_into_the_experiments_that_lack_it() {
    let w = World::new("merge-experiments");
    w.on("experiment/one");
    let to_next = |s: String| {
        s.replace("swan-lake-current", "swan-lake-next")
            .replace("lib?ref=master", "lib?ref=next")
    };
    let own = w.f.commit_on_forge("zwanenzang", "ours", "ours-2");
    w.f.commit_on_forge("zwanenzang", "both", "both-2");
    let lib = w.f.commit_on_forge("lib", "next", "lib-2");
    w.edit("flake.nix", to_next);
    w.edit(VERSION, |_| version_nix(2, "2026-01-02T00:00:00Z"));
    w.nix(&["flake", "update"]);
    let one = w.commit("experiment/one", "one");

    w.git(&["checkout", "-q", "master"]);
    w.on("experiment/conflict");
    let outputs = |s: String, value| s.replace("_: { }", &format!("_: {{ value = {value}; }}"));
    w.edit("value.txt", |_| "conflict".into());
    w.edit("flake.nix", |s| outputs(s, 1));
    let conflict = w.commit("experiment/conflict", "conflict");

    w.git(&["checkout", "-q", "master"]);
    let base = w.git(&["rev-parse", "HEAD"]);
    let both = w.f.commit_on_forge("zwanenzang", "both", "both-3");
    w.f.commit_on_forge("zwanenzang", "swan-lake-current", "current-2");
    w.nix(&["flake", "update", "both", "fork"]);
    // The entry of `lib` stays the experiment's, and gets this override.
    let follows = "  inputs.lib.inputs.zwanenzang.follows = \"both\";\n  outputs";
    w.edit("flake.nix", |s| outputs(s.replace("  outputs", follows), 2));
    w.nix(&["flake", "lock"]);
    w.edit("value.txt", |_| "master".into());
    w.edit(VERSION, |_| version_nix(2, "2026-01-03T00:00:00Z"));
    let master = w.commit("master", "master");
    w.on_forge(&["update-ref", "refs/heads/topic", &base]);
    // One that landed, its branch kept.
    w.on_forge(&["update-ref", "refs/heads/experiment/landed", &base]);

    let subject = |branch| format!("Merge master ({}) into {branch}", &master[..12]);
    let out = w.merge(&["--dry-run"], None);
    failed(&out, 1, &subject("experiment/one"));
    assert_eq!(w.head("experiment/one"), one);

    let out = w.merge(&[], None);
    failed(
        &out,
        1,
        "experiment/conflict: conflicts with master in flake.nix, value.txt: merge master by hand",
    );
    for (branch, head) in [
        ("experiment/conflict", &conflict),
        ("experiment/landed", &base),
        ("topic", &base),
        ("master", &master),
    ] {
        assert_eq!(&w.head(branch), head, "{branch}");
    }

    let log = |format| w.on_forge(&["log", "-1", format, "experiment/one"]);
    assert_eq!(log("--format=%P"), format!("{one} {master}"));
    assert_eq!(log("--format=%s"), subject("experiment/one"));
    w.git(&["fetch", "-q"]);
    w.git(&["checkout", "-q", "--detach", "origin/experiment/one"]);
    let read = |file: &str| fs::read_to_string(w.clone.join(file)).unwrap();
    assert_eq!(read("value.txt"), "master");
    assert_eq!(read(VERSION), version_nix(3, "2026-01-03T00:00:00Z"));
    let lock: Value = serde_json::from_str(&read("flake.lock")).unwrap();
    let locked = |input| node(&lock, &[input])["locked"]["rev"].as_str().unwrap();
    assert_eq!(locked("both"), both, "both");
    assert_eq!(locked("ours"), own, "ours");
    assert_eq!(locked("lib"), lib, "lib");
    assert_eq!(
        node(&lock, &["lib"])["inputs"]["zwanenzang"],
        json!(["both"])
    );
    let fork = node(&lock, &["fork"]);
    assert_eq!(fork["original"]["ref"], "swan-lake-next");
    assert_eq!(fork["locked"]["ref"], "swan-lake-next");
    // Nix finds nothing to do.
    w.nix(&["flake", "lock"]);
    assert_eq!(w.git(&["status", "--porcelain"]), "");

    let merged = w.head("experiment/one");
    w.on_forge(&["update-ref", "-d", "refs/heads/experiment/conflict"]);
    let out = stdout(&w.merge(&[], None));
    assert!(out.contains("experiment/one has master's"), "{out}");
    assert_eq!(w.head("experiment/one"), merged);
}

#[test]
fn a_branch_that_moves_meanwhile_is_left() {
    let w = World::new("merge-experiments-moved");
    for branch in ["experiment/a", "experiment/b"] {
        w.git(&["checkout", "-q", "master"]);
        w.on(branch);
        w.edit("own.txt", |_| branch.into());
        w.commit(branch, branch);
    }
    w.git(&["checkout", "-q", "master"]);
    w.edit("new.txt", |_| "new".into());
    let master = w.commit("master", "master");
    let moved = w.on_forge(&[
        "commit-tree",
        "experiment/a^{tree}",
        "-p",
        "experiment/a",
        "-m",
        "moved",
    ]);
    // Nix runs between the fetch and the push.
    let bin = w.f.root.join("movebin");
    fs::create_dir_all(&bin).unwrap();
    let nix = find_on_path(&w.f.base_path, "nix");
    fs::write(
        bin.join("nix"),
        format!(
            "#!/bin/sh\ngit -C {} update-ref refs/heads/experiment/a {moved}\nexec {} \"$@\"\n",
            w.f.forge_repo(COMMON).display(),
            nix.display()
        ),
    )
    .unwrap();
    fs::set_permissions(bin.join("nix"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), w.f.base_path);

    let out = w.merge(&[], Some(&path));
    failed(
        &out,
        1,
        "warning: experiment/a: moved meanwhile; left as it is",
    );
    assert_eq!(w.head("experiment/a"), moved);
    assert_eq!(w.head("experiment/b^2"), master);
}
