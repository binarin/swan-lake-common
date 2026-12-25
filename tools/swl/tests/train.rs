//! The lander's merge train on a disposable forge, with a real lander:
//! what `swl land` queues lands together in every repo through a leg
//! `swl-train/<repo>` and its draft MR per repo, as merge commits on
//! master, each consumer relocked to common's head by the train's closing
//! commit, common promoted with its master, and no bump; a `WIP:` draft
//! is marked ready as it boards; what is left out of a train (red, a draft
//! without `WIP:`, unpublished, conflicting, a shared change whole, a
//! common head declaring an experiment's fork branch, which is not queued
//! either) and
//! red trains are parked and notified; a train is built again when a
//! master moves under it, the old head's CI runs cancelled, and a leg
//! whose push meets a moved master rolls forward; an MR queued with
//! `--direct` cancels a train that has not begun landing, and the next one
//! forms on it; `--follow` ends with how
//! long the train and each MR took; two bumps of swl's version merge with
//! swl's driver into one past both;
//! `swl land --all` takes what is ready and says why the rest is left out,
//! and the lander moves the views after a train lands; a running experiment
//! is levelled in the train (also without a change of common), its consumer
//! input relocked to its leg, which `swl check` accepts, its branch pushed
//! with common's master and the train rebuilt when it moves; one that
//! conflicts is left out, notified, and the train lands without it.
//! Zwanenzang is common's provider: its MR lands alone or named by
//! common's `swl.toml` in one train, common relocked to its leg's head,
//! which waits for zwanenzang's mirror, and its master pushed before
//! common's; a hand-merged master reaches the consumers with the next
//! train; a consumer's nested entry is refused.

mod support;

use std::{fs, path::PathBuf, process::Output};

use support::{
    Forge, VERSION_ATTRIBUTES, VERSION_FILE, failed, git_in, mr_run, stdout, text, version_nix,
};

const SL: &str = "swan-lake";
const NC: &str = "nixos-config";
const COMMON: &str = "swan-lake-common";

fn short(rev: &str) -> &str {
    &rev[..12]
}

struct Trains {
    f: Forge,
    keys: String,
}

