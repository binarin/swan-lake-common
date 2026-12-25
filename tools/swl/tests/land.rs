//! `swl land` on a disposable forge, over reruns from the shared MR to the
//! removed workspace: the merge requested, refused, not fast-forward,
//! merged; the promotion refused by a protected branch, pushed; the mirror
//! waited for; the consumer finalized, pushed and merged; `--dry-run` and
//! `--keep`; the leftover CI runs of landed MRs cancelled.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use support::{
    Forge, MergeReply, VERSION_ATTRIBUTES, VERSION_FILE, failed, link, mention, mr_run,
    mr_sync_run, mr_url, stdout, text, version_nix, visible_text,
};

/// A pre-receive hook that refuses pushes to `master`, as a protected branch
/// does for anyone but the owner.
const PROTECT_MASTER: &str = r#"#!/bin/sh
while read old new ref; do
  if [ "$ref" = refs/heads/master ]; then
    echo "master is protected" >&2
    exit 1
  fi
done
"#;

/// A pre-receive hook that refuses pushes to `current`, as a protected
/// branch does for an agent.
const PROTECT_CURRENT: &str = r#"#!/bin/sh
while read old new ref; do
  if [ "$ref" = refs/heads/current ]; then
    echo "current is protected" >&2
    exit 1
  fi
done
"#;

/// The consumer as swan-lake declares common, from `@COMMON@`: `common` at
/// the promotion branch, and the experiment slot `common-next` idle at the
/// same branch.
const CONSUMER_WITH_COMMON_NEXT: &str = r#"{
  inputs.common.url = "git+file://@COMMON@?ref=current";
  inputs.common-next.url = "git+file://@COMMON@?ref=current";
  outputs = { self, common, ... }: {
    value = builtins.readFile ./value.txt + "+" + common.value;
  };
}
"#;

struct Change {
    f: Forge,
    ws: PathBuf,
    consumer: PathBuf,
    common: PathBuf,
    mirror: PathBuf,
    keys: String,
}

impl Change {
    /// The forge with a mirror of common that the consumer declares (as
    /// swan-lake declares GitHub), and a published change: common#1, a
    /// draft, and the consumer's swan-lake#2 naming it.
    fn new(name: &str) -> Self {
        Self::make(name, false)
    }

    /// [`Change::new`] with the consumer declaring common as swan-lake
    /// does ([`CONSUMER_WITH_COMMON_NEXT`]): as `common`, the input of the
    /// workspace's `swan-lake-common@common` and of the swl.toml entry, and
    /// as the idle `common-next`. A consumer checkout of common added to the
    /// workspace would leave `common-next` not overridden. Its relocks pass
    /// the pin policy with `SWL_ALLOW_FILE_URLS`.
    fn with_common_next(name: &str) -> Self {
        Self::make(name, true)
    }

    fn make(name: &str, common_next: bool) -> Self {
        let input = match common_next {
            true => "common",
            false => "lib",
        };
        let f = Forge::new(name);
        f.api.make_private("swan-lake");
        let keys = f.login().display().to_string();
        let mirror = f.root.join("mirror/binarin/swan-lake-common");
        f.git(
            &f.root,
            &[
                "clone",
                "-q",
                "--bare",
                &f.forge_repo("swan-lake-common").display().to_string(),
                &mirror.display().to_string(),
            ],
        );
        let config = fs::read_to_string(f.root.join("repos.toml")).unwrap();
        let config = config.replacen(
            "url_patterns = [",
            &format!(
                "url_patterns = [\"git+file://{}/mirror/binarin/{{repo}}\", ",
                f.root.display()
            ),
            1,
        );
        fs::write(f.root.join("repos.toml"), config).unwrap();
        // The consumer's master declares common from the mirror.
        let seed = f.clone_elsewhere("swan-lake", "consumer-seed");
        let flake = match common_next {
            true => CONSUMER_WITH_COMMON_NEXT.replace("@COMMON@", &mirror.display().to_string()),
            false => fs::read_to_string(seed.join("flake.nix")).unwrap().replace(
                &format!("{}/binarin/swan-lake-common", f.forge.display()),
                &mirror.display().to_string(),
            ),
        };
        fs::write(seed.join("flake.nix"), flake).unwrap();
        stdout(&f.nix(&seed, &["flake", "lock"]));
        f.git(&seed, &["commit", "-qam", "common from the mirror"]);
        f.git(&seed, &["push", "-q", "origin", "HEAD:master"]);
        f.follow_pull_refs("swan-lake-common");
        f.follow_pull_refs("swan-lake");

        let work = f.root.join("work");
        fs::create_dir_all(&work).unwrap();
        let shared = format!("swan-lake-common@{input}");
        stdout(&f.swl(&work, &["start", "SL-0020-land", "swan-lake", &shared]));
        let ws = work.join("SL-0020-land");
        let t = Self {
            consumer: ws.join("swan-lake"),
            common: ws.join(&shared),
            ws,
            mirror,
            keys,
            f,
        };
        let c2 = t.commit(&t.common, "c2");
        t.f.git(&t.common, &["push", "-q", "origin", "sl-0020-land"]);
        let forge_common = t.f.forge_repo("swan-lake-common");
        t.f.git(&forge_common, &["update-ref", "refs/pull/1/head", &c2]);
        t.f.api
            .set_pr("swan-lake-common", 1, "draft", "sl-0020-land", &c2, None);
        t.commit(&t.consumer, "consumer-2");
        fs::write(
            t.consumer.join("swl.toml"),
            format!("[inputs.{input}]\nrepo = \"swan-lake-common\"\nmr = 1\n"),
        )
        .unwrap();
        t.f.git(&t.consumer, &["add", "swl.toml"]);
        t.f.git(&t.consumer, &["commit", "-qm", "swl: manifest"]);
        t.f.git(&t.consumer, &["push", "-q", "origin", "sl-0020-land"]);
        let head = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
        let forge_consumer = t.f.forge_repo("swan-lake");
        t.f.git(&forge_consumer, &["update-ref", "refs/pull/2/head", &head]);
        t.f.api
            .set_pr("swan-lake", 2, "open", "sl-0020-land", &head, None);
        // Its CI, against common#1's head, passed: the shared MR may merge.
        t.f.api.set_status("swan-lake", &head, "success");
        t
    }

    fn commit(&self, dir: &Path, value: &str) -> String {
        fs::write(dir.join("value.txt"), value).unwrap();
        self.f.git(dir, &["commit", "-qam", value]);
        self.f.git(dir, &["rev-parse", "HEAD"])
    }

    /// `swl land --from` in the work directory, where `swl start` made the
    /// workspace.
    fn land_from(&self, extra: &[&str]) -> Output {
        let mut args = vec![
            "land",
            "--foreground",
            "--from",
            "swan-lake#2",
            "--timeout",
            "0",
        ];
        args.extend(extra);
        self.f.swl_env(
            &self.f.root.join("work"),
            &args,
            &[("SWL_FJ_KEYS", &self.keys)],
        )
    }

    fn land(&self, extra: &[&str]) -> Output {
        self.land_env(extra, &[])
    }

    fn land_env(&self, extra: &[&str], env: &[(&str, &str)]) -> Output {
        let ws = self.ws.display().to_string();
        let mut args = vec![
            "land",
            "--foreground",
            "--workspace",
            &ws,
            "--timeout",
            "0",
            "--interval",
            "1",
        ];
        args.extend(extra);
        let mut env = env.to_vec();
        env.push(("SWL_FJ_KEYS", &self.keys));
        let out = self.f.swl_env(&self.f.root, &args, &env);
        assert!(!text(&out).contains(support::TOKEN), "{}", text(&out));
        out
    }

    /// Every ref of the forge repos.
    fn forge_refs(&self) -> String {
        ["swan-lake-common", "swan-lake"]
            .iter()
            .map(|r| self.f.git(&self.f.forge_repo(r), &["for-each-ref"]))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn sync_mirror(&self) {
        let forge = self.f.forge_repo("swan-lake-common").display().to_string();
        self.f.git(
            &self.mirror,
            &["fetch", "-q", &forge, "+refs/heads/*:refs/heads/*"],
        );
    }
}

fn out_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn land_runs_to_the_end_over_reruns() {
    let t = Change::new("land");
    let forge_common = t.f.forge_repo("swan-lake-common");
    let c2 = t.f.git(&t.common, &["rev-parse", "HEAD"]);

    // A dry run writes nothing.
    let refs = t.forge_refs();
    let out = t.land(&["--dry-run"]);
    let log = stdout(&out);
    assert!(
        log.contains("would mark swan-lake-common#1 ready: \"t\""),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "would request the merge of swan-lake-common#1 at {}",
            &c2[..12]
        )),
        "{log}"
    );
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    assert_eq!(t.forge_refs(), refs);
    // From the published MR, in its existing workspace.
    let ws = t.ws.display().to_string();
    let log = stdout(&t.land_from(&["--dry-run", "--workspace", &ws]));
    assert!(log.contains("would mark swan-lake-common#1 ready"), "{log}");
    assert!(!log.contains("would run swl start"), "{log}");
    // The default lookup reuses the existing workspace, despite its case.
    let log = stdout(&t.land_from(&["--dry-run"]));
    assert!(!log.contains("would run swl start"), "{log}");
    assert!(log.contains("would mark swan-lake-common#1 ready"), "{log}");
    // Without one: the plan for the shared MRs, and nothing created.
    let default_ws = t.f.root.join("work/new-workspace");
    let log = stdout(&t.land_from(&["--dry-run", "--workspace", default_ws.to_str().unwrap()]));
    assert!(
        log.contains(&format!(
            "would run swl start --from {} (the workspace {})",
            mention("swan-lake", 2),
            default_ws.display()
        )),
        "{log}"
    );
    assert!(!default_ws.exists());
    assert!(
        log.contains("would request the merge of swan-lake-common#1"),
        "{log}"
    );
    // With colour, the mentions are links to the MRs' pages, without URLs.
    let coloured = stdout(&t.land_from(&[
        "--dry-run",
        "--workspace",
        default_ws.to_str().unwrap(),
        "--color",
        "always",
    ]));
    assert!(
        coloured.contains(&format!(
            "would run swl start --from {} (",
            link("swan-lake", 2)
        )) && coloured.contains(&format!("{}\x1b[0m\n", link("swan-lake-common", 1))),
        "{coloured:?}"
    );
    assert!(
        !visible_text(&coloured).contains("https://"),
        "{coloured:?}"
    );
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());

    // Marked ready, the merge requested: it waits for CI.
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::Schedule]);
    let out = t.land(&[]);
    failed(
        &out,
        5,
        "waits for nobody: swan-lake-common#1 waits for CI, then it merges",
    );
    let writes = t.f.api.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert_eq!(
        writes[0],
        "PATCH /api/v1/repos/binarin/swan-lake-common/pulls/1 {\"title\":\"t\"}"
    );
    let post: serde_json::Value = serde_json::from_str(
        writes[1]
            .strip_prefix("POST /api/v1/repos/binarin/swan-lake-common/pulls/1/merge ")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        post,
        serde_json::json!({"Do": "fast-forward-only", "merge_when_checks_succeed": true,
                           "delete_branch_after_merge": true, "head_commit_id": c2})
    );
    let requests = t.f.api.requests.lock().unwrap().clone();
    assert!(
        requests
            .iter()
            .filter(|r| r.method != "GET")
            .all(|r| r.auth.as_deref() == Some(&format!("token {}", support::TOKEN))),
        "{requests:?}"
    );

    // The user may not merge: for the owner. The base moved: rebase.
    t.f.api.on_merge(
        "swan-lake-common",
        1,
        &[
            MergeReply::Status(405, "User not allowed to merge PR".into()),
            MergeReply::Status(409, "Not fast-forward".into()),
        ],
    );
    failed(
        &t.land(&[]),
        3,
        "waits for the owner: merge swan-lake-common#1 (the forge refused: HTTP 405: User not allowed to merge PR)",
    );
    failed(
        &t.land(&[]),
        4,
        "waits for anyone: rebase sl-0020-land onto master: rerun swl land, or swl refresh (",
    );
    assert_eq!(t.f.api.writes().len(), 4, "the title is set once");
    // A forge that says merged but shows it open: not asked twice in a run.
    t.f.api.on_merge(
        "swan-lake-common",
        1,
        &[MergeReply::Status(200, String::new())],
    );
    failed(&t.land(&[]), 5, "done once in this run already");
    assert_eq!(t.f.api.writes().len(), 5);

    // Merged now; the promotion branch is protected: for the owner, with
    // the command.
    t.f.hook("swan-lake-common", "pre-receive", PROTECT_CURRENT);
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::MergeNow]);
    let out = t.land(&[]);
    let source = t.f.source("swan-lake-common").display().to_string();
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: promote: git -C {source} push origin {c2}:refs/heads/current (the push was refused: remote: current is protected"
        ),
    );
    assert!(out_text(&out).contains("swan-lake-common#1 is merged"));
    assert_eq!(t.f.git(&forge_common, &["rev-parse", "master"]), c2);
    assert!(
        t.f.git(&forge_common, &["branch", "--list", "sl-0020-land"])
            .is_empty()
    );

    // A dry run at the promotion.
    t.f.hook_opt("swan-lake-common", "pre-receive", None);
    let refs = t.forge_refs();
    let writes = t.f.api.writes().len();
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(
        log.contains("├─ would promote swan-lake-common#1\n│  git -C"),
        "{log}"
    );
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.f.api.writes().len(), writes);

    // Promoted; the mirror does not have it yet.
    let out = t.land(&[]);
    failed(&out, 5, "waits for nobody: swan-lake-common#1: waiting for");
    failed(&out, 5, "mirror/binarin/swan-lake-common current to have");
    assert_eq!(t.f.git(&forge_common, &["rev-parse", "current"]), c2);

    // Mirrored: the consumer lands; its merge waits for CI.
    t.sync_mirror();
    let before = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(log.contains("would finalize swan-lake:"), "{log}");
    assert!(
        log.lines().any(
            |l| l.starts_with("│  lib (swan-lake-common#1): lands: merged as ")
                && l.ends_with(&format!("  {}", mr_url("swan-lake-common", 1)))
        ),
        "{log}"
    );
    assert_eq!(t.f.git(&t.consumer, &["rev-parse", "HEAD"]), before);
    t.f.api.on_merge("swan-lake", 2, &[MergeReply::Schedule]);
    let out = t.land(&[]);
    failed(&out, 5, "swan-lake#2 waits for CI, then it merges");
    let landing = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    assert_eq!(t.f.git(&t.consumer, &["rev-parse", "HEAD~1"]), before);
    assert_eq!(
        t.f.git(&t.consumer, &["log", "-1", "--format=%s"]),
        "swl: land swan-lake-common#1 (lib)"
    );
    let forge_consumer = t.f.forge_repo("swan-lake");
    assert_eq!(
        t.f.git(&forge_consumer, &["rev-parse", "sl-0020-land"]),
        landing
    );
    let last = t.f.api.writes().last().unwrap().clone();
    assert!(
        last.starts_with("POST /api/v1/repos/binarin/swan-lake/pulls/2/merge ")
            && last.contains(&landing),
        "{last}"
    );

    // Merged, kept with --keep; removed on the next run.
    t.f.api.on_merge("swan-lake", 2, &[MergeReply::MergeNow]);
    let log = stdout(&t.land(&["--keep"]));
    assert!(log.contains("swan-lake#2 is merged"), "{log}");
    assert!(log.contains("keeping the workspace"), "{log}");
    assert_eq!(t.f.git(&forge_consumer, &["rev-parse", "master"]), landing);
    assert!(t.ws.exists());
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(log.contains("would remove"), "{log}");
    assert!(t.consumer.exists());
    let log = stdout(&t.land(&[]));
    assert!(
        log.contains("deleted the merged branch sl-0020-land of swan-lake-common"),
        "{log}"
    );
    assert!(!t.ws.exists(), "{log}");
    for repo in ["swan-lake-common", "swan-lake"] {
        let source = t.f.source(repo);
        assert!(
            t.f.git(&source, &["branch", "--list", "sl-0020-land"])
                .is_empty()
        );
        let worktrees = t.f.git(&source, &["worktree", "list"]);
        assert!(!worktrees.contains("SL-0020-land"), "{worktrees}");
    }
    // Landed: nothing left to do, and no workspace is made for it.
    let log = stdout(&t.land_from(&[]));
    assert!(
        log.contains(&format!(
            "swl land: {} has landed: nothing left to do",
            mention("swan-lake", 2)
        )),
        "{log}"
    );
    assert!(!t.ws.exists());
}

impl Change {
    /// The forge mirrors common's `current` as soon as it moves.
    fn mirror_at_once(&self) {
        self.f.hook(
            "swan-lake-common",
            "post-update",
            &format!(
                "#!/bin/sh\ngit push -q --force {} refs/heads/current:refs/heads/current\n",
                self.mirror.display()
            ),
        );
    }

    /// Ignores `patterns` in every worktree of `repo`'s source.
    fn ignore(&self, repo: &str, patterns: &str) {
        let info = self.f.source(repo).join("info");
        fs::create_dir_all(&info).unwrap();
        fs::write(info.join("exclude"), patterns).unwrap();
    }
}

#[test]
fn land_keeps_checkouts_with_work_it_would_delete() {
    let t = Change::new("land-keep");
    t.mirror_at_once();
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::MergeNow]);
    t.f.api.on_merge("swan-lake", 2, &[MergeReply::MergeNow]);
    // Local work on the consumer, not committed; ignored files in the
    // shared checkout, which do not keep it (as with swl ws prune).
    fs::write(t.consumer.join("notes.txt"), "wip").unwrap();
    t.ignore("swan-lake-common", "progress.md\n.direnv/\nresult\n");
    fs::write(t.common.join("progress.md"), "notes").unwrap();
    fs::create_dir_all(t.common.join(".direnv")).unwrap();
    fs::write(t.common.join(".direnv/cache"), "x").unwrap();
    std::os::unix::fs::symlink("/nonexistent", t.common.join("result")).unwrap();
    let log = stdout(&t.land(&[]));
    assert!(log.contains("swan-lake#2 is merged"), "{log}");
    assert!(
        log.contains(&format!(
            "keeping {}: uncommitted or untracked files: ?? notes.txt",
            t.consumer.display()
        )),
        "{log}"
    );
    // The ignored files go with the shared checkout, named but routine
    // ones.
    assert!(
        log.contains(&format!(
            "├─ deleting the ignored files of swan-lake-common@lib: progress.md\n├─ removed {}\n",
            t.common.display()
        )),
        "{log}"
    );
    assert!(!t.common.exists(), "{log}");
    assert!(t.consumer.exists(), "{log}");
    assert!(
        log.contains(&format!(
            "kept swan-lake and the workspace {}",
            t.ws.display()
        )),
        "{log}"
    );
    // Without the untracked file, the consumer goes, and the workspace
    // with it.
    fs::remove_file(t.consumer.join("notes.txt")).unwrap();
    let log = stdout(&t.land(&[]));
    assert!(
        log.contains("deleted the merged branch sl-0020-land of swan-lake"),
        "{log}"
    );
    assert!(!t.ws.exists(), "{log}");
}

#[test]
fn land_takes_a_consumer_mr_argument_as_from() {
    let t = Change::new("land-mr-argument");
    let work = t.f.root.join("work");
    let land = |args: &[&str]| {
        let args = [
            &["land", "--foreground", "--dry-run", "--timeout", "0"],
            args,
        ]
        .concat();
        t.f.swl_env(&work, &args, &[("SWL_FJ_KEYS", &t.keys)])
    };
    // In the existing workspace, found by the consumer's branch.
    let flag = stdout(&land(&["--from", "swan-lake#2"]));
    assert!(
        flag.contains("would mark swan-lake-common#1 ready"),
        "{flag}"
    );
    assert_eq!(stdout(&land(&["swan-lake#2"])), flag);
    // With --workspace naming a new one: the plan, nothing created.
    let new_ws = t.f.root.join("work/new-workspace");
    let new_ws = new_ws.to_str().unwrap();
    let flag = stdout(&land(&["--from", "swan-lake#2", "--workspace", new_ws]));
    assert!(flag.contains("would run swl start --from"), "{flag}");
    assert_eq!(stdout(&land(&["swan-lake#2", "--workspace", new_ws])), flag);
    assert!(!Path::new(new_ws).exists());
    // The MR given twice, or a workspace given twice: refused.
    failed(
        &land(&["swan-lake#2", "--from", "swan-lake#2"]),
        2,
        "the consumer MR swan-lake#2 cannot be used with --from swan-lake#2",
    );
    let ws = t.ws.display().to_string();
    failed(
        &land(&["SL-0020-land", "--workspace", &ws]),
        2,
        "the workspace SL-0020-land cannot be used with --workspace",
    );
}

#[test]
fn land_from_rejoins_a_workspace_removed_by_hand() {
    let t = Change::new("land-rejoin");
    t.mirror_at_once();
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::MergeNow]);
    t.f.api.on_merge("swan-lake", 2, &[MergeReply::MergeNow]);
    let heads = [&t.consumer, &t.common].map(|d| t.f.git(d, &["rev-parse", "HEAD"]));
    // rm -rf: the sources keep the worktrees, holding the branches.
    fs::remove_dir_all(&t.ws).unwrap();
    let out = t.land_from(&[]);
    let log = stdout(&out);
    let rejoined = t.f.root.join("work/sl-0020-land");
    for ((repo, dir), head) in [("swan-lake", &t.consumer), ("swan-lake-common", &t.common)]
        .into_iter()
        .zip(&heads)
    {
        assert!(
            log.contains(&format!(
                "swl start: pruned the worktree {} (branch sl-0020-land at {head}) of {}, \
                 whose directory is gone (git worktree remove)",
                dir.display(),
                t.f.source(repo).display()
            )),
            "{log}"
        );
    }
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert!(
        log.contains(&format!("removed {}", rejoined.display())),
        "{log}"
    );
    assert!(!rejoined.exists(), "{log}");
}

/// A followed run that joins the consumer MR: what the `direnv allow` of
/// `swl start` writes, on either stream, is the run's lines, never left to
/// the terminal that the display redraws.
#[test]
fn land_follow_keeps_what_direnv_allow_writes_in_the_runs_lines() {
    let t = Change::new("land-follow-direnv");
    t.mirror_at_once();
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::MergeNow]);
    t.f.api.on_merge("swan-lake", 2, &[MergeReply::MergeNow]);
    fs::remove_dir_all(&t.ws).unwrap();
    fs::write(
        t.f.root.join("fakebin/direnv"),
        "#!/bin/sh\necho \"$*\" >> \"$DIRENV_LOG\"\n\
         echo direnv-child-stdout\necho direnv-child-stderr >&2\n",
    )
    .unwrap();
    let args = [
        "land",
        "--foreground",
        "swan-lake#2",
        "--follow",
        "--interval",
        "1",
        "--timeout",
        "120",
    ];
    let out = t.f.swl_env(&t.f.root, &args, &[("SWL_FJ_KEYS", &t.keys)]);
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    let rejoined = t.f.root.join("work/sl-0020-land/swan-lake");
    // The fixture's own swl start allowed the workspace before it was removed.
    let calls = t.f.direnv_calls();
    assert!(
        calls.ends_with(&format!("\nallow {}\n", rejoined.display())),
        "{calls}"
    );
    for line in [
        "direnv-child-stdout\n".to_string(),
        "direnv-child-stderr\n".to_string(),
        format!("direnv allow {}\n", rejoined.display()),
    ] {
        assert!(log.contains(&line), "{log}");
    }
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("direnv"),
        "{}",
        text(&out)
    );
}

#[test]
fn land_refuses_a_fresh_workspace_that_holds_no_change() {
    let f = Forge::new("land-fresh");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &[
            "start",
            "SL-0021-fresh",
            "swan-lake",
            "swan-lake-common@lib",
        ],
    ));
    let ws = work.join("SL-0021-fresh").display().to_string();
    let out = f.swl_env(
        &f.root,
        &["land", "--foreground", "--workspace", &ws],
        &[("SWL_FJ_KEYS", &keys)],
    );
    failed(
        &out,
        4,
        "swl land: waits for anyone: no consumer checkout holds a change: none has commits of \
         its own or a pushed branch (swan-lake: no change (HEAD is in origin/master)); commit on a topic branch and swl publish the consumer, or join a \
         published change with swl land --from <consumer>#<MR>",
    );
    assert!(!text(&out).contains("nothing to land"), "{}", text(&out));
    assert!(work.join("SL-0021-fresh/swan-lake").exists());
    assert!(f.api.writes().is_empty());
    // A dry run says the same, and exits 0.
    let log = stdout(&f.swl_env(
        &f.root,
        &["land", "--foreground", "--dry-run", "--workspace", &ws],
        &[("SWL_FJ_KEYS", &keys)],
    ));
    assert!(log.contains("no consumer checkout holds a change"), "{log}");

    // Colour: never into a pipe by default; with --color always or
    // CLICOLOR_FORCE; never with NO_COLOR or --color never.
    let colored = |args: &[&str], env: &[(&str, &str)]| {
        let mut all = vec!["land", "--foreground", "--workspace", &ws];
        all.extend(args);
        let mut env = env.to_vec();
        env.push(("SWL_FJ_KEYS", &keys));
        let out = out_text(&f.swl_env(&f.root, &all, &env));
        let plain = out.replace("\x1b[1mswl land\x1b[0m: ", "swl land: ");
        let plain = plain.replace("\x1b[33m", "").replace("\x1b[0m", "");
        assert!(!plain.contains('\x1b'), "{out:?}");
        assert!(
            plain.contains("swl land: waits for anyone: no consumer checkout holds a change"),
            "{out:?}"
        );
        out != plain
    };
    assert!(!colored(&[], &[]));
    assert!(colored(&["--color", "always"], &[]));
    assert!(colored(&[], &[("CLICOLOR_FORCE", "1")]));
    assert!(!colored(&[], &[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "1")]));
    assert!(!colored(&["--color", "never"], &[("CLICOLOR_FORCE", "1")]));
}

