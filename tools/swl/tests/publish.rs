//! `swl publish` on a disposable forge: the branches it pushes, the MRs it
//! finds or opens, the commit of the consumer's lock, and what it refuses.

mod support;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Output,
};

use support::{FakeApi, Forge, failed, mention, stdout, text};

/// A workspace of swan-lake on `feat` and common on `feature`, clones of the
/// forge's repos, each one commit ahead.
struct World {
    f: Forge,
    ws: PathBuf,
    consumer: PathBuf,
    common: PathBuf,
    keys: String,
}

impl World {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        f.follow_pull_refs("swan-lake-common");
        f.follow_pull_refs("swan-lake");
        let ws = f.root.join("ws");
        fs::create_dir_all(&ws).unwrap();
        let consumer = f.clone_elsewhere("swan-lake", "ws/swan-lake");
        let common = f.clone_elsewhere("swan-lake-common", "ws/swan-lake-common@lib");
        let keys = f.login().display().to_string();
        let w = Self {
            f,
            ws,
            consumer,
            common,
            keys,
        };
        w.git(&w.common, &["checkout", "-qb", "feature"]);
        w.commit(&w.common, "c2", "common: c2");
        w.git(&w.consumer, &["checkout", "-qb", "feat"]);
        w.commit(&w.consumer, "consumer-2", "consumer: use c2");
        w
    }

    fn commit(&self, dir: &Path, value: &str, subject: &str) -> String {
        fs::write(dir.join("value.txt"), value).unwrap();
        self.git(dir, &["commit", "-qam", subject]);
        self.git(dir, &["rev-parse", "HEAD"])
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        self.f.git(dir, args)
    }

    fn forge_repo(&self, repo: &str) -> PathBuf {
        self.f.forge_repo(repo)
    }

    fn publish(&self) -> Output {
        self.f.swl_env(
            &self.ws,
            &["publish", "swan-lake"],
            &[("SWL_FJ_KEYS", &self.keys)],
        )
    }

    /// The rev of common that the consumer's lock at HEAD has.
    fn locked(&self) -> String {
        let lock = self.git(&self.consumer, &["show", "HEAD:flake.lock"]);
        let lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
        lock["nodes"]["lib"]["locked"]["rev"]
            .as_str()
            .unwrap()
            .into()
    }

    /// The MR `repo#n` as the fake forge has it.
    fn mr(&self, repo: &str, n: u64) -> serde_json::Value {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let body = self.f.api.responses.lock().unwrap().get(&path).cloned();
        serde_json::from_str(&body.unwrap_or_else(|| panic!("no MR {repo}#{n}"))).unwrap()
    }

    /// The number of requests to open an MR.
    fn creates(&self) -> usize {
        self.f
            .api
            .writes()
            .iter()
            .filter(|w| w.starts_with("POST ") && w.split(' ').nth(1).unwrap().ends_with("/pulls"))
            .count()
    }
}

