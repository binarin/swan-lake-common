//! A consumer that declares common at its master: its MR locks the commit
//! of common's open MR, and depends on it.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use support::{Forge, TOKEN, failed, mr_run, stdout, text};

struct Change {
    f: Forge,
    keys: String,
}

impl Change {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        f.declare_common("master");
        f.follow_pull_refs("swan-lake-common");
        f.follow_pull_refs("swan-lake");
        let keys = f.login().display().to_string();
        Self { f, keys }
    }

    fn swl(&self, dir: &Path, args: &[&str]) -> Output {
        self.swl_env(dir, args, &[])
    }

    fn swl_env(&self, dir: &Path, args: &[&str], more: &[(&str, &str)]) -> Output {
        let forge = format!("file://{}", self.f.forge.display());
        let mut env = vec![
            ("SWL_FJ_KEYS", self.keys.as_str()),
            ("SWL_FORGE_GIT", forge.as_str()),
        ];
        env.extend(more);
        self.f.swl_env(dir, args, &env)
    }

    /// A workspace of a change in both repos, and its two checkouts.
    fn workspace(&self) -> (PathBuf, PathBuf) {
        let work = self.f.root.join("work");
        fs::create_dir_all(&work).unwrap();
        stdout(&self.swl(
            &work,
            &["start", "SL-0010-x", "swan-lake", "swan-lake-common@common"],
        ));
        let ws = work.join("SL-0010-x");
        let (consumer, common) = (ws.join("swan-lake"), ws.join("swan-lake-common@common"));
        self.commit(&common, "value.txt", "c2");
        self.commit(&consumer, "value.txt", "consumer-2");
        (consumer, common)
    }

    fn commit(&self, dir: &Path, file: &str, value: &str) -> String {
        fs::write(dir.join(file), value).unwrap();
        self.f.git(dir, &["add", file]);
        self.f.git(dir, &["commit", "-qm", value]);
        self.head(dir)
    }

    fn head(&self, dir: &Path) -> String {
        self.f.git(dir, &["rev-parse", "HEAD"])
    }

    fn locked(&self, dir: &Path) -> String {
        let lock: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("flake.lock")).unwrap()).unwrap();
        lock["nodes"]["common"]["locked"]["rev"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn dependencies(&self, mr: &str) -> Vec<(String, u64)> {
        let all = self.f.api.dependencies.lock().unwrap();
        all.get(mr).cloned().unwrap_or_default()
    }

    /// The consumer's branch checked out as CI does.
    fn ci_checkout(&self, name: &str, branch: &str) -> PathBuf {
        let dir = self.f.clone_elsewhere("swan-lake", name);
        self.f
            .git(&dir, &["checkout", "-q", &format!("origin/{branch}")]);
        dir
    }

    fn ci(&self, dir: &Path, args: &[&str], more: &[(&str, &str)]) -> Output {
        let mut env = vec![
            ("GITHUB_EVENT_NAME", "pull_request"),
            ("GITHUB_BASE_REF", "master"),
            ("GITHUB_REPOSITORY", "binarin/swan-lake"),
        ];
        env.extend(more);
        self.swl_env(dir, &[&["ci"], args].concat(), &env)
    }

    /// `value` of the checkout as a job evaluates it after `ci env`, and the
    /// common it was told.
    fn built(&self, dir: &Path, snapshot: Option<&str>, event: &str) -> (String, String) {
        let job = self.f.root.join("job");
        let _ = fs::remove_dir_all(&job);
        fs::create_dir_all(&job).unwrap();
        let path = |n: &str| job.join(n).display().to_string();
        let (p, e, t) = (path("path"), path("env"), path(""));
        let env = [
            ("GITHUB_EVENT_NAME", event),
            ("GITHUB_PATH", p.as_str()),
            ("GITHUB_ENV", e.as_str()),
            ("RUNNER_TEMP", t.as_str()),
        ];
        let out = match snapshot {
            None => self.ci(dir, &["env"], &env),
            Some(s) => {
                fs::write(job.join("snapshot"), s).unwrap();
                self.ci(dir, &["env", "--snapshot", &path("snapshot")], &env)
            }
        };
        stdout(&out);
        let bin = fs::read_to_string(&p).unwrap();
        let common = fs::read_to_string(&e).unwrap();
        let mut c = std::process::Command::new(Path::new(bin.trim()).join("nix"));
        self.f.env(&mut c, &self.f.base_path);
        let value = c
            .current_dir(dir)
            .args(["eval", "--raw", ".#value"])
            .output()
            .unwrap();
        (
            stdout(&value),
            common
                .trim()
                .strip_prefix("SWL_COMMON=")
                .unwrap()
                .to_string(),
        )
    }

    /// Common's MR 1 merged with a merge commit.
    fn merge_common(&self) {
        let dir = self.f.clone_elsewhere("swan-lake-common", "merge");
        self.f.git(
            &dir,
            &["merge", "-q", "--no-ff", "-m", "merge", "origin/sl-0010-x"],
        );
        self.f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
        let head = self.head(&dir);
        fs::remove_dir_all(&dir).unwrap();
        self.f.api.set_pr(
            "swan-lake-common",
            1,
            "merged",
            "sl-0010-x",
            &head,
            Some(&head),
        );
    }
}

