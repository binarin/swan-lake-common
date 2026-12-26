//! `swl status` on a disposable forge, through every stage of one change:
//! local, needs publish, pushed, MR open, CI, merged, promoted, landing
//! pushed and landed; with and without an fj login for the private consumer,
//! and `--from` without a workspace.

mod support;

use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use support::{Forge, link, mention, mr_url, stdout, visible_text};

/// A line of the status without its tree glyphs.
fn unglyphed(line: &str) -> &str {
    line.trim_start_matches(['│', '├', '└', '─', ' '])
}

/// The status row of `name`: its line without the tree glyphs and the input
/// path label, the columns' padding collapsed to two spaces: `<name>
/// <stage>  waits: <who>  next: <step>`.
fn row(out: &str, name: &str) -> String {
    let want = format!("{name}  ");
    for l in out.lines() {
        let mut l = unglyphed(l).to_string();
        while l.contains("   ") {
            l = l.replace("   ", "  ");
        }
        if let Some((path, rest)) = l.split_once(": ")
            && !path.contains(' ')
            && rest.starts_with(&want)
        {
            return rest.to_string();
        }
        if l.starts_with(&want) {
            return l;
        }
    }
    panic!("no row {name:?} in\n{out}")
}

/// The first detail line that starts with `prefix`, without the glyphs.
fn detail<'a>(out: &'a str, prefix: &str) -> &'a str {
    out.lines()
        .map(unglyphed)
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("no line starting with {prefix:?} in\n{out}"))
}

fn assert_row(out: &str, name: &str, stage: &str, next: &str, waits: &str) {
    let r = row(out, name);
    assert!(
        r.starts_with(&format!("{name}  {stage}  waits: {waits}  next: ")),
        "stage and waits of {name}: want {stage:?}, {waits:?} in {r:?}\n{out}"
    );
    assert!(
        r.contains(next),
        "next of {name}: want {next:?} in {r:?}\n{out}"
    );
}

struct Change {
    f: Forge,
    ws: std::path::PathBuf,
    consumer: std::path::PathBuf,
    common: std::path::PathBuf,
    keys: String,
}

impl Change {
    fn status(&self, login: bool) -> String {
        let ws = self.ws.display().to_string();
        let args = ["status", "--workspace", &ws];
        let out = if login {
            self.f
                .swl_env(&self.f.root, &args, &[("SWL_FJ_KEYS", &self.keys)])
        } else {
            self.f.swl(&self.f.root, &args)
        };
        // The token never reaches the output.
        assert!(
            !support::text(&out).contains(support::TOKEN),
            "{}",
            support::text(&out)
        );
        stdout(&out)
    }

    fn status_from(&self, from: &str) -> String {
        stdout(&self.f.swl_env(
            &self.f.root,
            &["status", "--from", from],
            &[("SWL_FJ_KEYS", &self.keys)],
        ))
    }

    /// `swl ls`'s line of the workspace and the MR lines below it, the
    /// padding collapsed to one space.
    fn ls(&self) -> Vec<String> {
        let ls = stdout(
            &self
                .f
                .swl_env(&self.f.root, &["ls"], &[("SWL_FJ_KEYS", &self.keys)]),
        );
        let collapse = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut lines = ls.lines().skip_while(|l| !l.starts_with("  SL-0010-x"));
        let mut out: Vec<String> = lines.next().map(collapse).into_iter().collect();
        out.extend(lines.take_while(|l| l.starts_with("    ")).map(collapse));
        out
    }

    fn commit(&self, dir: &Path, value: &str) -> String {
        fs::write(dir.join("value.txt"), value).unwrap();
        self.f.git(dir, &["commit", "-qam", value]);
        self.f.git(dir, &["rev-parse", "HEAD"])
    }

    fn push(&self, dir: &Path) {
        self.f.git(dir, &["push", "-q", "origin", "sl-0010-x"]);
    }
}

