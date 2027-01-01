//! `swl experiment start`, `opt-in`, `opt-out` and `abandon` on a disposable
//! forge with a fake GitHub, over reruns, the owner merging the MRs between
//! them: an experiment of common whose branch declares a GitHub fork's
//! `swan-lake-next/nixos-26.11` (its lock written by hand: nothing is
//! fetched from GitHub), run by swan-lake's `common-next`.

mod support;

use std::{fs, path::PathBuf, process::Output};

use serde_json::{Value, json};
use support::{Forge, TOKEN, failed, git_in, github::FakeGitHub, mention, stdout, text};

const COMMON: &str = "swan-lake-common";
const NIXPKGS: &str = "binarin/nixpkgs";
const CONSUMERS: [&str; 2] = ["nixos-config", "swan-lake"];

fn short(rev: &str) -> &str {
    &rev[..12]
}

/// Common at master: zwanenzang from the forge, declared with more than
/// its url (as home-manager is, its nixpkgs following common's), nixpkgs
/// from the owner's GitHub fork (`@NIXPKGS@`, its branch).
const COMMON_FLAKE: &str = r#"{
  inputs.zwanenzang = {
    url = "git+file://@FORGE@/binarin/zwanenzang@ZW@";
    inputs.nixpkgs.follows = "nixpkgs";
  };
  inputs.nixpkgs.url = "github:binarin/nixpkgs/@NIXPKGS@";
  outputs = { self, zwanenzang, ... }: {
    value = builtins.readFile ./value.txt;
    zw = zwanenzang.value;
  };
}
"#;

/// swan-lake with `common` at common's master and `common-next` at a branch
/// of its own.
const SWAN_LAKE: &str = r#"{
  inputs.common.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=master";
  # The slot for the running experiment.
  inputs.common-next.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=@NEXT@";
  outputs = { self, common, ... }: {
    value = builtins.readFile ./value.txt + "+" + common.value;
  };
}
"#;

struct T {
    f: Forge,
    gh: FakeGitHub,
    github: PathBuf,
    keys: String,
}

