//! `swl bump` on a disposable forge, over reruns: common's inputs moved
//! forward (and one that is not left), pushed to master, promoted, and a bump
//! MR per consumer opened and merged; the owner-only pushes refused, master's
//! unpromoted commits that are not bump's, and a bump branch with foreign
//! commits; the bump branch rebuilt on a stale base; `--dry-run`, `--check`
//! and the no-op rerun; refs with a slash and revs pinned in flake.nix; a
//! branch that moves between bump's read and its push; consumers that
//! disagree on the promotion branch; a lagging mirror; a bump branch not
//! needed any more, closed and deleted; an obsolete bump MR in `status` and
//! `land`, rebuilt when common moves first; a consumer started over when its
//! base moves before the push; the open MRs whose base lock moved, listed
//! with how to refresh them; the leftover CI runs of landed bump MRs
//! cancelled; a running experiment levelled (master merged into its branch
//! through a flake.lock conflict, its `swan-lake-next` input moved, its
//! consumer input moved in the bump MR, a bump of common-next alone that
//! `swl check` accepts), one whose merge conflicts stopped alone, one whose
//! branch moved before the push, one that master has fast-forwarded, a
//! rewritten one stopped, an input master left behind kept at the branch's
//! rev, and the idle slot moved with common.
//!
//! Ported from scripts/test-relock-chain.py: its first run (each pin
//! relocked, committed, pushed and promoted) is `bump_runs_to_the_end_over_reruns`,
//! which ends in its clean no-op rerun. Its dirty checkout that aborts has no
//! counterpart: bump never works in a checkout, only in scratch worktrees of
//! the sources at the forge's heads; what it refuses instead is foreign work
//! on what it would push (`bump_stops_for_what_is_not_its_own`).

mod support;

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Output};

use support::{Forge, MergeReply, failed, mention, mr_run, stdout, text};

/// A pre-receive hook that refuses pushes to `@BRANCH@`, as a protected
/// branch does for an agent.
const PROTECT: &str = r#"#!/bin/sh
while read old new ref; do
  if [ "$ref" = refs/heads/@BRANCH@ ]; then
    echo "@BRANCH@ is protected" >&2
    exit 1
  fi
done
"#;

const COMMON: &str = "swan-lake-common";
const BRANCH: &str = "swl-bump-common";
const CONSUMERS: [&str; 2] = ["nixos-config", "swan-lake"];

struct Bump {
    f: Forge,
    keys: String,
}

fn short(rev: &str) -> &str {
    &rev[..12]
}

fn out_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

impl Bump {
    /// The forge with common (master = current), zwanenzang, and two
    /// private consumers locked to common's `current`, whose pull refs
    /// follow their branches.
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        f.add_consumer("nixos-config");
        for c in CONSUMERS {
            f.api.make_private(c);
            f.follow_pull_refs(c);
        }
        // The sources' hooks are for their checkouts: bump's commits in
        // scratch worktrees skip them.
        for repo in [COMMON, "nixos-config", "swan-lake"] {
            let hook = f.source(repo).join("hooks/pre-commit");
            fs::create_dir_all(hook.parent().unwrap()).unwrap();
            fs::write(&hook, "#!/bin/sh\necho no hooks here >&2\nexit 1\n").unwrap();
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let keys = f.login().display().to_string();
        Self { f, keys }
    }

    fn bump(&self, extra: &[&str]) -> Output {
        self.bump_env(extra, &[])
    }

    fn bump_env(&self, extra: &[&str], env: &[(&str, &str)]) -> Output {
        let mut args = vec!["bump", "--timeout", "0", "--interval", "1"];
        args.extend(extra);
        let mut env = env.to_vec();
        env.extend([
            ("SWL_FJ_KEYS", self.keys.as_str()),
            ("SWL_ALLOW_FILE_URLS", "1"),
        ]);
        let out = self.f.swl_env(&self.f.root, &args, &env);
        assert!(!text(&out).contains(support::TOKEN), "{}", text(&out));
        out
    }