#[test]
fn status_follows_a_change_from_local_to_landed() {
    let f = Forge::new("status");
    f.api.make_private("swan-lake");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0010-x", "swan-lake", "swan-lake-common@lib"],
    ));
    let ws = work.join("SL-0010-x");
    let t = Change {
        consumer: ws.join("swan-lake"),
        common: ws.join("swan-lake-common@lib"),
        ws,
        f,
        keys,
    };
    let (common, consumer) = ("swan-lake-common@lib", "swan-lake");

    // Nothing yet: both at the base.
    let out = t.status(true);
    assert_row(
        &out,
        common,
        "no MR needed (in the rev swan-lake locks)",
        "-",
        "nobody",
    );
    assert_row(
        &out,
        consumer,
        "no change (HEAD is in origin/master)",
        "-",
        "nobody",
    );
    assert!(detail(&out, "HEAD ").contains("sl-0010-x  clean"), "{out}");
    assert!(out.contains("  swan-lake: lib locked "), "{out}");

    // Local commits.
    let c2 = t.commit(&t.common, "c2");
    t.commit(&t.consumer, "consumer-2");
    let out = t.status(true);
    assert_row(&out, common, "local", "swl publish swan-lake", "anyone");
    assert_row(&out, consumer, "local", "swl publish swan-lake", "anyone");
    assert!(out.contains("swan-lake: lib locked "), "{out}");
    assert!(out.contains(", ahead 1, behind 0"), "{out}");

    // Pushed by hand, without a manifest entry: needs publish.
    t.push(&t.common);
    t.push(&t.consumer);
    let out = t.status(true);
    assert_row(
        &out,
        common,
        "needs publish",
        "swl publish swan-lake",
        "anyone",
    );
    assert_row(
        &out,
        consumer,
        "needs publish",
        "swl publish swan-lake",
        "anyone",
    );
    assert!(
        out.contains("changed without a swl.toml entry: lib"),
        "{out}"
    );

    // The common MR as a draft, and the manifest entry, not pushed yet.
    let forge_common = t.f.forge_repo("swan-lake-common");
    t.f.git(&forge_common, &["update-ref", "refs/pull/1/head", &c2]);
    t.f.api
        .set_pr("swan-lake-common", 1, "draft", "sl-0010-x", &c2, None);
    fs::write(
        t.consumer.join("swl.toml"),
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    )
    .unwrap();
    t.f.git(&t.consumer, &["add", "swl.toml"]);
    t.f.git(&t.consumer, &["commit", "-qm", "swl: manifest"]);
    let out = t.status(true);
    // A `WIP:` draft, as publish opens it, is the owner's to land once CI
    // passes; a draft without the prefix is marked ready first.
    assert_row(&out, common, "MR open (draft)", "wait for CI", "nobody");
    t.f.api.set_pr_title("swan-lake-common", 1, "t");
    let out = t.status(true);
    assert_row(
        &out,
        common,
        "MR open (draft)",
        "mark swan-lake-common#1 ready",
        "anyone",
    );
    assert_row(
        &out,
        consumer,
        "needs publish",
        "swl publish swan-lake",
        "anyone",
    );
    assert!(out.contains("swl.toml: lib swan-lake-common#1"), "{out}");

    // Pushed: no consumer MR yet.
    t.push(&t.consumer);
    let consumer_head = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    let out = t.status(true);
    assert_row(&out, consumer, "pushed", "swl publish swan-lake", "anyone");

    // The consumer MR: private, so readable only with the fj login.
    let forge_consumer = t.f.forge_repo("swan-lake");
    t.f.git(
        &forge_consumer,
        &["update-ref", "refs/pull/2/head", &consumer_head],
    );
    t.f.api
        .set_pr("swan-lake", 2, "open", "sl-0010-x", &consumer_head, None);
    t.f.api.set_status("swan-lake", &consumer_head, "success");
    let out = t.status(false);
    assert_row(
        &out,
        consumer,
        "pushed",
        "wait for swan-lake-common#1 (mark swan-lake-common#1 ready)",
        "anyone",
    );
    assert!(
        out.contains("swan-lake#2: unknown (not readable anonymously, and no fj login"),
        "{out}"
    );
    let out = t.status(true);
    assert_row(
        &out,
        consumer,
        "CI green",
        "wait for swan-lake-common#1 (mark swan-lake-common#1 ready)",
        "anyone",
    );
    assert!(out.contains("swan-lake#2: open, sl-0010-x at "), "{out}");
    let seen = t.f.api.seen_auth.lock().unwrap().clone();
    assert!(
        seen.iter().all(|(p, a)| !p.contains("/swan-lake/")
            || a.is_none()
            || a.as_deref() == Some(&format!("token {}", support::TOKEN))),
        "{seen:?}"
    );
    // SWL_LOG=debug: the commands, the forge requests and the verdicts on
    // stderr, never the token; stdout as without it.
    let ws_s = t.ws.display().to_string();
    let debug = t.f.swl_env(
        &t.f.root,
        &["status", "--workspace", &ws_s],
        &[("SWL_FJ_KEYS", &t.keys), ("SWL_LOG", "debug")],
    );
    let err = String::from_utf8_lossy(&debug.stderr);
    assert!(!err.contains(support::TOKEN), "{err}");
    assert!(
        err.contains("swl::cmd") && err.contains(" rev-parse "),
        "{err}"
    );
    assert!(
        err.contains("swl::forge") && err.contains("authed=true") && err.contains("status=200"),
        "{err}"
    );
    assert!(err.contains("stage=CI green"), "{err}");
    assert_eq!(stdout(&debug), out);

    // A green `WIP:` draft: the consumer waits for the owner to land it.
    t.f.api.set_pr_title("swan-lake-common", 1, "WIP: t");
    t.f.api.set_status("swan-lake-common", &c2, "success");
    let out = t.status(true);
    assert_row(&out, common, "MR open (draft)", "swl land", "owner");
    assert_row(
        &out,
        consumer,
        "CI green",
        "wait for swan-lake-common#1 (swl land)",
        "owner",
    );

    // Ready, CI pending, then green.
    t.f.api
        .set_pr("swan-lake-common", 1, "open", "sl-0010-x", &c2, None);
    t.f.api.set_status("swan-lake-common", &c2, "pending");
    let out = t.status(true);
    assert_row(
        &out,
        common,
        "CI pending",
        "wait for CI, or request merge when checks succeed",
        "nobody",
    );
    // Followed, without a terminal: a line per row, then one per change, and
    // it ends by itself once no row waits for nobody.
    let ci_reads = || {
        let requests = t.f.api.requests.lock().unwrap();
        requests
            .iter()
            .filter(|r| r.path.contains(&format!("/commits/{c2}/status")))
            .count()
    };
    let read_before = ci_reads();
    let follow = t.f.swl_spawn(
        &t.f.root,
        &[
            "status",
            "--workspace",
            &ws_s,
            "-f",
            "--interval",
            "1",
            "--timeout",
            "60",
        ],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    // The fake forge records a request before it answers it: once the second
    // look has asked, the first one has read CI pending.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while ci_reads() < read_before + 2 {
        assert!(std::time::Instant::now() < deadline, "no look in time");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    t.f.api.set_status("swan-lake-common", &c2, "failure");
    let followed = follow.wait_with_output().unwrap();
    assert_eq!(
        followed.status.code(),
        Some(4),
        "{}",
        support::text(&followed)
    );
    let log = String::from_utf8_lossy(&followed.stdout).into_owned();
    assert!(
        log.starts_with(
            "swl status: following SL-0010-x until settled, for up to 1m00s, looking every 1s\n"
        ),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "\nswl status: {common}: CI pending, waits: nobody, next: wait for CI, or request \
             merge when checks succeed\n"
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "\nswl status: {common}: CI failing (failure), waits: anyone, next: fix it, then swl \
             publish swan-lake (after "
        )),
        "{log}"
    );
    // Then the status as the summary.
    let summary = log.split_once(", settled:\n").unwrap().1;
    assert_row(
        summary,
        common,
        "CI failing (failure)",
        "fix it, then swl publish swan-lake",
        "anyone",
    );
    t.f.api.set_status("swan-lake-common", &c2, "failure");
    let out = t.status(true);
    assert_row(
        &out,
        common,
        "CI failing (failure)",
        "fix it, then swl publish swan-lake",
        "anyone",
    );
    t.f.api.set_status("swan-lake-common", &c2, "success");
    let out = t.status(true);
    assert_row(
        &out,
        common,
        "CI green",
        "merge swan-lake-common#1",
        "owner",
    );
    assert_row(
        &out,
        consumer,
        "CI green",
        "wait for swan-lake-common#1 (merge swan-lake-common#1)",
        "owner",
    );
    // In ls, under the workspace's line, its open MRs: common's waits for
    // the owner's merge, the consumer's for common's.
    assert_eq!(
        t.ls(),
        [
            "SL-0010-x CI green waits: owner next: wait for swan-lake-common#1 (merge \
             swan-lake-common#1)"
                .to_string(),
            format!("swan-lake#2 open sl-0010-x t {}", mr_url("swan-lake", 2)),
            format!(
                "swan-lake-common#1 open sl-0010-x t waits: owner {}",
                mr_url("swan-lake-common", 1)
            ),
        ]
    );

    // A rejected fj login: the private consumer's MR is unknown, the public
    // common is read anonymously as before.
    let ws_s = t.ws.display().to_string();
    let bad = t.f.login_with("bad-keys.json", "wrong-token", None);
    let out = stdout(&t.f.swl_env(
        &t.f.root,
        &["status", "--workspace", &ws_s],
        &[("SWL_FJ_KEYS", bad.to_str().unwrap())],
    ));
    assert_row(
        &out,
        consumer,
        "unknown (fj login rejected: run fj auth login)",
        "fj auth login",
        "anyone",
    );
    assert_row(
        &out,
        common,
        "CI green",
        "merge swan-lake-common#1",
        "owner",
    );
    // An expired OAuth login is no login, with one warning.
    let expired = t.f.login_with(
        "expired-keys.json",
        support::TOKEN,
        Some(serde_json::json!([2000, 1, 0, 0, 0, 0, 0, 0, 0])),
    );
    let out = t.f.swl_env(
        &t.f.root,
        &["status", "--workspace", &ws_s],
        &[("SWL_FJ_KEYS", expired.to_str().unwrap())],
    );
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(err.matches("not using fj's login").count(), 1, "{err}");
    assert!(err.contains("expired"), "{err}");
    assert!(
        stdout(&out).contains("swan-lake#2: unknown (not readable anonymously, and no fj login"),
        "{}",
        support::text(&out)
    );

    // Merged into master, not promoted to `current` yet.
    t.f.git(&forge_common, &["update-ref", "refs/heads/master", &c2]);
    t.f.api.set_pr(
        "swan-lake-common",
        1,
        "merged",
        "refs/pull/1/head",
        &c2,
        Some(&c2),
    );
    let out = t.status(true);
    assert_row(&out, common, "merged", "promote current", "owner");
    assert!(out.contains("not in current yet"), "{out}");
    // In ls, the consumer's MR, which waits for the owner's promotion of
    // common's, is marked: common's merged MR is not listed to carry it.
    assert_eq!(
        t.ls(),
        [
            "SL-0010-x CI green waits: owner next: wait for swan-lake-common#1 (promote current)"
                .to_string(),
            format!(
                "swan-lake#2 open sl-0010-x t waits: owner {}",
                mr_url("swan-lake", 2)
            ),
        ]
    );

    // Promoted; the declared source (here the forge itself) has it. Only
    // the owner lands.
    t.f.git(&forge_common, &["update-ref", "refs/heads/current", &c2]);
    let out = t.status(true);
    assert_row(&out, common, "promoted", "swl land", "owner");
    assert!(out.contains(", in current; file://"), "{out}");
    assert!(out.contains("has it"), "{out}");
    assert_row(&out, consumer, "CI green", "swl land", "owner");
    // The MRs' detail lines end with their URLs, without colour.
    assert!(
        out.contains(&format!(
            "swan-lake#2: open, sl-0010-x at {}, CI green  {}\n",
            &t.f.git(&t.consumer, &["rev-parse", "HEAD"])[..12],
            mr_url("swan-lake", 2)
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("has it  {}\n", mr_url("swan-lake-common", 1))),
        "{out}"
    );
    // So does ls, whose workspace line waits for the owner too: under it,
    // the open consumer MR, which the owner lands (the merged common MR is
    // not open).
    assert_eq!(
        t.ls(),
        [
            "SL-0010-x CI green waits: owner next: swl land".to_string(),
            format!(
                "swan-lake#2 open sl-0010-x t waits: owner {}",
                mr_url("swan-lake", 2)
            ),
        ]
    );
    // With colour, each reference is a link to its page and no URL is
    // shown; the next step's too. Without, no escape bytes.
    let ws_s = t.ws.display().to_string();
    let colour = |when: &str| {
        t.f.swl_env(
            &t.f.root,
            &["--color", when, "status", "--workspace", &ws_s],
            &[("SWL_FJ_KEYS", &t.keys)],
        )
    };
    let always = stdout(&colour("always"));
    let visible = visible_text(&always);
    assert!(
        always.contains(&format!("{}: open, sl-0010-x at ", link("swan-lake", 2)))
            && always.contains(&format!("{}: merged as ", link("swan-lake-common", 1))),
        "{always:?}"
    );
    assert!(!visible.contains("https://"), "{visible}");
    assert!(
        visible.contains("swan-lake#2: open, sl-0010-x at "),
        "{visible}"
    );
    let never = colour("never");
    assert_eq!(stdout(&never), out);
    assert!(!never.stdout.contains(&0x1b) && !never.stderr.contains(&0x1b));
    // The same, from the published MR alone.
    let out = t.status_from("swan-lake#2");
    assert_row(&out, "swan-lake-common#1", "promoted", "swl land", "owner");
    assert_row(&out, consumer, "CI green", "swl land", "owner");
    assert!(out.contains("the head of sl-0010-x"), "{out}");
    // A consumer MR merged with its entry still in swl.toml (merged by
    // hand): the entry needs nothing more.
    t.f.git(
        &forge_consumer,
        &["update-ref", "refs/pull/3/head", &consumer_head],
    );
    t.f.api.set_pr(
        "swan-lake",
        3,
        "merged",
        "refs/pull/3/head",
        &consumer_head,
        Some(&consumer_head),
    );
    let out = t.status_from("swan-lake#3");
    assert_row(&out, consumer, "landed", "-", "nobody");
    assert_row(&out, "swan-lake-common#1", "landed", "-", "nobody");
    assert!(out.contains("  landed in swan-lake"), "{out}");
    t.f.git(&forge_consumer, &["update-ref", "-d", "refs/pull/3/head"]);

    // The landing commit, local, then pushed to the branch.
    stdout(&t.f.swl(&t.consumer, &["finalize"]));
    let out = t.status(true);
    assert_row(&out, consumer, "needs publish", "swl land", "owner");
    assert_row(
        &out,
        common,
        "no MR needed (in the rev swan-lake locks)",
        "-",
        "nobody",
    );
    t.push(&t.consumer);
    let landing = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    t.f.git(
        &forge_consumer,
        &["update-ref", "refs/pull/2/head", &landing],
    );
    t.f.api
        .set_pr("swan-lake", 2, "open", "sl-0010-x", &landing, None);
    let out = t.status(true);
    assert_row(
        &out,
        consumer,
        "landing pushed",
        "request merge when checks succeed",
        "owner",
    );
    // Without a login the MR is not known to be open.
    let out = t.status(false);
    assert_row(
        &out,
        consumer,
        "pushed",
        "check swan-lake#2 on the forge (the landing commit is pushed)",
        "anyone",
    );
    // A rejected login: unknown, not `pushed`.
    let out = stdout(&t.f.swl_env(
        &t.f.root,
        &["status", "--workspace", &ws_s],
        &[("SWL_FJ_KEYS", bad.to_str().unwrap())],
    ));
    assert_row(
        &out,
        consumer,
        "unknown (fj login rejected: run fj auth login)",
        "fj auth login",
        "anyone",
    );
    // A draft MR without a `WIP:` title is marked ready first.
    t.f.api
        .set_pr("swan-lake", 2, "draft", "sl-0010-x", &landing, None);
    t.f.api.set_pr_title("swan-lake", 2, "t");
    let out = t.status(true);
    assert_row(
        &out,
        consumer,
        "MR open (draft)",
        "mark swan-lake#2 ready",
        "anyone",
    );
    t.f.api
        .set_pr("swan-lake", 2, "open", "sl-0010-x", &landing, None);
    // An MR whose head is no branch's any more: check it on the forge.
    t.f.git(
        &forge_consumer,
        &["update-ref", "refs/pull/5/head", &consumer_head],
    );
    t.f.api
        .set_pr("swan-lake", 5, "open", "sl-0010-x", &consumer_head, None);
    let out = t.status_from("swan-lake#5");
    let r = row(&out, consumer);
    assert!(r.starts_with("swan-lake  unknown (the MR head "), "{out}");
    assert!(
        r.contains(
            "the branch moved on (Forgejo has not updated the MR yet), or its branch is gone)"
        ),
        "{out}"
    );
    assert!(
        r.ends_with("waits: anyone  next: check swan-lake#5 on the forge"),
        "{out}"
    );
    t.f.git(&forge_consumer, &["update-ref", "-d", "refs/pull/5/head"]);
    // CI fails on the landing commit.
    t.f.api.set_status("swan-lake", &landing, "failure");
    let out = t.status(true);
    assert_row(
        &out,
        consumer,
        "landing pushed, CI failing",
        "fix CI",
        "anyone",
    );
    // --no-fetch looks up no consumer MR.
    let ws = t.ws.display().to_string();
    let out = stdout(&t.f.swl(&t.f.root, &["status", "--workspace", &ws, "--no-fetch"]));
    assert!(out.contains("--no-fetch: the MR is not looked up"), "{out}");

    // Landed: merged on the forge. Without a login, from git alone.
    t.f.git(
        &forge_consumer,
        &["update-ref", "refs/heads/master", &landing],
    );
    t.f.api.set_pr(
        "swan-lake",
        2,
        "merged",
        "refs/pull/2/head",
        &landing,
        Some(&landing),
    );
    assert_row(&t.status(true), consumer, "landed", "-", "nobody");
    assert_row(&t.status(false), consumer, "landed", "-", "nobody");
    let out = t.status_from("swan-lake#2");
    assert_row(&out, consumer, "landed", "-", "nobody");

    // With a login the reads carry fj's token, the public common's and the
    // private consumer's alike, and only to the forge API.
    let seen = t.f.api.seen_auth.lock().unwrap().clone();
    assert!(
        seen.iter()
            .all(|(p, a)| a.is_none() || p.starts_with("/api/v1/repos/binarin/")),
        "{seen:?}"
    );
    assert!(!t.f.authed_requests("swan-lake-common").is_empty());
    assert!(!t.f.authed_requests("swan-lake").is_empty());
}

