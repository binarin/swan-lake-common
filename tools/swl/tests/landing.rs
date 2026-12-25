//! The manifest workflow on disposable local repos: `swl publish`, `swl
//! check`, `swl ci env` and `swl finalize` against the fake forge API of the
//! workspace tests (a local HTTP server, which publish reaches with a fake fj
//! login) and a "forge" of bare repos reached by `git+file:`. Offline, with
//! real git and Nix; set SWL_TEST_NIX_STORE to use a store in a scratch
//! directory, as the package check does inside the build sandbox.

mod support;

use std::{
    env, fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
};

use support::{FakeApi, TOKEN, write_test_gitconfig};

/// Common pins zwanenzang's `current`, for nested (`lib/zwanenzang`) entries.
const COMMON_FLAKE: &str = r#"{
  inputs.zwanenzang.url = "git+file://@FORGE@/binarin/zwanenzang?ref=current";
  outputs = { self, zwanenzang }: {
    value = builtins.readFile ./value.txt;
    zw = zwanenzang.value;
  };
}
"#;

const ZW_FLAKE: &str = r#"{
  outputs = { self }: {
    value = builtins.readFile ./value.txt;
  };
}
"#;

/// The consumer pins common's promotion branch `current`, like
/// `swan-lake-current`, as `lib` and `extra`. Not as `common`, so that the
/// common pin policy, which wants the real GitHub URL, does not apply. Its
/// `zwanenzang` follows lib's, as swan-lake's nixpkgs follows common's.
const CONSUMER_FLAKE: &str = r#"{
  inputs.lib.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
  inputs.extra.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
  inputs.zwanenzang.follows = "lib/zwanenzang";
  outputs = { self, lib, extra, ... }: {
    value = builtins.readFile ./value.txt + "+" + lib.value;
    extra = extra.value;
    zw = lib.zw;
    snapshotValue = builtins.toFile "snapshot-value" (lib.value + "+" + lib.zw);
  };
}
"#;

/// An `fj` that only logs its calls, and fails: swl must never run it.
const FAKE_FJ: &str = "#!/bin/sh\necho \"$*\" >> \"$FJ_LOG\"\nexit 3\n";

/// The MRs that check, ci env and finalize read, on the fake forge API of
/// the workspace tests.
trait SetMr {
    fn set(&self, repo: &str, n: u64, state: &str, head: &str, merge_commit: Option<&str>);
}

impl SetMr for FakeApi {
    fn set(&self, repo: &str, n: u64, state: &str, head: &str, merge_commit: Option<&str>) {
        let body = serde_json::json!({
            "number": n,
            "state": if state == "open" { "open" } else { "closed" },
            "merged": state == "merged",
            "title": "t",
            "head": { "sha": head, "ref": format!("refs/pull/{n}/head") },
            "merge_commit_sha": merge_commit,
        });
        self.responses.lock().unwrap().insert(
            format!("/api/v1/repos/binarin/{repo}/pulls/{n}"),
            body.to_string(),
        );
    }
}

