//! The lander's merge trains on a disposable forge, with a real lander:
//! swan-lake's MRs without `swl.toml` entries, queued with `swl land`,
//! land together through `swl-train/swan-lake` and its draft MR, as merge
//! commits on master; those left out of a train (red, draft, unpublished,
//! conflicting) and red trains are parked and notified; a train is built
//! again when master moves under it.

mod support;

use std::{fs, path::PathBuf, process::Output};

use support::{Forge, git_in, stdout, text};

const REPO: &str = "swan-lake";
const TRAIN: &str = "swl-train/swan-lake";

struct Trains {
    f: Forge,
    keys: String,
}

impl Trains {
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        f.follow_pull_refs(REPO);
        let keys = f.login().display().to_string();
        fs::create_dir_all(f.root.join("work")).unwrap();
        Self { f, keys }
    }

    fn forge(&self) -> PathBuf {
        self.f.forge_repo(REPO)
    }

    /// swan-lake's MR `n`, `change <n>`: the branch `sl-<n>` off master,
    /// whose one commit writes `text` to `file`. Returns its head.
    fn mr(&self, n: u64, file: &str, text: &str) -> String {
        let branch = format!("sl-{n}");
        let head = self.f.commit_file_on_forge(REPO, &branch, file, text);
        let pull = format!("refs/pull/{n}/head");
        self.f.git(&self.forge(), &["update-ref", &pull, &head]);
        self.f.api.set_pr(REPO, n, "open", &branch, &head, None);
        self.f.api.set_pr_title(REPO, n, &format!("change {n}"));
        head
    }

    /// `swl start swan-lake#<n>`: the MR's workspace, `work/sl-<n>`.
    fn start(&self, n: u64) -> PathBuf {
        let from = format!("{REPO}#{n}");
        let work = self.f.root.join("work");
        stdout(
            &self
                .f
                .swl_env(&work, &["start", &from], &[("SWL_FJ_KEYS", &self.keys)]),
        );
        let ws = work.join(format!("sl-{n}"));
        assert!(ws.join(REPO).is_dir(), "{}", ws.display());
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

    /// The train of swan-lake in the lander's queue.
    fn train(&self) -> serde_json::Value {
        self.lander_queue()["trains"][REPO].clone()
    }

    /// The head of `swl-train/swan-lake` on the forge, once pushed.
    fn train_head(&self) -> Option<String> {
        git_in(
            &self.forge(),
            &[
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{TRAIN}"),
            ],
        )
    }

    fn rev(&self, rev: &str) -> String {
        self.f.git(&self.forge(), &["rev-parse", rev])
    }

    /// The subjects of `range`'s first-parent log on the forge.
    fn first_parents(&self, range: &str) -> Vec<String> {
        self.f
            .git(
                &self.forge(),
                &["log", "--first-parent", "--format=%s", range],
            )
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// MR `n` of swan-lake as the fake forge has it.
    fn pr(&self, n: u64) -> serde_json::Value {
        let path = format!("/api/v1/repos/binarin/{REPO}/pulls/{n}");
        let body = self.f.api.responses.lock().unwrap()[&path].clone();
        serde_json::from_str(&body).unwrap()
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

    /// Waits until the train's head is pushed with `riders`; its head.
    fn wait_for_train(&self, riders: &[&str]) -> String {
        self.wait_until("the train", || {
            let train = self.train();
            let names: Vec<&str> = train["riders"]
                .as_array()
                .map(|rs| rs.iter().filter_map(|r| r["name"].as_str()).collect())
                .unwrap_or_default();
            names == riders
                && self.train_head().as_deref() == train["head"].as_str()
                && riders
                    .iter()
                    .all(|r| self.state(r).as_deref() == Some("in-train"))
        });
        self.train()["head"].as_str().unwrap().to_string()
    }

    /// `swl land --watch` until the queue has no work: its output.
    fn watch(&self, code: i32) -> String {
        let out = self.queue(&["--watch"]);
        assert_eq!(
            out.status.code(),
            Some(code),
            "{}{}",
            text(&out),
            self.log()
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

#[test]
fn a_train_of_two_mrs_lands_with_one_ci_round_as_merge_commits_on_master() {
    let t = Trains::new("train-two");
    let master = t.rev("master");
    let one = t.mr(1, "one.txt", "one");
    let two = t.mr(2, "two.txt", "two");
    t.f.api.set_status(REPO, &one, "success");
    // #1 has a workspace, which goes once it has landed.
    let ws = t.start(1);
    let said = stdout(&t.queue(&["swan-lake#1", "swan-lake#2"]));
    assert!(
        said.starts_with("swl land: swan-lake#1: queued\n"),
        "{said}"
    );
    let head = t.wait_for_train(&["swan-lake#1", "swan-lake#2"]);
    // Master, then a merge of each MR in queue order; the MRs as they are.
    assert_eq!(
        t.first_parents(&format!("{master}..{head}")),
        ["Merge swan-lake#2: change 2", "Merge swan-lake#1: change 1"]
    );
    assert_eq!(t.rev(&format!("{head}^2")), two);
    assert_eq!(t.rev(&format!("{head}^1^2")), one);
    assert_eq!(t.rev(&format!("{head}^1^1")), master);
    assert_eq!(t.rev("refs/heads/sl-1"), one);
    // Its draft MR lists them.
    let mr = t.train()["mr"].as_u64().unwrap();
    let pr = t.pr(mr);
    assert_eq!(pr["title"], "WIP: swl: train swan-lake");
    assert_eq!(pr["head"]["ref"], TRAIN);
    let body = pr["body"].as_str().unwrap();
    assert!(
        body.contains("- [swan-lake#1](") && body.contains("): change 2\n"),
        "{body}"
    );
    // swl ls shows the train, named by its MR, and its MRs in it.
    let ls = stdout(&t.f.swl(&t.f.root, &["ls", "--local"]));
    let rows: Vec<String> = ls
        .split_once("the lander's queue:\n")
        .unwrap()
        .1
        .lines()
        .map(|l| l.split_whitespace().take(4).collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(
        rows,
        [
            "swan-lake#1 swan-lake in train",
            "swan-lake#2 swan-lake in train",
            format!("swan-lake#{mr} swan-lake waits: nobody").as_str()
        ],
        "{ls}"
    );
    // Green: master fast-forwards to the train, each MR is merged.
    t.f.api.set_status(REPO, &head, "success");
    let watched = t.watch(0);
    assert!(watched.contains("swan-lake#1"), "{watched}");
    assert_eq!(t.rev("master"), head);
    assert_eq!(
        t.first_parents(&format!("{master}..master")),
        ["Merge swan-lake#2: change 2", "Merge swan-lake#1: change 1"]
    );
    for n in [1, 2] {
        assert_eq!(t.f.api.pr_state(REPO, n), "merged");
        let branch = format!("refs/heads/sl-{n}");
        assert_eq!(
            git_in(&t.forge(), &["rev-parse", "--verify", "-q", &branch]),
            None
        );
    }
    assert_eq!(t.pr(mr)["state"], "open", "the train MR stays open");
    assert!(!ws.exists(), "the landed MR's clean workspace is removed");
    // One CI round: built once.
    let log = t.log();
    assert_eq!(log.matches(" built on master at ").count(), 1, "{log}");
    assert!(
        log.contains("[swan-lake#2] swl land: swan-lake#2: landed with train 1 of swan-lake"),
        "{log}"
    );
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

#[test]
fn a_train_leaves_out_red_drafts_and_unpublished_mrs_but_takes_one_whose_ci_is_pending() {
    let t = Trains::new("train-left-out");
    let red = t.mr(1, "one.txt", "one");
    t.f.api.set_status(REPO, &red, "failure");
    let draft = t.mr(2, "two.txt", "two");
    t.f.api.set_pr(REPO, 2, "draft", "sl-2", &draft, None);
    t.mr(3, "three.txt", "three");
    let ws = t.start(3);
    fs::write(ws.join(REPO).join("three.txt"), "three, unpublished").unwrap();
    t.f.git(&ws.join(REPO), &["commit", "-qam", "unpublished"]);
    let pending = t.mr(4, "four.txt", "four");
    t.f.api.set_status(REPO, &pending, "pending");
    stdout(&t.queue(&["swan-lake#1", "swan-lake#2", "swan-lake#3", "swan-lake#4"]));
    let head = t.wait_for_train(&["swan-lake#4"]);
    for n in 1..=3 {
        assert_eq!(t.state(&format!("{REPO}#{n}")).as_deref(), Some("stopped"));
    }
    assert!(
        t.reason("swan-lake#1")
            .starts_with("its CI is failing (failure): fix it, then swl land it again"),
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
    assert_eq!(t.rev(&format!("{head}^2")), pending);
    // The train lands #4 alone; the others stay parked (exit 4: anyone).
    t.f.api.set_status(REPO, &head, "success");
    t.watch(4);
    assert_eq!(t.rev("master"), head);
    assert_eq!(t.f.api.pr_state(REPO, 4), "merged");
    assert_eq!(t.f.api.pr_state(REPO, 1), "open");
    assert!(ws.exists(), "the parked MR's workspace stays");
}

#[test]
fn a_red_train_parks_one_mr_for_anyone_and_several_for_the_owner_in_one_notification() {
    let t = Trains::new("train-red");
    // The MRs first: the forge numbers the train MR after them.
    t.mr(1, "one.txt", "one");
    t.mr(2, "two.txt", "two");
    t.mr(3, "three.txt", "three");
    stdout(&t.queue(&["swan-lake#1"]));
    let head = t.wait_for_train(&["swan-lake#1"]);
    let mr = t.train()["mr"].clone();
    t.f.api.set_status(REPO, &head, "failure");
    t.wait_until("swan-lake#1 parked", || {
        t.state("swan-lake#1").as_deref() == Some("stopped")
    });
    assert_eq!(t.entry("swan-lake#1").unwrap()["state"]["waits"], "anyone");
    assert!(
        t.reason("swan-lake#1")
            .starts_with("train CI red (failure)"),
        "{}",
        t.reason("swan-lake#1")
    );
    t.wait_until("its notification", || {
        t.f.notifications()
            .contains("swl land: swan-lake#1 stopped (anyone) | train CI red (failure)")
    });

    // Two MRs: both parked for the owner, one notification.
    stdout(&t.queue(&["swan-lake#2", "swan-lake#3"]));
    let head = t.wait_for_train(&["swan-lake#2", "swan-lake#3"]);
    assert_eq!(t.train()["number"], 2);
    t.f.api.set_status(REPO, &head, "failure");
    t.wait_until("both parked", || {
        ["swan-lake#2", "swan-lake#3"]
            .iter()
            .all(|n| t.state(n).as_deref() == Some("stopped"))
    });
    for n in ["swan-lake#2", "swan-lake#3"] {
        assert_eq!(t.entry(n).unwrap()["state"]["waits"], "owner");
        assert!(
            t.reason(n)
                .starts_with("train CI red (failure) with swan-lake#2, swan-lake#3: "),
            "{}",
            t.reason(n)
        );
    }
    t.wait_until("the train's notification", || {
        t.f.notifications().contains(
            "swl land: train 2 of swan-lake: swan-lake#2, swan-lake#3 stopped (owner) | train \
             CI red (failure)",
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
    assert_ne!(t.rev("master"), head);
    // Queued again, they form the next train.
    stdout(&t.queue(&["swan-lake#2", "swan-lake#3"]));
    let again = t.wait_for_train(&["swan-lake#2", "swan-lake#3"]);
    assert_eq!(t.train()["number"], 3);
    assert_ne!(again, head);
    // Each train ran in the same MR, left open between them.
    assert_eq!(t.train()["mr"], mr);
    let body = t.pr(mr.as_u64().unwrap())["body"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        body.starts_with("swl's train 3 of swan-lake: master at "),
        "{body}"
    );
}

#[test]
fn an_mr_that_conflicts_as_the_train_is_assembled_is_left_out_naming_what_it_meets() {
    let t = Trains::new("train-conflict");
    let first = t.mr(1, "one.txt", "first");
    t.mr(2, "one.txt", "second");
    t.mr(3, "value.txt", "third");
    t.f.commit_on_forge(REPO, "master", "master moved");
    stdout(&t.queue(&["swan-lake#1", "swan-lake#2", "swan-lake#3"]));
    let head = t.wait_for_train(&["swan-lake#1"]);
    assert_eq!(t.rev(&format!("{head}^2")), first);
    assert!(
        t.reason("swan-lake#2")
            .starts_with("conflicts with swan-lake#1, ahead of it in the train: "),
        "{}",
        t.reason("swan-lake#2")
    );
    assert!(
        t.reason("swan-lake#3")
            .starts_with("conflicts with master: "),
        "{}",
        t.reason("swan-lake#3")
    );
    t.wait_until("the notifications", || {
        let notes = t.f.notifications();
        notes.contains("swl land: swan-lake#2 stopped (anyone) | conflicts with swan-lake#1")
            && notes.contains("swl land: swan-lake#3 stopped (anyone) | conflicts with master")
    });
    t.f.api.set_status(REPO, &head, "success");
    t.watch(4);
    assert_eq!(t.rev("master"), head);
    assert_eq!(t.f.api.pr_state(REPO, 1), "merged");
}

#[test]
fn a_train_is_built_again_on_master_moved_under_it_with_what_was_queued_meanwhile() {
    let t = Trains::new("train-moved");
    t.mr(1, "one.txt", "one");
    let two = t.mr(2, "two.txt", "two");
    stdout(&t.queue(&["swan-lake#1"]));
    let first = t.wait_for_train(&["swan-lake#1"]);
    // Queued meanwhile, it waits for the next train.
    stdout(&t.queue(&["swan-lake#2"]));
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(t.state("swan-lake#2").as_deref(), Some("queued"));
    let ls = stdout(&t.f.swl(&t.f.root, &["ls", "--local"]));
    assert!(
        ls.contains("for the train after swl-train/swan-lake's"),
        "{ls}"
    );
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
    assert_eq!(t.train_head().as_deref(), Some(first.as_str()));
    // Master moves (a push): the train is built again on it, with #2.
    let moved = t.f.commit_on_forge(REPO, "master", "pushed");
    let again = t.wait_for_train(&["swan-lake#1", "swan-lake#2"]);
    assert_ne!(again, first);
    assert_eq!(t.rev(&format!("{again}^1^1")), moved);
    assert_eq!(t.rev(&format!("{again}^2")), two);
    assert_eq!(t.train()["number"], 1);
    assert_eq!(t.train()["builds"], 2);
    let log = t.log();
    assert!(
        log.contains("master moved to ") && log.contains(": train 1 of swan-lake is built again"),
        "{log}"
    );
    // The first build's CI does not land it.
    t.f.api.set_status(REPO, &first, "success");
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(t.rev("master"), moved);
    t.f.api.set_status(REPO, &again, "success");
    t.watch(0);
    assert_eq!(t.rev("master"), again);
    assert!(
        !t.f.notifications().contains("stopped"),
        "{}",
        t.f.notifications()
    );
}

#[test]
fn a_consumer_mr_queued_with_direct_lands_on_its_own_without_a_train() {
    let t = Trains::new("train-direct");
    let one = t.mr(1, "one.txt", "one");
    t.f.api.set_status(REPO, &one, "success");
    stdout(&t.queue(&["swan-lake#1", "--direct"]));
    t.watch(0);
    assert_eq!(t.rev("master"), one, "pushed as it is, no merge commit");
    assert_eq!(t.f.api.pr_state(REPO, 1), "merged");
    assert_eq!(t.train_head(), None);
    assert!(!t.log().contains(TRAIN), "{}", t.log());
}