/// A consumer whose CI matrix has `test-value`, built from its value.txt,
/// and `test-fixed`, the same build at every commit.
const MATRIX_FLAKE: &str = r#"{
  inputs.lib.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
  outputs = { self, lib, ... }: {
    value = builtins.readFile ./value.txt + "+" + lib.value;
    ciMatrix.x86_64-linux = let
      build = name: script: derivation {
        inherit name;
        system = "x86_64-linux";
        builder = "/bin/sh";
        args = [ "-c" script ];
      };
    in {
      test-value = build "value" (builtins.readFile ./value.txt);
      test-fixed = build "fixed" "exit 1";
    };
  };
}
"#;

/// The status context of the matrix job of `entry`, labelled `t:<label>`,
/// as Forgejo names it.
fn matrix_context(label: &str, entry: &str) -> String {
    format!("Beaking Cove MR checks / t:{label} (map[label:t:{label} name:{entry}]) (pull_request)")
}

#[test]
fn status_says_when_failing_ci_builds_what_the_base_builds() {
    let f = Forge::new("status-inherited");
    f.add_consumer_with("beaking-cove", MATRIX_FLAKE);
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0020-x", "beaking-cove"]));
    let consumer = work.join("SL-0020-x/beaking-cove");
    fs::write(consumer.join("value.txt"), "beaking-cove-2").unwrap();
    f.git(&consumer, &["commit", "-qam", "change the value"]);
    f.git(&consumer, &["push", "-q", "origin", "sl-0020-x"]);
    let head = f.git(&consumer, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("beaking-cove"),
        &["update-ref", "refs/pull/4/head", &head],
    );
    f.api
        .set_pr("beaking-cove", 4, "open", "sl-0020-x", &head, None);
    let ws = work.join("SL-0020-x").display().to_string();
    let status = || {
        let out = f.swl(&f.root, &["status", "--workspace", &ws]);
        (
            stdout(&out),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let check = "Beaking Cove MR checks / swl check (pull_request)";
    let fixed = matrix_context("fixed", "test-fixed");
    let value = matrix_context("value", "test-value");

    // The failing entry builds the same derivation as at the merge base:
    // the base's failure.
    f.api.set_statuses(
        "beaking-cove",
        &head,
        &[(check, "success"), (&fixed, "failure"), (&value, "success")],
    );
    let (out, err) = status();
    assert_row(
        &out,
        "beaking-cove",
        "CI failing (failure)",
        "CI failing in test-fixed, same build as at its base (not this MR): swl refresh",
        "anyone",
    );
    assert!(
        out.contains("CI failing (failure) in test-fixed, built as at its merge base"),
        "{out}"
    );
    assert!(
        err.contains("CI failing in test-fixed: comparing its build at "),
        "{err}"
    );

    // The MR changed the failing entry's build: its own failure.
    f.api.set_statuses(
        "beaking-cove",
        &head,
        &[(check, "success"), (&fixed, "success"), (&value, "failure")],
    );
    assert_row(
        &status().0,
        "beaking-cove",
        "CI failing (failure)",
        "fix it, then swl publish beaking-cove",
        "anyone",
    );

    // A failing job that is no matrix entry is the MR's too.
    f.api.set_statuses(
        "beaking-cove",
        &head,
        &[(check, "failure"), (&fixed, "failure"), (&value, "success")],
    );
    let (out, err) = status();
    assert_row(
        &out,
        "beaking-cove",
        "CI failing (failure)",
        "fix it, then swl publish beaking-cove",
        "anyone",
    );
    assert!(!err.contains("comparing its build"), "{err}");

    // An entry that does not evaluate leaves it the MR's.
    let missing = matrix_context("gone", "test-gone");
    f.api.set_statuses(
        "beaking-cove",
        &head,
        &[(check, "success"), (&missing, "failure")],
    );
    assert_row(
        &status().0,
        "beaking-cove",
        "CI failing (failure)",
        "fix it, then swl publish beaking-cove",
        "anyone",
    );

    // `--from` compares in the consumer's source.
    f.api.set_statuses(
        "beaking-cove",
        &head,
        &[(check, "success"), (&fixed, "failure"), (&value, "success")],
    );
    let out = stdout(&f.swl(&f.root, &["status", "--from", "beaking-cove#4"]));
    assert_row(
        &out,
        "beaking-cove",
        "CI failing (failure)",
        "CI failing in test-fixed, same build as at its base (not this MR): swl refresh",
        "anyone",
    );
}

#[test]
fn status_rows_are_unknown_when_the_forge_is_unreachable() {
    let f = Forge::new("status-offline");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0011-y", "swan-lake", "swan-lake-common@lib"],
    ));
    let ws = work.join("SL-0011-y");
    let common = ws.join("swan-lake-common@lib");
    let consumer = ws.join("swan-lake");
    fs::write(common.join("value.txt"), "c2").unwrap();
    f.git(&common, &["commit", "-qam", "c2"]);
    f.git(&common, &["push", "-q", "origin", "sl-0011-y"]);
    fs::write(
        consumer.join("swl.toml"),
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    )
    .unwrap();
    let ws_s = ws.display().to_string();
    let out = stdout(&f.swl_env(
        &f.root,
        &["status", "--workspace", &ws_s],
        &[("SWL_FORGE_API", "http://127.0.0.1:9/api/v1")],
    ));
    assert!(
        row(&out, "swan-lake-common@lib").contains("unknown (forge API unreachable"),
        "{out}"
    );
    // A source that cannot be fetched: that row is unknown, the rest is shown.
    f.git(
        &f.source("swan-lake"),
        &["remote", "set-url", "origin", "/nonexistent"],
    );
    let out = stdout(&f.swl(&f.root, &["status", "--workspace", &ws_s]));
    assert!(
        row(&out, "swan-lake").contains("unknown (fetching origin"),
        "{out}"
    );
    let r = row(&out, "swan-lake-common@lib");
    assert!(r.starts_with("swan-lake-common@lib  pushed  "), "{out}");
    assert!(r.contains("not readable anonymously"), "{out}");
}

#[test]
fn a_plain_lock_bump_is_not_a_landing() {
    let f = Forge::new("status-bump");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0012-bump", "swan-lake"]));
    let consumer = work.join("SL-0012-bump/swan-lake");
    // A bump of lib to a new `current`, without any swl.toml history.
    f.commit_on_forge("swan-lake-common", "current", "c2");
    stdout(&f.nix(&consumer, &["flake", "update", "lib"]));
    f.git(&consumer, &["commit", "-qam", "lib: bump"]);
    f.git(&consumer, &["push", "-q", "origin", "sl-0012-bump"]);
    let head = f.git(&consumer, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/4/head", &head],
    );
    f.api
        .set_pr("swan-lake", 4, "open", "sl-0012-bump", &head, None);
    let ws = work.join("SL-0012-bump").display().to_string();
    let out = stdout(&f.swl(&f.root, &["status", "--workspace", &ws]));
    let r = row(&out, "swan-lake");
    assert!(!r.contains("landing pushed"), "{out}");
    assert!(r.starts_with("swan-lake  CI pending"), "{out}");
}

#[test]
fn status_shows_the_wrappers_swl_version_and_warns_when_it_differs() {
    let f = Forge::new("status-version");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0013-v", "swan-lake"]));
    let ws = work.join("SL-0013-v");
    let ws_s = ws.display().to_string();
    let status = || {
        let out = f.swl(&f.root, &["status", "--workspace", &ws_s, "--no-fetch"]);
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        (stdout(&out), err)
    };
    let version = stdout(
        &std::process::Command::new(env!("CARGO_BIN_EXE_swl"))
            .env_remove("SWL_GITHUB_TOKEN")
            .arg("--version")
            .output()
            .unwrap(),
    );
    let running = format!("running swl: {version} at ");

    // `start` ran `swl env`: the wrappers exec this swl.
    let (out, err) = status();
    assert!(support::line(&out, &running).ends_with("/swl"), "{out}");
    assert!(
        support::line(&out, "wrappers' swl: ")
            .starts_with(&format!("wrappers' swl: {version} at ")),
        "{out}"
    );
    assert!(!err.contains("warning"), "{err}");

    // The wrappers exec another swl, at a path that needs quoting.
    let old_dir = f.root.join("old swl's");
    fs::create_dir_all(&old_dir).unwrap();
    let old = old_dir.join("swl");
    fs::write(&old, "#!/bin/sh\necho 'swl 2026-11-20 08:00 (0123abc)'\n").unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
    let quoted = format!("'{}'", old.display().to_string().replace('\'', r"'\''"));
    let nix = ws.join(".swl/bin/nix");
    let wrapper = fs::read_to_string(&nix).unwrap();
    let exec = support::line(&wrapper, "exec ");
    let (_, rest) = exec["exec ".len()..].split_once(' ').unwrap();
    fs::write(
        &nix,
        wrapper.replace(exec, &format!("exec {quoted} {rest}")),
    )
    .unwrap();
    let (out, err) = status();
    assert_eq!(
        support::line(&out, "wrappers' swl: "),
        format!(
            "wrappers' swl: swl 2026-11-20 08:00 (0123abc) at {}",
            old.display()
        ),
        "{out}"
    );
    assert!(
        err.contains(&format!(
            "swl status: warning: the wrappers exec swl 2026-11-20 08:00 (0123abc), not the running {version}; rerun swl env"
        )),
        "{err}"
    );

    // Not executable, then gone.
    fs::set_permissions(&old, fs::Permissions::from_mode(0o644)).unwrap();
    let (out, err) = status();
    assert!(
        support::line(&out, "wrappers' swl: ").starts_with("wrappers' swl: unknown (running "),
        "{out}"
    );
    assert!(
        err.contains("warning: the wrappers' swl does not run (running ")
            && err.contains("ermission denied")
            && err.contains("; rerun swl env"),
        "{err}"
    );
    fs::remove_file(&old).unwrap();
    let (_, err) = status();
    assert!(
        err.contains("warning: the wrappers' swl does not run (running ")
            && err.contains("No such file"),
        "{err}"
    );

    // No wrappers yet: said, without a warning.
    fs::remove_dir_all(ws.join(".swl/bin")).unwrap();
    let (out, err) = status();
    assert_eq!(
        support::line(&out, "wrappers' swl: "),
        format!(
            "wrappers' swl: none yet ({} is missing; swl env writes it)",
            nix.display()
        ),
        "{out}"
    );
    assert!(!err.contains("warning"), "{err}");

    // `swl env` makes them exec this swl again.
    stdout(&f.swl(&f.root, &["env", "--workspace", &ws_s]));
    let (out, err) = status();
    assert!(
        support::line(&out, "wrappers' swl: ")
            .starts_with(&format!("wrappers' swl: {version} at ")),
        "{out}"
    );
    assert!(!err.contains("warning"), "{err}");
}

