//! `swl ci start-updates`, `update-common` and `update-zwanenzang` on a
//! disposable forge.

mod support;

use std::{fs, process::Output, thread, time::Duration};

use support::{COMMON_FLAKE, Forge, TOKEN, failed, stdout, text};

const BRANCH: &str = "update-common";

struct World {
    f: Forge,
    /// The repo that gets the MR.
    repo: &'static str,
    /// Its input that moves.
    input: &'static str,
}

impl World {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        f.declare_common("master");
        f.follow_pull_refs("swan-lake");
        f.api.make_private("swan-lake");
        Self {
            f,
            repo: "swan-lake",
            input: "common",
        }
    }

    /// Common, which locks zwanenzang from GitHub.
    fn zwanenzang(name: &str) -> Self {
        let f = Forge::new(name);
        f.follow_pull_refs("swan-lake-common");
        // lock-entry takes only commits with a flake.lock, and nix writes
        // none for a flake without inputs.
        let dir = f.clone_elsewhere("zwanenzang", "lock");
        let lock = r#"{ "nodes": { "root": {} }, "root": "root", "version": 7 }"#;
        fs::write(dir.join("flake.lock"), lock).unwrap();
        f.git(&dir, &["add", "flake.lock"]);
        f.git(&dir, &["commit", "-qm", "lock"]);
        f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
        let dir = f.clone_elsewhere("swan-lake-common", "declare");
        let flake = COMMON_FLAKE.replace(
            "git+file://@FORGE@/binarin/zwanenzang",
            "github:binarin/zwanenzang/master",
        );
        fs::write(dir.join("flake.nix"), flake).unwrap();
        f.lock(&dir);
        f.git(&dir, &["commit", "-qam", "zwanenzang from GitHub"]);
        f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
        let w = Self {
            f,
            repo: "swan-lake-common",
            input: "zwanenzang",
        };
        w.mirror("zwanenzang");
        w
    }

    /// Swan-lake runs common's `branch` as its `common-next`; without one the
    /// slot is idle.
    fn run_experiment(&self, branch: Option<&str>) {
        let dir = self.f.clone_elsewhere("swan-lake", "slot");
        let next = match branch {
            Some(b) => format!("url = \"github:binarin/swan-lake-common/{b}\""),
            None => "follows = \"common\"".into(),
        };
        let flake = format!(
            "{{\n  inputs.common.url = \"github:binarin/swan-lake-common/master\";\n  \
             inputs.common-next.{next};\n  outputs = _: {{ }};\n}}\n"
        );
        fs::write(dir.join("flake.nix"), flake).unwrap();
        self.f.lock(&dir);
        self.f
            .git(&dir, &["commit", "-qam", &format!("slot: {branch:?}")]);
        self.f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
        fs::remove_dir_all(dir).unwrap();
    }

    /// `update-common` with GitHub's mirror.
    fn update_mirrored(&self) -> Output {
        let github = format!("file://{}", self.f.root.join("github").display());
        self.ci(
            &["update-common", "--timeout", "0", "--interval", "1"],
            &[("SWL_GITHUB_GIT", &github)],
        )
    }

    fn locked_next(&self, rev: &str) -> String {
        let lock = self.git(&["show", &format!("{rev}:flake.lock")]);
        let lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
        let key = lock["nodes"]["root"]["inputs"]["common-next"].as_str();
        let node = &lock["nodes"][key.unwrap()];
        node["locked"]["rev"].as_str().unwrap().into()
    }

    /// GitHub gets what the forge has of `repo`.
    fn mirror(&self, repo: &str) {
        let github = self.f.root.join(format!("github/binarin/{repo}.git"));
        fs::create_dir_all(&github).unwrap();
        self.f.git(&github, &["init", "-q", "--bare"]);
        let forge = self.f.forge_repo(repo).display().to_string();
        self.f.git(
            &github,
            &["fetch", "-q", &forge, "+refs/heads/*:refs/heads/*"],
        );
    }

    fn update_zwanenzang(&self, timeout: &str) -> Output {
        let github = format!("file://{}", self.f.root.join("github").display());
        self.ci(
            &["update-zwanenzang", "--timeout", timeout, "--interval", "1"],
            &[
                ("SWL_GITHUB_GIT", &github),
                ("GITHUB_REPOSITORY", "binarin/swan-lake-common"),
            ],
        )
    }

    fn ci(&self, args: &[&str], more: &[(&str, &str)]) -> Output {
        let forge = format!("file://{}", self.f.forge.display());
        let mut env = vec![
            ("SWL_FORGE_TOKEN", TOKEN),
            ("SWL_FJ_KEYS", "/none"),
            ("SWL_FORGE_GIT", forge.as_str()),
            ("GITHUB_REPOSITORY", "binarin/swan-lake"),
            ("SWL_LOG", "debug"),
        ];
        env.extend(more);
        let out = self
            .f
            .swl_env(&self.f.root, &[&["ci"], args].concat(), &env);
        assert!(!text(&out).contains(TOKEN));
        out
    }

    fn update(&self) -> String {
        let out = self.ci(&["update-common"], &[]);
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    }

    fn git(&self, args: &[&str]) -> String {
        self.f.git(&self.f.forge_repo(self.repo), args)
    }

    fn locked(&self, rev: &str) -> String {
        let lock = self.git(&["show", &format!("{rev}:flake.lock")]);
        let lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
        lock["nodes"][self.input]["locked"]["rev"]
            .as_str()
            .unwrap()
            .into()
    }

    /// The state and title of the MR `n`, if there is one.
    fn mr(&self, n: u64) -> Option<(String, String)> {
        let path = format!("/api/v1/repos/binarin/{}/pulls/{n}", self.repo);
        let body = self.f.api.responses.lock().unwrap().get(&path).cloned()?;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let field = |k: &str| v[k].as_str().unwrap().to_string();
        Some((field("state"), field("title")))
    }
}