#[test]
fn publish_is_rerunnable_and_fast_forward_only() {
    let w = World::new("publish");
    let out = w.publish();
    let log = stdout(&out);
    let common_head = w.git(&w.common, &["rev-parse", "HEAD"]);
    let forge_common = w.forge_repo("swan-lake-common");
    assert_eq!(w.git(&forge_common, &["rev-parse", "feature"]), common_head);
    // An MR for common, titled from its commit.
    let mr = w.mr("swan-lake-common", 1);
    assert_eq!(
        (&mr["state"], &mr["head"]["ref"], &mr["base"]["ref"]),
        (&"open".into(), &"feature".into(), &"master".into())
    );
    assert_eq!(
        (&mr["title"], &mr["draft"]),
        (&"common: c2".into(), &false.into())
    );
    assert!(log.contains("opened MR swan-lake-common#1"), "{log}");
    // Its commit in the consumer's lock, committed on the consumer branch,
    // then pushed with its MR.
    assert_eq!(w.locked(), common_head);
    assert_eq!(
        w.git(&w.consumer, &["log", "-1", "--format=%s"]),
        format!("flake.lock: lib at {}", &common_head[..12])
    );
    assert_eq!(w.git(&w.consumer, &["status", "--porcelain"]), "");
    let consumer_head = w.git(&w.consumer, &["rev-parse", "HEAD"]);
    assert_eq!(
        w.git(&w.forge_repo("swan-lake"), &["rev-parse", "feat"]),
        consumer_head
    );
    let mr = w.mr("swan-lake", 1);
    assert_eq!(
        (
            &mr["head"]["ref"],
            &mr["base"]["ref"],
            &mr["title"],
            &mr["draft"]
        ),
        (
            &"feat".into(),
            &"master".into(),
            &"consumer: use c2".into(),
            &false.into()
        )
    );
    let body = mr["body"].as_str().unwrap();
    assert!(body.contains("- swan-lake-common#1 (lib)"), "{body}");
    // Rerun: everything is found, nothing changes.
    assert_eq!(w.creates(), 2);
    let log = stdout(&w.publish());
    assert_eq!(w.creates(), 2, "{:?}", w.f.api.writes());
    assert_eq!(w.git(&w.consumer, &["rev-parse", "HEAD"]), consumer_head);
    assert_eq!(
        log,
        format!(
            "\
swl publish: swan-lake-common@lib
├─ at the rev swan-lake locks for lib
╵
swl publish: swan-lake
├─ feat is pushed
├─ MR {} is open for feat
└─ swan-lake#1: depends on {}",
            mention("swan-lake", 1),
            mention("swan-lake-common", 1)
        )
    );

    // A new local commit on top publishes fast-forward; the MR stays.
    fs::write(w.common.join("value.txt"), "c3").unwrap();
    w.git(&w.common, &["commit", "-qam", "common: c3"]);
    stdout(&w.publish());
    assert_eq!(
        w.git(&forge_common, &["rev-parse", "feature"]),
        w.git(&w.common, &["rev-parse", "HEAD"])
    );
    assert_eq!(w.creates(), 2);
    assert_eq!(w.locked(), w.git(&w.common, &["rev-parse", "HEAD"]));

    // Someone else's commit on origin's feature: not a fast-forward, refused
    // before anything is pushed.
    let other = w.f.root.join("other");
    w.git(
        &w.f.root,
        &[
            "clone",
            "-q",
            "-b",
            "feature",
            &forge_common.display().to_string(),
            "other",
        ],
    );
    fs::write(other.join("value.txt"), "theirs").unwrap();
    w.git(&other, &["commit", "-qam", "theirs"]);
    w.git(&other, &["push", "-q", "origin", "feature"]);
    let theirs = w.git(&other, &["rev-parse", "HEAD"]);
    fs::write(w.common.join("value.txt"), "c4").unwrap();
    w.git(&w.common, &["commit", "-qam", "common: c4"]);
    fs::write(w.consumer.join("value.txt"), "consumer-3").unwrap();
    w.git(&w.consumer, &["commit", "-qam", "consumer: more"]);
    let consumer_head = w.git(&w.consumer, &["rev-parse", "HEAD"]);
    failed(&w.publish(), 2, "not be a fast-forward");
    assert_eq!(w.git(&forge_common, &["rev-parse", "feature"]), theirs);
    assert_ne!(
        w.git(&w.forge_repo("swan-lake"), &["rev-parse", "feat"]),
        consumer_head
    );
    assert_eq!(w.git(&w.consumer, &["rev-parse", "HEAD"]), consumer_head);

    // Detached HEAD and tracked changes are refused too.
    w.git(&w.common, &["checkout", "-q", "--detach"]);
    failed(&w.publish(), 2, "HEAD is detached");
    w.git(&w.common, &["checkout", "-q", "feature"]);
    fs::write(w.common.join("value.txt"), "dirty").unwrap();
    failed(&w.publish(), 2, "uncommitted changes");
    assert_eq!(w.creates(), 2);
}