#[test]
fn land_refuses_a_workspace_whose_consumer_is_detached_at_the_base() {
    let f = Forge::new("land-detached");
    f.add_consumer("nixos-config");
    f.api.make_private("nixos-config");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0022-held", "swan-lake-common@lib", "swan-lake"],
    ));
    let ws = work.join("SL-0022-held");
    let ws_s = ws.display().to_string();
    stdout(&f.swl(
        &f.root,
        &[
            "ws",
            "add",
            "nixos-config",
            "--workspace",
            &ws_s,
            "--detached",
        ],
    ));
    let land = || {
        f.swl_env(
            &f.root,
            &[
                "land",
                "--foreground",
                "--workspace",
                &ws_s,
                "--timeout",
                "0",
            ],
            &[("SWL_FJ_KEYS", &keys)],
        )
    };

    // Without an MR of the workspace's branch: no change to land.
    let out = land();
    failed(
        &out,
        4,
        "no consumer checkout holds a change: none has commits of its own or a pushed branch \
         (nixos-config: not a change (detached at origin/master); swan-lake: no \
         change (HEAD is in origin/master))",
    );
    assert!(!text(&out).contains("nothing to land"), "{}", text(&out));

    // A forge that cannot be asked whether the workspace's MR is open:
    // land stops, to rerun, and removes nothing.
    let out = f.swl_env(
        &f.root,
        &[
            "land",
            "--foreground",
            "--workspace",
            &ws_s,
            "--timeout",
            "0",
        ],
        &[
            ("SWL_FJ_KEYS", &keys),
            ("SWL_FORGE_API", "http://127.0.0.1:9/api/v1"),
        ],
    );
    failed(&out, 5, ": cannot look up the MR of sl-0022-held: ");
    assert!(text(&out).contains("; rerun swl land"), "{}", text(&out));
    assert!(
        !text(&out).contains("no consumer checkout holds a change"),
        "{}",
        text(&out)
    );
    assert!(ws.join("nixos-config").exists());

    // nixos-config#9 is open on the workspace's branch, which the checkout
    // is not on: switch it there, or land --from it elsewhere.
    let head = f.commit_on_forge("nixos-config", "sl-0022-held", "nixos-config-2");
    f.git(
        &f.forge_repo("nixos-config"),
        &["update-ref", "refs/pull/9/head", &head],
    );
    f.api
        .set_pr("nixos-config", 9, "open", "sl-0022-held", &head, None);
    let consumer = ws.join("nixos-config");
    let out = land();
    failed(
        &out,
        4,
        &format!(
            "swl land: nixos-config\n└─ waits for anyone: nixos-config: not a change (detached at \
             origin/master); next: git -C {} switch sl-0022-held, then swl land\n   {} is open \
             on sl-0022-held, the workspace's branch; or swl land --from nixos-config#9 \
             --workspace <new-path>, which makes a workspace of its own and needs the branches of \
             its shared MRs not checked out here",
            consumer.display(),
            mention("nixos-config", 9)
        ),
    );
    assert!(f.api.writes().is_empty(), "{:?}", f.api.writes());
    assert!(consumer.exists());

    // As the hint says: on the branch, land goes on to the MR.
    f.git(&consumer, &["switch", "-q", "sl-0022-held"]);
    let out = land();
    assert!(
        f.api
            .writes()
            .iter()
            .any(|w| w.starts_with("POST /api/v1/repos/binarin/nixos-config/pulls/9/merge")),
        "{}\n{:?}",
        text(&out),
        f.api.writes()
    );
}

#[test]
fn land_checks_the_consumer_mr_and_branch() {
    let t = Change::new("land-mismatch");
    t.mirror_at_once();
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::MergeNow]);
    // A dry run needs no fj login, but the gate needs the private
    // consumer's MR: without the login it stops there, nothing merged.
    let ws = t.ws.display().to_string();
    let log = stdout(&t.f.swl_env(
        &t.f.root,
        &["land", "--foreground", "--dry-run", "--workspace", &ws],
        &[("SWL_FJ_KEYS", "/nonexistent/keys.json")],
    ));
    assert!(
        log.contains(
            "waits for anyone: swan-lake#2: not readable anonymously, and no fj login: no such \
             MR, or the repo is private, so its CI cannot gate swan-lake-common#1 at "
        ),
        "{log}"
    );
    assert!(
        !log.contains("would mark swan-lake-common#1 ready"),
        "{log}"
    );
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(log.contains("would mark swan-lake-common#1 ready"), "{log}");
    // A draft flag without a WIP: title is for someone to clear on the forge.
    let path = "/api/v1/repos/binarin/swan-lake-common/pulls/1";
    let pr = t.f.api.responses.lock().unwrap()[path].clone();
    let mut v: serde_json::Value = serde_json::from_str(&pr).unwrap();
    v["title"] = "t".into();
    t.f.api
        .responses
        .lock()
        .unwrap()
        .insert(path.into(), v.to_string());
    failed(
        &t.land(&[]),
        4,
        "swan-lake-common#1 is a draft without a WIP: title; mark it ready on the forge",
    );
    v["draft"] = false.into();
    t.f.api
        .responses
        .lock()
        .unwrap()
        .insert(path.into(), v.to_string());
    // The MR at the consumer's head is another branch's.
    let head = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    t.f.api.set_pr("swan-lake", 2, "open", "other", &head, None);
    let out = t.land(&[]);
    failed(&out, 4, "swan-lake#2 is not the MR of sl-0020-land at");
    assert!(String::from_utf8_lossy(&out.stdout).contains("swan-lake-common#1 is merged"));
    assert_eq!(
        t.f.git(&t.consumer, &["rev-parse", "HEAD"]),
        head,
        "nothing finalized"
    );
    // The consumer's remote branch moved on elsewhere: rebase first.
    t.f.api
        .set_pr("swan-lake", 2, "open", "sl-0020-land", &head, None);
    t.f.commit_on_forge("swan-lake", "sl-0020-land", "theirs");
    let out = t.land(&[]);
    failed(&out, 4, "merge or rebase onto origin/sl-0020-land");
    assert_eq!(t.f.git(&t.consumer, &["rev-parse", "HEAD"]), head);
    assert!(
        !t.f.api
            .writes()
            .iter()
            .any(|w| w.contains("swan-lake/pulls/2")),
        "{:?}",
        t.f.api.writes()
    );
}

impl Change {
    /// The head of common#1.
    fn common_head(&self) -> String {
        self.f.git(&self.common, &["rev-parse", "HEAD"])
    }

    /// The forge writes since `from`, without the bodies of merge requests:
    /// `METHOD path`, and for a merge request whether it waits for checks.
    fn writes_since(&self, from: usize) -> Vec<String> {
        self.f.api.writes()[from..]
            .iter()
            .map(|w| {
                let (head, body) = w.split_once(" {").map_or((w.as_str(), ""), |(h, b)| (h, b));
                let head = head.trim_end();
                match head.ends_with("/merge") && head.starts_with("POST") {
                    true if body.contains("\"merge_when_checks_succeed\":true") => {
                        format!("{head} when checks succeed")
                    }
                    true => format!("{head} now"),
                    false => head.to_string(),
                }
            })
            .collect()
    }
}

const COMMON_MERGE: &str = "/api/v1/repos/binarin/swan-lake-common/pulls/1/merge";

#[test]
fn land_merges_an_mr_with_green_checks_directly() {
    let t = Change::new("land-green");
    t.mirror_at_once();
    let c2 = t.common_head();
    t.f.api.set_status("swan-lake-common", &c2, "success");

    // A dry run says so, and writes nothing.
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(
        log.contains(&format!(
            "would merge swan-lake-common#1 at {} now, its checks being green",
            &c2[..12]
        )),
        "{log}"
    );
    assert!(log.contains("then: swan-lake-common#1 is merged"), "{log}");
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());

    // A plain merge. With SWL_LOG=debug, the writes and the decisions on
    // stderr, without the token (which `land` checks).
    let out = t.land_env(&[], &[("SWL_LOG", "debug")]);
    let err = String::from_utf8_lossy(&out.stderr);
    for want in [
        &format!("POST http://127.0.0.1:{}{COMMON_MERGE}", t.f.api.port),
        "status=200",
        "the pass ends",
        "authed=true",
    ] {
        assert!(err.contains(want), "{want:?} in {err}");
    }
    let log = out_text(&out);
    assert!(log.contains("swan-lake-common#1 is merged"), "{log}");
    assert!(!log.contains("swan-lake-common#1 waits for CI"), "{log}");
    let writes = t.f.api.writes();
    let post = writes
        .iter()
        .find_map(|w| w.strip_prefix(&format!("POST {COMMON_MERGE} ")))
        .unwrap();
    let post: serde_json::Value = serde_json::from_str(post).unwrap();
    assert_eq!(
        post,
        serde_json::json!({"Do": "fast-forward-only", "delete_branch_after_merge": true,
                           "head_commit_id": c2})
    );
    assert_eq!(
        t.writes_since(0)[..2],
        [
            "PATCH /api/v1/repos/binarin/swan-lake-common/pulls/1".to_string(),
            format!("POST {COMMON_MERGE} now"),
        ]
    );
    // The consumer's landing has no status yet: its merge is scheduled.
    failed(&out, 5, "swan-lake#2 waits for CI, then it merges");
    assert!(t.f.api.is_scheduled("swan-lake", 2));
    assert_eq!(
        t.writes_since(2).last().unwrap(),
        "POST /api/v1/repos/binarin/swan-lake/pulls/2/merge when checks succeed"
    );

    // CI reports success on the landing: the forge merges it by itself, and
    // the rerun finds it merged.
    // The run that lands it fast-forwards the consumer's view.
    let view = t.f.add_view("swan-lake");
    let old = t.f.git(&view, &["rev-parse", "HEAD"]);
    let landing = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    let writes = t.f.api.writes().len();
    t.f.api.set_status("swan-lake", &landing, "success");
    assert!(!t.f.api.is_scheduled("swan-lake", 2));
    let log = stdout(&t.land(&[]));
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert!(!t.ws.exists(), "{log}");
    assert_eq!(t.f.api.writes().len(), writes, "nothing more to write");
    let new =
        t.f.git(&t.f.forge_repo("swan-lake"), &["rev-parse", "master"]);
    assert_eq!(t.f.git(&view, &["rev-parse", "HEAD"]), new);
    assert!(
        log.contains(&format!(
            "swl land: views\n├─ swan-lake: fast-forwarded {} from {} to {} (origin/master)\n╵",
            view.display(),
            &old[..12],
            &new[..12]
        )),
        "{log}"
    );
}

#[test]
fn land_removes_the_workspace_when_fetch_prunes_the_merged_branch() {
    let t = Change::new("land-prune");
    // As in the user's git config: a fetch drops the tracking branches of
    // the branches that a merge deleted.
    for repo in ["swan-lake", "swan-lake-common"] {
        t.f.git(&t.f.source(repo), &["config", "fetch.prune", "true"]);
    }
    t.mirror_at_once();
    let c2 = t.common_head();
    t.f.api.set_status("swan-lake-common", &c2, "success");
    failed(&t.land(&[]), 5, "swan-lake#2 waits for CI, then it merges");
    let landing = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    t.f.api.set_status("swan-lake", &landing, "success");

    // The merge deleted the branch, and the fetch prunes it: the consumer
    // is landed by the MR of its branch.
    let ws = t.ws.display().to_string();
    let status = stdout(&t.f.swl_env(
        &t.f.root,
        &["status", "--workspace", &ws],
        &[("SWL_FJ_KEYS", &t.keys)],
    ));
    assert_eq!(
        t.f.git(
            &t.consumer,
            &["for-each-ref", "refs/remotes/origin/sl-0020-land"]
        ),
        "",
        "{status}"
    );
    let row = status
        .lines()
        .find(|l| l.starts_with("swan-lake "))
        .unwrap();
    assert!(
        row.split_whitespace().collect::<Vec<_>>()[1..4] == ["landed", "waits:", "nobody"],
        "{status}"
    );
    assert!(
        status.contains(&format!(
            "swan-lake#2: merged as {}; sl-0020-land is gone on the remote",
            &landing[..12]
        )),
        "{status}"
    );

    let out = t.land(&[]);
    let log = out_text(&out);
    assert!(out.status.success(), "{}", text(&out));
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert!(
        !log.contains("no consumer checkout holds a change"),
        "{log}"
    );
    assert!(!t.ws.exists(), "{log}");
}

/// Forgejo's 405 for a branch protection `reason`.
fn protected(reason: &str) -> MergeReply {
    MergeReply::Status(405, format!("not allowed to merge [reason: {reason}]"))
}

#[test]
fn land_merges_a_scheduled_mr_directly_once_its_checks_are_green() {
    let t = Change::new("land-scheduled");
    t.mirror_at_once();
    let c2 = t.common_head();
    t.f.api.set_status("swan-lake-common", &c2, "pending");

    // Pending: a dry run plans the scheduled merge; the run schedules it.
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(
        log.contains("then: swan-lake-common#1 merges when its checks succeed"),
        "{log}"
    );
    assert!(t.f.api.writes().is_empty());
    failed(
        &t.land(&[]),
        5,
        "waits for nobody: swan-lake-common#1 waits for CI, then it merges",
    );
    assert_eq!(
        t.writes_since(0),
        [
            "PATCH /api/v1/repos/binarin/swan-lake-common/pulls/1".to_string(),
            format!("POST {COMMON_MERGE} when checks succeed"),
        ]
    );
    assert!(t.f.api.is_scheduled("swan-lake-common", 1));

    // Green without a status event that would start the scheduled merge:
    // it stays scheduled on the forge. A dry run plans the direct merge.
    t.f.api
        .set_status_without_event("swan-lake-common", &c2, "success");
    assert!(t.f.api.is_scheduled("swan-lake-common", 1));
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(log.contains("would merge swan-lake-common#1"), "{log}");
    assert!(!log.contains("waits for CI"), "{log}");
    assert_eq!(t.f.api.writes().len(), 2, "a dry run writes nothing");

    // Green as far as reported, but a required check has not reported, its
    // run still going: the direct merge is refused, and the schedule stays
    // (Forgejo answers that it is scheduled already).
    t.f.api.on_merge(
        "swan-lake-common",
        1,
        &[protected("Not all required status checks successful")],
    );
    t.f.api.add_run(
        "swan-lake-common",
        mr_run(31, "check.yaml", "running", 1, &c2),
    );
    let out = t.land(&[]);
    failed(
        &out,
        5,
        "waits for nobody: swan-lake-common#1: a required status check has not passed yet (HTTP 405: not allowed to merge [reason: Not all required status checks successful]); its merge is scheduled for when its checks succeed; rerun swl land",
    );
    assert!(t.f.api.is_scheduled("swan-lake-common", 1));
    assert_eq!(
        t.writes_since(2),
        [
            format!("POST {COMMON_MERGE} now"),
            format!("POST {COMMON_MERGE} when checks succeed"),
        ]
    );

    // Allowed now: merged directly; the merge deletes the schedule.
    let out = t.land(&[]);
    let log = out_text(&out);
    assert!(log.contains("swan-lake-common#1 is merged"), "{log}");
    assert!(!log.contains("swan-lake-common#1 waits for CI"), "{log}");
    assert_eq!(t.writes_since(4)[0], format!("POST {COMMON_MERGE} now"));
    assert!(!t.f.api.is_scheduled("swan-lake-common", 1));
    assert_eq!(
        t.f.git(
            &t.f.forge_repo("swan-lake-common"),
            &["rev-parse", "master"]
        ),
        c2
    );
    failed(&out, 5, "swan-lake#2 waits for CI, then it merges");
}

#[test]
fn land_keeps_or_makes_the_schedule_when_a_green_mr_may_not_be_merged() {
    let t = Change::new("land-refused");
    let c2 = t.common_head();
    t.f.api.set_status("swan-lake-common", &c2, "success");

    // Not on the merge whitelist: for the owner; the merge is scheduled.
    t.f.api.on_merge(
        "swan-lake-common",
        1,
        &[MergeReply::Status(
            405,
            "User not allowed to merge PR".into(),
        )],
    );
    failed(
        &t.land(&[]),
        3,
        "waits for the owner: merge swan-lake-common#1 (the forge refused: HTTP 405: User not allowed to merge PR); its merge is scheduled for when its checks succeed; or, as the owner, swl land --direct pushes it to its base instead",
    );
    assert!(t.f.api.is_scheduled("swan-lake-common", 1));
    assert_eq!(
        t.writes_since(1),
        [
            format!("POST {COMMON_MERGE} now"),
            format!("POST {COMMON_MERGE} when checks succeed"),
        ]
    );

    // Missing approvals: for the owner; the schedule stays.
    t.f.api.on_merge(
        "swan-lake-common",
        1,
        &[protected("Does not have enough approvals")],
    );
    failed(
        &t.land(&[]),
        3,
        "waits for the owner: approve swan-lake-common#1 on the forge (HTTP 405: not allowed to merge [reason: Does not have enough approvals]); its merge is scheduled for when its checks succeed; then rerun swl land; or, as the owner, swl land --direct pushes it to its base instead",
    );
    assert!(t.f.api.is_scheduled("swan-lake-common", 1));

    // Behind the base: rebase, for anyone.
    t.f.api.on_merge(
        "swan-lake-common",
        1,
        &[protected("The head branch is behind the base branch")],
    );
    failed(
        &t.land(&[]),
        4,
        "waits for anyone: rebase sl-0020-land onto master: rerun swl land, or swl refresh (",
    );
    assert!(t.f.api.is_scheduled("swan-lake-common", 1));

    // Scheduling is refused too: only reported.
    t.f.api.scheduled.lock().unwrap().clear();
    let refused = MergeReply::Status(405, "User not allowed to merge PR".into());
    t.f.api
        .on_merge("swan-lake-common", 1, &[refused.clone(), refused]);
    failed(
        &t.land(&[]),
        3,
        "merge swan-lake-common#1 (the forge refused: HTTP 405: User not allowed to merge PR); scheduling its merge was refused too: HTTP 405: User not allowed to merge PR",
    );
    assert!(!t.f.api.is_scheduled("swan-lake-common", 1));
    let writes = t.f.api.writes();
    assert!(
        writes
            .iter()
            .all(|w| w.starts_with("POST ") || w.starts_with("PATCH ")),
        "{writes:?}"
    );
}

#[test]
fn land_merges_directly_when_the_checks_turn_green_as_the_merge_is_scheduled() {
    let t = Change::new("land-race");
    t.mirror_at_once();
    let c2 = t.common_head();
    t.f.api.set_status("swan-lake-common", &c2, "pending");
    t.f.api.on_merge(
        "swan-lake-common",
        1,
        &[MergeReply::ScheduleAsChecksTurnGreen],
    );
    let out = t.land(&[]);
    let log = out_text(&out);
    assert!(
        log.contains("├─ its checks turned green as the merge was scheduled"),
        "{log}"
    );
    assert!(log.contains("swan-lake-common#1 is merged"), "{log}");
    assert!(!log.contains("swan-lake-common#1 waits for CI"), "{log}");
    assert_eq!(
        t.writes_since(0)[..3],
        [
            "PATCH /api/v1/repos/binarin/swan-lake-common/pulls/1".to_string(),
            format!("POST {COMMON_MERGE} when checks succeed"),
            format!("POST {COMMON_MERGE} now"),
        ]
    );
    assert!(!t.f.api.is_scheduled("swan-lake-common", 1));
    // On to the consumer, in the same run.
    failed(&out, 5, "swan-lake#2 waits for CI, then it merges");

    // The race again on the consumer, whose direct merge a required check
    // refuses, its run still going: the schedule from before stays, not
    // asked for again.
    let landing = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    t.f.api.scheduled.lock().unwrap().clear();
    t.f.api.set_status("swan-lake", &landing, "pending");
    t.f.api.add_run(
        "swan-lake",
        mr_run(32, "check.yaml", "running", 2, &landing),
    );
    let writes = t.f.api.writes().len();
    t.f.api.on_merge(
        "swan-lake",
        2,
        &[
            MergeReply::ScheduleAsChecksTurnGreen,
            protected("Not all required status checks successful"),
        ],
    );
    failed(
        &t.land(&[]),
        5,
        "swan-lake#2: a required status check has not passed yet (HTTP 405: not allowed to merge [reason: Not all required status checks successful]); its merge stays scheduled for when its checks succeed",
    );
    assert!(t.f.api.is_scheduled("swan-lake", 2));
    assert_eq!(
        t.writes_since(writes),
        [
            "POST /api/v1/repos/binarin/swan-lake/pulls/2/merge when checks succeed".to_string(),
            "POST /api/v1/repos/binarin/swan-lake/pulls/2/merge now".to_string(),
        ]
    );
}

#[test]
fn land_reads_a_500_to_a_fast_forward_merge_by_ancestry() {
    let t = Change::new("land-500");
    let c2 = t.common_head();
    t.f.api.set_status("swan-lake-common", &c2, "success");
    let forge_common = t.f.forge_repo("swan-lake-common");

    // A 500 to a head that contains the base: an error, as the forge said.
    t.f.api.on_merge(
        "swan-lake-common",
        1,
        &[MergeReply::Status(500, String::new())],
    );
    failed(
        &t.land(&[]),
        2,
        &format!(
            "merge request of {}: HTTP 500",
            mention("swan-lake-common", 1)
        ),
    );

    // The base moves as the merge is requested: Forgejo's 500 is told as
    // not fast-forward by the head that no longer contains master.
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::BaseMovesFirst]);
    let out = t.land(&[]);
    let moved = t.f.git(&forge_common, &["rev-parse", "master"]);
    failed(
        &out,
        4,
        &format!(
            "swan-lake-common#1 is not mergeable by fast-forward: HTTP 500; its head {} does not \
             contain origin/master at {})",
            &c2[..12],
            &moved[..12]
        ),
    );
    assert_eq!(
        t.writes_since(0),
        [
            "PATCH /api/v1/repos/binarin/swan-lake-common/pulls/1".to_string(),
            format!("POST {COMMON_MERGE} now"),
            format!("POST {COMMON_MERGE} now"),
        ]
    );

    // Known behind the base, and not rebased (an untracked file in its
    // checkout): the head is not asked to merge at all.
    fs::write(t.common.join("notes.txt"), "wip").unwrap();
    let writes = t.f.api.writes().len();
    let out = t.land(&[]);
    failed(
        &out,
        4,
        &format!(
            "waits for anyone: swan-lake-common#1: sl-0020-land does not contain origin/master at \
             {}, and its checkout {} is not rebased: it has uncommitted or untracked files: ?? \
             notes.txt; commit or remove them; then rerun swl land (or swl refresh)",
            &moved[..12],
            t.common.display()
        ),
    );
    assert_eq!(t.f.api.writes().len(), writes, "{:?}", t.f.api.writes());
    assert_eq!(t.f.git(&forge_common, &["rev-parse", "master"]), moved);
    assert_eq!(t.common_head(), c2);
}

impl Change {
    /// `swl refresh` of the workspace.
    fn refresh(&self, extra: &[&str]) -> Output {
        let ws = self.ws.display().to_string();
        let mut args = vec!["refresh", "--workspace", &ws, "--timeout", "0"];
        args.extend(extra);
        self.f
            .swl_env(&self.f.root, &args, &[("SWL_FJ_KEYS", &self.keys)])
    }

    /// The head of `branch` in the forge's `repo`.
    fn forge_head(&self, repo: &str, branch: &str) -> String {
        self.f.git(&self.f.forge_repo(repo), &["rev-parse", branch])
    }

    /// Runs `script` once when a push from `repo`'s source reaches the
    /// forge, before the forge reads the push (git's
    /// `remote.origin.receivepack`); the file that says it ran.
    fn before_receive(&self, repo: &str, script: &str) -> PathBuf {
        let wrapper = self.f.root.join(format!("receive-pack-{repo}"));
        let ran = self.f.root.join(format!("receive-pack-{repo}.ran"));
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nif [ ! -e {ran} ]; then\ntouch {ran}\n{script}\nfi\nexec git \
                 receive-pack \"$@\"\n",
                ran = ran.display()
            ),
        )
        .unwrap();
        let mut perms = fs::metadata(&wrapper).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        fs::set_permissions(&wrapper, perms).unwrap();
        self.f.git(
            &self.f.source(repo),
            &[
                "config",
                "remote.origin.receivepack",
                &wrapper.display().to_string(),
            ],
        );
        ran
    }

    /// The worktrees of `repo`'s source, by path.
    fn worktrees(&self, repo: &str) -> Vec<String> {
        self.f
            .git(&self.f.source(repo), &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .map(str::to_string)
            .collect()
    }
}

#[test]
fn land_rebases_a_shared_mr_behind_its_base_and_schedules_its_merge() {
    let t = Change::new("land-rebase");
    t.mirror_at_once();
    let c2 = t.common_head();
    t.f.api.set_status("swan-lake-common", &c2, "success");
    let moved =
        t.f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "o");

    // A dry run plans the rebase and writes nothing.
    let refs = t.forge_refs();
    let worktrees = t.worktrees("swan-lake-common");
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(
        log.contains(&format!(
            "would rebase sl-0020-land of swan-lake-common#1 (1 commit) onto origin/master at {}, \
             and push it with --force-with-lease=refs/heads/sl-0020-land:{}",
            &moved[..12],
            &c2[..12]
        )),
        "{log}"
    );
    assert!(
        log.contains("then: CI runs on the new head of swan-lake-common#1"),
        "{log}"
    );
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.worktrees("swan-lake-common"), worktrees);
    assert_eq!(t.common_head(), c2);
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());

    // Rebased in a scratch worktree, pushed with a lease on the head read,
    // the checkout moved to it; its CI is pending, so its merge is
    // scheduled, and nothing is merged now.
    let out = t.land_env(&[], &[("SWL_LOG", "swl::cmd=debug")]);
    failed(
        &out,
        5,
        "waits for nobody: swan-lake-common#1 waits for CI, then it merges",
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!("--force-with-lease=refs/heads/sl-0020-land:{c2}")),
        "{err}"
    );
    let rebased = t.forge_head("swan-lake-common", "sl-0020-land");
    assert_ne!(rebased, c2);
    assert_eq!(
        t.f.git(&t.common, &["rev-parse", "HEAD^"]),
        moved,
        "on the new master"
    );
    assert_eq!(t.common_head(), rebased);
    assert_eq!(t.f.git(&t.common, &["status", "--porcelain"]), "");
    assert_eq!(
        t.forge_head("swan-lake-common", "refs/pull/1/head"),
        rebased
    );
    assert_eq!(t.forge_head("swan-lake-common", "master"), moved);
    assert_eq!(t.worktrees("swan-lake-common"), worktrees);
    assert_eq!(
        t.writes_since(0),
        [
            "PATCH /api/v1/repos/binarin/swan-lake-common/pulls/1".to_string(),
            format!("POST {COMMON_MERGE} when checks succeed"),
        ]
    );
    assert!(t.f.api.writes()[1].contains(&rebased));

    // swl status shows it with CI pending; swl refresh has nothing to do.
    let ws = t.ws.display().to_string();
    let status = stdout(&t.f.swl_env(
        &t.f.root,
        &["status", "--workspace", &ws],
        &[("SWL_FJ_KEYS", &t.keys)],
    ));
    assert!(
        support::line(&status, "└─ lib: swan-lake-common@lib").contains("CI pending"),
        "{status}"
    );
    let log = stdout(&t.refresh(&[]));
    assert!(
        log.contains(&format!(
            "swl refresh: {}\n└─ sl-0020-land contains origin/master already",
            mention("swan-lake-common", 1)
        )),
        "{log}"
    );
}