#[test]
fn publish_locks_the_commit_of_the_common_mr_and_depends_on_it() {
    let s = Change::new("common-mr-publish");
    let (consumer, common) = s.workspace();
    let ws = consumer.parent().unwrap().to_path_buf();
    let base = s.locked(&consumer);

    let before = stdout(&s.swl(&ws, &["status"]));
    assert!(before.contains("swl publish swan-lake"), "{before}");

    let out = text(&s.swl(&ws, &["publish", "swan-lake"]));
    assert!(out.contains("depends on swan-lake-common#1"), "{out}");
    assert_eq!(s.locked(&consumer), s.head(&common));
    assert_ne!(s.locked(&consumer), base);
    assert!(!consumer.join("swl.toml").exists());
    assert_eq!(
        s.dependencies("swan-lake#1"),
        [("binarin/swan-lake-common".to_string(), 1)]
    );
    let opened = s.f.api.writes();
    assert!(!opened.iter().any(|w| w.contains("WIP:")), "{opened:?}");

    // Nothing to do; then a new commit of common.
    let head = s.head(&consumer);
    stdout(&s.swl(&ws, &["publish", "swan-lake"]));
    assert_eq!(s.head(&consumer), head);
    let c3 = s.commit(&common, "value.txt", "c3");
    let out = stdout(&s.swl(&ws, &["status"]));
    assert!(
        out.contains("changed, not at the commit in flake.lock: common"),
        "{out}"
    );
    stdout(&s.swl(&ws, &["publish", "swan-lake"]));
    assert_eq!(s.locked(&consumer), c3);
    assert_eq!(s.dependencies("swan-lake#1").len(), 1);

    // The consumer waits for common, also when only its landing job fails.
    let consumer_head = s.head(&consumer);
    s.f.api.set_status("swan-lake-common", &c3, "success");
    s.f.api.set_statuses(
        "swan-lake",
        &consumer_head,
        &[
            ("checks / build", "success"),
            ("checks / common landing", "failure"),
        ],
    );
    for args in [&["status"][..], &["status", "swan-lake#1"]] {
        let out = stdout(&s.swl(&ws, args));
        assert!(
            out.contains("wait for swan-lake-common#1 (merge swan-lake-common#1)"),
            "{out}"
        );
        assert!(out.contains("flake.lock: common at"), "{out}");
    }
    stdout(&s.swl(&ws, &["ls"]));

    // Common merged: the job is to run again.
    let open = s.f.api.responses.lock().unwrap().clone();
    s.merge_common();
    let out = stdout(&s.swl(&ws, &["status"]));
    assert!(out.contains("rerun the landing job of CI"), "{out}");
    *s.f.api.responses.lock().unwrap() = open;

    // Another machine starts from the MR, by the dependency or the branch.
    for dir in [&consumer, &common] {
        s.f.git(dir, &["checkout", "-q", "--detach"]);
    }
    for (n, by_branch) in [("a", false), ("b", true)] {
        if by_branch {
            s.f.api.dependencies.lock().unwrap().clear();
        }
        let dir = s.f.root.join("work").join(n);
        stdout(&s.swl(
            &s.f.root,
            &[
                "start",
                "swan-lake#1",
                "--workspace",
                &dir.display().to_string(),
            ],
        ));
        assert_eq!(s.head(&dir.join("swan-lake-common@common")), c3);
        assert_eq!(s.head(&dir.join("swan-lake")), consumer_head);
        for repo in ["swan-lake", "swan-lake-common@common"] {
            s.f.git(&dir.join(repo), &["checkout", "-q", "--detach"]);
        }
    }
}

