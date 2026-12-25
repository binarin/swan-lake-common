//! A user without write access (a bot's read-only account) publishes
//! through Forgejo's AGit flow, and works with the MRs so made: `publish`,
//! `status`, `ls`, joining with `start`, `ws remove` and `refresh`, on a
//! forge whose repos take AGit pushes as Forgejo does ([`Forge::agit`]).

mod support;

use std::{fs, path::Path};

use support::{Forge, mention, stdout};

/// The user that the fake forge refuses branch pushes of; Forgejo labels
/// its AGit MRs with its login lower-cased.
const BOT: &str = "Bot";

/// The status row of `name`, its padding collapsed: `<name>  <stage>
/// waits: …`.
fn row(out: &str, name: &str) -> String {
    out.lines()
        .map(|l| l.trim_start_matches(['│', '├', '└', '─', ' ']))
        .map(|l| {
            l.split_once(": ")
                .filter(|(p, _)| !p.contains(' '))
                .map_or(l, |(_, r)| r)
        })
        .find(|l| l.starts_with(&format!("{name}  ")))
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|| panic!("no row {name:?} in\n{out}"))
}

struct Bot {
    f: Forge,
    keys: String,
}

impl Bot {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        f.api.make_private("swan-lake");
        f.agit("swan-lake-common");
        f.agit("swan-lake");
        *f.api.user.lock().unwrap() = Some(BOT.into());
        let keys = f.login().display().to_string();
        Self { f, keys }
    }

    /// swl as the bot, with its fj login.
    fn swl(&self, dir: &Path, args: &[&str]) -> std::process::Output {
        self.f.swl_env(
            dir,
            args,
            &[("SWL_FJ_KEYS", &self.keys), ("FAKE_FORGE_USER", BOT)],
        )
    }

    fn commit(&self, dir: &Path, value: &str) -> String {
        fs::write(dir.join("value.txt"), value).unwrap();
        self.f.git(dir, &["commit", "-qam", value]);
        self.f.git(dir, &["rev-parse", "HEAD"])
    }

    /// The MR `repo#n` as the fake forge has it.
    fn mr(&self, repo: &str, n: u64) -> serde_json::Value {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let body = self.f.api.responses.lock().unwrap().get(&path).cloned();
        serde_json::from_str(&body.unwrap_or_else(|| panic!("no MR {repo}#{n}"))).unwrap()
    }

    fn mr_count(&self, repo: &str) -> usize {
        let prefix = format!("/api/v1/repos/binarin/{repo}/pulls/");
        self.f
            .api
            .responses
            .lock()
            .unwrap()
            .keys()
            .filter(|p| {
                p.strip_prefix(&prefix)
                    .is_some_and(|n| n.parse::<u64>().is_ok())
            })
            .count()
    }

    fn pull_head(&self, repo: &str, n: u64) -> String {
        self.f.git(
            &self.f.forge_repo(repo),
            &["rev-parse", &format!("refs/pull/{n}/head")],
        )
    }

    /// Opens an AGit MR from HEAD of `dir` into `base` as the bot, by
    /// hand: a push to `refs/for/<base>/<topic>`.
    fn agit_push(&self, dir: &Path, base: &str, topic: &str) {
        let mut c = std::process::Command::new("git");
        self.f.env(&mut c, &self.f.base_path);
        let refspec = format!("HEAD:refs/for/{base}/{topic}");
        stdout(
            &c.env("FAKE_FORGE_USER", BOT)
                .arg("-C")
                .arg(dir)
                .args(["push", "-q", "origin", &refspec])
                .output()
                .unwrap(),
        );
    }

    /// The MR `repo#n` merged as `commit`, which its base has.
    fn merged(&self, repo: &str, n: u64, commit: &str) {
        let mut mr = self.mr(repo, n);
        mr["state"] = "closed".into();
        mr["merged"] = true.into();
        mr["merge_commit_sha"] = commit.into();
        self.f.api.responses.lock().unwrap().insert(
            format!("/api/v1/repos/binarin/{repo}/pulls/{n}"),
            mr.to_string(),
        );
    }

    fn has_branch(&self, repo: &str, branch: &str) -> bool {
        support::git_in(
            &self.f.forge_repo(repo),
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_some()
    }
}