    /// Runs swl with `args` in the root, with the login, until it says that
    /// both consumers' bump MRs wait for CI; then turns their CI green and
    /// waits for the run to end. Its output, and its stdout as it came.
    ///
    /// Their CI turns green only once the run has said so: between
    /// scheduling a merge and saying that it waits, swl reads the MR's CI
    /// again, and on green merges it at once instead.
    fn follow_until_the_bump_mrs_wait(&self, args: &[&str]) -> (Output, String) {
        let mut child = self.f.swl_spawn(
            &self.f.root,
            args,
            &[
                ("SWL_FJ_KEYS", self.keys.as_str()),
                ("SWL_ALLOW_FILE_URLS", "1"),
            ],
        );
        // Its stdout as it comes, read on a thread.
        let stdout_so_far = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let reader = {
            let stdout_so_far = stdout_so_far.clone();
            let mut pipe = std::io::BufReader::new(child.stdout.take().unwrap());
            std::thread::spawn(move || {
                let mut line = String::new();
                while std::io::BufRead::read_line(&mut pipe, &mut line).unwrap() > 0 {
                    stdout_so_far.lock().unwrap().push_str(&line);
                    line.clear();
                }
            })
        };
        let waits = |log: &str| {
            CONSUMERS.iter().all(|c| {
                log.lines().any(|l| {
                    l.contains(&format!(" {c}#")) && l.contains(" waits for CI, then it merges")
                })
            })
        };
        // Past the run's own --timeout, which ends a slow run first: this
        // only stops a hung one.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(130);
        while !waits(&stdout_so_far.lock().unwrap()) {
            assert!(
                child.try_wait().unwrap().is_none(),
                "swl ended early:\n{}",
                stdout_so_far.lock().unwrap()
            );
            assert!(
                std::time::Instant::now() < deadline,
                "no bump MRs waiting in time:\n{}",
                stdout_so_far.lock().unwrap()
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        for c in CONSUMERS {
            let tip = self.rev(c, BRANCH);
            self.f.api.set_status(c, &tip, "success");
        }
        let out = child.wait_with_output().unwrap();
        reader.join().unwrap();
        let log = stdout_so_far.lock().unwrap().clone();
        (out, log)
    }

    fn rev(&self, repo: &str, refname: &str) -> String {
        self.f
            .git(&self.f.forge_repo(repo), &["rev-parse", refname])
    }

    /// The rev that `repo`'s lock at `rev` locks the root input `input` at.
    fn locked(&self, repo: &str, rev: &str, input: &str) -> String {
        let text = self.f.git(
            &self.f.forge_repo(repo),
            &["show", &format!("{rev}:flake.lock")],
        );
        let lock: serde_json::Value = serde_json::from_str(&text).unwrap();
        let key = lock["nodes"]["root"]["inputs"][input].as_str().unwrap();
        lock["nodes"][key]["locked"]["rev"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn protect(&self, repo: &str, branch: Option<&str>) {
        let hook = branch.map(|b| PROTECT.replace("@BRANCH@", b));
        self.f.hook_opt(repo, "pre-receive", hook.as_deref());
    }

    /// Every ref of the forge repos.
    fn forge_refs(&self) -> String {
        ["zwanenzang", COMMON, "nixos-config", "swan-lake"]
            .iter()
            .map(|r| self.f.git(&self.f.forge_repo(r), &["for-each-ref"]))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// No scratch worktree is left in any source.
    fn no_worktrees_left(&self) {
        for repo in [COMMON, "nixos-config", "swan-lake"] {
            let list = self
                .f
                .git(&self.f.source(repo), &["worktree", "list", "--porcelain"]);
            assert_eq!(list.matches("worktree ").count(), 1, "{repo}: {list}");
        }
    }

    /// The source of common, as the owner's commands name it.
    fn common_source(&self) -> String {
        self.f.source(COMMON).display().to_string()
    }

    /// A clone of `repo`'s forge repo at `branch`.
    fn clone_at(&self, repo: &str, branch: &str, name: &str) -> PathBuf {
        let dir = self.f.clone_elsewhere(repo, name);
        self.f.git(&dir, &["checkout", "-q", branch]);
        dir
    }
}

#[test]
fn bump_runs_to_the_end_over_reruns() {
    let t = Bump::new("bump");
    let common = t.f.forge_repo(COMMON);
    let c1 = t.rev(COMMON, "master");
    let z1 = t.locked(COMMON, &c1, "zwanenzang");

    // Nothing has moved: nothing to bump, nothing written.
    let log = stdout(&t.bump(&[]));
    assert!(
        log.contains("swl bump: common\n├─ up to date: zwanenzang\n"),
        "{log}"
    );
    assert!(log.contains("swl bump: nothing to bump"), "{log}");
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());

    // zwanenzang moves on. A dry run plans, and writes nothing.
    let z2 = t.f.commit_on_forge("zwanenzang", "master", "z2");
    let refs = t.forge_refs();
    let log = stdout(&t.bump(&["--dry-run"]));
    for want in [
        format!(
            "swl bump: common\n├─ zwanenzang {} -> {} (the default branch)",
            short(&z1),
            short(&z2)
        ),
        format!(
            "├─ would relock zwanenzang on master at {} commit \"swl: bump zwanenzang\" and \
             push it to origin's master (fast-forward)",
            short(&c1)
        ),
        "└─ dry run, nothing was written; then: promote current, wait for its declared source; \
         then the bump MRs of nixos-config, swan-lake"
            .to_string(),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    assert_eq!(t.forge_refs(), refs);
    assert!(t.f.api.writes().is_empty());
    t.no_worktrees_left();

    // Master is the owner's: the bump waits for them, with the command.
    t.protect(COMMON, Some("master"));
    let out = t.bump(&[]);
    failed(
        &out,
        3,
        &format!(
            "└─ waits for the owner: push common's bump to master: rerun swl bump as the \
             owner, or git -C {} push origin ",
            t.common_source()
        ),
    );
    failed(
        &out,
        3,
        "(the push was refused: remote: master is protected",
    );
    assert_eq!(t.forge_refs(), refs);
    t.no_worktrees_left();

    // Master may be pushed, the promotion branch not: master has the bump.
    t.protect(COMMON, Some("current"));
    let out = t.bump(&[]);
    let bumped = t.rev(COMMON, "master");
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: promote: git -C {} push origin {bumped}:refs/heads/current (the \
             push was refused: remote: current is protected",
            t.common_source()
        ),
    );
    assert!(out_text(&out).contains(&format!(
        "├─ pushed {} to master: swl: bump zwanenzang",
        short(&bumped)
    )));
    assert_eq!(t.rev(COMMON, "master^"), c1);
    assert_eq!(t.locked(COMMON, &bumped, "zwanenzang"), z2);
    assert_eq!(t.rev(COMMON, "current"), c1);
    let files = t.f.git(&common, &["diff", "--name-only", &c1, &bumped]);
    assert_eq!(files, "flake.lock");
    // A rerun promotes that bump; it makes no second one.
    let out = t.bump(&[]);
    failed(&out, 3, "promote: git -C");
    assert!(
        out_text(&out).contains("has swl bump's commit, not promoted to current yet"),
        "{}",
        text(&out)
    );
    assert_eq!(t.rev(COMMON, "master"), bumped);

    // Promoted; each consumer gets a bump MR, whose merge waits for CI.
    t.protect(COMMON, None);
    let out = t.bump(&[]);
    failed(
        &out,
        5,
        "swl bump: swan-lake\n├─ push swan-lake's bump of lib to ",
    );
    failed(
        &out,
        5,
        "└─ waits for nobody: swan-lake#1 waits for CI, then it merges",
    );
    failed(&out, 5, "nixos-config#1 waits for CI, then it merges");
    assert_eq!(t.rev(COMMON, "current"), bumped);
    for c in CONSUMERS {
        let tip = t.rev(c, BRANCH);
        assert_eq!(t.rev(c, &format!("{BRANCH}^")), t.rev(c, "master"));
        assert_eq!(t.locked(c, &tip, "lib"), bumped);
        assert_eq!(
            t.f.git(&t.f.forge_repo(c), &["log", "-1", "--format=%s", BRANCH]),
            format!("swl: bump common to {}", short(&bumped))
        );
        assert_eq!(t.rev(c, "refs/pull/1/head"), tip);
        assert!(t.f.api.is_scheduled(c, 1));
    }
    let writes = t.f.api.writes();
    let opened: Vec<&String> = writes.iter().filter(|w| w.contains("/pulls {")).collect();
    assert_eq!(opened.len(), 2, "{writes:?}");
    let post: serde_json::Value = serde_json::from_str(
        opened[1]
            .strip_prefix("POST /api/v1/repos/binarin/swan-lake/pulls ")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(post["head"], BRANCH);
    assert_eq!(post["base"], "master");
    assert_eq!(
        post["title"],
        format!("swl: bump common to {}", short(&bumped))
    );
    t.no_worktrees_left();

    // The MR's swl check accepts the bump: a forward move of lib.
    let mr = t.clone_at("swan-lake", BRANCH, "check-swan-lake");
    let out = t.f.swl_env(
        &mr,
        &["check", "--event", "mr", "--base", "origin/master"],
        &[("SWL_ALLOW_FILE_URLS", "1")],
    );
    let log = stdout(&out);
    assert!(log.contains("lib: forward move"), "{log}");
    assert!(log.contains("MR checks passed"), "{log}");

    // The forge lags with swan-lake#1's pull ref: the MR is found by its
    // branch in the list of open MRs, not opened again.
    let sl_tip = t.rev("swan-lake", BRANCH);
    let sl_forge = t.f.forge_repo("swan-lake");
    t.f.git(&sl_forge, &["update-ref", "-d", "refs/pull/1/head"]);
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#1 waits for CI, then it merges");
    let opened = |w: &Vec<String>| w.iter().filter(|w| w.contains("/pulls {")).count();
    assert_eq!(opened(&t.f.api.writes()), 2, "{:?}", t.f.api.writes());
    t.f.git(&sl_forge, &["update-ref", "refs/pull/1/head", &sl_tip]);

    // CI succeeds on swan-lake's bump, which merges by its schedule; on
    // nixos-config's too, but its merge is refused: for the owner.
    t.f.api.set_status("swan-lake", &sl_tip, "success");
    assert_eq!(t.rev("swan-lake", "master"), sl_tip);
    let nc_tip = t.rev("nixos-config", BRANCH);
    t.f.api
        .set_status_without_event("nixos-config", &nc_tip, "success");
    let refused = MergeReply::Status(405, "User not allowed to merge PR".into());
    t.f.api
        .on_merge("nixos-config", 1, &[refused.clone(), refused]);
    let out = t.bump(&[]);
    failed(
        &out,
        3,
        "└─ waits for the owner: merge nixos-config#1 (the forge refused: HTTP 405: User not \
         allowed to merge PR)",
    );
    assert!(
        out_text(&out).contains(&format!(
            "swl bump: swan-lake\n└─ common is at {} already\n",
            short(&bumped)
        )),
        "{}",
        text(&out)
    );

    // Allowed: merged directly; done.
    t.f.api.on_merge("nixos-config", 1, &[MergeReply::MergeNow]);
    let log = stdout(&t.bump(&[]));
    assert!(log.contains("nixos-config#1 is merged"), "{log}");
    assert!(
        log.contains(&format!(
            "swl bump: done: nixos-config, swan-lake lock common at {}",
            short(&bumped)
        )),
        "{log}"
    );
    for c in CONSUMERS {
        let master = t.rev(c, "master");
        assert_eq!(t.locked(c, &master, "lib"), bumped);
    }

    // A clean rerun is a no-op.
    let refs = t.forge_refs();
    let writes = t.f.api.writes().len();
    let log = stdout(&t.bump(&[]));
    assert!(log.contains("swl bump: nothing to bump"), "{log}");
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.f.api.writes().len(), writes);
    t.no_worktrees_left();
}

/// Common with more inputs of zwanenzang: its `next`, its `a/b` (a ref
/// with a slash, as `swan-lake-current/nixos-26.05`), and a rev pinned in
/// flake.nix.
const COMMON_WITH_NEXT: &str = r#"{
  inputs.zwanenzang.url = "git+file://@FORGE@/binarin/zwanenzang";
  inputs.zw-next.url = "git+file://@FORGE@/binarin/zwanenzang?ref=next";
  inputs.zw-slash.url = "git+file://@FORGE@/binarin/zwanenzang?ref=a/b";
  inputs.zw-pinned.url = "git+file://@FORGE@/binarin/zwanenzang?rev=@Z1@";
  outputs = { self, ... }: {
    value = builtins.readFile ./value.txt;
  };
}
"#;

#[test]
fn bump_leaves_an_input_that_does_not_move_forward() {
    let t = Bump::new("bump-rebased");
    // Common pins zwanenzang's `next` too, as of n1, its `a/b` as of s1,
    // and z1 by rev.
    let n1 = t.f.commit_on_forge("zwanenzang", "next", "n1");
    let s1 = t.f.commit_on_forge("zwanenzang", "a/b", "s1");
    let pinned = t.rev("zwanenzang", "master");
    let seed = t.f.clone_elsewhere(COMMON, "common-next-seed");
    fs::write(
        seed.join("flake.nix"),
        COMMON_WITH_NEXT
            .replace("@FORGE@", &t.f.forge.display().to_string())
            .replace("@Z1@", &pinned),
    )
    .unwrap();
    stdout(&t.f.nix(&seed, &["flake", "lock"]));
    t.f.git(&seed, &["commit", "-qam", "common: zw-next"]);
    t.f.git(
        &seed,
        &["push", "-q", "origin", "HEAD:master", "HEAD:current"],
    );
    let c2 = t.rev(COMMON, "master");
    let z1 = t.locked(COMMON, &c2, "zwanenzang");
    assert_eq!(t.locked(COMMON, &c2, "zw-next"), n1);
    // `next` is rebased: its new head does not descend from n1. Master
    // moves on.
    let rebased = t.f.clone_elsewhere("zwanenzang", "zw-rebased");
    t.f.git(&rebased, &["checkout", "-qB", "next", "origin/master"]);
    fs::write(rebased.join("value.txt"), "n2").unwrap();
    t.f.git(&rebased, &["commit", "-qam", "n2"]);
    t.f.git(&rebased, &["push", "-q", "--force", "origin", "next"]);
    let n2 = t.rev("zwanenzang", "next");
    let z2 = t.f.commit_on_forge("zwanenzang", "master", "z2");
    let s2 = t.f.commit_on_forge("zwanenzang", "a/b", "s2");

    let log = stdout(&t.bump(&["--dry-run", "--check"]));
    for want in [
        format!(
            "├─ zwanenzang {} -> {} (the default branch)",
            short(&z1),
            short(&z2)
        ),
        format!(
            "├─ zw-next: not bumped: {} -> {} (next) is not a forward move, the new rev does \
             not descend from the locked one; left at {}",
            short(&n1),
            short(&n2),
            short(&n1)
        ),
        format!("├─ zw-slash {} -> {} (a/b)", short(&s1), short(&s2)),
        format!(
            "├─ zw-pinned: not bumped: flake.nix pins it to a rev; left at {}",
            short(&pinned)
        ),
        "├─ would relock zw-slash, zwanenzang on master".to_string(),
        "checked with nix flake check --no-build".to_string(),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }

    // The rest still bumps, checked; the consumers' bumps too.
    let out = t.bump_env(&["--check"], &[("SWL_LOG", "swl::cmd=debug")]);
    failed(&out, 5, "swan-lake#1 waits for CI");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        err.matches("flake check --no-build --no-write-lock-file")
            .count(),
        3,
        "common and both consumers: {err}"
    );
    let bumped = t.rev(COMMON, "master");
    assert_eq!(t.rev(COMMON, "master^"), c2);
    assert_eq!(t.locked(COMMON, &bumped, "zwanenzang"), z2);
    assert_eq!(t.locked(COMMON, &bumped, "zw-next"), n1);
    assert_eq!(t.locked(COMMON, &bumped, "zw-slash"), s2);
    assert_eq!(t.locked(COMMON, &bumped, "zw-pinned"), pinned);
    let body =
        t.f.git(&t.f.forge_repo(COMMON), &["log", "-1", "--format=%b"]);
    assert!(
        body.contains(&format!(
            "zw-next: left at {}: {} is not a forward move",
            short(&n1),
            short(&n2)
        )),
        "{body}"
    );
    assert_eq!(t.rev(COMMON, "current"), bumped);
    assert_eq!(t.locked("swan-lake", BRANCH, "lib"), bumped);
}

#[test]
fn bump_stops_for_what_is_not_its_own() {
    let t = Bump::new("bump-foreign");
    let c1 = t.rev(COMMON, "master");

    // The promotion branch has what master lacks: for the owner.
    let side = t.f.commit_on_forge(COMMON, "current", "side");
    failed(
        &t.bump(&[]),
        3,
        &format!(
            "waits for the owner: common: current at {} has commits that master at {} does not",
            short(&side),
            short(&c1)
        ),
    );
    t.f.git(
        &t.f.forge_repo(COMMON),
        &["update-ref", "refs/heads/current", &c1],
    );

    // A consumer that locks a common ahead of the promoted one: left, and
    // said so.
    let ahead = t.f.commit_on_forge(COMMON, "feature", "ahead");
    let nc_master = t.rev("nixos-config", "master");
    let nc = t.f.clone_elsewhere("nixos-config", "nc-ahead");
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(nc.join("flake.lock")).unwrap()).unwrap();
    let key = lock["nodes"]["root"]["inputs"]["lib"]
        .as_str()
        .unwrap()
        .to_string();
    lock["nodes"][&key]["locked"]["rev"] = ahead.clone().into();
    fs::write(nc.join("flake.lock"), lock.to_string()).unwrap();
    t.f.git(&nc, &["commit", "-qam", "lib ahead"]);
    t.f.git(&nc, &["push", "-q", "origin", "HEAD:master"]);
    let log = stdout(&t.bump(&[]));
    assert!(
        log.contains(&format!(
            "swl bump: nixos-config\n├─ not bumped: lib locks {}, which is ahead of the promoted \
             {}; left at {}\n╵\n",
            short(&ahead),
            short(&c1),
            short(&ahead)
        )),
        "{log}"
    );
    assert!(log.contains("nothing to bump"), "{log}");
    t.f.git(
        &t.f.forge_repo("nixos-config"),
        &["update-ref", "refs/heads/master", &nc_master],
    );

    // A landing on master that is not promoted: for the owner, nothing
    // written.
    let refs = t.forge_refs();
    let c2 = t.f.commit_on_forge(COMMON, "master", "c2");
    let refs_c2 = t.forge_refs();
    assert_ne!(refs, refs_c2);
    let out = t.bump(&[]);
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: common: master at {} has 1 commit(s) not promoted to current \
             that are not swl bump's ({} swan-lake-common: c2); promote them first (swl promote \
             {c2}), then rerun swl bump",
            short(&c2),
            &c2[..7],
        ),
    );
    assert_eq!(t.forge_refs(), refs_c2);
    assert!(t.f.api.writes().is_empty());

    // Promoted by the owner: nothing to bump in common, so straight to the
    // consumers, which lag.
    t.f.git(
        &t.f.forge_repo(COMMON),
        &["update-ref", "refs/heads/current", &c2],
    );
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#1 waits for CI");
    assert!(
        out_text(&out).contains(&format!("├─ nothing to bump at {}", short(&c2))),
        "{}",
        text(&out)
    );
    assert_eq!(t.rev(COMMON, "master"), c2);
    assert_eq!(t.locked("swan-lake", BRANCH, "lib"), c2);

    // A commit that looks like bump's own, common at the target, but that
    // changes more of the lock: not bump's, not merged.
    let forged = t.f.clone_elsewhere("swan-lake", "forged-bump");
    t.f.git(&forged, &["checkout", "-qB", BRANCH, "origin/master"]);
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(forged.join("flake.lock")).unwrap()).unwrap();
    let key = lock["nodes"]["root"]["inputs"]["lib"]
        .as_str()
        .unwrap()
        .to_string();
    lock["nodes"][&key]["locked"]["rev"] = c2.clone().into();
    lock["nodes"]["stray"] = serde_json::json!({"locked": {"type": "path", "path": "/x"}});
    fs::write(forged.join("flake.lock"), lock.to_string()).unwrap();
    let subject = format!("swl: bump common to {}", short(&c2));
    t.f.git(&forged, &["commit", "-qam", &subject]);
    t.f.git(&forged, &["push", "-q", "--force", "origin", BRANCH]);
    let forged_tip = t.rev("swan-lake", BRANCH);
    let writes = t.f.api.writes().len();
    let out = t.bump(&[]);
    failed(
        &out,
        4,
        &format!(
            "waits for anyone: swan-lake: {BRANCH} at {} has a commit that changes flake.lock \
             beyond common (unexpected new lock node stray)",
            short(&forged_tip)
        ),
    );
    assert_eq!(t.rev("swan-lake", BRANCH), forged_tip);
    assert!(
        !t.f.api.writes()[writes..]
            .iter()
            .any(|w| w.contains("swan-lake/pulls")),
        "{:?}",
        t.f.api.writes()
    );

    // Someone else's commit on swan-lake's bump branch: not updated, for
    // anyone; nixos-config goes on.
    let theirs = t.f.commit_on_forge("swan-lake", BRANCH, "theirs");
    let out = t.bump(&[]);
    failed(
        &out,
        4,
        &format!(
            "waits for anyone: swan-lake: {BRANCH} at {} has commits other than swl bump's own",
            short(&theirs)
        ),
    );
    failed(&out, 4, "waits for nobody: nixos-config#1 waits for CI");
    assert_eq!(t.rev("swan-lake", BRANCH), theirs);
    t.no_worktrees_left();
}