#[test]
fn refresh_is_a_no_op_when_every_branch_contains_its_base() {
    let t = Change::new("refresh-current");
    let refs = t.forge_refs();
    let log = stdout(&t.refresh(&[]));
    assert!(
        log.contains(&format!(
            "swl refresh: {}\n└─ sl-0020-land contains origin/master already",
            mention("swan-lake-common", 1)
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "swl refresh: {}\n└─ sl-0020-land contains origin/master already",
            mention("swan-lake", 2)
        )),
        "{log}"
    );
    assert_eq!(t.forge_refs(), refs);
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
}

#[test]
fn refresh_says_a_shared_mr_on_master_is_there_already() {
    let t = Change::new("refresh-shared-in-base");
    let c2 = t.common_head();
    t.f.git(
        &t.f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/heads/master", &c2],
    );
    let log = stdout(&t.refresh(&[]));
    assert!(
        log.contains(&format!(
            "swl refresh: {}\n└─ sl-0020-land is in origin/master already: nothing to rebase",
            mention("swan-lake-common", 1)
        )),
        "{log}"
    );
}

/// Common's change alone in the workspace `SL-0109-in-base`, its branch
/// pushed and common#1 open from it.
fn common_alone_published(f: &Forge) -> (PathBuf, String) {
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0109-in-base", "swan-lake-common"]));
    let ws = work.join("SL-0109-in-base");
    let common = ws.join("swan-lake-common");
    fs::write(common.join("value.txt"), "c2").unwrap();
    f.git(&common, &["commit", "-qam", "c2"]);
    f.git(&common, &["push", "-q", "origin", "sl-0109-in-base"]);
    let c2 = f.git(&common, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/pull/1/head", &c2],
    );
    f.api
        .set_pr("swan-lake-common", 1, "open", "sl-0109-in-base", &c2, None);
    (ws, c2)
}

#[test]
fn refresh_names_the_mr_of_a_branch_in_its_base_and_its_state() {
    let f = Forge::new("refresh-in-base");
    let keys = f.login().display().to_string();
    let (ws, c2) = common_alone_published(&f);
    let refresh = || {
        let ws = ws.display().to_string();
        let args = ["refresh", "--workspace", &ws, "--timeout", "0"];
        stdout(&f.swl_env(&f.root, &args, &[("SWL_FJ_KEYS", &keys)]))
    };
    let nothing = format!("swl refresh: nothing to refresh in {}\n", ws.display());

    // Behind nothing: the open MR is refreshed, with nothing to rebase.
    let log = refresh();
    assert!(
        log.contains("└─ sl-0109-in-base contains origin/master already: nothing to rebase"),
        "{log}"
    );

    // Its head pushed to master without the forge's merge (as a merge
    // train or `land --direct` does), common#1 open still: named, and why
    // nothing is done.
    f.git(
        &f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/heads/master", &c2],
    );
    let refs = f.git(&f.forge_repo("swan-lake-common"), &["for-each-ref"]);
    let log = refresh();
    assert_eq!(
        log,
        format!(
            "{nothing}swl refresh: {}: open; sl-0109-in-base is in origin/master already: \
             nothing to rebase",
            mention("swan-lake-common", 1)
        )
    );
    assert!(!log.contains("no open MR"), "{log}");

    // Closed since: said so.
    f.api.set_pr(
        "swan-lake-common",
        1,
        "closed",
        "sl-0109-in-base",
        &c2,
        None,
    );
    let log = refresh();
    assert!(
        log.contains(&format!(
            "swl refresh: {}: closed without merging; sl-0109-in-base is in origin/master \
             already: nothing to rebase",
            mention("swan-lake-common", 1)
        )),
        "{log}"
    );

    // Merged: as status reads it.
    f.api.set_pr(
        "swan-lake-common",
        1,
        "merged",
        "sl-0109-in-base",
        &c2,
        Some(&c2),
    );
    let log = refresh();
    assert!(
        log.contains(&format!(
            "swl refresh: {}: merged as {}",
            mention("swan-lake-common", 1),
            &c2[..12]
        )),
        "{log}"
    );
    assert!(log.ends_with(": nothing to rebase"), "{log}");
    assert!(f.api.writes().is_empty(), "{:?}", f.api.writes());
    assert_eq!(
        f.git(&f.forge_repo("swan-lake-common"), &["for-each-ref"]),
        refs
    );
}

#[test]
fn refresh_says_why_a_workspace_without_an_mr_has_nothing_to_refresh() {
    let f = Forge::new("refresh-no-mr");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0110-local", "swan-lake-common"]));
    let ws = work.join("SL-0110-local");
    let common = ws.join("swan-lake-common");
    fs::write(common.join("value.txt"), "c2").unwrap();
    f.git(&common, &["commit", "-qam", "c2"]);
    let ws = ws.display().to_string();
    let log = stdout(&f.swl_env(
        &f.root,
        &["refresh", "--workspace", &ws, "--timeout", "0"],
        &[("SWL_FJ_KEYS", &keys)],
    ));
    assert_eq!(
        log,
        format!(
            "swl refresh: nothing to refresh in {ws}\nswl refresh: swan-lake-common: no MR \
             (local; next: swl publish swan-lake-common)"
        )
    );
}

#[test]
fn refresh_stops_for_a_checkout_that_is_not_clean_or_not_at_the_remote_head() {
    let t = Change::new("refresh-stops");
    let c2 = t.common_head();
    t.f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "o");
    let refs = t.forge_refs();
    let stops = |needle: &str| {
        let out = t.refresh(&[]);
        failed(&out, 4, needle);
        assert_eq!(t.forge_refs(), refs);
    };

    // A dry run says what it would do, and writes nothing.
    let log = stdout(&t.refresh(&["--dry-run"]));
    assert!(
        log.contains("would rebase sl-0020-land of swan-lake-common#1"),
        "{log}"
    );
    assert!(log.contains("dry run, nothing was written"), "{log}");
    assert_eq!(t.forge_refs(), refs);

    // An untracked file, which is not swl's.
    fs::write(t.common.join("result-notes.md"), "n").unwrap();
    stops("is not rebased: it has uncommitted or untracked files: ?? result-notes.md");
    fs::remove_file(t.common.join("result-notes.md")).unwrap();
    // Changes to a tracked file.
    fs::write(t.common.join("value.txt"), "edited").unwrap();
    stops("is not rebased: it has uncommitted or untracked files:  M value.txt");
    t.f.git(&t.common, &["checkout", "-q", "value.txt"]);
    // On another branch.
    t.f.git(&t.common, &["switch", "-q", "--detach"]);
    stops("is not rebased: it is on a detached HEAD, not sl-0020-land; switch to sl-0020-land");
    t.f.git(&t.common, &["switch", "-q", "sl-0020-land"]);
    // An unpushed commit.
    t.commit(&t.common, "c3");
    stops(
        "is not rebased: sl-0020-land has commits that origin/sl-0020-land lacks; push them \
         first (swl publish, or swl land for a landing commit)",
    );
    t.f.git(&t.common, &["reset", "-q", "--hard", &c2]);
    // A commit pushed elsewhere: the forge's MR follows it.
    t.f.commit_file_on_forge("swan-lake-common", "sl-0020-land", "theirs.txt", "t");
    let refs = t.forge_refs();
    let out = t.refresh(&[]);
    failed(
        &out,
        4,
        "is not rebased: origin/sl-0020-land has commits that sl-0020-land lacks; git pull \
         --ff-only first",
    );
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.common_head(), c2);
}

#[test]
fn refresh_aborts_a_conflicting_rebase_and_leaves_everything_as_it_was() {
    let t = Change::new("refresh-conflict");
    let c2 = t.common_head();
    // Master changes the file that the MR changes.
    t.f.commit_on_forge("swan-lake-common", "master", "c-other");
    let refs = t.forge_refs();
    let worktrees = t.worktrees("swan-lake-common");
    let out = t.refresh(&[]);
    failed(
        &out,
        4,
        &format!(
            "swan-lake-common#1: sl-0020-land does not contain origin/master at {}, and rebasing \
             it conflicts in {} c2: value.txt; nothing was changed: rebase it by hand in {}, \
             push it, then rerun swl refresh",
            &t.forge_head("swan-lake-common", "master")[..12],
            &c2[..7],
            t.common.display()
        ),
    );
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.common_head(), c2);
    assert_eq!(t.f.git(&t.common, &["status", "--porcelain"]), "");
    assert_eq!(t.worktrees("swan-lake-common"), worktrees);
}

#[test]
fn refresh_rebases_a_bump_of_swls_version_over_one_on_its_base_into_one_past_both() {
    let t = Change::new("refresh-version");
    let common = "swan-lake-common";
    // Master has swl's version at 17; the MR, rebased onto it by hand,
    // bumps it to 18.
    t.f.commit_file_on_forge(
        common,
        "master",
        VERSION_FILE,
        &version_nix(17, "2026-12-14T18:46:32Z"),
    );
    t.f.git(&t.common, &["fetch", "-q", "origin"]);
    t.f.git(&t.common, &["rebase", "-q", "origin/master"]);
    let later = "2026-12-15T10:30:00Z";
    fs::create_dir_all(t.common.join("tools/swl")).unwrap();
    fs::write(t.common.join(VERSION_FILE), version_nix(18, later)).unwrap();
    t.f.git(&t.common, &["add", VERSION_FILE]);
    t.f.git(&t.common, &["commit", "-qm", "bump swl"]);
    t.f.git(
        &t.common,
        &["push", "-q", "--force", "origin", "sl-0020-land"],
    );
    let bumped = t.common_head();
    // Then master gets the attribute, which the MR lacks, and a bump to 18
    // of its own, earlier. The source's config has no driver: refresh
    // passes it.
    t.f.commit_file_on_forge(common, "master", ".gitattributes", VERSION_ATTRIBUTES);
    let master = t.f.commit_file_on_forge(
        common,
        "master",
        VERSION_FILE,
        &version_nix(18, "2026-12-15T09:00:00Z"),
    );
    assert_eq!(
        support::git_in(
            &t.f.source(common),
            &["config", "--get", "merge.swl-version.driver"]
        ),
        None
    );

    let log = stdout(&t.refresh(&[]));
    let rebased = t.forge_head(common, "sl-0020-land");
    assert_ne!(rebased, bumped, "{log}");
    // The MR's two commits, on the new master.
    assert_eq!(
        t.f.git(&t.common, &["rev-parse", "HEAD~2"]),
        master,
        "{log}"
    );
    assert_eq!(t.common_head(), rebased);
    assert_eq!(
        fs::read_to_string(t.common.join(VERSION_FILE)).unwrap(),
        version_nix(19, later)
    );
    assert_eq!(t.f.git(&t.common, &["status", "--porcelain"]), "");
}

#[test]
fn refresh_goes_on_when_rerere_resolved_every_conflict_and_stops_at_any_other() {
    let t = Change::new("refresh-rerere");
    let c2 = t.common_head();
    // A second commit of the MR, which conflicts too once c2 is rebased.
    let c3 = t.commit(&t.common, "c3");
    t.f.git(&t.common, &["push", "-q", "origin", "sl-0020-land"]);
    let forge_common = t.f.forge_repo("swan-lake-common");
    t.f.git(&forge_common, &["update-ref", "refs/pull/1/head", &c3]);
    t.f.api
        .set_pr("swan-lake-common", 1, "draft", "sl-0020-land", &c3, None);
    // Master changes the file that the MR changes.
    let master = t.f.commit_on_forge("swan-lake-common", "master", "c-other");
    // The source has rerere on, as the owner's git config has it, and a
    // resolution recorded for c2's conflict, by a rebase in the checkout
    // (aborted: the checkout is as it was).
    let source = t.f.source("swan-lake-common");
    t.f.git(&source, &["config", "rerere.enabled", "true"]);
    t.f.git(&t.common, &["fetch", "-q", "origin"]);
    let rebase_by_hand = |args: &[&str]| {
        let mut c = Command::new("git");
        t.f.env(&mut c, &t.f.base_path);
        let out = c
            .env("GIT_EDITOR", "true")
            .arg("-C")
            .arg(&t.common)
            .arg("rebase")
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success(), "it stops: {}", text(&out));
    };
    let record = |value: &str| {
        fs::write(t.common.join("value.txt"), value).unwrap();
        t.f.git(&t.common, &["rerere"]);
    };
    rebase_by_hand(&["origin/master"]);
    record("c2 on c-other");
    t.f.git(&t.common, &["rebase", "--abort"]);

    // rerere resolves c2's conflict, not c3's: that one stops it as any
    // conflict, naming c3, and nothing is changed.
    let refs = t.forge_refs();
    let worktrees = t.worktrees("swan-lake-common");
    let out = t.refresh(&[]);
    failed(
        &out,
        4,
        &format!(
            "swan-lake-common#1: sl-0020-land does not contain origin/master at {}, and rebasing \
             it conflicts in {} c3: value.txt; nothing was changed: rebase it by hand in {}, \
             push it, then rerun swl refresh",
            &master[..12],
            &c3[..7],
            t.common.display()
        ),
    );
    assert!(!text(&out).contains("rerere resolved"), "{}", text(&out));
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.common_head(), c3);
    assert_eq!(t.f.git(&t.common, &["status", "--porcelain"]), "");
    assert_eq!(t.worktrees("swan-lake-common"), worktrees);

    // A resolution recorded for c3's conflict too (c2's applied by rerere
    // on the way): the rebase goes through both, and refresh pushes it and
    // names what rerere resolved.
    rebase_by_hand(&["origin/master"]);
    t.f.git(&t.common, &["add", "value.txt"]);
    rebase_by_hand(&["--continue"]);
    record("c3 on c-other");
    t.f.git(&t.common, &["rebase", "--abort"]);
    let log = stdout(&t.refresh(&[]));
    let rebased = t.forge_head("swan-lake-common", "sl-0020-land");
    assert!(
        log.contains(&format!(
            "pushed sl-0020-land at {}, rebased onto origin/master",
            &rebased[..12]
        )),
        "{log}"
    );
    for (commit, subject) in [(&c2, "c2"), (&c3, "c3")] {
        assert!(
            log.contains(&format!(
                "rebasing it conflicted in {} {subject}: value.txt, which git rerere resolved \
                 with recorded resolutions; review them",
                &commit[..7]
            )),
            "{log}"
        );
    }
    assert_eq!(t.f.git(&t.common, &["rev-parse", "HEAD~2"]), master);
    assert_eq!(
        t.f.git(&t.common, &["log", "--format=%s", "-2"]),
        "c3\nc2",
        "their messages kept"
    );
    assert_eq!(
        t.f.git(&t.common, &["show", "HEAD~:value.txt"]),
        "c2 on c-other"
    );
    assert_eq!(
        t.f.git(&t.common, &["show", "HEAD:value.txt"]),
        "c3 on c-other"
    );
    assert_eq!(t.common_head(), rebased);
    assert_eq!(t.f.git(&t.common, &["status", "--porcelain"]), "");
    assert_eq!(t.worktrees("swan-lake-common"), worktrees);
}

#[test]
fn refresh_goes_on_after_rerere_with_swls_merge_driver_for_a_later_version_bump() {
    let t = Change::new("refresh-rerere-version");
    let common = "swan-lake-common";
    // Master has swl's version at 17 and the attribute; the MR, rebased
    // onto it by hand, is c2 and then a bump to 18.
    t.f.commit_file_on_forge(
        common,
        "master",
        VERSION_FILE,
        &version_nix(17, "2026-12-14T18:46:32Z"),
    );
    t.f.commit_file_on_forge(common, "master", ".gitattributes", VERSION_ATTRIBUTES);
    t.f.git(&t.common, &["fetch", "-q", "origin"]);
    t.f.git(&t.common, &["rebase", "-q", "origin/master"]);
    let c2 = t.common_head();
    let later = "2026-12-15T10:30:00Z";
    fs::write(t.common.join(VERSION_FILE), version_nix(18, later)).unwrap();
    t.f.git(&t.common, &["commit", "-qam", "bump swl"]);
    t.f.git(
        &t.common,
        &["push", "-q", "--force", "origin", "sl-0020-land"],
    );
    // Then master changes the file that c2 changes, and bumps to 18 of its
    // own, earlier.
    t.f.commit_on_forge(common, "master", "c-other");
    let master = t.f.commit_file_on_forge(
        common,
        "master",
        VERSION_FILE,
        &version_nix(18, "2026-12-15T09:00:00Z"),
    );
    // rerere on in the source, with a resolution recorded for c2's
    // conflict; no driver in its config: refresh passes it, to the
    // `--continue` after rerere's resolution too.
    let source = t.f.source(common);
    t.f.git(&source, &["config", "rerere.enabled", "true"]);
    assert_eq!(
        support::git_in(&source, &["config", "--get", "merge.swl-version.driver"]),
        None
    );
    t.f.git(&t.common, &["fetch", "-q", "origin"]);
    let mut c = Command::new("git");
    t.f.env(&mut c, &t.f.base_path);
    let out = c
        .arg("-C")
        .arg(&t.common)
        .args(["rebase", "origin/master"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "it stops at c2: {}", text(&out));
    fs::write(t.common.join("value.txt"), "c2 on c-other").unwrap();
    t.f.git(&t.common, &["rerere"]);
    t.f.git(&t.common, &["rebase", "--abort"]);

    let log = stdout(&t.refresh(&[]));
    assert!(
        log.contains(&format!(
            "rebasing it conflicted in {} c2: value.txt, which git rerere resolved with \
             recorded resolutions; review them",
            &c2[..7]
        )),
        "{log}"
    );
    assert_eq!(
        t.f.git(&t.common, &["rev-parse", "HEAD~2"]),
        master,
        "{log}"
    );
    assert_eq!(t.common_head(), t.forge_head(common, "sl-0020-land"));
    assert_eq!(
        t.f.git(&t.common, &["show", "HEAD~:value.txt"]),
        "c2 on c-other"
    );
    assert_eq!(
        fs::read_to_string(t.common.join(VERSION_FILE)).unwrap(),
        version_nix(19, later)
    );
    assert_eq!(t.f.git(&t.common, &["status", "--porcelain"]), "");
}

#[test]
fn refresh_loses_a_race_for_the_branch_to_its_lease() {
    let t = Change::new("refresh-lease");
    let c2 = t.common_head();
    t.f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "o");
    // Someone pushes to the branch after swl read it: here as swl's push
    // reaches the forge, before the forge advertises its refs.
    let forge = t.f.forge_repo("swan-lake-common").display().to_string();
    let ran = t.before_receive(
        "swan-lake-common",
        &format!(
            "c=$(git --git-dir={forge} commit-tree {c2}^{{tree}} -p {c2} -m race)\n\
             git --git-dir={forge} update-ref refs/heads/sl-0020-land \"$c\"\n"
        ),
    );
    let out = t.refresh(&[]);
    failed(
        &out,
        5,
        &format!(
            "waits for nobody: swan-lake-common#1: origin/sl-0020-land moved since it was read at \
             {}, so the lease refused the push; nothing was changed: rerun swl refresh",
            &c2[..12]
        ),
    );
    assert!(ran.exists(), "the race ran");
    let race = t.forge_head("swan-lake-common", "sl-0020-land");
    assert_eq!(
        t.f.git(
            &t.f.forge_repo("swan-lake-common"),
            &["log", "-1", "--format=%s", &race]
        ),
        "race"
    );
    assert_eq!(t.common_head(), c2);
}

#[test]
fn land_rebases_a_shared_mr_without_a_checkout_in_a_scratch_worktree() {
    let t = Change::new("land-scratch");
    let c2 = t.common_head();
    let source = t.f.source("swan-lake-common");
    t.f.git(
        &source,
        &["worktree", "remove", &t.common.display().to_string()],
    );
    let moved =
        t.f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "o");
    let worktrees = t.worktrees("swan-lake-common");

    // From the published MR, without a workspace: the plan.
    let log = stdout(&t.land_from(&["--dry-run"]));
    assert!(
        log.contains(&format!(
            "would rebase sl-0020-land of swan-lake-common#1 (1 commit) onto origin/master at {}",
            &moved[..12]
        )),
        "{log}"
    );
    assert_eq!(t.forge_head("swan-lake-common", "sl-0020-land"), c2);

    failed(
        &t.land(&[]),
        5,
        "swan-lake-common#1 waits for CI, then it merges",
    );
    let rebased = t.forge_head("swan-lake-common", "sl-0020-land");
    assert_eq!(
        t.f.git(&source, &["rev-parse", &format!("{rebased}^")]),
        moved
    );
    assert_eq!(
        t.f.git(&source, &["log", "-1", "--format=%s", &rebased]),
        "c2"
    );
    assert_eq!(t.worktrees("swan-lake-common"), worktrees);
    assert!(
        t.f.git(&source, &["branch", "--list", "swl-refresh-*"])
            .is_empty()
    );
    // The source's own branch, at the old head and checked out nowhere,
    // follows.
    assert_eq!(
        t.f.git(&source, &["rev-parse", "refs/heads/sl-0020-land"]),
        rebased
    );
}

/// The subjects of `branch`'s commits that `master` lacks, newest first.
fn subjects(t: &Change, repo: &str, branch: &str) -> Vec<String> {
    t.f.git(
        &t.f.forge_repo(repo),
        &["log", "--format=%s", &format!("master..{branch}")],
    )
    .lines()
    .map(str::to_string)
    .collect()
}

#[test]
fn land_makes_the_consumer_landing_anew_on_a_master_whose_lock_moved() {
    let t = Change::new("land-relanding");
    t.mirror_at_once();
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::MergeNow]);
    failed(&t.land(&[]), 5, "swan-lake#2 waits for CI, then it merges");
    assert!(t.f.api.is_scheduled("swan-lake", 2));
    let landed = [
        "swl: land swan-lake-common#1 (lib)",
        "swl: manifest",
        "consumer-2",
    ];
    assert_eq!(subjects(&t, "swan-lake", "sl-0020-land"), landed);

    // Master moves without its lock: rebased with the landing as it is.
    let m1 =
        t.f.commit_file_on_forge("swan-lake", "master", "other.txt", "o");
    let out = t.land(&[]);
    failed(&out, 5, "swan-lake#2 waits for CI, then it merges");
    let log = out_text(&out);
    assert!(
        log.contains(&format!(
            "rebase sl-0020-land of swan-lake#2 (3 commits) onto origin/master at {}, and push",
            &m1[..12]
        )),
        "{log}"
    );
    assert!(!log.contains("finalized anew"), "{log}");
    // It says why the push reruns CI.
    assert!(
        log.contains(
            "├─ sl-0020-land is behind origin/master by 1: rebasing it (CI reruns once pushed)\n"
        ),
        "{log}"
    );
    let head = t.forge_head("swan-lake", "sl-0020-land");
    assert_eq!(subjects(&t, "swan-lake", "sl-0020-land"), landed);
    assert_eq!(t.f.git(&t.consumer, &["rev-parse", "HEAD~3"]), m1);
    assert_eq!(t.f.git(&t.consumer, &["rev-parse", "HEAD"]), head);

    // A bump on master moves the lock: the landing is dropped, the rest
    // rebased and finalized anew on the new lock, and pushed once.
    let c3 = t.f.commit_on_forge("swan-lake-common", "master", "c3");
    let forge_common = t.f.forge_repo("swan-lake-common");
    t.f.git(&forge_common, &["update-ref", "refs/heads/current", &c3]);
    t.sync_mirror();
    let bumper = t.f.clone_elsewhere("swan-lake", "bumper");
    stdout(&t.f.nix(&bumper, &["flake", "update", "lib"]));
    t.f.git(&bumper, &["commit", "-qam", "swl: bump common to c3"]);
    t.f.git(&bumper, &["push", "-q", "origin", "HEAD:master"]);
    let m2 = t.forge_head("swan-lake", "master");

    // While the landing cannot be made anew (the mirror lost the merge
    // commit), nothing is pushed.
    let c1 = t.f.git(&forge_common, &["rev-parse", &format!("{c3}~2")]);
    t.f.git(&t.mirror, &["update-ref", "refs/heads/current", &c1]);
    let out = t.refresh(&[]);
    failed(
        &out,
        4,
        "swan-lake#2: sl-0020-land does not contain origin/master at",
    );
    failed(
        &out,
        4,
        "and its landing commit, dropped to rebase it, cannot be made anew: it landed lib, but \
         what lands now is none:\n   lib (swan-lake-common#1): stays: merged as",
    );
    assert!(out_text(&out).contains("nothing was pushed"));
    assert_eq!(t.forge_head("swan-lake", "sl-0020-land"), head);
    assert_eq!(t.f.git(&t.consumer, &["rev-parse", "HEAD"]), head);
    assert!(
        t.f.git(
            &t.f.source("swan-lake"),
            &["branch", "--list", "swl-refresh-*"]
        )
        .is_empty()
    );
    t.sync_mirror();

    let out = t.land_env(&[], &[("SWL_LOG", "swl::cmd=debug")]);
    failed(&out, 5, "swan-lake#2 waits for CI, then it merges");
    let log = out_text(&out);
    assert!(
        log.contains(&format!(
            "rebase sl-0020-land of swan-lake#2 (2 commits, without swl's landing commit {}, as \
             origin/master moved flake.lock) onto origin/master at {} and finalize it anew, and \
             push it with --force-with-lease=refs/heads/sl-0020-land:{}",
            &head[..12],
            &m2[..12],
            &head[..12]
        )),
        "{log}"
    );
    assert!(
        log.contains("├─ finalized anew: swl: land swan-lake-common#1 (lib)"),
        "{log}"
    );
    assert!(
        log.contains(
            "├─ origin/master moved flake.lock since the merge base (a bump or a landing): \
             rebasing it (CI reruns once pushed)\n├─ rebase sl-0020-land of swan-lake#2 (2 commits, without swl's landing commit"
        ),
        "{log}"
    );
    // swl env ran again for the moved lock.
    assert!(log.contains("swan-lake: lib←swan-lake-common@lib"), "{log}");
    let err = String::from_utf8_lossy(&out.stderr);
    let pushes = err
        .lines()
        .filter(|l| l.contains(" push --quiet ") && l.contains(":refs/heads/sl-0020-land"))
        .count();
    assert_eq!(pushes, 1, "{err}");
    let relanded = t.forge_head("swan-lake", "sl-0020-land");
    assert_eq!(subjects(&t, "swan-lake", "sl-0020-land"), landed);
    assert_eq!(t.f.git(&t.consumer, &["rev-parse", "HEAD"]), relanded);
    assert_eq!(t.f.git(&t.consumer, &["rev-parse", "HEAD~3"]), m2);
    assert_eq!(
        t.f.git(
            &t.consumer,
            &["status", "--porcelain", "--untracked-files=no"]
        ),
        ""
    );
    assert!(!t.consumer.join("swl.toml").exists());
    let lock = |rev: &str| {
        t.f.git(
            &t.f.forge_repo("swan-lake"),
            &["show", &format!("{rev}:flake.lock")],
        )
    };
    assert_eq!(lock(&relanded), lock(&m2), "the bumped lock has c3 already");
    assert!(lock(&m2).contains(&c3));
    assert!(t.f.api.is_scheduled("swan-lake", 2));
    let last = t.f.api.writes().last().unwrap().clone();
    assert!(
        last.starts_with("POST /api/v1/repos/binarin/swan-lake/pulls/2/merge ")
            && last.contains(&relanded),
        "{last}"
    );
}