#[test]
fn publish_warns_about_a_shared_branch_behind_its_base_and_publishes_it() {
    let w = World::new("publish-behind");
    // Common's master moves on after feature branched off.
    let forge_common = w.forge_repo("swan-lake-common");
    let other = w.f.root.join("other");
    w.git(
        &w.f.root,
        &["clone", "-q", &forge_common.display().to_string(), "other"],
    );
    fs::write(other.join("other.txt"), "o").unwrap();
    w.git(&other, &["add", "other.txt"]);
    w.git(&other, &["commit", "-qm", "common: other"]);
    w.git(&other, &["push", "-q", "origin", "master"]);
    let log = stdout(&w.publish());
    assert!(
        log.contains(
            "swl publish: swan-lake-common@lib\n├─ warning: feature is behind origin/master by \
             1; rebase it onto origin/master, or merge it\n├─ pushed \
             feature"
        ),
        "{log}"
    );
    assert!(log.contains("opened MR swan-lake-common#1"), "{log}");
    assert!(log.contains("opened MR swan-lake#1"), "{log}");
}

/// An open MR that swl cannot read: no head sha, and null lists.
fn set_malformed(api: &FakeApi, repo: &str, n: u64, head_ref: &str) {
    let body = serde_json::json!({
        "number": n,
        "state": "open",
        "merged": false,
        "title": "unreadable",
        "head": { "sha": null, "ref": head_ref, "label": head_ref },
        "base": { "ref": "master" },
        "labels": null,
        "assignees": null,
        "merge_commit_sha": null,
    });
    api.responses.lock().unwrap().insert(
        format!("/api/v1/repos/binarin/{repo}/pulls/{n}"),
        body.to_string(),
    );
}

#[test]
fn publish_finds_and_opens_its_mrs_beside_an_open_mr_it_cannot_read() {
    let w = World::new("publish-malformed");
    for repo in ["swan-lake-common", "swan-lake"] {
        set_malformed(&w.f.api, repo, 1, "sl-0053-other");
    }
    let log = stdout(&w.publish());
    for line in [
        format!(
            "├─ opened MR {}: common: c2",
            mention("swan-lake-common", 2)
        ),
        format!("├─ opened MR {}: consumer: use c2", mention("swan-lake", 2)),
    ] {
        assert!(log.lines().any(|l| l == line), "missing {line:?} in\n{log}");
    }
    assert_eq!(w.mr("swan-lake-common", 2)["head"]["ref"], "feature");
    assert_eq!(w.mr("swan-lake", 2)["head"]["ref"], "feat");
    let log = stdout(&w.publish());
    for line in [
        format!("├─ MR {} is open for feat", mention("swan-lake", 2)),
        format!(
            "└─ swan-lake#2: depends on {}",
            mention("swan-lake-common", 2)
        ),
    ] {
        assert!(log.lines().any(|l| l == line), "missing {line:?} in\n{log}");
    }
    assert_eq!(w.creates(), 2, "{:?}", w.f.api.writes());

    // An open MR of the branch into another base is its MR, stacked: no
    // second MR into master.
    w.git(&w.consumer, &["switch", "-qc", "feat2"]);
    let mut other_base = w.mr("swan-lake", 2);
    other_base["number"] = 3.into();
    other_base["head"]["ref"] = "feat2".into();
    other_base["base"]["ref"] = "release".into();
    w.f.api.responses.lock().unwrap().insert(
        "/api/v1/repos/binarin/swan-lake/pulls/3".into(),
        other_base.to_string(),
    );
    failed(
        &w.publish(),
        2,
        &format!(
            "swan-lake: {}, the MR of feat2, merges into release, not master: it is stacked \
             onto release, and swl publish neither pushes stacked MRs nor opens a second MR \
             for feat2; retarget swan-lake#3 to master, then rerun swl publish",
            mention("swan-lake", 3)
        ),
    );
    assert_eq!(w.creates(), 2, "{:?}", w.f.api.writes());
}