#[test]
fn bump_updates_its_own_branch_and_mr() {
    let t = Bump::new("bump-stale");
    t.f.commit_on_forge("zwanenzang", "master", "z2");
    failed(&t.bump(&[]), 5, "swan-lake#1 waits for CI");
    let first = t.rev(COMMON, "master");
    let old_tip = t.rev("swan-lake", BRANCH);
    let opened =
        t.f.api
            .writes()
            .iter()
            .filter(|w| w.contains("/pulls {"))
            .count();

    // The owner closed swan-lake's bump MR: no new one for the same head,
    // the owner decides.
    let pr_path = "/api/v1/repos/binarin/swan-lake/pulls/1";
    let open_pr = t.f.api.responses.lock().unwrap()[pr_path].clone();
    t.f.api
        .set_pr("swan-lake", 1, "closed", BRANCH, &old_tip, None);
    failed(
        &t.bump(&[]),
        3,
        &format!(
            "waits for the owner: {}, the bump MR of {BRANCH} at {}, was closed without merging",
            mention("swan-lake", 1),
            short(&old_tip)
        ),
    );
    let now =
        t.f.api
            .writes()
            .iter()
            .filter(|w| w.contains("/pulls {"))
            .count();
    assert_eq!(now, opened);
    // Reopened.
    t.f.api
        .responses
        .lock()
        .unwrap()
        .insert(pr_path.into(), open_pr);

    // The consumer's master moves on, and zwanenzang again: the bump
    // branch is rebuilt on the new master, with a lease on its old head,
    // and its MR follows, retitled.
    let master = t.f.commit_on_forge("swan-lake", "master", "consumer-2");
    t.f.commit_on_forge("zwanenzang", "master", "z3");
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#1 waits for CI");
    assert!(
        out_text(&out).contains(&format!(
            "as origin's {BRANCH} (replacing its own commit {})",
            short(&old_tip)
        )),
        "{}",
        text(&out)
    );
    let second = t.rev(COMMON, "master");
    assert_eq!(t.rev(COMMON, "master^"), first);
    let tip = t.rev("swan-lake", BRANCH);
    assert_eq!(t.rev("swan-lake", &format!("{BRANCH}^")), master);
    assert_eq!(t.locked("swan-lake", &tip, "lib"), second);
    assert_eq!(t.rev("swan-lake", "refs/pull/1/head"), tip);
    let writes = t.f.api.writes();
    assert_eq!(
        writes.iter().filter(|w| w.contains("/pulls {")).count(),
        opened,
        "no new MR: {writes:?}"
    );
    assert!(
        writes.iter().any(|w| w
            == &format!(
                "PATCH /api/v1/repos/binarin/swan-lake/pulls/1 {{\"title\":\"swl: bump common to {}\"}}",
                short(&second)
            )),
        "{writes:?}"
    );
    let pr = t.f.api.responses.lock().unwrap()["/api/v1/repos/binarin/swan-lake/pulls/1"].clone();
    let pr: serde_json::Value = serde_json::from_str(&pr).unwrap();
    assert!(
        pr["body"]
            .as_str()
            .unwrap()
            .starts_with(&format!("Moves lib to {}, the promoted", short(&second))),
        "{pr}"
    );

    // Green, but the forge finds swan-lake's bump behind its base (master
    // moved meanwhile): for anyone, a rerun rebuilds it.
    t.f.api
        .set_status_without_event("swan-lake", &tip, "success");
    t.f.api.on_merge(
        "swan-lake",
        1,
        &[MergeReply::Status(409, "Not fast-forward".into())],
    );
    failed(
        &t.bump(&[]),
        4,
        &format!(
            "waits for anyone: rerun swl bump, which rebuilds {BRANCH} on master (swan-lake#1 is \
             not mergeable by fast-forward: HTTP 409: Not fast-forward)"
        ),
    );

    // CI succeeds on both: merged by their schedules; done.
    for c in CONSUMERS {
        let tip = t.rev(c, BRANCH);
        t.f.api.set_status(c, &tip, "success");
    }
    let log = stdout(&t.bump(&[]));
    assert!(log.contains("swl bump: nothing to bump"), "{log}");
    for c in CONSUMERS {
        let master = t.rev(c, "master");
        assert_eq!(t.locked(c, &master, "lib"), second);
    }
}

/// A consumer whose input is named `common`, so that the common pin policy
/// applies to its relock, which it cannot pass: its declaration is more
/// than a url (a `git+file:` common at a branch alone passes it with
/// `SWL_ALLOW_FILE_URLS`).
const CONSUMER_OF_COMMON: &str = r#"{
  inputs.common = {
    url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
    flake = true;
  };
  outputs = { self, common, ... }: {
    value = builtins.readFile ./value.txt + "+" + common.value;
  };
}
"#;

#[test]
fn bump_reports_a_failing_consumer_and_goes_on() {
    let t = Bump::new("bump-failing");
    t.f.add_consumer_with("aaa-consumer", CONSUMER_OF_COMMON);
    // Common moved and was promoted by hand: every consumer lags.
    let c2 = t.f.commit_on_forge(COMMON, "master", "c2");
    t.f.git(
        &t.f.forge_repo(COMMON),
        &["update-ref", "refs/heads/current", &c2],
    );
    let out = t.bump(&[]);
    // The first consumer fails its relock's pin policy; the others get
    // their MRs.
    failed(
        &out,
        2,
        "swl bump: error: aaa-consumer: the relocked flake.lock breaks the common pin policy",
    );
    failed(&out, 2, "waits for nobody: nixos-config#1 waits for CI");
    failed(&out, 2, "waits for nobody: swan-lake#1 waits for CI");
    assert!(
        t.f.git(
            &t.f.forge_repo("aaa-consumer"),
            &["branch", "--list", BRANCH]
        )
        .is_empty()
    );
    for c in CONSUMERS {
        assert_eq!(t.locked(c, BRANCH, "lib"), c2);
    }
    let list = t.f.git(
        &t.f.source("aaa-consumer"),
        &["worktree", "list", "--porcelain"],
    );
    assert_eq!(list.matches("worktree ").count(), 1, "{list}");
    t.no_worktrees_left();
}

/// A `nix` that, on the first `flake lock` whose arguments contain
/// `$RACE_MATCH`, runs `$RACE_DO` before the real nix: something else moves
/// a branch while bump relocks, between its read and its push.
const RACING_NIX: &str = r#"#!/bin/sh
case "$*" in
  *"flake lock"*"$RACE_MATCH"*)
    if [ -f "$RACE_FLAG" ]; then rm -f "$RACE_FLAG"; sh -c "$RACE_DO"; fi ;;
esac
exec @NIX@ "$@"
"#;

impl Bump {
    /// `swl bump` with [`RACING_NIX`]: `run` once, during the relock of the
    /// scratch worktree named `worktree`.
    fn bump_racing(&self, worktree: &str, run: &str) -> Output {
        let bin = self.f.root.join("racebin");
        fs::create_dir_all(&bin).unwrap();
        let nix = support::find_on_path(&self.f.base_path, "nix");
        let script = RACING_NIX.replace("@NIX@", &nix.display().to_string());
        fs::write(bin.join("nix"), script).unwrap();
        fs::set_permissions(bin.join("nix"), fs::Permissions::from_mode(0o755)).unwrap();
        let flag = self.f.root.join("race-flag");
        fs::write(&flag, "").unwrap();
        let path = format!(
            "{}:{}:{}",
            bin.display(),
            self.f.root.join("fakebin").display(),
            self.f.base_path
        );
        let matching = format!("/{worktree} --reference-lock-file");
        let flag = flag.display().to_string();
        let out = self.f.swl_path(
            &self.f.root,
            &["bump", "--timeout", "0", "--interval", "1"],
            &path,
            &[
                ("SWL_FJ_KEYS", &self.keys),
                ("SWL_ALLOW_FILE_URLS", "1"),
                ("RACE_MATCH", &matching),
                ("RACE_FLAG", &flag),
                ("RACE_DO", run),
            ],
        );
        assert!(
            !self.f.root.join("race-flag").exists(),
            "no race: {}",
            text(&out)
        );
        out
    }

    /// Rewrites `from` to `to` in `repo`'s flake.nix on the forge's master,
    /// relocked.
    fn redeclare(&self, repo: &str, from: &str, to: &str) {
        let dir = self.f.clone_elsewhere(repo, &format!("redeclare-{repo}"));
        let flake = fs::read_to_string(dir.join("flake.nix")).unwrap();
        assert!(flake.contains(from), "{flake}");
        fs::write(dir.join("flake.nix"), flake.replace(from, to)).unwrap();
        stdout(&self.f.nix(&dir, &["flake", "lock"]));
        self.f.git(&dir, &["commit", "-qam", "redeclare lib"]);
        self.f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn bump_stops_when_what_it_pushes_moved() {
    let t = Bump::new("bump-race");
    let common = t.f.forge_repo(COMMON).display().to_string();
    let c1 = t.rev(COMMON, "master");
    t.f.commit_on_forge("zwanenzang", "master", "z2");

    // Common's master moves while bump relocks: its push is refused, for
    // nobody: rerun.
    let other = t.f.git(
        &t.f.forge_repo(COMMON),
        &[
            "commit-tree",
            "-p",
            &c1,
            "-m",
            "elsewhere",
            &format!("{c1}^{{tree}}"),
        ],
    );
    let out = t.bump_racing(
        COMMON,
        &format!("git -C {common} update-ref refs/heads/master {other}"),
    );
    failed(
        &out,
        5,
        "waits for nobody: common: origin's master moved since it was fetched; rerun swl bump",
    );
    assert_eq!(t.rev(COMMON, "master"), other);
    t.f.git(
        &t.f.forge_repo(COMMON),
        &["update-ref", "refs/heads/master", &c1],
    );
    failed(&t.bump(&[]), 5, "swan-lake#1 waits for CI");

    // swan-lake's bump branch moves while bump rebuilds it: the lease on the
    // head it read refuses the push, for nobody; nixos-config goes on.
    t.f.commit_on_forge("zwanenzang", "master", "z3");
    let consumer = t.f.forge_repo("swan-lake").display().to_string();
    let master = t.rev("swan-lake", "master");
    let out = t.bump_racing(
        "swan-lake",
        &format!("git -C {consumer} update-ref refs/heads/{BRANCH} {master}"),
    );
    failed(
        &out,
        5,
        &format!("waits for nobody: swan-lake: {BRANCH} moved since it was read; rerun swl bump"),
    );
    failed(&out, 5, "nixos-config#1 waits for CI");
    assert_eq!(t.rev("swan-lake", BRANCH), master);
    let bumped = t.rev(COMMON, "master");
    assert_eq!(t.locked("nixos-config", BRANCH, "lib"), bumped);
    t.no_worktrees_left();
}

#[test]
fn bump_needs_one_promotion_branch() {
    let t = Bump::new("bump-branches");
    t.redeclare("nixos-config", "?ref=current", "?ref=master");
    failed(
        &t.bump(&["--dry-run"]),
        2,
        "the consumers declare swan-lake-common at different branches (current, master); swl \
         bump promotes one",
    );
}

#[test]
fn bump_waits_for_the_mirror() {
    let t = Bump::new("bump-mirror");
    // The consumers declare common from a mirror of the forge, which
    // follows it only when told.
    let mirror = t.f.root.join("mirror/binarin/swan-lake-common");
    t.f.git(
        &t.f.root,
        &[
            "clone",
            "-q",
            "--bare",
            &t.f.forge_repo(COMMON).display().to_string(),
            &mirror.display().to_string(),
        ],
    );
    let config = t.f.root.join("repos.toml");
    let text = fs::read_to_string(&config).unwrap().replacen(
        "url_patterns = [",
        &format!(
            "url_patterns = [\"git+file://{}/mirror/binarin/{{repo}}\", ",
            t.f.root.display()
        ),
        1,
    );
    fs::write(&config, text).unwrap();
    let forge_common = format!("{}/binarin/swan-lake-common", t.f.forge.display());
    for c in CONSUMERS {
        t.redeclare(c, &forge_common, &mirror.display().to_string());
    }
    let sync = || {
        let forge = t.f.forge_repo(COMMON).display().to_string();
        t.f.git(
            &mirror,
            &["fetch", "-q", &forge, "+refs/heads/*:refs/heads/*"],
        );
    };
    t.f.commit_on_forge("zwanenzang", "master", "z2");

    // Bumped and promoted on the forge; the mirror does not have it yet.
    let out = t.bump(&[]);
    let bumped = t.rev(COMMON, "master");
    failed(
        &out,
        5,
        &format!(
            "waits for nobody: swan-lake-common master: waiting for file://{} current to have {} \
             (not yet); rerun swl bump",
            mirror.display(),
            short(&bumped)
        ),
    );
    assert_eq!(t.rev(COMMON, "current"), bumped);
    for c in CONSUMERS {
        assert!(
            t.f.git(&t.f.forge_repo(c), &["branch", "--list", BRANCH])
                .is_empty()
        );
    }

    // Mirrored: the consumers get their bumps, locked from the mirror.
    sync();
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#1 waits for CI");
    for c in CONSUMERS {
        assert_eq!(t.locked(c, BRANCH, "lib"), bumped);
    }
    let lock = t.f.git(
        &t.f.forge_repo("swan-lake"),
        &["show", &format!("{BRANCH}:flake.lock")],
    );
    assert!(lock.contains(&mirror.display().to_string()), "{lock}");
}

impl Bump {
    /// Lands a copy of `repo`'s bump commit on its master, as when another
    /// run's bump MR of the same change merged (nixos-config#376): the same
    /// parent, tree and subject, another commit. The bump branch and its MR
    /// are left, their change in master already (as nixos-config#377 was).
    /// The new master.
    fn land_a_duplicate(&self, repo: &str) -> String {
        let forge = self.f.forge_repo(repo);
        let tip = self.rev(repo, BRANCH);
        assert_eq!(
            self.rev(repo, &format!("{BRANCH}^")),
            self.rev(repo, "master")
        );
        let subject = self.f.git(&forge, &["log", "-1", "--format=%s", &tip]);
        let copy = self.f.git(
            &forge,
            &[
                "commit-tree",
                "-p",
                "master",
                "-m",
                &subject,
                "-m",
                "made by another run",
                &format!("{tip}^{{tree}}"),
            ],
        );
        self.f
            .git(&forge, &["update-ref", "refs/heads/master", &copy]);
        copy
    }

    /// Whether `repo` has the bump branch on the forge.
    fn has_branch(&self, repo: &str) -> bool {
        !self
            .f
            .git(&self.f.forge_repo(repo), &["branch", "--list", BRANCH])
            .is_empty()
    }

    /// The forge's state of `repo#n`.
    fn pr_state(&self, repo: &str, n: u64) -> String {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let pr = self.f.api.responses.lock().unwrap()[&path].clone();
        let pr: serde_json::Value = serde_json::from_str(&pr).unwrap();
        pr["state"].as_str().unwrap().to_string()
    }
}

#[test]
fn bump_closes_and_deletes_its_branch_once_it_is_not_needed() {
    let t = Bump::new("bump-unneeded");
    t.f.commit_on_forge("zwanenzang", "master", "z2");
    failed(&t.bump(&[]), 5, "swan-lake#1 waits for CI");
    let bumped = t.rev(COMMON, "master");
    let tips: Vec<String> = CONSUMERS.iter().map(|c| t.rev(c, BRANCH)).collect();
    // Each consumer's bump lands by another MR: both bump MRs are left
    // with nothing to do. Only the owner may close swan-lake#1.
    for c in CONSUMERS {
        t.land_a_duplicate(c);
    }
    t.f.api.refuse_close("swan-lake", 1, true);

    // A dry run plans the close, and writes nothing.
    let refs = t.forge_refs();
    let writes = t.f.api.writes().len();
    let log = stdout(&t.bump(&["--dry-run"]));
    let want = format!(
        "swl bump: nixos-config\n├─ common is at {} already\n├─ {BRANCH} (at {}) is not needed \
         any more\n├─ would close {}, the bump MR of {BRANCH}\n└─ dry run, nothing was written; \
         then: delete {BRANCH} on origin\n",
        short(&bumped),
        short(&tips[0]),
        mention("nixos-config", 1)
    );
    assert!(log.contains(&want), "{want:?} in\n{log}");
    assert_eq!(t.forge_refs(), refs);
    assert_eq!(t.f.api.writes().len(), writes);

    // nixos-config#1 is closed and its branch deleted; closing swan-lake#1
    // is refused: for the owner, on the forge.
    let out = t.bump(&[]);
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: close {} on the forge (the forge refused: HTTP 403: user should \
             have permission to edit pull request); then rerun swl bump, which deletes {BRANCH}",
            mention("swan-lake", 1)
        ),
    );
    let log = out_text(&out);
    assert!(
        log.contains(&format!(
            "├─ closed nixos-config#1\n├─ delete {BRANCH} on origin (with a lease on {})\n└─ \
             deleted {BRANCH}\n",
            short(&tips[0])
        )),
        "{log}"
    );
    assert!(!t.has_branch("nixos-config"));
    assert_eq!(t.pr_state("nixos-config", 1), "closed");
    assert!(
        t.f.api.writes().contains(
            &"PATCH /api/v1/repos/binarin/nixos-config/pulls/1 {\"state\":\"closed\"}".to_string()
        ),
        "{:?}",
        t.f.api.writes()
    );
    assert_eq!(t.rev("swan-lake", BRANCH), tips[1]);
    assert_eq!(t.pr_state("swan-lake", 1), "open");

