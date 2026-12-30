//! `swl check` on disposable local repos: what it accepts of an MR's
//! `flake.lock` and `flake.nix`, and of master's, with real git and Nix.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use support::{Forge, failed, stdout, text};

/// A library with a dependency of its own, whose branch `current` consumers
/// declare.
const LIB_FLAKE: &str = r#"{
  inputs.zwanenzang.url = "git+file://@FORGE@/binarin/zwanenzang";
  outputs = { self, zwanenzang }: {
    value = builtins.readFile ./value.txt;
  };
}
"#;

/// Its `zwanenzang` follows lib's, as swan-lake's nixpkgs follows common's.
const CONSUMER_FLAKE: &str = r#"{
  inputs.lib.url = "git+file://@FORGE@/binarin/lib?ref=current";
  inputs.extra.url = "git+file://@FORGE@/binarin/lib?ref=current";
  inputs.zwanenzang.follows = "lib/zwanenzang";
  outputs = { self, lib, extra, ... }: {
    value = builtins.readFile ./value.txt + "+" + lib.value;
  };
}
"#;

struct World {
    f: Forge,
    /// A clone of the consumer on `feat`, one commit ahead.
    consumer: PathBuf,
    /// A clone of lib on `feature`, one commit ahead of `current`.
    lib: PathBuf,
}

impl World {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        f.add_repo("lib", LIB_FLAKE);
        f.git(&f.forge_repo("lib"), &["branch", "current"]);
        f.add_repo("app", CONSUMER_FLAKE);
        let consumer = f.clone_elsewhere("app", "app");
        let lib = f.clone_elsewhere("lib", "lib");
        let w = Self { f, consumer, lib };
        w.git(&w.lib, &["checkout", "-qb", "feature"]);
        fs::write(w.lib.join("value.txt"), "c2").unwrap();
        w.git(&w.lib, &["commit", "-qam", "lib: c2"]);
        w.git(&w.consumer, &["checkout", "-qb", "feat"]);
        fs::write(w.consumer.join("value.txt"), "consumer-2").unwrap();
        w.git(&w.consumer, &["commit", "-qam", "consumer-2"]);
        w
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        self.f.git(dir, args)
    }

    fn nix(&self, dir: &Path, args: &[&str]) -> Output {
        self.f.nix(dir, args)
    }

    fn forge_repo(&self, repo: &str) -> PathBuf {
        self.f.forge_repo(repo)
    }

    /// swl, which takes the forge's `file://` URLs.
    fn swl(&self, dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let env = [&[("SWL_ALLOW_FILE_URLS", "1")][..], extra_env].concat();
        self.f.swl_env(dir, args, &env)
    }
}

#[test]
fn check_gates_mrs_and_master() {
    let w = World::new("check");
    let mr = ["check", "--event", "mr", "--base", "origin/master"];
    let out = stdout(&w.swl(&w.consumer, &mr, &[]));
    assert!(out.contains("MR checks passed"), "{out}");
    // The event and base from the Forgejo Actions environment.
    let pr_env = [
        ("GITHUB_EVENT_NAME", "pull_request"),
        ("GITHUB_BASE_REF", "master"),
    ];
    stdout(&w.swl(&w.consumer, &["check"], &pr_env));

    // A lock written otherwise, with nothing moved.
    let lock = fs::read_to_string(w.consumer.join("flake.lock")).unwrap();
    fs::write(
        w.consumer.join("flake.lock"),
        lock.replace("\"version\": 7", "\"version\":  7"),
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "touch the lock"]);
    failed(&w.swl(&w.consumer, &mr, &[]), 1, "only in its formatting");
    w.git(&w.consumer, &["reset", "-q", "--hard", "HEAD~1"]);

    // Master: the pin policy, which has no common input here.
    let push_env = [
        ("GITHUB_EVENT_NAME", "push"),
        ("GITHUB_REF", "refs/heads/master"),
    ];
    for (args, env) in [
        (&["check", "--event", "master"][..], &[][..]),
        (&["check"], &push_env),
    ] {
        let out = stdout(&w.swl(&w.consumer, args, env));
        assert!(
            out.contains("no common input: the pin policy does not apply"),
            "{out}"
        );
        assert!(out.contains("master checks passed"), "{out}");
    }
    failed(&w.swl(&w.consumer, &["check"], &[]), 2, "pass --event");

    // A swl.toml, on an MR and on master.
    fs::write(w.consumer.join("swl.toml"), "").unwrap();
    w.git(&w.consumer, &["add", "swl.toml"]);
    w.git(&w.consumer, &["commit", "-qm", "swl.toml"]);
    for args in [&mr[..], &["check", "--event", "master"]] {
        failed(&w.swl(&w.consumer, args, &[]), 1, "swl.toml: remove it");
    }
}