#[test]
fn publish_says_when_the_login_may_not_set_the_dependency() {
    let s = Change::new("common-mr-no-right");
    let (consumer, _) = s.workspace();
    s.f.api
        .undependable
        .lock()
        .unwrap()
        .insert("swan-lake".into());
    let out = text(&s.swl(&consumer, &["publish", "swan-lake"]));
    assert!(out.contains("CI's swl ci link sets it"), "{out}");
    assert!(s.dependencies("swan-lake#1").is_empty());
}

#[test]
fn publish_refuses_a_swl_toml_and_a_common_behind_the_lock() {
    let s = Change::new("common-mr-refusals");
    let (consumer, common) = s.workspace();
    fs::write(
        consumer.join("swl.toml"),
        "[inputs.common]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    )
    .unwrap();
    failed(
        &s.swl(&consumer, &["publish", "swan-lake"]),
        2,
        "swan-lake: swl.toml: remove it; flake.lock alone names the commits of the inputs",
    );
    fs::rename(consumer.join("swl.toml"), common.join("swl.toml")).unwrap();
    failed(
        &s.swl(&consumer, &["publish", "swan-lake"]),
        2,
        "swl.toml: remove it",
    );
    fs::remove_file(common.join("swl.toml")).unwrap();

    // Common's branch without what the consumer's master locks.
    s.f.commit_on_forge("swan-lake-common", "master", "newer");
    s.f.declare_common("master");
    s.f.git(&consumer, &["fetch", "-q", "origin"]);
    s.f.git(&consumer, &["rebase", "-q", "origin/master"]);
    failed(
        &s.swl(&consumer, &["publish", "swan-lake"]),
        2,
        "rebase it onto origin/master",
    );
    assert_eq!(s.head(&common), s.f.git(&common, &["rev-parse", "@"]));
    assert!(s.f.api.writes().is_empty());
}

#[test]
fn publish_opens_zwanenzangs_mr_and_leaves_commons_lock_to_the_bump() {
    let s = Change::new("common-mr-zwanenzang");
    let (consumer, common) = s.workspace();
    let ws = consumer.parent().unwrap().to_path_buf();
    stdout(&s.swl(
        &ws,
        &[
            "ws",
            "add",
            "zwanenzang@zwanenzang",
            "--branch",
            "sl-0010-x",
        ],
    ));
    let zw = s.commit(&ws.join("zwanenzang@zwanenzang"), "value.txt", "z2");
    let common_lock = fs::read_to_string(common.join("flake.lock")).unwrap();

    let out = stdout(&s.swl(&ws, &["publish", "swan-lake"]));
    assert!(
        out.contains("swan-lake-common's flake.lock is unchanged: once zwanenzang#1 has merged"),
        "{out}"
    );
    assert_eq!(
        s.f.git(
            &s.f.forge_repo("zwanenzang"),
            &["rev-parse", "refs/pull/1/head"]
        ),
        zw
    );
    assert_eq!(
        fs::read_to_string(common.join("flake.lock")).unwrap(),
        common_lock
    );
    let lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(consumer.join("flake.lock")).unwrap()).unwrap();
    assert!(!lock.to_string().contains(&zw), "{lock}");
    assert_eq!(s.locked(&consumer), s.head(&common));
    let opened = s.f.api.writes();
    assert!(!opened.iter().any(|w| w.contains("WIP:")), "{opened:?}");
}