fn find_on_path(path: &str, name: &str) -> PathBuf {
    env::split_paths(path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{name} is not on PATH; this test needs it"))
}

fn text(out: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn stdout(out: &Output) -> String {
    assert!(out.status.success(), "{}", text(out));
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn failed(out: &Output, code: i32, needle: &str) {
    assert_eq!(out.status.code(), Some(code), "{}", text(out));
    assert!(
        text(out).contains(needle),
        "missing {needle:?} in\n{}",
        text(out)
    );
}

struct World {
    root: PathBuf,
    forge: PathBuf,
    ws: PathBuf,
    consumer: PathBuf,
    common: PathBuf,
    /// What the fake `fj` was called with, which must stay empty.
    fj_log: PathBuf,
    api: FakeApi,
    base_path: String,
    nix_config: String,
}

impl World {
    /// The forge with common (master = current = "c1") and a locked
    /// consumer; a workspace with both cloned, on branches `feat` and
    /// `feature`, each one commit ahead.
    fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("swl-landing-{name}-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).unwrap();
        }
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        write_test_gitconfig(&root.join("home"));
        let base_path = env::var("PATH").unwrap();
        // No access token of the machine's nix config: swl reads nix's
        // `github.com` one when there is no SWL_GITHUB_TOKEN.
        let mut nix_config =
            "experimental-features = nix-command flakes\nflake-registry =\naccess-tokens =\n"
                .to_string();
        if let Ok(store) = env::var("SWL_TEST_NIX_STORE") {
            nix_config.push_str(&format!("store = {store}\n"));
        }
        let ws = root.join("ws");
        let w = Self {
            forge: root.join("forge"),
            consumer: ws.join("swan-lake"),
            common: ws.join("swan-lake-common@lib"),
            fj_log: root.join("fj.log"),
            ws,
            api: FakeApi::start(),
            base_path,
            nix_config,
            root,
        };
        *w.api.forge.lock().unwrap() = Some(w.forge.clone());
        fs::write(
            w.root.join("fj-keys.json"),
            serde_json::json!({ "hosts": { "forgejo.lynx-lizard.ts.net": {
                "type": "Application", "name": "u", "token": TOKEN } } })
            .to_string(),
        )
        .unwrap();
        let fakebin = w.root.join("fakebin");
        fs::create_dir_all(&fakebin).unwrap();
        fs::write(fakebin.join("fj"), FAKE_FJ).unwrap();
        fs::set_permissions(fakebin.join("fj"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            w.root.join("repos.toml"),
            format!(
                "url_patterns = [\"git+file://{}/binarin/{{repo}}\"]\n",
                w.forge.display()
            ),
        )
        .unwrap();

        let seed = w.root.join("seed");
        let zw_seed = seed.join("zwanenzang");
        w.seed(&zw_seed, ZW_FLAKE, "z1");
        w.git(&zw_seed, &["branch", "current"]);
        w.bare("zwanenzang", &zw_seed);
        let common_seed = seed.join("swan-lake-common");
        w.seed(&common_seed, COMMON_FLAKE, "c1");
        stdout(&w.nix(&common_seed, &["flake", "lock"]));
        w.git(&common_seed, &["add", "flake.lock"]);
        w.git(&common_seed, &["commit", "-qm", "lock"]);
        w.git(&common_seed, &["branch", "current"]);
        w.bare("swan-lake-common", &common_seed);
        let consumer_seed = seed.join("swan-lake");
        w.seed(&consumer_seed, CONSUMER_FLAKE, "consumer-1");
        stdout(&w.nix(&consumer_seed, &["flake", "lock"]));
        w.git(&consumer_seed, &["add", "flake.lock"]);
        w.git(&consumer_seed, &["commit", "-qm", "lock"]);
        w.bare("swan-lake", &consumer_seed);

        fs::create_dir_all(&w.ws).unwrap();
        for (repo, dir) in [("swan-lake", &w.consumer), ("swan-lake-common", &w.common)] {
            let url = w.forge.join("binarin").join(repo);
            w.git(
                &w.ws,
                &[
                    "clone",
                    "-q",
                    &url.display().to_string(),
                    &dir.display().to_string(),
                ],
            );
        }
        w.git(&w.common, &["checkout", "-qb", "feature"]);
        fs::write(w.common.join("value.txt"), "c2").unwrap();
        w.git(&w.common, &["commit", "-qam", "common: c2"]);
        w.git(&w.consumer, &["checkout", "-qb", "feat"]);
        fs::write(w.consumer.join("value.txt"), "consumer-2").unwrap();
        w.git(&w.consumer, &["commit", "-qam", "consumer: use c2"]);
        w
    }

    fn seed(&self, dir: &Path, flake: &str, value: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("flake.nix"),
            flake.replace("@FORGE@", &self.forge.display().to_string()),
        )
        .unwrap();
        fs::write(dir.join("value.txt"), value).unwrap();
        self.git(dir, &["init", "-q", "-b", "master"]);
        self.git(dir, &["add", "."]);
        self.git(dir, &["commit", "-qm", "init"]);
    }

    fn bare(&self, repo: &str, seed: &Path) {
        let dest = self.forge.join("binarin").join(repo);
        self.git(
            &self.root,
            &[
                "clone",
                "-q",
                "--bare",
                &seed.display().to_string(),
                &dest.display().to_string(),
            ],
        );
    }

    fn forge_repo(&self, repo: &str) -> PathBuf {
        self.forge.join("binarin").join(repo)
    }

    /// The first mention of `repo`'s MR `n` in a message without colour,
    /// `repo#n (<url>)`: the page under `SWL_FORGE_GIT`, this forge.
    fn mention(&self, repo: &str, n: u64) -> String {
        format!(
            "{repo}#{n} (file://{}/pulls/{n})",
            self.forge_repo(repo).display()
        )
    }

    fn env(&self, c: &mut Command, path: &str) {
        let home = self.root.join("home");
        for var in [
            "GITHUB_EVENT_NAME",
            "GITHUB_REF",
            "GITHUB_BASE_REF",
            "GITHUB_PATH",
            "RUNNER_TEMP",
            "SWL_FORGE_API",
            "SWL_FORGE_GIT",
            "SWL_GITHUB_TOKEN",
            "SWL_LOG",
            "NO_COLOR",
            "CLICOLOR",
            "CLICOLOR_FORCE",
        ] {
            c.env_remove(var);
        }
        support::isolate_git(c);
        c.env("PATH", path)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("NIX_CONFIG", &self.nix_config)
            .env("GIT_AUTHOR_NAME", "swl test")
            .env("GIT_AUTHOR_EMAIL", "swl@example.org")
            .env("GIT_COMMITTER_NAME", "swl test")
            .env("GIT_COMMITTER_EMAIL", "swl@example.org")
            .env("SWL_CONFIG", self.root.join("repos.toml"))
            // An fj login, which check, ci env and finalize must not use.
            .env("SWL_FJ_KEYS", self.root.join("fj-keys.json"))
            .env("FJ_LOG", &self.fj_log)
            .env("SWL_FORGE_API", self.api.base())
            .env("SWL_FORGE_GIT", format!("file://{}", self.forge.display()))
            // No GitHub source here: nothing may ask the real API.
            .env("SWL_GITHUB_API", "http://127.0.0.1:9")
            // The forge's repos are file:// URLs.
            .env("SWL_ALLOW_FILE_URLS", "1");
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let mut c = Command::new("git");
        self.env(&mut c, &self.base_path);
        stdout(&c.arg("-C").arg(dir).args(args).output().unwrap())
    }

    fn nix(&self, dir: &Path, args: &[&str]) -> Output {
        let mut c = Command::new(find_on_path(&self.base_path, "nix"));
        self.env(&mut c, &self.base_path);
        c.current_dir(dir).args(args).output().unwrap()
    }

    /// swl with the fake fj, which it must not run, first on PATH.
    fn swl_command(&self, dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_swl"));
        let path = format!("{}:{}", self.root.join("fakebin").display(), self.base_path);
        self.env(&mut c, &path);
        for (k, v) in extra_env {
            c.env(k, v);
        }
        c.current_dir(dir).args(args);
        c
    }

    fn swl(&self, dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        self.swl_command(dir, args, extra_env).output().unwrap()
    }

    /// The MR `repo#n` as the fake forge API has it.
    fn mr(&self, repo: &str, n: u64) -> serde_json::Value {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let body = self.api.responses.lock().unwrap().get(&path).cloned();
        serde_json::from_str(&body.unwrap_or_else(|| panic!("no MR {repo}#{n}"))).unwrap()
    }

    /// The number of requests to open an MR.
    fn creates(&self) -> usize {
        self.api
            .writes()
            .iter()
            .filter(|w| w.starts_with("POST ") && w.split(' ').nth(1).unwrap().ends_with("/pulls"))
            .count()
    }

    /// What `swl publish` would have done for common: the branch and the
    /// MR head on the forge, an open MR 1, and the manifest committed.
    fn published(&self) -> String {
        let head = self.git(&self.common, &["rev-parse", "HEAD"]);
        self.git(&self.common, &["push", "-q", "origin", "feature"]);
        let forge = self.forge_repo("swan-lake-common");
        self.git(&forge, &["update-ref", "refs/pull/1/head", &head]);
        self.api.set("swan-lake-common", 1, "open", &head, None);
        fs::write(
            self.consumer.join("swl.toml"),
            "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n",
        )
        .unwrap();
        self.git(&self.consumer, &["add", "swl.toml"]);
        self.git(&self.consumer, &["commit", "-qm", "swl: manifest"]);
        head
    }

    fn eval_value(&self, path: &str) -> String {
        let mut c = Command::new("nix");
        self.env(&mut c, path);
        stdout(
            &c.current_dir(&self.consumer)
                .args(["eval", "--raw", ".#value"])
                .output()
                .unwrap(),
        )
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // check, ci env and finalize read anonymously, also with an fj login;
        // publish lists the open MRs (`pulls?state=open`), looks up a
        // branch's MR (`pulls/<base>/<branch>`), asks for the login (`user`,
        // whose AGit MRs it looks up too) and opens MRs with it. No command
        // runs fj.
        if !thread::panicking() {
            let authed: Vec<String> = self
                .api
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.auth.is_some())
                .filter(|r| {
                    !(r.method == "POST" && r.path.ends_with("/pulls")
                        || r.method == "GET"
                            && (r.path.contains("/pulls?state=open")
                                || r.path.contains("/pulls/master/")
                                || r.path == "/api/v1/user"))
                })
                .map(|r| format!("{} {}", r.method, r.path))
                .collect();
            assert!(authed.is_empty(), "requests with a token: {authed:?}");
            let fj = fs::read_to_string(&self.fj_log).unwrap_or_default();
            assert!(fj.is_empty(), "fj was run: {fj}");
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn publish_is_rerunnable_and_fast_forward_only() {
    let w = World::new("publish");
    let ws = w.ws.display().to_string();
    let publish = ["publish", "--workspace", &ws, "swan-lake"];
    let out = w.swl(&w.root, &publish, &[]);
    let log = stdout(&out);
    let common_head = w.git(&w.common, &["rev-parse", "HEAD"]);
    let forge_common = w.forge_repo("swan-lake-common");
    assert_eq!(w.git(&forge_common, &["rev-parse", "feature"]), common_head);
    // A draft MR for common, titled from its commit.
    let mr = w.mr("swan-lake-common", 1);
    assert_eq!(
        (&mr["state"], &mr["head"]["ref"], &mr["base"]["ref"]),
        (&"open".into(), &"feature".into(), &"master".into())
    );
    assert_eq!(
        (&mr["title"], &mr["draft"]),
        (&"WIP: common: c2".into(), &true.into())
    );
    assert!(log.contains("opened MR swan-lake-common#1"), "{log}");
    // The manifest, committed on the consumer branch, then pushed with its MR.
    assert_eq!(
        fs::read_to_string(w.consumer.join("swl.toml"))
            .unwrap()
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .collect::<Vec<_>>(),
        ["[inputs.lib]", "repo = \"swan-lake-common\"", "mr = 1"]
    );
    assert_eq!(
        w.git(&w.consumer, &["log", "-1", "--format=%s"]),
        "swl: manifest for swan-lake-common#1"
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
    // The consumer's lock is untouched.
    assert_eq!(
        w.git(
            &w.consumer,
            &["diff", "origin/master", "HEAD", "--", "flake.lock"]
        ),
        ""
    );

    // Rerun: everything is found, nothing changes.
    assert_eq!(w.creates(), 2);
    let log = stdout(&w.swl(&w.root, &publish, &[]));
    assert_eq!(w.creates(), 2, "{:?}", w.api.writes());
    assert_eq!(w.git(&w.consumer, &["rev-parse", "HEAD"]), consumer_head);
    assert_eq!(
        log,
        format!(
            "\
swl publish: swan-lake-common@lib
├─ feature is pushed
├─ MR {} is open for feature
╵
swl publish: swan-lake
├─ swl.toml is current
├─ feat is pushed
└─ MR {} is open for feat",
            w.mention("swan-lake-common", 1),
            w.mention("swan-lake", 1)
        )
    );

    // A new local commit on top publishes fast-forward; the MR stays.
    fs::write(w.common.join("value.txt"), "c3").unwrap();
    w.git(&w.common, &["commit", "-qam", "common: c3"]);
    stdout(&w.swl(&w.root, &publish, &[]));
    assert_eq!(
        w.git(&forge_common, &["rev-parse", "feature"]),
        w.git(&w.common, &["rev-parse", "HEAD"])
    );
    assert_eq!(w.creates(), 2);
    assert_eq!(w.git(&w.consumer, &["rev-parse", "HEAD"]), consumer_head);

    // Someone else's commit on origin's feature: not a fast-forward, refused
    // before anything is pushed.
    let other = w.root.join("other");
    w.git(
        &w.root,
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
    failed(&w.swl(&w.root, &publish, &[]), 2, "not be a fast-forward");
    assert_eq!(w.git(&forge_common, &["rev-parse", "feature"]), theirs);
    assert_ne!(
        w.git(&w.forge_repo("swan-lake"), &["rev-parse", "feat"]),
        consumer_head
    );
    assert_eq!(w.git(&w.consumer, &["rev-parse", "HEAD"]), consumer_head);

    // Detached HEAD and tracked changes are refused too.
    w.git(&w.common, &["checkout", "-q", "--detach"]);
    failed(&w.swl(&w.root, &publish, &[]), 2, "HEAD is detached");
    w.git(&w.common, &["checkout", "-q", "feature"]);
    fs::write(w.common.join("value.txt"), "dirty").unwrap();
    failed(&w.swl(&w.root, &publish, &[]), 2, "uncommitted changes");
    assert_eq!(w.creates(), 2);
}

/// The lines of the `swl.toml` in `dir` but its header.
fn manifest_lines(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("swl.toml"))
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(str::to_string)
        .collect()
}

#[test]
fn publish_names_a_zwanenzang_mr_in_commons_own_swl_toml_which_common_builds_against() {
    let w = World::new("publish-nested");
    let zw = w.ws.join("zwanenzang@zwanenzang");
    let zw_forge = w.forge_repo("zwanenzang");
    w.git(
        &w.ws,
        &[
            "clone",
            "-q",
            &zw_forge.display().to_string(),
            &zw.display().to_string(),
        ],
    );
    w.git(&zw, &["checkout", "-qb", "zw-feature"]);
    fs::write(zw.join("value.txt"), "z2").unwrap();
    w.git(&zw, &["commit", "-qam", "zw: z2"]);
    let ws = w.ws.display().to_string();
    let publish = ["publish", "--workspace", &ws, "swan-lake"];
    let log = stdout(&w.swl(&w.root, &publish, &[]));
    // Zwanenzang's MR first, then common's manifest naming it, committed
    // on common's branch before common is pushed and its MR opened.
    let zw_head = w.git(&zw, &["rev-parse", "HEAD"]);
    assert_eq!(w.git(&zw_forge, &["rev-parse", "zw-feature"]), zw_head);
    assert_eq!(w.mr("zwanenzang", 1)["title"], "WIP: zw: z2");
    assert!(
        log.contains(&format!(
            "swl publish: swan-lake-common@lib\n├─ committed swl.toml: {}\n",
            w.mention("zwanenzang", 1)
        )),
        "{log}"
    );
    assert_eq!(
        manifest_lines(&w.common),
        ["[inputs.zwanenzang]", "repo = \"zwanenzang\"", "mr = 1"]
    );
    assert_eq!(
        w.git(&w.common, &["log", "-1", "--format=%s"]),
        "swl: manifest for zwanenzang#1"
    );
    let common_head = w.git(&w.common, &["rev-parse", "HEAD"]);
    assert_eq!(
        w.git(&w.forge_repo("swan-lake-common"), &["rev-parse", "feature"]),
        common_head
    );
    assert_eq!(
        w.mr("swan-lake-common", 1)["head"]["sha"],
        common_head.as_str()
    );
    // The consumer names common's MR alone.
    assert_eq!(
        manifest_lines(&w.consumer),
        ["[inputs.lib]", "repo = \"swan-lake-common\"", "mr = 1"]
    );
    let body = w.mr("swan-lake", 1)["body"].as_str().unwrap().to_string();
    assert!(body.contains("- zwanenzang#1 (lib/zwanenzang)"), "{body}");
    // Status takes the nested change as published.
    let anonymous = [("SWL_FJ_KEYS", "/nonexistent")];
    let status = stdout(&w.swl(&w.ws, &["status", "--no-fetch"], &anonymous));
    assert!(!status.contains("swl publish"), "{status}");
    assert!(!status.contains("without a swl.toml entry"), "{status}");

    // A rerun finds it all current.
    let log = stdout(&w.swl(&w.root, &publish, &[]));
    assert!(
        log.contains("swl publish: swan-lake-common@lib\n├─ swl.toml is current\n"),
        "{log}"
    );
    assert_eq!(w.git(&w.common, &["rev-parse", "HEAD"]), common_head);
    assert_eq!(w.creates(), 3);

    // Common's MR: check takes its entry, and CI builds it against
    // zwanenzang's MR head.
    let mr = ["check", "--event", "mr", "--base", "origin/master"];
    let out = stdout(&w.swl(&w.common, &mr, &[]));
    assert!(out.contains("MR checks passed"), "{out}");
    let gh_path = w.root.join("github-path");
    let runner = w.root.join("runner");
    fs::create_dir_all(&runner).unwrap();
    let ci_env = [
        ("GITHUB_PATH", gh_path.to_str().unwrap()),
        ("RUNNER_TEMP", runner.to_str().unwrap()),
    ];
    let out = stdout(&w.swl(&w.common, &["ci", "env"], &ci_env));
    assert!(
        out.contains(&format!(
            "--override-input zwanenzang git+file://{}?ref=refs/pull/1/head&rev={zw_head}",
            zw_forge.display()
        )),
        "{out}"
    );
    let bin = fs::read_to_string(&gh_path).unwrap();
    let shimmed = format!("{}:{}", bin.lines().last().unwrap(), w.base_path);
    let mut c = Command::new("nix");
    w.env(&mut c, &shimmed);
    let out = c
        .current_dir(&w.common)
        .args(["eval", "--raw", ".#zw"])
        .output()
        .unwrap();
    assert_eq!(stdout(&out), "z2");
}

#[test]
fn publish_warns_about_a_shared_branch_behind_its_base_and_publishes_it() {
    let w = World::new("publish-behind");
    let ws = w.ws.display().to_string();
    let publish = ["publish", "--workspace", &ws, "swan-lake"];
    // Common's master moves on after feature branched off.
    let forge_common = w.forge_repo("swan-lake-common");
    let other = w.root.join("other");
    w.git(
        &w.root,
        &["clone", "-q", &forge_common.display().to_string(), "other"],
    );
    fs::write(other.join("other.txt"), "o").unwrap();
    w.git(&other, &["add", "other.txt"]);
    w.git(&other, &["commit", "-qm", "common: other"]);
    w.git(&other, &["push", "-q", "origin", "master"]);
    let log = stdout(&w.swl(&w.root, &publish, &[]));
    assert!(
        log.contains(
            "swl publish: swan-lake-common@lib\n├─ warning: feature is behind origin/master by \
             1; rebase it onto origin/master (swl refresh does, once its MR is open)\n├─ pushed \
             feature"
        ),
        "{log}"
    );
    assert!(log.contains("opened MR swan-lake-common#1"), "{log}");
    assert!(log.contains("opened MR swan-lake#1"), "{log}");
}

/// An open MR that swl cannot read, as fj could not read swan-lake#53: no
/// head sha, and null lists.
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
    let ws = w.ws.display().to_string();
    let publish = ["publish", "--workspace", &ws, "swan-lake"];
    for repo in ["swan-lake-common", "swan-lake"] {
        set_malformed(&w.api, repo, 1, "sl-0053-other");
    }
    let log = stdout(&w.swl(&w.root, &publish, &[]));
    for line in [
        format!(
            "├─ opened MR {}: WIP: common: c2",
            w.mention("swan-lake-common", 2)
        ),
        format!(
            "└─ opened MR {}: consumer: use c2",
            w.mention("swan-lake", 2)
        ),
    ] {
        assert!(log.lines().any(|l| l == line), "missing {line:?} in\n{log}");
    }
    assert_eq!(w.mr("swan-lake-common", 2)["head"]["ref"], "feature");
    assert_eq!(w.mr("swan-lake", 2)["head"]["ref"], "feat");
    let log = stdout(&w.swl(&w.root, &publish, &[]));
    for line in [
        format!(
            "├─ MR {} is open for feature",
            w.mention("swan-lake-common", 2)
        ),
        format!("└─ MR {} is open for feat", w.mention("swan-lake", 2)),
    ] {
        assert!(log.lines().any(|l| l == line), "missing {line:?} in\n{log}");
    }
    assert_eq!(w.creates(), 2, "{:?}", w.api.writes());

    // An open MR of the branch into another base is its MR, stacked: no
    // second MR into master.
    w.git(&w.consumer, &["switch", "-qc", "feat2"]);
    let mut other_base = w.mr("swan-lake", 2);
    other_base["number"] = 3.into();
    other_base["head"]["ref"] = "feat2".into();
    other_base["base"]["ref"] = "release".into();
    w.api.responses.lock().unwrap().insert(
        "/api/v1/repos/binarin/swan-lake/pulls/3".into(),
        other_base.to_string(),
    );
    failed(
        &w.swl(&w.root, &publish, &[]),
        2,
        &format!(
            "swan-lake: {}, the MR of feat2, merges into release, not master: it is stacked \
             onto release, and swl neither publishes nor lands stacked MRs, nor opens a second \
             MR for feat2; retarget swan-lake#3 to master, then rerun swl publish",
            w.mention("swan-lake", 3)
        ),
    );
    assert_eq!(w.creates(), 2, "{:?}", w.api.writes());
}

#[test]
fn publish_names_the_branch_ticket_in_the_mrs_it_opens() {
    let w = World::new("publish-ticket");
    let ws = w.ws.display().to_string();
    let publish = ["publish", "--workspace", &ws, "swan-lake"];
    w.git(&w.common, &["branch", "-m", "sl-0349-mr-id"]);
    w.git(&w.consumer, &["branch", "-m", "sl-0349-mr-id"]);
    stdout(&w.swl(&w.root, &publish, &[]));
    // The draft prefix stays first, where the forge looks for it.
    let mr = w.mr("swan-lake-common", 1);
    assert_eq!(
        (&mr["title"], &mr["draft"]),
        (&"WIP: SL-349: common: c2".into(), &true.into())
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
fn publish_takes_the_open_mr_the_forge_has_when_it_refuses_to_open_one() {
    let w = World::new("publish-exists");
    let ws = w.ws.display().to_string();
    let publish = ["publish", "--workspace", &ws, "swan-lake"];
    // Common's MR, opened meanwhile, is not in the list yet: the forge
    // refuses a second one (409), and the list has it then.
    w.git(&w.common, &["push", "-q", "origin", "feature"]);
    let head = w.git(&w.common, &["rev-parse", "HEAD"]);
    w.api
        .set_pr("swan-lake-common", 7, "draft", "feature", &head, None);
    w.api.unlist_until_open("swan-lake-common", 7);
    // The consumer's own MR is one that swl cannot read: skipped, with a
    // warning, and the forge refuses a second one.
    set_malformed(&w.api, "swan-lake", 5, "feat");
    let out = w.swl(&w.root, &publish, &[]);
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
            w.mention("swan-lake-common", 7)
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "swl: warning: skipping {}, an open MR that swl cannot read: MR 5 has no head sha",
            w.mention("swan-lake", 5)
        )),
        "{log}"
    );
    assert!(log.contains("HTTP 409"), "{log}");
    // The manifest names the MR the forge had.
    assert!(
        fs::read_to_string(w.consumer.join("swl.toml"))
            .unwrap()
            .contains("mr = 7"),
        "{log}"
    );
    assert_eq!(w.creates(), 2, "{:?}", w.api.writes());
}

#[test]
fn ci_env_overrides_inputs_with_the_mr_head() {
    let w = World::new("ci");
    let head = w.published();
    let gh_path = w.root.join("github-path");
    let runner = w.root.join("runner");
    fs::create_dir_all(&runner).unwrap();
    let ci_env = [
        ("GITHUB_PATH", gh_path.to_str().unwrap()),
        ("RUNNER_TEMP", runner.to_str().unwrap()),
    ];
    let lock_before = fs::read(w.consumer.join("flake.lock")).unwrap();
    let out = stdout(&w.swl(&w.consumer, &["ci", "env"], &ci_env));
    assert!(
        out.contains(&format!(
            "--override-input lib git+file://{}/binarin/swan-lake-common?ref=refs/pull/1/head&rev={head}",
            w.forge.display()
        )),
        "{out}"
    );
    let dirs = fs::read_to_string(&gh_path).unwrap();
    let bin = dirs.lines().last().unwrap();
    assert!(bin.starts_with(runner.to_str().unwrap()), "{bin}");

    // Later steps' nix, whatever calls it, builds against the MR head.
    let shimmed = format!("{bin}:{}", w.base_path);
    assert_eq!(w.eval_value(&shimmed), "consumer-2+c2");
    assert_eq!(w.eval_value(&w.base_path), "consumer-2+c1");
    let mut c = Command::new("nix");
    w.env(&mut c, &shimmed);
    let out = c
        .current_dir(&w.consumer)
        .args(["flake", "lock"])
        .output()
        .unwrap();
    failed(&out, 1, "swl shim: refusing");
    assert_eq!(
        fs::read(w.consumer.join("flake.lock")).unwrap(),
        lock_before
    );

    // Merged: still used, with a note.
    w.api
        .set("swan-lake-common", 1, "merged", &head, Some(&head));
    let out = stdout(&w.swl(&w.consumer, &["ci", "env"], &ci_env));
    assert!(out.contains("can land"), "{out}");
    // Closed without merging, unknown, or the API unreachable: fail, and
    // nothing is put on PATH.
    let lines = fs::read_to_string(&gh_path).unwrap().lines().count();
    w.api.set("swan-lake-common", 1, "closed", &head, None);
    failed(
        &w.swl(&w.consumer, &["ci", "env"], &ci_env),
        1,
        "closed without merging",
    );
    w.api.responses.lock().unwrap().clear();
    failed(
        &w.swl(&w.consumer, &["ci", "env"], &ci_env),
        1,
        "no such MR",
    );
    let unreachable = [
        ci_env[0],
        ci_env[1],
        ("SWL_FORGE_API", "http://127.0.0.1:9/api/v1"),
    ];
    failed(
        &w.swl(&w.consumer, &["ci", "env"], &unreachable),
        1,
        "cannot read the MR state",
    );
    assert_eq!(fs::read_to_string(&gh_path).unwrap().lines().count(), lines);
}

/// Move the pull ref and update the anonymous API, all on the disposable forge.
fn update_fixture_mr(w: &World, repo: &str, mr: u64, source: &Path, value: &str) -> String {
    fs::write(source.join("value.txt"), value).unwrap();
    w.git(source, &["commit", "-qam", value]);
    let forge = w.forge_repo(repo);
    w.git(&forge, &["fetch", "-q", source.to_str().unwrap(), "HEAD"]);
    let head = w.git(source, &["rev-parse", "HEAD"]);
    w.git(
        &forge,
        &["update-ref", &format!("refs/pull/{mr}/head"), &head],
    );
    w.api.set(repo, mr, "open", &head, None);
    head
}

fn install_snapshot(w: &World, snapshot: &str) -> String {
    let runner = w.root.join("runner");
    fs::create_dir_all(&runner).unwrap();
    let gh_path = w.root.join("github-path");
    let mut child = w
        .swl_command(
            &w.consumer,
            &["ci", "env", "--snapshot", "-"],
            &[
                ("GITHUB_PATH", gh_path.to_str().unwrap()),
                ("RUNNER_TEMP", runner.to_str().unwrap()),
            ],
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(snapshot.as_bytes())
        .unwrap();
    stdout(&child.wait_with_output().unwrap());
    fs::read_to_string(gh_path)
        .unwrap()
        .lines()
        .last()
        .unwrap()
        .to_string()
}

#[test]
fn ci_snapshot_pins_both_clients_after_mr_heads_move() {
    let w = World::new("ci-snapshot-move");
    let old_lib = w.published();
    let zw = w.root.join("seed/zwanenzang");
    let old_zw = update_fixture_mr(&w, "zwanenzang", 2, &zw, "z2");
    let manifest = w.consumer.join("swl.toml");
    fs::OpenOptions::new()
        .append(true)
        .open(&manifest)
        .unwrap()
        .write_all(b"\n[inputs.\"lib/zwanenzang\"]\nrepo = \"zwanenzang\"\nmr = 2\n")
        .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "swl: nested input"]);
    let head = w.git(&w.consumer, &["rev-parse", "HEAD"]);
    let snapshot = stdout(&w.swl(&w.consumer, &["ci", "snapshot"], &[]));
    assert_eq!(
        snapshot,
        format!(
            r#"{{"version":1,"checkout":"{head}","inputs":[{{"path":"lib","repo":"swan-lake-common","mr":1,"rev":"{old_lib}"}},{{"path":"lib/zwanenzang","repo":"zwanenzang","mr":2,"rev":"{old_zw}"}}]}}"#
        )
    );
    let new_lib = update_fixture_mr(&w, "swan-lake-common", 1, &w.common, "c3");
    let new_zw = update_fixture_mr(&w, "zwanenzang", 2, &zw, "z3");
    let lock_before = fs::read(w.consumer.join("flake.lock")).unwrap();
    let fakebin = w.root.join("fakebin");
    let real_nix = find_on_path(&w.base_path, "nix");
    // Observe the exact arguments for each client and then let real stock
    // Nix fetch the earlier commits. No Determinate installation is needed.
    for client in ["nix", "determinate-nix"] {
        let fake = fakebin.join(client);
        fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ARGS_FILE\"\nexec '{}' \"$@\"\n",
                real_nix.display()
            ),
        )
        .unwrap();
        fs::set_permissions(fake, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let bin = install_snapshot(&w, &snapshot);
    let path = format!("{bin}:{}:{}", fakebin.display(), w.base_path);
    let run = |client: &str, args: &[&str]| {
        let mut c = Command::new(client);
        w.env(&mut c, &path);
        c.env("ARGS_FILE", w.root.join(client))
            .current_dir(&w.consumer)
            .args(args)
            .output()
            .unwrap()
    };
    for client in ["nix", "determinate-nix"] {
        assert!(
            fs::read_to_string(Path::new(&bin).join(client))
                .unwrap()
                .contains("# Generated by `swl ci env`")
        );
        let output = stdout(&run(
            client,
            &["build", "#snapshotValue", "--no-link", "--print-out-paths"],
        ));
        assert_eq!(
            stdout(&w.nix(&w.consumer, &["store", "cat", &output])),
            "c2+z2"
        );
    }
    let args = fs::read_to_string(w.root.join("nix")).unwrap();
    assert_eq!(
        args,
        fs::read_to_string(w.root.join("determinate-nix")).unwrap()
    );
    for (path, repo, mr, old) in [
        ("lib", "swan-lake-common", 1, old_lib),
        ("lib/zwanenzang", "zwanenzang", 2, old_zw),
    ] {
        assert!(args.contains(&format!(
            "--override-input\n{path}\ngit+file://{}/binarin/{repo}?ref=refs/pull/{mr}/head&rev={old}\n",
            w.forge.display()
        )), "{args}");
    }
    assert!(
        args.lines().any(|arg| arg == "--no-write-lock-file"),
        "{args}"
    );
    assert!(
        !args.contains(&new_lib) && !args.contains(&new_zw),
        "{args}"
    );
    for client in ["nix", "determinate-nix"] {
        for args in [
            &[
                "build",
                "#snapshotValue",
                "--override-input",
                "lib",
                "nixpkgs",
            ][..],
            &[
                "--override-input",
                "lib/zwanenzang",
                "nixpkgs",
                "build",
                ".#snapshotValue",
            ],
            &[
                "build",
                ".#snapshotValue",
                "--reference-lock-file",
                "other.lock",
            ],
            &["build", ".#snapshotValue", "--no-use-lock-file"],
        ] {
            failed(
                &run(client, args),
                1,
                "cannot be used with a CI input snapshot",
            );
        }
        let explicit = format!(
            "git+file://{}?rev={head}#snapshotValue",
            w.consumer.display()
        );
        failed(
            &run(client, &["build", &explicit]),
            1,
            "root git URL query parameters",
        );
        failed(&run(client, &["flake", "lock"]), 1, "swl shim: refusing");
        assert!(!stdout(&run(client, &["--version"])).is_empty());
        assert_eq!(
            fs::read_to_string(w.root.join(client)).unwrap(),
            "--version\n"
        );
        let foreign = format!("{}#value", w.common.display());
        assert_eq!(stdout(&run(client, &["eval", "--raw", &foreign])), "c3");
        assert_eq!(
            fs::read_to_string(w.root.join(client)).unwrap(),
            format!("eval\n--raw\n{foreign}\n")
        );
    }
    assert_eq!(
        fs::read(w.consumer.join("flake.lock")).unwrap(),
        lock_before
    );
    let requests = w.api.requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|r| (r.method.as_str(), r.path.as_str()))
            .collect::<Vec<_>>(),
        [
            ("GET", "/api/v1/repos/binarin/swan-lake-common/pulls/1"),
            ("GET", "/api/v1/repos/binarin/zwanenzang/pulls/2"),
        ]
    );
}