#[test]
fn refresh_moves_no_checkout_that_changed_during_the_run() {
    for (name, change, want) in [
        (
            "commit",
            "git -C @ commit -q --allow-empty -m mine",
            "sl-0020-land is at",
        ),
        (
            "edit",
            "echo edited > @/value.txt",
            "it has uncommitted or untracked files now:  M value.txt",
        ),
        (
            "switch",
            "git -C @ switch -q --detach",
            "sl-0020-land was moved to it, but the checkout is on a detached HEAD now",
        ),
    ] {
        let t = Change::new(&format!("refresh-moved-{name}"));
        let c2 = t.common_head();
        t.f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "o");
        // The checkout changes as swl pushes.
        let change = change.replace("@", &t.common.display().to_string());
        t.before_receive(
            "swan-lake-common",
            &format!("env -u GIT_DIR -u GIT_INDEX_FILE -u GIT_WORK_TREE sh -c '{change}'"),
        );
        let out = t.refresh(&[]);
        let pushed = t.forge_head("swan-lake-common", "sl-0020-land");
        assert_ne!(pushed, c2, "{name}: {}", text(&out));
        failed(
            &out,
            4,
            &format!(
                "swan-lake-common#1: pushed, but its checkout {} was not moved: {want}",
                t.common.display()
            ),
        );
        let branch =
            t.f.git(&t.common, &["rev-parse", "refs/heads/sl-0020-land"]);
        match name {
            "commit" => {
                assert_eq!(t.f.git(&t.common, &["rev-parse", "HEAD^"]), c2);
                assert_eq!(branch, t.common_head());
            }
            "edit" => {
                assert_eq!(branch, c2);
                assert_eq!(t.common_head(), c2);
                assert_eq!(
                    fs::read_to_string(t.common.join("value.txt")).unwrap(),
                    "edited\n"
                );
            }
            _ => {
                assert_eq!(branch, pushed);
                assert_eq!(t.common_head(), c2);
            }
        }
    }
}

impl Change {
    /// Changes the forge's JSON of `repo#n`.
    fn patch_pr(&self, repo: &str, n: u64, f: impl FnOnce(&mut serde_json::Value)) {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let mut responses = self.f.api.responses.lock().unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&responses[&path]).unwrap();
        f(&mut v);
        responses.insert(path, v.to_string());
    }
}

#[test]
fn refresh_rebases_only_the_changes_own_mr_branches_into_the_base() {
    let t = Change::new("refresh-foreign");
    let c2 = t.common_head();
    let mut v = serde_json::Value::Null;
    t.patch_pr("swan-lake-common", 1, |pr| v = pr.clone());
    let restore = |t: &Change| t.patch_pr("swan-lake-common", 1, |pr| *pr = v.clone());

    // An MR from a fork that contains its base needs nothing.
    t.patch_pr("swan-lake-common", 1, |pr| {
        pr["head"]["repo"]["full_name"] = "someone/swan-lake-common".into()
    });
    let log = stdout(&t.refresh(&[]));
    assert!(
        log.contains(&format!(
            "swl refresh: {}\n└─ sl-0020-land contains origin/master already",
            mention("swan-lake-common", 1)
        )),
        "{log}"
    );

    // Behind its base, it is not rebased: nor is an MR into another branch,
    // one whose head branch is a promotion branch, or one whose branch is
    // not at the forge's head.
    t.f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "o");
    let refs = t.forge_refs();
    let stops = |code: i32, needle: &str| {
        failed(&t.refresh(&[]), code, needle);
        assert_eq!(t.forge_refs(), refs);
        assert_eq!(t.common_head(), c2);
    };
    stops(
        4,
        "swan-lake-common#1's head branch is in someone/swan-lake-common, not \
         binarin/swan-lake-common: swl does not rebase an MR from another repo",
    );
    restore(&t);
    t.patch_pr("swan-lake-common", 1, |pr| {
        pr["base"]["ref"] = "current".into()
    });
    stops(
        4,
        "swan-lake-common#1 merges into current, not master: swl rebases only MRs into the \
         repo's base",
    );
    restore(&t);
    t.patch_pr("swan-lake-common", 1, |pr| {
        pr["head"]["ref"] = "swan-lake-current".into()
    });
    stops(
        4,
        "swan-lake-common#1: its head branch swan-lake-current is a promotion branch; swl \
         rewrites only the change's own MR branches",
    );
    restore(&t);
    // The forge's pull ref lags (or leads) the branch.
    let c1 = t.f.git(&t.common, &["rev-parse", "HEAD^"]);
    let forge_common = t.f.forge_repo("swan-lake-common");
    t.f.git(&forge_common, &["update-ref", "refs/pull/1/head", &c1]);
    let refs = t.forge_refs();
    failed(
        &t.refresh(&[]),
        5,
        &format!(
            "swan-lake-common#1: the forge has its head at {}, origin/sl-0020-land is at {}",
            &c1[..12],
            &c2[..12]
        ),
    );
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.common_head(), c2);
}

#[test]
fn refresh_refuses_a_branch_with_merge_commits() {
    let t = Change::new("refresh-merges");
    let c2 = t.common_head();
    // A merge on the branch, as the forge's "update branch" makes one.
    t.f.git(&t.common, &["switch", "-qc", "side", "HEAD^"]);
    fs::write(t.common.join("side.txt"), "s").unwrap();
    t.f.git(&t.common, &["add", "side.txt"]);
    t.f.git(&t.common, &["commit", "-qm", "side"]);
    t.f.git(&t.common, &["switch", "-q", "sl-0020-land"]);
    t.f.git(
        &t.common,
        &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
    );
    t.f.git(&t.common, &["push", "-q", "origin", "sl-0020-land"]);
    let merge = t.common_head();
    t.f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "o");
    let refs = t.forge_refs();
    failed(
        &t.refresh(&["--dry-run"]),
        0,
        &format!(
            "and it has merge commits, which a rebase would not keep (nor what they resolve): {} \
             merge side; rebase it by hand",
            &merge[..7]
        ),
    );
    failed(
        &t.refresh(&[]),
        4,
        "merge side; rebase it by hand, push it, then rerun swl refresh",
    );
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.common_head(), merge);
    assert_ne!(merge, c2);
}

impl Change {
    /// Common#1 merged by hand at its head, promoted and mirrored; the
    /// merge commit.
    fn merge_common_by_hand(&self) -> String {
        let c2 = self.common_head();
        let forge_common = self.f.forge_repo("swan-lake-common");
        for branch in ["master", "current"] {
            self.f.git(
                &forge_common,
                &["update-ref", &format!("refs/heads/{branch}"), &c2],
            );
        }
        self.f.api.set_pr(
            "swan-lake-common",
            1,
            "merged",
            "refs/pull/1/head",
            &c2,
            Some(&c2),
        );
        self.sync_mirror();
        c2
    }

    /// A bump of the consumer's master to a new commit of common's master
    /// and `current`, as `swl bump` makes one; the new master.
    fn bump_consumer_master(&self, value: &str) -> String {
        let c = self.f.commit_on_forge("swan-lake-common", "master", value);
        let forge_common = self.f.forge_repo("swan-lake-common");
        self.f
            .git(&forge_common, &["update-ref", "refs/heads/current", &c]);
        self.sync_mirror();
        let bumper = self
            .f
            .clone_elsewhere("swan-lake", &format!("bumper-{value}"));
        stdout(&self.f.nix(&bumper, &["flake", "update", "lib"]));
        self.f.git(
            &bumper,
            &["commit", "-qam", &format!("swl: bump common to {value}")],
        );
        self.f
            .git(&bumper, &["push", "-q", "origin", "HEAD:master"]);
        self.forge_head("swan-lake", "master")
    }
}

#[test]
fn refresh_makes_a_partial_landing_anew_with_the_same_entries() {
    let t = Change::new("refresh-partial");
    // A second entry, whose MR stays open: the landing is partial.
    let zw = t.forge_head("zwanenzang", "master");
    t.f.api.set_pr("zwanenzang", 5, "open", "zw-5", &zw, None);
    let manifest = "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n\n\
                    [inputs.\"lib/zwanenzang\"]\nrepo = \"zwanenzang\"\nmr = 5\n";
    fs::write(t.consumer.join("swl.toml"), manifest).unwrap();
    t.f.git(
        &t.consumer,
        &["commit", "-qam", "swl: manifest for zwanenzang#5"],
    );
    t.merge_common_by_hand();
    let consumer = t.consumer.display().to_string();
    stdout(&t.f.swl(&t.f.root, &["finalize", &consumer]));
    t.f.git(&t.consumer, &["push", "-q", "origin", "sl-0020-land"]);
    let landing = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    let partial = t.f.git(&t.consumer, &["show", "HEAD:swl.toml"]);
    assert!(partial.contains("zwanenzang"), "{partial}");

    let m2 = t.bump_consumer_master("c3");
    let out = t.refresh(&[]);
    let log = stdout(&out);
    assert!(
        log.contains(&format!(
            "(3 commits, without swl's landing commit {}, as origin/master moved flake.lock)",
            &landing[..12]
        )),
        "{log}"
    );
    assert!(
        log.contains("├─ finalized anew: swl: land swan-lake-common#1 (lib)"),
        "{log}"
    );
    let head = t.forge_head("swan-lake", "sl-0020-land");
    assert_eq!(t.f.git(&t.consumer, &["rev-parse", "HEAD"]), head);
    assert_eq!(t.f.git(&t.consumer, &["rev-parse", "HEAD~4"]), m2);
    assert_eq!(t.f.git(&t.consumer, &["show", "HEAD:swl.toml"]), partial);
    let source = t.f.source("swan-lake");
    assert!(
        t.f.git(&source, &["branch", "--list", "swl-refresh-*"])
            .is_empty()
    );
    assert_eq!(
        t.worktrees("swan-lake").len(),
        2,
        "the scratch worktree is gone"
    );
}

#[test]
fn refresh_keeps_a_commit_that_only_looks_like_a_landing() {
    let t = Change::new("refresh-lookalike");
    t.merge_common_by_hand();
    // swl's subject and files, but its lock gains an input besides lib.
    let lock_path = t.consumer.join("flake.lock");
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&lock_path).unwrap()).unwrap();
    let path = serde_json::json!({"type": "path", "path": "/x"});
    lock["nodes"]["x"] = serde_json::json!({"flake": false, "locked": path, "original": path});
    lock["nodes"]["root"]["inputs"]["x"] = "x".into();
    fs::write(
        &lock_path,
        serde_json::to_string_pretty(&lock).unwrap() + "\n",
    )
    .unwrap();
    t.f.git(&t.consumer, &["rm", "-q", "swl.toml"]);
    t.f.git(
        &t.consumer,
        &["commit", "-qam", "swl: land swan-lake-common#1 (lib)"],
    );
    t.f.git(&t.consumer, &["push", "-q", "origin", "sl-0020-land"]);
    let lookalike = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    let m2 = t.bump_consumer_master("c3");
    // Not dropped: rebased as any commit (here without a conflict), its
    // lock change kept.
    let log = stdout(&t.refresh(&[]));
    assert!(
        log.contains(&format!(
            "rebase sl-0020-land of swan-lake#2 (3 commits) onto origin/master at {}, and push it \
             with --force-with-lease=refs/heads/sl-0020-land:{}",
            &m2[..12],
            &lookalike[..12]
        )),
        "{log}"
    );
    assert!(!log.contains("finalized anew"), "{log}");
    let head = t.forge_head("swan-lake", "sl-0020-land");
    assert_eq!(
        subjects(&t, "swan-lake", "sl-0020-land")[0],
        "swl: land swan-lake-common#1 (lib)"
    );
    let rebased_lock =
        t.f.git(&t.consumer, &["show", &format!("{head}:flake.lock")]);
    assert!(rebased_lock.contains("\"/x\""), "{rebased_lock}");
}

#[test]
fn refresh_stops_for_a_refused_push_and_a_branch_all_in_its_base() {
    let t = Change::new("refresh-refused");
    let c2 = t.common_head();
    t.f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "o");
    // A protected MR branch: the forge refuses the push, for the owner.
    t.f.hook(
        "swan-lake-common",
        "pre-receive",
        "#!/bin/sh\necho \"sl-0020-land is protected\" >&2\nexit 1\n",
    );
    let refs = t.forge_refs();
    failed(
        &t.refresh(&[]),
        3,
        "waits for the owner: swan-lake-common#1: the push of the rebased sl-0020-land was \
         refused: remote: sl-0020-land is protected",
    );
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.common_head(), c2);
    t.f.hook_opt("swan-lake-common", "pre-receive", None);

    // Master has the MR's change already: nothing is left to push.
    t.f.commit_on_forge("swan-lake-common", "master", "c2");
    let refs = t.forge_refs();
    failed(
        &t.refresh(&[]),
        4,
        "swan-lake-common#1: everything on sl-0020-land is in origin/master already; nothing was \
         pushed: close swan-lake-common#1",
    );
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.common_head(), c2);
}

#[test]
fn refresh_warns_when_swl_env_fails_after_a_rebase_moved_a_lock() {
    let t = Change::new("refresh-env");
    // Master changes common's lock (here only its formatting), and the
    // consumer's .envrc.local is not swl's.
    let lock = fs::read_to_string(t.common.join("flake.lock")).unwrap();
    t.f.commit_file_on_forge(
        "swan-lake-common",
        "master",
        "flake.lock",
        &format!("{lock}\n"),
    );
    fs::write(t.consumer.join(".envrc.local"), "# mine\n").unwrap();
    let out = t.refresh(&[]);
    let log = stdout(&out);
    assert!(
        log.contains(&format!(
            "swl refresh: {}\n├─ origin/master moved flake.lock since the merge base (a bump or \
             a landing): rebasing it (CI reruns once pushed)\n├─ rebase sl-0020-land of \
             swan-lake-common#1",
            mention("swan-lake-common", 1)
        )) && log.contains("├─ pushed sl-0020-land at"),
        "{log}"
    );
    assert!(
        log.contains("swl env failed after the rebase:")
            && log.contains("was not written by swl env"),
        "{log}"
    );
    assert_eq!(
        t.common_head(),
        t.forge_head("swan-lake-common", "sl-0020-land")
    );
    assert_eq!(
        fs::read_to_string(t.consumer.join(".envrc.local")).unwrap(),
        "# mine\n"
    );
}

impl Change {
    /// Sets the base branch of the fake forge's MR `repo#n`.
    fn set_base(&self, repo: &str, n: u64, base: &str) {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let mut responses = self.f.api.responses.lock().unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&responses[&path]).unwrap();
        v["base"]["ref"] = base.into();
        responses.insert(path, v.to_string());
    }

    /// The MR `repo#n` as the fake forge has it.
    fn pr(&self, repo: &str, n: u64) -> serde_json::Value {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        serde_json::from_str(&self.f.api.responses.lock().unwrap()[&path]).unwrap()
    }

    /// The forge writes since `from` to the merge endpoints of `repo#n`:
    /// `DELETE` (a cancel), `POST <Do>` (a merge request, or a marking).
    fn merge_writes(&self, from: usize, repo: &str, n: u64) -> Vec<String> {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}/merge");
        self.f.api.requests.lock().unwrap()[..]
            .iter()
            .filter(|r| r.method != "GET")
            .skip(from)
            .filter(|r| r.path == path)
            .map(|r| match r.method.as_str() {
                "POST" => {
                    let body: serde_json::Value = serde_json::from_str(&r.body).unwrap();
                    format!("POST {}", body["Do"].as_str().unwrap())
                }
                m => m.to_string(),
            })
            .collect()
    }
}

#[test]
fn land_direct_pushes_each_mr_to_its_base_and_marks_it_merged() {
    let t = Change::new("land-direct");
    t.mirror_at_once();
    let forge_common = t.f.forge_repo("swan-lake-common");
    let forge_consumer = t.f.forge_repo("swan-lake");
    let c2 = t.common_head();

    // A dry run says what it would cancel, push, mark and delete, and
    // writes nothing.
    let refs = t.forge_refs();
    let log = stdout(&t.land(&["--direct", "--dry-run"]));
    for want in [
        &format!(
            "swl land: {}\n├─ not waiting for CI (no CI status yet): --direct merges it now\n",
            mention("swan-lake-common", 1)
        ),
        "would mark swan-lake-common#1 ready: \"t\"",
        "would cancel the scheduled merge of swan-lake-common#1, if any",
        &format!(
            "would merge swan-lake-common#1 directly: push its head {} to origin/master \
             (fast-forward; the approvals and checks that the forge's merge asks for do not \
             apply to the push)",
            &c2[..12]
        ),
        &format!(
            "git -C {} push origin {c2}:refs/heads/master",
            t.f.source("swan-lake-common").display()
        ),
        &format!(
            "would mark swan-lake-common#1 merged at {} (merged by hand: origin/master has it)",
            &c2[..12]
        ),
        "would delete swan-lake-common#1's branch sl-0020-land on origin",
        "then: swan-lake-common#1 is merged",
    ] {
        assert!(log.contains(want), "{want:?} in\n{log}");
    }
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    assert_eq!(t.forge_refs(), refs);

    // `land` scheduled common#1's merge, CI not having run.
    failed(
        &t.land(&[]),
        5,
        "swan-lake-common#1 waits for CI, then it merges",
    );
    assert!(t.f.api.is_scheduled("swan-lake-common", 1));
    let from = t.f.api.writes().len();

    // From the published MR, in its workspace: to the end in one run.
    let out = t.land_from(&["--direct"]);
    let log = stdout(&out);
    let (common_log, consumer_log) = log
        .split_once(&format!("swl land: {}\n", mention("swan-lake", 2)))
        .unwrap();
    assert!(
        common_log.contains("│  its scheduled merge is cancelled\n"),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "swan-lake-common#1 is merged (master has its head {})",
            &c2[..12]
        )),
        "{log}"
    );
    assert!(
        consumer_log.contains("├─ not waiting for CI (no CI status yet): --direct merges it now"),
        "{log}"
    );
    assert!(
        consumer_log.contains("│  no merge was scheduled\n"),
        "{log}"
    );
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert!(!t.ws.exists(), "{log}");
    assert!(!t.f.api.is_scheduled("swan-lake-common", 1));
    assert_eq!(
        t.merge_writes(from, "swan-lake-common", 1),
        ["DELETE", "POST manually-merged"]
    );
    assert_eq!(
        t.merge_writes(from, "swan-lake", 2),
        ["DELETE", "POST manually-merged"]
    );

    // Common: on master, marked merged there, its branch gone, promoted.
    assert_eq!(t.f.git(&forge_common, &["rev-parse", "master"]), c2);
    assert_eq!(t.f.git(&forge_common, &["rev-parse", "current"]), c2);
    let common_pr = t.pr("swan-lake-common", 1);
    assert_eq!(common_pr["merged"], true);
    assert_eq!(common_pr["merge_commit_sha"], c2.as_str());
    let marking = t.f.api.requests.lock().unwrap()[..]
        .iter()
        .find(|r| r.path == COMMON_MERGE && r.body.contains("manually-merged"))
        .map(|r| serde_json::from_str::<serde_json::Value>(&r.body).unwrap())
        .unwrap();
    assert_eq!(
        marking,
        serde_json::json!({"Do": "manually-merged", "MergeCommitID": c2})
    );
    // The consumer: its landing on master, marked merged at it.
    let landing = t.f.git(&forge_consumer, &["rev-parse", "master"]);
    assert_eq!(
        t.f.git(&forge_consumer, &["log", "-1", "--format=%s", "master"]),
        "swl: land swan-lake-common#1 (lib)"
    );
    let consumer_pr = t.pr("swan-lake", 2);
    assert_eq!(consumer_pr["merged"], true);
    assert_eq!(consumer_pr["merge_commit_sha"], landing.as_str());
    for repo in [&forge_common, &forge_consumer] {
        assert!(
            t.f.git(repo, &["branch", "--list", "sl-0020-land"])
                .is_empty(),
            "{log}"
        );
    }
    // The forge's pull refs stay.
    assert_eq!(
        t.f.git(&forge_common, &["rev-parse", "refs/pull/1/head"]),
        c2
    );
}

#[test]
fn land_direct_pushes_the_landing_of_an_agit_consumer_mr_to_its_pull_ref() {
    let t = Change::new("land-direct-agit");
    t.mirror_at_once();
    let forge_consumer = t.f.forge_repo("swan-lake");
    // Make the consumer MR an AGit one: no branch on the forge, only its
    // pull ref.
    t.f.git(
        &forge_consumer,
        &["update-ref", "-d", "refs/heads/sl-0020-land"],
    );
    t.f.git(
        &t.consumer,
        &["update-ref", "-d", "refs/remotes/origin/sl-0020-land"],
    );
    let mut mr = t.pr("swan-lake", 2);
    mr["flow"] = 1.into();
    mr["head"]["ref"] = "refs/pull/2/head".into();
    mr["head"]["label"] = "bot/sl-0020-land".into();
    t.f.api.responses.lock().unwrap().insert(
        "/api/v1/repos/binarin/swan-lake/pulls/2".into(),
        mr.to_string(),
    );

    let log = stdout(&t.land(&["--direct"]));
    assert!(log.contains("every MR of the change is merged"), "{log}");
    // The landing went to the MR's pull ref, then to master; no branch.
    let landing = t.f.git(&forge_consumer, &["rev-parse", "master"]);
    assert_eq!(
        t.f.git(&forge_consumer, &["log", "-1", "--format=%s", "master"]),
        "swl: land swan-lake-common#1 (lib)"
    );
    assert_eq!(
        t.f.git(&forge_consumer, &["rev-parse", "refs/pull/2/head"]),
        landing
    );
    assert!(
        t.f.git(&forge_consumer, &["branch", "--list", "sl-0020-land"])
            .is_empty(),
        "{log}"
    );
    let consumer_pr = t.pr("swan-lake", 2);
    assert_eq!(consumer_pr["merged"], true);
    assert_eq!(consumer_pr["merge_commit_sha"], landing.as_str());
}