#[test]
fn ci_builds_with_common_as_it_will_be_merged() {
    let s = Change::new("common-mr-ci");
    let (consumer, common) = s.workspace();
    s.commit(&common, "own.txt", "own");
    stdout(&s.swl(&consumer, &["publish", "swan-lake"]));
    let locked = s.head(&common);
    let ci = s.ci_checkout("ci", "sl-0010-x");

    // Common's master has nothing new: the locked commit has it all.
    let (value, flake) = s.built(&ci, None, "pull_request");
    assert_eq!(value, "consumer-2+c2+z1");
    assert!(flake.contains(&format!("?rev={locked}")), "{flake}");
    failed(&s.ci(&ci, &["landing-check"], &[]), 1, "merge its MR first");
    stdout(&s.ci(&ci, &["lock-check"], &[]));
    stdout(&s.swl_env(
        &ci,
        &["check"],
        &[
            ("GITHUB_EVENT_NAME", "pull_request"),
            ("GITHUB_BASE_REF", "master"),
        ],
    ));

    // Common's master moves on: a merge that every job makes alike.
    s.f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "other");
    let snapshot = stdout(&s.ci(&ci, &["snapshot"], &[]));
    let (value, first) = s.built(&ci, Some(&snapshot), "pull_request");
    assert_eq!(value, "consumer-2+c2+z1");
    let (_, second) = s.built(&ci, Some(&snapshot), "pull_request");
    let rev = |f: &str| f.split_once("?rev=").unwrap().1.to_string();
    assert_eq!(rev(&first), rev(&second));
    let (repo, _) = second
        .strip_prefix("git+file://")
        .and_then(|f| f.split_once('?'))
        .unwrap();
    let files =
        s.f.git(Path::new(repo), &["ls-tree", "--name-only", &rev(&second)]);
    assert!(files.contains("other.txt") && files.contains("own.txt"));

    // On master the lock is built as it is.
    let (_, flake) = s.built(&ci, None, "push");
    assert!(flake.contains(&format!("?rev={locked}")), "{flake}");

    // A conflict: the locked commit alone, and it says so.
    s.f.commit_on_forge("swan-lake-common", "master", "conflicting");
    let out = s.ci(&ci, &["snapshot"], &[]);
    assert!(text(&out).contains("NOT merged"), "{}", text(&out));
    let (value, _) = s.built(&ci, Some(&stdout(&out)), "pull_request");
    assert_eq!(value, "consumer-2+c2+z1");
}

/// Common's commits come from the forge alone: nothing else serves the
/// GitHub sources that the consumer declares.
#[test]
fn ci_builds_a_running_experiment_as_locked_and_an_idle_slot_with_common() {
    let s = Change::new("common-mr-next");
    let exp =
        s.f.commit_on_forge("swan-lake-common", "sl-0753-exp", "exp");
    let ci = s.ci_checkout("ci", "master");
    let flake = fs::read_to_string(ci.join("flake.nix")).unwrap();
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(ci.join("flake.lock")).unwrap()).unwrap();
    let mut declare = |decl: &str, edge: serde_json::Value| {
        let flake = flake
            .replace(
                "  outputs",
                &format!("  inputs.common-next.{decl};\n  outputs"),
            )
            .replace("self, common,", "self, common, common-next,")
            .replace(
                "common.zw;",
                "common.zw + \"+\" + common-next.value + \"+\" + common-next.zw;",
            );
        fs::write(ci.join("flake.nix"), flake).unwrap();
        lock["nodes"]["root"]["inputs"]["common-next"] = edge.clone();
        if let Some(node) = edge.as_str() {
            let mut next = lock["nodes"]["common"].clone();
            next["original"]["ref"] = "sl-0753-exp".into();
            next["locked"]["rev"] = exp.as_str().into();
            lock["nodes"][node] = next;
        }
        let text = serde_json::to_string_pretty(&lock).unwrap() + "\n";
        fs::write(ci.join("flake.lock"), text).unwrap();
        s.f.git(&ci, &["commit", "-qam", decl]);
    };
    declare("follows = \"common\"", serde_json::json!(["common"]));
    let snapshot = stdout(&s.ci(&ci, &["snapshot"], &[]));
    for (snapshot, event) in [(Some(snapshot.as_str()), "pull_request"), (None, "push")] {
        let (value, _) = s.built(&ci, snapshot, event);
        assert_eq!(value, "consumer-1+c1+z1+c1+z1", "{event}");
    }
    let url = "url = \"github:binarin/swan-lake-common/sl-0753-exp\"";
    declare(url, "common-next".into());
    let snapshot = stdout(&s.ci(&ci, &["snapshot"], &[]));
    for (snapshot, event) in [(Some(snapshot.as_str()), "pull_request"), (None, "push")] {
        let (value, _) = s.built(&ci, snapshot, event);
        assert_eq!(value, "consumer-1+c1+z1+exp+z1", "{event}");
    }
}

