//! `swl experiment promote` on a disposable forge with a fake GitHub, over
//! reruns: an experiment of common whose branch declares a GitHub fork's
//! `swan-lake-next/nixos-26.11` (its lock written by hand: nothing is
//! fetched from GitHub) and zwanenzang's `swan-lake-next/x` (locked by
//! nix), run by swan-lake's `common-next`. The dry run's plan; master
//! merged into the branch, its CI waited for (and a failing one stopped);
//! the fork branch created at the locked rev, for the owner without a
//! token; zwanenzang's current branch, which swl does not create, for the
//! owner; the URL flip at the same revs; the MR merged keeping its branch,
//! promoted; swan-lake's end MR (flake.nix, flake.lock, common-sets.toml
//! with its comments, accepted by `swl check`) and nixos-config's bump MR;
//! cleanup leaving what a base lock still references until a later run.
//! Then `--direct`, from an MR merged and promoted by hand. And `swl
//! experiment start` from a workspace, `opt-in`, `opt-out` and `abandon`
//! over reruns, with `swl land` refusing common's MR while the start MR is
//! open.

mod support;

use std::{fs, path::PathBuf, process::Output};

use serde_json::{Value, json};
use support::{Forge, TOKEN, failed, git_in, github::FakeGitHub, mention, stdout, text};

const COMMON: &str = "swan-lake-common";
const NIXPKGS: &str = "binarin/nixpkgs";
const CONSUMERS: [&str; 2] = ["nixos-config", "swan-lake"];
const END: &str = "swl-experiment-end-common-next";
const BUMP: &str = "swl-bump-common";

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

/// swan-lake as the real one: `common` at the promotion branch,
/// `common-next` at the experiment's branch.
const SWAN_LAKE: &str = r#"{
  inputs.common.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
  # The slot for the running experiment.
  inputs.common-next.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=@NEXT@";
  outputs = { self, common, ... }: {
    value = builtins.readFile ./value.txt + "+" + common.value;
  };
}
"#;