#[test]
fn land_direct_marks_an_mr_merged_after_its_push_on_a_rerun() {
    let t = Change::new("land-direct-rerun");
    t.mirror_at_once();
    let forge_common = t.f.forge_repo("swan-lake-common");
    let c2 = t.common_head();

    // A run stopped after the push: master has common#1's head, the MR is
    // open. The repo does not allow marking an MR merged by hand: for the
    // owner, nothing else written.
    t.f.git(
        &t.common,
        &["push", "-q", "origin", &format!("{c2}:refs/heads/master")],
    );
    t.f.api.refuse_manual_merge("swan-lake-common", true);
    let out = t.land(&["--direct"]);
    failed(
        &out,
        3,
        "waits for the owner: swan-lake-common#1 is in master, but the forge refused to mark it \
         merged (HTTP 405: manually-merged is not allowed an allowed merge style for this \
         repository): enable \"Allow manual merge\" in the settings of swan-lake-common, then \
         rerun swl land --direct, which marks it",
    );
    assert_eq!(
        t.merge_writes(0, "swan-lake-common", 1),
        ["POST manually-merged"]
    );
    assert_eq!(t.f.api.writes().len(), 1, "{:?}", t.f.api.writes());
    assert_eq!(t.pr("swan-lake-common", 1)["state"], "open");
    assert_eq!(t.forge_head("swan-lake-common", "sl-0020-land"), c2);

    // Allowed in common, not in the consumer: common#1 is marked merged,
    // promoted; the consumer's landing pushed to master, but not marked.
    t.f.api.refuse_manual_merge("swan-lake-common", false);
    t.f.api.refuse_manual_merge("swan-lake", true);
    let from = t.f.api.writes().len();
    let out = t.land(&["--direct"]);
    failed(
        &out,
        3,
        "waits for the owner: swan-lake#2 is in master, but the forge refused to mark it merged",
    );
    assert!(
        out_text(&out).contains("swan-lake-common#1 is merged"),
        "{}",
        text(&out)
    );
    assert_eq!(
        t.merge_writes(from, "swan-lake-common", 1),
        ["POST manually-merged"]
    );
    assert_eq!(t.pr("swan-lake-common", 1)["merged"], true);
    assert!(
        t.f.git(&forge_common, &["branch", "--list", "sl-0020-land"])
            .is_empty()
    );
    assert_eq!(t.f.git(&forge_common, &["rev-parse", "current"]), c2);
    let landing = t.forge_head("swan-lake", "sl-0020-land");
    assert_eq!(t.forge_head("swan-lake", "master"), landing);
    assert_eq!(
        t.merge_writes(from, "swan-lake", 2),
        ["DELETE", "POST manually-merged"]
    );

    // An older closed MR of the same branch, which the forge's lookup by
    // branch finds before #2: the open one is #2 still.
    let old_head = t.f.git(&t.consumer, &["rev-parse", "HEAD~1"]);
    t.f.api
        .set_pr("swan-lake", 5, "closed", "sl-0020-land", &old_head, None);

    // Allowed, but `land` without --direct does not mark it: for the owner,
    // from the workspace and from the MR alike; nothing written.
    t.f.api.refuse_manual_merge("swan-lake", false);
    let from = t.f.api.writes().len();
    let pushed = "waits for the owner: swan-lake#2 is in origin/master, but open (its head was \
                  pushed there without the forge's merge, as swl land --direct does); as the \
                  owner, swl land --direct marks it merged";
    failed(&t.land(&[]), 3, pushed);
    failed(&t.land_from(&[]), 3, pushed);
    assert_eq!(t.f.api.writes().len(), from, "{:?}", t.f.api.writes());
    assert!(t.ws.exists());

    // `land --from --direct`: the rerun marks it merged, without another
    // push, and lands. (Without #5, which status's lookup of the merged MR
    // of the deleted branch would find instead of #2.)
    t.f.api
        .responses
        .lock()
        .unwrap()
        .remove("/api/v1/repos/binarin/swan-lake/pulls/5");
    let log = stdout(&t.land_from(&["--direct"]));
    assert!(log.contains("swan-lake#2 is merged"), "{log}");
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert!(!log.contains("would"), "{log}");
    assert_eq!(
        t.merge_writes(from, "swan-lake", 2),
        ["POST manually-merged"]
    );
    assert_eq!(t.f.api.writes().len(), from + 1);
    assert_eq!(t.pr("swan-lake", 2)["merge_commit_sha"], landing.as_str());
    assert!(!t.ws.exists(), "{log}");
}

#[test]
fn land_direct_stops_for_the_owner_when_the_push_is_refused() {
    let t = Change::new("land-direct-refused");
    let forge_common = t.f.forge_repo("swan-lake-common");
    let master = t.f.git(&forge_common, &["rev-parse", "master"]);
    let c2 = t.common_head();
    failed(
        &t.land(&[]),
        5,
        "swan-lake-common#1 waits for CI, then it merges",
    );
    assert!(t.f.api.is_scheduled("swan-lake-common", 1));

    // Master is protected: for the owner, with the command; the schedule
    // is cancelled, nothing is marked. The mirror lags.
    t.f.hook("swan-lake-common", "pre-receive", PROTECT_MASTER);
    let from = t.f.api.writes().len();
    let out = t.land(&["--direct"]);
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: merge swan-lake-common#1 directly: git -C {} push origin \
             {c2}:refs/heads/master (the push was refused: remote: master is protected",
            t.f.source("swan-lake-common").display()
        ),
    );
    failed(&out, 3, "only the owner may push to master");
    assert_eq!(t.merge_writes(from, "swan-lake-common", 1), ["DELETE"]);
    assert!(!t.f.api.is_scheduled("swan-lake-common", 1));
    assert_eq!(t.f.git(&forge_common, &["rev-parse", "master"]), master);
    assert_eq!(t.pr("swan-lake-common", 1)["state"], "open");
    assert_eq!(t.forge_head("swan-lake-common", "sl-0020-land"), c2);

    // Unprotected: pushed, marked, promoted; the wait for the mirror says
    // to rerun with --direct.
    t.f.hook_opt("swan-lake-common", "pre-receive", None);
    let out = t.land(&["--direct"]);
    failed(&out, 5, "waits for nobody: swan-lake-common#1: waiting for");
    failed(
        &out,
        5,
        &format!(
            "mirror/binarin/swan-lake-common current to have {} (not yet); rerun swl land --direct",
            &c2[..12]
        ),
    );
    assert_eq!(t.pr("swan-lake-common", 1)["merged"], true);
}

#[test]
fn land_direct_keeps_a_branch_that_another_open_mr_uses() {
    let t = Change::new("land-direct-kept-branch");
    t.mirror_at_once();
    let forge_common = t.f.forge_repo("swan-lake-common");
    let c2 = t.common_head();
    // common#3 is stacked on common#1: its base is common#1's branch, which
    // a deleting push would close it with.
    let c3 = t.commit(&t.common, "c3");
    t.f.git(
        &t.common,
        &["push", "-q", "origin", "HEAD:refs/heads/sl-0021-next"],
    );
    t.f.git(&t.common, &["reset", "-q", "--hard", &c2]);
    t.f.api
        .set_pr("swan-lake-common", 3, "open", "sl-0021-next", &c3, None);
    t.set_base("swan-lake-common", 3, "sl-0020-land");

    let log = stdout(&t.land(&["--direct"]));
    assert!(
        log.contains(&format!(
            "swan-lake-common#1 is merged (master has its head {})\n│  its branch sl-0020-land \
             is kept: deleting it would close {}, open with it as head or base\n",
            &c2[..12],
            mention("swan-lake-common", 3)
        )),
        "{log}"
    );
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert_eq!(t.pr("swan-lake-common", 1)["merged"], true);
    assert_eq!(t.forge_head("swan-lake-common", "sl-0020-land"), c2);
    assert_eq!(t.pr("swan-lake-common", 3)["state"], "open");
    // The consumer's branch, which no other MR has, is deleted.
    assert!(
        t.f.git(
            &t.f.forge_repo("swan-lake"),
            &["branch", "--list", "sl-0020-land"]
        )
        .is_empty(),
        "{log}"
    );
    assert_eq!(t.f.git(&forge_common, &["rev-parse", "master"]), c2);
}

#[test]
fn land_direct_refuses_a_failing_check_unless_forced() {
    let t = Change::new("land-direct-failing");
    t.mirror_at_once();
    let forge_common = t.f.forge_repo("swan-lake-common");
    let master = t.f.git(&forge_common, &["rev-parse", "master"]);
    let c2 = t.common_head();
    t.f.api.set_status("swan-lake-common", &c2, "failure");

    // Failing: for anyone; nothing written.
    let out = t.land(&["--direct"]);
    failed(
        &out,
        4,
        "waits for anyone: swan-lake-common#1: CI failing (failure); fix it, then rerun swl land \
         --direct (or add --force to merge it anyway)",
    );
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    assert_eq!(t.f.git(&forge_common, &["rev-parse", "master"]), master);

    // Forced, which implies --direct: merged anyway, and said so.
    let log = stdout(&t.land(&["--force"]));
    assert!(
        log.contains(&format!(
            "swl land: {}\n├─ CI failing (failure); merging it anyway (--force)\n",
            mention("swan-lake-common", 1)
        )),
        "{log}"
    );
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert_eq!(t.f.git(&forge_common, &["rev-parse", "master"]), c2);
    assert_eq!(t.pr("swan-lake-common", 1)["merge_commit_sha"], c2.as_str());
}

const COMMON: &str = "swan-lake-common";

impl Change {
    /// The `POST`s that cancel Actions runs: the runs' ids.
    fn cancelled_runs(&self) -> Vec<String> {
        self.f
            .api
            .run_requests()
            .iter()
            .filter_map(|r| r.strip_prefix("POST "))
            .filter_map(|p| p.rsplit('/').nth(1).map(str::to_string))
            .collect()
    }
}

#[test]
fn land_cancels_the_unfinished_ci_runs_of_the_configured_workflows_of_a_landed_mr() {
    let t = Change::new("land-cancel-ci");
    t.mirror_at_once();
    t.f.set_cancel_after_merge(COMMON, &["fork-pr.yaml"]);
    t.f.set_cancel_after_merge("swan-lake", &["fork-pr.yaml"]);
    let c2 = t.common_head();
    t.f.api.set_status(COMMON, &c2, "success");
    t.f.api
        .add_run(COMMON, mr_run(11, "fork-pr.yaml", "running", 1, &c2));
    t.f.api
        .add_run(COMMON, mr_run(12, "fork-pr.yaml", "waiting", 1, &c2));
    // A finished run, another workflow's, master's own, another MR's and
    // one of an older head: left as they are.
    t.f.api
        .add_run(COMMON, mr_run(13, "fork-pr.yaml", "success", 1, &c2));
    t.f.api
        .add_run(COMMON, mr_run(14, "check.yaml", "running", 1, &c2));
    let mut push = mr_run(15, "fork-pr.yaml", "running", 1, &c2);
    push["event"] = "push".into();
    push["prettyref"] = "master".into();
    t.f.api.add_run(COMMON, push);
    t.f.api
        .add_run(COMMON, mr_run(16, "fork-pr.yaml", "running", 3, &c2));
    let old = t.f.git(&t.common, &["rev-parse", "HEAD^"]);
    t.f.api
        .add_run(COMMON, mr_run(17, "fork-pr.yaml", "blocked", 1, &old));

    // common#1 is merged now, and its runs cancelled; the consumer's merge
    // is scheduled, as without them.
    let out = t.land(&[]);
    failed(&out, 5, "swan-lake#2 waits for CI, then it merges");
    let log = out_text(&out);
    assert!(
        log.contains(
            "├─ swan-lake-common#1 is merged\n├─ cancel CI run 12 (fork-pr.yaml) of \
             swan-lake-common#1\n├─ cancel CI run 11 (fork-pr.yaml) of swan-lake-common#1\n"
        ),
        "{log}"
    );
    assert_eq!(t.cancelled_runs(), ["12", "11"]);
    for (id, status) in [
        (11, "cancelled"),
        (12, "cancelled"),
        (13, "success"),
        (14, "running"),
        (15, "running"),
        (16, "running"),
        (17, "blocked"),
    ] {
        assert_eq!(t.f.api.run_status(COMMON, id), status, "run {id}");
    }

    // The consumer's MR merges on its schedule; `land --from` finds it
    // landed, without a workspace to land in, and cancels its run.
    let landing = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    // Its run was started by a push to its branch, as after a rebase.
    t.f.api.add_run(
        "swan-lake",
        mr_sync_run(21, "fork-pr.yaml", "running", 2, &landing),
    );
    t.f.api.set_status("swan-lake", &landing, "success");
    let log = stdout(&t.land_from(&[]));
    assert!(
        log.contains(&format!(
            "swl land: {0}\n├─ cancel CI run 21 (fork-pr.yaml) of swan-lake#2\n╵\nswl land: {0} \
             has landed: nothing left to do",
            mention("swan-lake", 2)
        )),
        "{log}"
    );
    assert_eq!(t.f.api.run_status("swan-lake", 21), "cancelled");

    // The rerun in the workspace cancels what has started since; common#1
    // has nothing left to cancel.
    t.f.api.add_run(
        "swan-lake",
        mr_run(22, "fork-pr.yaml", "running", 2, &landing),
    );
    let log = stdout(&t.land(&[]));
    assert!(
        log.contains(&format!(
            "swl land: {}\n├─ cancel CI run 22 (fork-pr.yaml) of swan-lake#2\n",
            mention("swan-lake", 2)
        )),
        "{log}"
    );
    assert!(!log.contains("swl land: swan-lake-common#1"), "{log}");
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert_eq!(t.cancelled_runs(), ["12", "11", "21", "22"]);
}

#[test]
fn land_cancels_the_ci_runs_of_an_mr_merged_on_its_schedule_since_and_only_warns_when_refused() {
    let t = Change::new("land-cancel-ci-scheduled");
    t.mirror_at_once();
    t.f.set_cancel_after_merge(COMMON, &["fork-pr.yaml"]);
    let c2 = t.common_head();
    t.f.api.set_status(COMMON, &c2, "pending");
    failed(
        &t.land(&[]),
        5,
        "swan-lake-common#1 waits for CI, then it merges",
    );
    assert!(t.cancelled_runs().is_empty(), "nothing has landed");

    // CI succeeds: the forge merges common#1 on its schedule, its run of
    // fork-pr.yaml still going.
    t.f.api
        .add_run(COMMON, mr_run(31, "fork-pr.yaml", "running", 1, &c2));
    t.f.api.set_status(COMMON, &c2, "success");
    assert_eq!(t.pr(COMMON, 1)["merged"], true);

    // A dry run says it would cancel it, and cancels nothing.
    let writes = t.f.api.writes().len();
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(
        log.contains(&format!(
            "swl land: {}\n├─ would cancel CI run 31 (fork-pr.yaml) of swan-lake-common#1\n",
            mention("swan-lake-common", 1)
        )),
        "{log}"
    );
    assert_eq!(t.f.api.writes().len(), writes, "{:?}", t.f.api.writes());
    assert_eq!(t.f.api.run_status(COMMON, 31), "running");

    // The forge refuses the cancel: a warning, and the run goes on to the
    // consumer as it would without it.
    t.f.api.refuse_cancel(COMMON, true);
    let out = t.land(&[]);
    failed(&out, 5, "swan-lake#2 waits for CI, then it merges");
    let log = out_text(&out);
    assert!(
        log.contains(&format!(
            "swl land: {}\n├─ cancel CI run 31 (fork-pr.yaml) of swan-lake-common#1\n├─ CI run 31 \
             (fork-pr.yaml) is not cancelled: POST \
             repos/binarin/swan-lake-common/actions/runs/31/cancel: HTTP 403: user does not have \
             permission to cancel the run\n",
            mention("swan-lake-common", 1)
        )),
        "{log}"
    );
    assert_eq!(t.f.api.run_status(COMMON, 31), "running");

    // The consumer's MR merges on its schedule, and the forge refuses to
    // cancel its run too: the run that finds it merged still succeeds.
    t.f.set_cancel_after_merge("swan-lake", &["fork-pr.yaml"]);
    t.f.api.refuse_cancel("swan-lake", true);
    let landing = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    t.f.api.add_run(
        "swan-lake",
        mr_run(32, "fork-pr.yaml", "running", 2, &landing),
    );
    t.f.api.set_status("swan-lake", &landing, "success");
    let out = t.land(&[]);
    let log = stdout(&out);
    assert!(
        log.contains(&format!(
            "swl land: {}\n├─ cancel CI run 32 (fork-pr.yaml) of swan-lake#2\n├─ CI run 32 \
             (fork-pr.yaml) is not cancelled: POST repos/binarin/swan-lake/actions/runs/32/cancel: \
             HTTP 403",
            mention("swan-lake", 2)
        )),
        "{log}"
    );
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert!(!t.ws.exists(), "{log}");
    assert_eq!(t.f.api.run_status("swan-lake", 32), "running");
}

#[test]
fn land_direct_cancels_an_mrs_ci_runs_after_the_push_also_when_the_marking_is_refused() {
    let t = Change::new("land-direct-cancel-ci");
    t.mirror_at_once();
    t.f.set_cancel_after_merge(COMMON, &["fork-pr.yaml"]);
    let c2 = t.common_head();
    let source = t.f.source(COMMON).display().to_string();
    t.f.api
        .add_run(COMMON, mr_run(41, "fork-pr.yaml", "running", 1, &c2));

    // A dry run says it would cancel it after the push, and writes nothing.
    let log = stdout(&t.land(&["--direct", "--dry-run"]));
    assert!(
        log.contains(&format!(
            "│  git -C {source} push origin {c2}:refs/heads/master\n├─ would cancel CI run 41 \
             (fork-pr.yaml) of swan-lake-common#1\n├─ would mark swan-lake-common#1 merged at"
        )),
        "{log}"
    );
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    assert_eq!(t.f.api.run_status(COMMON, 41), "running");

    // The marking is refused: pushed, its run cancelled, for the owner.
    t.f.api.refuse_manual_merge(COMMON, true);
    let out = t.land(&["--direct"]);
    failed(&out, 3, "but the forge refused to mark it merged");
    let log = out_text(&out);
    assert!(
        log.contains(&format!(
            "│  git -C {source} push origin {c2}:refs/heads/master\n├─ cancel CI run 41 \
             (fork-pr.yaml) of swan-lake-common#1\n├─ mark swan-lake-common#1 merged at"
        )),
        "{log}"
    );
    assert_eq!(t.forge_head(COMMON, "master"), c2);
    assert_eq!(t.pr(COMMON, 1)["state"], "open");
    assert_eq!(t.f.api.run_status(COMMON, 41), "cancelled");

    // The rerun that only marks it cancels what has started since.
    t.f.api
        .add_run(COMMON, mr_run(42, "fork-pr.yaml", "waiting", 1, &c2));
    t.f.api.refuse_manual_merge(COMMON, false);
    let log = stdout(&t.land(&["--direct"]));
    assert!(
        log.contains(&format!(
            "swl land: {}\n├─ cancel CI run 42 (fork-pr.yaml) of swan-lake-common#1\n├─ mark \
             swan-lake-common#1 merged at",
            mention("swan-lake-common", 1)
        )),
        "{log}"
    );
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert_eq!(t.f.api.run_status(COMMON, 42), "cancelled");
    assert_eq!(t.cancelled_runs(), ["41", "42"]);
    // swan-lake lists no workflows: none of its runs is asked for to
    // cancel (the gate before common#1 merged asked for those at its head).
    assert!(
        t.f.api
            .run_requests()
            .iter()
            .filter(|r| r.contains("workflow_id=") || r.starts_with("POST "))
            .all(|r| r.contains("/swan-lake-common/")),
        "{:?}",
        t.f.api.run_requests()
    );
}

#[test]
fn land_cancels_every_page_of_an_mrs_ci_runs_and_warns_when_they_cannot_be_listed() {
    let t = Change::new("land-cancel-ci-pages");
    t.mirror_at_once();
    t.f.set_cancel_after_merge(COMMON, &["fork-pr.yaml", "other.yaml"]);
    let c2 = t.common_head();
    t.f.api.set_status(COMMON, &c2, "success");
    // More runs than one page of the list holds.
    for id in 100..155 {
        t.f.api
            .add_run(COMMON, mr_run(id, "fork-pr.yaml", "running", 1, &c2));
    }
    t.f.api
        .add_run(COMMON, mr_run(200, "other.yaml", "running", 1, &c2));
    let out = t.land(&[]);
    failed(&out, 5, "swan-lake#2 waits for CI, then it merges");
    assert!(
        out_text(&out).contains("├─ cancel CI run 100 (fork-pr.yaml) of swan-lake-common#1\n"),
        "{}",
        text(&out)
    );
    for id in 100..155 {
        assert_eq!(t.f.api.run_status(COMMON, id), "cancelled", "run {id}");
    }
    assert_eq!(t.f.api.run_status(COMMON, 200), "cancelled");
    let lists: Vec<String> =
        t.f.api
            .run_requests()
            .into_iter()
            .filter(|r| r.starts_with("GET ") && r.contains("workflow_id=fork-pr.yaml"))
            .collect();
    assert_eq!(lists.len(), 2, "{lists:?}");
    assert!(lists[1].ends_with("&page=2"), "{lists:?}");

    // The consumer's MR merges on its schedule, and its runs cannot be
    // listed: a warning, and the run that finds it merged still succeeds.
    t.f.set_cancel_after_merge("swan-lake", &["fork-pr.yaml"]);
    t.f.api.fail_run_lists("swan-lake", 500);
    let landing = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    // Its run was started by a push to its branch, as after a rebase.
    t.f.api.add_run(
        "swan-lake",
        mr_sync_run(21, "fork-pr.yaml", "running", 2, &landing),
    );
    t.f.api.set_status("swan-lake", &landing, "success");
    let log = stdout(&t.land(&[]));
    assert!(
        log.contains(&format!(
            "swl land: {}\n├─ its CI runs of fork-pr.yaml are not cancelled: they cannot be \
             listed: GET repos/binarin/swan-lake/actions/runs?",
            mention("swan-lake", 2)
        )),
        "{log}"
    );
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert_eq!(t.f.api.run_status("swan-lake", 21), "running");
}

#[test]
fn land_cancels_the_ci_runs_of_a_consumer_mr_in_its_base_but_open_before_it_stops() {
    let t = Change::new("land-cancel-ci-pushed");
    t.mirror_at_once();

    // The consumer's landing is pushed to master, but the forge refuses to
    // mark its MR merged.
    t.f.api.refuse_manual_merge("swan-lake", true);
    failed(
        &t.land(&["--direct"]),
        3,
        "waits for the owner: swan-lake#2 is in master, but the forge refused to mark it merged",
    );
    let landing = t.forge_head("swan-lake", "master");
    assert_eq!(t.pr("swan-lake", 2)["state"], "open");

    // `land` without --direct finds it landed: it cancels its run, then
    // stops for the owner as it would without it.
    t.f.set_cancel_after_merge("swan-lake", &["fork-pr.yaml"]);
    t.f.api.refuse_manual_merge("swan-lake", false);
    t.f.api.add_run(
        "swan-lake",
        mr_run(71, "fork-pr.yaml", "running", 2, &landing),
    );
    let writes = t.f.api.writes().len();
    let out = t.land(&[]);
    failed(
        &out,
        3,
        "waits for the owner: swan-lake#2 is in origin/master, but open",
    );
    assert!(
        out_text(&out).contains(&format!(
            "swl land: {}\n├─ cancel CI run 71 (fork-pr.yaml) of swan-lake#2\n",
            mention("swan-lake", 2)
        )),
        "{}",
        text(&out)
    );
    assert_eq!(t.f.api.run_status("swan-lake", 71), "cancelled");
    // The cancel is its only write.
    assert_eq!(
        t.f.api.writes()[writes..],
        ["POST /api/v1/repos/binarin/swan-lake/actions/runs/71/cancel ".to_string()]
    );
    assert_eq!(t.pr("swan-lake", 2)["state"], "open");
}

#[test]
fn land_refuses_a_running_experiments_common_mr_and_leaves_it_to_promote() {
    let t = Change::new("land-experiment");
    let forge_common = t.f.forge_repo("swan-lake-common");
    let c2 = t.f.git(&t.common, &["rev-parse", "HEAD"]);
    let master = t.f.git(&forge_common, &["rev-parse", "master"]);
    t.f.api.set_status("swan-lake-common", &c2, "success");
    // swan-lake's master locks common#1's branch as common-next.
    t.f.lock_experiment("swan-lake", "common-next", Some("sl-0020-land"));
    let refused = "swan-lake-common#1 is the running experiment common-next of swan-lake: swl \
                   land does not merge or promote it; swl experiment promote lands it";
    let entry = format!(
        "{refused}; remove its swl.toml entry (swan-lake lib): swl publish writes none for it"
    );
    let refs = t.forge_refs();

    // The workspace's land, also with --direct, stops for the owner, whose
    // promotion it is, and writes nothing; a dry run shows the refusal.
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(
        log.contains(&format!("waits for the owner: {entry}")),
        "{log}"
    );
    failed(&t.land(&[]), 3, &format!("waits for the owner: {entry}"));
    failed(&t.land(&["--direct"]), 3, &entry);
    // From the published consumer MR, and from common's MR itself.
    let log = stdout(&t.land_from(&["--dry-run"]));
    assert!(log.contains(&entry), "{log}");
    failed(&t.land_from(&[]), 3, &entry);
    failed(&t.land_from(&["--direct"]), 3, &entry);
    let from_common = t.f.swl_env(
        &t.f.root.join("work"),
        &[
            "land",
            "--foreground",
            "--from",
            "swan-lake-common#1",
            "--timeout",
            "0",
        ],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    failed(
        &from_common,
        3,
        &format!("waits for the owner: {refused}\n"),
    );
    assert!(
        !t.f.root.join("work/sl-0020-land").exists(),
        "no workspace is made for it"
    );
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    assert_eq!(t.forge_refs(), refs);

    // Merged by hand: not promoted either, and its CI runs not cancelled.
    t.f.set_cancel_after_merge("swan-lake-common", &["fork-pr.yaml"]);
    t.f.api.add_run(
        "swan-lake-common",
        mr_run(41, "fork-pr.yaml", "running", 1, &c2),
    );
    t.f.git(&forge_common, &["update-ref", "refs/heads/master", &c2]);
    t.f.api.set_pr(
        "swan-lake-common",
        1,
        "merged",
        "sl-0020-land",
        &c2,
        Some(&c2),
    );
    let refs = t.forge_refs();
    failed(&t.land(&[]), 3, &entry);
    assert_eq!(t.forge_refs(), refs);
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    assert_eq!(t.f.api.run_status("swan-lake-common", 41), "running");
    t.f.git(&forge_common, &["update-ref", "refs/heads/master", &master]);
    t.f.api
        .set_pr("swan-lake-common", 1, "draft", "sl-0020-land", &c2, None);

    // An experiment of another branch leaves common#1 a plain MR, which land
    // merges as before: once the consumer, behind the experiment's lock on
    // its master, is rebased onto it and green (the gate before common#1
    // merges).
    t.f.lock_experiment("swan-lake", "common-next", Some("sl-0099-other"));
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(!log.contains("running experiment"), "{log}");
    assert!(
        log.contains("would rebase sl-0020-land of swan-lake#2"),
        "{log}"
    );
    t.f.lock_experiment("swan-lake", "common-next", None);
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(
        log.contains("would rebase sl-0020-land of swan-lake#2"),
        "{log}"
    );

    // swl refresh does not rebase a running experiment's branch behind its
    // base either: the consumers' locks pin its revs.
    t.f.commit_on_forge("swan-lake-common", "master", "c-master");
    t.f.lock_experiment("swan-lake", "common-next", Some("sl-0020-land"));
    let refs = t.forge_refs();
    failed(
        &t.refresh(&[]),
        3,
        "waits for the owner: swan-lake-common#1 is the running experiment common-next of \
         swan-lake: swl refresh does not rebase it, the consumers' locks pin its revs; swl \
         experiment promote lands it; remove its swl.toml entry (swan-lake lib)",
    );
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.f.git(&t.common, &["rev-parse", "HEAD"]), c2);
    // A plain MR is rebased.
    t.f.lock_experiment("swan-lake", "common-next", None);
    let log = stdout(&t.refresh(&["--dry-run"]));
    assert!(
        log.contains("sl-0020-land is behind origin/master by 1: it would be rebased"),
        "{log}"
    );
}