    // The owner closed it; the branch's deletion is refused: for the owner,
    // with the command.
    t.f.api
        .set_pr("swan-lake", 1, "closed", BRANCH, &tips[1], None);
    t.protect("swan-lake", Some(BRANCH));
    let writes = t.f.api.writes().len();
    failed(
        &t.bump(&[]),
        3,
        &format!(
            "waits for the owner: swan-lake: delete {BRANCH}: git -C {} push --delete origin \
             {BRANCH} (the push was refused: remote: {BRANCH} is protected",
            t.f.source("swan-lake").display()
        ),
    );
    assert_eq!(t.f.api.writes().len(), writes, "{:?}", t.f.api.writes());
    assert_eq!(t.rev("swan-lake", BRANCH), tips[1]);

    // Allowed: an unneeded branch without an open MR is deleted.
    t.protect("swan-lake", None);
    let log = stdout(&t.bump(&[]));
    assert!(
        log.contains(&format!(
            "swl bump: swan-lake\n├─ common is at {} already\n├─ {BRANCH} (at {}) is not needed \
             any more\n├─ delete {BRANCH} on origin (with a lease on {})\n└─ deleted {BRANCH}\n",
            short(&bumped),
            short(&tips[1]),
            short(&tips[1])
        )),
        "{log}"
    );
    assert!(!t.has_branch("swan-lake"));
    assert_eq!(t.f.api.writes().len(), writes);

    // A bump branch with someone else's commit is left, and said so.
    let theirs = t.f.commit_on_forge("swan-lake", BRANCH, "theirs");
    let log = stdout(&t.bump(&[]));
    assert!(
        log.contains(&format!(
            "└─ {BRANCH} (at {}) is not needed any more, but it has commits other than swl \
             bump's own; left as it is\n",
            short(&theirs)
        )),
        "{log}"
    );
    assert!(log.contains("swl bump: nothing to bump"), "{log}");
    assert_eq!(t.rev("swan-lake", BRANCH), theirs);
    t.no_worktrees_left();
}

#[test]
fn an_obsolete_bump_mr_is_reported_and_rebuilt_once_common_moves_first() {
    let t = Bump::new("bump-obsolete");
    t.f.commit_on_forge("zwanenzang", "master", "z2");
    failed(&t.bump(&[]), 5, "swan-lake#1 waits for CI");
    let opened = |w: &[String]| w.iter().filter(|w| w.contains("/pulls {")).count();
    let before = opened(&t.f.api.writes());
    let master = t.land_a_duplicate("swan-lake");
    let old_tip = t.rev("swan-lake", BRANCH);

    // Its change is in master: status says to close it, for anyone; land
    // closes it, not merges it, and deletes its branch.
    let ws = t.f.root.join("work/obsolete");
    let ws_s = ws.display().to_string();
    let login = [("SWL_FJ_KEYS", t.keys.as_str())];
    stdout(&t.f.swl_env(
        &t.f.root,
        &["start", "--from", "swan-lake#1", "--workspace", &ws_s],
        &login,
    ));
    let row = "obsolete: its change is in origin/master  waits: anyone  next: close swan-lake#1";
    let detail = "swan-lake#1: its change is in origin/master already (merging it changes nothing)";
    for args in [
        vec!["status", "--workspace", &ws_s],
        vec!["status", "--from", "swan-lake#1"],
    ] {
        let log = stdout(&t.f.swl_env(&t.f.root, &args, &login));
        let line = log
            .lines()
            .find(|l| l.starts_with("swan-lake "))
            .unwrap_or_else(|| panic!("no swan-lake row in\n{log}"));
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            line.ends_with(&row.split_whitespace().collect::<Vec<_>>().join(" ")),
            "{args:?}: {line}\n{log}"
        );
        assert!(log.contains(detail), "{args:?}:\n{log}");
    }
    let writes = t.f.api.writes().len();
    let log = stdout(&t.f.swl_env(
        &t.f.root,
        &["land", "--foreground", "--workspace", &ws_s, "--dry-run"],
        &login,
    ));
    assert!(
        log.contains(&format!(
            "would close swan-lake#1: its change is in origin/master at {} already (merging it \
             would change nothing), so it counts as landed",
            short(&master)
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "so it counts as landed, and delete its branch {BRANCH} for the next swl bump"
        )),
        "{log}"
    );
    assert!(log.contains("then: swan-lake#1 counts as landed"), "{log}");
    assert_eq!(
        t.f.api.writes()[writes..],
        [] as [String; 0],
        "a dry run writes nothing"
    );
    assert!(t.has_branch("swan-lake"));

    let out = t.f.swl_env(
        &t.f.root,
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
    assert!(log.contains("swan-lake#1 is closed, as landed"), "{log}");
    assert!(
        log.contains(&format!("delete swan-lake#1's branch {BRANCH} on origin")),
        "{log}"
    );
    assert_eq!(t.pr_state("swan-lake", 1), "closed");
    assert!(!t.has_branch("swan-lake"), "{log}");
    assert_eq!(t.rev("swan-lake", "master"), master);
    assert!(
        log.contains(&format!(
            "deleted the branch {BRANCH} of swan-lake (was {}): swan-lake#1",
            short(&old_tip)
        )),
        "{log}"
    );
    assert!(!ws.exists(), "{log}");

    // Common moves on before bump reruns: the branch is rebuilt on master
    // and a new MR opened for it.
    t.f.commit_on_forge("zwanenzang", "master", "z3");
    let writes = t.f.api.writes().len();
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#2 waits for CI");
    let second = t.rev(COMMON, "master");
    let tip = t.rev("swan-lake", BRANCH);
    assert_ne!(tip, old_tip);
    assert_eq!(t.rev("swan-lake", &format!("{BRANCH}^")), master);
    assert_eq!(t.locked("swan-lake", &tip, "lib"), second);
    let writes = &t.f.api.writes()[writes..];
    assert!(
        writes
            .iter()
            .any(|w| w.starts_with("POST /api/v1/repos/binarin/swan-lake/pulls {")),
        "a new MR: {writes:?}"
    );
    assert_eq!(opened(&t.f.api.writes()), before + 1, "{writes:?}");
    assert_eq!(t.rev("swan-lake", "refs/pull/2/head"), tip);
    assert_eq!(t.pr_state("swan-lake", 2), "open");
    assert_eq!(t.pr_state("swan-lake", 1), "closed");
}

#[test]
fn bump_starts_a_consumer_over_when_its_base_moves_before_the_push() {
    let t = Bump::new("bump-base-race");
    t.f.commit_on_forge("zwanenzang", "master", "z2");
    failed(&t.bump(&[]), 5, "swan-lake#1 waits for CI");
    let bumped = t.rev(COMMON, "master");

    // swan-lake has no bump branch yet, and another run's bump of the same
    // change lands on its master while this run relocks it: not pushed
    // over, the consumer is started over and is done.
    let sl = t.f.forge_repo("swan-lake");
    let sl_s = sl.display().to_string();
    let read = t.rev("swan-lake", "master");
    let tip = t.rev("swan-lake", BRANCH);
    t.f.api.set_pr("swan-lake", 1, "closed", BRANCH, &tip, None);
    t.f.git(&sl, &["update-ref", "-d", &format!("refs/heads/{BRANCH}")]);
    let copy = t.f.git(
        &sl,
        &[
            "commit-tree",
            "-p",
            "master",
            "-m",
            "swl: bump common, by another run",
            &format!("{tip}^{{tree}}"),
        ],
    );
    let writes = t.f.api.writes().len();
    let out = t.bump_racing(
        "swan-lake",
        &format!("git -C {sl_s} update-ref refs/heads/master {copy}"),
    );
    failed(&out, 5, "nixos-config#1 waits for CI");
    let log = out_text(&out);
    assert!(
        log.contains(&format!(
            "├─ origin/master at {} moved to {} (found before pushing its bump): starting \
             swan-lake over on it\n└─ common is at {} already\n",
            short(&read),
            short(&copy),
            short(&bumped)
        )),
        "{log}"
    );
    assert!(!t.has_branch("swan-lake"));
    assert!(
        !t.f.api.writes()[writes..]
            .iter()
            .any(|w| w.contains("swan-lake/pulls")),
        "{:?}",
        t.f.api.writes()
    );

    // nixos-config's master gets another commit while this run rebuilds its
    // bump branch: rebuilt on that commit, its MR reused.
    t.f.commit_on_forge("zwanenzang", "master", "z3");
    let nc = t.f.forge_repo("nixos-config").display().to_string();
    let nc_read = t.rev("nixos-config", "master");
    let out = t.bump_racing(
        "nixos-config",
        &format!(
            "git -C {nc} update-ref refs/heads/master \
             $(git -C {nc} commit-tree -p master -m elsewhere master^{{tree}})"
        ),
    );
    failed(&out, 5, "nixos-config#1 waits for CI");
    let moved = t.rev("nixos-config", "master");
    assert_ne!(moved, nc_read);
    assert!(
        out_text(&out).contains(&format!(
            "├─ origin/master at {} moved to {} (found before pushing its bump): starting \
             nixos-config over on it\n",
            short(&nc_read),
            short(&moved)
        )),
        "{}",
        text(&out)
    );
    let second = t.rev(COMMON, "master");
    assert_eq!(t.rev("nixos-config", &format!("{BRANCH}^")), moved);
    assert_eq!(t.locked("nixos-config", BRANCH, "lib"), second);
    assert_eq!(
        t.rev("nixos-config", "refs/pull/1/head"),
        t.rev("nixos-config", BRANCH)
    );
    t.no_worktrees_left();
}