#[test]
fn ci_snapshot_rejects_bad_handoffs_and_checkout_changes() {
    let w = World::new("ci-snapshot-invalid");
    let pin = w.published();
    w.api.set("swan-lake-common", 1, "open", &pin[..7], None);
    let bad = w.swl(&w.consumer, &["ci", "snapshot"], &[]);
    failed(&bad, 2, "not a full SHA");
    assert!(bad.stdout.is_empty());
    w.api.set("swan-lake-common", 1, "open", &pin, None);
    let snapshot = stdout(&w.swl(&w.consumer, &["ci", "snapshot"], &[]));
    let mut valid: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
    let entry = valid["inputs"][0].clone();
    let gh_path = w.root.join("github-path");
    let config = [("GITHUB_PATH", gh_path.to_str().unwrap())];
    let env = ["ci", "env", "--snapshot", "snapshot.json"];
    let install = || w.swl(&w.consumer, &env, &config);
    failed(&install(), 2, "reading CI snapshot");
    let file = w.consumer.join("snapshot.json");
    for (bad, needle) in [
        (String::new(), "parsing CI snapshot"),
        (
            snapshot.replace("\"version\":1", "\"version\":2"),
            "unsupported CI snapshot version",
        ),
        (
            snapshot.replace("\"version\":1", "\"version\":1,\"version\":1"),
            "duplicate field",
        ),
        (
            snapshot.replace("\"path\":\"lib\"", "\"path\":\"../lib\""),
            "does not match swl.toml",
        ),
        (
            snapshot.replace("\"mr\":1", "\"mr\":2"),
            "does not match swl.toml",
        ),
        (
            snapshot.replace("\"swan-lake-common\"", "\"other\""),
            "does not match swl.toml",
        ),
        (
            snapshot.replace(&pin, "01234"),
            "invalid CI snapshot revision",
        ),
        (
            snapshot.replace("\"mr\":1", "\"mr\":1,\"url\":\"arbitrary\""),
            "unknown field",
        ),
    ] {
        fs::write(&file, bad).unwrap();
        failed(&install(), 2, needle);
    }
    valid["inputs"] = serde_json::json!([entry, entry]);
    fs::write(&file, valid.to_string()).unwrap();
    failed(&install(), 2, "duplicate CI snapshot input");
    valid["inputs"] = serde_json::json!([]);
    fs::write(&file, valid.to_string()).unwrap();
    failed(&install(), 2, "missing entries from swl.toml");
    fs::write(&file, &snapshot).unwrap();
    fs::remove_file(w.consumer.join("swl.toml")).unwrap();
    failed(&install(), 2, "does not match swl.toml");
    w.git(&w.consumer, &["restore", "swl.toml"]);
    let bin = install_snapshot(&w, &snapshot);
    w.git(&w.consumer, &["commit", "-qm", "next", "--allow-empty"]);
    failed(&install(), 2, "does not match HEAD");
    let mut c = Command::new(Path::new(&bin).join("nix"));
    w.env(&mut c, &format!("{bin}:{}", w.base_path));
    failed(
        &c.current_dir(&w.consumer)
            .args(["eval", ".#value"])
            .output()
            .unwrap(),
        2,
        "does not match HEAD",
    );
    assert_eq!(fs::read_to_string(&gh_path).unwrap().lines().count(), 1);
    assert_eq!(w.api.requests.lock().unwrap().len(), 2);
}