#[test]
fn land_refuses_commons_own_experiment_mr_in_its_workspace() {
    let f = Forge::new("land-experiment-common");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0108-exp", "swan-lake-common"]));
    let ws = work.join("SL-0108-exp");
    let common = ws.join("swan-lake-common");
    let branch = "sl-0108-exp";
    fs::write(common.join("value.txt"), "c2").unwrap();
    f.git(&common, &["commit", "-qam", "c2"]);
    f.git(&common, &["push", "-q", "origin", branch]);
    let c2 = f.git(&common, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/pull/1/head", &c2],
    );
    f.api
        .set_pr("swan-lake-common", 1, "open", branch, &c2, None);
    f.api.set_status("swan-lake-common", &c2, "success");
    f.lock_experiment("swan-lake", "common-next-x", Some(branch));
    let refs = f.git(&f.forge_repo("swan-lake-common"), &["for-each-ref"]);
    let land = |extra: &[&str]| {
        let ws = ws.display().to_string();
        let mut args = vec!["land", "--foreground", "--workspace", &ws, "--timeout", "0"];
        args.extend(extra);
        f.swl_env(&f.root, &args, &[("SWL_FJ_KEYS", &keys)])
    };

    let refused = "waits for the owner: swan-lake-common#1 is the running experiment \
                   common-next-x of swan-lake: swl land does not merge or promote it; swl \
                   experiment promote lands it\n";
    let log = stdout(&land(&["--dry-run"]));
    assert!(log.contains(refused.trim_end()), "{log}");
    failed(&land(&[]), 3, refused);
    failed(&land(&["--direct"]), 3, refused);
    assert!(f.api.writes().is_empty(), "{:?}", f.api.writes());
    assert_eq!(
        f.git(&f.forge_repo("swan-lake-common"), &["for-each-ref"]),
        refs
    );
    let status = stdout(&f.swl_env(
        &f.root,
        &["status", "--workspace", &ws.display().to_string()],
        &[("SWL_FJ_KEYS", &keys)],
    ));
    assert!(
        status.lines().any(|l| l.starts_with("swan-lake-common ")
            && l.contains("experiment (common-next-x of swan-lake)")
            && l.ends_with("next: swl experiment promote")),
        "{status}"
    );
}

/// Common's lock in `dir` with its root input `zwanenzang` declared at an
/// experiment's fork branch, committed and pushed to `branch`, and common's
/// MR 1 open at it: its head.
fn declare_next_fork(f: &Forge, dir: &Path, branch: &str) -> String {
    let path = dir.join("flake.lock");
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    lock["nodes"]["zwanenzang"]["original"]["ref"] = "swan-lake-next/x".into();
    fs::write(&path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
    f.git(dir, &["commit", "-qam", "zwanenzang at swan-lake-next/x"]);
    f.git(dir, &["push", "-q", "origin", branch]);
    let head = f.git(dir, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/pull/1/head", &head],
    );
    f.api
        .set_pr("swan-lake-common", 1, "open", branch, &head, None);
    f.api.set_status("swan-lake-common", &head, "success");
    head
}

const NEXT_FORK_REFUSED: &str = "declares zwanenzang at swan-lake-next/x in flake.lock: \
                                 swan-lake-next fork branches are an experiment's, and master \
                                 never locks them; an experiment lands through swl experiment \
                                 promote, which declares them at swan-lake-current first";

#[test]
fn land_refuses_a_shared_mr_whose_head_declares_an_experiments_fork_branch() {
    let t = Change::new("land-next-fork-shared");
    declare_next_fork(&t.f, &t.common, "sl-0020-land");
    let refs = t.forge_refs();
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(log.contains(NEXT_FORK_REFUSED), "{log}");
    failed(&t.land(&[]), 4, NEXT_FORK_REFUSED);
    failed(&t.land(&["--direct"]), 4, NEXT_FORK_REFUSED);
    // Before a workspace is joined.
    fs::remove_dir_all(&t.ws).unwrap();
    failed(&t.land_from(&[]), 4, NEXT_FORK_REFUSED);
    assert!(!t.ws.exists());
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    assert_eq!(t.forge_refs(), refs);
}

#[test]
fn land_refuses_commons_own_mr_whose_head_declares_an_experiments_fork_branch() {
    let f = Forge::new("land-next-fork-common");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0110-fork", "swan-lake-common"]));
    let ws = work.join("SL-0110-fork");
    declare_next_fork(&f, &ws.join("swan-lake-common"), "sl-0110-fork");
    let refs = f.git(&f.forge_repo("swan-lake-common"), &["for-each-ref"]);
    let land = |extra: &[&str]| {
        let ws = ws.display().to_string();
        let mut args = vec!["land", "--foreground", "--workspace", &ws, "--timeout", "0"];
        args.extend(extra);
        f.swl_env(&f.root, &args, &[("SWL_FJ_KEYS", &keys)])
    };
    failed(&land(&[]), 4, NEXT_FORK_REFUSED);
    failed(&land(&["--direct"]), 4, NEXT_FORK_REFUSED);
    assert!(f.api.writes().is_empty(), "{:?}", f.api.writes());
    assert_eq!(
        f.git(&f.forge_repo("swan-lake-common"), &["for-each-ref"]),
        refs
    );
}

/// Waits up to a minute for `cond`; fails with the output of `child` when
/// it ends first.
fn wait_for(child: &mut std::process::Child, what: &str, cond: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !cond() {
        if let Some(status) = child.try_wait().unwrap() {
            let mut out = String::new();
            use std::io::Read;
            child
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut out)
                .unwrap();
            panic!("swl ended ({status}) before {what}:\n{out}");
        }
        assert!(std::time::Instant::now() < deadline, "no {what} in time");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
fn land_follow_waits_for_ci_in_process_until_it_has_landed() {
    let t = Change::new("land-follow");
    t.mirror_at_once();
    let c2 = t.common_head();
    t.f.api.set_status("swan-lake-common", &c2, "success");
    let ws = t.ws.display().to_string();
    let mut child = t.f.swl_spawn(
        &t.f.root,
        &[
            "land",
            "--foreground",
            "--workspace",
            &ws,
            "--follow",
            "--interval",
            "1",
            "--timeout",
            "120",
        ],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    // Common merges at once; the consumer's landing waits for its CI, which
    // the run waits for instead of stopping.
    wait_for(&mut child, "the consumer's scheduled merge", || {
        t.f.api.is_scheduled("swan-lake", 2)
    });
    let forge_consumer = t.f.forge_repo("swan-lake");
    let landing = t.f.git(&forge_consumer, &["rev-parse", "sl-0020-land"]);
    t.f.api.set_status("swan-lake", &landing, "success");
    let out = child.wait_with_output().unwrap();
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    assert!(
        log.starts_with(
            "swl land: following SL-0020-land, then bump, for up to 2m00s, looking every 1s\n"
        ),
        "{log}"
    );
    // The wait is said once, not at each look; not at all when CI turned
    // green as the merge was scheduled.
    assert!(
        log.matches("swan-lake#2 waits for CI, then it merges")
            .count()
            <= 1,
        "{log}"
    );
    // The stop messages name nothing to rerun: the loop does it.
    assert!(!log.contains("rerun swl"), "{log}");
    assert!(log.contains("every MR of the change is merged"), "{log}");
    let summary: Vec<&str> = log
        .rsplit_once("\nswl land: after ")
        .unwrap()
        .1
        .lines()
        .collect();
    assert!(summary[1].starts_with("  SL-0020-land  landed  "), "{log}");
    // The consumer is at the promoted common: no bump.
    assert!(summary[2].starts_with("  bump          done  "), "{log}");
    assert!(
        log.contains("swl land: no consumer is behind current at "),
        "{log}"
    );
    assert_eq!(t.f.git(&forge_consumer, &["rev-parse", "master"]), landing);
    assert!(!t.ws.exists(), "{log}");
}

#[test]
fn land_follow_ends_at_its_deadline_while_waiting_for_nobody() {
    let t = Change::new("land-follow-deadline");
    let ws = t.ws.display().to_string();
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::Schedule]);
    let out = t.f.swl_env(
        &t.f.root,
        &[
            "land",
            "--foreground",
            "--workspace",
            &ws,
            "--follow",
            "--interval",
            "1",
            "--timeout",
            "2",
        ],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(5), "{log}{}", text(&out));
    assert!(
        log.contains("  SL-0020-land  timed out  ")
            && log.contains("swan-lake-common#1 waits for CI, then it merges"),
        "{log}"
    );
    assert!(t.ws.exists());
    // The bump at the end is a followed run's only.
    failed(
        &t.land(&["--bump"]),
        2,
        "--bump bumps at the end of a followed run: give --follow, or several changes",
    );
    // A dry run does not reach it.
    failed(
        &t.land(&["--bump", "--follow", "--dry-run"]),
        2,
        "--bump with --dry-run: a dry run of land stops before the bump; swl bump --dry-run shows it",
    );
}

impl Change {
    /// Another consumer, nixos-config, with an MR of its own, #3: a change
    /// of its `value.txt` on the branch `sl-0030-other`, no `swl.toml`.
    /// Returns its head.
    fn other_consumer_mr(&self) -> String {
        self.f.add_consumer("nixos-config");
        let seed = self.f.clone_elsewhere("nixos-config", "other-seed");
        self.f.git(&seed, &["checkout", "-qb", "sl-0030-other"]);
        let head = self.commit(&seed, "other-2");
        self.f
            .git(&seed, &["push", "-q", "origin", "sl-0030-other"]);
        let forge = self.f.forge_repo("nixos-config");
        self.f
            .git(&forge, &["update-ref", "refs/pull/3/head", &head]);
        self.f
            .api
            .set_pr("nixos-config", 3, "open", "sl-0030-other", &head, None);
        head
    }
}

#[test]
fn land_several_changes_lands_common_first_then_the_others_in_their_order() {
    let t = Change::new("land-batch");
    t.mirror_at_once();
    let other = t.other_consumer_mr();
    let land = |extra: &[&str]| {
        let args = [
            &["land", "--foreground", "nixos-config#3", "SL-0020-land"],
            extra,
        ]
        .concat();
        t.f.swl_env(&t.f.root, &args, &[("SWL_FJ_KEYS", &t.keys)])
    };
    // Several changes take no --workspace or --from.
    failed(
        &land(&["--workspace", "x"]),
        2,
        "--workspace x cannot be used with several changes: give each as an argument",
    );
    // A dry run of each, in the order they land; nothing written.
    let refs = t.forge_refs();
    let out = land(&["--dry-run"]);
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    let (first, second) = log
        .split_once("swl land: dry run of nixos-config#3\n")
        .unwrap();
    assert!(
        first.starts_with("swl land: dry run of SL-0020-land\n"),
        "{log}"
    );
    assert!(
        first.contains("would mark swan-lake-common#1 ready"),
        "{log}"
    );
    assert!(second.contains("would run swl start --from"), "{log}");
    assert_eq!(t.forge_refs(), refs);
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());

    // An argument that names nothing fails the run before it lands
    // anything: a workspace that is not there and whose branch has no
    // merged MR, or two MRs run together.
    let with = |arg: &str| {
        let args = [
            "land",
            "--foreground",
            "nixos-config#3",
            "SL-0020-land",
            arg,
            "--direct",
        ];
        t.f.swl_env(&t.f.root, &args, &[("SWL_FJ_KEYS", &t.keys)])
    };
    failed(
        &with("SL-0099-typo"),
        2,
        "swl: no workspace SL-0099-typo, and no merged MR of a branch sl-0099-typo: it names \
         nothing to land; nothing was landed",
    );
    failed(
        &with("swan-lake#2nixos-config#3"),
        2,
        "swl: swan-lake#2nixos-config#3 is not an MR, <repo>#<N> (e.g. swan-lake#12; several \
         are separate arguments), and names no workspace; nothing was landed",
    );
    assert_eq!(t.forge_refs(), refs);
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    assert!(t.ws.exists());

    // The change with common's MR first, though given second.
    let out = land(&["--direct", "--interval", "1", "--timeout", "120"]);
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    assert!(
        log.starts_with(
            "swl land: following SL-0020-land, nixos-config#3, then bump, for up to 2m00s, \
             looking every 1s\n"
        ),
        "{log}"
    );
    let common_merged = log.find("swan-lake-common#1 is merged").unwrap();
    let other_begins = log
        .find(&format!("swl land: {}\n", mention("nixos-config", 3)))
        .unwrap();
    assert!(common_merged < other_begins, "{log}");
    let summary: Vec<String> = log
        .rsplit_once("\nswl land: after ")
        .unwrap()
        .1
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    assert!(summary[0].ends_with(", 2 of 2 landed:"), "{log}");
    // A row per change, with its lane: the consumer repo it merges in.
    assert!(
        summary[1].starts_with("SL-0020-land swan-lake landed "),
        "{log}"
    );
    assert!(
        summary[2].starts_with("nixos-config#3 nixos-config landed "),
        "{log}"
    );
    assert!(!t.ws.exists(), "{log}");
    assert!(!t.f.root.join("work/sl-0030-other").exists(), "{log}");
    // nixos-config, which nothing landed common through, was behind the
    // promoted common: the bump moved it there, --direct as the rest.
    assert!(summary[3].starts_with("bump every repo done "), "{log}");
    // The bump's sub-rows: where each part of it ended, nixos-config's
    // bump MR, which it merged, as a link; swan-lake, already at the
    // promoted common, done without one.
    assert!(summary[4].starts_with("common relock done "), "{log}");
    assert!(summary[5].starts_with("common promotion merged "), "{log}");
    assert!(summary[6].starts_with("nixos-config#4 merged "), "{log}");
    assert!(summary[7].starts_with("swan-lake done "), "{log}");
    assert_eq!(summary.len(), 8, "{log}");
    assert!(summary[3].ends_with(" 2/2 consumers merged"), "{log}");
    let (_, bump) = log
        .split_once("swl land: consumers behind current at ")
        .unwrap();
    assert!(
        bump.contains("\n  nixos-config origin/master: lib locked "),
        "{log}"
    );
    assert!(
        bump.contains("swl bump: done: nixos-config, swan-lake lock common at"),
        "{log}"
    );
    let forge_other = t.f.forge_repo("nixos-config");
    assert_eq!(
        t.f.git(&forge_other, &["rev-parse", "master~1"]),
        other,
        "the bump on top of nixos-config#3"
    );
    let ls = stdout(&t.f.swl_env(&t.f.root, &["ls"], &[("SWL_FJ_KEYS", &t.keys)]));
    assert!(!ls.contains("consumers behind"), "{ls}");

    // The same command line again: the workspace that landed is gone, and
    // the MR of its branch merged, which counts as landed; the MR has
    // landed. Nothing more to do.
    let out = land(&["--direct", "--interval", "1", "--timeout", "120"]);
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    assert!(
        log.contains(
            "swl land: SL-0020-land: landed: no workspace SL-0020-land: the MR of its branch, \
             swan-lake#2, is merged\n"
        ),
        "{log}"
    );
    let summary: Vec<String> = log
        .rsplit_once("\nswl land: after ")
        .unwrap()
        .1
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    assert!(summary[0].ends_with(", 2 of 2 landed:"), "{log}");
    // Gone, it lands nothing of common: in the given order now.
    assert!(
        summary[1].starts_with("nixos-config#3 nixos-config landed "),
        "{log}"
    );
    assert_eq!(
        summary[2],
        "SL-0020-land SL-0020-land landed no workspace SL-0020-land: the MR of its branch, \
         swan-lake#2, is merged",
        "{log}"
    );
    assert!(summary[3].starts_with("bump every repo done "), "{log}");
    // A dry run of it says so too.
    let out = land(&["--dry-run"]);
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    assert!(
        log.ends_with(
            "\nswl land: SL-0020-land: landed: no workspace SL-0020-land: the MR of its branch, \
             swan-lake#2, is merged\n"
        ),
        "{log}"
    );
}

/// Common's MR given with the consumer MR that names it, whose workspace
/// holds the consumer and common's MR as its entry, on the branch they
/// share: common's MR lands with the consumer MR, and nothing runs for it
/// alone. Run alone, it would add a consumer checkout of common to that
/// workspace, which the layout refuses: the consumer locks common also as
/// `common-next`, which nothing would override.
#[test]
fn land_several_changes_lands_a_common_mr_with_the_consumer_mr_that_names_it() {
    let t = Change::with_common_next("land-batch-fold");
    t.mirror_at_once();
    let land = |extra: &[&str]| {
        let args = [
            &["land", "--foreground", "swan-lake-common#1", "swan-lake#2"],
            extra,
        ]
        .concat();
        let env = [
            ("SWL_FJ_KEYS", t.keys.as_str()),
            ("SWL_ALLOW_FILE_URLS", "1"),
        ];
        t.f.swl_env(&t.f.root, &args, &env)
    };
    let summary_of = |log: &str| -> Vec<String> {
        log.rsplit_once("\nswl land: after ")
            .unwrap()
            .1
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect()
    };
    // A dry run says so, and runs nothing for it.
    let out = land(&["--dry-run"]);
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    assert!(
        log.starts_with(
            "swl land: swan-lake-common#1: lands with swan-lake#2, whose swl.toml names it\n"
        ),
        "{log}"
    );
    assert!(!log.contains("dry run of swan-lake-common#1"), "{log}");
    assert!(log.contains("swl land: dry run of swan-lake#2\n"), "{log}");

    let out = land(&["--direct", "--interval", "1", "--timeout", "120"]);
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    assert!(!log.contains("error"), "{log}");
    assert!(
        !text(&out).contains("would be a consumer"),
        "{}",
        text(&out)
    );
    assert!(!t.ws.join("swan-lake-common").exists(), "{log}");
    assert!(
        log.contains(
            "swl land: swan-lake-common#1: lands with swan-lake#2, whose swl.toml names it\n"
        ),
        "{log}"
    );
    let summary = summary_of(&log);
    assert!(summary[0].ends_with(", 2 of 2 landed:"), "{log}");
    assert_eq!(
        summary[1], "swan-lake-common#1 swan-lake-common landed with swan-lake#2",
        "{log}"
    );
    assert!(
        summary[2].starts_with("swan-lake#2 swan-lake landed "),
        "{log}"
    );
    assert!(summary[3].starts_with("bump every repo done "), "{log}");
    assert!(!t.ws.exists(), "{log}");
    assert!(log.contains("swan-lake-common#1 is merged"), "{log}");
}

/// Common's MR alone, whose branch's workspace holds the consumer MR that
/// names it (the consumer locking common as `common` and `common-next`, so
/// that a consumer checkout of common would not fit the workspace):
/// refused, in every form, nothing written, pointing at the consumer MR; a
/// followed run fails it at once, as running it again would not clear it.
#[test]
fn land_refuses_a_common_mr_alone_that_lands_with_the_consumer_mr_of_its_workspace() {
    let t = Change::with_common_next("land-common-alone");
    let refs = t.forge_refs();
    let checkouts = || {
        let mut names: Vec<String> = fs::read_dir(&t.ws)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = checkouts();
    let refusal = format!(
        "{} lands with {}, whose swl.toml names it, in the workspace SL-0020-land: land \
         swan-lake#2 instead; nothing was changed",
        mention("swan-lake-common", 1),
        mention("swan-lake", 2)
    );
    let land = |args: &[&str]| {
        let args = [&["land", "--foreground"], args, &["--timeout", "0"]].concat();
        t.f.swl_env(&t.f.root, &args, &[("SWL_FJ_KEYS", &t.keys)])
    };
    for args in [
        &["swan-lake-common#1"][..],
        &["--from", "swan-lake-common#1"],
        &["swan-lake-common#1", "--dry-run"],
    ] {
        failed(&land(args), 2, &refusal);
    }
    let out = land(&["swan-lake-common#1", "--follow", "--interval", "1"]);
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(2), "{log}{}", text(&out));
    assert!(
        log.contains(&format!(
            "swl land: swan-lake-common#1: error: {refusal} (running it again would not clear \
             it: it fails)\n"
        )),
        "{log}"
    );
    assert_eq!(log.matches("error: ").count(), 1, "{log}");
    assert_eq!(checkouts(), before);
    assert_eq!(t.forge_refs(), refs);
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
}

/// The consumer MR, whose branch's workspace holds common alone as a
/// consumer checkout: adding the consumer and its entry
/// `swan-lake-common@common` would leave the consumer's `common-next` not
/// overridden, which the layout refuses. Followed, alone or with the
/// common MR it names, the run fails it at once, as running it again would
/// not clear it; nothing is written.
#[test]
fn land_follow_fails_a_change_at_once_when_its_workspace_layout_is_refused() {
    let t = Change::with_common_next("land-follow-layout");
    let ws = t.ws.display().to_string();
    stdout(&t.f.swl(&t.f.root, &["ws", "remove", &ws, "--force"]));
    stdout(&t.f.swl(
        &t.f.root.join("work"),
        &["start", "SL-0020-land", "swan-lake-common"],
    ));
    let checkouts = || {
        let mut names: Vec<String> = fs::read_dir(&t.ws)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = checkouts();
    let refs = t.forge_refs();
    let common = t.ws.join("swan-lake-common").display().to_string();
    let refusal = format!(
        "swan-lake: input common-next is locked to swan-lake-common, which is checked out here \
         as the consumer swan-lake-common, so it is not overridden. Fix: git -C {common} \
         worktree move {common} {}/swan-lake-common@common-next, then rerun",
        t.ws.display()
    );
    for targets in [
        &["swan-lake#2", "--follow"][..],
        &["swan-lake-common#1", "swan-lake#2"],
    ] {
        let args = [
            &["land", "--foreground"],
            targets,
            &["--interval", "1", "--timeout", "120"],
        ]
        .concat();
        let out = t.f.swl_env(&t.f.root, &args, &[("SWL_FJ_KEYS", &t.keys)]);
        let log = out_text(&out);
        assert_eq!(out.status.code(), Some(2), "{log}{}", text(&out));
        assert!(
            log.contains(&format!(
                "swl land: swan-lake#2: error: {refusal} (running it again would not clear it: \
                 it fails)\n"
            )),
            "{log}"
        );
        assert!(!log.contains("in a row"), "{log}");
        assert!(!log.contains("tries again"), "{log}");
        assert_eq!(log.matches("error: ").count(), 1, "{log}");
        assert_eq!(checkouts(), before);
        assert_eq!(t.forge_refs(), refs);
        assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    }
}

/// Common's MR alone, whose branch's workspace holds a consumer that does
/// not name it: it lands in a workspace of its own beside that one, which
/// stays as it was.
#[test]
fn land_lands_a_common_mr_alone_beside_a_workspace_of_another_consumer_on_its_branch() {
    let t = Change::new("land-common-beside");
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::Schedule]);
    // The consumer neither names common's MR nor has its branch checked
    // out beside it.
    t.f.git(
        &t.f.source("swan-lake-common"),
        &["worktree", "remove", "--force", t.common.to_str().unwrap()],
    );
    t.f.git(&t.consumer, &["rm", "-q", "swl.toml"]);
    t.f.git(&t.consumer, &["commit", "-qm", "no manifest"]);
    let own = t.f.root.join("work/sl-0020-land-swan-lake-common");
    let beside = format!(
        "swl land: the workspace SL-0020-land of branch sl-0020-land holds other consumers: \
         swan-lake-common#1 lands in {}\n",
        own.display()
    );
    let land = |args: &[&str]| {
        let args = [
            &[
                "land",
                "--foreground",
                "swan-lake-common#1",
                "--timeout",
                "0",
            ],
            args,
        ]
        .concat();
        t.f.swl_env(&t.f.root, &args, &[("SWL_FJ_KEYS", &t.keys)])
    };
    let out = land(&["--dry-run"]);
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    assert!(log.contains(&beside), "{log}");
    assert!(
        log.contains(&format!(
            "would run swl start --from {} (the workspace {})",
            mention("swan-lake-common", 1),
            own.display()
        )),
        "{log}"
    );
    assert!(!own.exists(), "{log}");

    let out = land(&[]);
    let log = out_text(&out);
    assert_ne!(out.status.code(), Some(2), "{log}{}", text(&out));
    assert!(log.contains(&beside), "{log}");
    assert!(log.contains("mark swan-lake-common#1 ready"), "{log}");
    assert!(own.join("swan-lake-common").is_dir(), "{log}");
    assert!(!t.ws.join("swan-lake-common").exists(), "{log}");
    assert!(t.consumer.is_dir(), "{log}");
}

/// Run from a checkout of a change it lands: removing that workspace
/// leaves the run in the workspaces directory, not in a removed one, and
/// the next change (`swl start --from`, git, the bump) lands too.
#[test]
fn land_several_changes_from_inside_a_landed_workspace_goes_on_with_the_next() {
    let t = Change::new("land-batch-cwd");
    t.mirror_at_once();
    t.other_consumer_mr();
    let cd_file = t.f.root.join("cd-file");
    fs::write(&cd_file, "").unwrap();
    let out = t.f.swl_env(
        &t.consumer,
        &[
            "land",
            "--foreground",
            "SL-0020-land",
            "nixos-config#3",
            "--direct",
            "--interval",
            "1",
            "--timeout",
            "120",
        ],
        &[
            ("SWL_FJ_KEYS", &t.keys),
            ("SWL_CD_FILE", cd_file.to_str().unwrap()),
        ],
    );
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    // The shell function changes to the workspaces directory.
    assert_eq!(
        fs::read_to_string(&cd_file).unwrap(),
        t.ws.parent().unwrap().display().to_string()
    );
    assert!(
        log.contains(&format!(
            "swl land: the current directory was in {}; cd out of it\n",
            t.ws.display()
        )),
        "{log}"
    );
    let summary: Vec<String> = log
        .rsplit_once("\nswl land: after ")
        .unwrap()
        .1
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    assert!(summary[0].ends_with(", 2 of 2 landed:"), "{log}");
    assert!(
        summary[2].starts_with("nixos-config#3 nixos-config landed "),
        "{log}"
    );
    assert!(summary[3].starts_with("bump every repo done "), "{log}");
    assert!(!t.ws.exists(), "{log}");
    assert!(!t.f.root.join("work/sl-0030-other").exists(), "{log}");
}

