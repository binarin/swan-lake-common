//! `swl fork` on a disposable forge with a fake GitHub: fork and upstream
//! repos as local bare repos (a fork borrows its parent's objects, as on
//! GitHub), reached through `SWL_GITHUB_GIT`, and a fake API that answers
//! a repo's parent, compares, and writes branches (`git/refs`) as GitHub
//! does. `set` creates, fast-forwards, refuses a move that is not one, a
//! rev outside its ref and a branch that is not a fork branch, follows a
//! tag, and waits for the owner without a token or when GitHub refuses;
//! `set --auto` is a dry run without a fork named, writes with `--apply` or
//! a named fork, follows the config's tag exception, and leaves a patched
//! branch and a missing one (exit 3); `promote` creates, fast-forwards and
//! refuses; `cleanup` deletes what no base lock references (also through
//! common's lock at the revs the bases lock it at, and nested nodes) and
//! leaves the rest, refuses the branch of an open MR, and refuses to judge
//! when a configured repo's base cannot be read.

mod support;

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Output,
    sync::{Arc, Mutex},
    thread,
};

use serde_json::{Value, json};
use support::{Forge, TOKEN, failed, git_in, stdout, text};

const COMMON: &str = "swan-lake-common";
const NIXPKGS: &str = "binarin/nixpkgs";
const HM: &str = "binarin/home-manager";

fn short(rev: &str) -> &str {
    &rev[..12]
}

/// GitHub's API over the bare repos `<root>/<owner>/<repo>.git`: `GET
/// /repos/{o}/{r}` (with its parent), the compare API, and branch writes
/// (`POST .../git/refs`, `PATCH .../git/refs/heads/{branch}` with `force`),
/// which need the token and answer 422 as GitHub does.
#[derive(Clone, Default)]
struct FakeGitHub {
    port: u16,
    root: PathBuf,
    parents: Arc<Mutex<BTreeMap<String, String>>>,
    /// Writes answer 403, as for a token that may not write.
    refuse: Arc<Mutex<bool>>,
    /// `METHOD path body` of each write.
    writes: Arc<Mutex<Vec<String>>>,
}

impl FakeGitHub {
    fn start(root: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Self {
            port: listener.local_addr().unwrap().port(),
            root,
            ..Default::default()
        };
        let server = api.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                reader.read_line(&mut request).ok();
                let (mut auth, mut length) = (None, 0);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("authorization") {
                            auth = Some(v.trim().to_string());
                        } else if k.eq_ignore_ascii_case("content-length") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).ok();
                let body = String::from_utf8_lossy(&body).into_owned();
                let mut words = request.split_whitespace();
                let method = words.next().unwrap_or("").to_string();
                let path = words.next().unwrap_or("").to_string();
                let (status, answer) = server.answer(&method, &path, auth.as_deref(), &body);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        api
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn git(&self, slug: &str, args: &[&str]) -> Option<String> {
        git_in(&self.root.join(format!("{slug}.git")), args)
    }

    fn answer(&self, method: &str, path: &str, auth: Option<&str>, body: &str) -> (String, String) {
        let reply = |status: &str, message: &str| {
            (
                status.to_string(),
                json!({ "message": message }).to_string(),
            )
        };
        let Some(rest) = path.strip_prefix("/repos/") else {
            return reply("404 Not Found", "Not Found");
        };
        let mut parts = rest.splitn(3, '/');
        let (owner, repo, tail) = (
            parts.next().unwrap_or(""),
            parts.next().unwrap_or(""),
            parts.next().unwrap_or(""),
        );
        let slug = format!("{owner}/{repo}");
        if !self.root.join(format!("{slug}.git")).is_dir() {
            return reply("404 Not Found", "Not Found");
        }
        if method != "GET" {
            if auth != Some(&format!("token {TOKEN}")) {
                return reply("401 Unauthorized", "Requires authentication");
            }
            self.writes
                .lock()
                .unwrap()
                .push(format!("{method} {path} {body}"));
            if *self.refuse.lock().unwrap() {
                return reply(
                    "403 Forbidden",
                    "Resource not accessible by personal access token",
                );
            }
            return self.write(method, &slug, tail, body);
        }
        if tail.is_empty() {
            let mut v = json!({ "full_name": slug, "default_branch": "master" });
            if let Some(p) = self.parents.lock().unwrap().get(&slug) {
                v["parent"] = json!({ "full_name": p });
            }
            return ("200 OK".into(), v.to_string());
        }
        if let Some(range) = tail.strip_prefix("compare/") {
            let range = range.split('?').next().unwrap_or("");
            let (base, head) = range.split_once("...").unwrap_or(("", ""));
            let resolve = |r: &str| {
                self.git(
                    &slug,
                    &["rev-parse", "--verify", "-q", &format!("{r}^{{commit}}")],
                )
            };
            let (Some(base), Some(head)) = (resolve(base), resolve(head)) else {
                return reply("404 Not Found", "Not Found");
            };
            let anc = |a: &str, b: &str| {
                self.git(&slug, &["merge-base", "--is-ancestor", a, b])
                    .is_some()
            };
            let status = if base == head {
                "identical"
            } else if anc(&base, &head) {
                "ahead"
            } else if anc(&head, &base) {
                "behind"
            } else {
                "diverged"
            };
            return ("200 OK".into(), json!({ "status": status }).to_string());
        }
        reply("404 Not Found", "Not Found")
    }

