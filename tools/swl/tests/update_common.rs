//! `swl ci start-updates` and `swl ci update-common` on a disposable forge.

mod support;

use std::{fs, process::Output, thread, time::Duration};

use support::{Forge, TOKEN, failed, stdout, text};

const BRANCH: &str = "update-common";

struct World {
    f: Forge,
}

impl World {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        f.declare_common("master");
        f.follow_pull_refs("swan-lake");
        f.api.make_private("swan-lake");
        Self { f }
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
        self.f.git(&self.f.forge_repo("swan-lake"), args)
    }

    fn locked(&self, rev: &str) -> String {
        let lock = self.git(&["show", &format!("{rev}:flake.lock")]);
        let lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
        lock["nodes"]["common"]["locked"]["rev"]
            .as_str()
            .unwrap()
            .into()
    }

    /// The state and title of the MR `n`, if there is one.
    fn mr(&self, n: u64) -> Option<(String, String)> {
        let path = format!("/api/v1/repos/binarin/swan-lake/pulls/{n}");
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