#[test]
fn publish_names_the_branch_ticket_in_the_mrs_it_opens() {
    let w = World::new("publish-ticket");
    w.git(&w.common, &["branch", "-m", "sl-0349-mr-id"]);
    w.git(&w.consumer, &["branch", "-m", "sl-0349-mr-id"]);
    stdout(&w.publish());
    let mr = w.mr("swan-lake-common", 1);
    assert_eq!(
        (&mr["title"], &mr["draft"]),
        (&"SL-349: common: c2".into(), &false.into())
    );
    let body = mr["body"].as_str().unwrap();
    assert!(
        body.starts_with("Ticket: SL-349\n\n- common: c2\n"),
        "{body}"
    );
    let mr = w.mr("swan-lake", 1);
    assert_eq!(mr["title"], "SL-349: consumer: use c2");
    let body = mr["body"].as_str().unwrap();
    assert!(
        body.starts_with("Ticket: SL-349\n\n- consumer: use c2\n"),
        "{body}"
    );
}

#[test]
fn publish_names_no_ticket_in_the_mrs_of_a_repo_without_ticket_ids() {
    let w = World::new("publish-no-ticket");
    let config = w.f.root.join("repos.toml");
    let text = fs::read_to_string(&config).unwrap();
    let table = "[repos.swan-lake]\n";
    assert!(text.contains(table), "{text}");
    let text = text.replace(table, &format!("{table}ticket_ids = false\n"));
    fs::write(&config, text).unwrap();
    w.git(&w.common, &["branch", "-m", "sl-0349-mr-id"]);
    w.git(&w.consumer, &["branch", "-m", "sl-0349-mr-id"]);
    stdout(&w.publish());
    assert_eq!(w.mr("swan-lake-common", 1)["title"], "SL-349: common: c2");
    let mr = w.mr("swan-lake", 1);
    assert_eq!(mr["title"], "consumer: use c2");
    let body = mr["body"].as_str().unwrap();
    assert!(!body.to_lowercase().contains("sl-"), "{body}");
}

#[test]
fn publish_takes_the_open_mr_the_forge_has_when_it_refuses_to_open_one() {
    let w = World::new("publish-exists");
    // Common's MR, opened meanwhile, is not in the list yet: the forge
    // refuses a second one (409), and the list has it then.
    w.git(&w.common, &["push", "-q", "origin", "feature"]);
    let head = w.git(&w.common, &["rev-parse", "HEAD"]);
    w.f.api
        .set_pr("swan-lake-common", 7, "draft", "feature", &head, None);
    w.f.api.unlist_until_open("swan-lake-common", 7);
    // The consumer's own MR is one that swl cannot read: skipped, with a
    // warning, and the forge refuses a second one.
    set_malformed(&w.f.api, "swan-lake", 5, "feat");
    let out = w.publish();
    failed(
        &out,
        2,
        "swan-lake: the forge has an MR of feat into master already, but not among the open \
         MRs it lists",
    );
    let log = text(&out);
    assert!(
        log.contains(&format!(
            "swl publish: swan-lake-common@lib\n├─ feature is pushed\n├─ MR {} is open for \
             feature\n",
            mention("swan-lake-common", 7)
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "swl: warning: skipping {}, an open MR that swl cannot read: MR 5 has no head sha",
            mention("swan-lake", 5)
        )),
        "{log}"
    );
    assert!(log.contains("HTTP 409"), "{log}");
    assert_eq!(w.locked(), head);
    assert_eq!(w.creates(), 2, "{:?}", w.f.api.writes());
}