    fn write(&self, method: &str, slug: &str, tail: &str, body: &str) -> (String, String) {
        let reply = |status: &str, message: &str| {
            (
                status.to_string(),
                json!({ "message": message }).to_string(),
            )
        };
        let req: Value = serde_json::from_str(body).unwrap_or_default();
        let sha = req["sha"].as_str().unwrap_or("").to_string();
        let known = self
            .git(slug, &["cat-file", "-e", &format!("{sha}^{{commit}}")])
            .is_some();
        let (refname, old) = match (method, tail) {
            ("POST", "git/refs") => {
                let refname = req["ref"].as_str().unwrap_or("").to_string();
                if self
                    .git(slug, &["rev-parse", "--verify", "-q", &refname])
                    .is_some()
                {
                    return reply("422 Unprocessable Entity", "Reference already exists");
                }
                (refname, None)
            }
            ("PATCH", t) if t.starts_with("git/refs/heads/") => {
                let refname = t.strip_prefix("git/").unwrap().to_string();
                let Some(old) = self.git(slug, &["rev-parse", "--verify", "-q", &refname]) else {
                    return reply("422 Unprocessable Entity", "Reference does not exist");
                };
                (refname, Some(old))
            }
            _ => return reply("404 Not Found", "Not Found"),
        };
        if !known {
            return reply("422 Unprocessable Entity", "Object does not exist");
        }
        if let Some(old) = &old
            && req["force"] != json!(true)
            && self
                .git(slug, &["merge-base", "--is-ancestor", old, &sha])
                .is_none()
        {
            return reply("422 Unprocessable Entity", "Update is not a fast forward");
        }
        self.git(slug, &["update-ref", &refname, &sha]).unwrap();
        let code = if old.is_some() {
            "200 OK"
        } else {
            "201 Created"
        };
        (
            code.into(),
            json!({ "ref": refname, "object": { "sha": sha } }).to_string(),
        )
    }
}

struct T {
    f: Forge,
    gh: FakeGitHub,
    github: PathBuf,
}

impl T {
    /// The forge (common, swan-lake) and on GitHub NixOS/nixpkgs,
    /// nix-community/home-manager and their forks binarin/nixpkgs and
    /// binarin/home-manager.
    fn new(name: &str) -> Self {
        let f = Forge::new(name);
        let github = f.root.join("github");
        let gh = FakeGitHub::start(github.clone());
        let t = Self { f, gh, github };
        t.repo("NixOS/nixpkgs", None);
        t.repo("nix-community/home-manager", None);
        t.repo(NIXPKGS, Some("NixOS/nixpkgs"));
        t.repo(HM, Some("nix-community/home-manager"));
        t
    }

    fn path(&self, slug: &str) -> PathBuf {
        self.github.join(format!("{slug}.git"))
    }

    /// A bare repo; a fork borrows its parent's objects, as on GitHub.
    fn repo(&self, slug: &str, parent: Option<&str>) {
        let dir = self.path(slug);
        self.f.git(
            &self.f.root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "master",
                &dir.display().to_string(),
            ],
        );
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

    /// A new commit on `branch` of `slug` (on its head, else a root commit).
    fn commit(&self, slug: &str, branch: &str, msg: &str) -> String {
        let dir = self.path(slug);
        let tree = self.f.git(&dir, &["mktree"]);
        let refname = format!("refs/heads/{branch}");
        let parent = self.head(slug, branch);
        let mut args = vec!["commit-tree", &tree, "-m", msg];
        if let Some(p) = &parent {
            args.extend(["-p", p]);
        }
        let sha = self.f.git(&dir, &args);
        self.f.git(&dir, &["update-ref", &refname, &sha]);
        sha
    }