#[test]
fn update_common_keeps_one_commit_on_master_in_one_mr() {
    let w = World::new("update-common");
    let c2 = w.f.commit_on_forge("swan-lake-common", "master", "c2");
    assert!(
        text(&w.ci(&["update-common", "--dry-run"], &[])).contains("would open an MR"),
        "dry run"
    );
    assert!(w.mr(1).is_none());

    let who = [
        ("GIT_AUTHOR_NAME", "A Person"),
        ("GIT_AUTHOR_EMAIL", "person@example.org"),
        ("GIT_COMMITTER_NAME", "A Person"),
        ("GIT_COMMITTER_EMAIL", "person@example.org"),
    ];
    stdout(&w.ci(&["update-common"], &who));
    assert_eq!(w.locked(BRANCH), c2);
    assert_eq!(
        w.git(&["log", "--format=%ae %ce %s", "master..update-common"]),
        format!(
            "person@example.org person@example.org flake.lock: common at {}",
            &c2[..12]
        )
    );
    assert_eq!(
        w.git(&["diff", "--name-only", "master", BRANCH]),
        "flake.lock"
    );
    let open = Some(("open".into(), "flake.lock: update common".into()));
    assert_eq!(w.mr(1), open);

    // Nothing new.
    let head = w.git(&["rev-parse", BRANCH]);
    w.update();
    assert_eq!(w.git(&["rev-parse", BRANCH]), head);

    // Both masters move on.
    let c3 = w.f.commit_on_forge("swan-lake-common", "master", "c3");
    w.f.commit_on_forge("swan-lake", "master", "consumer-2");
    w.update();
    assert_eq!(w.locked(BRANCH), c3);
    assert_eq!(
        w.git(&["rev-parse", "update-common~"]),
        w.git(&["rev-parse", "master"])
    );
    assert_eq!(w.mr(1), open);
    assert!(w.mr(2).is_none());
}

#[test]
fn update_common_leaves_a_branch_with_someone_elses_commit() {
    let w = World::new("update-common-foreign");
    w.f.commit_on_forge("swan-lake-common", "master", "c2");
    w.update();
    let dir = w.f.clone_elsewhere("swan-lake", "fix");
    w.f.git(&dir, &["checkout", "-q", BRANCH]);
    fs::write(dir.join("value.txt"), "fixed").unwrap();
    let ours = w.git(&["rev-parse", BRANCH]);
    w.f.commit_on_forge("swan-lake-common", "master", "c3");
    // A fix on top, and one amended into the commit, its message kept.
    for how in [&["-m", "fix"][..], &["--amend", "--no-edit"]] {
        w.f.git(&dir, &["reset", "-q", "--soft", &ours]);
        w.f.git(&dir, &[&["commit", "-qa"], how].concat());
        w.f.git(&dir, &["push", "-qf", "origin", BRANCH]);
        let head = w.git(&["rev-parse", BRANCH]);
        let out = w.update();
        assert!(out.contains("not this command's"), "{out}");
        assert_eq!(w.git(&["rev-parse", BRANCH]), head);
        assert_eq!(w.mr(1).unwrap().0, "open");
    }
}