impl T {
    /// The forge (common, zwanenzang, swan-lake, nixos-config), and on
    /// GitHub NixOS/nixpkgs with its fork binarin/nixpkgs, whose
    /// swan-lake-current/nixos-26.05 common's master declares.
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        let github = f.root.join("github");
        let gh = FakeGitHub::start(github.clone());
        let keys = f.login().display().to_string();
        let t = Self {
            f,
            gh,
            github,
            keys,
        };
        t.repo("NixOS/nixpkgs", None);
        t.repo(NIXPKGS, Some("NixOS/nixpkgs"));
        // The mirror of common, which nixos-config declares.
        std::os::unix::fs::symlink(t.f.forge_repo(COMMON), t.path(&format!("binarin/{COMMON}")))
            .unwrap();
        t
    }

    fn path(&self, slug: &str) -> PathBuf {
        self.github.join(format!("{slug}.git"))
    }

    fn repo(&self, slug: &str, parent: Option<&str>) {
        let dir = self.path(slug);
        let d = dir.display().to_string();
        self.f
            .git(&self.f.root, &["init", "-q", "--bare", "-b", "master", &d]);
        if let Some(p) = parent {
            fs::write(
                dir.join("objects/info/alternates"),
                format!("{}\n", self.path(p).join("objects").display()),
            )
            .unwrap();
            self.gh
                .parents
                .lock()
                .unwrap()
                .insert(slug.into(), p.into());
        }
    }

    /// A new commit on `branch` of `slug`.
    fn commit(&self, slug: &str, branch: &str, msg: &str) -> String {
        let dir = self.path(slug);
        let tree = self.f.git(&dir, &["mktree"]);
        let mut args = vec!["commit-tree", &tree, "-m", msg];
        let parent = self.head(slug, branch);
        if let Some(p) = &parent {
            args.extend(["-p", p]);
        }
        let sha = self.f.git(&dir, &args);
        self.f
            .git(&dir, &["update-ref", &format!("refs/heads/{branch}"), &sha]);
        sha
    }

    fn head(&self, slug: &str, branch: &str) -> Option<String> {
        git_in(
            &self.path(slug),
            &[
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{branch}"),
            ],
        )
    }

    fn rev(&self, repo: &str, refname: &str) -> String {
        self.f
            .git(&self.f.forge_repo(repo), &["rev-parse", refname])
    }

    fn has_branch(&self, repo: &str, branch: &str) -> bool {
        git_in(
            &self.f.forge_repo(repo),
            &[
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_some()
    }

    fn show(&self, repo: &str, rev: &str, file: &str) -> String {
        self.f.git(
            &self.f.forge_repo(repo),
            &["show", &format!("{rev}:{file}")],
        )
    }

    fn lock(&self, repo: &str, rev: &str) -> Value {
        serde_json::from_str(&self.show(repo, rev, "flake.lock")).unwrap()
    }

    /// The node of the root input `input` in `repo`'s lock at `rev`.
    fn node(&self, repo: &str, rev: &str, input: &str) -> Value {
        let lock = self.lock(repo, rev);
        let key = lock["nodes"]["root"]["inputs"][input].as_str().unwrap();
        lock["nodes"][key].clone()
    }

    fn locked(&self, repo: &str, rev: &str, input: &str) -> String {
        self.node(repo, rev, input)["locked"]["rev"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn fill(&self, text: &str) -> String {
        text.replace("@FORGE@", &self.f.forge.display().to_string())
    }

    /// Commits common's flake in a clone at `branch` (a new one from master,
    /// else its head): zwanenzang at `zw` (a ref, locked by nix), nixpkgs at
    /// the fork branch `nixpkgs` locked at `rev` by hand; and `file` with
    /// `value`. Pushed; its head.
    fn common(
        &self,
        branch: &str,
        zw: Option<&str>,
        nixpkgs: &str,
        rev: &str,
        file: &str,
        value: &str,
    ) -> String {
        let dir = self.f.clone_elsewhere(COMMON, &format!("common-{branch}"));
        match self.has_branch(COMMON, branch) {
            true => self.f.git(&dir, &["checkout", "-q", branch]),
            false => self.f.git(&dir, &["checkout", "-qb", branch]),
        };
        let zw = zw.map_or(String::new(), |r| format!("?ref={r}"));
        // nix locks zwanenzang; nixpkgs is declared after, its node written
        // by hand, so that nothing is fetched from GitHub.
        let flake = self.fill(COMMON_FLAKE).replace("@ZW@", &zw);
        let without = flake
            .lines()
            .filter(|l| !l.contains("nixpkgs"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.join("flake.nix"), without + "\n").unwrap();
        stdout(&self.f.nix(&dir, &["flake", "lock"]));
        fs::write(dir.join("flake.nix"), flake.replace("@NIXPKGS@", nixpkgs)).unwrap();
        let mut lock: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("flake.lock")).unwrap()).unwrap();
        lock["nodes"]["nixpkgs"] = json!({
            "locked": { "type": "github", "owner": "binarin", "repo": "nixpkgs", "rev": rev,
                        "lastModified": 1, "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" },
            "original": { "type": "github", "owner": "binarin", "repo": "nixpkgs", "ref": nixpkgs },
        });
        lock["nodes"]["root"]["inputs"]["nixpkgs"] = "nixpkgs".into();
        let mut text = serde_json::to_string_pretty(&lock).unwrap();
        text.push('\n');
        fs::write(dir.join("flake.lock"), text).unwrap();
        fs::write(dir.join(file), value).unwrap();
        self.f.git(&dir, &["add", "-A"]);
        self.f
            .git(&dir, &["commit", "-qm", &format!("{branch}: {value}")]);
        self.f.git(
            &dir,
            &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
        );
        fs::remove_dir_all(dir).unwrap();
        self.rev(COMMON, branch)
    }

    /// swan-lake running `next` as common-next, with `sets` as its
    /// common-sets.toml.
    fn swan_lake_with(&self, next: &str, sets: &str) {
        self.swan_lake_flake(&SWAN_LAKE.replace("@NEXT@", next), sets);
    }

    /// swan-lake with the flake `flake`, locked, and `sets`.
    fn swan_lake_flake(&self, flake: &str, sets: &str) {
        let dir = self.f.clone_elsewhere("swan-lake", "declare-swan-lake");
        fs::write(dir.join("flake.nix"), self.fill(flake)).unwrap();
        fs::remove_file(dir.join("flake.lock")).unwrap();
        stdout(&self.f.nix(&dir, &["flake", "lock"]));
        fs::write(dir.join("common-sets.toml"), sets).unwrap();
        self.f.git(&dir, &["add", "-A"]);
        self.f.git(&dir, &["commit", "-qm", "run the experiment"]);
        self.f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
        fs::remove_dir_all(dir).unwrap();
    }

    /// An open MR `n` of common for `branch` at its head, its pull ref too.
    fn open_mr(&self, n: u64, branch: &str, state: &str) {
        let head = self.rev(COMMON, branch);
        self.f.git(
            &self.f.forge_repo(COMMON),
            &["update-ref", &format!("refs/pull/{n}/head"), &head],
        );
        self.f.api.set_pr(COMMON, n, state, branch, &head, None);
    }

    /// `swl experiment <args> --timeout 0 --interval 1`, with the fake
    /// GitHub, fj's login, and with `token` a GitHub token.
    fn experiment(&self, args: &[&str], token: bool) -> Output {
        let mut all = vec!["experiment"];
        all.extend(args);
        all.extend(["--timeout", "0", "--interval", "1"]);
        let git = format!("file://{}", self.github.display());
        let mut env = vec![
            ("SWL_GITHUB_API", self.gh.base()),
            ("SWL_GITHUB_GIT", git),
            ("SWL_FJ_KEYS", self.keys.clone()),
            ("SWL_ALLOW_FILE_URLS", "1".to_string()),
        ];
        if token {
            env.push(("SWL_GITHUB_TOKEN", TOKEN.to_string()));
        }
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let out = self.f.swl_env(&self.f.root, &all, &env);
        assert!(!text(&out).contains(TOKEN), "{}", text(&out));
        out
    }

    /// Every ref of the forge repos and of the fork.
    fn refs(&self) -> String {
        let mut all: Vec<String> = ["zwanenzang", COMMON, "nixos-config", "swan-lake"]
            .iter()
            .filter(|r| self.f.forge_repo(r).exists())
            .map(|r| self.f.git(&self.f.forge_repo(r), &["for-each-ref"]))
            .collect();
        all.push(self.f.git(&self.path(NIXPKGS), &["for-each-ref"]));
        all.join("\n")
    }

    /// `swl check --event mr` on `repo`'s `branch`: its log.
    fn check(&self, repo: &str, branch: &str) -> String {
        let dir = self.f.clone_elsewhere(repo, &format!("check-{repo}"));
        self.f.git(&dir, &["checkout", "-q", branch]);
        let out = self.f.swl_env(
            &dir,
            &["check", "--event", "mr", "--base", "origin/master"],
            &[("SWL_ALLOW_FILE_URLS", "1")],
        );
        let log = stdout(&out);
        fs::remove_dir_all(dir).unwrap();
        log
    }
}

/// swan-lake's machines before any experiment.
const IDLE_SETS: &str = "# The common set of every machine.\n\
                         alpha = \"common\"\n\
                         beta = \"common\" # the first to try one\n\
                         gamma = \"common\"\n";

const START: &str = "swl-experiment-start-common-next";
const OPT_IN: &str = "swl-experiment-opt-in-common-next";
const OPT_OUT: &str = "swl-experiment-opt-out-common-next";
const ABANDON: &str = "swl-experiment-abandon-common-next";

#[test]
fn start_opt_in_opt_out_and_abandon_over_reruns() {
    let t = T::new("experiment-start");
    let branch = "experiment/exp";
    let next = "swan-lake-next/nixos-26.11";
    let u05 = t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05");
    t.f.git(
        &t.path(NIXPKGS),
        &[
            "update-ref",
            "refs/heads/swan-lake-current/nixos-26.05",
            &u05,
        ],
    );
    let c1 = t.common(
        "master",
        None,
        "swan-lake-current/nixos-26.05",
        &u05,
        "value.txt",
        "c1",
    );
    let n1 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11");
    t.f.git(
        &t.path(NIXPKGS),
        &["update-ref", &format!("refs/heads/{next}"), &n1],
    );
    // The experiment's branch, on the forge already; swan-lake idle, its
    // common-next declared as common is.
    let e1 = t.common(branch, None, next, &n1, "exp.txt", "e1");
    t.swan_lake_with("master", IDLE_SETS);
    t.f.add_consumer("nixos-config");
    for c in CONSUMERS {
        t.f.api.make_private(c);
        t.f.follow_pull_refs(c);
    }
    t.f.follow_pull_refs(COMMON);
    let idle_flake = t.show("swan-lake", "master", "flake.nix");
    assert_eq!(
        idle_flake.matches("swan-lake-common?ref=master\";").count(),
        2,
        "{idle_flake}"
    );

    // A workspace whose common checkout is on the branch, with a commit
    // not pushed yet.
    let work = t.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&t.f.swl(
        &work,
        &[
            "start",
            "SL-0147-exp",
            "swan-lake-common",
            "--branch",
            branch,
        ],
    ));
    let ws = work.join("SL-0147-exp");
    let checkout = ws.join("swan-lake-common");
    fs::write(checkout.join("exp.txt"), "e2").unwrap();
    t.f.git(&checkout, &["commit", "-qam", "e2"]);
    let e2 = t.f.git(&checkout, &["rev-parse", "HEAD"]);
    let w = ws.display().to_string();
    let start = |extra: &[&str]| {
        let mut args = vec!["start", "swan-lake", "--workspace", &w];
        args.extend(extra);
        t.experiment(&args, false)
    };

    // Refused before anything is written: a branch outside `experiment/`, an
    // unknown machine, a labelled input that swan-lake does not declare.
    let refs = t.refs();
    t.f.git(&checkout, &["checkout", "-qb", "sl-0147-exp"]);
    failed(
        &start(&["beta"]),
        2,
        "an experiment's branch is named experiment/<name>, not sl-0147-exp",
    );
    t.f.git(&checkout, &["checkout", "-q", branch]);
    failed(
        &start(&["beta", "omega"]),
        2,
        "swan-lake's common-sets.toml: no machine omega in it",
    );
    failed(
        &start(&["--input", "common-next-x", "beta"]),
        2,
        "swan-lake's flake.nix declares no common-next-x at a branch of swan-lake-common; swl \
         experiment start adds none",
    );
    // The dry run: the first write.
    let log = stdout(&start(&["beta", "--dry-run"]));
    assert!(
        log.contains(&format!("would push {branch} ({}) to origin", short(&e2))),
        "{log}"
    );
    assert!(log.contains("dry run, nothing was written"), "{log}");
    assert_eq!(t.refs(), refs);
    assert!(t.f.api.writes().is_empty(), "{:?}", t.f.api.writes());

    // The branch pushed, its draft MR opened, the mirror has it, and
    // swan-lake's start MR opened; it waits for its CI.
    let out = start(&["beta"]);
    failed(&out, 3, "waits for the owner: merge swan-lake#1 (");
    failed(&out, 3, &format!("pushed {branch} ({})", short(&e2)));
    failed(
        &out,
        3,
        &format!("opened {}: WIP: {branch}: e1", mention(COMMON, 1)),
    );
    assert_eq!(t.rev(COMMON, branch), e2);
    let opened =
        t.f.api
            .writes()
            .into_iter()
            .find(|w| w.contains("/swan-lake-common/pulls "))
            .unwrap();
    assert!(
        opened.contains("An experiment: swan-lake runs it as common-next"),
        "{opened}"
    );
    let tip = t.rev("swan-lake", START);
    assert_eq!(
        t.rev("swan-lake", &format!("{tip}^")),
        t.rev("swan-lake", "master")
    );
    assert_eq!(
        t.f.git(
            &t.f.forge_repo("swan-lake"),
            &["log", "-1", "--format=%s", &tip]
        ),
        format!(
            "swl: start experiment {branch}: common-next at {}, for beta",
            short(&e2)
        )
    );
    // Only common-next's line moved, not common's of the same URL.
    let flake = t.show("swan-lake", &tip, "flake.nix");
    assert_eq!(
        flake,
        idle_flake.replace(
            "swan-lake-common?ref=master\";\n  outputs",
            &format!("swan-lake-common?ref={branch}\";\n  outputs")
        )
    );
    assert_eq!(t.locked("swan-lake", &tip, "common-next"), e2);
    assert_eq!(
        t.node("swan-lake", &tip, "common-next")["original"]["ref"],
        branch
    );
    assert_eq!(t.locked("swan-lake", &tip, "common"), c1);
    assert_eq!(
        t.show("swan-lake", &tip, "common-sets.toml"),
        IDLE_SETS
            .replace("beta = \"common\"", "beta = \"common-next\"")
            .trim_end()
    );
    let log = t.check("swan-lake", START);
    assert!(
        log.contains(&format!("common-next: retargeted to {branch} of")),
        "{log}"
    );
    assert!(log.contains("MR checks passed"), "{log}");

    // While the start MR is open, common's MR is a starting experiment.
    let keys = t.keys.clone();
    let status = stdout(&t.f.swl_env(
        &t.f.root,
        &["status", "--workspace", &w],
        &[("SWL_FJ_KEYS", &keys)],
    ));
    assert!(
        status.contains(&format!(
            "experiment (common-next of swan-lake, starting in {START})"
        )),
        "{status}"
    );

    // A rerun finds it all done but the CI.
    let out = start(&["beta"]);
    failed(&out, 3, "waits for the owner: merge swan-lake#1 (");
    assert_eq!(t.rev("swan-lake", START), tip);

    // The owner merges it: start is done.
    t.f.api.merge("swan-lake", 1);
    let log = stdout(&start(&["beta"]));
    assert!(
        log.contains("└─ beta on common-next in common-sets.toml already"),
        "{log}"
    );
    assert!(
        log.ends_with(&format!(
            "swl experiment start: done: common-next of swan-lake runs {branch}"
        )),
        "{log}"
    );
    // Another branch now finds the slot taken.
    t.f.git(&checkout, &["checkout", "-qb", "experiment/other"]);
    fs::write(checkout.join("exp.txt"), "o1").unwrap();
    t.f.git(&checkout, &["commit", "-qam", "o1"]);
    failed(
        &start(&[]),
        2,
        &format!(
            "swan-lake's common-next is not idle: it runs {branch}; start experiment/other in \
             another slot, swl experiment start swan-lake --input common-next-<label>"
        ),
    );
    t.f.git(&checkout, &["checkout", "-q", branch]);

    // Opt-in: gamma, by an MR of common-sets.toml alone; unknown machines
    // and an input that runs nothing are refused.
    let refs = t.refs();
    failed(
        &t.experiment(&["opt-in", "swan-lake", "omega"], false),
        2,
        "no machine omega in it",
    );
    failed(
        &t.experiment(
            &["opt-in", "swan-lake", "gamma", "--input", "common-next-x"],
            false,
        ),
        2,
        "swan-lake: common-next-x is not a running experiment",
    );
    let log = stdout(&t.experiment(&["opt-in", "swan-lake", "gamma", "--dry-run"], false));
    assert!(log.contains("would push swan-lake's opt-in"), "{log}");
    assert_eq!(t.refs(), refs);
    let out = t.experiment(&["opt-in", "swan-lake", "gamma"], false);
    failed(&out, 3, "waits for the owner: merge swan-lake#2 (");
    let tip = t.rev("swan-lake", OPT_IN);
    assert_eq!(
        t.f.git(
            &t.f.forge_repo("swan-lake"),
            &["diff", "--name-only", &format!("{tip}^"), &tip]
        ),
        "common-sets.toml"
    );
    assert_eq!(
        t.show("swan-lake", &tip, "common-sets.toml"),
        IDLE_SETS
            .replace("beta = \"common\"", "beta = \"common-next\"")
            .replace("gamma = \"common\"", "gamma = \"common-next\"")
            .trim_end()
    );
    assert!(
        t.check("swan-lake", OPT_IN).contains("MR checks passed"),
        "the opt-in passes swl check"
    );
    t.f.api.merge("swan-lake", 2);
    let log = stdout(&t.experiment(&["opt-in", "swan-lake", "gamma"], false));
    assert!(
        log.contains("gamma on common-next in common-sets.toml already"),
        "{log}"
    );
    // Opt-out: beta back on common.
    let out = t.experiment(&["opt-out", "swan-lake", "beta"], false);
    failed(&out, 3, "waits for the owner: merge swan-lake#3 (");
    let tip = t.rev("swan-lake", OPT_OUT);
    assert_eq!(
        t.show("swan-lake", &tip, "common-sets.toml"),
        IDLE_SETS
            .replace("gamma = \"common\"", "gamma = \"common-next\"")
            .trim_end()
    );
    t.f.api.merge("swan-lake", 3);

    // Abandon. The dry run's plan; nothing written.
    let refs = t.refs();
    let log = stdout(&t.experiment(&["abandon", "--dry-run"], false));
    for want in [
        format!(
            "swl experiment abandon: experiment {branch}\n├─ its MR: {} (open)\n",
            mention(COMMON, 1)
        ),
        format!("├─ locked by common-next of swan-lake at {}\n", short(&e2)),
        format!("├─ 1. close {}\n", mention(COMMON, 1)),
        "├─ 2. abandon MRs, which the owner merges: swan-lake (common-next)\n".to_string(),
        format!(
            "└─ 3. delete, once no base lock references them: {branch}, binarin/nixpkgs {next}\n"
        ),
        "would close swan-lake-common#1 without merging it".to_string(),
        "would push swan-lake's abandonment of experiment/exp".to_string(),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    assert_eq!(t.refs(), refs);

    // The forge refuses to close common's MR: that waits for the owner,
    // and the run stops there: no abandon MR, which merged would leave the
    // open MR unguarded.
    t.f.api.refuse_close(COMMON, 1, true);
    let out = t.experiment(&["abandon"], false);
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: close {} on the forge",
            mention(COMMON, 1)
        ),
    );
    assert!(!text(&out).contains("swan-lake#4"), "{}", text(&out));
    assert_eq!(t.refs(), refs);

    // Closed now: swan-lake's abandon MR waits for CI; the branches
    // swan-lake's base still references are left.
    t.f.api.refuse_close(COMMON, 1, false);
    let out = t.experiment(&["abandon"], true);
    failed(&out, 3, "closed swan-lake-common#1");
    failed(&out, 3, "waits for the owner: merge swan-lake#4 (");
    failed(
        &out,
        3,
        &format!("└─ {branch} is referenced by swan-lake master "),
    );
    failed(&out, 3, &format!("└─ {next} is referenced by "));
    assert!(t.has_branch(COMMON, branch));
    let tip = t.rev("swan-lake", ABANDON);
    assert_eq!(
        t.f.git(
            &t.f.forge_repo("swan-lake"),
            &["log", "-1", "--format=%s", &tip]
        ),
        format!(
            "swl: abandon experiment {branch}: common-next at {}",
            short(&c1)
        )
    );
    // The slot follows common, however it was idle before.
    assert_eq!(
        t.show("swan-lake", &tip, "flake.nix"),
        flake.replace(
            &t.fill(&format!(
                "common-next.url = \"git+file://@FORGE@/binarin/swan-lake-common?ref={branch}\";"
            )),
            "common-next.follows = \"common\";"
        )
    );
    assert_eq!(
        t.lock("swan-lake", &tip)["nodes"]["root"]["inputs"]["common-next"],
        json!(["common"])
    );
    assert_eq!(t.locked("swan-lake", &tip, "common"), c1);
    assert_eq!(
        t.show("swan-lake", &tip, "common-sets.toml"),
        IDLE_SETS.trim_end()
    );
    let log = t.check("swan-lake", ABANDON);
    assert!(
        log.contains("common-next: idle, it follows common"),
        "{log}"
    );
    assert!(log.contains("MR checks passed"), "{log}");

    // swan-lake's abandon MR merges: no experiment runs, it is named; its
    // branch and its fork branch go.
    t.f.api.merge("swan-lake", 4);
    failed(
        &t.experiment(&["abandon"], true),
        2,
        "no experiment is running",
    );
    let log = stdout(&t.experiment(&["abandon", branch], true));
    assert!(log.contains(&format!("└─ deleted {branch}")), "{log}");
    assert!(log.contains(&format!("└─ deleted {next}")), "{log}");
    assert!(
        log.ends_with(&format!("swl experiment abandon: done: {branch} abandoned")),
        "{log}"
    );
    assert!(!t.has_branch(COMMON, branch));
    assert_eq!(t.head(NIXPKGS, next), None);
    assert_eq!(t.rev(COMMON, "master"), c1);
    let refs = t.refs();
    let log = stdout(&t.experiment(&["abandon", "swan-lake-common#1"], true));
    assert!(log.contains("gone already"), "{log}");
    assert_eq!(t.refs(), refs);
    let _ = e1;
}