#[test]
fn the_wrappers_exec_the_package_wrapper_that_swl_self_names() {
    let f = Forge::new("status-self");
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    // A stand-in for the package's wrapper, at a path that needs quoting.
    let pkg_dir = f.root.join("package swl's/bin");
    fs::create_dir_all(&pkg_dir).unwrap();
    let pkg = pkg_dir.join("swl");
    let q = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', r"'\''"));
    fs::write(
        &pkg,
        format!(
            "#!/bin/sh\nexport SWL_CHANGE_NUMBER=12 SWL_CHANGE_TIMESTAMP=2026-12-12T10:31:52Z SWL_SELF={}\nexec {} \"$@\"\n",
            q(&pkg),
            q(Path::new(env!("CARGO_BIN_EXE_swl")))
        ),
    )
    .unwrap();
    fs::set_permissions(&pkg, fs::Permissions::from_mode(0o755)).unwrap();
    // A deploy that reports what it inherits.
    let toolbin = f.root.join("deploybin");
    fs::create_dir_all(&toolbin).unwrap();
    fs::write(
        toolbin.join("deploy"),
        "#!/bin/sh\necho \"${SWL_CHANGE_NUMBER-unset} ${SWL_CHANGE_TIMESTAMP-unset} ${SWL_SELF-unset}\"\n",
    )
    .unwrap();
    fs::set_permissions(toolbin.join("deploy"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}:{}",
        toolbin.display(),
        f.root.join("fakebin").display(),
        f.base_path
    );
    let run = |exe: &Path, dir: &Path, args: &[&str]| {
        let mut c = std::process::Command::new(exe);
        f.env(&mut c, &path);
        c.current_dir(dir).args(args);
        // A child that another test forks while the script is written holds
        // it open for writing until it execs: retry that.
        loop {
            match c.output() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(20))
                }
                out => break out.unwrap(),
            }
        }
    };

    stdout(&run(&pkg, &work, &["start", "SL-0014-w", "swan-lake"]));
    let ws = work.join("SL-0014-w");
    let ws_s = ws.display().to_string();
    let nix = ws.join(".swl/bin/nix");
    let wrapper = fs::read_to_string(&nix).unwrap();
    assert!(
        support::line(&wrapper, "exec ").starts_with(&format!("exec {} ", q(&pkg))),
        "{wrapper}"
    );

    let version = "swl change 12 (2026-12-12T10:31:52Z)";
    let out = run(
        &pkg,
        &f.root,
        &["status", "--workspace", &ws_s, "--no-fetch"],
    );
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let out = stdout(&out);
    assert_eq!(
        support::line(&out, "running swl: "),
        format!("running swl: {version} at {}", pkg.display()),
        "{out}"
    );
    assert_eq!(
        support::line(&out, "wrappers' swl: "),
        format!("wrappers' swl: {version} at {}", pkg.display()),
        "{out}"
    );
    assert!(!err.contains("warning"), "{err}");

    // What swl runs does not inherit the variables.
    let out = run(&ws.join(".swl/bin/deploy"), &work, &[]);
    assert_eq!(stdout(&out), "unset unset unset");

    // Without the variables, swl env pins the binary itself.
    stdout(&f.swl(&f.root, &["env", "--workspace", &ws_s]));
    let wrapper = fs::read_to_string(&nix).unwrap();
    let exe = Path::new(env!("CARGO_BIN_EXE_swl")).canonicalize().unwrap();
    assert!(
        support::line(&wrapper, "exec ").starts_with(&format!("exec {} ", exe.display())),
        "{wrapper}"
    );
}

/// `swl start` with swan-lake on the branch, then `swl ws add nixos-config
/// --detached`, which leaves it detached at the base: the workspace of a change that only
/// nixos-config's MR holds. nixos-config is private.
fn detached_consumer(name: &str) -> (Forge, std::path::PathBuf, String) {
    let f = Forge::new(name);
    f.add_consumer("nixos-config");
    f.api.make_private("nixos-config");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0030-held", "swan-lake"]));
    let ws = work.join("SL-0030-held");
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
    (f, ws, keys)
}

#[test]
fn status_says_a_detached_consumer_is_not_a_change() {
    let (f, ws, keys) = detached_consumer("status-detached");
    let ws_s = ws.display().to_string();
    let status = || {
        stdout(&f.swl_env(
            &f.root,
            &["status", "--workspace", &ws_s],
            &[("SWL_FJ_KEYS", &keys)],
        ))
    };

    // No MR of the workspace's branch: nothing to do, and said so.
    let out = status();
    assert_row(
        &out,
        "nixos-config",
        "not a change (detached at origin/master)",
        "-",
        "nobody",
    );
    assert_row(
        &out,
        "swan-lake",
        "no change (HEAD is in origin/master)",
        "-",
        "nobody",
    );
    assert!(
        out.contains(
            "\nno consumer checkout holds a change: none has commits of its own or a pushed \
             branch (nixos-config: not a change (detached at origin/master); swan-lake: no \
             change (HEAD is in origin/master))\n"
        ),
        "{out}"
    );
    assert!(!out.contains("MR of sl-0030-held: "), "{out}");
    // Without fj's login, none found in the private repo is said to be
    // so; the rows stay.
    let out = stdout(&f.swl(&f.root, &["status", "--workspace", &ws_s]));
    assert_eq!(
        detail(&out, "MR of sl-0030-held: "),
        "MR of sl-0030-held: not readable anonymously, and no fj login: no such MR, or the repo \
         is private"
    );
    assert_row(
        &out,
        "nixos-config",
        "not a change (detached at origin/master)",
        "-",
        "nobody",
    );
    // The branch named like the workspace was looked up, with the login.
    assert!(
        f.authed_requests("nixos-config")
            .contains(&"/api/v1/repos/binarin/nixos-config/pulls/master/sl-0030-held".to_string()),
        "{:?}",
        f.api.seen_auth.lock().unwrap()
    );

    // nixos-config#7 is open on the workspace's branch: switch to it.
    let head = f.commit_on_forge("nixos-config", "sl-0030-held", "nixos-config-2");
    f.git(
        &f.forge_repo("nixos-config"),
        &["update-ref", "refs/pull/7/head", &head],
    );
    f.api
        .set_pr("nixos-config", 7, "open", "sl-0030-held", &head, None);
    let out = status();
    assert_row(
        &out,
        "nixos-config",
        "not a change (detached at origin/master)",
        "git -C nixos-config switch sl-0030-held, then swl land",
        "anyone",
    );
    assert!(
        detail(
            &out,
            &format!("{} is open on sl-0030-held", mention("nixos-config", 7))
        )
        .contains(
            "the workspace's branch; or swl land --from nixos-config#7 --workspace <new-path>, \
             which makes a workspace of its own and needs the branches of its shared MRs not \
             checked out here"
        ),
        "{out}"
    );
    assert!(out.contains("no consumer checkout holds a change"), "{out}");

    // A forge that cannot be asked: a warning and a detail line, the same
    // rows.
    let out = f.swl_env(
        &f.root,
        &["status", "--workspace", &ws_s],
        &[
            ("SWL_FJ_KEYS", &keys),
            ("SWL_FORGE_API", "http://127.0.0.1:9/api/v1"),
        ],
    );
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        err.contains("swl: warning: nixos-config: cannot look up the MR of sl-0030-held: "),
        "{err}"
    );
    let out = stdout(&out);
    assert_row(
        &out,
        "nixos-config",
        "not a change (detached at origin/master)",
        "-",
        "nobody",
    );
    assert!(
        detail(&out, "MR of sl-0030-held: unknown (").contains("forge API unreachable"),
        "{out}"
    );

    // The hint works: on the branch, the checkout holds the change.
    let consumer = ws.join("nixos-config");
    f.git(&consumer, &["switch", "-q", "sl-0030-held"]);
    let out = status();
    assert_row(
        &out,
        "nixos-config",
        "CI pending (no status yet)",
        "wait for CI",
        "nobody",
    );
    assert!(
        !out.contains("no consumer checkout holds a change"),
        "{out}"
    );
    // A checkout detached elsewhere in the base says where.
    f.git(&consumer, &["switch", "-q", "--detach", "origin/master~1"]);
    let short = f.git(&consumer, &["rev-parse", "--short=12", "HEAD"]);
    assert_row(
        &status(),
        "nixos-config",
        &format!("not a change (detached at {short})"),
        "git -C nixos-config switch sl-0030-held, then swl land",
        "anyone",
    );
}