#[test]
fn ci_snapshot_does_not_fall_back_when_the_pinned_commit_was_pruned() {
    let w = World::new("ci-snapshot-missing-rev");
    let old = w.published();
    let snapshot = stdout(&w.swl(&w.consumer, &["ci", "snapshot"], &[]));
    w.git(&w.common, &["switch", "-qc", "replacement", "master"]);
    update_fixture_mr(&w, "swan-lake-common", 1, &w.common, "new-head");
    let forge = w.forge_repo("swan-lake-common");
    w.git(&forge, &["update-ref", "-d", "refs/heads/feature"]);
    w.git(&forge, &["reflog", "expire", "--expire=now", "--all"]);
    w.git(&forge, &["gc", "--prune=now"]);
    let mut git = Command::new("git");
    w.env(&mut git, &w.base_path);
    assert!(
        !git.current_dir(&forge)
            .args(["cat-file", "-e", &old])
            .status()
            .unwrap()
            .success()
    );
    let bin = install_snapshot(&w, &snapshot);
    let mut c = Command::new(Path::new(&bin).join("nix"));
    w.env(&mut c, &format!("{bin}:{}", w.base_path));
    let out = c
        .current_dir(&w.consumer)
        .args(["eval", "--raw", ".#value"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{}", text(&out));
    assert!(text(&out).contains(&old), "{}", text(&out));
    assert_eq!(w.api.requests.lock().unwrap().len(), 1);
}

#[test]
fn ci_snapshot_without_manifest_uses_the_checkout_lock() {
    let w = World::new("ci-snapshot-empty");
    let snapshot = stdout(&w.swl(&w.consumer, &["ci", "snapshot"], &[]));
    assert!(snapshot.ends_with(",\"inputs\":[]}"), "{snapshot}");
    assert!(!snapshot.contains(&w.root.display().to_string()));
    let lock_before = fs::read(w.consumer.join("flake.lock")).unwrap();
    let bin = install_snapshot(&w, &snapshot);
    if !env::split_paths(&w.base_path).any(|p| p.join("determinate-nix").is_file()) {
        assert!(!Path::new(&bin).join("determinate-nix").exists());
    }
    assert_eq!(
        w.eval_value(&format!("{bin}:{}", w.base_path)),
        "consumer-2+c1"
    );
    assert_eq!(
        fs::read(w.consumer.join("flake.lock")).unwrap(),
        lock_before
    );
    assert!(w.api.requests.lock().unwrap().is_empty());
}

#[test]
fn check_and_ci_env_take_an_entry_of_an_agit_mr() {
    let w = World::new("ci-agit");
    let head = w.published();
    // As Forgejo has an MR that an AGit push opened: no branch, its head
    // the pull ref alone.
    let forge_common = w.forge_repo("swan-lake-common");
    w.git(&forge_common, &["update-ref", "-d", "refs/heads/feature"]);
    let mut mr = w.mr("swan-lake-common", 1);
    mr["flow"] = 1.into();
    mr["head"]["label"] = "bot/feature".into();
    mr["head"]["repo"] = serde_json::json!({ "full_name": "binarin/swan-lake-common" });
    mr["base"] = serde_json::json!({ "ref": "master" });
    w.api.responses.lock().unwrap().insert(
        "/api/v1/repos/binarin/swan-lake-common/pulls/1".into(),
        mr.to_string(),
    );
    let out = stdout(&w.swl(
        &w.consumer,
        &["check", "--event", "mr", "--base", "origin/master"],
        &[],
    ));
    assert!(out.contains("MR checks passed"), "{out}");
    assert!(
        out.contains(&format!("lib: swan-lake-common#1 open at {}", &head[..12])),
        "{out}"
    );
    let gh_path = w.root.join("github-path");
    let runner = w.root.join("runner");
    fs::create_dir_all(&runner).unwrap();
    let ci_env = [
        ("GITHUB_PATH", gh_path.to_str().unwrap()),
        ("RUNNER_TEMP", runner.to_str().unwrap()),
    ];
    let out = stdout(&w.swl(&w.consumer, &["ci", "env"], &ci_env));
    assert!(
        out.contains(&format!(
            "--override-input lib git+file://{}/binarin/swan-lake-common?ref=refs/pull/1/head&rev={head}",
            w.forge.display()
        )),
        "{out}"
    );
    let bin = fs::read_to_string(&gh_path).unwrap();
    let shimmed = format!("{}:{}", bin.lines().last().unwrap(), w.base_path);
    assert_eq!(w.eval_value(&shimmed), "consumer-2+c2");
}

#[test]
fn check_gates_mrs_and_master() {
    let w = World::new("check");
    let head = w.published();
    let mr = ["check", "--event", "mr", "--base", "origin/master"];
    let out = stdout(&w.swl(&w.consumer, &mr, &[]));
    assert!(out.contains("MR checks passed"), "{out}");
    // The event and base from the Forgejo Actions environment.
    let pr_env = [
        ("GITHUB_EVENT_NAME", "pull_request"),
        ("GITHUB_BASE_REF", "master"),
    ];
    stdout(&w.swl(&w.consumer, &["check"], &pr_env));

    // A closed MR, an unknown repo name, a missing input.
    w.api.set("swan-lake-common", 1, "closed", &head, None);
    failed(&w.swl(&w.consumer, &mr, &[]), 1, "closed without merging");
    w.api.set("swan-lake-common", 1, "open", &head, None);
    fs::write(
        w.consumer.join("swl.toml"),
        "[inputs.lib]\nrepo = \"zwanenzang\"\nmr = 1\n[inputs.nope]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    )
    .unwrap();
    let out = w.swl(&w.consumer, &mr, &[]);
    failed(&out, 1, "not the repo \"zwanenzang\"");
    failed(&out, 1, "nope: neither in flake.lock nor declared");
    fs::write(
        w.consumer.join("swl.toml"),
        "[inputs.lib]\nrepo = \"x\"\nmr = 1\nbranch = \"b\"\n",
    )
    .unwrap();
    failed(&w.swl(&w.consumer, &mr, &[]), 1, "unknown field");

    // An input new in flake.nix, not locked yet, is known by its URL.
    let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
    let new_input = format!(
        "  inputs.newin.url = \"git+file://{}/binarin/swan-lake-common?ref=current\";\n",
        w.forge.display()
    );
    fs::write(
        w.consumer.join("flake.nix"),
        flake.replacen("{\n", &format!("{{\n{new_input}"), 1),
    )
    .unwrap();
    fs::write(
        w.consumer.join("swl.toml"),
        "[inputs.newin]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "declare newin"]);
    stdout(&w.swl(&w.consumer, &mr, &[]));
    fs::write(
        w.consumer.join("swl.toml"),
        "[inputs.newin]\nrepo = \"zwanenzang\"\nmr = 1\n",
    )
    .unwrap();
    failed(
        &w.swl(&w.consumer, &mr, &[]),
        1,
        "not the repo \"zwanenzang\"",
    );
    w.git(&w.consumer, &["reset", "-q", "--hard", "HEAD~1"]);
    w.git(&w.consumer, &["checkout", "swl.toml"]);

    // An MR must not change flake.lock.
    let lock = fs::read_to_string(w.consumer.join("flake.lock")).unwrap();
    fs::write(
        w.consumer.join("flake.lock"),
        lock.replace("\"version\": 7", "\"version\":  7"),
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "touch the lock"]);
    failed(
        &w.swl(&w.consumer, &mr, &[]),
        1,
        "must not change flake.lock",
    );
    w.git(&w.consumer, &["reset", "-q", "--hard", "HEAD~1"]);

    // Master: no swl.toml, and the pin policy, which has no common input here.
    let master = ["check", "--event", "master"];
    failed(
        &w.swl(&w.consumer, &master, &[]),
        1,
        "master has a swl.toml",
    );
    let push_env = [
        ("GITHUB_EVENT_NAME", "push"),
        ("GITHUB_REF", "refs/heads/master"),
    ];
    failed(
        &w.swl(&w.consumer, &["check"], &push_env),
        1,
        "master has a swl.toml",
    );
    w.git(&w.consumer, &["rm", "-q", "swl.toml"]);
    let out = stdout(&w.swl(&w.consumer, &master, &[]));
    assert!(
        out.contains("no common input: the pin policy does not apply"),
        "{out}"
    );
    assert!(out.contains("master checks passed"), "{out}");
    failed(&w.swl(&w.consumer, &["check"], &[]), 2, "pass --event");
}

/// A consumer with `common` and the idle `common-next`, locked by hand at
/// one rev (nothing is fetched: the lock does not change on the MR).
const PINNED_FLAKE: &str = r#"{
  inputs.common.url = "github:binarin/swan-lake-common/swan-lake-current";
  inputs.common-next.url = "@NEXT@";
  outputs = { self, ... }: { };
}
"#;

fn pinned_lock() -> String {
    let rev = "a".repeat(40);
    let hash = format!("sha256-{}=", "A".repeat(43));
    let node = serde_json::json!({
        "locked": {"type": "github", "owner": "binarin", "repo": "swan-lake-common",
                   "rev": rev, "narHash": hash, "lastModified": 1},
        "original": {"type": "github", "owner": "binarin", "repo": "swan-lake-common",
                     "ref": "swan-lake-current"},
    });
    serde_json::to_string_pretty(&serde_json::json!({
        "version": 7, "root": "root", "nodes": {
            "root": {"inputs": {"common": "common", "common-next": "common-next"}},
            "common": node, "common-next": node,
        }
    }))
    .unwrap()
}

/// Review: a retarget's declaration without its lock passed the MR and
/// broke master's pin policy once merged.
#[test]
fn check_holds_an_mr_that_changes_flake_nix_alone_to_the_pin_policy() {
    let w = World::new("pinned");
    let dir = w.root.join("pinned");
    fs::create_dir_all(&dir).unwrap();
    let flake = |next: &str| PINNED_FLAKE.replace("@NEXT@", next);
    fs::write(
        dir.join("flake.nix"),
        flake("github:binarin/swan-lake-common/swan-lake-current"),
    )
    .unwrap();
    fs::write(dir.join("flake.lock"), pinned_lock()).unwrap();
    w.git(&dir, &["init", "-q", "-b", "master"]);
    w.git(&dir, &["add", "."]);
    w.git(&dir, &["commit", "-qm", "idle slot"]);
    let out = stdout(&w.swl(&dir, &["check", "--event", "master"], &[]));
    assert!(out.contains("common-next aaaaaaaaaaaa equals"), "{out}");
    w.git(&dir, &["checkout", "-qb", "start"]);
    fs::write(
        dir.join("flake.nix"),
        flake("github:binarin/swan-lake-common/sl-0106-x"),
    )
    .unwrap();
    w.git(&dir, &["commit", "-qam", "start, not relocked"]);
    failed(
        &w.swl(&dir, &["check", "--event", "mr", "--base", "master"], &[]),
        1,
        "HEAD's flake.lock breaks the pin policy: common-next declaration/lock mismatch",
    );
    // Back to the idle slot, in another form: flake.nix changed, the policy
    // holds.
    fs::write(
        dir.join("flake.nix"),
        flake("github:binarin/swan-lake-common/swan-lake-current").replace("{ }", "{ x = 1; }"),
    )
    .unwrap();
    w.git(&dir, &["commit", "-qam", "back"]);
    let out = stdout(&w.swl(&dir, &["check", "--event", "mr", "--base", "master"], &[]));
    assert!(out.contains("passes the pin policy"), "{out}");

    // A retarget to another repo, relocked: refused once, by the retarget
    // rule, not again by the pin policy.
    w.git(&dir, &["checkout", "-qb", "elsewhere", "master"]);
    fs::write(
        dir.join("flake.nix"),
        flake("github:binarin/swan-lake/sl-0106-x"),
    )
    .unwrap();
    let mut lock: serde_json::Value = serde_json::from_str(&pinned_lock()).unwrap();
    let next = &mut lock["nodes"]["common-next"];
    next["original"] = serde_json::json!({"type": "github", "owner": "binarin",
                                          "repo": "swan-lake", "ref": "sl-0106-x"});
    next["locked"]["repo"] = serde_json::json!("swan-lake");
    next["locked"]["rev"] = serde_json::json!("b".repeat(40));
    fs::write(
        dir.join("flake.lock"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    w.git(&dir, &["commit", "-qam", "retarget elsewhere"]);
    let out = w.swl(&dir, &["check", "--event", "mr", "--base", "master"], &[]);
    let reason = "common-next must point at the swan-lake-common repository";
    failed(
        &out,
        1,
        &format!("common-next: not a retarget of the experiment input: {reason}"),
    );
    assert_eq!(text(&out).matches(reason).count(), 1, "{}", text(&out));
}

#[test]
fn finalize_relocks_landed_entries_in_one_commit() {
    let w = World::new("finalize");
    let head = w.published();
    // A second entry whose MR is still open stays in the manifest.
    fs::write(
        w.consumer.join("swl.toml"),
        "[inputs.lib]\nrepo = \"swan-lake-common\"\nmr = 1\n\n[inputs.extra]\nrepo = \"swan-lake-common\"\nmr = 2\n",
    )
    .unwrap();
    w.api.set("swan-lake-common", 2, "open", &head, None);
    w.git(&w.consumer, &["commit", "-qam", "swl: manifest"]);
    let before = w.git(&w.consumer, &["rev-parse", "HEAD"]);
    let lock_before = fs::read(w.consumer.join("flake.lock")).unwrap();

    // Open: nothing lands.
    let out = w.swl(&w.consumer, &["finalize"], &[]);
    failed(
        &out,
        1,
        "lib (swan-lake-common#1): stays: the MR is still open",
    );

    // Merged on the forge's master, but not promoted to `current` yet.
    let forge = w.forge_repo("swan-lake-common");
    w.git(&forge, &["update-ref", "refs/heads/master", &head]);
    w.api
        .set("swan-lake-common", 1, "merged", &head, Some(&head));
    let out = w.swl(&w.consumer, &["finalize", "--wait", "--timeout", "0"], &[]);
    failed(&out, 1, "promotion or the mirror is pending");
    assert_eq!(w.git(&w.consumer, &["rev-parse", "HEAD"]), before);
    assert_eq!(
        fs::read(w.consumer.join("flake.lock")).unwrap(),
        lock_before
    );

    // Uncommitted changes to the lock or manifest are refused.
    fs::write(w.consumer.join("swl.toml"), "").unwrap();
    failed(
        &w.swl(&w.consumer, &["finalize"], &[]),
        2,
        "commit or discard",
    );
    w.git(&w.consumer, &["checkout", "swl.toml"]);

    // Promoted while `--wait` polls: one commit relocks lib and drops its
    // entry.
    let out = thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(std::time::Duration::from_secs(2));
            w.git(&forge, &["update-ref", "refs/heads/current", &head]);
        });
        let wait = ["finalize", "--wait", "--timeout", "120", "--interval", "1"];
        w.swl(&w.consumer, &wait, &[])
    });
    let out = stdout(&out);
    assert!(
        out.contains("not promoted yet; checking again in 1s"),
        "{out}"
    );
    assert!(out.contains("lib (swan-lake-common#1): lands"), "{out}");
    assert!(
        out.contains("extra (swan-lake-common#2): stays: the MR is still open"),
        "{out}"
    );
    assert!(out.contains("1 entry remain"), "{out}");
    // The partial landing passes the MR's check by rule (i).
    let check = ["check", "--event", "mr", "--base", "origin/master"];
    let out_check = stdout(&w.swl(&w.consumer, &check, &[]));
    assert!(
        out_check.contains(&format!(
            "lib: {} lands: merged as",
            w.mention("swan-lake-common", 1)
        )),
        "{out_check}"
    );
    assert!(out_check.contains("MR checks passed"), "{out_check}");
    assert_eq!(w.git(&w.consumer, &["rev-parse", "HEAD~1"]), before);
    assert_eq!(
        w.git(&w.consumer, &["log", "-1", "--format=%s"]),
        "swl: land swan-lake-common#1 (lib)"
    );
    assert_eq!(
        w.git(&w.consumer, &["show", "--format=", "--name-only", "HEAD"]),
        "flake.lock\nswl.toml"
    );
    assert_eq!(w.git(&w.consumer, &["status", "--porcelain"]), "");
    let lock: serde_json::Value =
        serde_json::from_slice(&fs::read(w.consumer.join("flake.lock")).unwrap()).unwrap();
    assert_eq!(lock["nodes"]["lib"]["locked"]["rev"], head.as_str());
    assert_eq!(lock["nodes"]["lib"]["original"]["ref"], "current");
    // Only lib was relocked: extra, at the same repo and ref, is unchanged.
    let old: serde_json::Value = serde_json::from_slice(&lock_before).unwrap();
    assert_eq!(lock["nodes"]["extra"], old["nodes"]["extra"]);
    let manifest = fs::read_to_string(w.consumer.join("swl.toml")).unwrap();
    assert!(!manifest.contains("[inputs.lib]") && manifest.contains("[inputs.extra]"));
    assert_eq!(w.eval_value(&w.base_path), "consumer-2+c2");

    // Nothing else has landed: no commit.
    let after = w.git(&w.consumer, &["rev-parse", "HEAD"]);
    failed(
        &w.swl(&w.consumer, &["finalize"], &[]),
        1,
        "nothing has landed",
    );
    assert_eq!(w.git(&w.consumer, &["rev-parse", "HEAD"]), after);

    // The last entry lands; the file goes away and the follow-up is the
    // push to master.
    w.api
        .set("swan-lake-common", 2, "merged", &head, Some(&head));
    let out = stdout(&w.swl(&w.consumer, &["finalize"], &[]));
    assert!(out.contains("check accepts the landing"), "{out}");
    assert!(!w.consumer.join("swl.toml").exists());
    let out_check = stdout(&w.swl(&w.consumer, &check, &[]));
    assert!(
        out_check.contains(&format!(
            "extra: {} lands",
            w.mention("swan-lake-common", 2)
        )),
        "{out_check}"
    );
    // An entry dropped unmerged leaves its input to a forward move.
    w.api.set("swan-lake-common", 2, "open", &head, None);
    let out_check = stdout(&w.swl(&w.consumer, &check, &[]));
    assert!(
        out_check.contains(&format!(
            "extra: {} was removed from swl.toml but is open: not a landing",
            w.mention("swan-lake-common", 2)
        )),
        "{out_check}"
    );
    // Merged as a commit the new rev does not have: not landed.
    let elsewhere = "f".repeat(40);
    w.api
        .set("swan-lake-common", 2, "merged", &head, Some(&elsewhere));
    failed(
        &w.swl(&w.consumer, &check, &[]),
        1,
        &format!(
            "extra: {}: its merge commit ffffffffffff is not in",
            w.mention("swan-lake-common", 2)
        ),
    );
    w.api
        .set("swan-lake-common", 2, "merged", &head, Some(&head));
    // The owner's tamper: a narHash below the landed input.
    let tampered = tamper_nested_hash(&w.consumer);
    w.git(&w.consumer, &["commit", "-qam", "tamper"]);
    failed(
        &w.swl(&w.consumer, &check, &[]),
        1,
        &format!(
            "flake.lock is not what nix locks for extra, lib at the new revisions: it differs at {tampered}"
        ),
    );
    w.git(&w.consumer, &["reset", "-q", "--hard", "HEAD~1"]);
    assert_eq!(
        w.git(&w.consumer, &["show", "--format=", "--name-only", "HEAD"]),
        "flake.lock\nswl.toml"
    );
    let lock: serde_json::Value =
        serde_json::from_slice(&fs::read(w.consumer.join("flake.lock")).unwrap()).unwrap();
    assert_eq!(lock["nodes"]["extra"]["locked"]["rev"], head.as_str());
    let out = stdout(&w.swl(&w.consumer, &["finalize"], &[]));
    assert!(out.contains("nothing to finalize"), "{out}");

    // An empty swl.toml is not landed: it should be removed.
    fs::write(w.consumer.join("swl.toml"), "").unwrap();
    w.git(&w.consumer, &["add", "swl.toml"]);
    w.git(&w.consumer, &["commit", "-qm", "empty manifest"]);
    failed(&w.swl(&w.consumer, &["finalize"], &[]), 1, "has no entries");
}