/// swan-lake with `common` at common's master, its idle slot following it.
const IDLE: &str = r#"{
  inputs.common.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=master";
  # The slot for the running experiment.
  inputs.common-next.follows = "common"; # idle
  outputs = { self, common, ... }: {
    value = builtins.readFile ./value.txt + "+" + common.value;
  };
}
"#;

#[test]
fn an_experiment_in_a_slot_that_follows_common() {
    let t = T::new("experiment-follows");
    let branch = "experiment/follows";
    let u05 = t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05");
    let fork = "swan-lake-current/nixos-26.05";
    let c1 = t.common("master", None, fork, &u05, "value.txt", "c1");
    let e1 = t.common(branch, None, fork, &u05, "exp.txt", "e1");
    t.swan_lake_flake(IDLE, IDLE_SETS);
    t.f.add_consumer("nixos-config");
    for c in CONSUMERS {
        t.f.api.make_private(c);
        t.f.follow_pull_refs(c);
    }
    t.f.follow_pull_refs(COMMON);
    let idle_flake = t.show("swan-lake", "master", "flake.nix");
    let idle_lock = t.show("swan-lake", "master", "flake.lock");
    let edge =
        |rev: &str| t.lock("swan-lake", rev)["nodes"]["root"]["inputs"]["common-next"].clone();
    assert_eq!(edge("master"), json!(["common"]));
    let work = t.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&t.f.swl(
        &work,
        &[
            "start",
            "SL-0753-exp",
            "swan-lake-common",
            "--branch",
            branch,
        ],
    ));
    let w = work.join("SL-0753-exp").display().to_string();
    let start = |extra: &[&str]| {
        let mut args = vec!["start", "swan-lake", "--workspace", &w];
        args.extend(extra);
        t.experiment(&args, false)
    };

    // Start: the follows becomes a url at the branch, the comments kept.
    failed(
        &t.experiment(&["opt-in", "swan-lake", "beta"], false),
        2,
        "swan-lake: common-next is not a running experiment",
    );
    failed(
        &start(&["--input", "common-next-x"]),
        2,
        "declare it as the idle slot (common-next-x.follows = \"common\")",
    );
    let refs = t.refs();
    let log = stdout(&start(&["beta", "--dry-run"]));
    assert!(
        log.contains(&format!(
            "would push swan-lake's start of {branch} (common-next declared at {branch}"
        )),
        "{log}"
    );
    assert_eq!(t.refs(), refs);
    failed(
        &start(&["beta"]),
        3,
        "waits for the owner: merge swan-lake#1 (",
    );
    let opened =
        t.f.api
            .writes()
            .into_iter()
            .find(|w| w.contains("/swan-lake-common/pulls "))
            .unwrap();
    assert!(opened.contains("To land it, merge this MR"), "{opened}");
    let tip = t.rev("swan-lake", START);
    let running = idle_flake.replace(
        "common-next.follows = \"common\";",
        &format!(
            "common-next.url = \"{}\";",
            t.fill("git+file://@FORGE@/binarin/swan-lake-common?ref=") + branch
        ),
    );
    assert_ne!(running, idle_flake);
    assert_eq!(t.show("swan-lake", &tip, "flake.nix"), running);
    assert_eq!(t.locked("swan-lake", &tip, "common-next"), e1);
    assert_eq!(t.locked("swan-lake", &tip, "common"), c1);
    let log = t.check("swan-lake", START);
    assert!(
        log.contains(&format!("common-next: retargeted to {branch} of")),
        "{log}"
    );
    assert!(log.contains("MR checks passed"), "{log}");
    t.f.api.merge("swan-lake", 1);
    let log = stdout(&start(&["beta"]));
    assert!(
        log.ends_with(&format!(
            "swl experiment start: done: common-next of swan-lake runs {branch}"
        )),
        "{log}"
    );

    // Its lines of common-sets.toml, both ways.
    failed(
        &t.experiment(&["opt-in", "swan-lake", "gamma"], false),
        3,
        "waits for the owner: merge swan-lake#2 (",
    );
    t.f.api.merge("swan-lake", 2);
    failed(
        &t.experiment(&["opt-out", "swan-lake", "beta"], false),
        3,
        "waits for the owner: merge swan-lake#3 (",
    );
    t.f.api.merge("swan-lake", 3);

    let refs = t.refs();
    let log = stdout(&t.experiment(&["abandon", "--dry-run"], false));
    assert!(
        log.contains("would push swan-lake's abandonment of experiment/follows"),
        "{log}"
    );
    assert_eq!(t.refs(), refs);

    // Abandon restores the follows, its lock and the machines' lines.
    failed(
        &t.experiment(&["abandon"], true),
        3,
        "waits for the owner: merge swan-lake#4 (",
    );
    let tip = t.rev("swan-lake", ABANDON);
    assert_eq!(t.show("swan-lake", &tip, "flake.nix"), idle_flake);
    assert_eq!(t.show("swan-lake", &tip, "flake.lock"), idle_lock);
    assert_eq!(edge(&tip), json!(["common"]));
    assert_eq!(
        t.show("swan-lake", &tip, "common-sets.toml"),
        IDLE_SETS.trim_end()
    );
    let log = t.check("swan-lake", ABANDON);
    assert!(
        log.contains("common-next: idle, it follows common"),
        "{log}"
    );
    assert!(log.contains("MR checks passed"), "{log}");
    // A rerun leaves the MR as it is.
    failed(
        &t.experiment(&["abandon", branch], true),
        3,
        "waits for the owner: merge swan-lake#4 (",
    );
    assert_eq!(t.rev("swan-lake", ABANDON), tip);
    t.f.api.merge("swan-lake", 4);
    let log = stdout(&t.experiment(&["abandon", branch], true));
    assert!(log.contains(&format!("└─ deleted {branch}")), "{log}");
    assert!(!t.has_branch(COMMON, branch));
}