    fn set_ref(&self, slug: &str, refname: &str, sha: &str) {
        self.f.git(&self.path(slug), &["update-ref", refname, sha]);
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

    fn refs(&self, slug: &str) -> String {
        self.f.git(&self.path(slug), &["for-each-ref"])
    }

    fn swl(&self, args: &[&str], token: bool) -> Output {
        let git = format!("file://{}", self.github.display());
        let mut env = vec![("SWL_GITHUB_API", self.gh.base()), ("SWL_GITHUB_GIT", git)];
        if token {
            env.push(("SWL_GITHUB_TOKEN", TOKEN.to_string()));
        }
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let out = self.f.swl_env(&self.f.root, args, &env);
        assert!(!text(&out).contains(TOKEN), "{}", text(&out));
        out
    }

    /// Commits `lock` as `flake.lock` on `branch` of `repo` on the forge
    /// (a new branch starts at master).
    fn push_lock(&self, repo: &str, branch: &str, lock: &Value, name: &str) {
        let dir = self.f.clone_elsewhere(repo, name);
        if self
            .f
            .git(
                &dir,
                &["ls-remote", "origin", &format!("refs/heads/{branch}")],
            )
            .is_empty()
        {
            self.f.git(&dir, &["checkout", "-qb", branch]);
        } else {
            self.f.git(&dir, &["checkout", "-q", branch]);
        }
        fs::write(
            dir.join("flake.lock"),
            serde_json::to_string_pretty(lock).unwrap(),
        )
        .unwrap();
        self.f
            .git(&dir, &["commit", "-qam", &format!("lock {name}")]);
        self.f
            .git(&dir, &["push", "-q", "origin", &format!("HEAD:{branch}")]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The lock of `repo`'s master on the forge.
    fn forge_lock(&self, repo: &str) -> Value {
        let text = self
            .f
            .git(&self.f.forge_repo(repo), &["show", "master:flake.lock"]);
        serde_json::from_str(&text).unwrap()
    }

    fn config(&self, extra: &str) {
        let path = self.f.root.join("repos.toml");
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str(extra);
        fs::write(path, text).unwrap();
    }
}

/// A lock node of a GitHub fork branch.
fn fork_node(slug: &str, branch: &str, rev: &str) -> Value {
    let (owner, repo) = slug.split_once('/').unwrap();
    json!({
        "locked": { "type": "github", "owner": owner, "repo": repo, "rev": rev, "lastModified": 1, "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=" },
        "original": { "type": "github", "owner": owner, "repo": repo, "ref": branch },
    })
}

/// Common's lock with these root inputs (name, node).
fn common_lock(inputs: &[(&str, Value)]) -> Value {
    let mut nodes = serde_json::Map::new();
    let mut root = serde_json::Map::new();
    for (name, node) in inputs {
        nodes.insert(name.to_string(), node.clone());
        root.insert(name.to_string(), json!(name));
    }
    nodes.insert("root".into(), json!({ "inputs": root }));
    json!({ "nodes": nodes, "root": "root", "version": 7 })
}

#[test]
fn set_creates_fast_forwards_and_refuses() {
    let t = T::new("fork-set");
    let u05 = t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05");
    let u1 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11 beta1");
    let next = "swan-lake-next/nixos-26.11";

    // Created at the upstream ref's head, checked with ls-remote.
    let log = stdout(&t.swl(&["fork", "set", NIXPKGS, next, "nixos-26.11"], true));
    assert!(
        log.contains(&format!(
            "swl fork set: binarin/nixpkgs {next}\n├─ create {next} at {} (NixOS/nixpkgs nixos-26.11)\n└─ created {next} at {} (ls-remote shows it)",
            short(&u1),
            short(&u1)
        )),
        "{log}"
    );
    assert_eq!(t.head(NIXPKGS, next).as_deref(), Some(u1.as_str()));
    assert!(t.gh.writes.lock().unwrap()[0].starts_with("POST /repos/binarin/nixpkgs/git/refs "));

    // Upstream moves: a dry run plans, writes nothing.
    let u2 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11 beta2");
    let log = stdout(&t.swl(
        &["fork", "set", "--dry-run", NIXPKGS, next, "nixos-26.11"],
        true,
    ));
    assert!(
        log.contains(&format!(
            "├─ would fast-forward {next} {} -> {} (NixOS/nixpkgs nixos-26.11)\n│  gh api -X PATCH repos/binarin/nixpkgs/git/refs/heads/{next} -f sha={u2} -F force=false",
            short(&u1),
            short(&u2)
        )),
        "{log}"
    );
    assert!(
        log.ends_with("swl fork set: dry run, nothing was written"),
        "{log}"
    );
    assert_eq!(t.head(NIXPKGS, next).as_deref(), Some(u1.as_str()));

    // Without a token, the write waits for the owner, with the command.
    let out = t.swl(&["fork", "set", NIXPKGS, next, "nixos-26.11"], false);
    failed(
        &out,
        3,
        &format!(
            "└─ waits for the owner: fast-forward {next} {} -> {} (NixOS/nixpkgs nixos-26.11): gh api -X PATCH repos/binarin/nixpkgs/git/refs/heads/{next} -f sha={u2} -F force=false (or rerun with SWL_GITHUB_TOKEN",
            short(&u1),
            short(&u2)
        ),
    );
    // So does a token that GitHub refuses.
    *t.gh.refuse.lock().unwrap() = true;
    let out = t.swl(&["fork", "set", NIXPKGS, next, "nixos-26.11"], true);
    failed(
        &out,
        3,
        "(GitHub refused it: HTTP 403 Resource not accessible by personal access token)",
    );
    *t.gh.refuse.lock().unwrap() = false;
    assert_eq!(t.head(NIXPKGS, next).as_deref(), Some(u1.as_str()));

    // With one, it fast-forwards; a rerun has nothing to do.
    let log = stdout(&t.swl(&["fork", "set", NIXPKGS, next, "nixos-26.11"], true));
    assert!(
        log.contains(&format!(
            "└─ fast-forwarded {next} at {} (ls-remote shows it)",
            short(&u2)
        )),
        "{log}"
    );
    assert!(log.ends_with("swl fork set: done"), "{log}");
    assert_eq!(t.head(NIXPKGS, next).as_deref(), Some(u2.as_str()));
    let log = stdout(&t.swl(&["fork", "set", NIXPKGS, next, "nixos-26.11"], true));
    assert!(
        log.contains(&format!("└─ {next} is at {} already", short(&u2))),
        "{log}"
    );
    assert!(log.ends_with("swl fork set: nothing to do"), "{log}");

    // An older rev of the ref is not a fast-forward: refused, for the owner.
    let at = format!("nixos-26.11@{u1}");
    let out = t.swl(&["fork", "set", NIXPKGS, next, &at], true);
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: {next} is left at {}: {} of NixOS/nixpkgs nixos-26.11 at {} does not descend from it",
            short(&u2),
            short(&u1),
            short(&u1)
        ),
    );
    // A rev outside the ref is an error.
    let at = format!("nixos-26.11@{u05}");
    let out = t.swl(&["fork", "set", NIXPKGS, next, &at], true);
    failed(
        &out,
        2,
        &format!(
            "{} is not in NixOS/nixpkgs nixos-26.11 (at {})",
            short(&u05),
            short(&u2)
        ),
    );
    assert_eq!(t.head(NIXPKGS, next).as_deref(), Some(u2.as_str()));
    // Only the branches common points at, and an experiment's.
    let out = t.swl(&["fork", "set", NIXPKGS, "master", "nixos-26.11"], true);
    failed(&out, 2, "\"master\" is not a fork branch swl sets");

    // A rev of the ref creates a branch there; a tag (annotated, peeled)
    // is a ref too; a bare repo name names a fork that common declares.
    let unstable = "swan-lake-next/nixpkgs-unstable";
    let at = format!("nixos-26.11@{u1}");
    stdout(&t.swl(&["fork", "set", NIXPKGS, unstable, &at], true));
    assert_eq!(t.head(NIXPKGS, unstable).as_deref(), Some(u1.as_str()));
    t.f.git(
        &t.path("NixOS/nixpkgs"),
        &["tag", "-a", "-m", "beta", "26.11-beta", &u1],
    );
    t.push_lock(
        COMMON,
        "master",
        &common_lock(&[(
            "nixpkgs",
            fork_node(NIXPKGS, "swan-lake-current/nixos-26.05", &u05),
        )]),
        "c-master",
    );
    let log = stdout(&t.swl(
        &[
            "fork",
            "set",
            "nixpkgs",
            "swan-lake-next/beta",
            "26.11-beta",
        ],
        true,
    ));
    assert!(
        log.contains(&format!(
            "create swan-lake-next/beta at {} (NixOS/nixpkgs tag 26.11-beta)",
            short(&u1)
        )),
        "{log}"
    );
    assert_eq!(
        t.head(NIXPKGS, "swan-lake-next/beta").as_deref(),
        Some(u1.as_str())
    );

    // GitHub does not know a commit outside the fork's network: an
    // upstream that the config names, which is not the fork's parent.
    let foreign = t.commit("nix-community/home-manager", "master", "hm");
    t.config("[forks.\"binarin/nixpkgs\".branches.\"swan-lake-next/odd\"]\nupstream = \"nix-community/home-manager\"\n");
    let out = t.swl(
        &["fork", "set", NIXPKGS, "swan-lake-next/odd", "master"],
        true,
    );
    failed(
        &out,
        3,
        &format!("GitHub does not know {foreign} in binarin/nixpkgs"),
    );
}

#[test]
fn auto_follows_upstream_and_leaves_what_it_cannot_move() {
    let t = T::new("fork-auto");
    let u05 = t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05 a");
    let unstable = t.commit("NixOS/nixpkgs", "nixpkgs-unstable", "unstable a");
    let h1 = t.commit("nix-community/home-manager", "master", "hm a");
    t.commit("nix-community/home-manager", "release-26.11", "hm 26.11");
    let tag9 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11.9");
    t.f.git(&t.path("NixOS/nixpkgs"), &["tag", "26.11.9", &tag9]);
    let cur05 = "swan-lake-current/nixos-26.05";
    let cur_unstable = "swan-lake-current/nixpkgs-unstable";
    let next = "swan-lake-next/nixos-26.11";
    t.set_ref(NIXPKGS, &format!("refs/heads/{cur05}"), &u05);
    t.set_ref(NIXPKGS, &format!("refs/heads/{next}"), &tag9);
    t.set_ref(HM, "refs/heads/swan-lake-current", &h1);
    // The fork's unstable branch carries a patch.
    t.set_ref(NIXPKGS, &format!("refs/heads/{cur_unstable}"), &unstable);
    let patched = t.commit(NIXPKGS, cur_unstable, "our patch");

    // Common's master declares the current branches; the experiment that
    // swan-lake locks as common-next declares nixos-26.11 (by tag, as the
    // config says) and a home-manager branch that does not exist.
    t.push_lock(
        COMMON,
        "master",
        &common_lock(&[
            ("nixpkgs", fork_node(NIXPKGS, cur05, &u05)),
            (
                "nixpkgs-unstable",
                fork_node(NIXPKGS, cur_unstable, &patched),
            ),
            ("home-manager", fork_node(HM, "swan-lake-current", &h1)),
        ]),
        "c-master",
    );
    t.push_lock(
        COMMON,
        "sl-0108-exp",
        &common_lock(&[
            ("nixpkgs", fork_node(NIXPKGS, next, &tag9)),
            (
                "home-manager",
                fork_node(HM, "swan-lake-next/release-26.11", &h1),
            ),
        ]),
        "c-exp",
    );
    let mut lock = t.forge_lock("swan-lake");
    let mut exp = lock["nodes"]["lib"].clone();
    exp["original"]["ref"] = "sl-0108-exp".into();
    exp["locked"]["ref"] = "sl-0108-exp".into();
    lock["nodes"]["common-next"] = exp;
    lock["nodes"]["root"]["inputs"]["common-next"] = "common-next".into();
    t.push_lock("swan-lake", "master", &lock, "sl-master");
    t.config("[forks.\"binarin/nixpkgs\".branches.\"swan-lake-next/nixos-26.11\"]\nfollow = \"tag:26.11.*\"\n");

    // Upstream moves on everywhere.
    let u05b = t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05 b");
    let unstable_b = t.commit("NixOS/nixpkgs", "nixpkgs-unstable", "unstable b");
    let h2 = t.commit("nix-community/home-manager", "master", "hm b");
    let tag10 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11.10");
    t.f.git(&t.path("NixOS/nixpkgs"), &["tag", "26.11.10", &tag10]);
    t.commit("NixOS/nixpkgs", "nixos-26.11", "past the tag");
    let refs = (t.refs(NIXPKGS), t.refs(HM));

    // No fork named: a dry run, also with a token.
    let log = stdout(&t.swl(&["fork", "set", "--auto"], true));
    for want in [
        "swl fork set: common\n".to_string(),
        "binarin/nixpkgs swan-lake-current/nixos-26.05".to_string(),
        "├─ experiment sl-0108-exp".to_string(),
        "(swan-lake's common-next) declares:".to_string(),
        "with no fork named, swl fork set --auto writes only with --apply".to_string(),
        format!("would fast-forward {cur05} {} -> {} (NixOS/nixpkgs nixos-26.05)", short(&u05), short(&u05b)),
        format!("would fast-forward swan-lake-current {} -> {} (nix-community/home-manager default branch)", short(&h1), short(&h2)),
        format!("would fast-forward {next} {} -> {} (NixOS/nixpkgs tag 26.11.10)", short(&tag9), short(&tag10)),
        format!(
            "waits for the owner: {cur_unstable} is left at {}: NixOS/nixpkgs nixpkgs-unstable at {} does not descend from it",
            short(&patched),
            short(&unstable_b)
        ),
        "waits for the owner: swan-lake-next/release-26.11 is not on binarin/home-manager, and swl fork set --auto creates no branch".to_string(),
        "swl fork set: dry run, nothing was written".to_string(),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    assert_eq!((t.refs(NIXPKGS), t.refs(HM)), refs);
    assert!(t.gh.writes.lock().unwrap().is_empty());

    // A named fork is written.
    let out = t.swl(&["fork", "set", "--auto", "home-manager"], true);
    failed(
        &out,
        3,
        "swan-lake-next/release-26.11 is not on binarin/home-manager",
    );
    assert_eq!(
        t.head(HM, "swan-lake-current").as_deref(),
        Some(h2.as_str())
    );
    assert_eq!(t.refs(NIXPKGS), refs.0);

    // --apply writes them all; the patched branch is left, the others move.
    let out = t.swl(&["fork", "set", "--auto", "--apply"], true);
    failed(
        &out,
        3,
        &format!(
            "{cur_unstable} is left at {}: NixOS/nixpkgs nixpkgs-unstable at {}",
            short(&patched),
            short(&unstable_b)
        ),
    );
    let log = text(&out);
    assert!(
        log.contains(&format!(
            "fast-forwarded {cur05} at {} (ls-remote shows it)",
            short(&u05b)
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "fast-forwarded {next} at {} (ls-remote shows it)",
            short(&tag10)
        )),
        "{log}"
    );
    assert_eq!(t.head(NIXPKGS, cur05).as_deref(), Some(u05b.as_str()));
    assert_eq!(t.head(NIXPKGS, next).as_deref(), Some(tag10.as_str()));
    assert_eq!(
        t.head(NIXPKGS, cur_unstable).as_deref(),
        Some(patched.as_str())
    );
    assert!(t.head(HM, "swan-lake-next/release-26.11").is_none());
    assert!(
        t.gh.writes
            .lock()
            .unwrap()
            .iter()
            .all(|w| w.starts_with("PATCH "))
    );

    // A fork that common does not declare is an error.
    let out = t.swl(&["fork", "set", "--auto", "binarin/disko"], true);
    failed(
        &out,
        2,
        "binarin/disko is not a fork that common declares a branch of",
    );
}

#[test]
fn promote_and_cleanup() {
    let t = T::new("fork-promote");
    let u05 = t.commit("NixOS/nixpkgs", "nixos-26.05", "26.05");
    let n1 = t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11 a");
    t.commit("NixOS/nixpkgs", "nixos-26.11", "26.11 b");
    let un1 = t.commit("NixOS/nixpkgs", "nixpkgs-unstable", "unstable a");
    let un2 = t.commit("NixOS/nixpkgs", "nixpkgs-unstable", "unstable b");
    let h1 = t.commit("nix-community/home-manager", "master", "hm a");
    let h2 = t.commit("nix-community/home-manager", "master", "hm b");
    // The forks: current branches of 26.05, unstable (patched) and
    // home-manager master (behind); the experiment's next branches.
    let cur05 = "swan-lake-current/nixos-26.05";
    t.set_ref(NIXPKGS, &format!("refs/heads/{cur05}"), &u05);
    t.set_ref(
        NIXPKGS,
        "refs/heads/swan-lake-current/nixpkgs-unstable",
        &un1,
    );
    let patched = t.commit(NIXPKGS, "swan-lake-current/nixpkgs-unstable", "our patch");
    t.set_ref(HM, "refs/heads/swan-lake-current/master", &h1);
    t.set_ref(NIXPKGS, "refs/heads/swan-lake-next/nixos-26.11", &n1);
    t.set_ref(NIXPKGS, "refs/heads/swan-lake-next/nixpkgs-unstable", &un2);
    t.set_ref(HM, "refs/heads/swan-lake-next/master", &h2);

    t.push_lock(
        COMMON,
        "master",
        &common_lock(&[
            ("nixpkgs", fork_node(NIXPKGS, cur05, &u05)),
            (
                "nixpkgs-unstable",
                fork_node(NIXPKGS, "swan-lake-current/nixpkgs-unstable", &patched),
            ),
            (
                "home-manager",
                fork_node(HM, "swan-lake-current/master", &h1),
            ),
        ]),
        "c-master",
    );
    t.push_lock(
        COMMON,
        "sl-0108-exp",
        &common_lock(&[
            (
                "nixpkgs",
                fork_node(NIXPKGS, "swan-lake-next/nixos-26.11", &n1),
            ),
            (
                "nixpkgs-unstable",
                fork_node(NIXPKGS, "swan-lake-next/nixpkgs-unstable", &un2),
            ),
            ("home-manager", fork_node(HM, "swan-lake-next/master", &h2)),
        ]),
        "c-exp",
    );
    t.f.commit_on_forge(COMMON, "sl-0099-old", "an old experiment");
    t.f.commit_on_forge(COMMON, "sl-0098-open", "an experiment in review");
    let open_head =
        t.f.git(&t.f.forge_repo(COMMON), &["rev-parse", "sl-0098-open"]);
    t.f.api
        .set_pr(COMMON, 7, "open", "sl-0098-open", &open_head, None);
    // swan-lake's base locks the experiment as common-next (at its head,
    // whose lock declares the next branches), common's nixpkgs 26.05
    // through common, and home-manager's next branch as a nested node of
    // common-next; a consumer that `follows` common-next's nixpkgs has no
    // such node for it.
    let exp_head =
        t.f.git(&t.f.forge_repo(COMMON), &["rev-parse", "sl-0108-exp"]);
    let mut lock = t.forge_lock("swan-lake");
    let mut exp = lock["nodes"]["lib"].clone();
    exp["original"]["ref"] = "sl-0108-exp".into();
    exp["locked"]["ref"] = "sl-0108-exp".into();
    exp["locked"]["rev"] = exp_head.clone().into();
    lock["nodes"]["common-next"] = exp;
    lock["nodes"]["root"]["inputs"]["common-next"] = "common-next".into();
    lock["nodes"]["nixpkgs_2"] = fork_node(NIXPKGS, cur05, &u05);
    lock["nodes"]["home-manager_2"] = fork_node(HM, "swan-lake-next/master", &h2);
    t.push_lock("swan-lake", "master", &lock, "sl-master");
    // A next branch that nothing references any more.
    let stale = "swan-lake-next/nixos-26.05";
    t.set_ref(NIXPKGS, &format!("refs/heads/{stale}"), &u05);

    // Promotion: a dry run plans each branch.
    let refs = (t.refs(NIXPKGS), t.refs(HM));
    let log = stdout(&t.swl(
        &["fork", "promote", "--dry-run", "origin/sl-0108-exp"],
        true,
    ));
    for want in [
        format!(
            "would create swan-lake-current/nixos-26.11 at {}",
            short(&n1)
        ),
        format!(
            "would fast-forward swan-lake-current/master {} -> {}",
            short(&h1),
            short(&h2)
        ),
        format!(
            "waits for the owner: swan-lake-current/nixpkgs-unstable is left at {}",
            short(&patched)
        ),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    assert_eq!((t.refs(NIXPKGS), t.refs(HM)), refs);

    // A run creates and fast-forwards at the locked revs, not the next
    // branches' heads, and leaves the patched one for the owner.
    let out = t.swl(&["fork", "promote", "origin/sl-0108-exp"], true);
    failed(
        &out,
        3,
        &format!(
            "swan-lake-current/nixpkgs-unstable is left at {}: swan-lake-common",
            short(&patched)
        ),
    );
    assert_eq!(
        t.head(NIXPKGS, "swan-lake-current/nixos-26.11").as_deref(),
        Some(n1.as_str())
    );
    assert_eq!(
        t.head(HM, "swan-lake-current/master").as_deref(),
        Some(h2.as_str())
    );
    assert_eq!(
        t.head(NIXPKGS, "swan-lake-current/nixpkgs-unstable")
            .as_deref(),
        Some(patched.as_str())
    );

    // Cleanup: what a base lock references is left: 26.05 by common's
    // master and swan-lake's base, the experiment's next branches by
    // common's lock at the rev swan-lake locks common-next at (and
    // home-manager's also by its nested node), the experiment by
    // swan-lake's common-next. The rest is deleted.
    let common_src = t.f.source(COMMON).display().to_string();
    let sl_head =
        t.f.git(&t.f.forge_repo("swan-lake"), &["rev-parse", "master"]);
    let c_head = t.f.git(&t.f.forge_repo(COMMON), &["rev-parse", "master"]);
    let stale_head = t.head(NIXPKGS, stale).unwrap();
    let old_head =
        t.f.git(&t.f.forge_repo(COMMON), &["rev-parse", "sl-0099-old"]);
    let cleanup = |dry: bool| {
        let mut args = vec!["fork", "cleanup"];
        if dry {
            args.push("--dry-run");
        }
        args.extend([
            "binarin/nixpkgs:swan-lake-current/nixos-26.05",
            "binarin/nixpkgs:swan-lake-next/nixos-26.11",
            "binarin/home-manager:swan-lake-next/master",
            "binarin/nixpkgs:swan-lake-next/nixos-26.05",
            "binarin/nixpkgs:swan-lake-next/gone",
            "--common-branch",
            "sl-0108-exp",
            "--common-branch",
            "sl-0099-old",
        ]);
        t.swl(&args, false)
    };
    let (sl, c, e) = (short(&sl_head), short(&c_head), short(&exp_head));
    let log = stdout(&cleanup(true));
    for want in [
        format!("swl fork cleanup: references\n├─ the locks read: swan-lake-common master {c},"),
        format!("swan-lake master {sl},"),
        format!("swan-lake-common {e} (swan-lake master {sl}'s common-next)"),
        format!(
            "└─ swan-lake-current/nixos-26.05 is referenced by swan-lake-common master {c} \
             (nixpkgs); swan-lake master {sl} (nixpkgs_2): left for a later run"
        ),
        format!(
            "└─ swan-lake-next/nixos-26.11 is referenced by swan-lake-common {e} (swan-lake master \
             {sl}'s common-next) (nixpkgs): left for a later run"
        ),
        format!(
            "└─ swan-lake-next/master is referenced by swan-lake master {sl} (home-manager_2); \
             swan-lake-common {e} (swan-lake master {sl}'s common-next) (home-manager): left"
        ),
        format!(
            "├─ would delete {stale} at {}\n│  git -C {common_src} push \
             --force-with-lease=refs/heads/{stale}:{stale_head} file://",
            short(&stale_head)
        ),
        "└─ swan-lake-next/gone is not on binarin/nixpkgs: gone already".to_string(),
        format!(
            "└─ sl-0108-exp is referenced by swan-lake master {sl} (common-next): left for a later \
             run"
        ),
        format!(
            "├─ would delete sl-0099-old at {}\n│  git -C {common_src} push \
             --force-with-lease=refs/heads/sl-0099-old:{old_head} origin --delete \
             refs/heads/sl-0099-old",
            short(&old_head)
        ),
    ] {
        assert!(log.contains(&want), "{want:?} in\n{log}");
    }
    assert!(t.head(NIXPKGS, stale).is_some());

    // A refused deletion waits for the owner, with the command; the others
    // go on.
    let hook = t.path(NIXPKGS).join("hooks/pre-receive");
    fs::write(&hook, "#!/bin/sh\necho protected >&2\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let out = cleanup(false);
    failed(
        &out,
        3,
        &format!(
            "waits for the owner: delete {stale} at {}: git -C {common_src} push \
             --force-with-lease=",
            short(&stale_head)
        ),
    );
    assert!(
        text(&out).contains("(the push failed: remote: protected;"),
        "{}",
        text(&out)
    );
    assert!(
        text(&out).contains("└─ deleted sl-0099-old"),
        "{}",
        text(&out)
    );
    let branches = |name: &str| {
        t.f.git(&t.f.forge_repo(COMMON), &["branch", "--list", name])
    };
    assert!(branches("sl-0099-old").is_empty());
    assert!(t.head(NIXPKGS, stale).is_some());
    fs::remove_file(&hook).unwrap();
    let log = stdout(&cleanup(false));
    assert!(log.contains(&format!("└─ deleted {stale}")), "{log}");
    assert!(
        log.contains("└─ sl-0099-old is not on origin: gone already"),
        "{log}"
    );
    assert!(t.head(NIXPKGS, stale).is_none());
    for (slug, branch) in [
        (NIXPKGS, cur05),
        (NIXPKGS, "swan-lake-next/nixos-26.11"),
        (HM, "swan-lake-next/master"),
    ] {
        assert!(t.head(slug, branch).is_some(), "{slug} {branch}");
    }
    assert!(!branches("sl-0108-exp").is_empty());

    // The branch of an open MR is refused.
    let out = t.swl(
        &["fork", "cleanup", "--common-branch", "sl-0098-open"],
        false,
    );
    failed(
        &out,
        2,
        "sl-0098-open is the head of the open MR swan-lake-common#7: swl deletes the branch of a \
         merged or closed MR only",
    );
    assert!(!branches("sl-0098-open").is_empty());

    // Only the branches swl owns.
    let out = t.swl(
        &[
            "fork",
            "cleanup",
            "binarin/nixpkgs:master",
            "--common-branch",
            "current",
        ],
        false,
    );
    failed(
        &out,
        2,
        "master: swl deletes only the swan-lake-next/* and swan-lake-current/* branches of a fork",
    );
    failed(
        &out,
        2,
        "current: swl deletes only experiment branches of swan-lake-common",
    );

    // A configured repo whose base cannot be read might be a consumer:
    // cleanup refuses to judge without it.
    t.config(&format!(
        "[repos.elsewhere]\nsource = \"{common_src}\"\nbase = \"upstream/master\"\n"
    ));
    let out = t.swl(&["fork", "cleanup", &format!("{NIXPKGS}:{stale}")], false);
    failed(
        &out,
        2,
        "cannot read every configured repo's base lock, so what references a branch is not known: \
         elsewhere: its base upstream/master names no remote of",
    );
}
