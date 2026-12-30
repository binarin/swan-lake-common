//! `swl bump` on a disposable forge, over reruns: common's inputs moved
//! forward in one MR of common, which `swl check` accepts; an input whose
//! branch was rewritten left and reported; the MR updated by fast-forward
//! as the inputs and master move on, with commits of others on it kept; and
//! the same with the login of a user without write access.

mod support;

use std::{fs, process::Output};

use support::{Forge, failed, mention, stdout, text};

const COMMON: &str = "swan-lake-common";
const BRANCH: &str = "swl-bump";
const BOT: &str = "Bot";

/// Common with two inputs from the forge: zwanenzang's master, and its
/// branch `swan-lake-current/x`.
const FLAKE: &str = r#"{
  inputs.zwanenzang.url = "git+file://@FORGE@/binarin/zwanenzang?ref=master";
  inputs.fork.url = "git+file://@FORGE@/binarin/zwanenzang?ref=swan-lake-current/x";
  outputs = { self, ... }: {
    value = builtins.readFile ./value.txt;
  };
}
"#;

struct Bump {
    f: Forge,
    keys: String,
}

fn short(rev: &str) -> &str {
    &rev[..12]
}

impl Bump {
    /// The forge, and common's master locked to the heads of both its
    /// inputs' branches.
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        f.commit_on_forge("zwanenzang", "swan-lake-current/x", "x1");
        let seed = f.clone_elsewhere(COMMON, "declare-common");
        fs::write(
            seed.join("flake.nix"),
            FLAKE.replace("@FORGE@", &f.forge.display().to_string()),
        )
        .unwrap();
        stdout(&f.nix(&seed, &["flake", "lock"]));
        f.git(&seed, &["commit", "-qam", "two inputs"]);
        f.git(&seed, &["push", "-q", "origin", "HEAD:master"]);
        fs::remove_dir_all(seed).unwrap();
        // The sources' hooks are for their checkouts.
        let hook = f.source(COMMON).join("hooks/pre-commit");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        f.follow_pull_refs(COMMON);
        let keys = f.login().display().to_string();
        Self { f, keys }
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let args = [&["bump"][..], args].concat();
        let env = [
            &[
                ("SWL_FJ_KEYS", self.keys.as_str()),
                ("SWL_ALLOW_FILE_URLS", "1"),
            ][..],
            env,
        ]
        .concat();
        self.f.swl_env(&self.f.root, &args, &env)
    }

    fn bump(&self) -> String {
        stdout(&self.run(&[], &[]))
    }

    fn rev(&self, repo: &str, refname: &str) -> String {
        self.f
            .git(&self.f.forge_repo(repo), &["rev-parse", refname])
    }

    /// The rev that common locks `input` to at `rev`.
    fn locked(&self, rev: &str, input: &str) -> String {
        let lock = self.f.git(
            &self.f.forge_repo(COMMON),
            &["show", &format!("{rev}:flake.lock")],
        );
        let lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
        lock["nodes"][input]["locked"]["rev"]
            .as_str()
            .unwrap()
            .into()
    }

    /// Every ref of common on the forge.
    fn refs(&self) -> String {
        self.f.git(&self.f.forge_repo(COMMON), &["for-each-ref"])
    }

    /// The requests that opened an MR.
    fn opened(&self) -> usize {
        let writes = self.f.api.writes();
        writes
            .iter()
            .filter(|w| w.starts_with("POST ") && w.contains("/pulls "))
            .count()
    }

    /// `swl check --event mr` at `rev` of common passes.
    fn check(&self, rev: &str) {
        let dir = self.f.clone_elsewhere(COMMON, "check-common");
        self.f.git(&dir, &["fetch", "-q", "origin", rev]);
        self.f.git(&dir, &["checkout", "-q", rev]);
        let args = ["check", "--event", "mr", "--base", "origin/master"];
        let out = self.f.swl_env(&dir, &args, &[("SWL_ALLOW_FILE_URLS", "1")]);
        assert!(stdout(&out).contains("MR checks passed"), "{}", text(&out));
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn bump_opens_one_mr_and_updates_it_over_reruns() {
    let t = Bump::new("bump");
    let log = t.bump();
    assert!(log.contains("nothing to bump at"), "{log}");
    let c1 = t.rev(COMMON, "master");
    let z1 = t.locked("master", "zwanenzang");
    let x1 = t.locked("master", "fork");

    // The dry run names the moves and writes nothing.
    let z2 = t.f.commit_on_forge("zwanenzang", "master", "z2");
    let refs = t.refs();
    let log = stdout(&t.run(&["--dry-run"], &[]));
    for want in [
        format!("zwanenzang {} -> {} (master)", short(&z1), short(&z2)),
        format!(
            "dry run, nothing was written; it would commit \"swl: bump zwanenzang\" and open an \
             MR of {COMMON}"
        ),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    assert_eq!(t.refs(), refs);

    // One MR, whose one commit moves the lock alone.
    let log = t.bump();
    assert!(
        log.contains(&format!(
            "opened MR {}: swl: bump zwanenzang",
            mention(COMMON, 1)
        )),
        "{log}"
    );
    let common = t.f.forge_repo(COMMON);
    let tip = t.rev(COMMON, BRANCH);
    assert_eq!(t.rev(COMMON, "master"), c1);
    assert_eq!(t.rev(COMMON, &format!("{BRANCH}^")), c1);
    assert_eq!(
        t.f.git(&common, &["diff", "--name-only", &c1, &tip]),
        "flake.lock"
    );
    assert_eq!(t.locked(&tip, "zwanenzang"), z2);
    assert_eq!(t.locked(&tip, "fork"), x1);
    t.check(&tip);

    // With nothing moved since, a rerun leaves it.
    let log = t.bump();
    assert!(log.contains(&format!("{COMMON}#1 is up to date")), "{log}");
    assert_eq!(t.rev(COMMON, BRANCH), tip);

    // The other input moved: the same MR gets a commit on top.
    let x2 =
        t.f.commit_on_forge("zwanenzang", "swan-lake-current/x", "x2");
    let log = stdout(&t.run(&["--dry-run"], &[]));
    assert!(log.contains(&format!("and update {COMMON}#1")), "{log}");
    let log = t.bump();
    assert!(
        log.contains(&format!("MR {} is open for {BRANCH}", mention(COMMON, 1))),
        "{log}"
    );
    assert_eq!(t.rev(COMMON, &format!("{BRANCH}^")), tip);
    let tip = t.rev(COMMON, BRANCH);
    assert_eq!(t.locked(&tip, "zwanenzang"), z2);
    assert_eq!(t.locked(&tip, "fork"), x2);
    assert_eq!(t.opened(), 1);
    t.check(&tip);

    // Merged, its branch still there: the next bump starts from master.
    t.f.git(&common, &["update-ref", "refs/heads/master", &tip]);
    t.f.api
        .set_pr(COMMON, 1, "merged", BRANCH, &tip, Some(&tip));
    let log = t.bump();
    assert!(log.contains("nothing to bump at"), "{log}");
    let z3 = t.f.commit_on_forge("zwanenzang", "master", "z3");
    t.bump();
    assert_eq!(t.opened(), 2);
    assert_eq!(t.rev(COMMON, &format!("{BRANCH}^")), tip);
    assert_eq!(t.locked(BRANCH, "zwanenzang"), z3);

    // Its MR merges into another branch: no second MR.
    t.f.commit_on_forge("zwanenzang", "master", "z4");
    t.f.api.set_pr_base(COMMON, 2, "release");
    let refs = t.refs();
    failed(
        &t.run(&[], &[]),
        2,
        "the MR of swl-bump, merges into release, not master",
    );
    assert_eq!((t.refs(), t.opened()), (refs, 2));
}

#[test]
fn bump_leaves_an_input_that_does_not_move_forward() {
    let t = Bump::new("bump-rewritten");
    let x1 = t.locked("master", "fork");
    // The fork's branch rewritten, zwanenzang's moved on.
    let zwanenzang = t.f.forge_repo("zwanenzang");
    let other = t.f.git(
        &zwanenzang,
        &["commit-tree", "master^{tree}", "-m", "rewritten"],
    );
    t.f.git(
        &zwanenzang,
        &["update-ref", "refs/heads/swan-lake-current/x", &other],
    );
    let left = format!(
        "fork: not bumped: {} -> {} (swan-lake-current/x) is not a forward move, the new \
         rev does not descend from the locked one; left at {}",
        short(&x1),
        short(&other),
        short(&x1)
    );
    let log = t.bump();
    assert!(log.contains(&left), "{log}");
    assert!(log.contains("nothing to bump"), "{log}");
    let z2 = t.f.commit_on_forge("zwanenzang", "master", "z2");
    let log = t.bump();
    assert!(log.contains(&left), "{log}");
    assert_eq!(t.locked(BRANCH, "zwanenzang"), z2);
    assert_eq!(t.locked(BRANCH, "fork"), x1);
    let message = t.f.git(
        &t.f.forge_repo(COMMON),
        &["log", "-1", "--format=%B", BRANCH],
    );
    assert!(
        message.contains(&format!(
            "- fork: left at {}: {} is not a forward move",
            short(&x1),
            short(&other)
        )),
        "{message}"
    );
}

#[test]
fn bump_goes_on_from_its_mr_as_master_moves() {
    let t = Bump::new("bump-master");
    let z2 = t.f.commit_on_forge("zwanenzang", "master", "z2");
    t.bump();
    // A commit of someone else on the MR.
    let dir = t.f.clone_elsewhere(COMMON, "helper");
    t.f.git(&dir, &["checkout", "-q", BRANCH]);
    fs::write(dir.join("fix.txt"), "fix").unwrap();
    t.f.git(&dir, &["add", "fix.txt"]);
    t.f.git(&dir, &["commit", "-qm", "adapt to z2"]);
    t.f.git(&dir, &["push", "-q", "origin", BRANCH]);
    let fixed = t.rev(COMMON, BRANCH);

    // Master moved the same input by itself: flake.lock conflicts.
    let z3 = t.f.commit_on_forge("zwanenzang", "master", "z3");
    t.f.git(&dir, &["checkout", "-qB", "by-hand", "origin/master"]);
    stdout(&t.f.nix(&dir, &["flake", "update", "zwanenzang"]));
    t.f.git(&dir, &["commit", "-qam", "zwanenzang by hand"]);
    t.f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
    let master = t.rev(COMMON, "master");
    let x2 =
        t.f.commit_on_forge("zwanenzang", "swan-lake-current/x", "x2");
    t.bump();
    let tip = t.rev(COMMON, BRANCH);
    let common = t.f.forge_repo(COMMON);
    assert_eq!(
        t.f.git(&common, &["log", "-1", "--format=%P", &tip]),
        format!("{fixed} {master}")
    );
    assert_ne!(z2, z3);
    assert_eq!(t.locked(&tip, "zwanenzang"), z3);
    assert_eq!(t.locked(&tip, "fork"), x2);
    assert_eq!(
        t.f.git(&common, &["show", &format!("{tip}:fix.txt")]),
        "fix"
    );
    assert_eq!(t.opened(), 1);
    t.check(&tip);

    // A conflict in another file is for whoever works on it.
    t.f.git(&dir, &["fetch", "-q", "origin"]);
    t.f.git(&dir, &["checkout", "-qB", "other", "origin/master"]);
    fs::write(dir.join("fix.txt"), "another").unwrap();
    t.f.git(&dir, &["add", "fix.txt"]);
    t.f.git(&dir, &["commit", "-qm", "another fix"]);
    t.f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
    let refs = t.refs();
    failed(
        &t.run(&[], &[]),
        2,
        "conflicts with master in fix.txt: merge master into it, push it, then rerun swl bump",
    );
    assert_eq!(t.refs(), refs);
}

#[test]
fn bump_updates_the_agit_mr_of_a_user_without_write_access() {
    let t = Bump::new("bump-agit");
    t.f.agit(COMMON);
    *t.f.api.user.lock().unwrap() = Some(BOT.into());
    let bump = || stdout(&t.run(&[], &[("FAKE_FORGE_USER", BOT)]));
    let z2 = t.f.commit_on_forge("zwanenzang", "master", "z2");
    let log = bump();
    assert!(log.contains(&mention(COMMON, 1)), "{log}");
    let pull = "refs/pull/1/head";
    let first = t.rev(COMMON, pull);
    assert_eq!(t.locked(&first, "zwanenzang"), z2);
    assert!(!t.refs().contains(&format!("refs/heads/{BRANCH}")));

    let log = bump();
    assert!(log.contains(&format!("{COMMON}#1 is up to date")), "{log}");
    assert_eq!(t.rev(COMMON, pull), first);

    let x2 =
        t.f.commit_on_forge("zwanenzang", "swan-lake-current/x", "x2");
    bump();
    assert_eq!(t.rev(COMMON, &format!("{pull}^")), first);
    assert_eq!(t.locked(pull, "fork"), x2);
    assert!(!t.refs().contains("refs/pull/2/"), "{}", t.refs());
    t.check(&t.rev(COMMON, pull));
}