#[test]
fn a_bot_publishes_through_agit_and_works_with_its_mrs() {
    let b = Bot::new("agit");
    let work = b.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&b.swl(
        &work,
        &["start", "SL-0010-x", "swan-lake", "swan-lake-common@lib"],
    ));
    let ws = work.join("SL-0010-x");
    let (consumer, common) = (ws.join("swan-lake"), ws.join("swan-lake-common@lib"));
    let c2 = b.commit(&common, "c2");
    b.commit(&consumer, "consumer-2");

    // The forge refuses the branches; AGit opens both MRs, titled and
    // described by push options.
    let log = stdout(&b.swl(&ws, &["publish", "swan-lake"]));
    assert!(
        log.contains(
            "origin refuses a push of sl-0010-x (no write access): opening its MR through AGit"
        ),
        "{log}"
    );
    assert!(log.contains("opened MR swan-lake-common#1"), "{log}");
    assert!(log.contains("through AGit: WIP: SL-10: c2"), "{log}");
    assert!(log.contains("opened MR swan-lake#1"), "{log}");
    for repo in ["swan-lake-common", "swan-lake"] {
        assert!(!b.has_branch(repo, "sl-0010-x"), "{repo}\n{log}");
        let mr = b.mr(repo, 1);
        assert_eq!(mr["flow"], 1, "{mr}");
        assert_eq!(mr["head"]["label"], "bot/sl-0010-x", "{mr}");
    }
    let mr = b.mr("swan-lake-common", 1);
    assert_eq!(
        (&mr["title"], &mr["draft"]),
        (&"WIP: SL-10: c2".into(), &true.into())
    );
    let body = mr["body"].as_str().unwrap();
    assert!(body.starts_with("Ticket: SL-10\n\n- c2\n"), "{body}");
    assert!(body.contains("Used by swan-lake as lib."), "{body}");
    assert_eq!(b.pull_head("swan-lake-common", 1), c2);
    let mr = b.mr("swan-lake", 1);
    assert_eq!(mr["title"], "SL-10: consumer-2");
    assert!(
        mr["body"]
            .as_str()
            .unwrap()
            .contains("- swan-lake-common#1 (lib)"),
        "{mr}"
    );
    let consumer_head = b.f.git(&consumer, &["rev-parse", "HEAD"]);
    assert_eq!(b.pull_head("swan-lake", 1), consumer_head);
    assert!(
        !b.f.api.writes().iter().any(|w| w.starts_with("POST")),
        "{:?}",
        b.f.api.writes()
    );

    // Status reads the MRs' heads as the branches' heads; the `WIP:` draft
    // waits for CI.
    let status = |ws: &Path| stdout(&b.swl(&b.f.root, &["status", &ws.display().to_string()]));
    let out = status(&ws);
    assert_eq!(
        row(&out, "swan-lake-common@lib"),
        "swan-lake-common@lib MR open (draft) waits: nobody next: wait for CI",
        "{out}"
    );
    let consumer_row = row(&out, "swan-lake");
    assert!(consumer_row.starts_with("swan-lake CI pending"), "{out}");
    // ls --local counts their commits as pushed.
    let ls = stdout(&b.swl(&b.f.root, &["ls", "--local"]));
    assert!(ls.contains("SL-0010-x") && !ls.contains('+'), "{ls}");

    // A rerun with nothing new pushes nothing.
    let log = stdout(&b.swl(&ws, &["publish", "swan-lake"]));
    assert!(
        log.contains("sl-0010-x is pushed to swan-lake-common#1"),
        "{log}"
    );
    assert!(log.contains("sl-0010-x is pushed to swan-lake#1"), "{log}");
    assert_eq!(b.mr_count("swan-lake-common"), 1);
    assert_eq!(b.mr_count("swan-lake"), 1);

    // A new commit updates the same MR, by its pull ref.
    let c3 = b.commit(&common, "c3");
    let log = stdout(&b.swl(&ws, &["publish", "swan-lake"]));
    assert!(log.contains("to swan-lake-common#1"), "{log}");
    assert_eq!(b.pull_head("swan-lake-common", 1), c3);
    assert_eq!(b.mr_count("swan-lake-common"), 1);
    assert_eq!(b.f.git(&consumer, &["rev-parse", "HEAD"]), consumer_head);

    // status --from reads the published change without a workspace.
    let out = stdout(&b.swl(&b.f.root, &["status", "swan-lake#1"]));
    assert!(
        out.contains("refs/pull/1/head at ") && out.contains("the AGit MR of bot/sl-0010-x"),
        "{out}"
    );
    assert!(
        row(&out, "swan-lake").starts_with("swan-lake CI pending"),
        "{out}"
    );
    assert!(!out.contains("unknown"), "{out}");

    // Its commits are in the MRs: the workspace goes without --force, and
    // joining the consumer MR brings it back, on the topic branches at the
    // MRs' heads, without upstreams.
    stdout(&b.swl(&b.f.root, &["ws", "remove", &ws.display().to_string()]));
    let out = stdout(&b.swl(&work, &["start", "swan-lake#1"]));
    assert!(out.contains("branch sl-0010-x at"), "{out}");
    let ws = work.join("sl-0010-x");
    let (consumer, common) = (ws.join("swan-lake"), ws.join("swan-lake-common@lib"));
    for (dir, head) in [(&consumer, &consumer_head), (&common, &c3)] {
        assert_eq!(
            b.f.git(dir, &["symbolic-ref", "--short", "HEAD"]),
            "sl-0010-x"
        );
        assert_eq!(&b.f.git(dir, &["rev-parse", "HEAD"]), head);
        assert!(
            support::git_in(dir, &["rev-parse", "--abbrev-ref", "@{upstream}"]).is_none(),
            "{}",
            dir.display()
        );
    }
    let out = status(&ws);
    assert!(
        row(&out, "swan-lake").starts_with("swan-lake CI pending"),
        "{out}"
    );
    // A rerun of the join after the MR moved elsewhere fast-forwards.
    let elsewhere = b.f.clone_elsewhere("swan-lake-common", "elsewhere");
    b.f.git(&elsewhere, &["fetch", "-q", "origin", "refs/pull/1/head"]);
    b.f.git(&elsewhere, &["checkout", "-q", "FETCH_HEAD"]);
    let c4 = b.commit(&elsewhere, "c4");
    b.f.git(
        &elsewhere,
        &["push", "-q", "origin", "HEAD:refs/pull/1/head"],
    );
    let out = stdout(&b.swl(&work, &["start", "swan-lake#1"]));
    assert!(out.contains("a fast-forward"), "{out}");
    assert_eq!(b.f.git(&common, &["rev-parse", "HEAD"]), c4);

    // The base moves: refresh rebases the MR and pushes it to the pull
    // ref with a lease, as the bot.
    let master =
        b.f.commit_file_on_forge("swan-lake-common", "master", "other.txt", "o");
    let out = stdout(&b.swl(&ws, &["refresh"]));
    assert!(out.contains("pushed sl-0010-x at"), "{out}");
    let rebased = b.pull_head("swan-lake-common", 1);
    assert_ne!(rebased, c4);
    assert_eq!(b.f.git(&common, &["rev-parse", "HEAD"]), rebased);
    assert!(
        support::git_in(
            &b.f.forge_repo("swan-lake-common"),
            &["merge-base", "--is-ancestor", &master, &rebased]
        )
        .is_some()
    );
    assert_eq!(b.mr_count("swan-lake-common"), 1);
    // And publish goes on from there.
    let log = stdout(&b.swl(&ws, &["publish", "swan-lake"]));
    assert!(log.contains("is pushed to swan-lake-common#1"), "{log}");
}