#[test]
fn publish_refuses_the_base_branch_and_a_missing_login() {
    let w = World::new("publish-refusals");
    let forge_common = w.forge_repo("swan-lake-common");
    let common_master = w.git(&forge_common, &["rev-parse", "master"]);
    let consumer_master = w.git(&w.forge_repo("swan-lake"), &["rev-parse", "master"]);

    // Without an fj login, refused before anything is pushed.
    failed(
        &w.f.swl(&w.ws, &["publish", "swan-lake"]),
        2,
        "run fj auth login",
    );

    // A shared checkout on its base branch, with a local commit.
    w.git(&w.common, &["checkout", "-q", "master"]);
    fs::write(w.common.join("value.txt"), "on master").unwrap();
    w.git(&w.common, &["commit", "-qam", "on master"]);
    failed(&w.publish(), 2, "master is the base branch");
    w.git(&w.common, &["checkout", "-q", "feature"]);

    // The consumer on its base branch, with a local commit.
    w.git(&w.consumer, &["checkout", "-q", "master"]);
    fs::write(w.consumer.join("value.txt"), "on master").unwrap();
    w.git(&w.consumer, &["commit", "-qam", "on master"]);
    failed(&w.publish(), 2, "master is the base branch");
    w.git(&w.consumer, &["checkout", "-q", "feat"]);

    // Nothing was pushed and no MR opened.
    assert_eq!(
        w.git(&forge_common, &["rev-parse", "master"]),
        common_master
    );
    assert_eq!(
        w.git(&w.forge_repo("swan-lake"), &["rev-parse", "master"]),
        consumer_master
    );
    let branches = w.git(&forge_common, &["branch", "--format=%(refname:short)"]);
    assert!(!branches.lines().any(|b| b == "feature"), "{branches}");
    assert_eq!(w.creates(), 0, "{:?}", w.f.api.writes());
}