#[test]
fn abandon_closes_an_open_start_mr_and_its_branch() {
    let t = T::new("experiment-abandon-start");
    let branch = "experiment/early";
    let other = "experiment/later";
    let next = "swan-lake-next/nixos-26.11";
    t.common(
        "master",
        None,
        "swan-lake-current/nixos-26.05",
        &t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05"),
        "value.txt",
        "c1",
    );
    // Two experiments on the same fork branch: this one, and another set
    // up with its MR open, not running yet.
    let n1 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11");
    t.f.git(
        &t.path(NIXPKGS),
        &["update-ref", &format!("refs/heads/{next}"), &n1],
    );
    t.common(branch, None, next, &n1, "exp.txt", "e1");
    t.common(other, None, next, &n1, "exp.txt", "o1");
    t.swan_lake_with("master", IDLE_SETS);
    t.f.api.make_private("swan-lake");
    t.f.follow_pull_refs("swan-lake");
    t.f.follow_pull_refs(COMMON);
    let work = t.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&t.f.swl(
        &work,
        &[
            "start",
            "SL-0147-early",
            "swan-lake-common",
            "--branch",
            branch,
        ],
    ));
    let ws = work.join("SL-0147-early");
    let checkout = ws.join("swan-lake-common");
    fs::write(checkout.join("exp.txt"), "x1").unwrap();
    t.f.git(&checkout, &["commit", "-qam", "x1"]);
    let w = ws.display().to_string();
    failed(
        &t.experiment(&["start", "swan-lake", "alpha", "--workspace", &w], false),
        3,
        "waits for the owner: merge swan-lake#1 (",
    );
    assert!(t.has_branch("swan-lake", START));
    // Its own start branch does not keep its fork branch.
    let log = stdout(&t.experiment(&["abandon", "--dry-run"], false));
    assert!(
        log.contains(&format!(
            "3. delete, once no base lock references them: {branch}, binarin/nixpkgs {next}\n"
        )),
        "{log}"
    );
    assert!(!log.contains("is kept"), "{log}");
    t.open_mr(2, other, "draft");

    // Abandoned before its start MR merged: the start MR is to be closed
    // and its branch deleted, so that it never merges; no abandon MR is
    // needed.
    let log = stdout(&t.experiment(&["abandon", "--dry-run"], false));
    for want in [
        "2. abandon MRs, which the owner merges: swan-lake's start MR of common-next closed"
            .to_string(),
        format!(
            "binarin/nixpkgs {next} is kept: {} declares it",
            mention(COMMON, 2)
        ),
        format!("3. delete, once no base lock references them: {branch}\n"),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }

    // The forge refuses to close common's MR: the run stops there, the
    // start MR left as it is.
    let refs = t.refs();
    t.f.api.refuse_close(COMMON, 1, true);
    let out = t.experiment(&["abandon"], false);
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: close {} on the forge",
            mention(COMMON, 1)
        ),
    );
    assert!(!text(&out).contains("swan-lake#1"), "{}", text(&out));
    assert_eq!(t.refs(), refs);
    t.f.api.refuse_close(COMMON, 1, false);

    // The start MR cannot be closed: nothing is cleaned up, since that MR
    // merged later would lock what the cleanup deleted.
    t.f.api.refuse_close("swan-lake", 1, true);
    let out = t.experiment(&["abandon"], false);
    failed(&out, 3, "closed swan-lake-common#1");
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: close {} on the forge",
            mention("swan-lake", 1)
        ),
    );
    failed(
        &out,
        3,
        &format!("waits for swan-lake's {START} to be closed and deleted"),
    );
    assert!(t.has_branch("swan-lake", START));
    assert!(t.has_branch(COMMON, branch));
    t.f.api.refuse_close("swan-lake", 1, false);

    // Then it is closed and its branch deleted; the experiment's branch
    // goes, and the fork branch the other experiment declares stays.
    let log = stdout(&t.experiment(&["abandon"], false));
    for want in [
        "closed swan-lake#1".to_string(),
        format!("├─ deleted {START}"),
        format!(
            "binarin/nixpkgs {next} is kept: {} declares it",
            mention(COMMON, 2)
        ),
        format!("└─ deleted {branch}"),
        format!("swl experiment abandon: done: {branch} abandoned"),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    assert!(!t.has_branch("swan-lake", START));
    assert!(!t.has_branch("swan-lake", ABANDON));
    assert!(!t.has_branch(COMMON, branch));
    assert_eq!(t.head(NIXPKGS, next).as_deref(), Some(n1.as_str()));
    assert_eq!(
        t.show("swan-lake", "master", "common-sets.toml"),
        IDLE_SETS.trim_end()
    );
}