#[test]
fn status_names_the_switch_to_the_workspaces_branch_for_a_detached_checkout_with_changes() {
    let (f, ws, keys) = detached_consumer("status-detached-switch");
    let ws_s = ws.display().to_string();
    let status = || {
        stdout(&f.swl_env(
            &f.root,
            &["status", "--workspace", &ws_s],
            &[("SWL_FJ_KEYS", &keys)],
        ))
    };
    let consumer = ws.join("nixos-config");
    let dir = consumer.display();
    fs::write(consumer.join("value.txt"), "mine").unwrap();

    // Neither the source nor the forge has the workspace's branch: a new one.
    assert_row(
        &status(),
        "nixos-config",
        "local",
        &format!(
            "git -C {dir} switch -c sl-0030-held (a new branch: sl-0030-held is not on origin), \
             then swl publish nixos-config"
        ),
        "anyone",
    );

    // Only the forge has it: the command makes a branch tracking it.
    f.commit_file_on_forge("nixos-config", "sl-0030-held", "notes.txt", "theirs");
    let track = format!(
        "git -C {dir} switch --track origin/sl-0030-held (origin has sl-0030-held), then swl \
         publish nixos-config"
    );
    assert_row(&status(), "nixos-config", "local", &track, "anyone");
    // Detached at the branch, HEAD has nothing a switch would leave behind;
    // with a commit of its own, it says so.
    f.git(
        &consumer,
        &["switch", "-q", "--detach", "origin/sl-0030-held"],
    );
    assert_row(&status(), "nixos-config", "local", &track, "anyone");
    f.git(&consumer, &["commit", "-qam", "mine"]);
    assert_row(
        &status(),
        "nixos-config",
        "local",
        &format!(
            "git -C {dir} switch --track origin/sl-0030-held (origin has sl-0030-held; HEAD's \
             commits on neither sl-0030-held nor origin/master stay behind: cherry-pick them \
             onto it), then swl publish nixos-config"
        ),
        "anyone",
    );
    f.git(&consumer, &["switch", "-q", "--detach", "origin/master"]);
    fs::write(consumer.join("value.txt"), "mine").unwrap();
    // The command works, from anywhere: the changes come along.
    f.git(
        &f.root,
        &[
            "-C",
            &consumer.display().to_string(),
            "switch",
            "-q",
            "--track",
            "origin/sl-0030-held",
        ],
    );
    assert_eq!(
        f.git(&consumer, &["symbolic-ref", "--short", "HEAD"]),
        "sl-0030-held"
    );
    assert_eq!(
        fs::read_to_string(consumer.join("value.txt")).unwrap(),
        "mine"
    );

    // The local branch exists too: a plain switch.
    f.git(&consumer, &["switch", "-q", "--detach", "origin/master"]);
    assert_row(
        &status(),
        "nixos-config",
        "local",
        &format!(
            "git -C {dir} switch sl-0030-held (origin has sl-0030-held too), then swl publish \
             nixos-config"
        ),
        "anyone",
    );

    // Another worktree holds it: where, instead of a switch that fails.
    let elsewhere = f.root.join("elsewhere");
    f.git(
        &f.source("nixos-config"),
        &[
            "worktree",
            "add",
            "-q",
            &elsewhere.display().to_string(),
            "sl-0030-held",
        ],
    );
    assert_row(
        &status(),
        "nixos-config",
        "local",
        &format!(
            "sl-0030-held is checked out at {}: move the change there, or give this checkout a \
             branch of its own (git -C {dir} switch -c <branch>), then swl publish nixos-config",
            elsewhere.display()
        ),
        "anyone",
    );

    // A shared checkout, detached with a commit of its own.
    stdout(&f.swl(
        &f.root,
        &[
            "ws",
            "add",
            "swan-lake-common@lib",
            "--workspace",
            &ws_s,
            "--detached",
            "--no-env",
        ],
    ));
    let lib = ws.join("swan-lake-common@lib");
    fs::write(lib.join("value.txt"), "lib-mine").unwrap();
    f.git(&lib, &["commit", "-qam", "lib-mine"]);
    assert_row(
        &status(),
        "swan-lake-common@lib",
        "local",
        &format!(
            "git -C {} switch -c sl-0030-held (a new branch: sl-0030-held is not on origin), then \
             swl publish ",
            lib.display()
        ),
        "anyone",
    );
}

#[test]
fn status_says_a_branch_whose_mr_merged_without_its_commits_is_merged() {
    let f = Forge::new("status-merged-branch");
    // Without fetch.prune in the git config: status's fetch prunes the
    // deleted branch's tracking branch itself.
    f.git(&f.source("swan-lake"), &["config", "fetch.prune", "false"]);
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0031-rebased", "swan-lake"]));
    let ws = work.join("SL-0031-rebased");
    let ws_s = ws.display().to_string();
    let consumer = ws.join("swan-lake");
    fs::write(consumer.join("value.txt"), "consumer-2").unwrap();
    f.git(&consumer, &["commit", "-qam", "consumer-2"]);
    f.git(&consumer, &["push", "-q", "origin", "sl-0031-rebased"]);
    let old = f.git(&consumer, &["rev-parse", "HEAD"]);
    f.git(
        &f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/3/head", &old],
    );
    f.api
        .set_pr("swan-lake", 3, "open", "sl-0031-rebased", &old, None);
    // Elsewhere: rebased onto a newer master, pushed and merged; the branch
    // is deleted. The local branch keeps the commit from before the rebase.
    f.commit_file_on_forge("swan-lake", "master", "other.txt", "other");
    let merged = f.commit_on_forge("swan-lake", "master", "consumer-2 rebased");
    let forge = f.forge_repo("swan-lake");
    f.git(&forge, &["update-ref", "refs/pull/3/head", &merged]);
    f.git(&forge, &["update-ref", "-d", "refs/heads/sl-0031-rebased"]);
    f.api.set_pr(
        "swan-lake",
        3,
        "merged",
        "refs/pull/3/head",
        &merged,
        Some(&merged),
    );
    let tracking = ["for-each-ref", "refs/remotes/origin/sl-0031-rebased"];
    assert_ne!(f.git(&consumer, &tracking), "");
    let out = stdout(&f.swl(&f.root, &["status", "--workspace", &ws_s]));
    assert_eq!(f.git(&consumer, &tracking), "", "{out}");
    assert_row(
        &out,
        "swan-lake",
        "merged",
        "remove the workspace (swan-lake#3 of sl-0031-rebased is merged)",
        "anyone",
    );
    assert!(
        detail(&out, "swan-lake#3: merged as ").contains(
            "; sl-0031-rebased is gone on the remote, and the merge does not have HEAD's commits \
             outside origin/master: from before a rebase, or new work for a new branch"
        ),
        "{out}"
    );

    // A merge commit not known here: whether HEAD has it is unknown, so the
    // workspace is not to be removed.
    let unknown = "1".repeat(40);
    let set = |merge_commit: &str| {
        f.api.set_pr(
            "swan-lake",
            3,
            "merged",
            "refs/pull/3/head",
            &merged,
            Some(merge_commit),
        )
    };
    set(&unknown);
    let out = stdout(&f.swl(&f.root, &["status", "--workspace", &ws_s]));
    assert_row(
        &out,
        "swan-lake",
        "unknown (swan-lake#3: merged as 111111111111, 111111111111 is not known here)",
        "check swan-lake#3 on the forge",
        "anyone",
    );
    assert!(!out.contains("remove the workspace"), "{out}");
    assert!(
        detail(
            &out,
            "swan-lake#3: merged as 111111111111; whether HEAD has it is unknown"
        )
        .contains("111111111111 is not known here"),
        "{out}"
    );
    set(&merged);

    // New work on the branch, after the merge: to publish.
    f.git(&consumer, &["reset", "-q", "--hard", "origin/master"]);
    fs::write(consumer.join("value.txt"), "consumer-3").unwrap();
    f.git(&consumer, &["commit", "-qam", "consumer-3"]);
    let out = stdout(&f.swl(&f.root, &["status", "--workspace", &ws_s]));
    assert_row(
        &out,
        "swan-lake",
        "local",
        "swl publish swan-lake",
        "anyone",
    );
}

#[test]
fn status_shows_a_branch_behind_its_base_and_refresh_once_the_base_lock_moved() {
    let f = Forge::new("status-behind");
    f.api.make_private("swan-lake");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &[
            "start",
            "SL-0015-behind",
            "swan-lake",
            "swan-lake-common@lib",
        ],
    ));
    let ws = work.join("SL-0015-behind");
    let t = Change {
        consumer: ws.join("swan-lake"),
        common: ws.join("swan-lake-common@lib"),
        ws,
        f,
        keys,
    };
    let (common, consumer) = ("swan-lake-common@lib", "swan-lake");
    let branch = "sl-0015-behind";
    // common#1, merged and promoted at its head; the consumer's swan-lake#2
    // names it, with green CI: next, swl land.
    let c2 = t.commit(&t.common, "c2");
    t.f.git(&t.common, &["push", "-q", "origin", branch]);
    let forge_common = t.f.forge_repo("swan-lake-common");
    for r in [
        "refs/pull/1/head",
        "refs/heads/master",
        "refs/heads/current",
    ] {
        t.f.git(&forge_common, &["update-ref", r, &c2]);
    }
    t.f.api.set_pr(
        "swan-lake-common",
        1,
        "merged",
        "refs/pull/1/head",
        &c2,
        Some(&c2),
    );
    t.commit(&t.consumer, "consumer-2");
    fs::write(
        t.consumer.join("swl.toml"),
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    )
    .unwrap();
    t.f.git(&t.consumer, &["add", "swl.toml"]);
    t.f.git(&t.consumer, &["commit", "-qm", "swl: manifest"]);
    t.f.git(&t.consumer, &["push", "-q", "origin", branch]);
    let head = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    let forge_consumer = t.f.forge_repo("swan-lake");
    t.f.git(&forge_consumer, &["update-ref", "refs/pull/2/head", &head]);
    t.f.api.set_pr("swan-lake", 2, "open", branch, &head, None);
    t.f.api.set_status("swan-lake", &head, "success");
    let out = t.status(true);
    assert_row(&out, consumer, "CI green", "swl land", "owner");
    assert!(!out.contains("behind origin/master"), "{out}");

    // The consumer's master moves on, without its lock: behind, but land
    // rebases it anyway.
    t.f.commit_file_on_forge("swan-lake", "master", "other.txt", "o");
    let out = t.status(true);
    assert_row(&out, consumer, "CI green", "swl land", "owner");
    assert_eq!(
        detail(&out, "behind origin/master"),
        "behind origin/master by 1"
    );
    // Common's master moves on too: its checkout's branch, merged, is in
    // the base, so it is not said to be behind; with a commit of its own it
    // is.
    let c3 = t.f.commit_on_forge("swan-lake-common", "master", "c3");
    t.f.git(&forge_common, &["update-ref", "refs/heads/current", &c3]);
    let shared_behind = |out: &str| {
        out.lines()
            .skip_while(|l| !l.contains(&format!("lib: {common}")))
            .map(unglyphed)
            .find(|l| l.starts_with("behind "))
            .map(str::to_string)
    };
    let out = t.status(true);
    assert_eq!(shared_behind(&out), None, "{out}");
    t.commit(&t.common, "c4");
    let out = t.status(true);
    assert_eq!(
        shared_behind(&out).as_deref(),
        Some("behind origin/master by 1"),
        "{out}"
    );
    t.f.git(&t.common, &["reset", "-q", "--hard", &c2]);

    // A bump on the consumer's master moves its lock: the MR's green CI
    // tested the old one, so swl refresh comes first.
    let bumper = t.f.clone_elsewhere("swan-lake", "bumper");
    stdout(&t.f.nix(&bumper, &["flake", "update", "lib"]));
    t.f.git(&bumper, &["commit", "-qam", "swl: bump common to c3"]);
    t.f.git(&bumper, &["push", "-q", "origin", "HEAD:master"]);
    let out = t.status(true);
    assert_row(&out, consumer, "CI green", "swl refresh", "anyone");
    assert_eq!(
        detail(&out, "behind origin/master by 2"),
        "behind origin/master by 2; origin/master moved flake.lock since the merge base (a bump or a landing)"
    );
    // The same from the published MR alone.
    let out = t.status_from("swan-lake#2");
    assert_row(&out, consumer, "CI green", "swl refresh", "anyone");
    assert!(
        detail(&out, "behind origin/master by 2")
            .ends_with("moved flake.lock since the merge base (a bump or a landing)"),
        "{out}"
    );
}