#[test]
fn publish_refuses_a_branch_whose_mr_merged_without_its_commits() {
    let w = World::new("publish-merged");
    // `repo`'s MR `n` from `branch`, merged as `merge_commit`; its branch is
    // gone. The fake API finds it by its `head.label`.
    let merged = |repo: &str, n: u64, branch: &str, merge_commit: &str| {
        let body = serde_json::json!({
            "number": n,
            "state": "closed",
            "merged": true,
            "title": "t",
            "head": { "sha": merge_commit, "ref": format!("refs/pull/{n}/head"), "label": branch },
            "base": { "ref": "master" },
            "merge_commit_sha": merge_commit,
        });
        w.f.api.responses.lock().unwrap().insert(
            format!("/api/v1/repos/binarin/{repo}/pulls/{n}"),
            body.to_string(),
        );
    };
    // Common's feature was merged as rebased elsewhere: master has its
    // change, not its commit.
    let elsewhere = w.f.root.join("elsewhere");
    let forge_common = w.forge_repo("swan-lake-common");
    w.git(
        &w.f.root,
        &[
            "clone",
            "-q",
            &forge_common.display().to_string(),
            &elsewhere.display().to_string(),
        ],
    );
    fs::write(elsewhere.join("other.txt"), "other").unwrap();
    w.git(&elsewhere, &["add", "other.txt"]);
    w.git(&elsewhere, &["commit", "-qm", "other"]);
    fs::write(elsewhere.join("value.txt"), "c2").unwrap();
    w.git(&elsewhere, &["commit", "-qam", "common: c2"]);
    w.git(&elsewhere, &["push", "-q", "origin", "HEAD:master"]);
    let rebased = w.git(&elsewhere, &["rev-parse", "HEAD"]);
    merged("swan-lake-common", 4, "feature", &rebased);
    let out = w.publish();
    failed(
        &out,
        2,
        &format!(
            "swan-lake-common@lib: {}, the MR of feature, is merged (as {}), and feature is not \
             on origin any more; HEAD has commits outside origin/master that the merge does not \
             have (as they were before a rebase), so publishing would open a new MR for landed \
             work: remove the workspace, or put new work on a new branch",
            mention("swan-lake-common", 4),
            &rebased[..12]
        ),
    );
    w.f.api.responses.lock().unwrap().clear();

    // Likewise the consumer's branch, merged as a later commit of master.
    let consumer_master = w.git(&w.forge_repo("swan-lake"), &["rev-parse", "master"]);
    let consumer_elsewhere = w.f.root.join("consumer-elsewhere");
    w.git(
        &w.f.root,
        &[
            "clone",
            "-q",
            &w.forge_repo("swan-lake").display().to_string(),
            &consumer_elsewhere.display().to_string(),
        ],
    );
    fs::write(consumer_elsewhere.join("other.txt"), "other").unwrap();
    w.git(&consumer_elsewhere, &["add", "other.txt"]);
    w.git(&consumer_elsewhere, &["commit", "-qm", "other"]);
    w.git(
        &consumer_elsewhere,
        &["push", "-q", "origin", "HEAD:master"],
    );
    let later = w.git(&consumer_elsewhere, &["rev-parse", "HEAD"]);
    merged("swan-lake", 5, "feat", &later);
    failed(
        &w.publish(),
        2,
        &format!(
            "swan-lake: {}, the MR of feat, is merged (as {}), and feat is not on origin any more",
            mention("swan-lake", 5),
            &later[..12]
        ),
    );
    // Nothing was pushed and no MR opened.
    for (repo, branch) in [("swan-lake-common", "feature"), ("swan-lake", "feat")] {
        let branches = w.git(
            &w.forge_repo(repo),
            &["branch", "--format=%(refname:short)"],
        );
        assert!(!branches.lines().any(|b| b == branch), "{repo}: {branches}");
    }
    assert_eq!(w.creates(), 0, "{:?}", w.f.api.writes());

    // A merged MR whose merge HEAD has: the branch is new work after it.
    merged("swan-lake", 5, "feat", &consumer_master);
    w.f.api
        .responses
        .lock()
        .unwrap()
        .remove("/api/v1/repos/binarin/swan-lake-common/pulls/4");
    w.git(&w.common, &["rebase", "-q", "origin/master"]);
    stdout(&w.publish());
    assert_eq!(
        w.git(&w.forge_repo("swan-lake"), &["rev-parse", "feat"]),
        w.git(&w.consumer, &["rev-parse", "HEAD"])
    );

    // A branch whose HEAD is in the base has no commits that the merge
    // lacks: not refused, though its MR merged as a later commit of master.
    merged("swan-lake", 6, "at-base", &later);
    w.git(&w.consumer, &["switch", "-qc", "at-base", &consumer_master]);
    let out = stdout(&w.publish());
    assert!(
        out.contains(
            "swl publish: swan-lake\n└─ HEAD is already in origin/master; no consumer MR to open"
        ),
        "{out}"
    );

    // A merge commit not known here: whether HEAD has it is unknown, a
    // warning, and the branch is published. (The branch's `#` is asked
    // for percent-encoded.)
    w.git(&w.consumer, &["switch", "-qc", "unknown#merge", "feat"]);
    merged("swan-lake", 7, "unknown#merge", &"1".repeat(40));
    let out = w.publish();
    stdout(&out);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(&format!(
            "warning: swan-lake: {}, the MR of unknown#merge, is merged as 111111111111, which is \
             not known here: whether HEAD has it is unknown",
            mention("swan-lake", 7)
        )),
        "{}",
        text(&out)
    );
    assert_eq!(
        w.git(&w.forge_repo("swan-lake"), &["rev-parse", "unknown#merge"]),
        w.git(&w.consumer, &["rev-parse", "HEAD"])
    );
}

#[test]
fn publish_closes_its_section_before_an_error() {
    let w = World::new("publish-error");
    // The forge refuses the consumer's push, which comes after common's
    // steps and the consumer's lock.
    let hook = w.forge_repo("swan-lake").join("hooks/pre-receive");
    fs::write(
        &hook,
        "#!/bin/sh\necho 'push refused by the test' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let out = w.publish();
    failed(&out, 2, "push refused by the test");
    // The open section is closed on stdout; the error is on stderr only.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.ends_with(&format!(
            "swl publish: swan-lake\n├─ committed flake.lock: lib at {}\n╵\n",
            &w.locked()[..12]
        )),
        "{}",
        text(&out)
    );
    assert!(!stdout.contains("push refused"), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("swl: git -C "), "{}", text(&out));
    assert!(!stderr.contains('╵'), "{}", text(&out));
}