/// swan-lake with its idle slot declared as an attribute set, the URL
/// common's: start cannot tell which string is the slot's.
const SWAN_LAKE_SET: &str = r#"{
  inputs.common.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=master";
  inputs.common-next = {
    url = "git+file://@FORGE@/binarin/swan-lake-common?ref=master";
  };
  outputs = { self, common, ... }: {
    value = builtins.readFile ./value.txt + "+" + common.value;
  };
}
"#;

#[test]
fn start_opens_common_mr_only_with_its_guard() {
    let t = T::new("experiment-start-guard");
    let branch = "experiment/guard";
    t.common(
        "master",
        None,
        "swan-lake-current/nixos-26.05",
        &t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05"),
        "value.txt",
        "c1",
    );
    let dir = t.f.clone_elsewhere("swan-lake", "declare-swan-lake");
    fs::write(dir.join("flake.nix"), t.fill(SWAN_LAKE_SET)).unwrap();
    fs::remove_file(dir.join("flake.lock")).unwrap();
    stdout(&t.f.nix(&dir, &["flake", "lock"]));
    fs::write(dir.join("common-sets.toml"), IDLE_SETS).unwrap();
    t.f.git(&dir, &["add", "-A"]);
    t.f.git(&dir, &["commit", "-qm", "idle"]);
    t.f.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
    // A start branch that starts another experiment in the slot.
    let mut lock: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("flake.lock")).unwrap()).unwrap();
    let key = lock["nodes"]["root"]["inputs"]["common-next"]
        .as_str()
        .unwrap()
        .to_string();
    lock["nodes"][&key]["original"]["ref"] = "experiment/other".into();
    lock["nodes"][&key]["locked"]["ref"] = "experiment/other".into();
    fs::write(
        dir.join("flake.lock"),
        serde_json::to_string_pretty(&lock).unwrap() + "\n",
    )
    .unwrap();
    t.f.git(
        &dir,
        &["commit", "-qam", "swl: start experiment experiment/other"],
    );
    t.f.git(
        &dir,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{START}")],
    );
    fs::remove_dir_all(dir).unwrap();
    t.f.api.make_private("swan-lake");
    t.f.follow_pull_refs("swan-lake");
    t.f.follow_pull_refs(COMMON);
    let work = t.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&t.f.swl(
        &work,
        &[
            "start",
            "SL-0147-guard",
            "swan-lake-common",
            "--branch",
            branch,
        ],
    ));
    let ws = work.join("SL-0147-guard");
    let checkout = ws.join("swan-lake-common");
    fs::write(checkout.join("exp.txt"), "g1").unwrap();
    t.f.git(&checkout, &["add", "exp.txt"]);
    t.f.git(&checkout, &["commit", "-qm", "g1"]);
    let w = ws.display().to_string();
    let start = || t.experiment(&["start", "swan-lake", "beta", "--workspace", &w], false);

    // Refused before anything is written while that start branch is there.
    let refs = t.refs();
    failed(
        &start(),
        2,
        &format!(
            "swan-lake's {START} at {} starts experiment/other in common-next: abandon that one \
             first",
            short(&t.rev("swan-lake", START))
        ),
    );
    assert_eq!(t.refs(), refs);
    t.f.git(
        &t.f.forge_repo("swan-lake"),
        &["update-ref", "-d", &format!("refs/heads/{START}")],
    );

    // The start MR cannot be built (which string is the slot's?): it waits
    // for anyone, the branch pushed, and no MR of common opened, which
    // would look like an ordinary one.
    let out = start();
    failed(
        &out,
        4,
        &format!("declare common-next at {branch} there by hand"),
    );
    failed(
        &out,
        4,
        &format!("no draft MR yet: it is opened once swan-lake's {START} is pushed"),
    );
    assert!(t.has_branch(COMMON, branch));
    assert!(!t.has_branch("swan-lake", START));
    let writes = t.f.api.writes();
    assert!(
        !writes.iter().any(|w| w.contains("/swan-lake-common/pulls")),
        "{writes:?}"
    );
}