#[test]
fn land_several_changes_lands_the_rest_when_one_waits_for_the_owner() {
    let t = Change::new("land-batch-stuck");
    t.mirror_at_once();
    let other = t.other_consumer_mr();
    // No workspace yet: the run makes swan-lake#2's.
    let c2 = t.common_head();
    let ws = t.ws.display().to_string();
    stdout(&t.f.swl(&t.f.root, &["ws", "remove", &ws, "--force"]));
    // Common's MR, which lands with swan-lake#2, may not be merged: that
    // change waits for the owner; nixos-config#3 lands.
    t.f.api.on_merge(
        "swan-lake-common",
        1,
        &[MergeReply::Status(
            405,
            "User not allowed to merge PR".into(),
        )],
    );
    t.f.api.set_status("swan-lake-common", &c2, "success");
    t.f.api.set_status("nixos-config", &other, "success");
    let out = t.f.swl_env(
        &t.f.root,
        &[
            "land",
            "--foreground",
            "nixos-config#3",
            "swan-lake-common#1",
            "swan-lake#2",
            "--interval",
            "1",
            "--timeout",
            "120",
        ],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(3), "{log}{}", text(&out));
    let summary: Vec<String> = log
        .rsplit_once("\nswl land: after ")
        .unwrap()
        .1
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    assert!(summary[0].ends_with(", 1 of 3 landed:"), "{log}");
    assert_eq!(
        summary[1], "swan-lake-common#1 swan-lake-common lands with swan-lake#2",
        "{log}"
    );
    assert!(
        summary[2].starts_with("swan-lake#2 swan-lake waits: owner ")
            && summary[2].contains("the forge refused: HTTP 405"),
        "{log}"
    );
    assert!(
        summary[3].starts_with("nixos-config#3 nixos-config landed "),
        "{log}"
    );
    let forge_other = t.f.forge_repo("nixos-config");
    assert_eq!(t.f.git(&forge_other, &["rev-parse", "master"]), other);
}

#[test]
fn a_second_land_or_bump_on_the_repos_of_a_running_land_is_refused() {
    let t = Change::new("land-lock");
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::Schedule]);
    let ws = t.ws.display().to_string();
    let mut child = t.f.swl_spawn(
        &t.f.root,
        &[
            "land",
            "--foreground",
            "--workspace",
            &ws,
            "--follow",
            "--interval",
            "1",
            "--timeout",
            "60",
        ],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    wait_for(&mut child, "common's scheduled merge", || {
        t.f.api.is_scheduled("swan-lake-common", 1)
    });
    let holder = format!(
        "pid {} (swl land --foreground --workspace {ws} --follow",
        child.id()
    );
    let out = t.land(&[]);
    failed(&out, 2, "is being landed or bumped by ");
    assert!(text(&out).contains(&holder), "{}", text(&out));
    let out =
        t.f.swl_env(&t.f.root, &["bump"], &[("SWL_FJ_KEYS", &t.keys)]);
    failed(&out, 2, "swan-lake is being landed or bumped by pid");
    // A dry run takes no lock.
    let out = t.land(&["--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    child.kill().unwrap();
    child.wait().unwrap();
    // Gone with the process.
    let out = t.land(&[]);
    assert!(!text(&out).contains("is being landed"), "{}", text(&out));
}

#[test]
fn status_and_ls_follow_beside_a_running_land_which_holds_the_repos() {
    let t = Change::new("land-lock-follow");
    t.f.api
        .on_merge("swan-lake-common", 1, &[MergeReply::Schedule]);
    let ws = t.ws.display().to_string();
    let mut child = t.f.swl_spawn(
        &t.f.root,
        &[
            "land",
            "--foreground",
            "--workspace",
            &ws,
            "--follow",
            "--interval",
            "1",
            "--timeout",
            "60",
        ],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    wait_for(&mut child, "common's scheduled merge", || {
        t.f.api.is_scheduled("swan-lake-common", 1)
    });
    // Without a terminal: until settled, or the deadline.
    let follow = ["--follow", "--interval", "1", "--timeout", "3"];
    let status: Vec<&str> = ["status", "--workspace", &ws]
        .into_iter()
        .chain(follow)
        .collect();
    let ls: Vec<&str> = ["ls"].into_iter().chain(follow).collect();
    for (args, what) in [(status, "SL-0020-land"), (ls, "every workspace")] {
        let out = t.f.swl_env(&t.f.root, &args, &[("SWL_FJ_KEYS", &t.keys)]);
        let log = out_text(&out);
        assert!(
            [0, 3, 4, 5].contains(&out.status.code().unwrap()),
            "{}",
            text(&out)
        );
        assert!(!text(&out).contains("is being landed"), "{}", text(&out));
        assert!(
            log.starts_with(&format!(
                "swl {}: following {what} until settled, for up to 3s",
                args[0]
            )),
            "{log}"
        );
    }
    // The land's lock is still held.
    failed(&t.land(&[]), 2, "is being landed or bumped by ");
    child.kill().unwrap();
    child.wait().unwrap();
}

impl Change {
    /// The consumer MR swan-lake#2's head.
    fn consumer_head(&self) -> String {
        self.f.git(&self.consumer, &["rev-parse", "HEAD"])
    }

    /// Whether common#1, at `c2`, is still unmerged: its MR open and
    /// common's master without its head.
    fn common_unmerged(&self, c2: &str) -> bool {
        let forge = self.f.forge_repo(COMMON);
        self.pr(COMMON, 1)["merged"] != true
            && self.f.git(&forge, &["merge-base", "master", c2]) != c2
    }
}

/// Before common#1 merges, the consumer's CI, which builds against
/// common#1's head, must be green: pending waits for nobody, also with
/// `--direct`, failing for anyone, and nothing is merged; `--direct` stops
/// at failing CI too, unless `--force`, which alone skips the CI.
#[test]
fn land_merges_no_shared_mr_before_its_consumers_ci_is_green() {
    let t = Change::new("land-gate");
    t.mirror_at_once();
    let c2 = t.common_head();
    t.f.api.set_status(COMMON, &c2, "success");
    let consumer = t.consumer_head();
    let heads = format!("swan-lake-common#1 at {}", &c2[..12]);

    t.f.api.set_status("swan-lake", &consumer, "pending");
    for extra in [&[][..], &["--direct"]] {
        let out = t.land(extra);
        failed(
            &out,
            5,
            &format!("swan-lake#2 waits for its CI against {heads} before they merge"),
        );
        assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
        assert!(t.common_unmerged(&c2));
    }

    t.f.api.set_status("swan-lake", &consumer, "failure");
    for extra in [&[][..], &["--direct"]] {
        let out = t.land(extra);
        failed(
            &out,
            4,
            &format!("swan-lake#2: CI failing (failure) against {heads}, which are not merged"),
        );
        assert_eq!(
            text(&out).contains("or add --force to merge them anyway"),
            !extra.is_empty(),
            "{}",
            text(&out)
        );
        assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
        assert!(t.common_unmerged(&c2));
    }

    // --direct --force: the CI is not read; common#1 is pushed to master.
    let out = t.land(&["--direct", "--force"]);
    let log = out_text(&out);
    assert!(
        log.contains(&format!(
            "├─ not reading its CI against {heads} (--direct --force)\n"
        )),
        "{log}{}",
        text(&out)
    );
    assert!(!t.common_unmerged(&c2), "{log}");
}

/// A green CI of the consumer that ran before the shared MR's current
/// head (its first CI run is newer than the consumer's latest) built
/// against an older head: it does not count, and the consumer's CI runs
/// again (its MR closed and reopened), also with `--direct`. Only the MR's
/// `pull_request` runs date it. A newer run counts, also when a workflow
/// that does not run on `reopened` stays older: it is not run again.
#[test]
fn land_runs_the_consumers_ci_again_when_it_is_older_than_a_shared_head() {
    let t = Change::new("land-gate-stale");
    t.mirror_at_once();
    let c2 = t.common_head();
    t.f.api.set_status(COMMON, &c2, "success");
    let consumer = t.consumer_head();
    // A workflow whose path filter leaves `reopened` out, and the one that
    // runs again.
    t.f.api.add_run(
        "swan-lake",
        mr_run(4, "paths.yaml", "success", 2, &consumer),
    );
    t.f.api.add_run(
        "swan-lake",
        mr_run(5, "check.yaml", "success", 2, &consumer),
    );

    // Common#1's head has no run yet, which would date it.
    let out = t.land(&[]);
    failed(
        &out,
        5,
        &format!(
            "swan-lake#2: swan-lake-common#1 has no CI run at its head {} yet",
            &c2[..12]
        ),
    );
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());

    // Common#1 was pushed (rebased) after the consumer's CI ran: stale.
    // Newer runs at the consumer's head that are not its MR's `pull_request`
    // runs (dispatched by hand, of another MR) do not date its CI.
    t.f.api
        .add_run(COMMON, mr_run(7, "common.yaml", "success", 1, &c2));
    let mut dispatched = mr_run(8, "offline-test.yaml", "success", 2, &consumer);
    dispatched["event"] = "workflow_dispatch".into();
    dispatched["prettyref"] = "master".into();
    t.f.api.add_run("swan-lake", dispatched);
    t.f.api.add_run(
        "swan-lake",
        mr_run(10, "check.yaml", "success", 3, &consumer),
    );
    let why = format!(
        "run the CI of swan-lake#2 again (its green CI ran before swan-lake-common#1 was at {}): \
         close and reopen it",
        &c2[..12]
    );
    let log = stdout(&t.land(&["--dry-run"]));
    assert!(log.contains(&format!("would {why}")), "{log}");
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    let out = t.land(&["--direct"]);
    failed(
        &out,
        5,
        "swan-lake#2 waits for its CI, run again, before the shared MRs merge \
         (re-running its jobs on the forge does not count",
    );
    assert!(out_text(&out).contains(&why), "{}", out_text(&out));
    let pulls = "/api/v1/repos/binarin/swan-lake/pulls/2";
    assert_eq!(
        t.f.api.writes(),
        [
            format!(r#"PATCH {pulls} {{"state":"closed"}}"#),
            format!(r#"PATCH {pulls} {{"state":"open"}}"#),
        ]
    );
    assert_eq!(t.pr("swan-lake", 2)["state"], "open");
    assert!(t.common_unmerged(&c2));

    // The run that the reopening started is newer: common#1 merges,
    // though paths.yaml's run is still older (closing and reopening again
    // would not change that).
    t.f.api.add_run(
        "swan-lake",
        mr_run(11, "check.yaml", "success", 2, &consumer),
    );
    let log = out_text(&t.land(&[]));
    assert!(log.contains("swan-lake-common#1 is merged"), "{log}");
    assert!(!t.common_unmerged(&c2), "{log}");
    let closes =
        t.f.api
            .writes()
            .iter()
            .filter(|w| w.contains(r#"{"state":"closed"}"#))
            .count();
    assert_eq!(closes, 1, "{:?}", t.f.api.writes());
}

/// The gate fails closed: a consumer MR that a failed reopening left
/// closed lets no shared MR merge, but waits for the owner to reopen it.
#[test]
fn land_merges_no_shared_mr_after_a_failed_reopening_of_its_consumer() {
    let t = Change::new("land-gate-reopen");
    t.mirror_at_once();
    let c2 = t.common_head();
    t.f.api.set_status(COMMON, &c2, "success");
    let consumer = t.consumer_head();
    t.f.api.add_run(
        "swan-lake",
        mr_run(5, "check.yaml", "success", 2, &consumer),
    );
    t.f.api
        .add_run(COMMON, mr_run(7, "common.yaml", "success", 1, &c2));
    t.f.api.fail_reopen("swan-lake", 2);

    let out = t.land(&[]);
    failed(
        &out,
        2,
        "swan-lake#2 is now closed: it was closed to run its CI again, and reopening it failed",
    );
    assert_eq!(t.pr("swan-lake", 2)["state"], "closed");
    assert!(t.common_unmerged(&c2));

    for extra in [&[][..], &["--direct"]] {
        let out = t.land(extra);
        failed(
            &out,
            3,
            &format!(
                "swan-lake#2 is closed, so its CI cannot gate swan-lake-common#1 at {}, which \
                 are not merged: reopen it on the forge",
                &c2[..12]
            ),
        );
        assert!(t.common_unmerged(&c2));
    }
}

/// What a followed run tells at once, from any thread (the forge reader's
/// warning that the login was rejected), comes with the run's lines in
/// the log, not on stderr, where the display would redraw over it.
#[test]
fn land_follow_keeps_what_a_run_tells_at_once_in_its_log() {
    let t = Change::new("land-follow-at-once");
    t.f.api.private.lock().unwrap().remove("swan-lake");
    let bad = t.f.login_with("bad-keys.json", "wrong-token", None);
    let c2 = t.common_head();
    t.f.api.set_status(COMMON, &c2, "success");
    t.f.api
        .set_status("swan-lake", &t.consumer_head(), "pending");
    let ws = t.ws.display().to_string();
    let out = t.f.swl_env(
        &t.f.root,
        &[
            "land",
            "--foreground",
            "--workspace",
            &ws,
            "--follow",
            "--interval",
            "1",
            "--timeout",
            "2",
        ],
        &[("SWL_FJ_KEYS", bad.to_str().unwrap())],
    );
    let (log, err) = (out_text(&out), String::from_utf8_lossy(&out.stderr));
    let warning = "swl: warning: fj login rejected: run fj auth login (HTTP 401); reading the \
                   forge anonymously";
    assert!(log.contains(warning), "{log}{err}");
    assert!(!err.contains(warning), "{log}{err}");
    assert!(
        log.contains("swan-lake#2 waits for its CI against"),
        "{log}{err}"
    );
}

/// `repo`'s MR `n` of `branch`, made on the forge from master with one
/// commit of `value`, open; its head.
fn open_mr_on_forge(f: &Forge, repo: &str, n: u64, branch: &str, value: &str) -> String {
    let head = f.commit_on_forge(repo, branch, value);
    f.git(
        &f.forge_repo(repo),
        &["update-ref", &format!("refs/pull/{n}/head"), &head],
    );
    f.api.set_pr(repo, n, "open", branch, &head, None);
    head
}

/// Merges `repo`'s open MR `n` of `branch` at `head` on the forge by
/// fast-forward, as Forgejo does: master at its head, its branch deleted.
fn merge_on_forge(f: &Forge, repo: &str, n: u64, branch: &str, head: &str) {
    let forge = f.forge_repo(repo);
    f.git(&forge, &["update-ref", "refs/heads/master", head]);
    f.git(
        &forge,
        &["update-ref", "-d", &format!("refs/heads/{branch}")],
    );
    f.api.set_pr(
        repo,
        n,
        "merged",
        &format!("refs/pull/{n}/head"),
        head,
        Some(head),
    );
}

/// The row of the checkout `name` in `swl status`'s output, its columns
/// single-spaced.
fn status_row(log: &str, name: &str) -> String {
    log.lines()
        .find(|l| l.starts_with(&format!("{name} ")))
        .unwrap_or_else(|| panic!("no {name} row in\n{log}"))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn land_closes_an_obsolete_consumer_mr_as_landed_and_lands_the_others() {
    let f = Forge::new("land-obsolete");
    f.add_consumer("nixos-config");
    let keys = f.login().display().to_string();
    let login = [("SWL_FJ_KEYS", keys.as_str())];
    for repo in ["swan-lake", "nixos-config"] {
        f.follow_pull_refs(repo);
    }
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0030-obsolete", "swan-lake", "nixos-config"],
    ));
    let ws = work.join("SL-0030-obsolete");
    let ws_s = ws.display().to_string();
    let land = |extra: &[&str]| {
        let mut args = vec![
            "land",
            "--foreground",
            "--workspace",
            &ws_s,
            "--timeout",
            "0",
        ];
        args.extend(extra);
        f.swl_env(&f.root, &args, &login)
    };
    // One change in two consumers, each with its MR.
    let mut heads = Vec::new();
    for (repo, n) in [("swan-lake", 3), ("nixos-config", 4)] {
        let dir = ws.join(repo);
        fs::write(dir.join("value.txt"), format!("{repo}-2")).unwrap();
        f.git(&dir, &["commit", "-qam", &format!("{repo}-2")]);
        f.git(&dir, &["push", "-q", "origin", "sl-0030-obsolete"]);
        let head = f.git(&dir, &["rev-parse", "HEAD"]);
        f.git(
            &f.forge_repo(repo),
            &["update-ref", &format!("refs/pull/{n}/head"), &head],
        );
        f.api
            .set_pr(repo, n, "open", "sl-0030-obsolete", &head, None);
        heads.push(head);
    }
    // swan-lake's change reached master by another commit: swan-lake#3 is
    // obsolete. nixos-config#4 waits for its CI.
    let master = f.commit_on_forge("swan-lake", "master", "swan-lake-2");
    f.api.set_status("nixos-config", &heads[1], "pending");
    failed(
        &land(&[]),
        5,
        "waits for nobody: nixos-config#4 waits for CI, then it merges",
    );
    f.api.set_status("nixos-config", &heads[1], "success");
    assert_eq!(f.api.pr_state("nixos-config", 4), "merged");

    // A dry run says that it would close swan-lake#3, and writes nothing.
    let writes = f.api.writes().len();
    let log = stdout(&land(&["--dry-run"]));
    assert!(
        log.contains(&format!(
            "would close swan-lake#3: its change is in origin/master at {} already (merging it \
             would change nothing), so it counts as landed",
            &master[..12]
        )),
        "{log}"
    );
    assert_eq!(f.api.writes().len(), writes);

    // Closed with a comment that names master's commit; the change has
    // landed.
    let out = land(&["--keep"]);
    let log = out_text(&out);
    assert!(out.status.success(), "{}", text(&out));
    assert!(log.contains("swan-lake#3 is closed, as landed"), "{log}");
    assert!(log.contains("every MR of the change is merged"), "{log}");
    let body = format!(
        "Closed by `swl land`: the change of this merge request is in `master` already, at \
         {master}; merging it would change nothing, so it counts as landed."
    );
    assert_eq!(
        f.api.writes()[writes..],
        [
            format!(
                "POST /api/v1/repos/binarin/swan-lake/issues/3/comments {}",
                serde_json::json!({ "body": body })
            ),
            "PATCH /api/v1/repos/binarin/swan-lake/pulls/3 {\"state\":\"closed\"}".to_string(),
        ]
    );
    // Not swl bump's branch: kept on the forge.
    assert_eq!(
        f.git(
            &f.forge_repo("swan-lake"),
            &["rev-parse", "sl-0030-obsolete"]
        ),
        heads[0]
    );

    // Status and ls show it landed, not to publish.
    let log = stdout(&f.swl_env(&f.root, &["status", "--workspace", &ws_s], &login));
    assert!(
        status_row(&log, "swan-lake").starts_with("swan-lake landed waits: nobody"),
        "{log}"
    );
    let log = stdout(&f.swl_env(&f.root, &["ls"], &login));
    let line = log
        .lines()
        .find(|l| l.starts_with("  SL-0030-obsolete  "))
        .unwrap_or_else(|| panic!("no workspace line in\n{log}"));
    assert!(line.contains("landed"), "{log}");
    assert!(!log.contains("needs publish"), "{log}");

    // With an untracked file, the obsolete checkout is kept, and the
    // workspace with it; the landed one goes.
    let sl = ws.join("swan-lake");
    fs::write(sl.join("notes.txt"), "mine").unwrap();
    let out = land(&[]);
    let log = out_text(&out);
    assert!(out.status.success(), "{}", text(&out));
    assert!(!ws.join("nixos-config").exists(), "{log}");
    assert!(
        log.contains(&format!(
            "keeping {}: uncommitted or untracked files: ?? notes.txt",
            sl.display()
        )),
        "{log}"
    );
    assert!(sl.exists(), "{log}");

    // Clean, its commit on its remote branch: it goes like a landed one,
    // its branch with it, and the workspace.
    fs::remove_file(sl.join("notes.txt")).unwrap();
    let out = land(&[]);
    let log = out_text(&out);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        log.contains(&format!(
            "deleted the branch sl-0030-obsolete of swan-lake (was {}): swan-lake#3",
            &heads[0][..12]
        )),
        "{log}"
    );
    assert!(!ws.exists(), "{log}");
    assert_eq!(f.api.writes().len(), writes + 2, "{:?}", f.api.writes());
}

#[test]
fn land_counts_the_merged_mr_of_a_reused_branch_at_head_as_landed() {
    let f = Forge::new("land-reused-branch");
    let keys = f.login().display().to_string();
    let login = [("SWL_FJ_KEYS", keys.as_str())];
    // As in the user's git config: a fetch drops the tracking branches of
    // the branches that a merge deleted.
    f.git(&f.source("swan-lake"), &["config", "fetch.prune", "true"]);
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    // swan-lake#5 on the branch swl-bump-x, joined; then merged, its branch
    // deleted.
    let branch = "swl-bump-x";
    let first = open_mr_on_forge(&f, "swan-lake", 5, branch, "bump-1");
    let ws = work.join("reused");
    let ws_s = ws.display().to_string();
    stdout(&f.swl_env(
        &work,
        &["start", "--from", "swan-lake#5", "--workspace", &ws_s],
        &login,
    ));
    merge_on_forge(&f, "swan-lake", 5, branch, &first);
    // A later MR of the same branch, merged too: the forge's lookup by
    // branch finds it, not swan-lake#5.
    let second = open_mr_on_forge(&f, "swan-lake", 6, branch, "bump-2");
    merge_on_forge(&f, "swan-lake", 6, branch, &second);

    let log = stdout(&f.swl_env(&f.root, &["status", "--workspace", &ws_s], &login));
    assert!(
        status_row(&log, "swan-lake").starts_with("swan-lake landed waits: nobody"),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "swan-lake#5: merged as {}; {branch} is gone on the remote",
            &first[..12]
        )),
        "{log}"
    );

    let out = f.swl_env(
        &f.root,
        &[
            "land",
            "--foreground",
            "--workspace",
            &ws_s,
            "--timeout",
            "0",
        ],
        &login,
    );
    let log = out_text(&out);
    assert!(out.status.success(), "{}", text(&out));
    assert!(log.contains("every MR of the change is merged"), "{log}");
    assert!(
        !log.contains("no consumer checkout holds a change"),
        "{log}"
    );
    assert!(!ws.exists(), "{log}");
    assert!(f.api.writes().is_empty(), "{:?}", f.api.writes());

    // A new branch at the base, which no push made the head of a merged MR,
    // holds no change still.
    stdout(&f.swl(&work, &["start", "SL-0032-fresh", "swan-lake"]));
    let fresh = work.join("SL-0032-fresh").display().to_string();
    f.git(
        &work.join("SL-0032-fresh/swan-lake"),
        &["reset", "-q", "--hard", &first],
    );
    failed(
        &f.swl_env(
            &f.root,
            &[
                "land",
                "--foreground",
                "--workspace",
                &fresh,
                "--timeout",
                "0",
            ],
            &login,
        ),
        4,
        "no consumer checkout holds a change",
    );
}

#[test]
fn land_from_a_merged_common_mr_while_the_running_experiments_cannot_be_read() {
    let f = Forge::new("land-from-experiments-unread");
    let keys = f.login().display().to_string();
    let login = [("SWL_FJ_KEYS", keys.as_str())];
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let land = |mr: &str| {
        f.swl_env(
            &work,
            &["land", "--foreground", mr, "--timeout", "0"],
            &login,
        )
    };
    // A consumer's experiment start branch whose flake.lock does not parse:
    // the running experiments cannot be read.
    f.commit_file_on_forge(
        "swan-lake",
        "swl-experiment-start-common-next",
        "flake.lock",
        "not a lock",
    );

    // common#7 merged, its branch deleted, promoted: no running experiment
    // (which keeps its branch), so it has landed, not "nothing to join".
    let merged = open_mr_on_forge(&f, COMMON, 7, "sl-0033-merged", "merged-2");
    merge_on_forge(&f, COMMON, 7, "sl-0033-merged", &merged);
    f.git(
        &f.forge_repo(COMMON),
        &["update-ref", "refs/heads/current", &merged],
    );
    let out = land("swan-lake-common#7");
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        out_text(&out).contains(&format!(
            "{} has landed: nothing left to do",
            mention(COMMON, 7)
        )),
        "{}",
        text(&out)
    );

    // common#8 merged, its branch kept: whether it is a running experiment
    // is not known. Nobody's to wait for, and nothing is joined.
    let kept = open_mr_on_forge(&f, COMMON, 8, "sl-0034-kept", "kept-2");
    f.git(
        &f.forge_repo(COMMON),
        &["update-ref", "refs/heads/master", &kept],
    );
    f.api
        .set_pr(COMMON, 8, "merged", "sl-0034-kept", &kept, Some(&kept));
    failed(
        &land("swan-lake-common#8"),
        5,
        "waits for nobody: swan-lake-common#8: its head is in origin/master, but its status is \
         unknown (cannot tell whether it is a running experiment: ",
    );
    assert!(!work.join("sl-0034-kept").exists());
    assert!(f.api.writes().is_empty(), "{:?}", f.api.writes());
}

#[test]
fn land_waits_for_the_owner_when_no_run_reports_a_required_check() {
    let t = Change::new("land-required-check");
    t.mirror_at_once();
    let c2 = t.common_head();
    t.f.api.set_status(COMMON, &c2, "success");
    let refuse = || {
        t.f.api.on_merge(
            COMMON,
            1,
            &[protected("Not all required status checks successful")],
        );
    };
    let why = "HTTP 405: not allowed to merge [reason: Not all required status checks successful]";

    // A run at the head is not finished: its check may come yet.
    t.f.api
        .add_run(COMMON, mr_run(41, "check.yaml", "running", 1, &c2));
    refuse();
    failed(
        &t.land(&[]),
        5,
        &format!(
            "waits for nobody: swan-lake-common#1: a required status check has not passed yet ({why})"
        ),
    );

    // Every run finished, every status green, and the forge does not say
    // which check it requires: for the owner.
    t.f.api.runs.lock().unwrap().get_mut(COMMON).unwrap()[0]["status"] = "success".into();
    refuse();
    failed(
        &t.land(&[]),
        3,
        &format!(
            "waits for the owner: swan-lake-common#1: the forge refuses its merge for required \
             status checks ({why}), but no check of its head {} is pending, so a check that the \
             branch protection of master requires is reported by no run; its merge is scheduled \
             for when its checks succeed; fix the required checks of master's branch \
             protection, then rerun swl land; or, as the owner, swl land --direct pushes it to \
             its base instead",
            &c2[..12]
        ),
    );

    // The branch protection names them: those without a status on the head.
    t.f.api
        .protect_branch(COMMON, "master", &["ci", "check / *"]);
    refuse();
    failed(
        &t.land(&[]),
        3,
        &format!(
            "but no check of its head {} is pending, and no status on it reports \"check / *\", \
             which the branch protection of master requires;",
            &c2[..12]
        ),
    );
    assert!(t.f.api.is_scheduled(COMMON, 1));
    assert_eq!(t.pr(COMMON, 1)["state"], "open");
}

// The lander: `swl land` without `--foreground` queues the changes and
// returns; the lander that it starts lands them. A change queued without
// `--direct` or `--force` rides the merge train (tests/train.rs), this
// change of common and swan-lake too; one queued with `--direct` lands on
// its own, as `swl land --foreground` lands it.

/// A consumer of zwanenzang alone, not of common: no leg of the train but
/// with an MR aboard.
const STANDALONE_FLAKE: &str = r#"{
  inputs.zwanenzang.url = "git+file://@FORGE@/binarin/zwanenzang";
  outputs = { self, zwanenzang }: {
    value = builtins.readFile ./value.txt + "+" + zwanenzang.value;
  };
}
"#;