const SETS: &str = "# The common set of every machine.\n\
                    # swl edits this file, keeping comments.\n\
                    alpha = \"common\"\n\
                    beta = \"common-next\" # the first to try it\n\
                    gamma = \"common-next\"\n";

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

    /// Commits common's flake in a clone at `branch` (a new one from
    /// master, else its head): zwanenzang at `zw` (a ref, locked by nix), nixpkgs at the
    /// fork branch `nixpkgs` locked at `rev` by hand; and `file` with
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

    /// swan-lake running `next` as common-next, with its common-sets.toml.
    fn swan_lake(&self, next: &str) {
        self.swan_lake_with(next, SETS);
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

    fn promote(&self, args: &[&str], token: bool) -> Output {
        let mut all = vec!["promote"];
        all.extend(args);
        self.experiment(&all, token)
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

    /// The setup both tests share: the fork's branches, common's master
    /// declaring swan-lake-current/nixos-26.05, `current` there, swan-lake
    /// and nixos-config locking it; the experiment `branch` with `zw` for
    /// zwanenzang, a commit per `(fork branch, rev)` of `nixpkgs` (the last
    /// one its head), its MR #1 open (a draft), run by swan-lake's
    /// common-next. The private consumers' and common's pull refs follow
    /// their branches.
    fn setup(&self, branch: &str, zw: Option<&str>, nixpkgs: &[(&str, &str)]) -> (String, String) {
        let u05 = self.commit("NixOS/nixpkgs", "nixos-26.05", "26.05");
        self.f.git(
            &self.path(NIXPKGS),
            &[
                "update-ref",
                "refs/heads/swan-lake-current/nixos-26.05",
                &u05,
            ],
        );
        let c1 = self.common(
            "master",
            None,
            "swan-lake-current/nixos-26.05",
            &u05,
            "value.txt",
            "c1",
        );
        self.f.git(
            &self.f.forge_repo(COMMON),
            &["update-ref", "refs/heads/current", &c1],
        );
        let mut e1 = String::new();
        for (i, (fork_branch, rev)) in nixpkgs.iter().enumerate() {
            e1 = self.common(branch, zw, fork_branch, rev, "exp.txt", &format!("e{i}"));
        }
        self.swan_lake(branch);
        self.f.add_consumer("nixos-config");
        for c in CONSUMERS {
            self.f.api.make_private(c);
            self.f.follow_pull_refs(c);
        }
        self.f.follow_pull_refs(COMMON);
        self.open_mr(1, branch, "draft");
        (c1, e1)
    }
}

#[test]
fn promote_runs_to_the_end_over_reruns() {
    let t = T::new("experiment-promote");
    let branch = "sl-0146-exp";
    let next = "swan-lake-next/nixos-26.11";
    let beta = "swan-lake-next/nixos-26.11-beta";
    let cur = "swan-lake-current/nixos-26.11";
    let cur05 = "swan-lake-current/nixos-26.05";
    let rerun = format!("rerun swl experiment promote {branch}");
    // The experiment first ran a beta fork branch, then nixos-26.11 at n1;
    // that one has moved on to n2 since.
    let n0 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11 beta");
    t.f.git(
        &t.path(NIXPKGS),
        &["update-ref", &format!("refs/heads/{beta}"), &n0],
    );
    let n1 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11 a");
    t.f.git(
        &t.path(NIXPKGS),
        &["update-ref", &format!("refs/heads/{next}"), &n1],
    );
    let x1 = t.f.commit_on_forge("zwanenzang", "swan-lake-next/x", "x1");
    let (c1, e1) = t.setup(
        branch,
        Some("swan-lake-next/x"),
        &[(beta, n0.as_str()), (next, n1.as_str())],
    );
    let n2 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11 b");
    t.f.git(
        &t.path(NIXPKGS),
        &["update-ref", &format!("refs/heads/{next}"), &n2],
    );
    assert_eq!(t.locked("swan-lake", "master", "common-next"), e1);
    assert_eq!(t.locked(COMMON, &e1, "zwanenzang"), x1);
    // A landing moves master on.
    let c2 = t.f.commit_on_forge(COMMON, "master", "c2");

    // The dry run: the plan, then the first write; nothing written.
    let refs = t.refs();
    let log = stdout(&t.promote(&["--dry-run"], false));
    for want in [
        format!(
            "swl experiment promote: experiment {branch}\n├─ its MR: {}\n",
            mention(COMMON, 1)
        ),
        format!("├─ locked by common-next of swan-lake at {}\n", short(&e1)),
        "swan-lake: alpha on common in common-sets.toml, not on the experiment".to_string(),
        format!(
            "├─ 2. fork branches at the revs {branch} locks: nixpkgs {cur} at {}\n",
            short(&n1)
        ),
        format!(
            "├─ 3. flip {branch}: nixpkgs {next} -> {cur}, zwanenzang swan-lake-next/x -> \
             swan-lake-current/x, then wait for its CI\n"
        ),
        "├─ 5. end MRs: swan-lake (common-next); bump MRs: nixos-config; each merged when green\n"
            .to_string(),
        format!(
            "└─ 6. delete, once no base lock references them: {branch}, binarin/nixpkgs {next}, \
             binarin/nixpkgs {beta}, binarin/nixpkgs {cur05}\n"
        ),
        format!(
            "├─ would merge master ({}) into {branch} at {}",
            short(&c2),
            short(&e1)
        ),
        "└─ dry run, nothing was written; then: wait for the CI of the levelled".to_string(),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    assert_eq!(t.refs(), refs);

    // Master is merged into the branch; then its CI is waited for.
    let out = t.promote(&[], false);
    let l1 = t.rev(COMMON, branch);
    failed(
        &out,
        5,
        &format!(
            "waits for nobody: swan-lake-common#1: waits for CI of {branch} at {} (no CI status \
             yet); {rerun}\n",
            short(&l1)
        ),
    );
    assert_eq!(t.rev(COMMON, &format!("{l1}^1")), e1);
    assert_eq!(t.rev(COMMON, &format!("{l1}^2")), c2);
    // Its next inputs stay at their revs, not their branches' heads.
    assert_eq!(t.locked(COMMON, &l1, "nixpkgs"), n1);
    assert_eq!(t.locked(COMMON, &l1, "zwanenzang"), x1);
    // A failing CI waits for anyone.
    t.f.api.set_status(COMMON, &l1, "failure");
    failed(
        &t.promote(&[], false),
        4,
        &format!(
            "waits for anyone: swan-lake-common#1: CI failing for {branch} at {}",
            short(&l1)
        ),
    );

    // Green: the fork branch is created at the locked n1, which waits for
    // the owner without a token, with the command.
    t.f.api.set_status(COMMON, &l1, "success");
    let out = t.promote(&[], false);
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: create {cur} at {} ({branch} {}'s lock of nixpkgs): gh api -X \
             POST repos/binarin/nixpkgs/git/refs -f ref=refs/heads/{cur} -f sha={n1}",
            short(&n1),
            short(&l1)
        ),
    );
    // With one, it is created; zwanenzang's current branch, on the forge,
    // is the owner's to make.
    let out = t.promote(&[], true);
    assert_eq!(t.head(NIXPKGS, cur).as_deref(), Some(n1.as_str()));
    let zw = t.f.forge_repo("zwanenzang").display().to_string();
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: zwanenzang: {branch} locks swan-lake-next/x at {}, and \
             file://{zw} swan-lake-current/x cannot tell whether it has it",
            short(&x1)
        ),
    );
    failed(
        &out,
        3,
        &format!("git push file://{zw} {x1}:refs/heads/swan-lake-current/x"),
    );
    assert_eq!(t.rev(COMMON, branch), l1);

    // The flip: a commit declaring both at swan-lake-current, the revs
    // unchanged; zwanenzang's follows kept; nix finds its lock up to date.
    // The fork branch moved past n1 meanwhile (fork set --auto): it has n1.
    t.f.git(
        &t.f.forge_repo("zwanenzang"),
        &["update-ref", "refs/heads/swan-lake-current/x", &x1],
    );
    t.f.git(
        &t.path(NIXPKGS),
        &["update-ref", &format!("refs/heads/{cur}"), &n2],
    );
    let out = t.promote(&[], true);
    let flip = t.rev(COMMON, branch);
    failed(
        &out,
        5,
        &format!(
            "└─ {cur} is at {}, which has {} already",
            short(&n2),
            short(&n1)
        ),
    );
    failed(
        &out,
        5,
        &format!("waits for CI of {branch} at {}", short(&flip)),
    );
    assert_eq!(t.rev(COMMON, &format!("{flip}^")), l1);
    let message = t.f.git(
        &t.f.forge_repo(COMMON),
        &["log", "-1", "--format=%B", &flip],
    );
    assert_eq!(
        message.trim(),
        format!(
            "swl: experiment {branch}: its swan-lake-next inputs at swan-lake-current\n\n\
             nixpkgs: {next} -> {cur} at {}\nzwanenzang: swan-lake-next/x -> swan-lake-current/x \
             at {}",
            short(&n1),
            short(&x1)
        )
    );
    let flake = t.show(COMMON, &flip, "flake.nix");
    assert!(
        flake.contains(&format!("\"github:binarin/nixpkgs/{cur}\"")),
        "{flake}"
    );
    assert!(
        flake.contains("?ref=swan-lake-current/x\";\n    inputs.nixpkgs.follows = \"nixpkgs\";"),
        "{flake}"
    );
    assert_eq!(t.locked(COMMON, &flip, "nixpkgs"), n1);
    assert_eq!(t.node(COMMON, &flip, "nixpkgs")["original"]["ref"], cur);
    assert_eq!(t.locked(COMMON, &flip, "zwanenzang"), x1);
    assert_eq!(
        t.node(COMMON, &flip, "zwanenzang")["locked"]["ref"],
        "swan-lake-current/x"
    );
    let dir = t.f.clone_elsewhere(COMMON, "flipped");
    t.f.git(&dir, &["checkout", "-q", branch]);
    stdout(&t.f.nix(&dir, &["flake", "lock"]));
    assert_eq!(t.f.git(&dir, &["status", "--porcelain"]), "");
    fs::remove_dir_all(dir).unwrap();

    // Master moves again before the landing: the flipped branch is
    // levelled once more, and its CI waited for.
    let c3 = t.f.commit_on_forge(COMMON, "master", "c3");
    t.f.api.set_status(COMMON, &flip, "success");
    let out = t.promote(&[], true);
    let l2 = t.rev(COMMON, branch);
    failed(
        &out,
        5,
        &format!("waits for CI of {branch} at {}", short(&l2)),
    );
    assert_eq!(t.rev(COMMON, &format!("{l2}^1")), flip);
    assert_eq!(t.rev(COMMON, &format!("{l2}^2")), c3);

    // Green: merged by fast-forward, keeping its branch; promoted; then
    // swan-lake's end MR and nixos-config's bump MR, which wait for CI;
    // cleanup deletes the beta fork branch, which nothing references, and
    // leaves what the consumers' bases still reference.
    t.f.api.set_status(COMMON, &l2, "success");
    let out = t.promote(&[], true);
    failed(&out, 5, "swan-lake#1 waits for CI");
    failed(&out, 5, "nixos-config#1 waits for CI");
    assert_eq!(t.rev(COMMON, "master"), l2);
    assert_eq!(t.rev(COMMON, "current"), l2);
    assert_eq!(t.rev(COMMON, branch), l2, "the branch stays");
    let merge =
        t.f.api
            .writes()
            .into_iter()
            .find(|w| w.contains("/pulls/1/merge"))
            .unwrap();
    assert!(
        merge.contains("\"delete_branch_after_merge\":false"),
        "{merge}"
    );
    for want in [
        format!("└─ deleted {beta}"),
        format!("└─ {branch} is referenced by swan-lake master "),
        format!("└─ {next} is referenced by "),
        format!("└─ {cur05} is referenced by "),
        format!(
            "swl experiment promote: 3 branch(es) still referenced are left: a later swl \
             experiment promote {branch} deletes them"
        ),
    ] {
        assert!(text(&out).contains(&want), "{want:?} in\n{}", text(&out));
    }
    assert_eq!(t.head(NIXPKGS, beta), None);
    // swan-lake's end MR: common and common-next at the promoted rev,
    // common-next declared as common is, the machines back on common.
    let end = t.rev("swan-lake", END);
    assert_eq!(
        t.rev("swan-lake", &format!("{end}^")),
        t.rev("swan-lake", "master")
    );
    let subject = t.f.git(
        &t.f.forge_repo("swan-lake"),
        &["log", "-1", "--format=%s", &end],
    );
    assert_eq!(
        subject,
        format!(
            "swl: end experiment {branch}: common, common-next at {}",
            short(&l2)
        )
    );
    assert_eq!(t.locked("swan-lake", &end, "common"), l2);
    assert_eq!(t.locked("swan-lake", &end, "common-next"), l2);
    assert_eq!(
        t.node("swan-lake", &end, "common-next")["original"]["ref"],
        "current"
    );
    let flake = t.show("swan-lake", &end, "flake.nix");
    assert_eq!(
        flake,
        t.fill(SWAN_LAKE).replace("@NEXT@", "current").trim_end()
    );
    assert_eq!(
        t.show("swan-lake", &end, "common-sets.toml"),
        SETS.replace("beta = \"common-next\"", "beta = \"common\"")
            .replace("gamma = \"common-next\"", "gamma = \"common\"")
            .trim_end()
    );
    let log = t.check("swan-lake", END);
    assert!(
        log.contains("common-next: retargeted to current of"),
        "{log}"
    );
    assert!(log.contains("common: forward move"), "{log}");
    assert!(log.contains("MR checks passed"), "{log}");
    // nixos-config's is a plain bump.
    let tip = t.rev("nixos-config", BUMP);
    assert_eq!(t.locked("nixos-config", &tip, "lib"), l2);
    assert_eq!(
        t.f.git(
            &t.f.forge_repo("nixos-config"),
            &["log", "-1", "--format=%s", &tip]
        ),
        format!("swl: bump common to {}", short(&l2))
    );
    assert_eq!(t.locked("swan-lake", "master", "common"), c1);

    // swan-lake's end MR merges; nixos-config's CI fails. No experiment
    // runs now: it is named. Its branch and its next fork branch go; 26.05,
    // which nixos-config locks through common, stays.
    t.f.api.set_status("swan-lake", &end, "success");
    t.f.api.set_status("nixos-config", &tip, "failure");
    assert!(!t.has_branch("swan-lake", END));
    let out = t.promote(&[], true);
    failed(&out, 2, "no experiment is running");
    let out = t.promote(&[branch], true);
    failed(
        &out,
        4,
        &format!(
            "{}: CI failing (failure); fix it, then {rerun}",
            mention("nixos-config", 1)
        ),
    );
    failed(
        &out,
        4,
        &format!(
            "swl experiment promote: swan-lake\n└─ common is at {} already, common-next at {}",
            short(&l2),
            short(&l2)
        ),
    );
    failed(&out, 4, &format!("└─ deleted {branch}"));
    failed(&out, 4, &format!("└─ deleted {next}"));
    failed(
        &out,
        4,
        &format!("└─ {cur05} is referenced by nixos-config master"),
    );
    assert!(!t.has_branch(COMMON, branch));
    assert_eq!(t.head(NIXPKGS, next), None);
    assert!(t.head(NIXPKGS, cur05).is_some());

    // nixos-config's turns green and merges: the last branch goes; a rerun
    // has nothing to do.
    t.f.api.set_status("nixos-config", &tip, "success");
    let log = stdout(&t.promote(&["swan-lake-common#1"], true));
    assert!(log.contains(&format!("└─ deleted {cur05}")), "{log}");
    assert!(
        log.ends_with(&format!(
            "swl experiment promote: done: {branch} promoted as {}",
            short(&l2)
        )),
        "{log}"
    );
    assert_eq!(t.head(NIXPKGS, cur05), None);
    let refs = t.refs();
    let log = stdout(&t.promote(&[branch], true));
    assert!(
        log.contains(&format!("└─ {branch} is not on origin: gone already")),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "└─ {next} is not on binarin/nixpkgs: gone already"
        )),
        "{log}"
    );
    assert_eq!(t.refs(), refs);
}