#[test]
fn status_shows_a_running_experiments_common_mr_as_an_experiment() {
    let f = Forge::new("status-experiment");
    f.api.make_private("swan-lake");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0108-exp", "swan-lake", "swan-lake-common@lib"],
    ));
    let ws = work.join("SL-0108-exp");
    let t = Change {
        consumer: ws.join("swan-lake"),
        common: ws.join("swan-lake-common@lib"),
        ws,
        f,
        keys,
    };
    let branch = "sl-0108-exp";
    // common#1, its CI green, and swan-lake#2 naming it.
    let c2 = t.commit(&t.common, "c2");
    t.f.git(&t.common, &["push", "-q", "origin", branch]);
    t.f.git(
        &t.f.forge_repo("swan-lake-common"),
        &["update-ref", "refs/pull/1/head", &c2],
    );
    t.f.api
        .set_pr("swan-lake-common", 1, "open", branch, &c2, None);
    t.f.api.set_status("swan-lake-common", &c2, "success");
    fs::write(
        t.consumer.join("swl.toml"),
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    )
    .unwrap();
    t.f.git(&t.consumer, &["add", "swl.toml"]);
    t.f.git(&t.consumer, &["commit", "-qm", "swl: manifest"]);
    t.f.git(&t.consumer, &["push", "-q", "origin", branch]);
    let head = t.f.git(&t.consumer, &["rev-parse", "HEAD"]);
    t.f.git(
        &t.f.forge_repo("swan-lake"),
        &["update-ref", "refs/pull/2/head", &head],
    );
    t.f.api.set_pr("swan-lake", 2, "open", branch, &head, None);
    let (common, consumer) = ("swan-lake-common@lib", "swan-lake");

    // A plain common MR: merged by the owner, then landed.
    let out = t.status(true);
    assert_row(
        &out,
        common,
        "CI green",
        "merge swan-lake-common#1",
        "owner",
    );

    // swan-lake's master locks its branch as common-next: a running
    // experiment, which swl experiment promote lands, not publish or land.
    t.f.lock_experiment("swan-lake", "common-next", Some(branch));
    let experiment = "experiment (common-next of swan-lake)";
    let out = t.status(true);
    assert_row(&out, common, experiment, "swl experiment promote", "owner");
    assert!(
        detail(&out, "swan-lake-common#1 is the running experiment").ends_with(
            "common-next of swan-lake: swl experiment promote lands it, not swl land; to \
                 build or inspect it: swl start swan-lake-common#1"
        ),
        "{out}"
    );
    assert_row(
        &out,
        consumer,
        "CI pending (no status yet)",
        "wait for swan-lake-common#1 (swl experiment promote)",
        "owner",
    );
    assert!(!row(&out, common).contains("publish"), "{out}");
    assert!(!row(&out, consumer).contains("land"), "{out}");
    // Without a workspace: the consumer MR's entry, and common's MR as the
    // consumer.
    let out = t.status_from("swan-lake#2");
    assert_row(
        &out,
        "swan-lake-common#1",
        experiment,
        "swl experiment promote",
        "owner",
    );
    let out = t.status_from("swan-lake-common#1");
    assert_row(
        &out,
        "swan-lake-common",
        experiment,
        "swl experiment promote",
        "owner",
    );

    // The experiment input dropped: a plain MR again.
    t.f.lock_experiment("swan-lake", "common-next", None);
    let out = t.status(true);
    assert_row(
        &out,
        common,
        "CI green",
        "merge swan-lake-common#1",
        "owner",
    );
}

#[test]
fn a_checkout_on_a_running_experiments_branch_is_an_experiment_and_its_local_work_is_refused() {
    let f = Forge::new("status-experiment-branch");
    f.api.make_private("swan-lake");
    let keys = f.login().display().to_string();
    let branch = "sl-0108-exp";
    // The experiment's branch on the forge, which swan-lake's master locks
    // as common-next.
    let e1 = f.commit_on_forge("swan-lake-common", branch, "e1");
    f.lock_experiment("swan-lake", "common-next", Some(branch));
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0108-exp", "swan-lake", "swan-lake-common@lib"],
    ));
    let ws = work.join("SL-0108-exp");
    let t = Change {
        consumer: ws.join("swan-lake"),
        common: ws.join("swan-lake-common@lib"),
        ws,
        f,
        keys,
    };
    let (common, consumer) = ("swan-lake-common@lib", "swan-lake");
    let forge_common = t.f.forge_repo("swan-lake-common");
    let ws_arg = t.ws.display().to_string();
    let swl = |args: &[&str]| {
        let mut all = args.to_vec();
        all.extend(["--workspace", &ws_arg]);
        t.f.swl_env(&t.f.root, &all, &[("SWL_FJ_KEYS", &t.keys)])
    };
    let ls_line = || {
        let ls = stdout(&t.f.swl_env(&t.f.root, &["ls"], &[("SWL_FJ_KEYS", &t.keys)]));
        ls.lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .find(|l| l.starts_with("SL-0108-exp "))
            .unwrap_or_else(|| panic!("no workspace line in\n{ls}"))
    };
    let on_forge =
        |b: &str| support::git_in(&forge_common, &["rev-parse", "--verify", "--quiet", b]);
    let experiment = "experiment (common-next of swan-lake)";
    let running = "the branch sl-0108-exp is the running experiment common-next of swan-lake: swl \
                   experiment promote lands it, not swl land";
    let fix = "fix it on master instead (swl publish refuses local work on an experiment)";
    let refused = "swl publish does not publish work on an experiment; an experiment's branch \
                   holds only what swl writes: make the fix on master instead, in a workspace \
                   off master, conditional where the experiment's dependencies differ; the next merge \
                   train brings it into the experiment";

    // At the experiment's branch on origin: the owner's promotion is next,
    // and publish writes nothing for it.
    assert_eq!(t.f.git(&t.common, &["rev-parse", "HEAD"]), e1);
    let out = t.status(true);
    assert_row(&out, common, experiment, "swl experiment promote", "owner");
    assert_eq!(detail(&out, "the branch sl-0108-exp"), running);
    // The consumer does not hold it as a change to publish.
    assert_row(
        &out,
        consumer,
        "no change (HEAD is in origin/master)",
        "-",
        "nobody",
    );
    assert!(!row(&out, common).contains("publish"), "{out}");
    assert!(!row(&out, consumer).contains("publish"), "{out}");
    let log = stdout(&swl(&["publish", "swan-lake"]));
    assert!(
        log.contains(
            "HEAD is in origin/sl-0108-exp, the running experiment common-next of swan-lake, \
             which locks the branch itself, not a swl.toml entry: none \
             is written for swan-lake's lib; swl experiment promote lands its MR"
        ),
        "{log}"
    );
    assert!(!t.consumer.join("swl.toml").exists(), "{log}");
    assert!(
        !t.f.api.writes().iter().any(|w| w.starts_with("POST")),
        "{:?}",
        t.f.api.writes()
    );
    assert_eq!(
        ls_line(),
        format!("SL-0108-exp {experiment} waits: owner next: swl experiment promote")
    );
    support::failed(
        &swl(&["land", "--foreground", "--timeout", "0"]),
        3,
        &format!("waits for the owner: {common}: {running}; next: swl experiment promote\n"),
    );

    // A commit of its own on the experiment's branch: flagged, for anyone,
    // and refused by publish before anything is pushed.
    t.commit(&t.common, "c2");
    let out = t.status(true);
    assert_row(&out, common, experiment, fix, "anyone");
    assert_eq!(
        detail(&out, "sl-0108-exp is the running"),
        "sl-0108-exp is the running experiment common-next of swan-lake, and has commits not on \
         origin/sl-0108-exp: local work on an experiment, which swl publish refuses; fix it on \
         master instead"
    );
    assert!(!out.contains("git push"), "{out}");
    assert_eq!(
        ls_line(),
        format!("SL-0108-exp {experiment} waits: anyone next: {fix}")
    );
    support::failed(
        &swl(&["land", "--foreground", "--timeout", "0"]),
        4,
        &format!("waits for anyone: {common}: {running}; next: {fix}\n"),
    );
    support::failed(
        &swl(&["publish", "swan-lake"]),
        2,
        &format!(
            "swan-lake-common@lib: sl-0108-exp is the running experiment common-next of \
             swan-lake, and has commits not on origin/sl-0108-exp: {refused}"
        ),
    );
    assert_eq!(on_forge(branch).as_deref(), Some(e1.as_str()));

    // Uncommitted changes alone: flagged and refused too.
    t.f.git(&t.common, &["reset", "-q", "--hard", &e1]);
    fs::write(t.common.join("value.txt"), "c3").unwrap();
    let out = t.status(true);
    assert_row(&out, common, experiment, fix, "anyone");
    assert!(
        detail(&out, "sl-0108-exp is the running").contains(", and has uncommitted changes: "),
        "{out}"
    );
    support::failed(
        &swl(&["publish", "swan-lake"]),
        2,
        "sl-0108-exp is the running experiment common-next of swan-lake, and has uncommitted \
         changes: swl publish does not publish work on an experiment",
    );
    t.f.git(&t.common, &["checkout", "--", "value.txt"]);

    // The same on a branch made from the experiment's.
    t.f.git(&t.common, &["switch", "-qc", "sl-0108-fix"]);
    t.commit(&t.common, "c4");
    let out = t.status(true);
    assert_row(&out, common, experiment, fix, "anyone");
    assert_eq!(
        detail(&out, "sl-0108-fix is made"),
        "sl-0108-fix is made from sl-0108-exp, the running experiment common-next of swan-lake, \
         and has commits not on origin/sl-0108-exp: local work on an experiment, which swl \
         publish refuses; fix it on master instead"
    );
    support::failed(
        &swl(&["publish", "swan-lake"]),
        2,
        &format!(
            "swan-lake-common@lib: sl-0108-fix is made from sl-0108-exp, the running experiment \
             common-next of swan-lake, and has commits not on origin/sl-0108-exp: {refused}"
        ),
    );
    assert_eq!(on_forge("sl-0108-fix"), None);
    assert_eq!(on_forge(branch).as_deref(), Some(e1.as_str()));

    // Such a branch without commits of its own: nothing to publish.
    t.f.git(&t.common, &["reset", "-q", "--hard", &e1]);
    let log = stdout(&swl(&["publish", "swan-lake"]));
    assert!(
        log.contains("HEAD is in origin/sl-0108-exp, the running experiment"),
        "{log}"
    );
    assert_eq!(on_forge("sl-0108-fix"), None);
    assert!(!t.consumer.join("swl.toml").exists(), "{log}");
    assert!(
        !t.f.api.writes().iter().any(|w| w.starts_with("POST")),
        "{:?}",
        t.f.api.writes()
    );
}