#[test]
fn a_landed_common_passes_the_landing_check_and_a_step_back_does_not() {
    let s = Change::new("common-mr-landing");
    let (consumer, _) = s.workspace();
    stdout(&s.swl(&consumer, &["publish", "swan-lake"]));
    s.merge_common();
    let ci = s.ci_checkout("ci", "sl-0010-x");
    stdout(&s.ci(&ci, &["landing-check"], &[]));
    // Also for an MR that targets another branch.
    stdout(&s.ci(&ci, &["landing-check"], &[("GITHUB_BASE_REF", "other")]));

    // Master locks a newer common than the MR.
    s.f.commit_on_forge("swan-lake-common", "master", "newest");
    s.f.declare_common("master");
    let old = fs::read_to_string(ci.join("flake.lock")).unwrap();
    s.f.git(&ci, &["fetch", "-q", "origin"]);
    s.f.git(&ci, &["checkout", "-q", "origin/master"]);
    stdout(&s.ci(&ci, &["landing-check"], &[]));
    fs::write(ci.join("flake.lock"), old).unwrap();
    s.f.git(&ci, &["commit", "-qam", "an older common"]);
    failed(&s.ci(&ci, &["landing-check"], &[]), 1, "does not contain");

    // An entry that its commit does not give.
    let lock = fs::read_to_string(ci.join("flake.lock")).unwrap();
    fs::write(
        ci.join("flake.lock"),
        lock.replacen("\"narHash\": \"sha256-", "\"narHash\": \"sha256-A", 1),
    )
    .unwrap();
    failed(&s.ci(&ci, &["lock-check"], &[]), 1, "common");
}