/// A consumer with `common` and the idle `common-next`, locked by hand at
/// one rev (nothing is fetched: the lock does not change on the MR).
const PINNED_FLAKE: &str = r#"{
  inputs.common.url = "github:binarin/swan-lake-common/master";
  inputs.common-next.url = "@NEXT@";
  outputs = { self, ... }: { };
}
"#;

fn pinned_lock() -> String {
    let rev = "a".repeat(40);
    let hash = format!("sha256-{}=", "A".repeat(43));
    let node = serde_json::json!({
        "locked": {"type": "github", "owner": "binarin", "repo": "swan-lake-common",
                   "rev": rev, "narHash": hash, "lastModified": 1},
        "original": {"type": "github", "owner": "binarin", "repo": "swan-lake-common",
                     "ref": "master"},
    });
    serde_json::to_string_pretty(&serde_json::json!({
        "version": 7, "root": "root", "nodes": {
            "root": {"inputs": {"common": "common", "common-next": "common-next"}},
            "common": node, "common-next": node,
        }
    }))
    .unwrap()
}

/// A retarget's declaration without its lock is refused on the MR: merged,
/// it would break master's pin policy.
#[test]
fn check_holds_an_mr_that_changes_flake_nix_alone_to_the_pin_policy() {
    let w = World::new("pinned");
    let dir = w.f.root.join("pinned");
    fs::create_dir_all(&dir).unwrap();
    let flake = |next: &str| PINNED_FLAKE.replace("@NEXT@", next);
    fs::write(
        dir.join("flake.nix"),
        flake("github:binarin/swan-lake-common/master"),
    )
    .unwrap();
    fs::write(dir.join("flake.lock"), pinned_lock()).unwrap();
    w.git(&dir, &["init", "-q", "-b", "master"]);
    w.git(&dir, &["add", "."]);
    w.git(&dir, &["commit", "-qm", "idle slot"]);
    let out = stdout(&w.swl(&dir, &["check", "--event", "master"], &[]));
    assert!(out.contains("common-next aaaaaaaaaaaa equals"), "{out}");
    w.git(&dir, &["checkout", "-qb", "start"]);
    fs::write(
        dir.join("flake.nix"),
        flake("github:binarin/swan-lake-common/sl-0106-x"),
    )
    .unwrap();
    w.git(&dir, &["commit", "-qam", "start, not relocked"]);
    failed(
        &w.swl(&dir, &["check", "--event", "mr", "--base", "master"], &[]),
        1,
        "HEAD's flake.lock breaks the pin policy: common-next declaration/lock mismatch",
    );
    // Back to the idle slot, in another form: flake.nix changed, the policy
    // holds.
    fs::write(
        dir.join("flake.nix"),
        flake("github:binarin/swan-lake-common/master").replace("{ }", "{ x = 1; }"),
    )
    .unwrap();
    w.git(&dir, &["commit", "-qam", "back"]);
    let out = stdout(&w.swl(&dir, &["check", "--event", "mr", "--base", "master"], &[]));
    assert!(out.contains("passes the pin policy"), "{out}");

    // A retarget to another repo, relocked: refused once, by the retarget
    // rule, not again by the pin policy.
    w.git(&dir, &["checkout", "-qb", "elsewhere", "master"]);
    fs::write(
        dir.join("flake.nix"),
        flake("github:binarin/swan-lake/sl-0106-x"),
    )
    .unwrap();
    let mut lock: serde_json::Value = serde_json::from_str(&pinned_lock()).unwrap();
    let next = &mut lock["nodes"]["common-next"];
    next["original"] = serde_json::json!({"type": "github", "owner": "binarin",
                                          "repo": "swan-lake", "ref": "sl-0106-x"});
    next["locked"]["repo"] = serde_json::json!("swan-lake");
    next["locked"]["rev"] = serde_json::json!("b".repeat(40));
    fs::write(
        dir.join("flake.lock"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    w.git(&dir, &["commit", "-qam", "retarget elsewhere"]);
    let out = w.swl(&dir, &["check", "--event", "mr", "--base", "master"], &[]);
    let reason = "common-next must point at the swan-lake-common repository";
    failed(
        &out,
        1,
        &format!("common-next: not a retarget of the experiment input: {reason}"),
    );
    assert_eq!(text(&out).matches(reason).count(), 1, "{}", text(&out));
}

/// Changes the narHash of the consumer lock's `lib/zwanenzang` node, below
/// a root input; returns that input path.
fn tamper_nested_hash(consumer: &Path) -> String {
    let path = consumer.join("flake.lock");
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let key = lock["nodes"]["lib"]["inputs"]["zwanenzang"]
        .as_str()
        .unwrap()
        .to_string();
    lock["nodes"][&key]["locked"]["narHash"] =
        "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into();
    fs::write(&path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
    "lib/zwanenzang (its locked)".into()
}

#[test]
fn check_accepts_forward_moves_and_refuses_backwards() {
    let w = World::new("forward");
    // `current` moves on: c2 on the forge.
    w.git(&w.lib, &["push", "-q", "origin", "HEAD:current"]);
    stdout(&w.nix(&w.consumer, &["flake", "update", "lib"]));
    w.git(&w.consumer, &["commit", "-qam", "lib: bump"]);
    let bump = w.git(&w.consumer, &["rev-parse", "HEAD"]);
    let check = ["check", "--event", "mr", "--base", "origin/master"];
    // A root input follows into the moved one, as in swan-lake.
    let lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(w.consumer.join("flake.lock")).unwrap()).unwrap();
    assert_eq!(
        lock["nodes"]["root"]["inputs"]["zwanenzang"],
        serde_json::json!(["lib", "zwanenzang"])
    );
    let out = stdout(&w.swl(&w.consumer, &check, &[]));
    assert!(out.contains("lib: forward move "), "{out}");
    assert!(out.contains("is in current of file://"), "{out}");

    // Back to the old rev, against the bump as the base: backwards.
    w.git(
        &w.consumer,
        &["checkout", "-q", "HEAD~1", "--", "flake.lock"],
    );
    w.git(&w.consumer, &["commit", "-qam", "lib: back"]);
    failed(
        &w.swl(
            &w.consumer,
            &["check", "--event", "mr", "--base", &bump],
            &[],
        ),
        1,
        "is not a forward move",
    );

    // The bump with a change to lib's declaration: separate MRs.
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);
    let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
    fs::write(
        w.consumer.join("flake.nix"),
        flake.replacen("{\n", "{\n  inputs.lib.flake = true;\n", 1),
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "lib: declare flake"]);
    failed(
        &w.swl(&w.consumer, &check, &[]),
        1,
        "flake.nix changes the declaration of lib; change the declaration and the lock in separate MRs",
    );
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);

    // A nested node below the bumped input that nix would not lock so.
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);
    let tampered = tamper_nested_hash(&w.consumer);
    w.git(&w.consumer, &["commit", "-qam", "tamper"]);
    failed(
        &w.swl(&w.consumer, &check, &[]),
        1,
        &format!("it differs at {tampered}"),
    );

    // A forward rev with another ref is another source.
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);
    let side = w.f.root.join("side");
    w.git(
        &w.f.root,
        &[
            "clone",
            "-q",
            &w.forge_repo("lib").display().to_string(),
            "side",
        ],
    );
    w.git(&side, &["checkout", "-q", "origin/current"]);
    fs::write(side.join("value.txt"), "c3").unwrap();
    w.git(&side, &["commit", "-qam", "c3"]);
    w.git(&side, &["push", "-q", "origin", "HEAD:refs/heads/side"]);
    let c3 = w.git(&side, &["rev-parse", "HEAD"]);
    let url = format!("git+file://{}?ref=side", w.forge_repo("lib").display());
    stdout(&w.nix(
        &w.consumer,
        &["flake", "lock", "--override-input", "lib", &url],
    ));
    let lock = fs::read_to_string(w.consumer.join("flake.lock")).unwrap();
    assert!(lock.contains(&c3), "{lock}");
    w.git(&w.consumer, &["commit", "-qam", "lib: side"]);
    let out = w.swl(
        &w.consumer,
        &["check", "--event", "mr", "--base", &bump],
        &[],
    );
    failed(&out, 1, "lib: its locked source");

    // Forward on the same source, but a rev the declared branch lacks.
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(w.consumer.join("flake.lock")).unwrap()).unwrap();
    lock["nodes"]["lib"]["locked"]["rev"] = c3.clone().into();
    fs::write(
        w.consumer.join("flake.lock"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "lib: c3"]);
    let out = w.swl(
        &w.consumer,
        &["check", "--event", "mr", "--base", &bump],
        &[],
    );
    failed(&out, 1, "is not in current of file://");

    // An input added to the lock is not a move.
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);
    let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
    let new_input = format!(
        "  inputs.newin.url = \"git+file://{}/binarin/zwanenzang\";\n",
        w.f.forge.display()
    );
    fs::write(
        w.consumer.join("flake.nix"),
        flake.replacen("{\n", &format!("{{\n{new_input}"), 1),
    )
    .unwrap();
    stdout(&w.nix(&w.consumer, &["flake", "lock"]));
    w.git(&w.consumer, &["commit", "-qam", "newin"]);
    failed(
        &w.swl(
            &w.consumer,
            &["check", "--event", "mr", "--base", &bump],
            &[],
        ),
        1,
        "newin: the root input was added",
    );
}