/// Changes the narHash of the consumer lock's `lib/zwanenzang` node, below
/// a root input, as the owner's repro did; returns that input path.
fn tamper_nested_hash(consumer: &Path) -> String {
    let path = consumer.join("flake.lock");
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let key = lock["nodes"]["lib"]["inputs"]["zwanenzang"]
        .as_str()
        .unwrap()
        .to_string();
    lock["nodes"][&key]["locked"]["narHash"] =
        "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into();
    fs::write(&path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
    "lib/zwanenzang (its locked)".into()
}

#[test]
fn check_accepts_forward_moves_and_refuses_backwards() {
    let w = World::new("forward");
    // `current` moves on: c2 on the forge, as a promotion would.
    w.git(&w.common, &["push", "-q", "origin", "HEAD:current"]);
    stdout(&w.nix(&w.consumer, &["flake", "update", "lib"]));
    w.git(&w.consumer, &["commit", "-qam", "lib: bump"]);
    let bump = w.git(&w.consumer, &["rev-parse", "HEAD"]);
    let check = ["check", "--event", "mr", "--base", "origin/master"];
    // A root input follows into the moved one, as in swan-lake.
    let lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(w.consumer.join("flake.lock")).unwrap()).unwrap();
    assert_eq!(
        lock["nodes"]["root"]["inputs"]["zwanenzang"],
        serde_json::json!(["lib", "zwanenzang"])
    );
    let out = stdout(&w.swl(&w.consumer, &check, &[]));
    assert!(out.contains("lib: forward move "), "{out}");
    assert!(out.contains("is in current of file://"), "{out}");

    // Back to the old rev, against the bump as the base: backwards.
    w.git(
        &w.consumer,
        &["checkout", "-q", "HEAD~1", "--", "flake.lock"],
    );
    w.git(&w.consumer, &["commit", "-qam", "lib: back"]);
    failed(
        &w.swl(
            &w.consumer,
            &["check", "--event", "mr", "--base", &bump],
            &[],
        ),
        1,
        "is not a forward move",
    );

    // The bump with a change to lib's declaration: separate MRs.
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);
    let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
    fs::write(
        w.consumer.join("flake.nix"),
        flake.replacen("{\n", "{\n  inputs.lib.flake = true;\n", 1),
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "lib: declare flake"]);
    failed(
        &w.swl(&w.consumer, &check, &[]),
        1,
        "flake.nix changes the declaration of lib; change the declaration and the lock in separate MRs",
    );
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);

    // A nested node below the bumped input that nix would not lock so.
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);
    let tampered = tamper_nested_hash(&w.consumer);
    w.git(&w.consumer, &["commit", "-qam", "tamper"]);
    failed(
        &w.swl(&w.consumer, &check, &[]),
        1,
        &format!("it differs at {tampered}"),
    );

    // A forward rev with another ref is another source.
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);
    let side = w.root.join("side");
    w.git(
        &w.root,
        &[
            "clone",
            "-q",
            &w.forge_repo("swan-lake-common").display().to_string(),
            "side",
        ],
    );
    w.git(&side, &["checkout", "-q", "origin/current"]);
    fs::write(side.join("value.txt"), "c3").unwrap();
    w.git(&side, &["commit", "-qam", "c3"]);
    w.git(&side, &["push", "-q", "origin", "HEAD:refs/heads/side"]);
    let c3 = w.git(&side, &["rev-parse", "HEAD"]);
    let url = format!(
        "git+file://{}?ref=side",
        w.forge_repo("swan-lake-common").display()
    );
    stdout(&w.nix(
        &w.consumer,
        &["flake", "lock", "--override-input", "lib", &url],
    ));
    let lock = fs::read_to_string(w.consumer.join("flake.lock")).unwrap();
    assert!(lock.contains(&c3), "{lock}");
    w.git(&w.consumer, &["commit", "-qam", "lib: side"]);
    let out = w.swl(
        &w.consumer,
        &["check", "--event", "mr", "--base", &bump],
        &[],
    );
    failed(&out, 1, "lib: its locked source");

    // Forward on the same source, but a rev the declared branch lacks.
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(w.consumer.join("flake.lock")).unwrap()).unwrap();
    lock["nodes"]["lib"]["locked"]["rev"] = c3.clone().into();
    fs::write(
        w.consumer.join("flake.lock"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "lib: c3"]);
    let out = w.swl(
        &w.consumer,
        &["check", "--event", "mr", "--base", &bump],
        &[],
    );
    failed(&out, 1, "is not in current of file://");

    // An input added to the lock is not a move.
    w.git(&w.consumer, &["reset", "-q", "--hard", &bump]);
    let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
    let new_input = format!(
        "  inputs.newin.url = \"git+file://{}/binarin/zwanenzang\";\n",
        w.forge.display()
    );
    fs::write(
        w.consumer.join("flake.nix"),
        flake.replacen("{\n", &format!("{{\n{new_input}"), 1),
    )
    .unwrap();
    stdout(&w.nix(&w.consumer, &["flake", "lock"]));
    w.git(&w.consumer, &["commit", "-qam", "newin"]);
    failed(
        &w.swl(
            &w.consumer,
            &["check", "--event", "mr", "--base", &bump],
            &[],
        ),
        1,
        "newin: the root input was added",
    );
}