#[test]
fn check_leaves_common_to_the_landing_check_and_refuses_the_rest() {
    let s = Change::new("common-mr-check");
    let check = |dir: &Path| s.swl(dir, &["check", "--event", "mr", "--base", "origin/base"]);
    let ci = s.ci_checkout("ci", "master");
    s.f.git(&ci, &["update-ref", "refs/remotes/origin/base", "HEAD"]);
    s.f.commit_on_forge("swan-lake-common", "master", "c2");
    s.f.declare_common("master");
    s.f.git(&ci, &["pull", "-q", "origin", "master"]);
    let out = stdout(&check(&ci));
    assert!(out.contains("swl ci landing-check"), "{out}");
    stdout(&s.swl(&ci, &["check", "--event", "master"]));
    stdout(&s.ci(&ci, &["landing-check", "--base", "origin/base"], &[]));

    // Another input's change is still judged.
    let path = ci.join("flake.lock");
    let text = fs::read_to_string(&path).unwrap();
    let mut lock: serde_json::Value = serde_json::from_str(&text).unwrap();
    lock["nodes"]["extra"] = lock["nodes"]["zwanenzang"].clone();
    lock["nodes"]["root"]["inputs"]["extra"] = "extra".into();
    fs::write(&path, serde_json::to_string_pretty(&lock).unwrap() + "\n").unwrap();
    s.f.git(&ci, &["commit", "-qam", "extra"]);
    failed(&check(&ci), 1, "extra: the root input was added");
    s.f.git(&ci, &["reset", "-q", "--hard", "HEAD^"]);

    s.commit(
        &ci,
        "swl.toml",
        "[inputs.common]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    );
    failed(&check(&ci), 1, "swl.toml: remove it");
    failed(
        &s.swl(&ci, &["check", "--event", "master"]),
        1,
        "swl.toml: remove it",
    );

    // Common is declared at its master, and nowhere else.
    s.f.commit_on_forge("swan-lake-common", "swan-lake-current", "current");
    s.f.declare_common("swan-lake-current");
    s.f.git(&ci, &["fetch", "-q", "origin"]);
    s.f.git(&ci, &["checkout", "-q", "origin/master"]);
    for event in ["mr", "master"] {
        failed(
            &s.swl(&ci, &["check", "--event", event, "--base", "origin/base"]),
            1,
            "swan-lake-common/master",
        );
    }
}

#[test]
fn link_makes_the_mr_wait_for_common_and_for_the_mr_below() {
    let s = Change::new("common-mr-link");
    let (consumer, _) = s.workspace();
    stdout(&s.swl(&consumer, &["publish", "swan-lake"]));
    s.f.api.dependencies.lock().unwrap().clear();
    let event = s.f.root.join("event.json");
    fs::write(&event, r#"{"pull_request":{"number":1}}"#).unwrap();
    let event = event.display().to_string();
    let env = [("GITHUB_EVENT_PATH", event.as_str())];
    failed(&s.ci(&s.f.root, &["link"], &env), 2, "no SWL_FORGE_TOKEN");
    let env = [env[0], ("SWL_FORGE_TOKEN", TOKEN)];
    for _ in 0..2 {
        let out = stdout(&s.ci(&s.f.root, &["link"], &env));
        assert!(out.contains("depends on swan-lake-common#1"), "{out}");
        assert_eq!(
            s.dependencies("swan-lake#1"),
            [("binarin/swan-lake-common".to_string(), 1)]
        );
    }

    // An MR onto that one's branch.
    s.f.git(&consumer, &["checkout", "-qb", "above"]);
    let above = s.commit(&consumer, "above.txt", "above");
    s.f.git(&consumer, &["push", "-q", "origin", "above"]);
    s.f.git(
        &s.f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/7/head", &above],
    );
    s.f.api
        .set_pr("swan-lake", 7, "open", "above", &above, None);
    s.f.api.set_pr_base("swan-lake", 7, "gone");
    failed(
        &s.ci(&s.f.root, &["link", "swan-lake#7"], &env),
        1,
        "targets gone, which has no open MR",
    );
    s.f.api.set_pr_base("swan-lake", 7, "sl-0010-x");
    stdout(&s.ci(&s.f.root, &["link", "swan-lake#7"], &env));
    assert_eq!(
        s.dependencies("swan-lake#7"),
        [
            ("binarin/swan-lake-common".to_string(), 1),
            ("binarin/swan-lake".to_string(), 1),
        ]
    );
}

const BEFORE: &str = "2026-01-01T10:00:00+01:00";
const PUSHED: &str = "2026-01-01T09:30:00Z";
const AFTER: &str = "2026-01-01T09:30:01Z";

/// swan-lake#1 with two failed jobs: the landing job 101, and a build that is
/// not to be rerun.
fn waiting_mr(name: &str) -> Change {
    let s = Change::new(name);
    s.f.api.make_private("swan-lake");
    let (consumer, _) = s.workspace();
    stdout(&s.swl(&consumer, &["publish", "swan-lake"]));
    let head = s.head(&consumer);
    s.f.api
        .add_run("swan-lake", mr_run(10, "pr.yaml", "failure", 1, &head));
    let job = |id, name, status| {
        s.f.api
            .set_job("swan-lake", 10, id, name, status, Some(BEFORE))
    };
    job(100, "build", "failure");
    job(101, "common landing", "failure");
    s
}

impl Change {
    /// Common's MR 1 merged by a push at [`PUSHED`].
    fn push_common(&self) {
        self.merge_common();
        let master = self.f.git(
            &self.f.forge_repo("swan-lake-common"),
            &["rev-parse", "master"],
        );
        let mut run = mr_run(5, "cache.yaml", "running", 0, &master);
        run["event"] = "push".into();
        run["prettyref"] = "master".into();
        run["created"] = PUSHED.into();
        self.f.api.add_run("swan-lake-common", run);
    }

    fn rerun(&self, args: &[&str]) -> Output {
        let args = [&["ci", "rerun-landing", "swan-lake"], args].concat();
        self.swl_env(
            &self.f.root,
            &args,
            &[("SWL_FORGE_TOKEN", TOKEN), ("SWL_FJ_KEYS", "/none")],
        )
    }

    /// The jobs that were rerun, by repo and id.
    fn reruns(&self) -> Vec<String> {
        let writes = self.f.api.writes();
        writes
            .iter()
            .filter_map(|w| {
                let path = w.strip_prefix("POST /api/v1/repos/binarin/")?;
                let (repo, job) = path.trim().split_once("/actions/jobs/")?;
                Some(format!("{repo} {}", job.strip_suffix("/rerun")?))
            })
            .collect()
    }
}

#[test]
fn rerun_landing_reruns_the_check_that_waited_for_common_once() {
    let s = waiting_mr("rerun-landing");
    // Common's MR is still open.
    let out = stdout(&s.rerun(&[]));
    assert!(out.contains("nothing to rerun"), "{out}");
    s.push_common();
    let out = stdout(&s.rerun(&["--dry-run"]));
    assert!(
        out.contains("swan-lake#1: would rerun common landing"),
        "{out}"
    );
    assert!(s.reruns().is_empty());

    let out = text(&s.rerun(&[]));
    assert!(out.contains("swan-lake#1: reran common landing"), "{out}");
    // The log is public: no URL or branch of the consumer.
    assert!(!out.contains("http") && !out.contains("sl-0010"), "{out}");
    assert_eq!(s.reruns(), ["swan-lake 101"]);

    // The job still waits for a runner.
    stdout(&s.rerun(&[]));
    // It failed again, with common's new master.
    s.f.api.set_job(
        "swan-lake",
        10,
        101,
        "common landing",
        "failure",
        Some(AFTER),
    );
    let out = stdout(&s.rerun(&[]));
    assert!(out.contains("nothing to rerun"), "{out}");
    assert_eq!(s.reruns(), ["swan-lake 101"]);
}

#[test]
fn rerun_landing_looks_at_the_newest_run_only() {
    let s = waiting_mr("rerun-landing-newest");
    s.push_common();
    let head = s.f.api.runs.lock().unwrap()["swan-lake"][0]["commit_sha"].clone();
    let head = head.as_str().unwrap();
    s.f.api
        .add_run("swan-lake", mr_run(11, "pr.yaml", "success", 1, head));
    s.f.api.set_job(
        "swan-lake",
        11,
        111,
        "common landing",
        "success",
        Some(BEFORE),
    );
    stdout(&s.rerun(&[]));
    assert!(s.reruns().is_empty());
}

#[test]
fn rerun_landing_waits_for_a_check_that_started_before_the_push() {
    let s = waiting_mr("rerun-landing-running");
    s.push_common();
    let landing = |status| {
        s.f.api
            .set_job("swan-lake", 10, 101, "common landing", status, Some(BEFORE))
    };
    landing("running");
    failed(
        &s.rerun(&["--timeout", "1", "--interval", "1"]),
        1,
        "gave up waiting for common landing",
    );
    assert!(s.reruns().is_empty());

    let asked = |s: &Change| {
        let all = s.f.api.requests.lock().unwrap();
        all.iter()
            .filter(|r| r.path.ends_with("/actions/jobs/101"))
            .count()
    };
    let before = asked(&s);
    std::thread::scope(|t| {
        let run = t.spawn(|| s.rerun(&["--timeout", "120", "--interval", "1"]));
        while asked(&s) == before && !run.is_finished() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        landing("failure");
        stdout(&run.join().unwrap());
    });
    assert_eq!(s.reruns(), ["swan-lake 101"]);
}

#[test]
fn rerun_landing_goes_on_past_what_it_cannot_do() {
    let s = waiting_mr("rerun-landing-errors");
    s.push_common();
    s.f.api.fail_reads("nixos-config", 500);
    // An MR whose jobs cannot be read, before the one that waits.
    let head = s.f.git(
        &s.f.forge_repo("swan-lake"),
        &["rev-parse", "refs/pull/1/head"],
    );
    s.f.git(
        &s.f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/0/head", &head],
    );
    s.f.api.set_pr("swan-lake", 0, "open", "other", &head, None);
    s.f.api
        .add_run("swan-lake", mr_run(9, "pr.yaml", "failure", 0, &head));
    let out = s.rerun(&["nixos-config"]);
    failed(&out, 1, "warning: nixos-config: cannot list its MRs");
    assert!(text(&out).contains("warning: swan-lake#0: cannot read it"));
    assert_eq!(s.reruns(), ["swan-lake 101"]);

    s.f.api.set_job(
        "swan-lake",
        10,
        101,
        "common landing",
        "failure",
        Some(BEFORE),
    );
    s.f.api.refuse_rerun("swan-lake", true);
    failed(&s.rerun(&[]), 1, "could not rerun common landing");
    failed(
        &s.f.swl_env(&s.f.root, &["ci", "rerun-landing", "swan-lake"], &[]),
        2,
        "fj auth login",
    );
}

#[test]
fn rerun_landing_passes_over_an_mr_that_declares_common_at_another_branch() {
    let s = waiting_mr("rerun-landing-elsewhere");
    s.f.commit_on_forge("swan-lake-common", "other", "other");
    s.f.declare_common("other");
    let ci = s.ci_checkout("ci", "master");
    s.f.git(&ci, &["checkout", "-qb", "old"]);
    let head = s.commit(&ci, "value.txt", "old");
    s.f.git(&ci, &["push", "-q", "origin", "HEAD:old"]);
    s.f.git(
        &s.f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/1/head", &head],
    );
    s.push_common();
    s.f.api
        .add_run("swan-lake", mr_run(12, "pr.yaml", "failure", 1, &head));
    s.f.api.set_job(
        "swan-lake",
        12,
        120,
        "common landing",
        "failure",
        Some(BEFORE),
    );
    stdout(&s.rerun(&[]));
    assert!(s.reruns().is_empty());
}