/// An input moved from a `swan-lake-current…` fork branch to the
/// `swan-lake-next…` one of the same suffix, as an experiment pins its
/// forks, passes `check` on an MR, and fails it on master.
#[test]
fn check_accepts_a_fork_input_moved_onto_an_experiments_branch_on_an_mr_only() {
    let w = World::new("fork-swap");
    w.git(
        &w.lib,
        &[
            "push",
            "-q",
            "origin",
            "refs/remotes/origin/master:refs/heads/swan-lake-current/x",
            "feature:refs/heads/swan-lake-next/x",
            "feature:refs/heads/swan-lake-next/y",
        ],
    );
    let url = format!("git+file://{}/binarin/lib", w.f.forge.display());
    let declare = |r: &str| {
        let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
        let mut lines: Vec<String> = flake.lines().map(str::to_string).collect();
        let lib = lines
            .iter_mut()
            .find(|l| l.contains("inputs.lib.url"))
            .unwrap();
        *lib = format!("  inputs.lib.url = \"{url}?ref={r}\";");
        fs::write(w.consumer.join("flake.nix"), lines.join("\n") + "\n").unwrap();
        stdout(&w.nix(&w.consumer, &["flake", "lock"]));
        w.git(&w.consumer, &["commit", "-qam", &format!("lib at {r}")]);
        w.git(&w.consumer, &["rev-parse", "HEAD"])
    };
    let base = declare("swan-lake-current/x");
    let moved = declare("swan-lake-next/x");
    let check = ["check", "--event", "mr", "--base", &base];
    let out = stdout(&w.swl(&w.consumer, &check, &[]));
    assert!(
        out.contains("lib: moved from swan-lake-current/x to swan-lake-next/x of file://"),
        "{out}"
    );
    assert!(out.contains("is in swan-lake-next/x of file://"), "{out}");
    assert!(out.contains("MR checks passed"), "{out}");

    // On master, the same lock fails.
    failed(
        &w.swl(&w.consumer, &["check", "--event", "master"], &[]),
        1,
        "master declares lib at swan-lake-next/x in flake.lock",
    );

    // Another suffix is another source.
    w.git(&w.consumer, &["reset", "-q", "--hard", &base]);
    declare("swan-lake-next/y");
    failed(
        &w.swl(&w.consumer, &check, &[]),
        1,
        "lib: its original changed in flake.lock",
    );

    // A rev outside the newly declared branch.
    w.git(&w.consumer, &["reset", "-q", "--hard", &moved]);
    let side = w.f.root.join("side");
    w.git(
        &w.f.root,
        &[
            "clone",
            "-q",
            &w.forge_repo("lib").display().to_string(),
            "side",
        ],
    );
    fs::write(side.join("value.txt"), "c3").unwrap();
    w.git(&side, &["commit", "-qam", "c3"]);
    w.git(&side, &["push", "-q", "origin", "HEAD:refs/heads/side"]);
    let c3 = w.git(&side, &["rev-parse", "HEAD"]);
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(w.consumer.join("flake.lock")).unwrap()).unwrap();
    lock["nodes"]["lib"]["locked"]["rev"] = c3.clone().into();
    fs::write(
        w.consumer.join("flake.lock"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "lib: c3"]);
    failed(
        &w.swl(&w.consumer, &check, &[]),
        1,
        &format!("lib: {} is not in swan-lake-next/x of file://", &c3[..12]),
    );
}