#[test]
fn common_alone_on_a_running_experiment_is_refused_and_other_branches_keep_the_lock_check() {
    let f = Forge::new("status-experiment-alone");
    let keys = f.login().display().to_string();
    let branch = "sl-0108-exp";
    let e1 = f.commit_on_forge("swan-lake-common", branch, "e1");
    f.lock_experiment("swan-lake", "common-next", Some(branch));
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0108-exp", "swan-lake-common"]));
    let ws = work.join("SL-0108-exp");
    let common = ws.join("swan-lake-common");
    let forge_common = f.forge_repo("swan-lake-common");
    let ws_arg = ws.display().to_string();
    let swl = |args: &[&str]| {
        let mut all = args.to_vec();
        all.extend(["--workspace", &ws_arg]);
        f.swl_env(&f.root, &all, &[("SWL_FJ_KEYS", &keys)])
    };
    let publish = || swl(&["publish", "swan-lake-common"]);
    let commit = |value: &str| {
        fs::write(common.join("value.txt"), value).unwrap();
        f.git(&common, &["commit", "-qam", value]);
    };
    let on_forge =
        |b: &str| support::git_in(&forge_common, &["rev-parse", "--verify", "--quiet", b]);
    let posts = || {
        f.api
            .writes()
            .iter()
            .filter(|w| w.starts_with("POST"))
            .count()
    };
    let experiment = "experiment (common-next of swan-lake)";
    let fix = "fix it on master instead (swl publish refuses local work on an experiment)";

    // At the experiment's branch on origin: nothing to publish.
    assert_eq!(f.git(&common, &["rev-parse", "HEAD"]), e1);
    let log = stdout(&publish());
    assert!(
        log.contains(
            "HEAD is in origin/sl-0108-exp, the running experiment common-next of swan-lake: \
             nothing to publish; swl experiment promote lands its MR"
        ),
        "{log}"
    );
    assert!(!common.join("swl.toml").exists(), "{log}");
    assert_eq!(posts(), 0, "{:?}", f.api.writes());

    // A commit of its own: refused, naming the experiment, not the lock
    // check against master; status flags it.
    commit("c2");
    let out = publish();
    support::failed(
        &out,
        2,
        "swan-lake-common: sl-0108-exp is the running experiment common-next of swan-lake, and \
         has commits not on origin/sl-0108-exp: swl publish does not publish work on an \
         experiment; an experiment's branch holds only what swl writes: make the fix on master \
         instead",
    );
    assert!(
        !support::text(&out).contains("flake.lock"),
        "{}",
        support::text(&out)
    );
    assert_eq!(on_forge(branch).as_deref(), Some(e1.as_str()));
    let out = stdout(&swl(&["status"]));
    assert_row(&out, "swan-lake-common", experiment, fix, "anyone");
    assert!(
        out.contains(
            "sl-0108-exp is the running experiment common-next of swan-lake, and has commits not \
             on origin/sl-0108-exp: local work on an experiment, which swl publish refuses; fix it \
             on master instead"
        ),
        "{out}"
    );

    // On a branch made from it: refused too.
    f.git(&common, &["switch", "-qc", "sl-0108-fix"]);
    support::failed(
        &publish(),
        2,
        "swan-lake-common: sl-0108-fix is made from sl-0108-exp, the running experiment \
         common-next of swan-lake, and has commits not on origin/sl-0108-exp: swl publish does \
         not publish work on an experiment",
    );
    let out = stdout(&swl(&["status"]));
    assert_row(&out, "swan-lake-common", experiment, fix, "anyone");
    assert_eq!(on_forge("sl-0108-fix"), None);
    assert_eq!(posts(), 0, "{:?}", f.api.writes());

    // An ordinary branch off master that changes flake.lock: the lock check.
    f.git(
        &common,
        &["switch", "-qc", "sl-0111-plain", "origin/master"],
    );
    let lock = fs::read_to_string(common.join("flake.lock")).unwrap();
    fs::write(
        common.join("flake.lock"),
        lock.replace("\"version\": 7", "\"version\":  7"),
    )
    .unwrap();
    f.git(&common, &["commit", "-qam", "touch the lock"]);
    support::failed(&publish(), 2, "must not change flake.lock");
    assert_eq!(on_forge("sl-0111-plain"), None);

    // Without the lock change: published.
    f.git(&common, &["reset", "-q", "--hard", "origin/master"]);
    commit("plain");
    let head = f.git(&common, &["rev-parse", "HEAD"]);
    let log = stdout(&publish());
    assert!(log.contains("opened MR"), "{log}");
    assert_eq!(on_forge("sl-0111-plain"), Some(head));
    assert_eq!(posts(), 1, "{:?}", f.api.writes());
}

#[test]
fn status_compares_common_next_with_the_locked_common() {
    let f = Forge::new("status-next");
    f.api.make_private("swan-lake");
    let keys = f.login().display().to_string();
    let e1 = f.lock_common_next();
    let c2 = f.commit_on_forge("swan-lake-common", "master", "c2");
    let c3 = f.bump_common(&["c3"]);
    let short = |r: &str| r[..7].to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &[
            "start",
            "SL-0020-next",
            "swan-lake",
            "swan-lake-common@common-next",
        ],
    ));
    let ws = work.join("SL-0020-next");
    let t = Change {
        consumer: ws.join("swan-lake"),
        common: ws.join("swan-lake-common@common-next"),
        ws,
        f,
        keys,
    };
    let lacks = format!(
        "(lacks: {} swan-lake-common: c3; {} swan-lake-common: c2)",
        short(&c3),
        short(&c2)
    );
    // The experiment's checkout at the locked common-next: compared with
    // both locks; the consumer says that common-next is behind lib.
    t.f.git(&t.common, &["reset", "-q", "--hard", &e1]);
    let out = t.status(true);
    assert_eq!(
        detail(&out, "swan-lake: common-next locked"),
        format!(
            "swan-lake: common-next locked {}, ahead 0, behind 0",
            short(&e1)
        )
    );
    assert_eq!(
        detail(&out, "swan-lake: lib locked"),
        format!(
            "swan-lake: lib locked {}, ahead 1, behind 2 {lacks}",
            short(&c3)
        )
    );
    let behind = format!(
        "common-next locked {} is behind lib locked {} by 2 {lacks}",
        short(&e1),
        short(&c3)
    );
    assert_eq!(detail(&out, "common-next locked "), behind);
    // A notice only: the consumer row is as without it.
    assert_row(
        &out,
        "swan-lake",
        "no change (HEAD is in origin/master)",
        "-",
        "nobody",
    );
    // The same from a published consumer MR at that lock.
    let head = t.commit(&t.consumer, "consumer-2");
    t.f.git(&t.consumer, &["push", "-q", "origin", "sl-0020-next"]);
    let forge_consumer = t.f.forge_repo("swan-lake");
    t.f.git(&forge_consumer, &["update-ref", "refs/pull/3/head", &head]);
    t.f.api
        .set_pr("swan-lake", 3, "open", "sl-0020-next", &head, None);
    let out = t.status_from("swan-lake#3");
    assert_eq!(detail(&out, "common-next locked "), behind);

    // The experiment merges common and is relocked: not behind, no line.
    t.f.git(&t.common, &["merge", "-q", "--no-edit", "-X", "ours", &c3]);
    let merged = t.f.git(&t.common, &["rev-parse", "HEAD"]);
    t.f.git(&t.common, &["push", "-q", "origin", "HEAD:next"]);
    stdout(&t.f.nix(&t.consumer, &["flake", "update", "common-next"]));
    let out = t.status(true);
    assert!(!out.contains("is behind lib"), "{out}");
    assert_eq!(
        detail(&out, "swan-lake: common-next locked"),
        format!(
            "swan-lake: common-next locked {}, ahead 0, behind 0",
            short(&merged)
        )
    );
    assert_eq!(
        detail(&out, "swan-lake: lib locked"),
        format!("swan-lake: lib locked {}, ahead 2, behind 0", short(&c3))
    );

    // Common moves on by a bump that the checkout's repository has not
    // fetched yet: its line compares after the fetch, as the consumer's.
    let c4 = t.f.bump_common(&["c4"]);
    stdout(&t.f.nix(&t.consumer, &["flake", "update", "lib"]));
    let lacks = format!("(lacks: {} swan-lake-common: c4)", short(&c4));
    let out = t.status(true);
    assert_eq!(
        detail(&out, "swan-lake: lib locked"),
        format!(
            "swan-lake: lib locked {}, ahead 2, behind 1 {lacks}",
            short(&c4)
        )
    );
    assert_eq!(
        detail(&out, "common-next locked "),
        format!(
            "common-next locked {} is behind lib locked {} by 1 {lacks}",
            short(&merged),
            short(&c4)
        )
    );

    // A locked rev that is not in the local repo is said so.
    let missing = "1234567890123456789012345678901234567890";
    let lock = t.consumer.join("flake.lock");
    let text = fs::read_to_string(&lock).unwrap();
    assert!(text.contains(&merged));
    fs::write(&lock, text.replace(&merged, missing)).unwrap();
    let out = t.status(true);
    assert_eq!(
        detail(&out, "swan-lake: common-next locked"),
        "swan-lake: common-next locked 1234567, not in the local repo"
    );
    assert_eq!(
        detail(&out, "common-next locked "),
        format!(
            "common-next locked 1234567 against lib locked {}: unknown (1234567 is not in the \
             local repo)",
            short(&c4)
        )
    );
}