/// An input moved from a `swan-lake-current…` fork branch to the
/// `swan-lake-next…` one of the same suffix, as an experiment pins its
/// forks, passes `check` on an MR, and fails it on master.
#[test]
fn check_accepts_a_fork_input_moved_onto_an_experiments_branch_on_an_mr_only() {
    let w = World::new("fork-swap");
    w.git(
        &w.common,
        &[
            "push",
            "-q",
            "origin",
            "refs/remotes/origin/master:refs/heads/swan-lake-current/x",
            "feature:refs/heads/swan-lake-next/x",
            "feature:refs/heads/swan-lake-next/y",
        ],
    );
    let url = format!("git+file://{}/binarin/swan-lake-common", w.forge.display());
    let declare = |r: &str| {
        let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
        let mut lines: Vec<String> = flake.lines().map(str::to_string).collect();
        let lib = lines
            .iter_mut()
            .find(|l| l.contains("inputs.lib.url"))
            .unwrap();
        *lib = format!("  inputs.lib.url = \"{url}?ref={r}\";");
        fs::write(w.consumer.join("flake.nix"), lines.join("\n") + "\n").unwrap();
        stdout(&w.nix(&w.consumer, &["flake", "lock"]));
        w.git(&w.consumer, &["commit", "-qam", &format!("lib at {r}")]);
        w.git(&w.consumer, &["rev-parse", "HEAD"])
    };
    let base = declare("swan-lake-current/x");
    let moved = declare("swan-lake-next/x");
    let check = ["check", "--event", "mr", "--base", &base];
    let out = stdout(&w.swl(&w.consumer, &check, &[]));
    assert!(
        out.contains("lib: moved from swan-lake-current/x to swan-lake-next/x of file://"),
        "{out}"
    );
    assert!(out.contains("is in swan-lake-next/x of file://"), "{out}");
    assert!(out.contains("MR checks passed"), "{out}");

    // On master, the same lock fails.
    failed(
        &w.swl(&w.consumer, &["check", "--event", "master"], &[]),
        1,
        "master declares lib at swan-lake-next/x in flake.lock",
    );

    // Another suffix is another source.
    w.git(&w.consumer, &["reset", "-q", "--hard", &base]);
    declare("swan-lake-next/y");
    failed(
        &w.swl(&w.consumer, &check, &[]),
        1,
        "lib: its original changed in flake.lock",
    );

    // A rev outside the newly declared branch.
    w.git(&w.consumer, &["reset", "-q", "--hard", &moved]);
    let side = w.root.join("side");
    w.git(
        &w.root,
        &[
            "clone",
            "-q",
            &w.forge_repo("swan-lake-common").display().to_string(),
            "side",
        ],
    );
    fs::write(side.join("value.txt"), "c3").unwrap();
    w.git(&side, &["commit", "-qam", "c3"]);
    w.git(&side, &["push", "-q", "origin", "HEAD:refs/heads/side"]);
    let c3 = w.git(&side, &["rev-parse", "HEAD"]);
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(w.consumer.join("flake.lock")).unwrap()).unwrap();
    lock["nodes"]["lib"]["locked"]["rev"] = c3.clone().into();
    fs::write(
        w.consumer.join("flake.lock"),
        serde_json::to_string_pretty(&lock).unwrap(),
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "lib: c3"]);
    failed(
        &w.swl(&w.consumer, &check, &[]),
        1,
        &format!("lib: {} is not in swan-lake-next/x of file://", &c3[..12]),
    );
}