#[test]
fn update_common_closes_the_mr_once_master_locks_the_tip() {
    let w = World::new("update-common-current");
    let out = w.update();
    assert!(out.contains("master locks"), "{out}");
    assert!(w.mr(1).is_none());

    w.f.commit_on_forge("swan-lake-common", "master", "c2");
    w.update();
    w.f.bump_common(&[]);
    w.update();
    assert_eq!(w.mr(1).unwrap().0, "closed");

    // The branch is still there; the next commit of common has a new MR.
    let c3 = w.f.commit_on_forge("swan-lake-common", "master", "c3");
    w.update();
    assert_eq!(w.locked(BRANCH), c3);
    assert_eq!(w.mr(2).unwrap().0, "open");
}

#[test]
fn update_common_never_moves_back() {
    let w = World::new("update-common-late");
    let common = w.f.forge_repo("swan-lake-common");
    let c2 = w.f.commit_on_forge("swan-lake-common", "master", "c2");
    let c3 = w.f.commit_on_forge("swan-lake-common", "master", "c3");
    w.update();
    let head = w.git(&["rev-parse", BRANCH]);
    // As a run sees common that read its master before c3 landed.
    w.f.git(&common, &["update-ref", "refs/heads/master", &c2]);
    w.update();
    assert_eq!(w.git(&["rev-parse", BRANCH]), head);
    assert_eq!(w.locked(BRANCH), c3);

    // The branch moves after it was read: the list of MRs is asked for
    // between that and the push.
    w.f.git(&common, &["update-ref", "refs/heads/master", &c3]);
    w.f.commit_on_forge("swan-lake-common", "master", "c4");
    let list = "repos/binarin/swan-lake/pulls?state=open&limit=50&page=1";
    w.f.api.delay(list, Duration::from_secs(2));
    let fix = w.git(&["rev-parse", "master"]);
    let out = thread::scope(|t| {
        let run = t.spawn(|| w.ci(&["update-common"], &[]));
        while w.f.api.delayed.lock().unwrap().is_empty() && !run.is_finished() {
            thread::sleep(Duration::from_millis(20));
        }
        w.git(&["update-ref", &format!("refs/heads/{BRANCH}"), &fix]);
        run.join().unwrap()
    });
    failed(&out, 2, "stale info");
    assert_eq!(w.git(&["rev-parse", BRANCH]), fix);
}

#[test]
fn update_zwanenzang_waits_until_github_has_the_commit() {
    const BRANCH: &str = "update-zwanenzang";
    let w = World::zwanenzang("update-zwanenzang");
    let z2 = w.f.commit_on_forge("zwanenzang", "master", "z2");
    let out = w.update_zwanenzang("0");
    failed(&out, 2, &format!("does not have {}", &z2[..12]));
    assert!(w.git(&["branch", "--list", BRANCH]).is_empty());
    assert!(w.mr(1).is_none());

    let out = thread::scope(|t| {
        let run = t.spawn(|| w.update_zwanenzang("600"));
        thread::sleep(Duration::from_secs(2));
        w.mirror("zwanenzang");
        run.join().unwrap()
    });
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(w.locked(BRANCH), z2);
    assert_eq!(
        w.git(&["log", "--format=%s", &format!("master..{BRANCH}")]),
        format!("flake.lock: zwanenzang at {}", &z2[..12])
    );
    assert_eq!(
        w.git(&["diff", "--name-only", "master", BRANCH]),
        "flake.lock"
    );
    let title = "flake.lock: update zwanenzang".to_string();
    assert_eq!(w.mr(1), Some(("open".into(), title.clone())));

    // The next commit replaces this one, in the same MR.
    let z3 = w.f.commit_on_forge("zwanenzang", "master", "z3");
    w.mirror("zwanenzang");
    stdout(&w.update_zwanenzang("0"));
    assert_eq!(w.locked(BRANCH), z3);
    assert_eq!(
        w.git(&["rev-list", "--count", &format!("master..{BRANCH}")]),
        "1"
    );

    // Master gets there another way.
    w.git(&["update-ref", "refs/heads/master", BRANCH]);
    stdout(&w.update_zwanenzang("0"));
    assert_eq!(w.mr(1), Some(("closed".into(), title)));
    assert!(w.mr(2).is_none());
}