#[test]
fn publish_refuses_an_agit_update_that_is_no_fast_forward() {
    let b = Bot::new("agit-diverged");
    let work = b.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&b.swl(&work, &["start", "SL-0011-x", "swan-lake-common"]));
    let ws = work.join("SL-0011-x");
    let common = ws.join("swan-lake-common");
    b.commit(&common, "c2");
    let log = stdout(&b.swl(&ws, &["publish", "swan-lake-common"]));
    assert!(log.contains("opened MR swan-lake-common#1"), "{log}");
    assert_eq!(b.mr("swan-lake-common", 1)["title"], "SL-11: c2");
    // The MR moves on elsewhere, and the checkout has a commit of its own.
    let elsewhere = b.f.clone_elsewhere("swan-lake-common", "elsewhere");
    b.f.git(&elsewhere, &["fetch", "-q", "origin", "refs/pull/1/head"]);
    b.f.git(&elsewhere, &["checkout", "-q", "FETCH_HEAD"]);
    let theirs = b.commit(&elsewhere, "theirs");
    b.f.git(
        &elsewhere,
        &["push", "-q", "origin", "HEAD:refs/pull/1/head"],
    );
    b.commit(&common, "c3");
    support::failed(
        &b.swl(&ws, &["publish", "swan-lake-common"]),
        2,
        "which HEAD does not contain; a push would not be a fast-forward",
    );
    assert_eq!(b.pull_head("swan-lake-common", 1), theirs);
    assert_eq!(b.mr_count("swan-lake-common"), 1);
}