#[test]
fn bump_leaves_a_bump_branch_that_moves_common_past_its_target() {
    let t = Bump::new("bump-newer-branch");
    // Common is current everywhere; swan-lake's bump branch, as another run
    // would push it after promoting a newer common, moves lib past it, on
    // swan-lake's master as it is.
    let c1 = t.rev(COMMON, "master");
    let newer = t.f.commit_on_forge(COMMON, "feature", "c2");
    let dir = t.f.clone_elsewhere("swan-lake", "newer-bump");
    t.f.git(&dir, &["checkout", "-qB", BRANCH, "origin/master"]);
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("flake.lock")).unwrap()).unwrap();
    let key = lock["nodes"]["root"]["inputs"]["lib"]
        .as_str()
        .unwrap()
        .to_string();
    lock["nodes"][&key]["locked"]["rev"] = newer.clone().into();
    fs::write(dir.join("flake.lock"), lock.to_string()).unwrap();
    let subject = format!("swl: bump common to {}", short(&newer));
    t.f.git(&dir, &["commit", "-qam", &subject]);
    t.f.git(&dir, &["push", "-q", "origin", BRANCH]);
    let tip = t.rev("swan-lake", BRANCH);
    let sl = t.f.forge_repo("swan-lake");
    t.f.git(&sl, &["update-ref", "refs/pull/1/head", &tip]);
    t.f.api.set_pr("swan-lake", 1, "open", BRANCH, &tip, None);

    // This run has nothing to bump: it leaves that branch and its MR.
    let out = t.bump(&[]);
    failed(
        &out,
        5,
        &format!(
            "waits for nobody: swan-lake: {BRANCH} (at {}) moves lib to {}, past {}, which this \
             run bumps to: another run's newer bump, maybe; left as it is; rerun swl bump",
            short(&tip),
            short(&newer),
            short(&c1)
        ),
    );
    assert_eq!(t.rev("swan-lake", BRANCH), tip);
    assert_eq!(t.pr_state("swan-lake", 1), "open");
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());

    // Its change lands on master: the branch is not needed any more, but
    // the open MR at its head goes into another branch: not closed, for
    // anyone.
    t.land_a_duplicate("swan-lake");
    let path = "/api/v1/repos/binarin/swan-lake/pulls/1";
    let mut pr: serde_json::Value =
        serde_json::from_str(&t.f.api.responses.lock().unwrap()[path]).unwrap();
    pr["base"]["ref"] = "release".into();
    t.f.api
        .responses
        .lock()
        .unwrap()
        .insert(path.into(), pr.to_string());
    failed(
        &t.bump(&[]),
        4,
        &format!(
            "waits for anyone: {}, open at {BRANCH}'s head {}, is not swan-lake's bump MR into \
             master (it is from binarin/swan-lake into release): check it on the forge; {BRANCH} \
             is left",
            mention("swan-lake", 1),
            short(&tip)
        ),
    );
    assert_eq!(t.rev("swan-lake", BRANCH), tip);
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
}

/// A `post-update` hook that, after each push to the bump branch, moves
/// master on: with `copy`, to a copy of the pushed bump (as another run's
/// MR of the same change merging), once; else to a new commit of master's
/// tree, every time.
fn moving_master(copy: bool) -> String {
    let (guard, parent_tree) = if copy {
        (
            "[ -f hooks/once ] || exit 0; rm -f hooks/once",
            "\"$(git rev-parse refs/heads/@BRANCH@)^{tree}\"",
        )
    } else {
        (":", "\"master^{tree}\"")
    };
    format!(
        "#!/bin/sh\ncase \" $* \" in *\" refs/heads/@BRANCH@ \"*) ;; *) exit 0 ;; esac\n{guard}\n\
         moved=$(git commit-tree -p refs/heads/master -m 'landed meanwhile' {parent_tree})\n\
         git update-ref refs/heads/master \"$moved\"\n"
    )
    .replace("@BRANCH@", BRANCH)
}

#[test]
fn bump_starts_a_consumer_over_when_its_base_moves_before_its_mr_is_opened() {
    let t = Bump::new("bump-base-race-open");
    t.f.commit_on_forge("zwanenzang", "master", "z2");
    let sl = t.f.forge_repo("swan-lake");

    // swan-lake's master moves on after every push of its bump branch: four
    // passes, then it waits for nobody; no MR is opened.
    t.f.hook("swan-lake", "post-update", &moving_master(false));
    let out = t.bump(&[]);
    failed(
        &out,
        5,
        "(found before opening its bump MR), 4 times in this run; rerun swl bump",
    );
    assert_eq!(
        out_text(&out)
            .matches("(found before opening its bump MR): starting swan-lake over on it")
            .count(),
        3,
        "{}",
        text(&out)
    );
    assert!(
        !t.f.api
            .writes()
            .iter()
            .any(|w| w.starts_with("POST /api/v1/repos/binarin/swan-lake/pulls ")),
        "{:?}",
        t.f.api.writes()
    );
    let stale = t.rev("swan-lake", BRANCH);
    assert_ne!(
        t.rev("swan-lake", &format!("{BRANCH}^")),
        t.rev("swan-lake", "master")
    );

    // Next run: the rebuilt bump lands by another MR right after its push
    // (nixos-config#376 against #377): the consumer starts over, has the
    // change, and its branch is deleted without an MR.
    fs::write(sl.join("hooks/once"), "").unwrap();
    t.f.hook("swan-lake", "post-update", &moving_master(true));
    let out = t.bump(&[]);
    failed(&out, 5, "nixos-config#1 waits for CI");
    let log = out_text(&out);
    assert!(
        log.contains(&format!(
            "as origin's {BRANCH} (replacing its own commit {})",
            short(&stale)
        )),
        "{log}"
    );
    let bumped = t.rev(COMMON, "master");
    assert!(
        log.contains(&format!(
            "(found before opening its bump MR): starting swan-lake over on it\n├─ common is at \
             {} already\n├─ {BRANCH} (at ",
            short(&bumped)
        )),
        "{log}"
    );
    assert!(log.contains(&format!("└─ deleted {BRANCH}\n")), "{log}");
    assert!(!t.has_branch("swan-lake"));
    assert_eq!(t.locked("swan-lake", "master", "lib"), bumped);
    assert!(
        !t.f.api
            .writes()
            .iter()
            .any(|w| w.starts_with("POST /api/v1/repos/binarin/swan-lake/pulls ")),
        "{:?}",
        t.f.api.writes()
    );
    t.no_worktrees_left();
}

#[test]
fn bump_fast_forwards_the_views_at_the_end_of_a_successful_run() {
    let t = Bump::new("bump-views");
    let view = t.f.add_view("swan-lake");
    let dirty = t.f.add_view("nixos-config");
    let old = t.f.git(&view, &["rev-parse", "HEAD"]);
    let new = t.f.commit_on_forge("swan-lake", "master", "sl-2");
    fs::write(dirty.join("value.txt"), "edited").unwrap();

    // A dry run writes nothing, the views neither.
    let log = stdout(&t.bump(&["--dry-run"]));
    assert!(log.contains("swl bump: nothing to bump"), "{log}");
    assert!(!log.contains("views"), "{log}");
    assert_eq!(t.f.git(&view, &["rev-parse", "HEAD"]), old);

    let log = stdout(&t.bump(&[]));
    assert!(
        log.contains(&format!(
            "swl bump: nothing to bump\nswl bump: views\n├─ nixos-config: skipped {}: it has \
             uncommitted changes\n├─ swan-lake: fast-forwarded {} from {} to {} (origin/master)\n╵",
            dirty.display(),
            view.display(),
            short(&old),
            short(&new)
        )),
        "{log}"
    );
    assert_eq!(t.f.git(&view, &["rev-parse", "HEAD"]), new);

    // Up to date: nothing to say.
    let log = stdout(&t.bump(&[]));
    assert!(!log.contains("swan-lake: fast-forwarded"), "{log}");
}