/// Merge commits, as the forge's merges put on master, pass `check`: on master,
/// on an MR whose branch merged its base and whose base has merges, and as
/// the new rev of a forward move.
#[test]
fn check_accepts_merge_commits_on_master_on_an_mr_and_in_a_forward_move() {
    let w = World::new("merges");
    // Lib's `current` moves by a merge of c2 (`feature`) onto it.
    let forge_lib = w.forge_repo("lib").display().to_string();
    w.git(&w.lib, &["checkout", "-qb", "merged", "origin/current"]);
    w.git(
        &w.lib,
        &["merge", "-q", "--no-ff", "-m", "Merge lib#1: c2", "feature"],
    );
    w.git(&w.lib, &["push", "-q", &forge_lib, "HEAD:current"]);
    let merge = w.git(&w.lib, &["rev-parse", "HEAD"]);
    assert_eq!(
        w.git(&w.lib, &["rev-list", "--count", "--merges", "HEAD^!"]),
        "1"
    );
    // The consumer's master gets a merge of its own, of `feat`.
    w.git(&w.consumer, &["checkout", "-qb", "merged", "origin/master"]);
    w.git(
        &w.consumer,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge swan-lake#2: consumer-2",
            "feat",
        ],
    );
    let master = w.git(&w.consumer, &["rev-parse", "HEAD"]);
    let out = stdout(&w.swl(&w.consumer, &["check", "--event", "master"], &[]));
    assert!(out.contains("master checks passed"), "{out}");
    // An MR off the old master that merged the new one, then moved lib
    // forward to lib's merge commit: against that master, a forward
    // move.
    w.git(&w.consumer, &["checkout", "-qb", "bump", "origin/master"]);
    fs::write(w.consumer.join("other.txt"), "other").unwrap();
    w.git(&w.consumer, &["add", "other.txt"]);
    w.git(&w.consumer, &["commit", "-qm", "other"]);
    w.git(
        &w.consumer,
        &["merge", "-q", "--no-ff", "-m", "Merge master", &master],
    );
    stdout(&w.nix(&w.consumer, &["flake", "update", "lib"]));
    w.git(&w.consumer, &["commit", "-qam", "lib: bump"]);
    let lock = fs::read_to_string(w.consumer.join("flake.lock")).unwrap();
    assert!(lock.contains(&merge), "{lock}");
    let check = ["check", "--event", "mr", "--base", &master];
    let out = stdout(&w.swl(&w.consumer, &check, &[]));
    assert!(out.contains("lib: forward move "), "{out}");
    assert!(out.contains(&format!("-> {}", &merge[..12])), "{out}");
    assert!(out.contains("MR checks passed"), "{out}");
}