#[test]
fn promote_direct_lands_common_alone_and_finishes_a_landing_done_by_hand() {
    let t = T::new("experiment-promote-direct");
    let branch = "sl-0146-direct";
    let n1 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11 a");
    t.f.git(
        &t.path(NIXPKGS),
        &[
            "update-ref",
            "refs/heads/swan-lake-current/nixos-26.11",
            &n1,
        ],
    );
    // Flipped already, by hand: no swan-lake-next input is left.
    let (_, e1) = t.setup(
        branch,
        None,
        &[("swan-lake-current/nixos-26.11", n1.as_str())],
    );
    let common = t.f.forge_repo(COMMON);

    // An MR of a branch that no consumer runs is no experiment.
    let plain = "sl-0146-plain";
    t.f.commit_on_forge(COMMON, plain, "plain");
    t.open_mr(2, plain, "open");
    let refs = t.refs();
    for arg in [plain, "swan-lake-common#2"] {
        failed(
            &t.promote(&[arg], false),
            2,
            &format!(
                "{} ({plain}) is not a running experiment",
                mention(COMMON, 2)
            ),
        );
    }
    // Merged, it is no experiment either: no consumer's base ever ran it.
    let plain_head = t.rev(COMMON, plain);
    t.f.api
        .set_pr(COMMON, 2, "merged", plain, &plain_head, Some(&plain_head));
    failed(
        &t.promote(&[plain], false),
        2,
        &format!(
            "{} ({plain}) was never a running experiment",
            mention(COMMON, 2)
        ),
    );
    assert_eq!(t.refs(), refs);

    // --direct waits for CI too, and names itself and the branch to rerun.
    failed(
        &t.promote(&["--direct"], false),
        5,
        &format!(
            "waits for CI of {branch} at {} (no CI status yet); rerun swl experiment promote \
             --direct {branch}",
            short(&e1)
        ),
    );
    // Green: the MR lands by the owner's push, its branch kept, and is
    // promoted; the consumers' MRs are opened, and wait for their CI.
    t.f.api.set_status(COMMON, &e1, "success");
    let sl = t.rev("swan-lake", "master");
    let nc = t.rev("nixos-config", "master");
    let out = t.promote(&["--direct"], false);
    failed(
        &out,
        5,
        &format!(
            "swl experiment promote: {}\n├─ mark swan-lake-common#1 ready",
            mention(COMMON, 1)
        ),
    );
    failed(&out, 5, "swan-lake-common#1 is merged (master has its head");
    failed(&out, 5, "swan-lake#1 waits for CI");
    failed(&out, 5, "nixos-config#1 waits for CI");
    assert_eq!(t.rev(COMMON, "master"), e1);
    assert_eq!(t.rev(COMMON, "current"), e1);
    assert!(t.has_branch(COMMON, branch));
    assert_eq!(t.rev("swan-lake", "master"), sl);
    assert_eq!(t.rev("nixos-config", "master"), nc);
    assert_eq!(t.locked("swan-lake", END, "common-next"), e1);

    // common is promoted further before they merge: they move to its tip.
    let c4 = t.f.commit_on_forge(COMMON, "master", "c4");
    t.f.git(&common, &["update-ref", "refs/heads/current", &c4]);
    let out = t.promote(&["--direct", branch], false);
    failed(&out, 5, "swan-lake#1 waits for CI");
    failed(
        &out,
        5,
        &format!(
            "├─ merged as {}; current at {} has it, and so do its declared sources",
            short(&e1),
            short(&c4)
        ),
    );
    let end = t.rev("swan-lake", END);
    assert_eq!(t.locked("swan-lake", &end, "common"), c4);
    assert_eq!(t.locked("swan-lake", &end, "common-next"), c4);
    let bump = t.rev("nixos-config", BUMP);
    assert_eq!(t.locked("nixos-config", &bump, "lib"), c4);

    // A later bump of nixos-config, past the promoted rev, not promoted
    // yet: its bump branch is never moved back; nixos-config waits for it.
    let c5 = t.f.commit_on_forge(COMMON, "master", "c5");
    let dir = t.f.clone_elsewhere("nixos-config", "later-bump");
    t.f.git(&dir, &["checkout", "-q", BUMP]);
    let mut lock: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("flake.lock")).unwrap()).unwrap();
    let key = lock["nodes"]["root"]["inputs"]["lib"]
        .as_str()
        .unwrap()
        .to_string();
    lock["nodes"][&key]["locked"]["rev"] = c5.as_str().into();
    fs::write(
        dir.join("flake.lock"),
        serde_json::to_string_pretty(&lock).unwrap() + "\n",
    )
    .unwrap();
    let subject = format!("swl: bump common to {}", short(&c5));
    t.f.git(&dir, &["commit", "-qa", "--amend", "-m", &subject]);
    t.f.git(&dir, &["push", "-qf", "origin", BUMP]);
    fs::remove_dir_all(dir).unwrap();
    let bump = t.rev("nixos-config", BUMP);
    let out = t.promote(&["--direct", branch], false);
    failed(
        &out,
        5,
        &format!(
            "nixos-config: swl-bump-common (at {}) moves lib to {}, past {}: a later bump, left as \
             it is; its MR is open still, and merges when green (swl bump's); then rerun swl \
             experiment promote --direct {branch}",
            short(&bump),
            short(&c5),
            short(&c4)
        ),
    );
    assert_eq!(t.rev("nixos-config", BUMP), bump);

    // They merge; the branch goes. The flip was done by hand, and the
    // forge's merge base of the MR is its merge (a push to master): only
    // the branch is a candidate.
    t.f.api.set_status("swan-lake", &end, "success");
    t.f.api.set_status("nixos-config", &bump, "success");
    let log = stdout(&t.promote(&["--direct", branch], false));
    assert!(log.contains(&format!("└─ deleted {branch}")), "{log}");
    assert!(
        log.contains("its fork branches are not candidates"),
        "{log}"
    );
    assert!(!log.contains("swan-lake-current/nixos-26.05"), "{log}");
    assert!(!t.has_branch(COMMON, branch));
    assert!(
        log.ends_with(&format!(
            "swl experiment promote: done: {branch} promoted as {}",
            short(&e1)
        )),
        "{log}"
    );

    // A landing merged by hand is finished the same way: the MR merged at
    // a new experiment's head, current behind it. Master has an unrelated
    // merge below the experiment, which tells nothing of where the
    // experiment's commits begin: the forge gives no merge base, so only
    // the branch is a candidate.
    let side = t.f.commit_on_forge(COMMON, "sl-0052-side", "side");
    let master = t.rev(COMMON, "master");
    let merge = t.f.git(
        &common,
        &[
            "commit-tree",
            &format!("{master}^{{tree}}"),
            "-p",
            &master,
            "-p",
            &side,
            "-m",
            "Merge sl-0052-side",
        ],
    );
    t.f.git(&common, &["update-ref", "refs/heads/master", &merge]);
    let branch = "sl-0146-by-hand";
    let e2 = t.common(
        branch,
        None,
        "swan-lake-current/nixos-26.11",
        &n1,
        "exp.txt",
        "e2",
    );
    t.swan_lake(branch);
    t.f.git(&common, &["update-ref", "refs/heads/master", &e2]);
    t.f.api.set_pr(COMMON, 3, "merged", branch, &e2, Some(&e2));
    let refs = t.refs();
    let log = stdout(&t.promote(&["--dry-run"], false));
    assert!(log.contains("would promote swan-lake-common#3"), "{log}");
    assert_eq!(t.refs(), refs);
    let out = t.promote(&[branch], false);
    failed(&out, 5, "swan-lake#2 waits for CI");
    failed(
        &out,
        5,
        &format!("where {branch}'s commits begin is not known"),
    );
    assert_eq!(t.rev(COMMON, "current"), e2);
    assert_eq!(t.locked("swan-lake", END, "common-next"), e2);
    assert!(t.has_branch(COMMON, branch), "swan-lake still locks it");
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
    let branch = "sl-0147-exp";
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
    let common = t.f.forge_repo(COMMON);
    t.f.git(&common, &["update-ref", "refs/heads/current", &c1]);
    let n1 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11");
    t.f.git(
        &t.path(NIXPKGS),
        &["update-ref", &format!("refs/heads/{next}"), &n1],
    );
    // The experiment's branch, on the forge already; swan-lake idle, its
    // common-next declared as common is.
    let e1 = t.common(branch, None, next, &n1, "exp.txt", "e1");
    t.swan_lake_with("current", IDLE_SETS);
    t.f.add_consumer("nixos-config");
    for c in CONSUMERS {
        t.f.api.make_private(c);
        t.f.follow_pull_refs(c);
    }
    t.f.follow_pull_refs(COMMON);
    let idle_flake = t.show("swan-lake", "master", "flake.nix");
    assert_eq!(
        idle_flake
            .matches("swan-lake-common?ref=current\";")
            .count(),
        2,
        "{idle_flake}"
    );

    // A workspace whose common checkout is on the branch, with a commit
    // not pushed yet.
    let work = t.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&t.f.swl(&work, &["start", "SL-0147-exp", "swan-lake-common"]));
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

    // Refused before anything is written: an unknown machine, a labelled
    // input that swan-lake does not declare.
    let refs = t.refs();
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
    failed(&out, 5, "swan-lake#1 waits for CI");
    failed(&out, 5, &format!("pushed {branch} ({})", short(&e2)));
    failed(
        &out,
        5,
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
        opened.contains("Opened by `swl experiment start`"),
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
            "swan-lake-common?ref=current\";\n  outputs",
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

    // While the start MR is open, common's MR is a starting experiment:
    // swl land refuses it, status says so.
    let keys = t.keys.clone();
    let land = t.f.swl_env(
        &t.f.root,
        &["land", "--foreground", "--workspace", &w, "--timeout", "0"],
        &[("SWL_FJ_KEYS", &keys), ("SWL_ALLOW_FILE_URLS", "1")],
    );
    failed(
        &land,
        3,
        &format!(
            "swan-lake-common#1 is the running experiment common-next of swan-lake, starting in \
             {START}: swl land does not merge or promote it; swl experiment promote lands it"
        ),
    );
    assert_eq!(t.rev(COMMON, "master"), c1);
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
    failed(&out, 5, "swan-lake#1 waits for CI");
    assert_eq!(t.rev("swan-lake", START), tip);

    // Green, it merges; then start is done, also on a rerun.
    t.f.api.set_status("swan-lake", &tip, "success");
    assert_eq!(t.rev("swan-lake", "master"), tip);
    assert!(!t.has_branch("swan-lake", START));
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
    t.f.git(&checkout, &["checkout", "-qb", "sl-0147-other"]);
    fs::write(checkout.join("exp.txt"), "o1").unwrap();
    t.f.git(&checkout, &["commit", "-qam", "o1"]);
    failed(
        &start(&[]),
        2,
        &format!(
            "swan-lake's common-next is not idle: it runs {branch}; start sl-0147-other in \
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
    failed(&out, 5, "swan-lake#2 waits for CI");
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
    t.f.api.set_status("swan-lake", &tip, "success");
    assert_eq!(t.rev("swan-lake", "master"), tip);
    let log = stdout(&t.experiment(&["opt-in", "swan-lake", "gamma"], false));
    assert!(
        log.contains("gamma on common-next in common-sets.toml already"),
        "{log}"
    );
    // Opt-out: beta back on common.
    let out = t.experiment(&["opt-out", "swan-lake", "beta"], false);
    failed(&out, 5, "swan-lake#3 waits for CI");
    let tip = t.rev("swan-lake", OPT_OUT);
    assert_eq!(
        t.show("swan-lake", &tip, "common-sets.toml"),
        IDLE_SETS
            .replace("gamma = \"common\"", "gamma = \"common-next\"")
            .trim_end()
    );
    t.f.api.set_status("swan-lake", &tip, "success");
    assert_eq!(t.rev("swan-lake", "master"), tip);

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
        "├─ 2. abandon MRs, each merged when green: swan-lake (common-next)\n".to_string(),
        format!(
            "└─ 3. delete, once no base lock references them: {branch}, binarin/nixpkgs {next}\n"
        ),
        "would close swan-lake-common#1 without merging it".to_string(),
        "would push swan-lake's abandonment of sl-0147-exp".to_string(),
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
    failed(&out, 5, "closed swan-lake-common#1");
    failed(&out, 5, "swan-lake#4 waits for CI");
    failed(
        &out,
        5,
        &format!("└─ {branch} is referenced by swan-lake master "),
    );
    failed(&out, 5, &format!("└─ {next} is referenced by "));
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
    assert_eq!(t.show("swan-lake", &tip, "flake.nix"), idle_flake);
    assert_eq!(t.locked("swan-lake", &tip, "common-next"), c1);
    assert_eq!(t.locked("swan-lake", &tip, "common"), c1);
    assert_eq!(
        t.show("swan-lake", &tip, "common-sets.toml"),
        IDLE_SETS.trim_end()
    );
    let log = t.check("swan-lake", ABANDON);
    assert!(
        log.contains("common-next: retargeted to current of"),
        "{log}"
    );
    assert!(log.contains("MR checks passed"), "{log}");

    // swan-lake's abandon MR merges: no experiment runs, it is named; its
    // branch and its fork branch go.
    t.f.api.set_status("swan-lake", &tip, "success");
    assert_eq!(t.rev("swan-lake", "master"), tip);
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
const SWITCHED: &str = r#"{
  inputs.common.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=master";
  # The slot for the running experiment.
  inputs.common-next.follows = "common"; # idle
  outputs = { self, common, ... }: {
    value = builtins.readFile ./value.txt + "+" + common.value;
  };
}
"#;

/// Beside nixos-config, which declares common at `current`.
#[test]
fn an_experiment_in_a_consumer_at_commons_master() {
    let t = T::new("experiment-switched");
    let branch = "sl-0753-exp";
    let u05 = t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05");
    let fork = "swan-lake-current/nixos-26.05";
    let c1 = t.common("master", None, fork, &u05, "value.txt", "c1");
    t.f.git(
        &t.f.forge_repo(COMMON),
        &["update-ref", "refs/heads/current", &c1],
    );
    let e1 = t.common(branch, None, fork, &u05, "exp.txt", "e1");
    t.swan_lake_flake(SWITCHED, IDLE_SETS);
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
    stdout(&t.f.swl(&work, &["start", "SL-0753-exp", "swan-lake-common"]));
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
    failed(&start(&["beta"]), 5, "swan-lake#1 waits for CI");
    let opened =
        t.f.api
            .writes()
            .into_iter()
            .find(|w| w.contains("/swan-lake-common/pulls "))
            .unwrap();
    assert!(opened.contains("it lands by its merge"), "{opened}");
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
    let lands = format!(
        "swan-lake declares swan-lake-common at master: merge {branch}'s MR there, then an MR of \
         swan-lake that moves common to it and restores `common-next.follows = \"common\"`"
    );
    failed(&t.promote(&["--dry-run"], false), 2, &lands);
    t.f.api.set_status("swan-lake", &tip, "success");
    assert_eq!(t.rev("swan-lake", "master"), tip);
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
        5,
        "swan-lake#2 waits for CI",
    );
    let tip = t.rev("swan-lake", OPT_IN);
    t.f.api.set_status("swan-lake", &tip, "success");
    failed(
        &t.experiment(&["opt-out", "swan-lake", "beta"], false),
        5,
        "swan-lake#3 waits for CI",
    );
    let tip = t.rev("swan-lake", OPT_OUT);
    t.f.api.set_status("swan-lake", &tip, "success");
    assert_eq!(t.rev("swan-lake", "master"), tip);

    // Promote refuses it, however it is named.
    let refs = t.refs();
    for args in [&[][..], &[branch], &["swan-lake-common#1"]] {
        failed(&t.promote(args, false), 2, &lands);
    }
    let log = stdout(&t.experiment(&["abandon", "--dry-run"], false));
    assert!(
        log.contains("would push swan-lake's abandonment of sl-0753-exp"),
        "{log}"
    );
    assert_eq!(t.refs(), refs);

    // Abandon restores the follows, its lock and the machines' lines.
    failed(
        &t.experiment(&["abandon"], true),
        5,
        "swan-lake#4 waits for CI",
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
        5,
        "swan-lake#4 waits for CI",
    );
    assert_eq!(t.rev("swan-lake", ABANDON), tip);
    t.f.api.set_status("swan-lake", &tip, "success");
    assert_eq!(t.rev("swan-lake", "master"), tip);
    let log = stdout(&t.experiment(&["abandon", branch], true));
    assert!(log.contains(&format!("└─ deleted {branch}")), "{log}");
    assert!(!t.has_branch(COMMON, branch));
}

#[test]
fn abandon_closes_an_open_start_mr_and_its_branch() {
    let t = T::new("experiment-abandon-start");
    let branch = "sl-0147-early";
    let other = "sl-0147-later";
    let next = "swan-lake-next/nixos-26.11";
    let c1 = t.common(
        "master",
        None,
        "swan-lake-current/nixos-26.05",
        &t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05"),
        "value.txt",
        "c1",
    );
    t.f.git(
        &t.f.forge_repo(COMMON),
        &["update-ref", "refs/heads/current", &c1],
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
    t.swan_lake_with("current", IDLE_SETS);
    t.f.api.make_private("swan-lake");
    t.f.follow_pull_refs("swan-lake");
    t.f.follow_pull_refs(COMMON);
    let work = t.f.root.join("work");
    fs::create_dir_all(&work).unwrap();
    stdout(&t.f.swl(&work, &["start", "SL-0147-early", "swan-lake-common"]));
    let ws = work.join("SL-0147-early");
    let checkout = ws.join("swan-lake-common");
    fs::write(checkout.join("exp.txt"), "x1").unwrap();
    t.f.git(&checkout, &["commit", "-qam", "x1"]);
    let w = ws.display().to_string();
    failed(
        &t.experiment(&["start", "swan-lake", "alpha", "--workspace", &w], false),
        5,
        "swan-lake#1 waits for CI",
    );
    assert!(t.has_branch("swan-lake", START));
    // Promote does not land a starting experiment, nor send to swl land.
    failed(
        &t.promote(&[branch], false),
        2,
        &format!(
            "{} ({branch}) is a starting experiment (common-next of swan-lake, starting in \
             {START}): no consumer's base locks it yet; its start MR lands first",
            mention(COMMON, 1)
        ),
    );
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
        "2. abandon MRs, each merged when green: swan-lake's start MR of common-next closed"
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
  inputs.common.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
  inputs.common-next = {
    url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
  };
  outputs = { self, common, ... }: {
    value = builtins.readFile ./value.txt + "+" + common.value;
  };
}
"#;

#[test]
fn start_opens_common_mr_only_with_its_guard() {
    let t = T::new("experiment-start-guard");
    let branch = "sl-0147-guard";
    let c1 = t.common(
        "master",
        None,
        "swan-lake-current/nixos-26.05",
        &t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05"),
        "value.txt",
        "c1",
    );
    t.f.git(
        &t.f.forge_repo(COMMON),
        &["update-ref", "refs/heads/current", &c1],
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
    lock["nodes"][&key]["original"]["ref"] = "sl-0147-other".into();
    lock["nodes"][&key]["locked"]["ref"] = "sl-0147-other".into();
    fs::write(
        dir.join("flake.lock"),
        serde_json::to_string_pretty(&lock).unwrap() + "\n",
    )
    .unwrap();
    t.f.git(
        &dir,
        &["commit", "-qam", "swl: start experiment sl-0147-other"],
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
    stdout(&t.f.swl(&work, &["start", "SL-0147-guard", "swan-lake-common"]));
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
            "swan-lake's {START} at {} starts sl-0147-other in common-next: abandon that one \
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
    // `swl land` would land as an ordinary one.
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