#[test]
fn bump_lists_the_open_mrs_whose_base_lock_moved_with_how_to_refresh_them() {
    let t = Bump::new("bump-refresh");
    t.f.follow_pull_refs(COMMON);
    let work = t.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    // A local workspace holds swan-lake-common#6 and swan-lake#5, which
    // names it in its swl.toml.
    stdout(&t.f.swl(
        &work,
        &["start", "SL-0040-held", "swan-lake", "swan-lake-common@lib"],
    ));
    let ws = work.join("SL-0040-held");
    let held = "sl-0040-held";
    for (repo, dir, n) in [
        (COMMON, ws.join("swan-lake-common@lib"), 6),
        ("swan-lake", ws.join("swan-lake"), 5),
    ] {
        fs::write(dir.join("value.txt"), format!("{repo}-held")).unwrap();
        if repo == "swan-lake" {
            fs::write(
                dir.join("swl.toml"),
                "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 6\n",
            )
            .unwrap();
            t.f.git(&dir, &["add", "swl.toml"]);
        }
        // Without the sources' hooks, which refuse commits.
        t.f.git(
            &dir,
            &["-c", "core.hooksPath=/dev/null", "commit", "-qam", "held"],
        );
        t.f.git(&dir, &["push", "-q", "origin", held]);
        let head = t.f.git(&dir, &["rev-parse", "HEAD"]);
        t.f.git(
            &t.f.forge_repo(repo),
            &["update-ref", &format!("refs/pull/{n}/head"), &head],
        );
        t.f.api.set_pr(repo, n, "open", held, &head, None);
    }
    // nixos-config#7 and swan-lake-common#8, one change in no workspace.
    let away = "sl-0041-away";
    for (repo, n) in [("nixos-config", 7), (COMMON, 8)] {
        let head = t.f.commit_on_forge(repo, away, &format!("{repo}-away"));
        t.f.git(
            &t.f.forge_repo(repo),
            &["update-ref", &format!("refs/pull/{n}/head"), &head],
        );
        t.f.api.set_pr(repo, n, "open", away, &head, None);
    }
    // nixos-config#9, the lander's train MR of nixos-config: listed with no
    // step.
    let train = "swl-train/nixos-config";
    let head =
        t.f.commit_on_forge("nixos-config", train, "nixos-config-train");
    t.f.git(
        &t.f.forge_repo("nixos-config"),
        &["update-ref", "refs/pull/9/head", &head],
    );
    t.f.api
        .set_pr("nixos-config", 9, "draft", train, &head, None);
    let section =
        "swl bump: open MRs whose base flake.lock moved since their merge base (refresh them)\n";

    // Nothing moved any base's lock: no list.
    let log = stdout(&t.bump(&[]));
    assert!(log.contains("swl bump: nothing to bump"), "{log}");
    assert!(!log.contains(section), "{log}");

    // The bump moves common's master lock, but the promotion branch is the
    // owner's: the run stops at common, and lists common's open MRs.
    t.f.commit_on_forge("zwanenzang", "master", "z2");
    let common_stale = format!(
        "{section}├─ {} ({held}): swl refresh --workspace SL-0040-held\n└─ {} ({away}): swl \
         start --from {}, then swl refresh\n",
        mention(COMMON, 6),
        mention(COMMON, 8),
        mention("nixos-config", 7)
    );
    t.protect(COMMON, Some("current"));
    let out = t.bump(&[]);
    failed(&out, 3, "waits for the owner: promote: git -C");
    failed(&out, 3, &common_stale);
    t.protect(COMMON, None);

    // A dry run lists them too, after its plan.
    let log = stdout(&t.bump(&["--dry-run"]));
    assert!(
        log.contains(&format!(
            "└─ dry run, nothing was written; then: current has swan-lake-common master, and \
             its declared source too; then the bump MRs of nixos-config, swan-lake\n\
             {}",
            common_stale.trim_end()
        )),
        "{log}"
    );

    // swl status in the workspace agrees: common#6's CI tested the old
    // lock, so refresh comes first, for swan-lake#5 too.
    let status = stdout(&t.f.swl_env(
        &t.f.root,
        &["status", "--workspace", &ws.display().to_string()],
        &[("SWL_FJ_KEYS", &t.keys)],
    ));
    let row = |prefix: &str| {
        status
            .lines()
            .find(|l| {
                l.trim_start_matches(['│', '├', '└', '─', ' '])
                    .starts_with(prefix)
            })
            .unwrap_or_else(|| panic!("no row {prefix:?} in\n{status}"))
    };
    assert!(
        row("swan-lake ").ends_with("waits: anyone  next: swl refresh"),
        "{status}"
    );
    assert!(
        row("lib: swan-lake-common@lib ").ends_with("waits: anyone  next: swl refresh"),
        "{status}"
    );

    // The consumers' bump MRs wait for CI, so their bases did not move yet.
    let out = t.bump(&[]);
    failed(&out, 5, "waits for CI, then it merges");
    failed(&out, 5, &common_stale);

    // The bump MRs merge: the consumers' change MRs are listed too, after
    // the consumers' sections; the train MR as one, with no step.
    for c in CONSUMERS {
        t.f.api.set_status(c, &t.rev(c, BRANCH), "success");
    }
    let log = stdout(&t.bump(&[]));
    assert!(
        log.contains(&format!(
            "{section}├─ {} ({away}): swl start --from nixos-config#7, then swl refresh\n├─ {} \
             ({train}): a train MR: no step, the lander builds it again on its base\n├─ {} \
             ({held}): swl refresh --workspace SL-0040-held\n├─ {} ({held}): swl refresh \
             --workspace SL-0040-held\n└─ {} ({away}): swl start --from {}, then swl refresh\n\
             swl bump: nothing to bump",
            mention("nixos-config", 7),
            mention("nixos-config", 9),
            mention("swan-lake", 5),
            mention(COMMON, 6),
            mention(COMMON, 8),
            mention("nixos-config", 7)
        )),
        "{log}"
    );

    // Refreshed: listed no more.
    let out = t.f.swl_env(
        &t.f.root,
        &[
            "refresh",
            "--workspace",
            &ws.display().to_string(),
            "--timeout",
            "0",
        ],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    stdout(&out);
    let log = stdout(&t.bump(&[]));
    assert!(!log.contains("SL-0040-held"), "{log}");
    assert!(
        log.contains(&format!("{} (sl-0041-away)", mention("nixos-config", 7))),
        "{log}"
    );

    // An MR whose head cannot be fetched is a warning there; the run's
    // outcome stays.
    let gone = "1".repeat(40);
    t.f.api
        .set_pr(COMMON, 9, "open", "sl-0042-gone", &gone, None);
    let log = stdout(&t.bump(&[]));
    assert!(
        log.contains(&format!(
            "├─ {}: not checked (its head 111111111111 cannot be fetched from origin)\n",
            mention(COMMON, 9)
        )),
        "{log}"
    );
    assert!(log.contains("swl bump: nothing to bump"), "{log}");

    // swan-lake-common#8 as a running experiment, its branch locked as
    // common-next by nixos-config's base (which moves that base's lock):
    // not to refresh, a rebase would drop the revs the lock pins. Bump
    // would level it instead (a dry run: nixos-config's flake.nix does not
    // declare it).
    let away_head = t.rev(COMMON, away);
    t.f.lock_experiment_at("nixos-config", "common-next", Some(away), Some(&away_head));
    let log = stdout(&t.bump(&["--dry-run"]));
    assert!(
        log.contains(&format!(
            "{} ({away}): swl start --from nixos-config#7, then swl refresh",
            mention("nixos-config", 7)
        )),
        "{log}"
    );
    assert!(!log.contains("swan-lake-common#8"), "{log}");
    assert!(
        log.contains(&format!("swl bump: experiment {away}\n├─ master (")),
        "{log}"
    );
}

#[test]
fn bump_cancels_the_ci_runs_of_its_bump_mrs_once_they_have_landed() {
    let t = Bump::new("bump-cancel-ci");
    for c in CONSUMERS {
        t.f.set_cancel_after_merge(c, &["fork-pr.yaml"]);
    }
    t.f.commit_on_forge("zwanenzang", "master", "z2");
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#1 waits for CI, then it merges");
    failed(&out, 5, "nixos-config#1 waits for CI, then it merges");
    assert!(t.f.api.run_requests().is_empty(), "nothing has landed");
    let sl_tip = t.rev("swan-lake", BRANCH);
    let nc_tip = t.rev("nixos-config", BRANCH);
    t.f.api.add_run(
        "swan-lake",
        mr_run(51, "fork-pr.yaml", "running", 1, &sl_tip),
    );
    t.f.api.add_run(
        "swan-lake",
        mr_run(52, "fork-pr.yaml", "success", 1, &sl_tip),
    );
    t.f.api.add_run(
        "nixos-config",
        mr_run(61, "fork-pr.yaml", "waiting", 1, &nc_tip),
    );

    // swan-lake#1 merges on its schedule. A dry run says it would cancel
    // its run, and cancels nothing.
    t.f.api.set_status("swan-lake", &sl_tip, "success");
    assert_eq!(t.rev("swan-lake", "master"), sl_tip);
    let writes = t.f.api.writes().len();
    let log = stdout(&t.bump(&["--dry-run"]));
    assert!(
        log.contains(&format!(
            "swl bump: swan-lake\n├─ would cancel CI run 51 (fork-pr.yaml) of {}\n└─ common is at",
            mention("swan-lake", 1)
        )),
        "{log}"
    );
    assert_eq!(t.f.api.writes().len(), writes, "{:?}", t.f.api.writes());
    assert_eq!(t.f.api.run_status("swan-lake", 51), "running");

    // The rerun cancels it; nixos-config#1 still waits for CI.
    let out = t.bump(&[]);
    failed(&out, 5, "nixos-config#1 waits for CI, then it merges");
    assert!(
        out_text(&out).contains(&format!(
            "swl bump: swan-lake\n├─ cancel CI run 51 (fork-pr.yaml) of {}\n└─ common is at",
            mention("swan-lake", 1)
        )),
        "{}",
        text(&out)
    );
    assert_eq!(t.f.api.run_status("swan-lake", 51), "cancelled");
    assert_eq!(t.f.api.run_status("swan-lake", 52), "success");
    assert_eq!(t.f.api.run_status("nixos-config", 61), "waiting");

    // nixos-config#1 turns green without the event that would merge it on
    // its schedule: bump merges it now, and cancels its run. swan-lake has
    // nothing left to cancel.
    t.f.api
        .set_status_without_event("nixos-config", &nc_tip, "success");
    let log = stdout(&t.bump(&[]));
    assert!(
        log.contains(
            "├─ nixos-config#1 is merged\n├─ cancel CI run 61 (fork-pr.yaml) of nixos-config#1\n"
        ),
        "{log}"
    );
    assert!(!log.contains("cancel CI run 51"), "{log}");
    assert_eq!(t.f.api.run_status("nixos-config", 61), "cancelled");
    let cancels: Vec<String> =
        t.f.api
            .run_requests()
            .into_iter()
            .filter(|r| r.starts_with("POST "))
            .collect();
    assert_eq!(
        cancels,
        [
            "POST /api/v1/repos/binarin/swan-lake/actions/runs/51/cancel",
            "POST /api/v1/repos/binarin/nixos-config/actions/runs/61/cancel",
        ]
    );
}

#[test]
fn bump_cancels_the_ci_runs_of_a_landed_bump_mr_when_common_has_moved_on_since() {
    let t = Bump::new("bump-cancel-ci-moved");
    t.f.set_cancel_after_merge("swan-lake", &["fork-pr.yaml"]);
    t.f.commit_on_forge("zwanenzang", "master", "z2");
    failed(&t.bump(&[]), 5, "swan-lake#1 waits for CI, then it merges");
    let tip = t.rev("swan-lake", BRANCH);
    t.f.api
        .add_run("swan-lake", mr_run(81, "fork-pr.yaml", "running", 1, &tip));

    // swan-lake#1 merges on its schedule, then common moves on before bump
    // reruns: the rerun cancels its run, and bumps swan-lake again.
    t.f.api.set_status("swan-lake", &tip, "success");
    assert_eq!(t.rev("swan-lake", "master"), tip);
    t.f.commit_on_forge("zwanenzang", "master", "z3");
    let out = t.bump(&[]);
    assert!(
        out_text(&out).contains(&format!(
            "swl bump: swan-lake\n├─ cancel CI run 81 (fork-pr.yaml) of {}\n",
            mention("swan-lake", 1)
        )),
        "{}",
        text(&out)
    );
    assert_eq!(t.f.api.run_status("swan-lake", 81), "cancelled");
    let second = t.rev(COMMON, "master");
    let tip = t.rev("swan-lake", BRANCH);
    assert_eq!(t.locked("swan-lake", &tip, "lib"), second);
}

/// Common's flake on an experiment's branch: zwanenzang at the experiment's
/// fork branch `swan-lake-next/x`, as SL-108 has nixpkgs at
/// `swan-lake-next/nixos-26.11`.
const COMMON_ON_NEXT: &str = r#"{
  inputs.zwanenzang.url = "git+file://@FORGE@/binarin/zwanenzang?ref=swan-lake-next/x";
  outputs = { self, zwanenzang }: {
    value = builtins.readFile ./value.txt;
    zw = zwanenzang.value;
  };
}
"#;

/// A consumer that runs experiments as the real swan-lake does: `common`
/// at the promotion branch, `common-next` at `@NEXT@` (an experiment's
/// branch, or `current` for the idle slot), `common-next-x` at `@X@`;
/// `SWL_ALLOW_FILE_URLS` lets their `git+file:` URLs pass the pin policy.
const CONSUMER_WITH_NEXT: &str = r#"{
  inputs.common.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
  inputs.common-next.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=@NEXT@";
  @X_INPUT@
  outputs = { self, common, ... }: {
    value = builtins.readFile ./value.txt + "+" + common.value;
  };
}
"#;

impl Bump {
    /// `repo`'s flake.nix on the forge's master replaced by `flake`, locked.
    fn declare(&self, repo: &str, flake: &str) {
        let dir = self.f.clone_elsewhere(repo, &format!("declare-{repo}"));
        let flake = flake.replace("@FORGE@", &self.f.forge.display().to_string());
        fs::write(dir.join("flake.nix"), flake).unwrap();
        stdout(&self.f.nix(&dir, &["flake", "lock"]));
        self.f
            .git(&dir, &["commit", "-qam", "declare the experiments"]);
        self.f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
        fs::remove_dir_all(dir).unwrap();
    }

    /// swan-lake running common-next at `next` (and common-next-x at `x`).
    fn declare_next(&self, next: &str, x: Option<&str>) {
        let x_input = x.map_or(String::new(), |x| {
            format!(
                "inputs.common-next-x.url = \"git+file://@FORGE@/binarin/swan-lake-common?ref={x}\";"
            )
        });
        self.declare(
            "swan-lake",
            &CONSUMER_WITH_NEXT
                .replace("@NEXT@", next)
                .replace("@X_INPUT@", &x_input),
        );
    }

    /// An experiment's branch of common, from master: a commit of `file`
    /// with `value`, and with `flake` (relocked) when given; its head.
    fn experiment(&self, branch: &str, flake: Option<&str>, file: &str, value: &str) -> String {
        let dir = self
            .f
            .clone_elsewhere(COMMON, &format!("experiment-{branch}"));
        self.f.git(&dir, &["checkout", "-qb", branch]);
        if let Some(flake) = flake {
            let flake = flake.replace("@FORGE@", &self.f.forge.display().to_string());
            fs::write(dir.join("flake.nix"), flake).unwrap();
            stdout(&self.f.nix(&dir, &["flake", "lock"]));
        }
        fs::write(dir.join(file), value).unwrap();
        self.f.git(&dir, &["add", "-A"]);
        self.f
            .git(&dir, &["commit", "-qm", &format!("{branch}: {value}")]);
        self.f.git(&dir, &["push", "-q", "origin", branch]);
        fs::remove_dir_all(dir).unwrap();
        self.rev(COMMON, branch)
    }

    fn subject(&self, repo: &str, rev: &str) -> String {
        self.f
            .git(&self.f.forge_repo(repo), &["log", "-1", "--format=%s", rev])
    }

    /// `swl check --event mr` on `repo`'s bump branch: its log.
    fn check_bump_mr(&self, repo: &str) -> String {
        let mr = self.clone_at(repo, BRANCH, &format!("check-{repo}"));
        let out = self.f.swl_env(
            &mr,
            &["check", "--event", "mr", "--base", "origin/master"],
            &[("SWL_ALLOW_FILE_URLS", "1")],
        );
        let log = stdout(&out);
        fs::remove_dir_all(mr).unwrap();
        log
    }
}