#[test]
fn publish_refuses_a_branch_whose_agit_mr_merged_without_its_commits() {
    let b = Bot::new("agit-merged");
    let work = b.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&b.swl(&work, &["start", "SL-0012-x", "swan-lake-common"]));
    let ws = work.join("SL-0012-x");
    let common = ws.join("swan-lake-common");
    b.commit(&common, "c2");
    let log = stdout(&b.swl(&ws, &["publish", "swan-lake-common"]));
    assert!(log.contains("opened MR swan-lake-common#1"), "{log}");
    // The MR merged as rebased: master has its change, not its commit.
    let merge =
        b.f.commit_file_on_forge("swan-lake-common", "master", "value.txt", "c2");
    b.merged("swan-lake-common", 1, &merge);
    // New work on the old branch would be a second MR of landed work.
    b.commit(&common, "c3");
    support::failed(
        &b.swl(&ws, &["publish", "swan-lake-common"]),
        2,
        &format!(
            "swan-lake-common: {}, the MR of sl-0012-x, is merged (as {}); HEAD has commits \
             outside origin/master that the merge does not have (as they were before a rebase), \
             so publishing would open a new MR for landed work",
            mention("swan-lake-common", 1),
            &merge[..12]
        ),
    );
    assert_eq!(b.mr_count("swan-lake-common"), 1);

    // On a branch made anew from master, the work is new.
    b.f.git(&common, &["fetch", "-q", "origin"]);
    b.f.git(&common, &["reset", "-q", "--hard", "origin/master"]);
    b.commit(&common, "c4");
    let log = stdout(&b.swl(&ws, &["publish", "swan-lake-common"]));
    assert!(log.contains("opened MR swan-lake-common#2"), "{log}");
}

#[test]
fn an_agit_mr_into_another_base_is_stacked() {
    let b = Bot::new("agit-stacked");
    let work = b.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&b.swl(
        &work,
        &["start", "SL-0013-x", "swan-lake", "swan-lake-common@lib"],
    ));
    let ws = work.join("SL-0013-x");
    let (consumer, common) = (ws.join("swan-lake"), ws.join("swan-lake-common@lib"));
    b.commit(&common, "c2");
    b.commit(&consumer, "consumer-2");
    // The bot opened common's MR into another branch by hand.
    b.agit_push(&common, "release", "sl-0013-x");
    let stacked_onto = "the MR of sl-0013-x, merges into release, not master: it is stacked \
                        onto release, and swl neither publishes nor lands stacked MRs, nor \
                        opens a second MR for sl-0013-x";
    let out = b.swl(&ws, &["publish", "swan-lake"]);
    support::failed(
        &out,
        2,
        &format!(
            "swan-lake-common@lib: {}, {stacked_onto}",
            mention("swan-lake-common", 1)
        ),
    );
    support::failed(&out, 2, "retarget swan-lake-common#1 to master");
    assert_eq!(b.mr_count("swan-lake-common"), 1);
    assert_eq!(b.mr_count("swan-lake"), 0);
    assert!(!consumer.join("swl.toml").exists());
    let status = || stdout(&b.swl(&b.f.root, &["status", &ws.display().to_string()]));
    let out = status();
    assert!(
        row(&out, "swan-lake-common@lib").starts_with(
            "swan-lake-common@lib MR stacked onto release waits: anyone next: retarget \
             swan-lake-common#1 to master"
        ),
        "{out}"
    );

    // Retargeted, it is the branch's MR; the consumer's MR is stacked next.
    b.f.api.set_pr_base("swan-lake-common", 1, "master");
    let log = stdout(&b.swl(&ws, &["publish", "swan-lake"]));
    assert!(log.contains("opened MR swan-lake#1"), "{log}");
    assert_eq!(b.mr_count("swan-lake-common"), 1);
    b.f.api.set_pr_base("swan-lake", 1, "release");
    let out = status();
    assert!(
        row(&out, "swan-lake").starts_with(
            "swan-lake MR stacked onto release waits: anyone next: retarget swan-lake#1 to master"
        ),
        "{out}"
    );
    b.commit(&consumer, "consumer-3");
    support::failed(
        &b.swl(&ws, &["publish", "swan-lake"]),
        2,
        &format!(
            "swan-lake: {}, the MR of sl-0013-x, merges into release, not master",
            mention("swan-lake", 1)
        ),
    );
    assert_eq!(b.mr_count("swan-lake"), 1);
}