impl Trains {
    /// Common, and swan-lake, its consumer, which locks it as `lib` at its
    /// branch `current`, as master is.
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        f.follow_pull_refs(SL);
        let keys = f.login().display().to_string();
        fs::create_dir_all(f.root.join("work")).unwrap();
        Self { f, keys }
    }

    /// [`Trains::new`] with another consumer like swan-lake, nixos-config.
    fn with_nixos_config(name: &str) -> Self {
        let t = Self::new(name);
        t.f.add_consumer(NC);
        t
    }

    fn forge(&self, repo: &str) -> PathBuf {
        self.f.forge_repo(repo)
    }

    /// `repo`'s MR `n`, `change <n>`: the branch `sl-<n>` off master, whose
    /// one commit writes `text` to `file`. Returns its head.
    fn mr(&self, repo: &str, n: u64, file: &str, text: &str) -> String {
        let branch = format!("sl-{n}");
        let head = self.f.commit_file_on_forge(repo, &branch, file, text);
        self.open(repo, n, &branch, &head);
        head
    }

    /// The consumer MR `n` of `repo` of a shared change: [`Trains::mr`],
    /// then the commit of its `swl.toml`, which names common's MR `common`
    /// as `lib`. Returns its head.
    fn shared_mr(&self, repo: &str, n: u64, common: u64, file: &str) -> String {
        self.shared_mr_as(repo, n, common, file, "lib")
    }

    /// [`Trains::shared_mr`] whose `swl.toml` names common's MR as `input`.
    fn shared_mr_as(&self, repo: &str, n: u64, common: u64, file: &str, input: &str) -> String {
        let branch = format!("sl-{n}");
        self.f
            .commit_file_on_forge(repo, &branch, file, &format!("{repo} {n}"));
        let manifest = format!("[inputs.{input}]\nrepo = \"{COMMON}\"\nmr = {common}\n");
        let head = self
            .f
            .commit_file_on_forge(repo, &branch, "swl.toml", &manifest);
        self.open(repo, n, &branch, &head);
        head
    }

    /// `repo`'s master moves past its MRs so far: the train's merge of one
    /// of them is a tree that no CI has tested, which the train's CI runs on.
    fn behind(&self, repo: &str) -> String {
        let past = format!("master moved past {}", self.rev(repo, "master"));
        self.f.commit_on_forge(repo, "master", &past)
    }

    /// The forge has `repo`'s MR `n` open, from `branch` at `head`.
    fn open(&self, repo: &str, n: u64, branch: &str, head: &str) {
        let pull = format!("refs/pull/{n}/head");
        self.f.git(&self.forge(repo), &["update-ref", &pull, head]);
        self.f.api.set_pr(repo, n, "open", branch, head, None);
        self.f.api.set_pr_title(repo, n, &format!("change {n}"));
    }

    /// MR `n` of `repo` merges into `base` (as the fake API says).
    fn set_base(&self, repo: &str, n: u64, base: &str) {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let mut responses = self.f.api.responses.lock().unwrap();
        let pr = responses.get_mut(&path).expect("an MR set before");
        let mut v: serde_json::Value = serde_json::from_str(pr).unwrap();
        v["base"]["ref"] = base.into();
        *pr = v.to_string();
    }

    /// `swl start swan-lake#<n>`: the MR's workspace, `work/sl-<n>`.
    fn start(&self, n: u64) -> PathBuf {
        let from = format!("{SL}#{n}");
        let work = self.f.root.join("work");
        stdout(
            &self
                .f
                .swl_env(&work, &["start", &from], &[("SWL_FJ_KEYS", &self.keys)]),
        );
        let ws = work.join(format!("sl-{n}"));
        assert!(ws.join(SL).is_dir(), "{}", ws.display());
        ws
    }

    /// `swl land` for the lander, in the umbrella, with fj's login.
    fn queue(&self, args: &[&str]) -> Output {
        let args = [&["land"], args].concat();
        self.f
            .swl_env(&self.f.root, &args, &[("SWL_FJ_KEYS", &self.keys)])
    }

    /// The lander's logs, oldest first.
    fn log(&self) -> String {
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

    fn lander_queue(&self) -> serde_json::Value {
        fs::read_to_string(self.f.root.join(".swl-lander/queue.json"))
            .map(|t| serde_json::from_str(&t).unwrap())
            .unwrap_or_default()
    }

    /// The entry `name` of the lander's queue.
    fn entry(&self, name: &str) -> Option<serde_json::Value> {
        let queue = self.lander_queue();
        queue["entries"]
            .as_array()?
            .iter()
            .find(|e| e["name"] == name)
            .cloned()
    }

    /// How the entry `name` stands: `queued`, `in-train`, `stopped`, …
    fn state(&self, name: &str) -> Option<String> {
        self.entry(name)
            .map(|e| e["state"]["kind"].as_str().unwrap().to_string())
    }

    /// Why the parked entry `name` stopped.
    fn reason(&self, name: &str) -> String {
        let e = self.entry(name).unwrap_or_else(|| panic!("no {name}"));
        e["state"]["reason"].as_str().unwrap_or("").to_string()
    }

    /// The train in the lander's queue.
    fn train(&self) -> serde_json::Value {
        self.lander_queue()["train"].clone()
    }

    /// The leg of `repo` of `train`.
    fn leg(train: &serde_json::Value, repo: &str) -> serde_json::Value {
        train["legs"]
            .as_array()
            .and_then(|legs| legs.iter().find(|l| l["repo"] == repo))
            .cloned()
            .unwrap_or_default()
    }

    /// The head of the leg of `repo` of `train`.
    fn head(train: &serde_json::Value, repo: &str) -> String {
        Self::leg(train, repo)["head"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    /// The head of `swl-train/<repo>` on the forge, once pushed.
    fn branch_head(&self, repo: &str) -> Option<String> {
        let refname = format!("refs/heads/swl-train/{repo}");
        git_in(
            &self.forge(repo),
            &["rev-parse", "--verify", "-q", &refname],
        )
    }

    fn rev(&self, repo: &str, rev: &str) -> String {
        self.f.git(&self.forge(repo), &["rev-parse", rev])
    }

    /// The subjects of `range`'s first-parent log of `repo` on the forge.
    fn first_parents(&self, repo: &str, range: &str) -> Vec<String> {
        self.f
            .git(
                &self.forge(repo),
                &["log", "--first-parent", "--format=%s", range],
            )
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// MR `n` of `repo` as the fake forge has it.
    fn pr(&self, repo: &str, n: u64) -> serde_json::Value {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let body = self.f.api.responses.lock().unwrap()[&path].clone();
        serde_json::from_str(&body).unwrap()
    }

    /// The rev that `repo`'s `flake.lock` at `rev` locks `lib` at.
    fn locked_lib(&self, repo: &str, rev: &str) -> String {
        self.locked(repo, rev, "lib")
    }

    /// The rev that `repo`'s `flake.lock` at `rev` locks the root input
    /// `input` at.
    fn locked(&self, repo: &str, rev: &str, input: &str) -> String {
        let lock = self
            .f
            .git(&self.forge(repo), &["show", &format!("{rev}:flake.lock")]);
        let lock: serde_json::Value = serde_json::from_str(&lock).unwrap();
        let key = lock["nodes"]["root"]["inputs"][input].as_str().unwrap();
        lock["nodes"][key]["locked"]["rev"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// `swl check --event mr` of `repo`'s train leg, as its CI runs it on
    /// the leg's MR: its output.
    fn check_leg(&self, repo: &str) -> Output {
        let leg = self.f.clone_elsewhere(repo, &format!("check-leg-{repo}"));
        let head_ref = format!("swl-train/{repo}");
        self.f.git(&leg, &["checkout", "-q", &head_ref]);
        let out = self.f.swl_env(
            &leg,
            &[
                "check",
                "--event",
                "mr",
                "--base",
                "origin/master",
                "--head-ref",
                &head_ref,
            ],
            &[("SWL_ALLOW_FILE_URLS", "1")],
        );
        fs::remove_dir_all(leg).unwrap();
        out
    }

    /// Waits up to two minutes for `cond`; else fails with the lander's
    /// log and queue.
    fn wait_until(&self, what: &str, cond: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !cond() {
            assert!(
                std::time::Instant::now() < deadline,
                "no {what} in time; the lander's log:\n{}\nits queue:\n{}",
                self.log(),
                self.lander_queue()
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// Waits until the train has the entries `aboard`, each in it, and
    /// each leg built, those that need CI pushed; the train.
    fn wait_for_train(&self, aboard: &[&str]) -> serde_json::Value {
        self.wait_until("the train", || {
            let train = self.train();
            let names: Vec<&str> = train["changes"]
                .as_array()
                .map(|cs| {
                    cs.iter()
                        .flat_map(|c| c.as_array().unwrap())
                        .filter_map(|n| n.as_str())
                        .collect()
                })
                .unwrap_or_default();
            let legs = train["legs"].as_array().cloned().unwrap_or_default();
            names == aboard
                && legs.iter().all(|l| match l["ci"].as_str() {
                    Some("pending") if l["rider_ci"] == true => true,
                    Some("pending") => {
                        self.branch_head(l["repo"].as_str().unwrap()).as_deref()
                            == l["head"].as_str()
                    }
                    Some("unbuilt") | None => false,
                    _ => true,
                })
                && aboard
                    .iter()
                    .all(|r| self.state(r).as_deref() == Some("in-train"))
        });
        self.train()
    }

    /// Sets the CI of each leg of `train` that needs one to `state`: its
    /// head's, or its lone MR's own with `rider_ci`.
    fn set_ci(&self, train: &serde_json::Value, state: &str) {
        for leg in train["legs"].as_array().unwrap() {
            if leg["ci"] == "pending" {
                let repo = leg["repo"].as_str().unwrap();
                let rev = match leg["rider_ci"] == true {
                    true => &leg["riders"][0]["head"],
                    false => &leg["head"],
                };
                self.f.api.set_status(repo, rev.as_str().unwrap(), state);
            }
        }
    }

    /// `swl land --follow` until the queue has no work: its output.
    fn follow(&self, code: i32) -> String {
        let out = self.queue(&["--follow"]);
        assert_eq!(
            out.status.code(),
            Some(code),
            "{}{}",
            text(&out),
            self.log()
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// No bump ran or was due, and no bump MR was opened.
    fn no_bump(&self) {
        let q = self.lander_queue();
        assert!(q["bump"].is_null(), "{q}");
        let finished = q["finished"].as_array().cloned().unwrap_or_default();
        assert!(finished.iter().all(|f| f["name"] != "bump"), "{q}");
        for repo in [SL, NC, COMMON] {
            if self.forge(repo).exists() {
                let refname = "refs/heads/swl-bump-common";
                let bump = git_in(&self.forge(repo), &["rev-parse", "--verify", "-q", refname]);
                assert_eq!(bump, None, "{repo}");
            }
        }
        let opened: Vec<String> = self
            .f
            .api
            .writes()
            .into_iter()
            .filter(|w| w.starts_with("POST ") && w.contains("/pulls {"))
            .filter(|w| !w.contains("\"WIP: swl: train "))
            .collect();
        assert!(opened.is_empty(), "{opened:?}");
    }
}

#[test]
fn do_not_land_overrides_green_and_closed_status_and_refuses_queueing() {
    let t = Trains::new("do-not-land-queue");
    let head = t.mr(SL, 1, "one.txt", "one");
    t.f.api.set_status(SL, &head, "success");
    t.start(1);
    let status = || {
        stdout(&t.f.swl_env(
            &t.f.root,
            &["status", "--from", "swan-lake#1"],
            &[("SWL_FJ_KEYS", &t.keys)],
        ))
    };
    assert!(status().contains("next: merge swan-lake#1"));
    for state in ["open", "closed"] {
        t.f.api.set_pr(SL, 1, state, "sl-1", &head, None);
        if state == "closed" {
            assert!(status().contains("reopen swan-lake#1, or swl publish swan-lake"));
        }
        t.f.api
            .set_pr_title(SL, 1, "Temporary canary (do not land): fixture");
        let said = status();
        assert!(said.contains("swan-lake#1 is marked DO NOT LAND"), "{said}");
        assert!(!said.contains("next: merge"), "{said}");
        assert!(!said.contains("reopen"), "{said}");
        assert!(!said.contains("swl publish"), "{said}");
        let ls = stdout(&t.f.swl_env(&t.f.root, &["ls"], &[("SWL_FJ_KEYS", &t.keys)]));
        assert!(ls.contains("swan-lake#1 is marked DO NOT LAND"), "{ls}");
        failed(&t.queue(&["swan-lake#1"]), 2, "nothing was queued");
        failed(&t.queue(&["sl-1", "--direct"]), 2, "nothing was queued");
    }
    assert!(t.lander_queue().is_null());
    assert!(t.f.api.writes().is_empty());
}

#[test]
fn do_not_land_on_a_dependency_refuses_the_whole_change() {
    let t = Trains::new("do-not-land-dependency");
    let shared = t.mr(COMMON, 1, "shared.txt", "shared");
    let own = t.shared_mr(SL, 2, 1, "two.txt");
    t.f.api.set_status(SL, &own, "success");
    t.f.api.set_status(COMMON, &shared, "success");
    t.f.api.set_pr_title(COMMON, 1, "WIP: Do Not Land: fixture");
    let hold = "swan-lake-common#1 is marked DO NOT LAND";
    failed(&t.queue(&["swan-lake#2", "--direct"]), 2, hold);
    failed(
        &t.queue(&["swan-lake#2", "--foreground", "--direct"]),
        4,
        hold,
    );
    let all = stdout(&t.queue(&["--all", "--dry-run"]));
    assert!(all.contains(hold), "{all}");
    assert!(!all.contains("changes are ready:"), "{all}");
    assert!(t.lander_queue().is_null());
    assert!(t.f.api.writes().is_empty());
}

#[test]
fn do_not_land_added_while_train_is_pending_parks_it_before_pushing_master() {
    let t = Trains::new("do-not-land-pending");
    let head = t.mr(SL, 1, "one.txt", "one");
    let master = t.behind(SL);
    t.f.api.set_status(SL, &head, "success");
    stdout(&t.queue(&["swan-lake#1"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    assert_eq!(Trains::leg(&train, SL)["ci"], "pending");
    t.f.api
        .set_pr_title(SL, 1, "Temporary canary (do not land): fixture");
    t.set_ci(&train, "success");
    t.follow(4);
    assert!(t.reason("swan-lake#1").contains("is marked DO NOT LAND"));
    assert_eq!(t.rev(SL, "master"), master);
    assert_eq!(t.f.api.pr_state(SL, 1), "open");
}

#[test]
fn a_train_of_two_mrs_lands_with_one_ci_round_as_merge_commits_on_master() {
    let t = Trains::with_nixos_config("train-two");
    let master = t.rev(SL, "master");
    let one = t.mr(SL, 1, "one.txt", "one");
    let two = t.mr(SL, 2, "two.txt", "two");
    t.f.api.set_status(SL, &one, "success");
    // #1 has a workspace, which goes once it has landed.
    let ws = t.start(1);
    let said = stdout(&t.queue(&["swan-lake#1", "swan-lake#2"]));
    assert!(
        said.starts_with("swl land: swan-lake#1: queued\n"),
        "{said}"
    );
    let train = t.wait_for_train(&["swan-lake#1", "swan-lake#2"]);
    let head = Trains::head(&train, SL);
    // Master, then a merge of each MR in queue order; the MRs as they are.
    assert_eq!(
        t.first_parents(SL, &format!("{master}..{head}")),
        ["Merge swan-lake#2: change 2", "Merge swan-lake#1: change 1"]
    );
    assert_eq!(t.rev(SL, &format!("{head}^2")), two);
    assert_eq!(t.rev(SL, &format!("{head}^1^2")), one);
    assert_eq!(t.rev(SL, &format!("{head}^1^1")), master);
    assert_eq!(t.rev(SL, "refs/heads/sl-1"), one);
    // Common and nixos-config have nothing to test: no branch, no MR.
    for repo in [COMMON, NC] {
        let leg = Trains::leg(&train, repo);
        assert_eq!(leg["ci"], "nothing-to-test", "{train}");
        assert_eq!(t.branch_head(repo), None, "{repo}");
    }
    // Its draft MR lists them.
    let mr = Trains::leg(&train, SL)["mr"].as_u64().unwrap();
    let pr = t.pr(SL, mr);
    assert_eq!(pr["title"], "WIP: swl: train swan-lake");
    assert_eq!(pr["head"]["ref"], "swl-train/swan-lake");
    let body = pr["body"].as_str().unwrap();
    assert!(
        body.starts_with("swl's train 1, in swan-lake: master at ")
            && body.contains("- [swan-lake#1](")
            && body.contains("): change 2\n"),
        "{body}"
    );
    // swl ls shows the train, a row per leg, and its MRs in it.
    let ls = stdout(&t.f.swl(&t.f.root, &["ls", "--local"]));
    let rows: Vec<String> = ls
        .split_once("the lander's queue:\n")
        .unwrap()
        .1
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    for row in [
        "swan-lake#1 swan-lake in train",
        "swan-lake#2 swan-lake in train",
        "train 1 swan-lake-common, nixos-config, swan-lake waits: nobody",
        "swan-lake-common nothing to test",
        "nixos-config nothing to test",
        &format!("swan-lake#{mr} CI pending swan-lake#1, swan-lake#2"),
    ] {
        assert!(rows.iter().any(|r| r.starts_with(row)), "{row:?} in {ls}");
    }
    assert!(ls.contains("  train 1: CI pending in swan-lake\n"), "{ls}");
    // Green: master fast-forwards to the train, each MR is merged.
    t.set_ci(&train, "success");
    let followed = t.follow(0);
    assert!(followed.contains("swan-lake#1"), "{followed}");
    assert_eq!(t.rev(SL, "master"), head);
    assert_eq!(
        t.first_parents(SL, &format!("{master}..master")),
        ["Merge swan-lake#2: change 2", "Merge swan-lake#1: change 1"]
    );
    for n in [1, 2] {
        assert_eq!(t.f.api.pr_state(SL, n), "merged");
        let branch = format!("refs/heads/sl-{n}");
        assert_eq!(
            git_in(&t.forge(SL), &["rev-parse", "--verify", "-q", &branch]),
            None
        );
    }
    // The train MR is marked merged at the leg's head; its branch stays.
    let pr = t.pr(SL, mr);
    assert_eq!(
        (&pr["merged"], &pr["merge_commit_sha"]),
        (&true.into(), &head.clone().into())
    );
    assert_eq!(t.branch_head(SL).as_deref(), Some(head.as_str()));
    assert!(!ws.exists(), "the landed MR's clean workspace is removed");
    // One CI round: built once; no bump after it.
    let log = t.log();
    assert_eq!(log.matches(" built: common at ").count(), 1, "{log}");
    assert!(
        log.contains(&format!(
            "[train] swl land: swan-lake#{mr}, the train MR, is merged at {} (swan-lake's \
             master has it)",
            short(&head)
        )),
        "{log}"
    );
    assert!(
        log.contains("[swan-lake#2] swl land: swan-lake#2: landed with train 1"),
        "{log}"
    );
    t.no_bump();
    t.wait_until("the drained queue's notification", || {
        t.f.notifications()
            .contains("swl land: the queue is drained | everything queued has landed\n")
    });
    assert!(
        !t.f.notifications().contains("stopped"),
        "{}",
        t.f.notifications()
    );
}

/// The lander's queue in `swl ls --local`, a row per line, its spaces
/// squeezed.
fn queue_rows(t: &Trains) -> Vec<String> {
    let ls = stdout(&t.f.swl(&t.f.root, &["ls", "--local"]));
    ls.split_once("the lander's queue:\n")
        .unwrap_or_else(|| panic!("no queue in {ls}"))
        .1
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn a_lone_current_mr_lands_on_its_own_ci_with_no_train_ci_run_shown_as_one_row() {
    let t = Trains::with_nixos_config("train-own-ci");
    let master = t.rev(SL, "master");
    let one = t.mr(SL, 1, "one.txt", "one");
    t.f.api.set_status(SL, &one, "pending");
    stdout(&t.queue(&["swan-lake#1"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    // Its merge has its tree: its own CI is the leg's, no branch or MR.
    let leg = Trains::leg(&train, SL);
    assert_eq!(
        (&leg["ci"], &leg["rider_ci"], &leg["mr"]),
        (&"pending".into(), &true.into(), &0.into()),
        "{train}"
    );
    let head = Trains::head(&train, SL);
    // While its own CI is pending, the train waits for it.
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(t.state("swan-lake#1").as_deref(), Some("in-train"));
    assert_eq!(t.train()["message"], "CI pending in swan-lake#1");
    assert_eq!(t.rev(SL, "master"), master);
    // swl ls: the MR's row alone, which says how the train stands.
    let rows = queue_rows(&t);
    assert!(
        rows.iter()
            .any(|r| r.starts_with("swan-lake#1 ")
                && r.contains("train 1: CI pending in swan-lake#1")),
        "{rows:?}"
    );
    assert!(!rows.iter().any(|r| r.starts_with("train 1")), "{rows:?}");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        !rows.iter().any(|r| r.contains("nothing to test")),
        "{rows:?}"
    );
    // Its own CI green: it lands, as the merge on master.
    t.f.api.set_status(SL, &one, "success");
    t.follow(0);
    assert_eq!(t.rev(SL, "master"), head);
    assert_eq!(t.rev(SL, "master^1"), master);
    assert_eq!(t.rev(SL, "master^2"), one);
    assert_eq!(
        t.rev(SL, "master^{tree}"),
        t.rev(SL, &format!("{one}^{{tree}}"))
    );
    assert_eq!(t.f.api.pr_state(SL, 1), "merged");
    // No train CI ran: no train branch, no train MR.
    for repo in [SL, NC, COMMON] {
        assert_eq!(t.branch_head(repo), None, "{repo}");
    }
    let opened: Vec<String> =
        t.f.api
            .writes()
            .into_iter()
            .filter(|w| w.starts_with("POST ") && w.contains("/pulls {"))
            .collect();
    assert!(opened.is_empty(), "{opened:?}");
    let log = t.log();
    assert!(
        log.contains("no train CI for swan-lake#1, its own CI tested that tree"),
        "{log}"
    );
    t.no_bump();
}

#[test]
fn a_lone_current_mr_whose_own_ci_goes_red_in_the_train_is_parked_for_anyone() {
    let t = Trains::new("train-own-ci-red");
    let one = t.mr(SL, 1, "one.txt", "one");
    t.f.api.set_status(SL, &one, "pending");
    let master = t.rev(SL, "master");
    stdout(&t.queue(&["swan-lake#1"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    assert_eq!(Trains::leg(&train, SL)["rider_ci"], true, "{train}");
    t.f.api.set_status(SL, &one, "failure");
    t.wait_until("swan-lake#1 parked", || {
        t.state("swan-lake#1").as_deref() == Some("stopped")
    });
    assert_eq!(t.entry("swan-lake#1").unwrap()["state"]["waits"], "anyone");
    assert_eq!(
        t.reason("swan-lake#1"),
        "train CI red in swan-lake#1 (failure); fix it, then swl land it again"
    );
    assert!(t.train().is_null());
    assert_eq!(t.rev(SL, "master"), master);
    assert_eq!(t.branch_head(SL), None);
}

#[test]
fn a_lone_mr_behind_master_gets_a_train_ci_run_whatever_its_own_ci() {
    let t = Trains::new("train-behind");
    let one = t.mr(SL, 1, "one.txt", "one");
    t.f.api.set_status(SL, &one, "success");
    let master = t.behind(SL);
    stdout(&t.queue(&["swan-lake#1"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    let leg = Trains::leg(&train, SL);
    let head = Trains::head(&train, SL);
    assert_eq!(
        (&leg["ci"], &leg["rider_ci"]),
        (&"pending".into(), &false.into()),
        "{train}"
    );
    assert_ne!(leg["mr"], 0, "{train}");
    assert_eq!(t.branch_head(SL).as_deref(), Some(head.as_str()));
    // Its own green CI does not land the untested merge.
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(t.rev(SL, "master"), master);
    assert_eq!(t.train()["message"], "CI pending in swan-lake");
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(SL, "master"), head);
}

#[test]
fn a_shared_change_and_an_unrelated_mr_land_in_one_train_with_common_promoted_and_no_bump() {
    let t = Trains::with_nixos_config("train-shared");
    // swan-lake declares lib from common's mirror, as from GitHub.
    let mirror = t.f.mirror_common();
    let common_master = t.rev(COMMON, "master");
    let sl_master = t.rev(SL, "master");
    let nc_master = t.rev(NC, "master");
    let c1 = t.mr(COMMON, 1, "common.txt", "common 1");
    t.shared_mr(SL, 2, 1, "two.txt");
    t.mr(NC, 1, "nc.txt", "nixos-config 1");
    stdout(&t.queue(&["swan-lake#2", "nixos-config#1"]));
    // Common's leg is pushed; the consumers' wait for the mirror to have
    // its head, which their closing commits relock to.
    t.wait_until("the wait for the mirror", || {
        t.train()["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("waits for ") && m.contains("/mirror/"))
    });
    let common_head = t.train()["common_head"].as_str().unwrap().to_string();
    assert_eq!(t.branch_head(COMMON).as_deref(), Some(common_head.as_str()));
    assert_eq!(t.branch_head(SL), None);
    assert_eq!(t.rev(COMMON, &format!("{common_head}^2")), c1);
    t.f.sync_mirror(&mirror);
    let train = t.wait_for_train(&["swan-lake#2", "nixos-config#1"]);
    // Each consumer's leg: its merge, then the closing commit, which
    // relocks lib to common's head and drops the swl.toml it merged.
    let sl_head = Trains::head(&train, SL);
    let nc_head = Trains::head(&train, NC);
    let relock = format!("swl: train 1: relock lib to {}", short(&common_head));
    assert_eq!(
        t.first_parents(SL, &format!("{sl_master}..{sl_head}")),
        [
            format!("{relock}; remove swl.toml"),
            "Merge swan-lake#2: change 2".to_string()
        ]
    );
    assert_eq!(
        t.first_parents(NC, &format!("{nc_master}..{nc_head}")),
        [relock.clone(), "Merge nixos-config#1: change 1".to_string()]
    );
    assert_eq!(t.locked_lib(SL, &sl_head), common_head);
    assert_eq!(t.locked_lib(NC, &nc_head), common_head);
    // swl check takes the relock on the train's leg, and on it only.
    let leg = t.f.clone_elsewhere(SL, "check-leg");
    t.f.git(&leg, &["checkout", "-q", "swl-train/swan-lake"]);
    let check = |head_ref: &str| {
        t.f.swl_env(
            &leg,
            &[
                "check",
                "--event",
                "mr",
                "--base",
                "origin/master",
                "--head-ref",
                head_ref,
            ],
            &[("SWL_ALLOW_FILE_URLS", "1")],
        )
    };
    let out = check("swl-train/swan-lake");
    let log = stdout(&out);
    assert!(
        log.contains(&format!(
            "lib: {} is the head of swl-train/swan-lake-common of ",
            short(&common_head)
        )),
        "{log}"
    );
    assert!(log.contains("MR checks passed"), "{log}");
    // Another branch, another repo's leg, or any other swl-train/ branch.
    for head_ref in ["sl-2", "swl-train/nixos-config", "swl-train/x"] {
        let out = check(head_ref);
        assert_eq!(out.status.code(), Some(1), "{head_ref}: {}", text(&out));
        assert!(
            text(&out).contains(&format!(
                "lib: {} is not in current of ",
                short(&common_head)
            )),
            "{head_ref}: {}",
            text(&out)
        );
    }
    // Green in every repo: common's master and current at its head, each
    // consumer's master at its leg, the MRs merged.
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(COMMON, "master"), common_head);
    assert_eq!(t.rev(COMMON, "current"), common_head);
    assert_eq!(
        t.first_parents(COMMON, &format!("{common_master}..master")),
        ["Merge swan-lake-common#1: change 1"]
    );
    assert_eq!(t.rev(SL, "master"), sl_head);
    assert_eq!(t.rev(NC, "master"), nc_head);
    assert_eq!(
        git_in(&t.forge(SL), &["cat-file", "-e", "master:swl.toml"]),
        None
    );
    for (repo, n) in [(COMMON, 1), (SL, 2), (NC, 1)] {
        assert_eq!(t.f.api.pr_state(repo, n), "merged", "{repo}#{n}");
    }
    assert!(
        !t.f.notifications().contains("stopped"),
        "{}",
        t.f.notifications()
    );
    t.no_bump();
}

#[test]
fn a_lagging_consumer_without_mrs_is_relocked_parks_the_train_red_alone_and_lands() {
    let t = Trains::with_nixos_config("train-lagging");
    // Common's master is ahead of current, as --direct leaves it.
    let ahead = t.f.commit_on_forge(COMMON, "master", "c2");
    let nc_master = t.rev(NC, "master");
    t.mr(SL, 1, "one.txt", "one");
    t.mr(SL, 2, "two.txt", "two");
    stdout(&t.queue(&["swan-lake#1", "swan-lake#2"]));
    let train = t.wait_for_train(&["swan-lake#1", "swan-lake#2"]);
    assert_eq!(train["common_head"], ahead.as_str());
    let common = Trains::leg(&train, COMMON);
    assert_eq!(common["ci"], "nothing-to-test");
    assert_eq!(t.branch_head(COMMON).as_deref(), Some(ahead.as_str()));
    let nc = Trains::leg(&train, NC);
    assert_eq!(nc["riders"], serde_json::json!([]));
    assert_eq!(nc["ci"], "pending");
    // Red only in the leg without MRs: both changes parked for the owner,
    // one notification naming the red repo.
    t.f.api.set_status(SL, &Trains::head(&train, SL), "success");
    t.f.api.set_status(NC, &Trains::head(&train, NC), "failure");
    t.wait_until("both parked", || {
        ["swan-lake#1", "swan-lake#2"]
            .iter()
            .all(|n| t.state(n).as_deref() == Some("stopped"))
    });
    assert!(
        t.reason("swan-lake#1")
            .starts_with("train CI red in nixos-config (failure) with swan-lake#1, swan-lake#2: "),
        "{}",
        t.reason("swan-lake#1")
    );
    t.wait_until("the train's notification", || {
        t.f.notifications().contains(
            "swl land: train 1: swan-lake#1, swan-lake#2 stopped (owner) | train CI red in \
             nixos-config (failure)",
        )
    });
    assert_eq!(t.rev(COMMON, "current"), t.rev(COMMON, "master^"));
    // Queued again: the next train lands both, nixos-config relocked, and
    // current promoted to common's master.
    stdout(&t.queue(&["swan-lake#1", "swan-lake#2"]));
    let train = t.wait_for_train(&["swan-lake#1", "swan-lake#2"]);
    assert_eq!(train["number"], 2);
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(COMMON, "current"), ahead);
    assert_eq!(t.rev(COMMON, "master"), ahead);
    assert_eq!(
        t.first_parents(NC, &format!("{nc_master}..master")),
        [format!("swl: train 2: relock lib to {}", short(&ahead))]
    );
    assert_eq!(t.locked_lib(NC, "master"), ahead);
    assert_eq!(t.locked_lib(SL, "master"), ahead);
    t.no_bump();
}

#[test]
fn a_shared_change_is_left_out_whole_and_the_train_goes_on_without_it() {
    let t = Trains::new("train-shared-out");
    let c1 = t.mr(COMMON, 1, "common.txt", "common 1");
    // A draft without a WIP: title: for anyone to mark ready.
    t.f.api.set_pr(COMMON, 1, "draft", "sl-1", &c1, None);
    t.f.api.set_pr_title(COMMON, 1, "change 1");
    t.shared_mr(SL, 2, 1, "two.txt");
    t.mr(SL, 3, "three.txt", "three");
    stdout(&t.queue(&["swan-lake#2", "swan-lake-common#1", "swan-lake#3"]));
    let train = t.wait_for_train(&["swan-lake#3"]);
    for n in ["swan-lake#2", "swan-lake-common#1"] {
        assert_eq!(t.state(n).as_deref(), Some("stopped"), "{n}");
        assert_eq!(
            t.reason(n),
            "swan-lake-common#1 is a draft: mark it ready, then swl land it again"
        );
    }
    t.wait_until("one notification for both", || {
        t.f.notifications().contains(
            "stopped (anyone) | swan-lake-common#1 is a draft: mark it ready, then swl land it \
             again",
        )
    });
    let notes = t.f.notifications();
    assert_eq!(notes.matches("stopped (anyone)").count(), 1, "{notes}");
    assert!(
        notes.contains("swan-lake#2") && notes.contains("swan-lake-common#1"),
        "{notes}"
    );
    // Nothing of it in the train: common has nothing to test.
    assert_eq!(Trains::leg(&train, COMMON)["ci"], "nothing-to-test");
    assert_eq!(t.branch_head(COMMON), None);
    let sl = Trains::leg(&train, SL);
    assert_eq!(sl["riders"].as_array().unwrap().len(), 1, "{sl}");
    t.set_ci(&train, "success");
    t.follow(4);
    assert_eq!(t.f.api.pr_state(SL, 3), "merged");
    assert_eq!(t.f.api.pr_state(SL, 2), "open");
    // Its draft stays as it was.
    let pr = t.pr(COMMON, 1);
    assert_eq!(
        (&pr["title"], &pr["draft"]),
        (&"change 1".into(), &true.into())
    );
}

const NEXT_FORK_REFUSED: &str = "declares zwanenzang at swan-lake-next/x in flake.lock: \
                                 swan-lake-next fork branches are an experiment's, and master \
                                 never locks them; an experiment lands through swl experiment \
                                 promote, which declares them at swan-lake-current first";

#[test]
fn a_change_whose_common_head_declares_an_experiments_fork_branch_is_not_queued_or_boarded() {
    let t = Trains::new("train-next-fork");
    let c1 = t.mr(COMMON, 1, "common.txt", "common 1");
    t.shared_mr(SL, 2, 1, "two.txt");
    // Common#1 moved on to declare its zwanenzang at an experiment's fork
    // branch.
    let dir = t.f.clone_elsewhere(COMMON, "next-fork");
    t.f.git(&dir, &["checkout", "-q", "sl-1"]);
    let path = dir.join("flake.lock");
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    lock["nodes"]["zwanenzang"]["original"]["ref"] = "swan-lake-next/x".into();
    fs::write(&path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
    t.f.git(&dir, &["commit", "-qam", "zwanenzang at swan-lake-next/x"]);
    t.f.git(&dir, &["push", "-q", "origin", "sl-1"]);
    let next = t.f.git(&dir, &["rev-parse", "HEAD"]);
    t.open(COMMON, 1, "sl-1", &next);
    let out = t.queue(&["swan-lake#2"]);
    failed(&out, 2, NEXT_FORK_REFUSED);
    failed(&out, 2, "nothing was queued");
    assert!(t.lander_queue().is_null());

    // Queued at its head before, it moves there while the train runs: the
    // rebuilt train leaves the change out.
    t.open(COMMON, 1, "sl-1", &c1);
    t.mr(SL, 3, "three.txt", "three");
    stdout(&t.queue(&["swan-lake#2", "swan-lake#3"]));
    t.wait_for_train(&["swan-lake#2", "swan-lake#3"]);
    t.open(COMMON, 1, "sl-1", &next);
    t.wait_until("swan-lake#2 left out", || {
        t.state("swan-lake#2").as_deref() == Some("stopped")
    });
    assert!(
        t.reason("swan-lake#2").contains(NEXT_FORK_REFUSED),
        "{}",
        t.reason("swan-lake#2")
    );
    let train = t.wait_for_train(&["swan-lake#3"]);
    t.set_ci(&train, "success");
    t.follow(4);
    assert_eq!(t.f.api.pr_state(SL, 3), "merged");
    assert_eq!(t.f.api.pr_state(SL, 2), "open");
    assert_eq!(t.f.api.pr_state(COMMON, 1), "open");
}

#[test]
fn a_shared_change_whose_common_mr_is_a_wip_draft_boards_whole_loses_the_prefix_and_lands() {
    let t = Trains::new("train-wip");
    let common_master = t.rev(COMMON, "master");
    let c1 = t.mr(COMMON, 1, "common.txt", "common 1");
    // As swl publish opens it.
    t.f.api.set_pr(COMMON, 1, "draft", "sl-1", &c1, None);
    t.f.api.set_pr_title(COMMON, 1, "WIP: change 1");
    t.shared_mr(SL, 2, 1, "two.txt");
    stdout(&t.queue(&["swan-lake#2"]));
    let train = t.wait_for_train(&["swan-lake#2"]);
    // Marked ready as it boarded; merged under that title.
    let pr = t.pr(COMMON, 1);
    assert_eq!(
        (&pr["title"], &pr["draft"]),
        (&"change 1".into(), &false.into())
    );
    let common_head = train["common_head"].as_str().unwrap();
    assert_eq!(
        t.first_parents(COMMON, &format!("{common_master}..{common_head}")),
        ["Merge swan-lake-common#1: change 1"]
    );
    let log = t.log();
    assert!(
        log.contains(
            "[swan-lake#2] swl land: swan-lake#2: swan-lake-common#1 is marked ready: \
             \"change 1\""
        ),
        "{log}"
    );
    // The common MR has a row of its own, as its consumer MR stands.
    let ls = squeezed(&stdout(&t.f.swl(&t.f.root, &["ls", "--local"])));
    assert!(
        ls.iter()
            .any(|r| r.starts_with("swan-lake-common#1 in train ")
                && r.ends_with(" with swan-lake#2 (its swl.toml)")),
        "{ls:?}"
    );
    // Followed from before its CI is green: it lands whole, and following
    // ends saying how long the train and the MR took.
    let followed = std::thread::scope(|s| {
        let following = s.spawn(|| t.follow(0));
        std::thread::sleep(std::time::Duration::from_secs(2));
        t.set_ci(&train, "success");
        following.join().unwrap()
    });
    assert_eq!(t.rev(COMMON, "master"), common_head);
    for (repo, n) in [(COMMON, 1), (SL, 2)] {
        assert_eq!(t.f.api.pr_state(repo, n), "merged", "{repo}#{n}");
    }
    let summary: Vec<Vec<&str>> = followed
        .split_once("swl land: the lander's queue has no work:\n")
        .unwrap_or_else(|| panic!("{followed}"))
        .1
        .lines()
        .map(|l| l.split_whitespace().collect())
        .collect();
    let row = |name: &[&str]| -> Vec<&str> {
        summary
            .iter()
            .find(|r| r.starts_with(name))
            .unwrap_or_else(|| panic!("no {name:?} in {followed}"))
            .clone()
    };
    let is_duration = |d: &str| d.ends_with('s') && d[..d.len() - 1].contains(char::is_numeric);
    let mr = row(&["swan-lake#2", "landed"]);
    assert!(is_duration(mr[2]), "{followed}");
    assert_eq!(mr[3..].join(" "), "from queued to landed", "{followed}");
    let common = row(&["swan-lake-common#1", "landed"]);
    assert_eq!(common[2], mr[2], "{followed}");
    assert_eq!(
        common[3..].join(" "),
        "with swan-lake#2 (its swl.toml); from queued to landed",
        "{followed}"
    );
    let train_row = row(&["train", "1", "landed"]);
    assert!(is_duration(train_row[3]), "{followed}");
    assert_eq!(
        train_row[4..].join(" "),
        "from its first build to the push of master, landing swan-lake-common#1, swan-lake#2",
        "{followed}"
    );
    assert!(
        followed.contains(" from its first build to the push of master\n"),
        "{followed}"
    );
    assert!(
        followed.contains("[swan-lake#2] swl land: swan-lake#2: landed with train 1, "),
        "{followed}"
    );
    t.no_bump();
}

#[test]
fn two_mrs_that_each_add_a_swl_toml_board_together_and_land_without_it() {
    let t = Trains::new("train-manifests");
    let master = t.rev(SL, "master");
    t.mr(COMMON, 1, "common-1.txt", "common 1");
    t.mr(COMMON, 4, "common-4.txt", "common 4");
    t.shared_mr(SL, 2, 1, "two.txt");
    t.shared_mr(SL, 3, 4, "three.txt");
    stdout(&t.queue(&["swan-lake#2", "swan-lake#3"]));
    let train = t.wait_for_train(&["swan-lake#2", "swan-lake#3"]);
    let head = Trains::head(&train, SL);
    let common_head = train["common_head"].as_str().unwrap();
    assert_eq!(
        t.first_parents(SL, &format!("{master}..{head}")),
        [
            format!("swl: train 1: relock lib to {}", short(common_head)),
            "Merge swan-lake#3: change 3".to_string(),
            "Merge swan-lake#2: change 2".to_string()
        ]
    );
    assert_eq!(
        git_in(
            &t.forge(SL),
            &["cat-file", "-e", &format!("{head}:swl.toml")]
        ),
        None
    );
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(SL, "master"), head);
    for (repo, n) in [(COMMON, 1), (COMMON, 4), (SL, 2), (SL, 3)] {
        assert_eq!(t.f.api.pr_state(repo, n), "merged", "{repo}#{n}");
    }
}

#[test]
fn a_train_leaves_out_red_drafts_and_unpublished_mrs_but_takes_one_whose_ci_is_pending() {
    let t = Trains::new("train-left-out");
    let red = t.mr(SL, 1, "one.txt", "one");
    t.f.api.set_status(SL, &red, "failure");
    let draft = t.mr(SL, 2, "two.txt", "two");
    t.f.api.set_pr(SL, 2, "draft", "sl-2", &draft, None);
    t.f.api.set_pr_title(SL, 2, "change 2");
    t.mr(SL, 3, "three.txt", "three");
    let ws = t.start(3);
    fs::write(ws.join(SL).join("three.txt"), "three, unpublished").unwrap();
    t.f.git(&ws.join(SL), &["commit", "-qam", "unpublished"]);
    let pending = t.mr(SL, 4, "four.txt", "four");
    t.f.api.set_status(SL, &pending, "pending");
    t.behind(SL);
    stdout(&t.queue(&["swan-lake#1", "swan-lake#2", "swan-lake#3", "swan-lake#4"]));
    let train = t.wait_for_train(&["swan-lake#4"]);
    for n in 1..=3 {
        assert_eq!(t.state(&format!("{SL}#{n}")).as_deref(), Some("stopped"));
    }
    assert!(
        t.reason("swan-lake#1").starts_with(
            "swan-lake#1: its CI is failing (failure): fix it, then swl land it again"
        ),
        "{}",
        t.reason("swan-lake#1")
    );
    assert_eq!(
        t.reason("swan-lake#2"),
        "swan-lake#2 is a draft: mark it ready, then swl land it again"
    );
    assert!(
        t.reason("swan-lake#3")
            .starts_with("waits for a publish (swan-lake: "),
        "{}",
        t.reason("swan-lake#3")
    );
    assert!(t.reason("swan-lake#3").contains("swl publish swan-lake"));
    t.wait_until("the notifications", || {
        t.f.notifications().matches("stopped (anyone) | ").count() == 3
    });
    let notes = t.f.notifications();
    assert!(
        notes.contains("swl land: swan-lake#2 stopped (anyone) | swan-lake#2 is a draft"),
        "{notes}"
    );
    let head = Trains::head(&train, SL);
    assert_eq!(t.rev(SL, &format!("{head}^2")), pending);
    // The train lands #4 alone; the others stay parked (exit 4: anyone).
    t.set_ci(&train, "success");
    t.follow(4);
    assert_eq!(t.rev(SL, "master"), head);
    assert_eq!(t.f.api.pr_state(SL, 4), "merged");
    assert_eq!(t.f.api.pr_state(SL, 1), "open");
    assert!(ws.exists(), "the parked MR's workspace stays");
}

#[test]
fn a_red_train_parks_one_change_for_anyone_and_several_for_the_owner_in_one_notification() {
    let t = Trains::new("train-red");
    // The MRs first: the forge numbers the train MR after them.
    t.mr(SL, 1, "one.txt", "one");
    t.mr(SL, 2, "two.txt", "two");
    t.mr(SL, 3, "three.txt", "three");
    t.behind(SL);
    stdout(&t.queue(&["swan-lake#1"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    let mr = Trains::leg(&train, SL)["mr"].clone();
    t.set_ci(&train, "failure");
    t.wait_until("swan-lake#1 parked", || {
        t.state("swan-lake#1").as_deref() == Some("stopped")
    });
    assert_eq!(t.entry("swan-lake#1").unwrap()["state"]["waits"], "anyone");
    assert_eq!(
        t.reason("swan-lake#1"),
        "train CI red in swan-lake (failure); fix it, then swl land it again"
    );
    t.wait_until("its notification", || {
        t.f.notifications().contains(
            "swl land: swan-lake#1 stopped (anyone) | train CI red in swan-lake (failure)",
        )
    });

    // Two changes: both parked for the owner, one notification.
    stdout(&t.queue(&["swan-lake#2", "swan-lake#3"]));
    let train = t.wait_for_train(&["swan-lake#2", "swan-lake#3"]);
    assert_eq!(train["number"], 2);
    let head = Trains::head(&train, SL);
    t.set_ci(&train, "failure");
    t.wait_until("both parked", || {
        ["swan-lake#2", "swan-lake#3"]
            .iter()
            .all(|n| t.state(n).as_deref() == Some("stopped"))
    });
    for n in ["swan-lake#2", "swan-lake#3"] {
        assert_eq!(t.entry(n).unwrap()["state"]["waits"], "owner");
        assert!(
            t.reason(n)
                .starts_with("train CI red in swan-lake (failure) with swan-lake#2, swan-lake#3: "),
            "{}",
            t.reason(n)
        );
    }
    t.wait_until("the train's notification", || {
        t.f.notifications().contains(
            "swl land: train 2: swan-lake#2, swan-lake#3 stopped (owner) | train CI red in \
             swan-lake (failure)",
        )
    });
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(
        t.f.notifications().matches("CI red").count(),
        2,
        "{}",
        t.f.notifications()
    );
    assert!(t.train().is_null());
    assert_ne!(t.rev(SL, "master"), head);
    // Queued again, they form the next train.
    stdout(&t.queue(&["swan-lake#2", "swan-lake#3"]));
    let again = t.wait_for_train(&["swan-lake#2", "swan-lake#3"]);
    assert_eq!(again["number"], 3);
    assert_ne!(Trains::head(&again, SL), head);
    // Each train ran in the same MR, left open between them.
    assert_eq!(Trains::leg(&again, SL)["mr"], mr);
    let body = t.pr(SL, mr.as_u64().unwrap())["body"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        body.starts_with("swl's train 3, in swan-lake: master at "),
        "{body}"
    );
}

#[test]
fn an_mr_that_conflicts_as_the_train_is_assembled_is_left_out_naming_what_it_meets() {
    let t = Trains::new("train-conflict");
    let first = t.mr(SL, 1, "one.txt", "first");
    t.mr(SL, 2, "one.txt", "second");
    t.mr(SL, 3, "value.txt", "third");
    t.f.commit_on_forge(SL, "master", "master moved");
    stdout(&t.queue(&["swan-lake#1", "swan-lake#2", "swan-lake#3"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    let head = Trains::head(&train, SL);
    assert_eq!(t.rev(SL, &format!("{head}^2")), first);
    assert!(
        t.reason("swan-lake#2")
            .starts_with("swan-lake#2 conflicts with swan-lake#1, ahead of it in the train: "),
        "{}",
        t.reason("swan-lake#2")
    );
    assert!(
        t.reason("swan-lake#3")
            .starts_with("swan-lake#3 conflicts with master: "),
        "{}",
        t.reason("swan-lake#3")
    );
    t.wait_until("the notifications", || {
        let notes = t.f.notifications();
        notes.contains("swl land: swan-lake#2 stopped (anyone) | swan-lake#2 conflicts with")
            && notes.contains("swl land: swan-lake#3 stopped (anyone) | swan-lake#3 conflicts with")
    });
    t.set_ci(&train, "success");
    t.follow(4);
    assert_eq!(t.rev(SL, "master"), head);
    assert_eq!(t.f.api.pr_state(SL, 1), "merged");
}

#[test]
fn a_train_is_built_again_on_master_moved_under_it_with_what_was_queued_meanwhile() {
    let t = Trains::new("train-moved");
    t.mr(SL, 1, "one.txt", "one");
    let two = t.mr(SL, 2, "two.txt", "two");
    t.behind(SL);
    stdout(&t.queue(&["swan-lake#1"]));
    let first = Trains::head(&t.wait_for_train(&["swan-lake#1"]), SL);
    // Queued meanwhile, it waits for the next train.
    stdout(&t.queue(&["swan-lake#2"]));
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(t.state("swan-lake#2").as_deref(), Some("queued"));
    let ls = stdout(&t.f.swl(&t.f.root, &["ls", "--local"]));
    assert!(ls.contains("for the train after train 1"), "{ls}");
    // A lander killed meanwhile: the next one goes on with the train as it
    // is, from the queue.
    let killed = t.f.lander_pid().unwrap();
    t.f.kill_lander();
    stdout(&t.f.swl_env(&t.f.root, &["ls", "--local"], &[("SWL_FJ_KEYS", &t.keys)]));
    t.wait_until("a new lander", || {
        t.f.lander_pid().is_some_and(|p| p != killed)
            && t.log().matches("[lander] started: ").count() == 2
    });
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(t.train()["builds"], 1, "{}", t.log());
    assert_eq!(t.branch_head(SL).as_deref(), Some(first.as_str()));
    // Master moves (a push): the train is built again on it, with #2.
    let moved = t.f.commit_on_forge(SL, "master", "pushed");
    let train = t.wait_for_train(&["swan-lake#1", "swan-lake#2"]);
    let again = Trains::head(&train, SL);
    assert_ne!(again, first);
    assert_eq!(t.rev(SL, &format!("{again}^1^1")), moved);
    assert_eq!(t.rev(SL, &format!("{again}^2")), two);
    assert_eq!(train["number"], 1);
    assert_eq!(train["builds"], 2);
    let log = t.log();
    assert!(
        log.contains("master of swan-lake moved to ") && log.contains(": train 1 is built again"),
        "{log}"
    );
    // The first build's CI does not land it.
    t.f.api.set_status(SL, &first, "success");
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(t.rev(SL, "master"), moved);
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(SL, "master"), again);
    assert!(
        !t.f.notifications().contains("stopped"),
        "{}",
        t.f.notifications()
    );
}

#[test]
fn a_consumers_master_moved_rebuilds_its_leg_alone_and_commons_every_leg_nothing_pushed() {
    let t = Trains::with_nixos_config("train-moved-legs");
    t.mr(SL, 1, "one.txt", "one");
    t.mr(NC, 1, "one.txt", "nc one");
    t.behind(SL);
    t.behind(NC);
    stdout(&t.queue(&["swan-lake#1", "nixos-config#1"]));
    let train = t.wait_for_train(&["swan-lake#1", "nixos-config#1"]);
    let (sl, nc) = (Trains::head(&train, SL), Trains::head(&train, NC));
    t.f.api.set_status(SL, &sl, "success");
    t.wait_until("swan-lake green", || {
        Trains::leg(&t.train(), SL)["ci"] == "green"
    });
    // nixos-config's master moves: its leg alone is built again, swan-lake's
    // keeps its head and its green CI.
    let nc_moved = t.f.commit_on_forge(NC, "master", "nc pushed");
    t.wait_until("nixos-config's leg rebuilt", || {
        Trains::leg(&t.train(), NC)["base"] == nc_moved.as_str()
    });
    let train = t.wait_for_train(&["swan-lake#1", "nixos-config#1"]);
    assert_eq!(train["builds"], 2);
    assert_ne!(Trains::head(&train, NC), nc);
    assert_eq!(Trains::head(&train, SL), sl);
    assert_eq!(Trains::leg(&train, SL)["ci"], "green");
    // Common's master moves: every consumer's leg is built again, relocked
    // to it.
    let common_moved = t.f.commit_on_forge(COMMON, "master", "c2");
    t.wait_until("every leg rebuilt", || {
        t.train()["common_head"] == common_moved.as_str()
    });
    let train = t.wait_for_train(&["swan-lake#1", "nixos-config#1"]);
    assert_ne!(Trains::head(&train, SL), sl);
    assert_eq!(Trains::leg(&train, SL)["ci"], "pending");
    for repo in [SL, NC] {
        assert_eq!(Trains::leg(&train, repo)["relock"], common_moved.as_str());
    }
    // Green everywhere, but nixos-config's master moves as the lander reads
    // swan-lake's CI, after it fetched the masters: it fetches them again
    // before it pushes, pushes nothing, and builds that leg again.
    t.f.api.set_status(NC, &Trains::head(&train, NC), "success");
    t.wait_until("nixos-config green", || {
        Trains::leg(&t.train(), NC)["ci"] == "green"
    });
    let status = format!(
        "repos/binarin/{SL}/commits/{}/status",
        Trains::head(&train, SL)
    );
    t.f.api.delay(&status, std::time::Duration::from_secs(3));
    let asked = || {
        t.f.api
            .delayed
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _, _)| p.ends_with(&status))
            .map(|(_, came, _)| *came)
            .max()
    };
    t.wait_until("a read of swan-lake's CI", || asked().is_some());
    let first = asked().unwrap();
    t.wait_until("the next read of swan-lake's CI", || {
        asked().is_some_and(|c| c > first)
    });
    let nc_again = t.f.commit_on_forge(NC, "master", "nc pushed again");
    t.f.api.set_status(SL, &Trains::head(&train, SL), "success");
    t.wait_until("nixos-config's leg rebuilt again", || {
        Trains::leg(&t.train(), NC)["base"] == nc_again.as_str()
    });
    t.f.api.delay(&status, std::time::Duration::ZERO);
    assert!(
        t.log().contains(&format!(
            "master of nixos-config moved to {} before the train landed: train 1 is built again",
            short(&nc_again)
        )),
        "{}",
        t.log()
    );
    let train = t.wait_for_train(&["swan-lake#1", "nixos-config#1"]);
    assert_eq!(t.rev(COMMON, "current"), t.rev(COMMON, "master^"));
    assert_ne!(t.rev(SL, "master"), Trains::head(&train, SL));
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(COMMON, "current"), common_moved);
    assert_eq!(t.rev(SL, "master"), Trains::head(&train, SL));
    assert_eq!(t.rev(NC, "master"), Trains::head(&train, NC));
}

#[test]
fn a_rebuilt_leg_has_its_old_heads_runs_cancelled_a_kept_one_keeps_them_a_refusal_warns() {
    let t = Trains::with_nixos_config("train-cancel-old");
    t.f.set_cancel_after_merge(SL, &["fork-pr.yaml"]);
    t.f.set_cancel_after_merge(NC, &["fork-pr.yaml"]);
    t.mr(SL, 1, "one.txt", "one");
    t.mr(NC, 1, "one.txt", "nc one");
    t.behind(SL);
    t.behind(NC);
    stdout(&t.queue(&["swan-lake#1", "nixos-config#1"]));
    let train = t.wait_for_train(&["swan-lake#1", "nixos-config#1"]);
    let (sl, nc) = (Trains::head(&train, SL), Trains::head(&train, NC));
    let mr = |repo: &str| Trains::leg(&t.train(), repo)["mr"].as_u64().unwrap();
    let (sl_mr, nc_mr) = (mr(SL), mr(NC));
    assert!(sl_mr != 0 && nc_mr != 0, "each leg has a train MR");
    t.f.api
        .add_run(SL, mr_run(31, "fork-pr.yaml", "running", sl_mr, &sl));
    t.f.api
        .add_run(NC, mr_run(32, "fork-pr.yaml", "running", nc_mr, &nc));
    // Another workflow's run and a finished one: left as they are.
    t.f.api
        .add_run(NC, mr_run(33, "check.yaml", "running", nc_mr, &nc));
    t.f.api
        .add_run(NC, mr_run(34, "fork-pr.yaml", "success", nc_mr, &nc));
    // nixos-config's master moves: its old head's run is cancelled;
    // swan-lake's leg, kept, keeps its run.
    let moved = t.f.commit_on_forge(NC, "master", "nc pushed");
    t.wait_until("nixos-config's leg rebuilt", || {
        Trains::leg(&t.train(), NC)["base"] == moved.as_str()
    });
    let train = t.wait_for_train(&["swan-lake#1", "nixos-config#1"]);
    let nc_again = Trains::head(&train, NC);
    assert_ne!(nc_again, nc);
    assert_eq!(Trains::head(&train, SL), sl);
    assert_eq!(t.f.api.run_status(NC, 32), "cancelled");
    assert_eq!(t.f.api.run_status(NC, 33), "running");
    assert_eq!(t.f.api.run_status(SL, 31), "running");
    let log = t.log();
    assert!(
        log.contains(&format!(
            "train 1: CI run 32 (fork-pr.yaml) of nixos-config#{nc_mr} at {} is cancelled",
            short(&nc)
        )),
        "{log}"
    );
    // A refused cancel is a warning: the train goes on and lands.
    t.f.api.refuse_cancel(NC, true);
    t.f.api
        .add_run(NC, mr_run(35, "fork-pr.yaml", "running", nc_mr, &nc_again));
    let moved = t.f.commit_on_forge(NC, "master", "nc pushed again");
    t.wait_until("nixos-config's leg rebuilt again", || {
        Trains::leg(&t.train(), NC)["base"] == moved.as_str()
    });
    let train = t.wait_for_train(&["swan-lake#1", "nixos-config#1"]);
    assert_eq!(t.f.api.run_status(NC, 35), "running");
    let log = t.log();
    assert!(
        log.contains(&format!(
            "train 1: CI run 35 (fork-pr.yaml) of nixos-config#{nc_mr} at {} is not cancelled: ",
            short(&nc_again)
        )),
        "{log}"
    );
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(NC, "master"), Trains::head(&train, NC));
    assert_eq!(t.f.api.run_status(SL, 31), "running");
}

#[test]
fn a_consumer_push_that_meets_a_moved_master_rolls_forward_after_common_landed() {
    let t = Trains::with_nixos_config("train-roll-forward");
    t.mr(COMMON, 1, "common.txt", "common 1");
    t.shared_mr(SL, 2, 1, "two.txt");
    t.mr(NC, 1, "nc.txt", "nc 1");
    // Once common's master is pushed, nixos-config's master moves, before
    // the train pushes it.
    let nc_forge = t.forge(NC).display().to_string();
    let done = t.f.root.join("moved-nixos-config");
    t.f.hook(
        COMMON,
        "post-update",
        &format!(
            "#!/bin/sh\n\
             case \" $* \" in *\" refs/heads/master \"*) ;; *) exit 0;; esac\n\
             [ -e {done} ] && exit 0\n\
             touch {done}\n\
             unset GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_QUARANTINE_PATH\n\
             export GIT_DIR={nc_forge}\n\
             tree=$(git rev-parse master^{{tree}})\n\
             c=$(git commit-tree \"$tree\" -p master -m 'pushed meanwhile')\n\
             git update-ref refs/heads/master \"$c\"\n",
            done = done.display()
        ),
    );
    t.f.set_cancel_after_merge(NC, &["fork-pr.yaml"]);
    stdout(&t.queue(&["swan-lake#2", "nixos-config#1"]));
    let train = t.wait_for_train(&["swan-lake#2", "nixos-config#1"]);
    let common_head = train["common_head"].as_str().unwrap().to_string();
    let nc_mr = Trains::leg(&train, NC)["mr"].as_u64().unwrap();
    let nc_head = Trains::head(&train, NC);
    t.f.api
        .add_run(NC, mr_run(41, "fork-pr.yaml", "running", nc_mr, &nc_head));
    t.set_ci(&train, "success");
    // Common and swan-lake land; nixos-config's leg is rolled forward onto
    // its moved master, its CI to run again.
    t.wait_until("the roll forward", || {
        let leg = Trains::leg(&t.train(), NC);
        leg["ci"] == "pending" && leg["base"] != Trains::leg(&train, NC)["base"]
    });
    assert_eq!(t.rev(COMMON, "master"), common_head);
    assert_eq!(t.rev(COMMON, "current"), common_head);
    assert_eq!(t.rev(SL, "master"), Trains::head(&train, SL));
    let moved = t.rev(NC, "master");
    assert_eq!(t.first_parents(NC, "-1"), ["pushed meanwhile"]);
    t.wait_until("the merged MRs", || {
        t.f.api.pr_state(COMMON, 1) == "merged" && t.f.api.pr_state(SL, 2) == "merged"
    });
    assert_eq!(t.f.api.pr_state(NC, 1), "open");
    assert_eq!(t.state("nixos-config#1").as_deref(), Some("in-train"));
    // The replaced head's run is cancelled.
    assert_eq!(t.f.api.run_status(NC, 41), "cancelled");
    let rolled = t.train();
    let head = Trains::head(&rolled, NC);
    assert_eq!(t.branch_head(NC).as_deref(), Some(head.as_str()));
    assert_eq!(
        t.first_parents(NC, &format!("{moved}..{head}")),
        [
            format!("swl: train 1: relock lib to {}", short(&common_head)),
            "Merge nixos-config#1: change 1".to_string()
        ]
    );
    // The forge fails its reads more often in a row than a train may fail:
    // common has landed, so the landing goes on.
    let status = format!("repos/binarin/{NC}/commits/{head}/status");
    t.f.api.fail_next_reads(&status, 4);
    t.wait_until("4 failed looks", || {
        t.log()
            .contains("(4 in a row; common has landed, the landing goes on at the next look)")
    });
    assert!(!t.log().contains("its entries fail"), "{}", t.log());
    assert_eq!(t.state("nixos-config#1").as_deref(), Some("in-train"));
    assert_eq!(t.train()["landing"], true);
    // Its CI green: it lands too, with no stop told.
    t.f.api.set_status(NC, &head, "success");
    t.follow(0);
    assert_eq!(t.rev(NC, "master"), head);
    assert_eq!(t.f.api.pr_state(NC, 1), "merged");
    assert!(
        !t.f.notifications().contains("stopped"),
        "{}",
        t.f.notifications()
    );
}

#[test]
fn a_leg_parked_as_the_train_lands_leaves_the_mrs_of_landed_legs_marked_merged() {
    let t = Trains::with_nixos_config("train-park-landing");
    t.mr(COMMON, 1, "common.txt", "common 1");
    t.shared_mr(NC, 2, 1, "two.txt");
    // The forge refuses nixos-config's master, after common has landed.
    t.f.hook(
        NC,
        "update",
        "#!/bin/sh\n[ \"$1\" = refs/heads/master ] && { echo 'master is protected'; exit 1; }\nexit 0\n",
    );
    stdout(&t.queue(&["nixos-config#2"]));
    let train = t.wait_for_train(&["nixos-config#2"]);
    let common_head = train["common_head"].as_str().unwrap().to_string();
    t.set_ci(&train, "success");
    t.follow(3);
    // Common landed with its MR, which is marked merged; the change is
    // parked for the owner; swan-lake, relocked, landed too.
    assert_eq!(t.rev(COMMON, "master"), common_head);
    assert_eq!(t.f.api.pr_state(COMMON, 1), "merged");
    assert_eq!(t.f.api.pr_state(NC, 2), "open");
    // Common's leg, current with master, had its MR's own CI and no train
    // MR; nixos-config's train MR stays open, for the next train.
    let common = Trains::leg(&train, COMMON);
    assert_eq!(
        (&common["rider_ci"], &common["mr"]),
        (&true.into(), &0.into())
    );
    let train_mr = Trains::leg(&train, NC)["mr"].as_u64().unwrap();
    assert_eq!(t.f.api.pr_state(NC, train_mr), "open");
    assert_eq!(t.rev(SL, "master"), Trains::head(&train, SL));
    assert_eq!(t.state("nixos-config#2").as_deref(), Some("stopped"));
    assert_eq!(
        t.entry("nixos-config#2").unwrap()["state"]["waits"],
        "owner"
    );
    assert!(
        t.reason("nixos-config#2")
            .starts_with("pushing nixos-config's master to the head of train 1 was refused ("),
        "{}",
        t.reason("nixos-config#2")
    );
    assert!(t.train().is_null(), "{}", t.train());
    t.wait_until("its notification", || {
        t.f.notifications()
            .contains("swl land: nixos-config#2 stopped (owner) | pushing nixos-config's master")
    });
}

#[test]
fn the_consumers_wait_for_the_mirror_to_have_commons_head_also_when_it_moved_back() {
    let t = Trains::new("train-mirror-back");
    let mirror = t.f.mirror_common();
    // Common's master is ahead of current: swan-lake relocks in each train.
    let ahead = t.f.commit_on_forge(COMMON, "master", "c2");
    t.mr(COMMON, 1, "common.txt", "common 1");
    t.mr(SL, 2, "two.txt", "two");
    stdout(&t.queue(&["swan-lake-common#1"]));
    t.wait_until("the wait for the mirror", || {
        t.train()["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("waits for "))
    });
    t.f.sync_mirror(&mirror);
    let train = t.wait_for_train(&["swan-lake-common#1"]);
    let first = train["common_head"].as_str().unwrap().to_string();
    assert_ne!(first, ahead);
    t.set_ci(&train, "failure");
    t.wait_until("swan-lake-common#1 parked", || {
        t.state("swan-lake-common#1").as_deref() == Some("stopped")
    });
    // The next train has no MR of common: its head is common's master,
    // behind the mirror's leg, which has it in its history. The consumers
    // wait until the mirror's leg is at it.
    let sl_leg = t.branch_head(SL);
    stdout(&t.queue(&["swan-lake#2"]));
    t.wait_until("the second wait for the mirror", || {
        let train = t.train();
        train["common_head"] == ahead.as_str()
            && train["message"]
                .as_str()
                .is_some_and(|m| m.starts_with("waits for ") && m.contains("/mirror/"))
    });
    assert_eq!(t.branch_head(COMMON).as_deref(), Some(ahead.as_str()));
    let mirrored = t.f.git(
        &mirror,
        &["rev-parse", "refs/heads/swl-train/swan-lake-common"],
    );
    assert_eq!(mirrored, first);
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(Trains::leg(&t.train(), SL)["ci"], "unbuilt");
    assert_eq!(t.branch_head(SL), sl_leg);
    t.f.sync_mirror(&mirror);
    let train = t.wait_for_train(&["swan-lake#2"]);
    assert_eq!(Trains::leg(&train, SL)["relock"], ahead.as_str());
}

#[test]
fn a_common_mr_named_by_a_republished_swl_toml_boards_once_with_it() {
    let t = Trains::with_nixos_config("train-republished");
    // An entry that lands on its own holds the train back while it runs.
    t.mr(NC, 9, "nine.txt", "nine");
    let pulls = format!("repos/binarin/{NC}/pulls/9");
    stdout(&t.queue(&["nixos-config#9", "--direct"]));
    t.f.api.delay(&pulls, std::time::Duration::from_secs(8));
    t.wait_until("nixos-config#9 running", || {
        t.lander_queue()["running"] == "nixos-config#9"
    });
    let c1 = t.mr(COMMON, 1, "common.txt", "common 1");
    t.mr(SL, 2, "two.txt", "two");
    stdout(&t.queue(&["swan-lake-common#1", "swan-lake#2"]));
    let ls = stdout(&t.f.swl(&t.f.root, &["ls", "--local"]));
    for name in ["swan-lake-common#1", "swan-lake#2"] {
        let row = ls
            .lines()
            .find(|l| l.trim_start().starts_with(name))
            .unwrap_or_else(|| panic!("no {name} in {ls}"));
        assert!(
            row.contains("queued") && row.ends_with("waits for nixos-config#9"),
            "{ls}"
        );
    }
    // Meanwhile swan-lake#2 is published again, naming common#1.
    let manifest = format!("[inputs.lib]\nrepo = \"{COMMON}\"\nmr = 1\n");
    let head = t.f.commit_file_on_forge(SL, "sl-2", "swl.toml", &manifest);
    t.open(SL, 2, "sl-2", &head);
    t.f.api.delay(&pulls, std::time::Duration::ZERO);
    // One change, common#1 merged once.
    let train = t.wait_for_train(&["swan-lake-common#1", "swan-lake#2"]);
    assert_eq!(
        train["changes"],
        serde_json::json!([["swan-lake-common#1", "swan-lake#2"]])
    );
    let common = Trains::leg(&train, COMMON);
    assert_eq!(common["riders"].as_array().unwrap().len(), 1, "{common}");
    assert_eq!(common["riders"][0]["head"], c1.as_str());
    assert_eq!(Trains::leg(&train, SL)["drops_manifest"], true);
    assert_eq!(t.f.api.pr_state(NC, 9), "merged");
}

#[test]
fn common_lands_with_its_promotion_in_one_atomic_push_or_not_at_all() {
    let t = Trains::new("train-atomic");
    let master = t.rev(COMMON, "master");
    t.mr(COMMON, 1, "common.txt", "common 1");
    // The forge refuses common's current: master does not move either.
    t.f.hook(
        COMMON,
        "update",
        "#!/bin/sh\n[ \"$1\" = refs/heads/current ] && { echo 'current is protected'; exit 1; }\nexit 0\n",
    );
    stdout(&t.queue(&["swan-lake-common#1"]));
    let train = t.wait_for_train(&["swan-lake-common#1"]);
    // Common's change relocks swan-lake, which has no MR aboard.
    assert_eq!(Trains::leg(&train, SL)["ci"], "pending");
    t.set_ci(&train, "success");
    t.wait_until("parked", || {
        t.state("swan-lake-common#1").as_deref() == Some("stopped")
    });
    assert_eq!(
        t.entry("swan-lake-common#1").unwrap()["state"]["waits"],
        "owner"
    );
    assert!(
        t.reason("swan-lake-common#1")
            .starts_with("pushing common's master at train 1 was refused ("),
        "{}",
        t.reason("swan-lake-common#1")
    );
    assert_eq!(t.rev(COMMON, "master"), master);
    assert_eq!(t.rev(COMMON, "current"), master);
    // Allowed, queued again: both land at its head.
    t.f.hook_opt(COMMON, "update", None);
    stdout(&t.queue(&["swan-lake-common#1"]));
    let train = t.wait_for_train(&["swan-lake-common#1"]);
    t.set_ci(&train, "success");
    t.follow(0);
    let head = train["common_head"].as_str().unwrap();
    assert_eq!(t.rev(COMMON, "master"), head);
    assert_eq!(t.rev(COMMON, "current"), head);
    assert_eq!(t.rev(SL, "master"), Trains::head(&train, SL));
    assert_eq!(t.f.api.pr_state(COMMON, 1), "merged");
}

#[test]
fn a_consumer_mr_queued_with_direct_lands_on_its_own_without_a_train() {
    let t = Trains::new("train-direct");
    let one = t.mr(SL, 1, "one.txt", "one");
    t.f.api.set_status(SL, &one, "success");
    stdout(&t.queue(&["swan-lake#1", "--direct"]));
    t.follow(0);
    assert_eq!(t.rev(SL, "master"), one, "pushed as it is, no merge commit");
    assert_eq!(t.f.api.pr_state(SL, 1), "merged");
    assert_eq!(t.branch_head(SL), None);
    assert!(!t.log().contains("swl-train/"), "{}", t.log());
}

#[test]
fn an_mr_queued_with_direct_cancels_the_running_train_lands_and_the_next_train_forms_on_it() {
    let t = Trains::new("train-direct-cancels");
    let one = t.mr(SL, 1, "one.txt", "one");
    t.behind(SL);
    let master = t.rev(SL, "master");
    let two = t.mr(SL, 2, "two.txt", "two");
    t.f.api.set_status(SL, &two, "success");
    stdout(&t.queue(&["swan-lake#1"]));
    let first = t.wait_for_train(&["swan-lake#1"]);
    assert_eq!(first["number"], 1);
    let mr = Trains::leg(&first, SL)["mr"].as_u64().unwrap();
    stdout(&t.queue(&["swan-lake#2", "--direct"]));
    t.wait_until("#2 landed", || t.rev(SL, "master") == two);
    let train = t.wait_for_train(&["swan-lake#1"]);
    assert_eq!(train["number"], 2, "{train}");
    let head = Trains::head(&train, SL);
    assert_eq!(t.rev(SL, &format!("{head}^1")), two);
    assert_eq!(t.rev(SL, &format!("{head}^2")), one);
    assert_eq!(
        Trains::leg(&train, SL)["mr"].as_u64(),
        Some(mr),
        "the next train reuses the open train MR"
    );
    let log = t.log();
    assert!(
        log.contains(
            "swl land: train 1 is cancelled for swan-lake#2, which lands on its own first; \
             queued again: swan-lake#1"
        ),
        "{log}"
    );
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(SL, "master"), head);
    assert_eq!(
        t.first_parents(SL, &format!("{master}..master")),
        ["Merge swan-lake#1: change 1", "swan-lake: two"]
    );
    for n in [1, 2] {
        assert_eq!(t.f.api.pr_state(SL, n), "merged");
    }
}

#[test]
fn a_train_mr_the_forge_refuses_to_mark_merged_is_closed_and_the_next_train_opens_a_new_one() {
    let t = Trains::new("train-mr-refused");
    t.mr(SL, 1, "one.txt", "one");
    t.behind(SL);
    stdout(&t.queue(&["swan-lake#1"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    let head = Trains::head(&train, SL);
    let mr = Trains::leg(&train, SL)["mr"].as_u64().unwrap();
    // Manual merges are off in swan-lake: its MR is parked for the owner,
    // as on its own; the train MR is closed, the leg landed all the same.
    t.f.api.refuse_manual_merge(SL, true);
    t.set_ci(&train, "success");
    t.wait_until("the landed train", || t.train().is_null());
    assert_eq!(t.rev(SL, "master"), head);
    assert_eq!(t.state("swan-lake#1").as_deref(), Some("stopped"));
    assert_eq!(t.f.api.pr_state(SL, mr), "closed");
    assert_eq!(t.branch_head(SL).as_deref(), Some(head.as_str()));
    let comment = format!("POST /api/v1/repos/binarin/{SL}/issues/{mr}/comments ");
    let comments: Vec<String> =
        t.f.api
            .writes()
            .into_iter()
            .filter(|w| w.starts_with(&comment))
            .collect();
    assert_eq!(comments.len(), 1, "{comments:?}");
    assert!(
        comments[0].contains(&format!(
            "Closed by `swl land`: train 1 landed this branch's head {head} in `master`, but \
             marking this merge request merged was refused ("
        )),
        "{comments:?}"
    );
    let log = t.log();
    assert!(
        log.contains(&format!(
            "swl land: swan-lake#{mr}, the train MR: marking it merged was refused ("
        )) && log.contains("); closed, as train 1 landed its head"),
        "{log}"
    );

    // The next train opens a new draft MR, which is marked merged.
    t.f.api.refuse_manual_merge(SL, false);
    t.mr(SL, 10, "ten.txt", "ten");
    t.behind(SL);
    stdout(&t.queue(&["swan-lake#10"]));
    let train = t.wait_for_train(&["swan-lake#10"]);
    let next = Trains::leg(&train, SL)["mr"].as_u64().unwrap();
    assert_ne!(next, mr);
    let pr = t.pr(SL, next);
    assert_eq!(
        (&pr["title"], &pr["draft"]),
        (&"WIP: swl: train swan-lake".into(), &true.into())
    );
    assert_eq!(t.f.api.pr_state(SL, mr), "closed");
    t.set_ci(&train, "success");
    t.wait_until("the second landed train", || t.train().is_null());
    assert_eq!(t.f.api.pr_state(SL, 10), "merged");
    assert_eq!(t.f.api.pr_state(SL, next), "merged");
}

#[test]
fn a_train_mr_the_forge_marked_merged_already_is_left_as_it_is() {
    let t = Trains::new("train-mr-merged");
    t.mr(SL, 1, "one.txt", "one");
    t.behind(SL);
    stdout(&t.queue(&["swan-lake#1"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    let head = Trains::head(&train, SL);
    let mr = Trains::leg(&train, SL)["mr"].as_u64().unwrap();
    // The forge marks it merged on its own (autodetect manual merge).
    t.f.api
        .set_pr(SL, mr, "merged", "swl-train/swan-lake", &head, Some(&head));
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(SL, "master"), head);
    assert_eq!(t.f.api.pr_state(SL, 1), "merged");
    assert_eq!(t.f.api.pr_state(SL, mr), "merged");
    // Neither marked again nor closed, nor commented on.
    let train_mr = format!("/api/v1/repos/binarin/{SL}/pulls/{mr}");
    let issue = format!("/api/v1/repos/binarin/{SL}/issues/{mr}/");
    let writes: Vec<String> =
        t.f.api
            .writes()
            .into_iter()
            .filter(|w| w.contains(&format!("{train_mr}/merge ")) || w.contains(&issue))
            .filter(|w| !w.contains("\"body\":\"swl's train"))
            .collect();
    assert!(writes.is_empty(), "{writes:?}");
    assert!(
        !t.f.api
            .writes()
            .iter()
            .any(|w| w.starts_with(&format!("PATCH {train_mr} ")) && w.contains("\"state\"")),
        "{:?}",
        t.f.api.writes()
    );
    assert!(
        t.log().contains(&format!(
            "swl land: swan-lake#{mr}, the train MR, is merged\n"
        )),
        "{}",
        t.log()
    );
}

#[test]
fn a_train_mr_the_forge_does_not_find_in_master_yet_is_marked_merged_at_a_later_look() {
    let t = Trains::new("train-mr-lagging");
    t.mr(SL, 1, "one.txt", "one");
    t.behind(SL);
    stdout(&t.queue(&["swan-lake#1"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    let head = Trains::head(&train, SL);
    let mr = Trains::leg(&train, SL)["mr"].as_u64().unwrap();
    t.f.api.lag_manual_merge(SL, mr, 2);
    t.set_ci(&train, "success");
    t.wait_until("the landed train", || t.train().is_null());
    assert_eq!(t.rev(SL, "master"), head);
    let pr = t.pr(SL, mr);
    assert_eq!(
        (&pr["merged"], &pr["merge_commit_sha"]),
        (&true.into(), &head.clone().into())
    );
    // Asked three times, neither commented on nor closed.
    let train_mr = format!("/api/v1/repos/binarin/{SL}/pulls/{mr}");
    let writes = t.f.api.writes();
    let marks = writes
        .iter()
        .filter(|w| w.starts_with(&format!("POST {train_mr}/merge ")))
        .count();
    assert_eq!(marks, 3, "{writes:?}");
    let issue = format!("/api/v1/repos/binarin/{SL}/issues/{mr}/");
    assert!(
        !writes.iter().any(|w| w.contains(&issue)
            || (w.starts_with(&format!("PATCH {train_mr} ")) && w.contains("\"state\""))),
        "{writes:?}"
    );
    assert!(
        t.log().contains(&format!(
            "swl land: swan-lake#{mr}, the train MR, is merged at {}",
            short(&head)
        )),
        "{}",
        t.log()
    );
}

#[test]
fn a_train_mr_whose_head_did_not_land_after_a_roll_forward_is_closed_not_marked_merged() {
    let t = Trains::new("train-mr-rolled");
    t.mr(COMMON, 1, "common.txt", "common 1");
    t.mr(SL, 2, "two.txt", "two");
    // Once common's master is pushed, swan-lake's master gets a commit
    // with the tree of its leg: rolled forward onto it, the leg has
    // nothing to test, and its train MR's head is left behind.
    let sl_forge = t.forge(SL).display().to_string();
    let done = t.f.root.join("moved-swan-lake");
    t.f.hook(
        COMMON,
        "post-update",
        &format!(
            "#!/bin/sh\n\
             case \" $* \" in *\" refs/heads/master \"*) ;; *) exit 0;; esac\n\
             [ -e {done} ] && exit 0\n\
             touch {done}\n\
             unset GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_QUARANTINE_PATH\n\
             export GIT_DIR={sl_forge}\n\
             tree=$(git rev-parse refs/heads/swl-train/swan-lake^{{tree}})\n\
             c=$(git commit-tree \"$tree\" -p master -m 'pushed meanwhile')\n\
             git update-ref refs/heads/master \"$c\"\n",
            done = done.display()
        ),
    );
    stdout(&t.queue(&["swan-lake-common#1", "swan-lake#2"]));
    let train = t.wait_for_train(&["swan-lake-common#1", "swan-lake#2"]);
    let old = Trains::head(&train, SL);
    let mr = Trains::leg(&train, SL)["mr"].as_u64().unwrap();
    t.set_ci(&train, "success");
    t.wait_until("the landed train", || t.train().is_null());
    assert_eq!(
        t.first_parents(SL, "-2"),
        ["Merge swan-lake#2: change 2", "pushed meanwhile"]
    );
    assert_eq!(t.f.api.pr_state(SL, 2), "merged");
    assert_eq!(t.branch_head(SL).as_deref(), Some(old.as_str()));
    assert!(
        git_in(
            &t.forge(SL),
            &["merge-base", "--is-ancestor", &old, "master"]
        )
        .is_none()
    );
    // Its train MR is closed, with a comment that says its head did not
    // land; it is not marked merged.
    let pr = t.pr(SL, mr);
    assert_eq!(
        (&pr["state"], &pr["merged"]),
        (&"closed".into(), &false.into())
    );
    let train_mr = format!("/api/v1/repos/binarin/{SL}/pulls/{mr}");
    let comment = format!("POST /api/v1/repos/binarin/{SL}/issues/{mr}/comments ");
    let writes = t.f.api.writes();
    assert!(
        !writes
            .iter()
            .any(|w| w.starts_with(&format!("POST {train_mr}/merge "))),
        "{writes:?}"
    );
    let comments: Vec<&String> = writes.iter().filter(|w| w.starts_with(&comment)).collect();
    assert_eq!(comments.len(), 1, "{comments:?}");
    let master = t.rev(SL, "master");
    assert!(
        comments[0].contains(&format!(
            "Closed by `swl land`: train 1 rolled swan-lake's leg forward onto `master`, which \
             had moved, and landed it at {master}; this branch's head {old} did not land."
        )),
        "{comments:?}"
    );
    assert!(
        !comments[0].contains("landed this branch's head"),
        "{comments:?}"
    );
    assert!(
        t.log().contains(&format!(
            "swl land: swan-lake#{mr}, the train MR: train 1 landed its leg at {}, without its \
             head {}; closed, not marked merged",
            short(&master),
            short(&old)
        )),
        "{}",
        t.log()
    );
}

#[test]
fn two_mrs_that_each_bump_swls_version_merge_in_the_train_into_one_bump_past_both() {
    let t = Trains::new("train-version");
    t.f.commit_file_on_forge(
        COMMON,
        "master",
        VERSION_FILE,
        &version_nix(17, "2026-12-14T18:46:32Z"),
    );
    // Both MRs bump 17 to 18, #1 later; both predate the attribute, which
    // master gets after them, as the train reads it from the merges' tree.
    let later = "2026-12-15T10:30:00Z";
    t.mr(COMMON, 1, VERSION_FILE, &version_nix(18, later));
    t.mr(
        COMMON,
        2,
        VERSION_FILE,
        &version_nix(18, "2026-12-15T09:00:00Z"),
    );
    t.f.commit_file_on_forge(COMMON, "master", ".gitattributes", VERSION_ATTRIBUTES);
    let master = t.rev(COMMON, "master");
    // The source's config has no driver: the train passes it.
    assert_eq!(
        git_in(
            &t.f.source(COMMON),
            &["config", "--get", "merge.swl-version.driver"]
        ),
        None
    );
    stdout(&t.queue(&["swan-lake-common#1", "swan-lake-common#2"]));
    let train = t.wait_for_train(&["swan-lake-common#1", "swan-lake-common#2"]);
    let head = Trains::head(&train, COMMON);
    assert_eq!(
        t.first_parents(COMMON, &format!("{master}..{head}")),
        [
            "Merge swan-lake-common#2: change 2",
            "Merge swan-lake-common#1: change 1"
        ]
    );
    assert_eq!(
        t.f.git(
            &t.forge(COMMON),
            &["show", &format!("{head}:{VERSION_FILE}")]
        ),
        version_nix(19, later).trim_end()
    );
}

/// The lines of `out`, each with its runs of spaces made one.
fn squeezed(out: &str) -> Vec<String> {
    out.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn land_all_takes_every_ready_change_and_says_why_each_other_is_left_out() {
    let t = Trains::with_nixos_config("all-set");
    // A shared change: common's WIP: draft comes with the consumer MR whose
    // swl.toml names it.
    let c1 = t.mr(COMMON, 1, "common.txt", "common 1");
    t.f.api.set_pr(COMMON, 1, "draft", "sl-1", &c1, None);
    t.f.api.set_pr_title(COMMON, 1, "WIP: change 1");
    t.shared_mr(SL, 2, 1, "two.txt");
    // Changes alone: nixos-config's, its CI pending; common's, green.
    t.mr(NC, 1, "nc.txt", "nixos-config 1");
    let c8 = t.mr(COMMON, 8, "eight.txt", "common 8");
    t.f.api.set_status(COMMON, &c8, "success");
    // Left out: its own CI red; a draft without a WIP: title; into another
    // branch; its workspace waits for a publish; obsolete, for anyone to
    // close; swl's own train and bump MRs.
    let red = t.mr(SL, 3, "three.txt", "three");
    t.f.api.set_status(SL, &red, "failure");
    let draft = t.mr(SL, 4, "four.txt", "four");
    t.f.api.set_pr(SL, 4, "draft", "sl-4", &draft, None);
    t.f.api.set_pr_title(SL, 4, "change 4");
    t.mr(SL, 5, "five.txt", "five");
    t.set_base(SL, 5, "next");
    t.mr(SL, 6, "six.txt", "six");
    let ws = t.start(6);
    fs::write(ws.join(SL).join("six.txt"), "six, unpublished").unwrap();
    t.f.git(&ws.join(SL), &["commit", "-qam", "unpublished"]);
    t.mr(SL, 7, "seven.txt", "seven");
    t.f.commit_file_on_forge(SL, "master", "other.txt", "other");
    t.f.commit_file_on_forge(SL, "master", "seven.txt", "seven");
    let train =
        t.f.commit_file_on_forge(SL, "swl-train/swan-lake", "train.txt", "a train");
    t.open(SL, 9, "swl-train/swan-lake", &train);
    let bump =
        t.f.commit_file_on_forge(NC, "swl-bump-common", "bump.txt", "a bump");
    t.open(NC, 2, "swl-bump-common", &bump);

    // --dry-run: the set, and what is left out with why; nothing queued.
    let out = t.queue(&["--all", "--dry-run"]);
    let said = stdout(&out);
    let lines = squeezed(&said);
    let has = |line: &str| lines.iter().any(|l| l.starts_with(line));
    for line in [
        "swl land: --all: 3 changes are ready:",
        "nixos-config#1 CI pending",
        "swan-lake#2 (with swan-lake-common#1) ",
        "swan-lake-common#8 CI green",
        "swl land: --all: 7 left out:",
        "nixos-config#2 swl's own: the MR of swl bump",
        "swan-lake#3 swan-lake#3: its own CI is failing (failure)",
        "swan-lake#4 swan-lake#4 is a draft without a WIP: title: mark it ready",
        "swan-lake#5 swan-lake#5 merges into next, not master",
        "swan-lake#6 its workspace sl-6 waits for a publish (swan-lake: swl publish swan-lake)",
        "swan-lake#7 waits for anyone: close swan-lake#7",
        "swan-lake#9 swl's own: the lander's train MR",
        "swl land: --dry-run: nothing was queued",
    ] {
        assert!(has(line), "{line:?} in\n{said}");
    }
    // Common's #1 is no change of its own: it comes with swan-lake#2.
    assert!(
        !lines.iter().any(|l| l.starts_with("swan-lake-common#1")),
        "{said}"
    );
    assert!(t.lander_queue().is_null(), "{}", t.lander_queue());

    // Without a terminal to ask on, and without --yes: refused.
    let out = t.queue(&["--all"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(
        text(&out).contains(
            "--all asks before it queues, and there is no terminal to ask on: give --yes"
        ),
        "{}",
        text(&out)
    );
    assert!(t.lander_queue().is_null(), "{}", t.lander_queue());

    // --yes: what is ready is queued, common's change first; none other.
    let said = stdout(&t.queue(&["--all", "--yes"]));
    for n in ["swan-lake-common#8", "swan-lake#2", "nixos-config#1"] {
        assert!(said.contains(&format!("swl land: {n}: queued\n")), "{said}");
    }
    let names: Vec<String> = t.lander_queue()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        ["swan-lake-common#8", "swan-lake#2", "nixos-config#1"]
    );
}

#[test]
fn land_all_follow_queues_lands_and_the_lander_moves_the_views_warning_of_a_dirty_one() {
    let t = Trains::new("all-views");
    let view = t.f.add_view(SL);
    // A view with uncommitted changes is skipped: a warning only.
    let dirty = t.f.add_view(COMMON);
    fs::write(dirty.join("value.txt"), "edited").unwrap();
    let before = t.f.git(&view, &["rev-parse", "HEAD"]);
    let one = t.mr(SL, 1, "one.txt", "one");
    t.f.api.set_status(SL, &one, "success");
    let follow = t.f.swl_spawn(
        &t.f.root,
        &["land", "--all", "--yes", "-f"],
        &[("SWL_FJ_KEYS", &t.keys)],
    );
    let train = t.wait_for_train(&["swan-lake#1"]);
    t.set_ci(&train, "success");
    let out = follow.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code(), Some(0), "{}{}", text(&out), t.log());
    let master = t.rev(SL, "master");
    assert_eq!(master, Trains::head(&train, SL));
    // The view is at master without swl views; the dirty one as it was.
    assert_eq!(t.f.git(&view, &["rev-parse", "HEAD"]), master);
    assert_eq!(
        fs::read_to_string(dirty.join("value.txt")).unwrap(),
        "edited"
    );
    let moved = format!(
        "[views] swl land: views: swan-lake: fast-forwarded {} from {} to {} (origin/master)",
        view.display(),
        short(&before),
        short(&master)
    );
    let skipped = format!(
        "[views] swl land: views: warning: swan-lake-common: skipped {}: it has uncommitted \
         changes",
        dirty.display()
    );
    for line in [
        "swl land: --all: 1 change is ready:",
        "swl land: swan-lake#1: queued",
        &moved,
        &skipped,
    ] {
        assert!(said.contains(line), "{line:?} in\n{said}");
    }
    // In the lander's log too; the entry landed all the same.
    let log = t.log();
    assert!(log.contains(&moved) && log.contains(&skipped), "{log}");
    assert_eq!(t.f.api.pr_state(SL, 1), "merged");
    let finished = t.lander_queue()["finished"].clone();
    assert!(
        finished
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "swan-lake#1" && f["outcome"] == "landed"),
        "{finished}"
    );
}

/// Swan-lake with common as `common`, as the pin policy wants it beside an
/// experiment input, and the experiment input `common-next` at common's
/// branch `next`.
const EXPERIMENT_FLAKE: &str = r#"{
  inputs.common.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
  inputs.common-next.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=next";
  outputs = { self, common, ... }: {
    value = builtins.readFile ./value.txt + "+" + common.value;
  };
}
"#;

/// The commit subject of `rev` in `repo` on the forge.
fn subject(t: &Trains, repo: &str, rev: &str) -> String {
    t.f.git(&t.forge(repo), &["log", "-1", "--format=%s", rev])
}

#[test]
fn a_train_levels_a_running_experiment_relocks_its_input_and_pushes_its_branch_on_green() {
    let t = Trains::with_nixos_config("train-experiment");
    // swan-lake runs common's branch `next` (e1, off master) as common-next.
    let e1 = t.f.lock_common_next_with(EXPERIMENT_FLAKE);
    let sl_master = t.rev(SL, "master");
    let nc_master = t.rev(NC, "master");
    assert_eq!(t.locked(SL, &sl_master, "common-next"), e1);
    let c1 = t.mr(COMMON, 1, "common.txt", "common 1");
    t.shared_mr_as(SL, 2, 1, "two.txt", "common");
    stdout(&t.queue(&["swan-lake#2"]));
    let train = t.wait_for_train(&["swan-lake#2"]);
    let common_head = train["common_head"].as_str().unwrap().to_string();
    assert_eq!(t.rev(COMMON, &format!("{common_head}^2")), c1);
    // The experiment's leg: common's head merged into next, pushed as
    // swl-train-next/next; next itself stays until the train lands.
    let exp = &train["experiments"][0];
    assert_eq!(
        (&exp["branch"], &exp["base"], &exp["level_with"]),
        (
            &"next".into(),
            &e1.clone().into(),
            &common_head.clone().into()
        ),
        "{train}"
    );
    let levelled = exp["head"].as_str().unwrap().to_string();
    assert_eq!(t.rev(COMMON, &format!("{levelled}^1")), e1);
    assert_eq!(t.rev(COMMON, &format!("{levelled}^2")), common_head);
    assert_eq!(
        subject(&t, COMMON, &levelled),
        format!("Merge master ({}) into next", short(&common_head))
    );
    assert_eq!(t.rev(COMMON, "refs/heads/swl-train-next/next"), levelled);
    assert_eq!(t.rev(COMMON, "next"), e1);
    // swan-lake's closing commit relocks common to common's head and
    // common-next to the experiment's; nixos-config runs no experiment.
    let sl_head = Trains::head(&train, SL);
    assert_eq!(
        t.first_parents(SL, &format!("{sl_master}..{sl_head}")),
        [
            format!(
                "swl: train 1: relock common to {}, common-next to {}; remove swl.toml",
                short(&common_head),
                short(&levelled)
            ),
            "Merge swan-lake#2: change 2".to_string()
        ]
    );
    assert_eq!(t.locked(SL, &sl_head, "common"), common_head);
    assert_eq!(t.locked(SL, &sl_head, "common-next"), levelled);
    let nc_head = Trains::head(&train, NC);
    assert_eq!(
        t.first_parents(NC, &format!("{nc_master}..{nc_head}")),
        [format!(
            "swl: train 1: relock lib to {}",
            short(&common_head)
        )]
    );
    // swl check takes both relocks on swan-lake's leg.
    let out = t.check_leg(SL);
    let log = stdout(&out);
    for want in [
        format!(
            "common: {} is the head of swl-train/swan-lake-common of ",
            short(&common_head)
        ),
        format!(
            "common-next: {} is the head of swl-train-next/next of ",
            short(&levelled)
        ),
        "MR checks passed".to_string(),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    // swl ls shows the experiment's leg under the train.
    let rows = queue_rows(&t);
    assert!(
        rows.iter().any(|r| r.starts_with(&format!(
            "next levelled at {}, level with {}; common-next of swan-lake; no CI gate",
            short(&levelled),
            short(&common_head)
        ))),
        "{rows:?}"
    );
    // Green in every repo's leg, with no CI at all on the experiment's head:
    // next fast-forwards to its leg with common's master.
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(COMMON, "master"), common_head);
    assert_eq!(t.rev(COMMON, "current"), common_head);
    assert_eq!(t.rev(COMMON, "next"), levelled);
    assert_eq!(t.rev(SL, "master"), sl_head);
    assert_eq!(t.locked(SL, "master", "common-next"), levelled);
    assert_eq!(t.rev(NC, "master"), nc_head);
    let log = t.log();
    assert_eq!(log.matches(" built: common at ").count(), 1, "{log}");
    assert!(
        log.contains(&format!(
            "push swan-lake-common's master and current to {}, next to {} (atomic, \
             fast-forward)",
            short(&common_head),
            short(&levelled)
        )),
        "{log}"
    );
    assert!(
        !t.f.notifications().contains("not levelled") && !t.f.notifications().contains("stopped"),
        "{}",
        t.f.notifications()
    );
    t.no_bump();
}

#[test]
fn a_train_levels_an_experiment_behind_master_without_a_common_change_and_rebuilds_when_it_moves() {
    let t = Trains::new("train-experiment-behind");
    let e1 = t.f.lock_common_next_with(EXPERIMENT_FLAKE);
    // Common moves on after the experiment branched, as a landing left it,
    // and swan-lake locks it.
    let c2 = t.f.commit_file_on_forge(COMMON, "master", "c2.txt", "c2");
    t.f.git(&t.forge(COMMON), &["update-ref", "refs/heads/current", &c2]);
    let seed = t.f.clone_elsewhere(SL, "relock-seed");
    stdout(&t.f.nix(&seed, &["flake", "update", "common"]));
    t.f.git(&seed, &["commit", "-qam", "relock common"]);
    t.f.git(&seed, &["push", "-q", "origin", "HEAD:master"]);
    fs::remove_dir_all(&seed).unwrap();
    let sl_master = t.rev(SL, "master");
    t.mr(SL, 1, "one.txt", "one");
    stdout(&t.queue(&["swan-lake#1"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    assert_eq!(train["common_head"], c2.as_str());
    assert_eq!(Trains::leg(&train, COMMON)["ci"], "nothing-to-test");
    let exp = &train["experiments"][0];
    assert_eq!(exp["base"], e1.as_str(), "{train}");
    let levelled = exp["head"].as_str().unwrap().to_string();
    assert_eq!(t.rev(COMMON, &format!("{levelled}^2")), c2);
    // swan-lake's leg relocks common-next alone: common is at master already.
    let sl_head = Trains::head(&train, SL);
    assert_eq!(
        t.first_parents(SL, &format!("{sl_master}..{sl_head}")),
        [
            format!("swl: train 1: relock common-next to {}", short(&levelled)),
            "Merge swan-lake#1: change 1".to_string()
        ]
    );
    // A commit pushed to next meanwhile: the train is built again, the
    // experiment levelled from its new tip, swan-lake relocked to that.
    let e2 = t.f.commit_file_on_forge(COMMON, "next", "exp.txt", "e2");
    t.wait_until("the rebuild on next's new tip", || {
        t.train()["experiments"][0]["base"] == e2.as_str()
    });
    let train = t.wait_for_train(&["swan-lake#1"]);
    assert_eq!(train["builds"], 2);
    let levelled = train["experiments"][0]["head"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(t.rev(COMMON, &format!("{levelled}^1")), e2);
    let sl_head = Trains::head(&train, SL);
    assert_eq!(t.locked(SL, &sl_head, "common-next"), levelled);
    assert!(
        t.log()
            .contains("experiment next of swan-lake-common moved to "),
        "{}",
        t.log()
    );
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(COMMON, "master"), c2);
    assert_eq!(t.rev(COMMON, "next"), levelled);
    assert_eq!(t.rev(SL, "master"), sl_head);
    // Level now: the next train has no leg of it.
    t.mr(SL, 3, "three.txt", "three");
    stdout(&t.queue(&["swan-lake#3"]));
    let train = t.wait_for_train(&["swan-lake#3"]);
    assert!(train["experiments"].is_null(), "{train}");
    let leg = Trains::leg(&train, SL);
    assert!(
        leg["relock"].is_null() && leg["relock_next"].is_null(),
        "{train}"
    );
}

#[test]
fn a_conflicting_experiment_is_left_out_with_a_notification_and_the_train_lands() {
    let t = Trains::new("train-experiment-conflict");
    // next changes value.txt, and so does common's MR.
    let e1 = t.f.lock_common_next_with(EXPERIMENT_FLAKE);
    let sl_master = t.rev(SL, "master");
    t.mr(COMMON, 1, "value.txt", "common 1");
    t.shared_mr_as(SL, 2, 1, "two.txt", "common");
    stdout(&t.queue(&["swan-lake#2"]));
    let train = t.wait_for_train(&["swan-lake#2"]);
    let common_head = train["common_head"].as_str().unwrap().to_string();
    assert!(train["experiments"].is_null(), "{train}");
    let left = &train["left_out"][0];
    assert_eq!(left["branch"], "next", "{train}");
    let reason = left["reason"].as_str().unwrap();
    assert_eq!(
        reason,
        format!(
            "merging common's head {} into next at {} conflicts in value.txt, beside \
             flake.lock; it stays as it is, and so do the consumers' inputs of it: once train 1 \
             has landed, merge master into next by hand and push it, then swl bump",
            short(&common_head),
            short(&e1)
        )
    );
    assert_eq!(
        git_in(
            &t.forge(COMMON),
            &[
                "rev-parse",
                "--verify",
                "-q",
                "refs/heads/swl-train-next/next"
            ]
        ),
        None
    );
    // swan-lake relocks common alone; common-next stays at e1.
    let sl_head = Trains::head(&train, SL);
    assert_eq!(
        t.first_parents(SL, &format!("{sl_master}..{sl_head}")),
        [
            format!(
                "swl: train 1: relock common to {}; remove swl.toml",
                short(&common_head)
            ),
            "Merge swan-lake#2: change 2".to_string()
        ]
    );
    assert_eq!(t.locked(SL, &sl_head, "common-next"), e1);
    // The owner is told once.
    let told = format!("swl land: train 1: experiment next not levelled | {reason}\n");
    t.wait_until("the notification", || t.f.notifications().contains(&told));
    let rows = queue_rows(&t);
    assert!(
        rows.iter()
            .any(|r| r.starts_with("next not levelled merging common's head ")),
        "{rows:?}"
    );
    // The train lands; next and swan-lake's common-next are as they were.
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(COMMON, "master"), common_head);
    assert_eq!(t.rev(COMMON, "next"), e1);
    assert_eq!(t.rev(SL, "master"), sl_head);
    assert_eq!(t.locked(SL, "master", "common-next"), e1);
    assert_eq!(t.f.notifications().matches(&told).count(), 1);
    t.no_bump();
}

const ZW: &str = "zwanenzang";

/// The rev that common's `flake.lock` at `rev` locks zwanenzang at.
fn locked_zw(t: &Trains, rev: &str) -> String {
    t.locked(COMMON, rev, ZW)
}

/// The line number in `log` of the first line with `needle`.
fn line_of(log: &str, needle: &str) -> usize {
    log.lines()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no {needle:?} in\n{log}"))
}

#[test]
fn a_zwanenzang_mr_lands_alone_with_common_relocking_it_and_every_consumer_relocking_common() {
    let t = Trains::with_nixos_config("train-zw-alone");
    let zw_master = t.rev(ZW, "master");
    let common_master = t.rev(COMMON, "master");
    let z1 = t.mr(ZW, 1, "zw.txt", "zw 1");
    stdout(&t.queue(&["zwanenzang#1"]));
    let train = t.wait_for_train(&["zwanenzang#1"]);
    // Zwanenzang's leg is its MR, current with master: its own CI. Its
    // head is pushed all the same, for common's relock to it.
    let zw = Trains::leg(&train, ZW);
    assert_eq!(zw["rider_ci"], true, "{train}");
    let zw_head = Trains::head(&train, ZW);
    assert_eq!(t.rev(ZW, &format!("{zw_head}^2")), z1);
    assert_eq!(t.branch_head(ZW).as_deref(), Some(zw_head.as_str()));
    // Common's leg: its closing commit relocks zwanenzang to that head.
    let common_head = train["common_head"].as_str().unwrap().to_string();
    assert_eq!(
        Trains::leg(&train, COMMON)["relock_provider"],
        zw_head.as_str()
    );
    assert_eq!(
        t.first_parents(COMMON, &format!("{common_master}..{common_head}")),
        [format!(
            "swl: train 1: relock zwanenzang to {}",
            short(&zw_head)
        )]
    );
    assert_eq!(locked_zw(&t, &common_head), zw_head);
    let out = t.check_leg(COMMON);
    let log = stdout(&out);
    assert!(
        log.contains(&format!(
            "zwanenzang: {} is the head of swl-train/zwanenzang of ",
            short(&zw_head)
        )),
        "{log}"
    );
    // Each consumer relocks common to common's head.
    for repo in [SL, NC] {
        assert_eq!(t.locked_lib(repo, &Trains::head(&train, repo)), common_head);
    }
    t.set_ci(&train, "success");
    t.follow(0);
    // Zwanenzang's master lands first, then common's, then the consumers'.
    assert_eq!(t.rev(ZW, "master"), zw_head);
    assert_eq!(
        t.first_parents(ZW, &format!("{zw_master}..master")),
        ["Merge zwanenzang#1: change 1"]
    );
    assert_eq!(t.rev(COMMON, "master"), common_head);
    assert_eq!(t.rev(COMMON, "current"), common_head);
    assert_eq!(locked_zw(&t, "master"), zw_head);
    for repo in [SL, NC] {
        assert_eq!(t.locked_lib(repo, "master"), common_head);
    }
    assert_eq!(t.f.api.pr_state(ZW, 1), "merged");
    let log = t.log();
    assert!(
        line_of(&log, "push zwanenzang's master") < line_of(&log, "push swan-lake-common's"),
        "{log}"
    );
    t.no_bump();
}

#[test]
fn a_zwanenzang_mr_named_by_commons_swl_toml_lands_with_it_and_its_consumer_in_one_train() {
    let t = Trains::new("train-zw-shared");
    let z1 = t.mr(ZW, 1, "zw.txt", "zw 1");
    // Common's MR names zwanenzang's in its own swl.toml, as swl publish
    // writes it; swan-lake's names common's.
    t.f.commit_file_on_forge(COMMON, "sl-1", "common.txt", "common 1");
    let c1 = t.f.commit_file_on_forge(
        COMMON,
        "sl-1",
        "swl.toml",
        "[inputs.zwanenzang]\nrepo = \"zwanenzang\"\nmr = 1\n",
    );
    t.open(COMMON, 1, "sl-1", &c1);
    t.shared_mr(SL, 2, 1, "two.txt");
    // Queued with zwanenzang's MR too: one change, which boards whole.
    stdout(&t.queue(&["swan-lake#2", "zwanenzang#1"]));
    let train = t.wait_for_train(&["swan-lake#2", "zwanenzang#1"]);
    assert_eq!(train["changes"].as_array().unwrap().len(), 1, "{train}");
    let riders = |repo: &str| {
        Trains::leg(&train, repo)["riders"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!((riders(ZW), riders(COMMON), riders(SL)), (1, 1, 1));
    let zw_head = Trains::head(&train, ZW);
    assert_eq!(t.rev(ZW, &format!("{zw_head}^2")), z1);
    let common_head = train["common_head"].as_str().unwrap().to_string();
    let relock = format!(
        "swl: train 1: relock zwanenzang to {}; remove swl.toml",
        short(&zw_head)
    );
    assert_eq!(t.first_parents(COMMON, &common_head)[0], relock);
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(ZW, "master"), zw_head);
    assert_eq!(t.rev(COMMON, "master"), common_head);
    assert_eq!(locked_zw(&t, "master"), zw_head);
    assert_eq!(
        git_in(&t.forge(COMMON), &["cat-file", "-e", "master:swl.toml"]),
        None
    );
    assert_eq!(t.locked_lib(SL, "master"), common_head);
    for (repo, n) in [(ZW, 1), (COMMON, 1), (SL, 2)] {
        assert_eq!(t.f.api.pr_state(repo, n), "merged", "{repo}#{n}");
    }
    t.no_bump();
}

#[test]
fn a_consumer_mr_naming_common_zwanenzang_is_refused_pointing_to_commons_swl_toml() {
    let t = Trains::new("train-zw-nested");
    t.mr(ZW, 1, "zw.txt", "zw 1");
    t.mr(COMMON, 1, "common.txt", "common 1");
    let branch = "sl-2";
    t.f.commit_file_on_forge(SL, branch, "two.txt", "two");
    let head = t.f.commit_file_on_forge(
        SL,
        branch,
        "swl.toml",
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n\n\
         [inputs.\"lib/zwanenzang\"]\nrepo = \"zwanenzang\"\nmr = 1\n",
    );
    t.open(SL, 2, branch, &head);
    let out = t.queue(&["swan-lake#2"]);
    failed(
        &out,
        2,
        "swan-lake#2: swl.toml names lib/zwanenzang = zwanenzang#1, a nested entry: name it in \
         the swl.toml of swan-lake-common#1 instead, as zwanenzang (swl publish writes it there \
         from a workspace with both checkouts); nothing was landed",
    );
    assert!(t.lander_queue().is_null());
    // --all leaves it out, saying so.
    let out = stdout(&t.queue(&["--all", "--dry-run"]));
    let row = out
        .lines()
        .find(|l| l.trim_start().starts_with("swan-lake#2"))
        .unwrap_or_else(|| panic!("{out}"));
    assert!(row.contains("a nested entry: name it in"), "{out}");
}

#[test]
fn zwanenzangs_master_lands_before_commons_so_a_stop_between_leaves_no_rev_only_on_its_leg() {
    let t = Trains::new("train-zw-first");
    let common_master = t.rev(COMMON, "master");
    t.mr(ZW, 1, "zw.txt", "zw 1");
    // The forge refuses common's master.
    t.f.hook(
        COMMON,
        "update",
        "#!/bin/sh\n[ \"$1\" = refs/heads/master ] && { echo 'master is protected'; exit 1; }\nexit 0\n",
    );
    stdout(&t.queue(&["zwanenzang#1"]));
    let train = t.wait_for_train(&["zwanenzang#1"]);
    let zw_head = Trains::head(&train, ZW);
    t.set_ci(&train, "success");
    t.wait_until("parked", || {
        t.state("zwanenzang#1").as_deref() == Some("stopped")
    });
    assert!(
        t.reason("zwanenzang#1")
            .starts_with("pushing common's master at train 1 was refused ("),
        "{}",
        t.reason("zwanenzang#1")
    );
    // Zwanenzang's master has the head that common's leg locks; common
    // locks nothing new.
    assert_eq!(t.rev(ZW, "master"), zw_head);
    assert_eq!(t.rev(COMMON, "master"), common_master);
    // Allowed and queued again: the next train lands it, common relocked
    // to zwanenzang's master, the MR marked merged.
    t.f.hook_opt(COMMON, "update", None);
    stdout(&t.queue(&["zwanenzang#1"]));
    let train = t.wait_for_train(&["zwanenzang#1"]);
    assert_eq!(Trains::leg(&train, ZW)["ci"], "nothing-to-test");
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(locked_zw(&t, "master"), zw_head);
    assert_eq!(t.f.api.pr_state(ZW, 1), "merged");
}

#[test]
fn commons_leg_waits_for_zwanenzangs_mirror_to_have_its_legs_head() {
    let t = Trains::new("train-zw-mirror");
    // Common declares zwanenzang from a mirror, as from GitHub, which has
    // what the forge has only once synced.
    let mirror = t.f.root.join("mirror/binarin/zwanenzang");
    t.f.git(
        &t.f.root,
        &[
            "clone",
            "-q",
            "--bare",
            &t.forge(ZW).display().to_string(),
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
    let seed = t.f.clone_elsewhere(COMMON, "zw-mirror-seed");
    let flake = fs::read_to_string(seed.join("flake.nix")).unwrap();
    let forge_zw = t.forge(ZW).display().to_string();
    fs::write(
        seed.join("flake.nix"),
        flake.replace(&forge_zw, &mirror.display().to_string()),
    )
    .unwrap();
    stdout(&t.f.nix(&seed, &["flake", "lock"]));
    t.f.git(&seed, &["commit", "-qam", "zwanenzang from the mirror"]);
    t.f.git(
        &seed,
        &["push", "-q", "origin", "HEAD:master", "HEAD:current"],
    );
    fs::remove_dir_all(&seed).unwrap();
    t.mr(ZW, 1, "zw.txt", "zw 1");
    stdout(&t.queue(&["zwanenzang#1"]));
    t.wait_until("the wait for zwanenzang's mirror", || {
        t.train()["message"].as_str().is_some_and(|m| {
            m.starts_with("waits for ")
                && m.contains("/mirror/binarin/zwanenzang to have ")
                && m.ends_with(" on swl-train/zwanenzang")
        })
    });
    let train = t.train();
    assert_eq!(Trains::leg(&train, COMMON)["ci"], "unbuilt", "{train}");
    assert_eq!(Trains::leg(&train, SL), serde_json::Value::Null, "{train}");
    let zw_head = Trains::head(&train, ZW);
    assert_eq!(t.branch_head(ZW).as_deref(), Some(zw_head.as_str()));
    t.f.git(
        &mirror,
        &["fetch", "-q", &forge_zw, "+refs/heads/*:refs/heads/*"],
    );
    let train = t.wait_for_train(&["zwanenzang#1"]);
    assert_eq!(Trains::head(&train, ZW), zw_head);
    let common_head = train["common_head"].as_str().unwrap().to_string();
    assert_eq!(locked_zw(&t, &common_head), zw_head);
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(t.rev(ZW, "master"), zw_head);
    assert_eq!(locked_zw(&t, "master"), zw_head);
    assert_eq!(t.locked_lib(SL, "master"), common_head);
}

#[test]
fn zwanenzangs_master_merged_by_hand_reaches_the_consumers_with_the_next_train() {
    let t = Trains::new("train-zw-by-hand");
    let z2 = t.f.commit_on_forge(ZW, "master", "z2");
    t.mr(SL, 1, "one.txt", "one");
    stdout(&t.queue(&["swan-lake#1"]));
    let train = t.wait_for_train(&["swan-lake#1"]);
    // Zwanenzang's leg is its master, nothing to test; common's closing
    // commit relocks to it, and swan-lake relocks common.
    let zw = Trains::leg(&train, ZW);
    assert_eq!(
        (&zw["ci"], &zw["head"]),
        (&"nothing-to-test".into(), &z2.as_str().into())
    );
    let common_head = train["common_head"].as_str().unwrap().to_string();
    assert_eq!(locked_zw(&t, &common_head), z2);
    t.set_ci(&train, "success");
    t.follow(0);
    assert_eq!(locked_zw(&t, "master"), z2);
    assert_eq!(t.locked_lib(SL, "master"), common_head);
    assert_eq!(t.f.api.pr_state(SL, 1), "merged");
}