#[test]
fn a_running_experiment_has_an_mr_of_its_own() {
    const NEXT: &str = "update-common-next";
    const EXPERIMENT: &str = "experiment/x";
    let w = World::new("update-common-next");
    w.f.commit_on_forge("swan-lake-common", EXPERIMENT, "e1");
    w.run_experiment(Some(EXPERIMENT));
    w.mirror("swan-lake-common");
    stdout(&w.update_mirrored());
    assert!(w.mr(1).is_none());

    // The mirror lags: the MR of common comes all the same.
    let c2 = w.f.commit_on_forge("swan-lake-common", "master", "c2");
    let e2 = w.f.commit_on_forge("swan-lake-common", EXPERIMENT, "e2");
    let out = w.update_mirrored();
    failed(&out, 2, &format!("does not have {}", &e2[..12]));
    assert_eq!(w.locked(BRANCH), c2);
    assert_eq!(w.mr(1).unwrap().1, "flake.lock: update common");
    assert!(w.mr(2).is_none());

    w.mirror("swan-lake-common");
    stdout(&w.update_mirrored());
    let open = Some(("open".into(), "flake.lock: update common-next".into()));
    assert_eq!(w.mr(2), open);
    assert_eq!(w.locked_next(NEXT), e2);
    assert_eq!(w.locked(NEXT), w.locked("master"));
    assert_eq!(
        w.git(&["log", "--format=%s", &format!("master..{NEXT}")]),
        format!("flake.lock: common-next at {}", &e2[..12])
    );

    // Somebody works on the MR of common; the experiment goes on.
    w.git(&["update-ref", "refs/heads/update-common", NEXT]);
    let e3 = w.f.commit_on_forge("swan-lake-common", EXPERIMENT, "e3");
    w.mirror("swan-lake-common");
    let out = w.update_mirrored();
    assert!(text(&out).contains("not this command's"), "{}", text(&out));
    assert!(out.status.success());
    assert_eq!(w.locked_next(NEXT), e3);
    assert_eq!(w.mr(2), open);
    assert!(w.mr(3).is_none());

    // The experiment ends: first its branch, then the consumer's slot.
    w.f.git(
        &w.f.forge_repo("swan-lake-common"),
        &["update-ref", "-d", &format!("refs/heads/{EXPERIMENT}")],
    );
    let out = stdout(&w.update_mirrored());
    assert!(out.contains("has no experiment/x any more"), "{out}");
    assert_eq!(w.mr(2).unwrap().0, "closed");
    assert_eq!(w.git(&["branch", "--list", NEXT]), "");
    assert_eq!(w.mr(1).unwrap().0, "open");
    w.run_experiment(None);
    stdout(&w.update_mirrored());

    // Another one in the same slot.
    w.f.commit_on_forge("swan-lake-common", "experiment/y", "y1");
    w.run_experiment(Some("experiment/y"));
    let y2 =
        w.f.commit_on_forge("swan-lake-common", "experiment/y", "y2");
    w.mirror("swan-lake-common");
    stdout(&w.update_mirrored());
    assert_eq!(w.locked_next(NEXT), y2);
    assert_eq!(w.mr(3).unwrap().0, "open");
    w.run_experiment(None);
    stdout(&w.update_mirrored());
    assert_eq!(w.mr(3).unwrap().0, "closed");
}

#[test]
fn start_updates_starts_commons_own_workflow() {
    let w = World::new("start-updates-common");
    for file in ["update-common.yaml", "update-zwanenzang.yaml"] {
        let path = format!(".forgejo/workflows/{file}");
        w.f.commit_file_on_forge("swan-lake-common", "master", &path, "on: x");
    }
    let out = w.ci(&["start-updates", "swan-lake-common"], &[]);
    assert!(
        stdout(&out).contains("swan-lake-common: started update-zwanenzang.yaml"),
        "{}",
        text(&out)
    );
}

#[test]
fn start_updates_goes_on_past_a_consumer_that_fails() {
    let w = World::new("start-updates");
    let consumers = ["nixos-config", "beaking-cove", "swan-lake"];
    for repo in &consumers[..2] {
        w.f.add_consumer(repo);
    }
    let start = || w.ci(&[&["start-updates"], &consumers[..]].concat(), &[]);
    let workflow = ".forgejo/workflows/update-common.yaml";
    w.f.commit_file_on_forge("swan-lake", "master", workflow, "on: x");
    let out = start();
    assert!(out.status.success(), "{}", text(&out));
    for line in [
        "warning: nixos-config: has no update-common.yaml",
        "warning: beaking-cove: has no update-common.yaml",
        "swan-lake: started update-common.yaml",
    ] {
        assert!(text(&out).contains(line), "{}", text(&out));
    }

    w.f.api.refuse_rerun("nixos-config", true);
    let out = start();
    failed(&out, 1, "nixos-config: could not start update-common.yaml");
    assert!(text(&out).contains("swan-lake: started"), "{}", text(&out));
}