#[test]
fn bump_levels_a_running_experiment_and_moves_its_input() {
    let t = Bump::new("bump-experiment");
    let branch = "sl-0145-exp";
    let x1 = t.f.commit_on_forge("zwanenzang", "swan-lake-next/x", "x1");
    let e1 = t.experiment(branch, Some(COMMON_ON_NEXT), "exp.txt", "e1");
    assert_eq!(t.locked(COMMON, &e1, "zwanenzang"), x1);
    t.declare_next(branch, None);
    let c1 = t.rev(COMMON, "master");
    let sl = t.rev("swan-lake", "master");
    assert_eq!(t.locked("swan-lake", &sl, "common"), c1);
    assert_eq!(t.locked("swan-lake", &sl, "common-next"), e1);
    // Common's zwanenzang moves on, and so does the experiment's.
    let z2 = t.f.commit_on_forge("zwanenzang", "master", "z2");
    let x2 = t.f.commit_on_forge("zwanenzang", "swan-lake-next/x", "x2");

    // A dry run stops at common's bump, and says the experiment follows.
    let refs = t.forge_refs();
    let log = stdout(&t.bump(&["--dry-run"]));
    assert!(
        log.contains(&format!(
            "dry run, nothing was written; then: promote current, wait for its declared \
             source; then level {branch} with it; then the bump MRs of nixos-config, swan-lake"
        )),
        "{log}"
    );
    assert_eq!(t.forge_refs(), refs);

    // Common bumped and promoted; the experiment levelled: master merged
    // into its branch (their locks conflict on zwanenzang, which the
    // branch declares otherwise: the branch's stays), then its zwanenzang
    // moved forward on its fork branch; pushed; the consumers' bump MRs.
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#1 waits for CI");
    let bumped = t.rev(COMMON, "master");
    assert_eq!(t.locked(COMMON, &bumped, "zwanenzang"), z2);
    let e2 = t.rev(COMMON, branch);
    let merge = t.rev(COMMON, &format!("{branch}^"));
    assert_eq!(t.rev(COMMON, &format!("{merge}^1")), e1);
    assert_eq!(t.rev(COMMON, &format!("{merge}^2")), bumped);
    assert_eq!(
        t.subject(COMMON, &merge),
        format!("Merge master ({}) into {branch}", short(&bumped))
    );
    assert_eq!(t.locked(COMMON, &merge, "zwanenzang"), x1);
    assert_eq!(t.subject(COMMON, &e2), "swl: bump zwanenzang");
    assert_eq!(t.locked(COMMON, &e2, "zwanenzang"), x2);
    let mut c = std::process::Command::new("git");
    t.f.env(&mut c, &t.f.base_path);
    let conflicts = c
        .arg("-C")
        .arg(t.f.forge_repo(COMMON))
        .args(["merge-tree", "--write-tree", "--name-only", "--no-messages"])
        .args([&e1, &bumped])
        .output()
        .unwrap();
    assert_eq!(conflicts.status.code(), Some(1), "a conflict");
    assert!(String::from_utf8_lossy(&conflicts.stdout).ends_with("\nflake.lock\n"));
    for want in [
        format!(
            "swl bump: experiment {branch}\n├─ master ({}) is not in it at {}: merge it\n",
            short(&bumped),
            short(&e1)
        ),
        format!(
            "├─ zwanenzang {} -> {} (swan-lake-next/x)\n",
            short(&x1),
            short(&x2)
        ),
        format!("├─ pushed {} to {branch}\n", short(&e2)),
        format!(
            "└─ level with master at {}, at {}\n",
            short(&bumped),
            short(&e2)
        ),
    ] {
        assert!(
            out_text(&out).contains(&want),
            "{want:?} in\n{}",
            text(&out)
        );
    }
    // swan-lake's bump MR moves common and common-next; nixos-config's lib.
    let tip = t.rev("swan-lake", BRANCH);
    assert_eq!(t.locked("swan-lake", &tip, "common"), bumped);
    assert_eq!(t.locked("swan-lake", &tip, "common-next"), e2);
    let title = format!(
        "swl: bump common to {}, common-next to {}",
        short(&bumped),
        short(&e2)
    );
    assert_eq!(t.subject("swan-lake", &tip), title);
    let post =
        t.f.api
            .writes()
            .into_iter()
            .find(|w| w.starts_with("POST /api/v1/repos/binarin/swan-lake/pulls "))
            .unwrap();
    assert!(post.contains(&title), "{post}");
    assert!(
        post.contains(&format!(
            "Moves common-next to {}, the head of the running experiment {branch}, level with \
             it.",
            short(&e2)
        )),
        "{post}"
    );
    assert_eq!(t.locked("nixos-config", BRANCH, "lib"), bumped);
    let log = t.check_bump_mr("swan-lake");
    assert!(log.contains("common-next: forward move"), "{log}");
    assert!(log.contains("MR checks passed"), "{log}");
    t.no_worktrees_left();

    // A rerun finds the experiment level, and writes nothing.
    let refs = t.forge_refs();
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#1 waits for CI");
    assert!(
        out_text(&out).contains(&format!(
            "swl bump: experiment {branch}\n├─ up to date: zwanenzang\n└─ level with master at \
             {}, at {}\n",
            short(&bumped),
            short(&e2)
        )),
        "{}",
        text(&out)
    );
    assert_eq!(t.forge_refs(), refs);

    // The bump MRs merge; then nothing is left to bump.
    for c in CONSUMERS {
        t.f.api.set_status(c, &t.rev(c, BRANCH), "success");
    }
    let log = stdout(&t.bump(&[]));
    assert!(
        log.contains(&format!(
            "swl bump: swan-lake\n└─ common is at {} already, common-next at {}\n",
            short(&bumped),
            short(&e2)
        )),
        "{log}"
    );
    assert!(log.contains("swl bump: nothing to bump"), "{log}");
    assert_eq!(t.rev(COMMON, branch), e2);
    t.no_worktrees_left();

    // The experiment's fork branch moves again: that alone is a bump, of
    // the branch and of swan-lake's common-next.
    let x3 = t.f.commit_on_forge("zwanenzang", "swan-lake-next/x", "x3");
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#2 waits for CI");
    let e3 = t.rev(COMMON, branch);
    assert_eq!(t.rev(COMMON, &format!("{e3}^")), e2);
    assert_eq!(t.locked(COMMON, &e3, "zwanenzang"), x3);
    let tip = t.rev("swan-lake", BRANCH);
    assert_eq!(t.locked("swan-lake", &tip, "common"), bumped);
    assert_eq!(t.locked("swan-lake", &tip, "common-next"), e3);
    assert!(
        out_text(&out).contains(&format!(
            "swl bump: swan-lake\n├─ push swan-lake's bump of common-next to {} as origin's \
             swl-bump-common\n",
            short(&e3)
        )),
        "{}",
        text(&out)
    );
    assert!(out_text(&out).contains("swl bump: nixos-config\n└─ common is at"));
    // Its description names only common-next, and swl check accepts it.
    let post =
        t.f.api
            .writes()
            .into_iter()
            .rfind(|w| w.starts_with("POST /api/v1/repos/binarin/swan-lake/pulls "))
            .unwrap();
    assert!(
        post.contains(&format!(
            "swl: bump common to {}, common-next to {}",
            short(&bumped),
            short(&e3)
        )),
        "{post}"
    );
    assert!(
        post.contains(&format!("\"body\":\"Moves common-next to {}, ", short(&e3))),
        "{post}"
    );
    assert!(!post.contains("Moves common to"), "{post}");
    let log = t.check_bump_mr("swan-lake");
    assert!(log.contains("common-next: forward move"), "{log}");
    assert!(!log.contains("common: forward move"), "{log}");
    assert!(log.contains("MR checks passed"), "{log}");
}