/// Merge commits, as merge trains put on master, pass `check`: on master,
/// on an MR whose branch merged its base and whose base has merges, and as
/// the new rev of a forward move.
#[test]
fn check_accepts_merge_commits_on_master_on_an_mr_and_in_a_forward_move() {
    let w = World::new("merges");
    // Common's `current` moves by a merge of c2 (`feature`) onto it, as a
    // train lands.
    let forge_common = w.forge_repo("swan-lake-common").display().to_string();
    w.git(&w.common, &["checkout", "-qb", "train", "origin/current"]);
    w.git(
        &w.common,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge swan-lake-common#1: c2",
            "feature",
        ],
    );
    w.git(&w.common, &["push", "-q", &forge_common, "HEAD:current"]);
    let merge = w.git(&w.common, &["rev-parse", "HEAD"]);
    assert_eq!(
        w.git(&w.common, &["rev-list", "--count", "--merges", "HEAD^!"]),
        "1"
    );
    // The consumer's master gets a train of its own: a merge of `feat`.
    w.git(&w.consumer, &["checkout", "-qb", "train", "origin/master"]);
    w.git(
        &w.consumer,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge swan-lake#2: consumer-2",
            "feat",
        ],
    );
    let master = w.git(&w.consumer, &["rev-parse", "HEAD"]);
    let out = stdout(&w.swl(&w.consumer, &["check", "--event", "master"], &[]));
    assert!(out.contains("master checks passed"), "{out}");
    // An MR off the old master that merged the new one, then moved lib
    // forward to common's merge commit: against that master, a forward
    // move.
    w.git(&w.consumer, &["checkout", "-qb", "bump", "origin/master"]);
    fs::write(w.consumer.join("other.txt"), "other").unwrap();
    w.git(&w.consumer, &["add", "other.txt"]);
    w.git(&w.consumer, &["commit", "-qm", "other"]);
    w.git(
        &w.consumer,
        &["merge", "-q", "--no-ff", "-m", "Merge master", &master],
    );
    stdout(&w.nix(&w.consumer, &["flake", "update", "lib"]));
    w.git(&w.consumer, &["commit", "-qam", "lib: bump"]);
    let lock = fs::read_to_string(w.consumer.join("flake.lock")).unwrap();
    assert!(lock.contains(&merge), "{lock}");
    let check = ["check", "--event", "mr", "--base", &master];
    let out = stdout(&w.swl(&w.consumer, &check, &[]));
    assert!(out.contains("lib: forward move "), "{out}");
    assert!(out.contains(&format!("-> {}", &merge[..12])), "{out}");
    assert!(out.contains("MR checks passed"), "{out}");
}

/// `check` evaluates the MR's flake.nix in restricted mode: it reads
/// nothing outside the repo, and sees no environment.
#[test]
fn check_evaluates_flake_nix_restricted() {
    let w = World::new("restricted");
    let secret = w.root.join("secret.txt");
    fs::write(&secret, "git+file:///nowhere").unwrap();
    let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
    fs::write(
        w.consumer.join("flake.nix"),
        flake.replacen(
            "{\n",
            &format!(
                "{{\n  inputs.newin.url = builtins.readFile {};\n",
                secret.display()
            ),
            1,
        ),
    )
    .unwrap();
    fs::write(
        w.consumer.join("swl.toml"),
        "[inputs.newin]\nrepo = \"swan-lake-common\"\nmr = 1\n",
    )
    .unwrap();
    w.git(&w.consumer, &["add", "-A"]);
    w.git(&w.consumer, &["commit", "-qm", "newin"]);
    failed(
        &w.swl(
            &w.consumer,
            &["check", "--event", "mr", "--base", "origin/master"],
            &[("SWL_GITHUB_TOKEN", "gh-secret")],
        ),
        2,
        "forbidden in restricted mode",
    );
}

/// A flake reference from the MR's flake.nix is parsed as a string, never
/// evaluated as Nix code.
#[test]
fn check_never_interpolates_a_flake_reference() {
    let w = World::new("interpolate");
    let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
    fs::write(
        w.consumer.join("flake.nix"),
        flake.replacen(
            "{\n",
            "{\n  inputs.newin.url = \"github:binarin/x\\${builtins.toString 1}\";\n",
            1,
        ),
    )
    .unwrap();
    fs::write(
        w.consumer.join("swl.toml"),
        "[inputs.newin]\nrepo = \"x1\"\nmr = 1\n",
    )
    .unwrap();
    w.git(&w.consumer, &["add", "-A"]);
    w.git(&w.consumer, &["commit", "-qm", "newin"]);
    let out = w.swl(
        &w.consumer,
        &["check", "--event", "mr", "--base", "origin/master"],
        &[],
    );
    failed(
        &out,
        2,
        "parsing the flake reference \"github:binarin/x${builtins.toString 1}\"",
    );
    assert!(!text(&out).contains("github:binarin/x1"), "{}", text(&out));
}