impl Change {
    /// Another consumer, nixos-config, without common, with an MR of its
    /// own, #3: a change of its `value.txt` on the branch `sl-0030-other`.
    /// Returns its head.
    fn standalone_mr(&self) -> String {
        self.f.add_consumer_with("nixos-config", STANDALONE_FLAKE);
        let seed = self.f.clone_elsewhere("nixos-config", "other-seed");
        self.f.git(&seed, &["checkout", "-qb", "sl-0030-other"]);
        let head = self.commit(&seed, "other-2");
        self.f
            .git(&seed, &["push", "-q", "origin", "sl-0030-other"]);
        let forge = self.f.forge_repo("nixos-config");
        self.f
            .git(&forge, &["update-ref", "refs/pull/3/head", &head]);
        self.f
            .api
            .set_pr("nixos-config", 3, "open", "sl-0030-other", &head, None);
        head
    }

    /// The change as the train takes it: common#1 ready, and every branch
    /// of common mirrored as it is pushed, the train's leg too.
    fn ready_for_the_train(&self) {
        let c2 = self.common_head();
        self.f
            .api
            .set_pr("swan-lake-common", 1, "open", "sl-0020-land", &c2, None);
        self.f.hook(
            "swan-lake-common",
            "post-update",
            &format!(
                "#!/bin/sh\ngit push -q --force {} 'refs/heads/*:refs/heads/*'\n",
                self.mirror.display()
            ),
        );
    }

    /// The train in the lander's queue.
    fn train(&self) -> serde_json::Value {
        self.lander_queue()["train"].clone()
    }

    /// Waits until each leg of the train that needs CI is pushed, with the
    /// entry `name` aboard; then sets their CI green. The train.
    fn green_train(&self, name: &str) -> serde_json::Value {
        self.wait_until("the train", || {
            let train = self.train();
            let legs = train["legs"].as_array().cloned().unwrap_or_default();
            train["changes"].as_array().is_some_and(|cs| {
                cs.iter()
                    .any(|c| c.as_array().is_some_and(|c| c.iter().any(|n| n == name)))
            }) && !legs.is_empty()
                && legs.iter().all(|l| match l["ci"].as_str() {
                    Some("pending") if l["rider_ci"] == true => true,
                    Some("pending") => {
                        let repo = l["repo"].as_str().unwrap();
                        let branch = format!("swl-train/{repo}");
                        self.f
                            .git(&self.f.forge_repo(repo), &["rev-parse", &branch])
                            == l["head"].as_str().unwrap()
                    }
                    Some("unbuilt") | None => false,
                    _ => true,
                })
        });
        let train = self.train();
        for leg in train["legs"].as_array().unwrap() {
            if leg["ci"] == "pending" {
                // A leg with `rider_ci` takes its lone MR's own CI.
                let head = match leg["rider_ci"] == true {
                    true => &leg["riders"][0]["head"],
                    false => &leg["head"],
                };
                let (repo, head) = (leg["repo"].as_str().unwrap(), head.as_str().unwrap());
                self.f.api.set_status(repo, head, "success");
            }
        }
        train
    }

    /// The head of the leg of `repo` of `train`.
    fn leg_head(train: &serde_json::Value, repo: &str) -> String {
        train["legs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["repo"] == repo)
            .and_then(|l| l["head"].as_str())
            .unwrap()
            .to_string()
    }

    /// `swl land` for the lander, in the umbrella, with fj's login.
    fn queue(&self, args: &[&str]) -> Output {
        let args = [&["land"], args].concat();
        self.f
            .swl_env(&self.f.root, &args, &[("SWL_FJ_KEYS", &self.keys)])
    }

    /// The lander's logs, oldest first.
    fn lander_log(&self) -> String {
        let dir = self.f.root.join(".swl-lander/log");
        let mut files: Vec<PathBuf> = fs::read_dir(dir)
            .map(|rd| rd.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default();
        files.sort();
        files
            .iter()
            .map(|f| fs::read_to_string(f).unwrap_or_default())
            .collect()
    }

    /// The lander's queue file.
    fn lander_queue(&self) -> serde_json::Value {
        fs::read_to_string(self.f.root.join(".swl-lander/queue.json"))
            .map(|t| serde_json::from_str(&t).unwrap())
            .unwrap_or_default()
    }

    /// How the entry `name` stands in the lander's queue (`queued`,
    /// `waiting`, `stopped`, …); `None` when it is not in the queue.
    fn entry_state(&self, name: &str) -> Option<String> {
        let queue = self.lander_queue();
        let entries = queue["entries"].as_array()?;
        entries
            .iter()
            .find(|e| e["name"] == name)
            .map(|e| e["state"]["kind"].as_str().unwrap().to_string())
    }

    /// Waits up to two minutes for `cond`; else fails with the lander's
    /// log and queue.
    fn wait_until(&self, what: &str, cond: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !cond() {
            assert!(
                std::time::Instant::now() < deadline,
                "no {what} in time; the lander's log:\n{}\nits queue:\n{}",
                self.lander_log(),
                self.lander_queue()
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

#[test]
fn lander_lands_what_is_queued_while_it_runs_and_notifies_when_the_queue_drains() {
    let t = Change::new("lander");
    t.ready_for_the_train();
    let other = t.standalone_mr();
    // Queued, it returns at once; the lander starts.
    let said = stdout(&t.queue(&["SL-0020-land"]));
    assert_eq!(
        said,
        "swl land: SL-0020-land: queued\nswl land: started the lander; swl land --follow shows \
         the queue, swl ls lists it",
    );
    t.wait_until("SL-0020-land in its train", || {
        t.entry_state("SL-0020-land").as_deref() == Some("in-train")
    });
    // Another change joins the queue meanwhile: it waits for the next train.
    let said = stdout(&t.queue(&["nixos-config#3"]));
    assert_eq!(
        said,
        "swl land: nixos-config#3: queued\nswl land: the lander takes it up; swl land --follow \
         shows the queue, swl ls lists it",
    );
    let ls = stdout(&t.f.swl(&t.f.root, &["ls", "--local"]));
    let queue = ls.split_once("the lander's queue:\n").unwrap().1;
    let rows: Vec<String> = queue
        .lines()
        .map(|l| l.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .collect();
    assert!(rows[0].starts_with("SL-0020-land swan-lake "), "{ls}");
    // The common MR that its swl.toml names, right after it.
    assert!(
        rows[1].starts_with("swan-lake-common#1 swan-lake in"),
        "{ls}"
    );
    assert!(ls.contains(" with SL-0020-land (its swl.toml)\n"), "{ls}");
    assert!(rows[2].starts_with("nixos-config#3 nixos-config "), "{ls}");
    assert!(ls.contains("for the train after train 1"), "{ls}");
    // Queued again while live: nothing changes.
    let said = stdout(&t.queue(&["nixos-config#3"]));
    assert!(
        said.starts_with("swl land: nixos-config#3: already queued ("),
        "{said}"
    );
    // CI turns green: the change lands, then nixos-config#3 in the next
    // train, and the queue drains; no bump follows.
    let follow =
        t.f.swl_spawn(&t.f.root, &["land", "-f"], &[("SWL_FJ_KEYS", &t.keys)]);
    let first = t.green_train("SL-0020-land");
    let second = t.green_train("nixos-config#3");
    let out = follow.wait_with_output().unwrap();
    let followed = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{followed}{}", text(&out));
    assert!(
        followed.starts_with(
            "swl land: following the lander's queue (Ctrl-C ends the view, not the landings)\n"
        ),
        "{followed}"
    );
    let summary: Vec<String> = followed
        .rsplit_once("swl land: the lander's queue has no work:\n")
        .unwrap()
        .1
        .lines()
        .map(|l| l.split_whitespace().take(2).collect::<Vec<_>>().join(" "))
        .collect();
    for row in ["SL-0020-land landed", "nixos-config#3 landed"] {
        assert!(
            summary.contains(&row.to_string()),
            "{row:?} in {followed}\n{}",
            t.lander_log()
        );
    }
    assert!(!summary.iter().any(|r| r.starts_with("bump")), "{followed}");
    // Each MR as a merge commit of its train.
    let forge_consumer = t.f.forge_repo("swan-lake");
    let landing = t.f.git(&forge_consumer, &["rev-parse", "refs/pull/2/head"]);
    let head = Change::leg_head(&first, "swan-lake");
    assert_eq!(t.f.git(&forge_consumer, &["rev-parse", "master"]), head);
    assert_eq!(
        t.f.git(&forge_consumer, &["rev-parse", "master^^2"]),
        landing
    );
    let forge_other = t.f.forge_repo("nixos-config");
    let train = Change::leg_head(&second, "nixos-config");
    assert_eq!(t.f.git(&forge_other, &["rev-parse", "master"]), train);
    assert_eq!(t.f.git(&forge_other, &["rev-parse", "master^2"]), other);
    assert!(!t.ws.exists());
    t.wait_until("the drained queue's notification", || {
        t.f.notifications()
            .contains("swl land: the queue is drained | everything queued has landed\n")
    });
    // The log: an entry's lines alone with it.
    let log = stdout(&t.queue(&["--log", "nixos-config#3"]));
    assert!(
        log.lines().all(|l| l.contains(" [nixos-config#3] ")),
        "{log}"
    );
    assert!(
        log.ends_with("[nixos-config#3] left the queue: landed"),
        "{log}"
    );
    let log = stdout(&t.queue(&["--log"]));
    assert!(log.contains(" [lander] started: swl "), "{log}");
    assert!(log.contains(" [SL-0020-land] "), "{log}");
    // Nothing left: ls shows no queue.
    let ls = stdout(&t.f.swl(&t.f.root, &["ls", "--local"]));
    assert!(!ls.contains("the lander's queue"), "{ls}");
}

#[test]
fn lander_parks_a_stop_until_it_is_queued_again_and_notifies_it() {
    let t = Change::new("lander-stop");
    // common#1 is a draft without a WIP: title: the change is left out of
    // the train.
    t.f.api.set_pr_title("swan-lake-common", 1, "t");
    stdout(&t.queue(&["swan-lake#2"]));
    t.wait_until("swan-lake#2 stopped", || {
        t.entry_state("swan-lake#2").as_deref() == Some("stopped")
    });
    t.wait_until("the stop's notification", || {
        t.f.notifications().contains(
            "swl land: swan-lake#2 stopped (anyone) | swan-lake-common#1 is a draft: mark it \
             ready, then swl land it again",
        )
    });
    let ls = stdout(&t.f.swl(&t.f.root, &["ls", "--local"]));
    assert!(
        ls.contains("swan-lake#2         stopped (anyone)  "),
        "{ls}"
    );
    assert!(ls.contains(" ago: swan-lake-common#1 is a draft"), "{ls}");
    // Parked: the lander does not run it again by itself, and following
    // the queue ends at once, with the stop's exit status; the stop is from
    // before following began, which says how long ago.
    let left_out = || t.lander_log().matches("left out of the train").count();
    let before = left_out();
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(left_out(), before);
    let out = t.queue(&["--follow"]);
    assert_eq!(out.status.code(), Some(4), "{}", text(&out));
    let followed = String::from_utf8_lossy(&out.stdout);
    let row = followed
        .lines()
        .find(|l| l.contains("swan-lake#2") && l.contains("is a draft"))
        .unwrap_or_default();
    assert!(
        row.contains("  parked ") && row.contains("s ago: swan-lake-common#1 is a draft"),
        "{followed}"
    );
    // Dropping what is not queued fails; queued again and followed, it
    // lands.
    failed(
        &t.queue(&["--drop", "swan-lake#9"]),
        2,
        "not in the lander's queue: swan-lake#9 (swl ls lists it)",
    );
    t.ready_for_the_train();
    let follow = t.f.swl_spawn(
        &t.f.root,
        &["land", "swan-lake#2", "-f"],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    let train = t.green_train("swan-lake#2");
    let out = follow.wait_with_output().unwrap();
    let said = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{said}{}", text(&out));
    assert!(
        said.starts_with("swl land: swan-lake#2: queued again (it was stopped (anyone): "),
        "{said}"
    );
    assert!(
        said.contains("\nswl land: following the lander's queue (Ctrl-C ends the view, "),
        "{said}"
    );
    let forge_consumer = t.f.forge_repo("swan-lake");
    assert_eq!(
        t.f.git(&forge_consumer, &["rev-parse", "master"]),
        Change::leg_head(&train, "swan-lake")
    );
}

#[test]
fn lander_started_from_a_workspace_dev_shell_has_neither_its_wrappers_nor_its_markers() {
    let t = Change::new("lander-clean-env");
    t.ready_for_the_train();
    let wrappers = t.ws.join(".swl/bin");
    let fakebin = t.f.root.join("fakebin");
    let path = format!(
        "{}:{}:{}",
        wrappers.display(),
        fakebin.display(),
        t.f.base_path
    );
    let consumer = t.consumer.display().to_string();
    stdout(&t.f.swl_env(
        &t.consumer,
        &["land"],
        &[
            ("SWL_FJ_KEYS", &t.keys),
            ("PATH", &path),
            ("DIRENV_DIR", &format!("-{consumer}")),
            ("DIRENV_FILE", &format!("{consumer}/.envrc")),
            ("IN_NIX_SHELL", "impure"),
            ("SWAN_LAKE_OVERRIDES", "lib←swan-lake-common@lib"),
        ],
    ));
    t.wait_until("the lander", || t.f.lander_pid().is_some());
    let pid = t.f.lander_pid().unwrap();
    let environ = fs::read(format!("/proc/{pid}/environ")).unwrap();
    let vars: Vec<String> = environ
        .split(|&b| b == 0)
        .map(|v| String::from_utf8_lossy(v).into_owned())
        .collect();
    let lander_path = vars.iter().find_map(|v| v.strip_prefix("PATH=")).unwrap();
    assert_eq!(
        lander_path,
        format!("{}:{}", fakebin.display(), t.f.base_path)
    );
    for var in [
        "DIRENV_DIR=",
        "DIRENV_FILE=",
        "IN_NIX_SHELL=",
        "SWAN_LAKE_OVERRIDES=",
    ] {
        assert!(!vars.iter().any(|v| v.starts_with(var)), "{vars:?}");
    }
    assert!(
        vars.iter().any(|v| v.starts_with("SWL_FJ_KEYS=")),
        "{vars:?}"
    );
    t.wait_until("SL-0020-land in its train", || {
        t.entry_state("SL-0020-land").as_deref() == Some("in-train")
    });
}

#[test]
fn lander_resumes_after_a_kill_restarts_for_another_swl_and_holds_the_repos() {
    let t = Change::new("lander-restart");
    t.mirror_at_once();
    t.ready_for_the_train();
    let c2 = t.common_head();
    t.f.api.set_status("swan-lake-common", &c2, "success");
    stdout(&t.queue(&["SL-0020-land", "--keep"]));
    t.wait_until("SL-0020-land in its train", || {
        t.entry_state("SL-0020-land").as_deref() == Some("in-train")
    });
    let first = t.f.lander_pid().unwrap();
    // A run in-process meets the lander's lock on the repos.
    failed(
        &t.land(&[]),
        2,
        &format!("is being landed or bumped by pid {first} (the lander, pid {first})"),
    );
    // Killed, the lander is started by the next swl command, and goes on.
    t.f.kill_lander();
    stdout(&t.f.swl_env(&t.f.root, &["ls", "--local"], &[("SWL_FJ_KEYS", &t.keys)]));
    t.wait_until("a new lander", || {
        t.f.lander_pid().is_some_and(|p| p != first)
    });
    let second = t.f.lander_pid().unwrap();
    t.wait_until("the second lander's train", || {
        t.lander_log().matches("[lander] started: ").count() == 2
            && t.entry_state("SL-0020-land").as_deref() == Some("in-train")
            && t.train()["builds"] == 1
    });
    // Another swl that queues: the lander ends, and that swl takes over.
    let copy = t.f.root.join("swl-copy");
    fs::copy(env!("CARGO_BIN_EXE_swl"), &copy).unwrap();
    let out = t.f.swl_exe_env(
        &copy,
        &t.f.root,
        &["land", "SL-0020-land", "--direct"],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    let said = stdout(&out);
    assert!(
        said.starts_with(
            "swl land: SL-0020-land: already queued; --direct --keep from its next run"
        ),
        "{said}"
    );
    assert!(
        said.contains("swl land: the lander ran swl (unknown) at "),
        "{said}"
    );
    t.wait_until("the copy as the lander", || {
        t.f.lander_pid().is_some_and(|p| p != second)
            && t.lander_log()
                .contains(&format!("started: swl (unknown) at {}", copy.display()))
    });
    // With --direct, it cancels its train and lands at once on its own.
    let out = t.f.swl_exe_env(
        &copy,
        &t.f.root,
        &["land", "--follow"],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out),
        t.lander_log()
    );
    assert!(
        t.lander_log()
            .contains("train 1 is cancelled for SL-0020-land, which lands on its own first\n"),
        "{}",
        t.lander_log()
    );
    assert!(t.ws.exists(), "--keep kept it");
    let forge_consumer = t.f.forge_repo("swan-lake");
    assert_eq!(
        t.f.git(&forge_consumer, &["rev-parse", "master"]),
        t.f.git(&forge_consumer, &["rev-parse", "refs/pull/2/head"])
    );
}

#[test]
fn lander_refuses_a_bare_land_outside_a_workspace_and_a_target_that_holds_no_change() {
    let t = Change::new("lander-no-workspace");
    // The umbrella, its views (checkouts of master), and a view itself,
    // which looks like a legacy workspace's checkout.
    let view = t.f.add_view("swan-lake");
    let umbrella = view.parent().unwrap().to_path_buf();
    for dir in [&t.f.root, &umbrella, &view] {
        failed(
            &t.f.swl_env(dir, &["land"], &[("SWL_FJ_KEYS", &t.keys)]),
            2,
            "not in a workspace: give the workspace or MR to land",
        );
    }
    // A target that is no workspace.
    let out = t.queue(&["./umbrella"]);
    failed(&out, 2, "is not a workspace (none in ");
    // A workspace whose consumer checkouts hold no change: one detached,
    // another on its base.
    t.f.add_consumer("nixos-config");
    stdout(&t.f.swl(
        &t.f.root.join("work"),
        &["start", "SL-0020-land", "nixos-config"],
    ));
    let other = t.ws.join("nixos-config");
    t.f.git(&other, &["checkout", "-q", "-B", "master", "origin/master"]);
    t.f.git(&t.consumer, &["checkout", "-q", "--detach"]);
    failed(
        &t.queue(&["SL-0020-land"]),
        2,
        "no consumer checkout holds a change (nixos-config: on its base branch master; \
         swan-lake: detached): nothing to land; nothing was queued",
    );
    assert_eq!(t.lander_queue(), serde_json::Value::Null);
    assert_eq!(t.f.lander_pid(), None);
    // One on its change branch again: it queues, the other on its base.
    t.f.git(&t.consumer, &["checkout", "-q", "sl-0020-land"]);
    let said = stdout(&t.f.swl_env(&t.consumer, &["land"], &[("SWL_FJ_KEYS", &t.keys)]));
    assert!(
        said.starts_with("swl land: SL-0020-land: queued\n"),
        "{said}"
    );
}

#[test]
fn lander_refuses_what_is_for_foreground_and_queues_nothing_without_a_login() {
    let t = Change::new("lander-refusals");
    for (args, refusal) in [
        (
            &["SL-0020-land", "--timeout", "5"][..],
            "--timeout 5 is for --foreground: the lander follows each change until it lands or \
             stops",
        ),
        (
            &["SL-0020-land", "--interval", "3"],
            "--interval 3 is for --foreground",
        ),
        (
            &["--all", "--dry-run", "--follow"],
            "--follow with --all --dry-run: a dry run queues nothing to follow",
        ),
        (
            &["SL-0020-land", "--workspace", "SL-0020-land"],
            "--workspace and --from name one change",
        ),
        (&["--drop"], "--drop: name the entries to drop"),
        (&["SL-0099-typo"], "no workspace SL-0099-typo"),
    ] {
        failed(&t.queue(args), 2, refusal);
    }
    failed(
        &t.f.swl_env(
            &t.f.root,
            &["land", "SL-0020-land"],
            &[("SWL_FJ_KEYS", &t.keys), ("XDG_RUNTIME_DIR", "")],
        ),
        2,
        "XDG_RUNTIME_DIR is not set: the lander's socket lives there (swl land --foreground \
         lands without the lander)",
    );
    let out = t.f.swl(&t.f.root, &["land", "SL-0020-land"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let said = stdout(&t.queue(&["--log"]));
    assert!(
        said.starts_with("swl land: the lander has no log in "),
        "{said}"
    );
    assert_eq!(t.lander_queue(), serde_json::Value::Null);
    assert_eq!(t.f.lander_pid(), None);
}

#[test]
fn a_lander_that_cannot_start_is_reported_and_not_started_again_at_once() {
    let t = Change::new("lander-start-failed");
    stdout(&t.queue(&["SL-0020-land"]));
    t.wait_until("a lander", || t.f.lander_pid().is_some());
    t.f.kill_lander();
    let logs = || {
        fs::read_dir(t.f.root.join(".swl-lander/log"))
            .unwrap()
            .count()
    };
    assert_eq!(logs(), 1);
    // The queue has work and no lander runs: ls, without fj's login,
    // starts one, which gives up at once; ls says why.
    let reason = "swl writes to the forge with fj's login, and there is none for ";
    let out = t.f.swl(&t.f.root, &["ls", "--local"]);
    let warning = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        warning.contains("the lander's queue has work, but the lander did not start: ")
            && warning.contains(reason),
        "{warning}"
    );
    let ls = stdout(&out);
    assert!(
        ls.contains("\n  the lander did not start at ") && ls.contains(reason),
        "{ls}"
    );
    assert_eq!(logs(), 2);
    // The next command starts none, and says why.
    let out = t.f.swl(&t.f.root, &["ls", "--local"]);
    let warning = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        warning.contains("the lander's queue has work, but the lander did not start at ")
            && warning.contains(reason)
            && warning.contains("swl tries again from "),
        "{warning}"
    );
    assert_eq!(logs(), 2);
    assert_eq!(t.f.lander_pid(), None);
    // swl land with fj's login starts one at once, which forgets the
    // failed start.
    let said = stdout(&t.queue(&["SL-0020-land"]));
    assert!(said.contains("swl land: started the lander; "), "{said}");
    assert!(!t.f.root.join(".swl-lander/start-failed").exists());
    let ls = stdout(&t.f.swl(&t.f.root, &["ls", "--local"]));
    assert!(!ls.contains("did not start"), "{ls}");
}

#[test]
fn lander_queue_of_a_newer_swl_says_to_update_and_is_left_as_it_is() {
    let t = Change::new("lander-newer-queue");
    // A queue that a newer swl wrote, in a format this one does not know.
    let dir = t.f.root.join(".swl-lander");
    fs::create_dir_all(&dir).unwrap();
    let newer = r#"{
  "format": 999,
  "entries": [{"name": "swan-lake#2", "state": {"kind": "boarding-soon"}}]
}
"#;
    fs::write(dir.join("queue.json"), newer).unwrap();
    let update = "the lander queue is from a newer swl (format 999): update swl";
    for args in [
        &["SL-0020-land"][..],
        &["--drop", "swan-lake#2"],
        &["--follow"],
        &["--bump"],
    ] {
        let out = t.queue(args);
        failed(&out, 2, &format!("swl: {update}\n"));
        assert!(
            !text(&out).contains("reading the lander's queue"),
            "{}",
            text(&out)
        );
    }
    // swl ls says it in place of the queue, and starts no lander.
    let ls = stdout(&t.f.swl_env(&t.f.root, &["ls", "--local"], &[("SWL_FJ_KEYS", &t.keys)]));
    assert!(
        ls.contains(&format!("the lander's queue: {update}")),
        "{ls}"
    );
    assert_eq!(t.f.lander_pid(), None);
    // A lander of this swl leaves it be, does no work and exits when idle,
    // without an error.
    let log = dir.join("log/newer.log");
    let out = t.f.swl_env(
        &t.f.root,
        &["lander-daemon", "--log-file", log.to_str().unwrap()],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    let said = fs::read_to_string(&log).unwrap();
    assert_eq!(out.status.code(), Some(0), "{}{said}", text(&out));
    assert!(
        said.contains(&format!(
            "[lander] {update}; this lander waits for that swl to restart it"
        )),
        "{said}"
    );
    assert!(
        said.contains(&format!(
            "[lander] exits: no work it can read for 5s: {update}"
        )),
        "{said}"
    );
    assert_eq!(fs::read_to_string(dir.join("queue.json")).unwrap(), newer);
}