#[test]
fn bump_stops_a_conflicting_experiment_and_goes_on_with_the_rest() {
    let t = Bump::new("bump-experiment-conflict");
    let (clash, calm) = ("sl-0145-clash", "sl-0145-calm");
    let clash1 = t.experiment(clash, None, "value.txt", "clash");
    let calm1 = t.experiment(calm, None, "calm.txt", "calm");
    t.declare_next(clash, Some(calm));
    // A landing changes value.txt too, and is promoted.
    let c2 = t.f.commit_on_forge(COMMON, "master", "c2");
    t.f.git(
        &t.f.forge_repo(COMMON),
        &["update-ref", "refs/heads/current", &c2],
    );
    let stopped = format!(
        "waits for anyone: {clash}: merging master ({}) into it at {} conflicts in value.txt; \
         swl bump resolves a conflict in flake.lock alone: merge {} into {clash} by hand, push \
         it, then rerun swl bump",
        short(&c2),
        short(&clash1),
        short(&c2)
    );

    // A dry run tells it all, and writes nothing.
    let refs = t.forge_refs();
    let log = stdout(&t.bump(&["--dry-run"]));
    for want in [
        format!("swl bump: experiment {clash}\n└─ {stopped}"),
        format!(
            "swl bump: experiment {calm}\n├─ master ({}) is not in it at {}: merge it\n├─ would \
             merge master ({}) into {calm} at {}, its flake.lock relocked, and push it to \
             origin's {calm} (fast-forward)\n└─ dry run, nothing was written; then: the bump \
             MRs move common-next-x of swan-lake to its new head",
            short(&c2),
            short(&calm1),
            short(&c2),
            short(&calm1)
        ),
        format!(
            "├─ common-next stays at {}: {clash} is not level\n├─ would push swan-lake's bump \
             of common to {}, common-next-x to the levelled head of {calm} as origin's \
             swl-bump-common",
            short(&clash1),
            short(&c2)
        ),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    assert_eq!(t.forge_refs(), refs);

    // zwanenzang moves on: common's bump takes it, and so does the calm
    // experiment, which declares it as master does, through its merge.
    // The run: the clashing experiment waits for anyone, untouched; the
    // other is levelled, and the consumers bumped.
    let z2 = t.f.commit_on_forge("zwanenzang", "master", "z2");
    let out = t.bump(&[]);
    let bumped = t.rev(COMMON, "master");
    assert_eq!(t.rev(COMMON, &format!("{bumped}^")), c2);
    let stopped = stopped.replace(short(&c2), short(&bumped));
    failed(&out, 4, &stopped);
    failed(&out, 4, "swan-lake#1 waits for CI");
    failed(
        &out,
        4,
        &format!(
            "├─ master ({}) is not in it at {}: merge it, with master's zwanenzang\n",
            short(&bumped),
            short(&calm1)
        ),
    );
    assert_eq!(t.rev(COMMON, clash), clash1);
    let calm2 = t.rev(COMMON, calm);
    assert_eq!(t.rev(COMMON, &format!("{calm2}^1")), calm1);
    assert_eq!(t.rev(COMMON, &format!("{calm2}^2")), bumped);
    assert_eq!(t.locked(COMMON, &calm2, "zwanenzang"), z2);
    let body = t.f.git(
        &t.f.forge_repo(COMMON),
        &["log", "-1", "--format=%b", &calm2],
    );
    assert!(body.contains("zwanenzang: "), "{body}");
    let tip = t.rev("swan-lake", BRANCH);
    assert_eq!(t.locked("swan-lake", &tip, "common"), bumped);
    assert_eq!(t.locked("swan-lake", &tip, "common-next"), clash1);
    assert_eq!(t.locked("swan-lake", &tip, "common-next-x"), calm2);
    assert_eq!(
        t.subject("swan-lake", &tip),
        format!(
            "swl: bump common to {}, common-next-x to {}",
            short(&bumped),
            short(&calm2)
        )
    );
    assert_eq!(t.locked("nixos-config", BRANCH, "lib"), bumped);
    t.no_worktrees_left();
}

#[test]
fn bump_moves_the_idle_slot_with_common() {
    let t = Bump::new("bump-idle");
    // swan-lake's common-next is idle: declared at the promotion branch.
    t.declare_next("current", None);
    let z2 = t.f.commit_on_forge("zwanenzang", "master", "z2");
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#1 waits for CI");
    let bumped = t.rev(COMMON, "master");
    assert_eq!(t.locked(COMMON, &bumped, "zwanenzang"), z2);
    assert!(!out_text(&out).contains("experiment"), "{}", text(&out));
    let tip = t.rev("swan-lake", BRANCH);
    assert_eq!(t.locked("swan-lake", &tip, "common"), bumped);
    assert_eq!(t.locked("swan-lake", &tip, "common-next"), bumped);
    assert_eq!(
        t.subject("swan-lake", &tip),
        format!(
            "swl: bump common to {}, common-next to {}",
            short(&bumped),
            short(&bumped)
        )
    );
    let log = t.check_bump_mr("swan-lake");
    assert!(log.contains("common-next: forward move"), "{log}");
    assert!(log.contains("MR checks passed"), "{log}");
}

#[test]
fn bump_waits_for_nobody_when_the_experiment_branch_moves_before_its_push() {
    let t = Bump::new("bump-experiment-race");
    let branch = "sl-0145-race";
    let e1 = t.experiment(branch, None, "exp.txt", "e1");
    t.declare_next(branch, None);
    let c2 = t.f.commit_on_forge(COMMON, "master", "c2");
    let common = t.f.forge_repo(COMMON);
    t.f.git(&common, &["update-ref", "refs/heads/current", &c2]);
    // Someone pushes to the branch while bump relocks its merge.
    let other = t.f.git(
        &common,
        &[
            "commit-tree",
            "-p",
            &e1,
            "-m",
            "elsewhere",
            &format!("{e1}^{{tree}}"),
        ],
    );
    let out = t.bump_racing(
        COMMON,
        &format!(
            "git -C {} update-ref refs/heads/{branch} {other}",
            common.display()
        ),
    );
    failed(
        &out,
        5,
        &format!(
            "waits for nobody: {branch}: origin's {branch} moved since it was fetched; rerun swl \
             bump"
        ),
    );
    assert_eq!(t.rev(COMMON, branch), other);
    // The consumers go on without it: common-next stays.
    let tip = t.rev("swan-lake", BRANCH);
    assert_eq!(t.locked("swan-lake", &tip, "common"), c2);
    assert_eq!(t.locked("swan-lake", &tip, "common-next"), e1);
    t.no_worktrees_left();
    // A rerun merges into the moved branch.
    failed(&t.bump(&[]), 5, "swan-lake#1 waits for CI");
    let e2 = t.rev(COMMON, branch);
    assert_eq!(t.rev(COMMON, &format!("{e2}^1")), other);
    assert_eq!(t.rev(COMMON, &format!("{e2}^2")), c2);
    assert_eq!(t.locked("swan-lake", BRANCH, "common-next"), e2);
}

#[test]
fn bump_fast_forwards_an_experiment_that_master_has_and_stops_a_rewritten_one() {
    let t = Bump::new("bump-experiment-ff");
    let branch = "sl-0145-ff";
    let common = t.f.forge_repo(COMMON);
    let c1 = t.rev(COMMON, "master");
    // A branch with no commits of its own: master has it.
    t.f.git(
        &common,
        &["update-ref", &format!("refs/heads/{branch}"), &c1],
    );
    t.declare_next(branch, None);
    let c2 = t.f.commit_on_forge(COMMON, "master", "c2");
    t.f.git(&common, &["update-ref", "refs/heads/current", &c2]);
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#1 waits for CI");
    assert_eq!(t.rev(COMMON, branch), c2, "fast-forwarded, no merge commit");
    for want in [
        format!(
            "swl bump: experiment {branch}\n├─ master ({}) has it at {}: fast-forward it\n",
            short(&c2),
            short(&c1)
        ),
        format!(
            "├─ fast-forward {branch} from {} to master ({}), and push it to origin's {branch} \
             (fast-forward)\n",
            short(&c1),
            short(&c2)
        ),
    ] {
        assert!(
            out_text(&out).contains(&want),
            "{want:?} in\n{}",
            text(&out)
        );
    }
    let tip = t.rev("swan-lake", BRANCH);
    assert_eq!(t.locked("swan-lake", &tip, "common"), c2);
    assert_eq!(t.locked("swan-lake", &tip, "common-next"), c2);
    for c in CONSUMERS {
        t.f.api.set_status(c, &t.rev(c, BRANCH), "success");
    }
    assert!(stdout(&t.bump(&[])).contains("swl bump: nothing to bump"));

    // The branch is rewritten: it no longer has c2, which swan-lake locks.
    // Bump does not merge into it: that waits for anyone.
    let rewritten = t.f.git(
        &common,
        &[
            "commit-tree",
            "-p",
            &c1,
            "-m",
            "rewritten",
            &format!("{c1}^{{tree}}"),
        ],
    );
    t.f.git(
        &common,
        &["update-ref", &format!("refs/heads/{branch}"), &rewritten],
    );
    let refs = t.forge_refs();
    let out = t.bump(&[]);
    failed(
        &out,
        4,
        &format!(
            "waits for anyone: {branch} at {} does not contain {}, which common-next of \
             swan-lake locks: swl bump levels an experiment by merging only; push the branch so \
             that it contains {}, then rerun swl bump",
            short(&rewritten),
            short(&c2),
            short(&c2)
        ),
    );
    failed(
        &out,
        4,
        &format!(
            "swl bump: swan-lake\n├─ common-next stays at {}: {branch} is not level\n└─ common \
             is at {} already\n",
            short(&c2),
            short(&c2)
        ),
    );
    assert_eq!(t.forge_refs(), refs);
}

#[test]
fn bump_keeps_an_experiments_input_that_master_left_behind() {
    let t = Bump::new("bump-experiment-ahead");
    let branch = "sl-0145-ahead";
    let c1 = t.rev(COMMON, "master");
    let z1 = t.locked(COMMON, &c1, "zwanenzang");
    let z2 = t.f.commit_on_forge("zwanenzang", "master", "z2");
    // The experiment moves zwanenzang, declared as master declares it,
    // ahead of master.
    let dir = t.f.clone_elsewhere(COMMON, "experiment-ahead");
    t.f.git(&dir, &["checkout", "-qb", branch]);
    stdout(&t.f.nix(&dir, &["flake", "update", "zwanenzang"]));
    fs::write(dir.join("ahead.txt"), "ahead").unwrap();
    t.f.git(&dir, &["add", "-A"]);
    t.f.git(&dir, &["commit", "-qm", "ahead"]);
    t.f.git(&dir, &["push", "-q", "origin", branch]);
    let e1 = t.rev(COMMON, branch);
    assert_eq!(t.locked(COMMON, &e1, "zwanenzang"), z2);
    t.declare_next(branch, None);
    // zwanenzang's master is rewritten, so master's bump leaves it at z1;
    // a promoted landing needs merging into the experiment.
    let zw = t.f.forge_repo("zwanenzang");
    let orphan = t.f.git(
        &zw,
        &["commit-tree", "-m", "orphan", &format!("{z1}^{{tree}}")],
    );
    t.f.git(&zw, &["update-ref", "refs/heads/master", &orphan]);
    let c2 = t.f.commit_on_forge(COMMON, "master", "c2");
    t.f.git(
        &t.f.forge_repo(COMMON),
        &["update-ref", "refs/heads/current", &c2],
    );
    let out = t.bump(&[]);
    failed(&out, 5, "swan-lake#1 waits for CI");
    assert_eq!(t.rev(COMMON, "master"), c2);
    assert_eq!(t.locked(COMMON, &c2, "zwanenzang"), z1);
    // Master left zwanenzang since the merge base: the branch's z2 stays,
    // not back to master's z1.
    let e2 = t.rev(COMMON, branch);
    assert_eq!(t.rev(COMMON, &format!("{e2}^1")), e1);
    assert_eq!(t.rev(COMMON, &format!("{e2}^2")), c2);
    assert_eq!(t.locked(COMMON, &e2, "zwanenzang"), z2);
    failed(
        &out,
        5,
        &format!(
            "├─ master ({}) is not in it at {}: merge it\n",
            short(&c2),
            short(&e1)
        ),
    );
    assert_eq!(t.locked("swan-lake", BRANCH, "common-next"), e2);
}

#[test]
fn bump_follow_waits_for_the_bump_mrs_ci_in_process() {
    let t = Bump::new("bump-follow");
    t.f.commit_on_forge("zwanenzang", "master", "z2");
    // Common is bumped and promoted; the bump MRs wait for CI, and the
    // run with them, until it is green.
    let (out, log) = t.follow_until_the_bump_mrs_wait(&[
        "bump",
        "--follow",
        "--interval",
        "1",
        "--timeout",
        "120",
    ]);
    let bumped = t.rev(COMMON, "master");
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    assert!(
        log.starts_with("swl bump: following bump for up to 2m00s, looking every 1s\n"),
        "{log}"
    );
    // Merged on their CI, by the forge or by the next run.
    let (_, after) = log.rsplit_once("waits for CI, then it merges").unwrap();
    assert!(
        after.contains("\nswl bump: nothing to bump\n")
            || after.contains(&format!(
                "\nswl bump: done: nixos-config, swan-lake lock common at {}\n",
                short(&bumped)
            )),
        "{log}"
    );
    // The stop messages name nothing to rerun: the loop does it.
    assert!(
        log.contains("swan-lake#1 waits for CI, then it merges (merge when checks succeed)\n"),
        "{log}"
    );
    assert!(!log.contains("rerun swl"), "{log}");
    // The summary: the bump's row with its progress summary, then its
    // parts' sub-rows, indented under it.
    let summary: Vec<String> = log
        .rsplit_once("\nswl bump: after ")
        .unwrap()
        .1
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(summary.len(), 6, "{log}");
    assert!(summary[1].starts_with("bump done "), "{log}");
    assert!(summary[1].ends_with(" 2/2 consumers merged"), "{log}");
    assert!(summary[2].starts_with("common relock done "), "{log}");
    assert!(summary[3].starts_with("common promotion merged "), "{log}");
    // The consumers, whose bump MRs the earlier runs saw open, merged.
    assert!(summary[4].starts_with("nixos-config#1 merged "), "{log}");
    assert!(summary[5].starts_with("swan-lake#1 merged "), "{log}");
    for c in CONSUMERS {
        let master = t.rev(c, "master");
        assert_eq!(t.locked(c, &master, "lib"), bumped);
    }
}

/// A bump stopped between its relock of common's master and its
/// promotion leaves no consumer behind the promotion branch, but master
/// ahead of it: `ls` and `status` say so, and the bump at the end of a
/// followed land runs (and promotes it) rather than finding nothing to
/// bump.
#[test]
fn a_bump_relocked_on_master_but_not_promoted_is_shown_and_finished_by_a_followed_land() {
    let t = Bump::new("bump-unpromoted");
    let env = [
        ("SWL_FJ_KEYS", t.keys.as_str()),
        ("SWL_ALLOW_FILE_URLS", "1"),
    ];
    let c1 = t.rev(COMMON, "master");
    t.f.commit_on_forge("zwanenzang", "master", "z2");
    t.protect(COMMON, Some("current"));
    failed(&t.bump(&[]), 3, "promote: git -C");
    let bumped = t.rev(COMMON, "master");
    assert_eq!(t.rev(COMMON, "current"), c1);
    t.protect(COMMON, None);
    let line = format!(
        "current at {} is behind common's master at {} by 1 (swl bump promotes them)",
        &c1[..7],
        &bumped[..7]
    );

    let ls = stdout(&t.f.swl_env(&t.f.root, &["ls"], &env));
    assert!(ls.contains(&format!("\n{line}\n")), "{ls}");
    assert!(!ls.contains("consumers behind"), "{ls}");
    let work = t.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&t.f.swl_env(&work, &["start", "SL-0001-x", "swan-lake"], &env));
    let status = stdout(&t.f.swl_env(&work.join("SL-0001-x"), &["status"], &env));
    assert!(status.contains(&format!("\n{line}\n")), "{status}");

    // A landed consumer MR, followed: nothing to land, then the bump.
    let head = t.rev("swan-lake", "master");
    t.f.git(
        &t.f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/9/head", &head],
    );
    t.f.api
        .set_pr("swan-lake", 9, "merged", "sl-0009-x", &head, Some(&head));
    let (out, log) = t.follow_until_the_bump_mrs_wait(&[
        "land",
        "--foreground",
        "swan-lake#9",
        "--follow",
        "--timeout",
        "120",
        "--interval",
        "1",
    ]);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    assert!(log.contains(&format!("swl land: {line}\n")), "{log}");
    assert!(!log.contains("no consumer is behind"), "{log}");
    assert!(log.contains("├─ promoted current to "), "{log}");
    assert_eq!(t.rev(COMMON, "current"), bumped, "{log}{}", text(&out));
}

/// Common's master ahead of the promotion branch with a commit that is
/// not `swl bump`'s own (pushed by hand): `ls` and `status` say it is not
/// promoted and name `swl promote`, and a followed land does not bump for
/// it, which `swl bump` would refuse.
#[test]
fn a_commit_on_masters_not_swl_bumps_is_shown_for_swl_promote_and_not_bumped_by_a_followed_land() {
    let t = Bump::new("bump-unpromoted-foreign");
    let env = [
        ("SWL_FJ_KEYS", t.keys.as_str()),
        ("SWL_ALLOW_FILE_URLS", "1"),
    ];
    let c1 = t.rev(COMMON, "master");
    let pushed = t.f.commit_on_forge(COMMON, "master", "by hand");
    let line = format!(
        "current at {} is behind common's master at {} by 1, not promoted (swl promote {})",
        &c1[..7],
        &pushed[..7],
        &pushed[..7]
    );

    let ls = stdout(&t.f.swl_env(&t.f.root, &["ls"], &env));
    assert!(ls.contains(&format!("\n{line}\n")), "{ls}");
    assert!(!ls.contains("swl bump promotes them"), "{ls}");
    let work = t.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&t.f.swl_env(&work, &["start", "SL-0001-x", "swan-lake"], &env));
    let status = stdout(&t.f.swl_env(&work.join("SL-0001-x"), &["status"], &env));
    assert!(status.contains(&format!("\n{line}\n")), "{status}");

    // A landed consumer MR, followed: nothing to land, and nothing to bump.
    let head = t.rev("swan-lake", "master");
    t.f.git(
        &t.f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/9/head", &head],
    );
    t.f.api
        .set_pr("swan-lake", 9, "merged", "sl-0009-x", &head, Some(&head));
    let out = t.f.swl_env(
        &t.f.root,
        &[
            "land",
            "--foreground",
            "swan-lake#9",
            "--follow",
            // It ends once it finds nothing to bump; the deadline only
            // stops a hung run, and a short one can come on a loaded
            // machine before the bump has begun.
            "--timeout",
            "120",
            "--interval",
            "1",
        ],
        &env,
    );
    let log = out_text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}{}", text(&out));
    assert!(log.contains(&format!("swl land: {line}\n")), "{log}");
    assert!(
        log.contains(&format!(
            "swl land: no consumer is behind current at {}: nothing to bump",
            &c1[..12]
        )),
        "{log}"
    );
    assert_eq!(t.rev(COMMON, "current"), c1, "{log}");
}