/// The review's attack on a landing that adds an input: its `original` is
/// the entry's repo, its `locked` source another repo.
#[test]
fn check_refuses_an_added_input_locked_elsewhere() {
    let w = World::new("added-elsewhere");
    let zw = w.forge_repo("zwanenzang");
    let zw_head = w.git(&zw, &["rev-parse", "master"]);
    let flake = fs::read_to_string(w.consumer.join("flake.nix")).unwrap();
    fs::write(
        w.consumer.join("flake.nix"),
        flake.replacen(
            "{\n",
            &format!(
                "{{\n  inputs.zwnext.url = \"git+file://{}\";\n",
                zw.display()
            ),
            1,
        ),
    )
    .unwrap();
    stdout(&w.nix(&w.consumer, &["flake", "lock"]));
    // Locked to another repo of the forge, at a rev of its own.
    let path = w.consumer.join("flake.lock");
    let mut lock: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let elsewhere = w.forge_repo("swan-lake-common");
    lock["nodes"]["zwnext"]["locked"]["url"] = format!("file://{}", elsewhere.display()).into();
    lock["nodes"]["zwnext"]["locked"]["rev"] = w.git(&elsewhere, &["rev-parse", "master"]).into();
    fs::write(&path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
    fs::write(
        w.consumer.join("swl.toml"),
        "[inputs.zwnext]\nrepo = \"zwanenzang\"\nmr = 5\n",
    )
    .unwrap();
    w.git(&w.consumer, &["add", "-A"]);
    w.git(&w.consumer, &["commit", "-qm", "zwnext"]);
    w.git(&w.consumer, &["rm", "-q", "swl.toml"]);
    w.git(&w.consumer, &["commit", "-qm", "landed, supposedly"]);
    w.api
        .set("zwanenzang", 5, "merged", &zw_head, Some(&zw_head));
    failed(
        &w.swl(
            &w.consumer,
            &["check", "--event", "mr", "--base", "origin/master"],
            &[],
        ),
        1,
        "zwnext: the new input is not the repo \"zwanenzang\"",
    );
}

#[test]
fn publish_refuses_the_base_branch_and_lock_changes() {
    let w = World::new("publish-refusals");
    let ws = w.ws.display().to_string();
    let publish = ["publish", "--workspace", &ws, "swan-lake"];
    let forge_common = w.forge_repo("swan-lake-common");
    let common_master = w.git(&forge_common, &["rev-parse", "master"]);
    let consumer_master = w.git(&w.forge_repo("swan-lake"), &["rev-parse", "master"]);

    // Without an fj login, refused before anything is pushed.
    let no_login = w.root.join("no-keys.json");
    failed(
        &w.swl(
            &w.root,
            &publish,
            &[("SWL_FJ_KEYS", no_login.to_str().unwrap())],
        ),
        2,
        "run fj auth login",
    );

    // A shared checkout on its base branch, with a local commit.
    w.git(&w.common, &["checkout", "-q", "master"]);
    fs::write(w.common.join("value.txt"), "on master").unwrap();
    w.git(&w.common, &["commit", "-qam", "on master"]);
    failed(
        &w.swl(&w.root, &publish, &[]),
        2,
        "master is the base branch",
    );
    w.git(&w.common, &["checkout", "-q", "feature"]);

    // The consumer on its base branch, with a local commit.
    w.git(&w.consumer, &["checkout", "-q", "master"]);
    fs::write(w.consumer.join("value.txt"), "on master").unwrap();
    w.git(&w.consumer, &["commit", "-qam", "on master"]);
    failed(
        &w.swl(&w.root, &publish, &[]),
        2,
        "master is the base branch",
    );
    w.git(&w.consumer, &["checkout", "-q", "feat"]);

    // A consumer branch that changes flake.lock, such as a local partial
    // finalize commit.
    let lock = fs::read_to_string(w.consumer.join("flake.lock")).unwrap();
    fs::write(
        w.consumer.join("flake.lock"),
        lock.replace("\"version\": 7", "\"version\":  7"),
    )
    .unwrap();
    w.git(&w.consumer, &["commit", "-qam", "touch the lock"]);
    failed(
        &w.swl(&w.root, &publish, &[]),
        2,
        "must not change flake.lock",
    );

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
    assert_eq!(w.creates(), 0, "{:?}", w.api.writes());
}

#[test]
fn finalize_lands_a_nested_entry_through_its_parent() {
    let w = World::new("nested");
    let zw_forge = w.forge_repo("zwanenzang");
    let common_forge = w.forge_repo("swan-lake-common");
    fs::write(
        w.consumer.join("swl.toml"),
        "[inputs.\"lib/zwanenzang\"]\nrepo = \"zwanenzang\"\nmr = 1\n",
    )
    .unwrap();
    w.git(&w.consumer, &["add", "swl.toml"]);
    w.git(&w.consumer, &["commit", "-qm", "swl: manifest"]);

    // The zwanenzang MR, merged and promoted in zwanenzang.
    let zw = w.root.join("zw-work");
    w.git(
        &w.root,
        &["clone", "-q", &zw_forge.display().to_string(), "zw-work"],
    );
    fs::write(zw.join("value.txt"), "z2").unwrap();
    w.git(&zw, &["commit", "-qam", "zw: z2"]);
    let z2 = w.git(&zw, &["rev-parse", "HEAD"]);
    w.git(
        &zw,
        &["push", "-q", "origin", "HEAD:master", "HEAD:current"],
    );
    w.api.set("zwanenzang", 1, "open", &z2, None);
    // CI refuses the nested entry, which belongs in common's own swl.toml.
    let mr = ["check", "--event", "mr", "--base", "origin/master"];
    failed(
        &w.swl(&w.consumer, &mr, &[]),
        1,
        "swl.toml names lib/zwanenzang = zwanenzang#1, a nested entry: name it in the swl.toml \
         of lib's MR instead, as zwanenzang",
    );
    w.api.set("zwanenzang", 1, "merged", &z2, Some(&z2));

    // Common has not bumped it yet: nothing lands.
    let out = w.swl(&w.consumer, &["finalize"], &[]);
    failed(&out, 1, "promotion or the mirror is pending");

    // Common bumps and promotes it: the consumer relocks lib.
    let common = w.root.join("common-work");
    w.git(
        &w.root,
        &[
            "clone",
            "-q",
            &common_forge.display().to_string(),
            "common-work",
        ],
    );
    stdout(&w.nix(&common, &["flake", "update", "zwanenzang"]));
    w.git(&common, &["commit", "-qam", "zwanenzang: bump"]);
    w.git(
        &common,
        &["push", "-q", "origin", "HEAD:master", "HEAD:current"],
    );
    let out = stdout(&w.swl(&w.consumer, &["finalize"], &[]));
    assert!(
        out.contains("lib/zwanenzang (zwanenzang#1): lands"),
        "{out}"
    );
    assert!(!w.consumer.join("swl.toml").exists());
    let lock: serde_json::Value =
        serde_json::from_slice(&fs::read(w.consumer.join("flake.lock")).unwrap()).unwrap();
    let lib_zw = lock["nodes"]["lib"]["inputs"]["zwanenzang"]
        .as_str()
        .unwrap();
    assert_eq!(lock["nodes"][lib_zw]["locked"]["rev"], z2.as_str());
    let mut c = Command::new("nix");
    w.env(&mut c, &w.base_path);
    let out = c
        .current_dir(&w.consumer)
        .args(["eval", "--raw", ".#zw"])
        .output()
        .unwrap();
    assert_eq!(stdout(&out), "z2");
}

#[test]
fn publish_refuses_a_branch_whose_mr_merged_without_its_commits() {
    let w = World::new("publish-merged");
    let ws = w.ws.display().to_string();
    let publish = ["publish", "--workspace", &ws, "swan-lake"];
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
        w.api.responses.lock().unwrap().insert(
            format!("/api/v1/repos/binarin/{repo}/pulls/{n}"),
            body.to_string(),
        );
    };
    // Common's feature was merged as rebased elsewhere: master has its
    // change, not its commit.
    let elsewhere = w.root.join("elsewhere");
    let forge_common = w.forge_repo("swan-lake-common");
    w.git(
        &w.root,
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
    let out = w.swl(&w.root, &publish, &[]);
    failed(
        &out,
        2,
        &format!(
            "swan-lake-common@lib: {}, the MR of feature, is merged (as {}), and feature is not \
             on origin any more; HEAD has commits outside origin/master that the merge does not \
             have (as they were before a rebase), so publishing would open a new MR for landed \
             work: remove the workspace, or put new work on a new branch",
            w.mention("swan-lake-common", 4),
            &rebased[..12]
        ),
    );
    w.api.responses.lock().unwrap().clear();

    // Likewise the consumer's branch, merged as a later commit of master.
    let consumer_master = w.git(&w.forge_repo("swan-lake"), &["rev-parse", "master"]);
    let consumer_elsewhere = w.root.join("consumer-elsewhere");
    w.git(
        &w.root,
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
        &w.swl(&w.root, &publish, &[]),
        2,
        &format!(
            "swan-lake: {}, the MR of feat, is merged (as {}), and feat is not on origin any more",
            w.mention("swan-lake", 5),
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
    assert_eq!(w.creates(), 0, "{:?}", w.api.writes());

    // A merged MR whose merge HEAD has: the branch is new work after it.
    merged("swan-lake", 5, "feat", &consumer_master);
    w.api
        .responses
        .lock()
        .unwrap()
        .remove("/api/v1/repos/binarin/swan-lake-common/pulls/4");
    w.git(&w.common, &["rebase", "-q", "origin/master"]);
    stdout(&w.swl(&w.root, &publish, &[]));
    assert_eq!(
        w.git(&w.forge_repo("swan-lake"), &["rev-parse", "feat"]),
        w.git(&w.consumer, &["rev-parse", "HEAD"])
    );

    // A branch whose HEAD is in the base has no commits that the merge
    // lacks: not refused, though its MR merged as a later commit of master.
    merged("swan-lake", 6, "at-base", &later);
    w.git(&w.consumer, &["switch", "-qc", "at-base", &consumer_master]);
    let out = stdout(&w.swl(&w.root, &publish, &[]));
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
    let out = w.swl(&w.root, &publish, &[]);
    stdout(&out);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(&format!(
            "warning: swan-lake: {}, the MR of unknown#merge, is merged as 111111111111, which is \
             not known here: whether HEAD has it is unknown",
            w.mention("swan-lake", 7)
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
    let ws = w.ws.display().to_string();
    // The forge refuses the consumer's push, which comes after common's
    // steps and the consumer's manifest.
    let hook = w.forge_repo("swan-lake").join("hooks/pre-receive");
    fs::write(
        &hook,
        "#!/bin/sh\necho 'push refused by the test' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let out = w.swl(&w.root, &["publish", "--workspace", &ws, "swan-lake"], &[]);
    failed(&out, 2, "push refused by the test");
    // The open section is closed on stdout; the error is on stderr only.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.ends_with(&format!(
            "swl publish: swan-lake\n├─ committed swl.toml: {}\n╵\n",
            w.mention("swan-lake-common", 1)
        )),
        "{}",
        text(&out)
    );
    assert!(!stdout.contains("push refused"), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("swl: git -C "), "{}", text(&out));
    assert!(!stderr.contains('╵'), "{}", text(&out));
}