#[test]
fn status_says_when_the_change_s_consumer_locks_common_behind_its_promotion_branch() {
    let f = Forge::new("status-promoted");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0021-behind", "swan-lake"]));
    let ws = work.join("SL-0021-behind");
    let t = Change {
        consumer: ws.join("swan-lake"),
        common: ws.join("swan-lake-common@lib"),
        ws,
        f,
        keys,
    };
    let out = t.status(true);
    assert!(!out.contains("consumers behind"), "{out}");
    let forge_common = t.f.forge_repo("swan-lake-common");
    let lib = t.f.git(&forge_common, &["rev-parse", "current"]);
    let c2 = t.f.commit_on_forge("swan-lake-common", "master", "c2");
    t.f.git(&forge_common, &["update-ref", "refs/heads/current", &c2]);
    let short = |r: &str| r[..7].to_string();
    let out = t.status(true);
    assert!(
        out.contains(&format!(
            "\nconsumers behind current at {}, at their bases (swl bump moves them):\n  swan-lake \
             origin/master: lib locked {} is behind current at {} by 1\n",
            short(&c2),
            short(&lib),
            short(&c2)
        )),
        "{out}"
    );
    t.f.bump_common(&["c3"]);
    let out = t.status(true);
    assert!(!out.contains("consumers behind"), "{out}");
}

#[test]
fn status_reads_the_promoted_common_from_the_change_s_consumers_alone() {
    let f = Forge::new("status-promoted-own");
    f.add_consumer("nixos-config");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(&work, &["start", "SL-0022-behind", "swan-lake"]));
    // Another consumer that cannot be fetched: status does not fetch it.
    f.git(
        &f.source("nixos-config"),
        &["remote", "set-url", "origin", "/nonexistent/nixos-config"],
    );
    let forge_common = f.forge_repo("swan-lake-common");
    let c2 = f.commit_on_forge("swan-lake-common", "master", "c2");
    f.git(&forge_common, &["update-ref", "refs/heads/current", &c2]);
    let ws = work.join("SL-0022-behind").display().to_string();
    let text = stdout(&f.swl_env(
        &f.root,
        &["status", "--workspace", &ws],
        &[("SWL_FJ_KEYS", &keys)],
    ));
    assert!(
        text.contains(&format!(
            "\nconsumers behind current at {}, at their bases (swl bump moves them):\n  swan-lake \
             origin/master:",
            &c2[..7]
        )),
        "{text}"
    );
    assert!(!text.contains("nixos-config"), "{text}");
}

#[test]
fn a_promoted_shared_checkout_whose_consumer_base_locks_it_is_landed() {
    let f = Forge::new("status-landed-base");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0010-x", "swan-lake", "swan-lake-common@lib"],
    ));
    let ws = work.join("SL-0010-x");
    let t = Change {
        consumer: ws.join("swan-lake"),
        common: ws.join("swan-lake-common@lib"),
        ws,
        f,
        keys,
    };
    let (common, consumer) = ("swan-lake-common@lib", "swan-lake");
    let c2 = t.commit(&t.common, "c2");
    t.push(&t.common);
    fs::write(
        t.consumer.join("swl.toml"),
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    )
    .unwrap();
    t.f.git(&t.consumer, &["add", "swl.toml"]);
    t.f.git(&t.consumer, &["commit", "-qm", "swl: manifest"]);
    t.push(&t.consumer);
    // Common's MR merged and promoted.
    let forge_common = t.f.forge_repo("swan-lake-common");
    t.f.git(&forge_common, &["update-ref", "refs/pull/1/head", &c2]);
    t.f.git(&forge_common, &["update-ref", "refs/heads/master", &c2]);
    t.f.git(&forge_common, &["update-ref", "refs/heads/current", &c2]);
    t.f.api.set_pr(
        "swan-lake-common",
        1,
        "merged",
        "refs/pull/1/head",
        &c2,
        Some(&c2),
    );
    let out = t.status(true);
    assert_row(&out, common, "promoted", "swl land", "owner");

    // Landed by a merge train: the consumer's master has the manifest
    // commit, then relocks lib to c2 and drops swl.toml, and the consumer's
    // branch is gone. The workspace's consumer checkout still locks lib from
    // before, so the consumer row is no change, not landed.
    let seed = t.f.clone_elsewhere("swan-lake", "landing-seed");
    t.f.git(&seed, &["merge", "-q", "--ff-only", "origin/sl-0010-x"]);
    t.f.git(&seed, &["rm", "-q", "swl.toml"]);
    stdout(&t.f.nix(&seed, &["flake", "update", "lib"]));
    t.f.git(
        &seed,
        &["commit", "-qam", "swl: land swan-lake-common#1 (lib)"],
    );
    t.f.git(
        &seed,
        &["push", "-q", "origin", "HEAD:master", ":sl-0010-x"],
    );
    fs::remove_dir_all(&seed).unwrap();
    let out = t.status(true);
    assert_row(&out, common, "landed", "-", "nobody");
    assert!(
        out.contains(&format!(
            "  landed in swan-lake: origin/master locks lib at {}\n",
            &c2[..12]
        )),
        "{out}"
    );
    assert_row(
        &out,
        consumer,
        "no change (HEAD is in origin/master)",
        "-",
        "nobody",
    );
    assert!(
        out.contains("swan-lake: lib locked "),
        "the checkout's own lock is still shown: {out}"
    );
}

#[test]
fn a_stacked_mr_is_found_by_its_head_publish_stops_at_it_and_status_shows_its_base() {
    let f = Forge::new("status-stacked");
    let keys = f.login().display().to_string();
    let work = f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&f.swl(
        &work,
        &["start", "SL-0011-x", "swan-lake", "swan-lake-common@lib"],
    ));
    let ws = work.join("SL-0011-x");
    let t = Change {
        consumer: ws.join("swan-lake"),
        common: ws.join("swan-lake-common@lib"),
        ws,
        f,
        keys,
    };
    let (common, consumer) = ("swan-lake-common@lib", "swan-lake");
    let ws_arg = t.ws.display().to_string();
    let swl = |args: &[&str]| {
        let mut all = args.to_vec();
        all.extend(["--workspace", &ws_arg]);
        t.f.swl_env(&t.f.root, &all, &[("SWL_FJ_KEYS", &t.keys)])
    };
    let forge_common = t.f.forge_repo("swan-lake-common");
    // MR 1 of the parent branch into master; MR 2 of the workspace's branch,
    // made by hand, stacked onto it.
    let parent =
        t.f.commit_on_forge("swan-lake-common", "sl-0011-parent", "p");
    t.f.git(&forge_common, &["update-ref", "refs/pull/1/head", &parent]);
    t.f.api.set_pr(
        "swan-lake-common",
        1,
        "open",
        "sl-0011-parent",
        &parent,
        None,
    );
    let c2 = t.commit(&t.common, "c2");
    t.f.git(&t.common, &["push", "-q", "origin", "sl-0011-x"]);
    t.f.git(&forge_common, &["update-ref", "refs/pull/2/head", &c2]);
    t.f.api
        .set_pr("swan-lake-common", 2, "draft", "sl-0011-x", &c2, None);
    t.f.api.set_pr_base("swan-lake-common", 2, "sl-0011-parent");
    t.commit(&t.consumer, "consumer-2");

    // publish finds MR 2 by its head and stops before it pushes anything:
    // no second MR into master, which would carry the parent's commits.
    support::failed(
        &swl(&["publish", "swan-lake"]),
        2,
        &format!(
            "swan-lake-common@lib: {}, the MR of sl-0011-x, merges into sl-0011-parent, not \
             master: it is stacked onto {}, the MR of sl-0011-parent, and swl neither publishes \
             nor lands stacked MRs, nor opens a second MR for sl-0011-x; land \
             swan-lake-common#1 first, then retarget swan-lake-common#2 to master, then rerun \
             swl publish",
            mention("swan-lake-common", 2),
            mention("swan-lake-common", 1)
        ),
    );
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());
    assert!(!t.consumer.join("swl.toml").exists());
    assert!(
        support::git_in(
            &t.f.forge_repo("swan-lake"),
            &["rev-parse", "--verify", "--quiet", "sl-0011-x"]
        )
        .is_none()
    );

    // status names its base, and the parent to land first.
    let stacked = "MR stacked onto sl-0011-parent";
    let unstack = "land swan-lake-common#1 first, then retarget swan-lake-common#2 to master";
    let out = t.status(true);
    assert_row(&out, common, stacked, unstack, "anyone");
    assert_eq!(
        detail(&out, "swan-lake-common#2 merges"),
        format!(
            "swan-lake-common#2 merges into sl-0011-parent, not master: stacked onto \
             swan-lake-common#1, the MR of sl-0011-parent  {}",
            mr_url("swan-lake-common", 2)
        )
    );

    // Retargeted to master: publish uses MR 2 as before and opens only the
    // consumer's MR.
    t.f.api.set_pr_base("swan-lake-common", 2, "master");
    let log = stdout(&swl(&["publish", "swan-lake"]));
    assert!(
        log.contains(&format!(
            "MR {} is open for sl-0011-x",
            mention("swan-lake-common", 2)
        )),
        "{log}"
    );
    let creates: Vec<String> =
        t.f.api
            .writes()
            .into_iter()
            .filter(|w| w.starts_with("POST "))
            .collect();
    assert_eq!(creates.len(), 1, "{creates:?}");
    assert!(
        creates[0].starts_with("POST /api/v1/repos/binarin/swan-lake/pulls "),
        "{creates:?}"
    );
    let out = t.status(true);
    assert_row(&out, common, "MR open (draft)", "wait for CI", "nobody");
    assert!(!out.contains("MR stacked onto"), "{out}");

    // Stacked again after publish: the swl.toml entry's MR shows its base
    // too; a consumer MR into another branch, without an open MR of that
    // branch, is to retarget.
    t.f.api.set_pr_base("swan-lake-common", 2, "sl-0011-parent");
    t.f.api.set_pr_base("swan-lake", 1, "sl-0011-gone");
    let out = t.status(true);
    assert_row(&out, common, stacked, unstack, "anyone");
    assert_row(
        &out,
        consumer,
        "MR stacked onto sl-0011-gone",
        "retarget swan-lake#1 to master",
        "anyone",
    );
    assert!(
        out.contains(
            "swan-lake#1 merges into sl-0011-gone, not master: stacked onto sl-0011-gone, which \
             no open MR has as its head"
        ),
        "{out}"
    );
}