/// `check` evaluates the MR's flake.nix in restricted mode: it reads
/// nothing outside the repo, and sees no environment.
#[test]
fn check_evaluates_flake_nix_restricted() {
    let w = World::new("restricted");
    let secret = w.f.root.join("secret.txt");
    fs::write(&secret, "git+file:///nowhere").unwrap();
    let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
    fs::write(
        w.consumer.join("flake.nix"),
        flake.replacen(
            "{\n",
            &format!(
                "{{\n  inputs.newin.url = builtins.readFile {};\n",
                secret.display()
            ),
            1,
        ),
    )
    .unwrap();
    w.git(&w.consumer, &["add", "-A"]);
    w.git(&w.consumer, &["commit", "-qm", "newin"]);
    failed(
        &w.swl(
            &w.consumer,
            &["check", "--event", "mr", "--base", "origin/master"],
            &[("SWL_GITHUB_TOKEN", "gh-secret")],
        ),
        1,
        "forbidden in restricted mode",
    );
}

/// A flake reference from the MR's flake.nix is parsed as a string, never
/// evaluated as Nix code.
#[test]
fn check_never_interpolates_a_flake_reference() {
    let w = World::new("interpolate");
    w.git(&w.lib, &["push", "-q", "origin", "HEAD:current"]);
    stdout(&w.nix(&w.consumer, &["flake", "update", "lib"]));
    let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
    let declared = flake
        .lines()
        .find(|l| l.contains("inputs.lib.url"))
        .unwrap();
    let interpolated = "  inputs.lib.url = \"github:binarin/x\\${builtins.toString 1}\";";
    fs::write(
        w.consumer.join("flake.nix"),
        flake.replace(declared, interpolated),
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "lib elsewhere"]);
    let out = w.swl(
        &w.consumer,
        &["check", "--event", "mr", "--base", "origin/master"],
        &[],
    );
    failed(
        &out,
        1,
        "parsing the flake reference \"github:binarin/x${builtins.toString 1}\"",
    );
    assert!(!text(&out).contains("github:binarin/x1"), "{}", text(&out));
}
