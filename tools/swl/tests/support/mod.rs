//! A disposable forge for the workspace tests (`ws add`, `start`, `status`):
//! bare "forge" repos reached by `git+file:`, a bare source per repo whose
//! `origin` is the forge repo (as in `repos.toml`), and a fake forge API (a
//! local HTTP server) whose private repos answer only with a token. Offline,
//! with real git and Nix; set SWL_TEST_NIX_STORE to use a store in a scratch
//! directory, as the package check does inside the build sandbox.

#![allow(dead_code)]

pub mod github;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread,
};

/// Common pins zwanenzang at its default branch, like the real common.
pub const COMMON_FLAKE: &str = r#"{
  inputs.zwanenzang.url = "git+file://@FORGE@/binarin/zwanenzang";
  outputs = { self, zwanenzang }: {
    value = builtins.readFile ./value.txt;
    zw = zwanenzang.value;
  };
}
"#;

pub const ZW_FLAKE: &str = r#"{
  outputs = { self }: {
    value = builtins.readFile ./value.txt;
  };
}
"#;

/// The consumer pins common's promotion branch `current`, like
/// `swan-lake-current`, as `lib`.
pub const CONSUMER_FLAKE: &str = r#"{
  inputs.lib.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
  outputs = { self, lib, ... }: {
    value = builtins.readFile ./value.txt + "+" + lib.value;
  };
}
"#;

/// The consumer with an experiment input of common, `common-next`, at
/// common's branch `next`, besides `lib`.
pub const NEXT_FLAKE: &str = r#"{
  inputs.lib.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=current";
  inputs.common-next.url = "git+file://@FORGE@/binarin/swan-lake-common?ref=next";
  outputs = { self, lib, ... }: {
    value = builtins.readFile ./value.txt + "+" + lib.value;
  };
}
"#;

/// Swl's version in common, which swl's merge driver `swl-version` merges.
pub const VERSION_FILE: &str = "tools/swl/version.nix";

/// Common's `.gitattributes`, which names swl's merge driver for
/// [`VERSION_FILE`].
pub const VERSION_ATTRIBUTES: &str = "tools/swl/version.nix merge=swl-version\n";

/// [`VERSION_FILE`] at the change `number` of `timestamp`.
pub fn version_nix(number: u64, timestamp: &str) -> String {
    format!(
        "# swl's version.\n{{\n  changeNumber = {number};\n  changeTimestamp = \"{timestamp}\";\n}}\n"
    )
}

/// The token the fake API wants for private repos.
pub const TOKEN: &str = "test-token-0123";

/// The path and Authorization header of each request.
type SeenAuth = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// One request to the fake API.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub auth: Option<String>,
    pub body: String,
}

/// What the fake answers to the next merge request of an MR. Without one
/// programmed it answers as Forgejo 17 does: a request with
/// `merge_when_checks_succeed` is scheduled ([`MergeReply::Schedule`]), also
/// when the checks are green already; one without merges now, as Forgejo's
/// merge does, which deletes a pending schedule.
#[derive(Clone, Debug)]
pub enum MergeReply {
    /// Merges now, as Forgejo's fast-forward-only merge does: the base
    /// branch moves to the head, the head branch is deleted (unless the
    /// request keeps it, `delete_branch_after_merge: false`), the MR is
    /// merged. 409 when the head is not the asked `head_commit_id`; 500
    /// with an empty message, as Forgejo 17 answers, when it is not a
    /// fast-forward of master.
    MergeNow,
    /// 201: scheduled to merge when checks succeed (409 "already scheduled"
    /// when it is). As on Forgejo, only a later status event
    /// ([`FakeApi::set_status`] with `success`) merges it; checks green
    /// already leave it scheduled.
    Schedule,
    /// Scheduled as [`MergeReply::Schedule`], while the head's checks turn
    /// green without a status event that would merge it: the race of CI
    /// finishing as the merge is scheduled.
    ScheduleAsChecksTurnGreen,
    /// Master gets a new commit, then the merge is answered as
    /// [`MergeReply::MergeNow`]: the race of the base moving as the merge is
    /// requested.
    BaseMovesFirst,
    /// Any other answer.
    Status(u16, String),
}

/// GET responses by path; anything else is 404. Paths under a private repo
/// answer only with `Authorization: token TOKEN`, as Forgejo does; any other
/// token is a 401. Writes (`PATCH .../pulls/N` for the title, the body and
/// the state, `POST
/// .../pulls` to open an MR, `POST .../pulls/N/merge`, `DELETE
/// .../pulls/N/merge` to cancel a scheduled merge) need the token, and
/// merges answer as programmed with [`FakeApi::on_merge`]; marking an MR
/// merged by hand (`manually-merged`) answers as Forgejo does. Actions runs
/// ([`FakeApi::add_run`]) are listed (`GET .../actions/runs`) and cancelled
/// (`POST .../actions/runs/{id}/cancel`) as Forgejo 17 does. Jobs
/// ([`FakeApi::set_job`]) can be read and rerun too.
#[derive(Clone, Default)]
pub struct FakeApi {
    pub port: u16,
    pub responses: Arc<Mutex<BTreeMap<String, String>>>,
    pub private: Arc<Mutex<BTreeSet<String>>>,
    pub seen_auth: SeenAuth,
    pub requests: Arc<Mutex<Vec<Seen>>>,
    pub merge_replies: Arc<Mutex<BTreeMap<String, VecDeque<MergeReply>>>>,
    /// The MRs (API paths) whose merge is scheduled for when checks succeed.
    pub scheduled: Arc<Mutex<BTreeSet<String>>>,
    /// The MRs (API paths) whose merge, now or scheduled, keeps their head
    /// branch: requested with `delete_branch_after_merge: false`.
    pub keep_branch: Arc<Mutex<BTreeSet<String>>>,
    /// The forge's bare repos, `<forge>/binarin/<repo>`, for merges and,
    /// with `follow_pull_refs`, the heads of open MRs.
    pub forge: Arc<Mutex<Option<PathBuf>>>,
    pub follow_pull_refs: Arc<Mutex<bool>>,
    /// Repos whose reads answer this HTTP status, with [`FakeApi::fail_reads`].
    pub failing: Arc<Mutex<BTreeMap<String, u16>>>,
    /// The paths whose next reads answer 500, and how many of them, with
    /// [`FakeApi::fail_next_reads`].
    pub failing_next: Arc<Mutex<BTreeMap<String, usize>>>,
    /// The MRs (API paths) that the list of open MRs leaves out, with
    /// [`FakeApi::unlist_until_open`].
    pub unlisted: Arc<Mutex<BTreeSet<String>>>,
    /// The MRs (API paths) that the user may not close, with
    /// [`FakeApi::refuse_close`].
    pub unclosable: Arc<Mutex<BTreeSet<String>>>,
    /// The MRs (API paths) whose reopening answers 500, with
    /// [`FakeApi::fail_reopen`].
    pub unreopenable: Arc<Mutex<BTreeSet<String>>>,
    /// The repos whose settings do not allow marking an MR merged by hand,
    /// with [`FakeApi::refuse_manual_merge`].
    pub no_manual_merge: Arc<Mutex<BTreeSet<String>>>,
    /// The MRs (API paths) whose next markings answer 409, and how many of
    /// them, with [`FakeApi::lag_manual_merge`].
    pub lagging_manual_merge: Arc<Mutex<BTreeMap<String, usize>>>,
    /// The Actions runs of each repo, as the API lists them.
    pub runs: Arc<Mutex<BTreeMap<String, Vec<serde_json::Value>>>>,
    /// The repos whose runs the user may not cancel, with
    /// [`FakeApi::refuse_cancel`].
    pub uncancellable: Arc<Mutex<BTreeSet<String>>>,
    /// Repos whose list of runs answers this HTTP status, with
    /// [`FakeApi::fail_run_lists`].
    pub failing_run_lists: Arc<Mutex<BTreeMap<String, u16>>>,
    /// How long the answer to a GET of a path takes, with
    /// [`FakeApi::delay`].
    pub delays: Arc<Mutex<BTreeMap<String, std::time::Duration>>>,
    /// The path of each delayed GET, when it came, and its delay.
    pub delayed: Arc<Mutex<Vec<(String, std::time::Instant, std::time::Duration)>>>,
    /// What each MR or issue (`<repo>#<n>`) depends on.
    pub dependencies: Dependencies,
    /// The repos whose dependencies the user may not set.
    pub undependable: Arc<Mutex<BTreeSet<String>>>,
    /// The login that `GET /user` answers for the token, if any.
    pub user: Arc<Mutex<Option<String>>>,
}

type Dependencies = Arc<Mutex<BTreeMap<String, Vec<(String, u64)>>>>;

/// The `n` of a path `…/<repo>/issues/<n>/dependencies`, with or without a
/// query.
fn dependencies_of(path: &str, repo: &str) -> Option<u64> {
    path.split('?')
        .next()?
        .strip_prefix(&format!("/api/v1/repos/binarin/{repo}/issues/"))?
        .strip_suffix("/dependencies")?
        .parse()
        .ok()
}

/// A pre-receive hook of a forge repo that takes AGit pushes as Forgejo
/// does ([`Forge::agit`]): a push as `FAKE_FORGE_USER` (a user without
/// write access) to a branch is refused with Forgejo's message; a push to
/// `refs/for/<base>/<topic>` of a commit the base has is refused, any other
/// is noted with its pusher and push options in `agit/`, for the fake API
/// to open or update the MR of ([`FakeApi::sync_agit`]).
const AGIT_PRE_RECEIVE: &str = r#"#!/bin/sh
while read old new ref; do
  case "$ref" in
  refs/heads/*)
    if [ -n "$FAKE_FORGE_USER" ]; then
      echo "Forgejo: User '$FAKE_FORGE_USER' is not allowed to push to branch '${ref#refs/heads/}' in 'binarin/repo'." >&2
      exit 1
    fi
    ;;
  refs/for/*)
    rest=${ref#refs/for/}
    base=${rest%%/*}
    if git merge-base --is-ancestor "$new" "refs/heads/$base"; then
      echo "Forgejo: The target branch already contains this commit" >&2
      exit 1
    fi
    mkdir -p agit
    {
      echo "pusher=${FAKE_FORGE_USER:-binarin}"
      echo "ref=$ref"
      echo "new=$new"
      i=0
      while [ "$i" -lt "${GIT_PUSH_OPTION_COUNT:-0}" ]; do
        eval "echo \"\$GIT_PUSH_OPTION_$i\""
        i=$((i + 1))
      done
    } > "agit/$new"
    ;;
  esac
done
"#;

/// `s` decoded from base64 (RFC 4648); `None` when it is not.
pub fn base64_decode(s: &str) -> Option<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut n = 0;
    let mut out = Vec::new();
    for c in s.trim_end_matches('=').bytes() {
        bits = bits << 6 | ALPHABET.iter().position(|a| *a == c)? as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A run of `workflow` for MR `n` at `sha` (event `pull_request`), as
/// Forgejo 17 lists it: `status` `waiting`, `running`, `success`, ….
pub fn mr_run(id: u64, workflow: &str, status: &str, n: u64, sha: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "title": "t",
        "workflow_id": workflow,
        "event": "pull_request",
        "status": status,
        "prettyref": format!("#{n}"),
        "commit_sha": sha,
    })
}

/// [`mr_run`] started by a push to the MR's branch (`synchronize`):
/// listed as a `pull_request` run, but, as on Forgejo 17, not matched by
/// the list's `event=pull_request` filter.
pub fn mr_sync_run(id: u64, workflow: &str, status: &str, n: u64, sha: &str) -> serde_json::Value {
    let mut run = mr_run(id, workflow, status, n, sha);
    run["trigger_event"] = "pull_request_sync".into();
    run
}

/// A URL path segment percent-decoded, as Forgejo routes it.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let hex = s
            .get(i + 1..i + 3)
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Git config for every git the tests run: no automatic maintenance. Since
/// git 2.54 the maintenance that commit, fetch or receive-pack starts in the
/// background repacks even a tiny repo (two loose objects under
/// `objects/17` make it estimate a hundred), so it can write into a clone
/// that a test is removing.
pub const NO_AUTO_MAINTENANCE: [(&str, &str); 2] =
    [("maintenance.auto", "false"), ("gc.auto", "0")];

/// Writes [`NO_AUTO_MAINTENANCE`] as the global git config of a test HOME,
/// for the gits run with that HOME, swl's and the forge side's included: a
/// push to a local path runs receive-pack without the caller's
/// `GIT_CONFIG_COUNT`.
pub fn write_test_gitconfig(home: &Path) {
    fs::create_dir_all(home).unwrap();
    let text: String = NO_AUTO_MAINTENANCE
        .iter()
        .map(|(name, value)| {
            let (section, key) = name.split_once('.').unwrap();
            format!("[{section}]\n\t{key} = {value}\n")
        })
        .collect();
    fs::write(home.join(".gitconfig"), text).unwrap();
}

/// The variables through which the caller's environment would give the
/// tests' gits config of its own: [`isolate_git`] removes them.
const GIT_CONFIG_ENV: [&str; 4] = [
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// git's repository variables, the list `git rev-parse --local-env-vars`
/// prints: `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` and the like, which
/// a git hook exports and which would point a test's git at the caller's
/// repository. Hard-coded, as swl's `git::REPO_ENV`; `tests/repo_env.rs`
/// checks that it is the list of the git on `PATH`.
pub const GIT_REPO_ENV: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// Keeps the user's git config and repository from a test's git, or a
/// test's swl and the gits it runs: no config from the environment, no
/// system config or attributes, and no repository from the environment
/// ([`GIT_REPO_ENV`]). The caller sets `HOME` and `XDG_CONFIG_HOME` to the
/// test's own, which hold its global config and global ignore.
pub fn isolate_git(c: &mut Command) -> &mut Command {
    for var in GIT_CONFIG_ENV.iter().chain(&GIT_REPO_ENV) {
        c.env_remove(var);
    }
    c.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
}

/// git in the fake API's thread, which has no test HOME: no global config
/// or ignore, and the config of [`NO_AUTO_MAINTENANCE`] through the
/// environment.
pub fn git_in(dir: &Path, args: &[&str]) -> Option<String> {
    let mut c = Command::new("git");
    isolate_git(&mut c)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", "/dev/null")
        .env("XDG_CONFIG_HOME", "/dev/null");
    c.env("GIT_CONFIG_COUNT", NO_AUTO_MAINTENANCE.len().to_string());
    for (i, (name, value)) in NO_AUTO_MAINTENANCE.iter().enumerate() {
        c.env(format!("GIT_CONFIG_KEY_{i}"), name)
            .env(format!("GIT_CONFIG_VALUE_{i}"), value);
    }
    let out = c.arg("-C").arg(dir).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

impl FakeApi {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Self {
            port: listener.local_addr().unwrap().port(),
            ..Default::default()
        };
        let server = api.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let server = server.clone();
                thread::spawn(move || server.serve(stream));
            }
        });
        api
    }

    /// Answers one connection; each has a thread, as a forge answers
    /// requests side by side.
    fn serve(&self, mut stream: std::net::TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request = String::new();
        reader.read_line(&mut request).ok();
        let mut auth = None;
        let mut length = 0;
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
        self.seen_auth
            .lock()
            .unwrap()
            .push((path.clone(), auth.clone()));
        self.requests.lock().unwrap().push(Seen {
            method: method.clone(),
            path: path.clone(),
            auth: auth.clone(),
            body: body.clone(),
        });
        let delay = self.delays.lock().unwrap().get(&path).copied();
        if let Some(delay) = delay {
            self.delayed
                .lock()
                .unwrap()
                .push((path.clone(), std::time::Instant::now(), delay));
            thread::sleep(delay);
        }
        let (status, body) = self.answer(&method, &path, auth.as_deref(), &body);
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }

    fn answer(&self, method: &str, path: &str, auth: Option<&str>, body: &str) -> (String, String) {
        let repo = path
            .strip_prefix("/api/v1/repos/binarin/")
            .and_then(|r| r.split('/').next())
            .unwrap_or("")
            .to_string();
        let good = auth == Some(&format!("token {TOKEN}"));
        let status = |code: u16, text: &str| (code.to_string() + " " + text, String::new());
        if auth.is_some() && !good {
            return (
                "401 Unauthorized".into(),
                r#"{"message":"invalid token"}"#.into(),
            );
        }
        self.sync_agit();
        if method == "GET" && path == "/api/v1/user" {
            return match (good, self.user.lock().unwrap().clone()) {
                (true, Some(login)) => (
                    "200 OK".into(),
                    serde_json::json!({ "login": login }).to_string(),
                ),
                (false, _) => status(401, "Unauthorized"),
                (true, None) => status(404, "Not Found"),
            };
        }
        if method != "GET" {
            if !good {
                return status(401, "Unauthorized");
            }
            return self.write(method, path, &repo, body);
        }
        if let Some(code) = self.failing.lock().unwrap().get(&repo) {
            return (format!("{code} Failing"), r#"{"message":"failing"}"#.into());
        }
        if let Some(left) = self.failing_next.lock().unwrap().get_mut(path)
            && *left > 0
        {
            *left -= 1;
            return ("500 Failing".into(), r#"{"message":"failing"}"#.into());
        }
        let allowed = !self.private.lock().unwrap().contains(&repo) || good;
        // Like Forgejo, a commit without statuses has an empty
        // combined status, not a 404.
        let no_status = path
            .ends_with("/status")
            .then(|| r#"{"state":"","sha":"","total_count":0,"statuses":null}"#.to_string());
        if let Some(query) = path
            .strip_prefix(&format!("/api/v1/repos/binarin/{repo}/pulls?"))
            .filter(|_| allowed)
        {
            return ("200 OK".into(), self.list_prs(&repo, query));
        }
        if let Some(query) = path
            .strip_prefix(&format!("/api/v1/repos/binarin/{repo}/actions/runs?"))
            .filter(|_| allowed)
        {
            if let Some(code) = self.failing_run_lists.lock().unwrap().get(&repo) {
                return (format!("{code} Failing"), r#"{"message":"failing"}"#.into());
            }
            return ("200 OK".into(), self.list_runs(&repo, query));
        }
        if let Some((base, head)) = path
            .strip_prefix(&format!("/api/v1/repos/binarin/{repo}/pulls/"))
            .and_then(|r| r.split_once('/'))
            .filter(|_| allowed)
        {
            return match self.pr_of_branch(&repo, &percent_decode(base), &percent_decode(head)) {
                Some(b) => ("200 OK".into(), b),
                None => (
                    "404 Not Found".into(),
                    r#"{"message":"The target couldn't be found."}"#.to_string(),
                ),
            };
        }
        if let Some(n) = dependencies_of(path, &repo).filter(|_| allowed) {
            return (
                "200 OK".into(),
                self.list_dependencies(&format!("{repo}#{n}")),
            );
        }
        if let Some((file, rev)) = path
            .strip_prefix(&format!("/api/v1/repos/binarin/{repo}/raw/"))
            .and_then(|r| r.split_once("?ref="))
            .filter(|_| allowed)
            && let Some(forge) = self.forge.lock().unwrap().clone()
            && let Some(text) = git_in(
                &forge.join("binarin").join(&repo),
                &["show", &format!("{rev}:{file}")],
            )
        {
            return ("200 OK".into(), text);
        }
        let found = allowed
            .then(|| {
                self.responses
                    .lock()
                    .unwrap()
                    .get(path)
                    .cloned()
                    .map(|b| self.live(path, &repo, b))
                    .or(no_status)
            })
            .flatten();
        match found {
            Some(b) => ("200 OK".into(), b),
            None => (
                "404 Not Found".into(),
                r#"{"message":"not found"}"#.to_string(),
            ),
        }
    }

    /// The AGit pushes that the forge repos noted ([`AGIT_PRE_RECEIVE`]),
    /// taken as Forgejo's `proc-receive` takes them: a push to
    /// `refs/for/<base>/<topic>` updates the pusher's open AGit MR of that
    /// topic and base, or opens one (`flow: 1`, `head.ref`
    /// `refs/pull/N/head`, `head.label` `<pusher>/<topic>`) titled and
    /// described by its push options (`{base64}` decoded), the title else
    /// the commit's subject. The `refs/for/…` ref goes, as Forgejo never
    /// stores it.
    fn sync_agit(&self) {
        let Some(forge) = self.forge.lock().unwrap().clone() else {
            return;
        };
        let Ok(repos) = fs::read_dir(forge.join("binarin")) else {
            return;
        };
        for dir in repos.flatten().map(|e| e.path()) {
            let repo = dir.file_name().unwrap().to_string_lossy().into_owned();
            let Ok(pushes) = fs::read_dir(dir.join("agit")) else {
                continue;
            };
            for push in pushes.flatten().map(|e| e.path()) {
                let text = fs::read_to_string(&push).unwrap_or_default();
                let _ = fs::remove_file(&push);
                let field = |k: &str| {
                    text.lines()
                        .find_map(|l| l.strip_prefix(&format!("{k}=")))
                        .map(|v| match v.strip_prefix("{base64}") {
                            Some(b) => base64_decode(b).unwrap_or_else(|| v.to_string()),
                            None => v.to_string(),
                        })
                };
                let (Some(pusher), Some(r), Some(new)) =
                    (field("pusher"), field("ref"), field("new"))
                else {
                    continue;
                };
                git_in(&dir, &["update-ref", "-d", &r]);
                let Some((base, topic)) =
                    r.strip_prefix("refs/for/").and_then(|r| r.split_once('/'))
                else {
                    continue;
                };
                let label = format!("{}/{topic}", pusher.to_lowercase());
                self.agit_push(
                    &repo,
                    &dir,
                    base,
                    &label,
                    &new,
                    field("title"),
                    field("description"),
                );
            }
        }
    }

    /// An AGit push of `new` for the head label `label` into `base`.
    #[allow(clippy::too_many_arguments)]
    fn agit_push(
        &self,
        repo: &str,
        dir: &Path,
        base: &str,
        label: &str,
        new: &str,
        title: Option<String>,
        description: Option<String>,
    ) {
        let prefix = format!("/api/v1/repos/binarin/{repo}/pulls/");
        let mut responses = self.responses.lock().unwrap();
        let mut last = 0;
        for (path, body) in responses.iter_mut() {
            let Some(n) = path
                .strip_prefix(&prefix)
                .and_then(|n| n.parse::<u64>().ok())
            else {
                continue;
            };
            last = last.max(n);
            let mut v: serde_json::Value = serde_json::from_str(body).unwrap();
            if v["state"] == "open"
                && v["flow"] == 1
                && v["head"]["label"] == label
                && v["base"]["ref"] == base
            {
                git_in(dir, &["update-ref", &format!("refs/pull/{n}/head"), new]).unwrap();
                v["head"]["sha"] = new.into();
                *body = v.to_string();
                return;
            }
        }
        let n = last + 1;
        git_in(dir, &["update-ref", &format!("refs/pull/{n}/head"), new]).unwrap();
        let subject = git_in(dir, &["log", "-1", "--format=%s", new]).unwrap_or_default();
        let title = title.filter(|t| !t.is_empty()).unwrap_or(subject);
        let (pusher, _) = label.split_once('/').unwrap();
        let body = serde_json::json!({
            "number": n,
            "state": "open",
            "merged": false,
            "draft": title.to_ascii_uppercase().starts_with("WIP:"),
            "title": title,
            "body": description.unwrap_or_default(),
            "flow": 1,
            "user": { "login": pusher },
            "head": {
                "sha": new,
                "ref": format!("refs/pull/{n}/head"),
                "label": label,
                "repo": { "full_name": format!("binarin/{repo}") },
            },
            "base": { "ref": base },
            "merge_commit_sha": null,
        });
        responses.insert(format!("{prefix}{n}"), body.to_string());
    }

    /// `GET .../pulls?state=open&limit=L&page=P`: the open MRs by number, as
    /// Forgejo pages them.
    fn list_prs(&self, repo: &str, query: &str) -> String {
        let param = |k: &str| {
            query
                .split('&')
                .find_map(|p| p.strip_prefix(&format!("{k}=")))
                .map(str::to_string)
        };
        let limit: usize = param("limit").and_then(|l| l.parse().ok()).unwrap_or(30);
        let page: usize = param("page").and_then(|p| p.parse().ok()).unwrap_or(1);
        let prefix = format!("/api/v1/repos/binarin/{repo}/pulls/");
        let unlisted = self.unlisted.lock().unwrap().clone();
        let prs: Vec<(String, String)> = self
            .responses
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| {
                p.strip_prefix(&prefix)
                    .is_some_and(|n| n.parse::<u64>().is_ok())
                    && !unlisted.contains(*p)
            })
            .map(|(p, b)| (p.clone(), b.clone()))
            .collect();
        let mut open: Vec<serde_json::Value> = prs
            .into_iter()
            .map(|(p, b)| serde_json::from_str(&self.live(&p, repo, b)).unwrap())
            .filter(|v: &serde_json::Value| {
                v["state"] == "open" && param("state").is_none_or(|s| s == "open")
            })
            .collect();
        open.sort_by_key(|v| v["number"].as_u64());
        let page: Vec<_> = open
            .into_iter()
            .skip((page - 1) * limit)
            .take(limit)
            .collect();
        serde_json::Value::Array(page).to_string()
    }

    /// `GET .../actions/runs?event=E&head_sha=S&workflow_id=W&status=T&run_number=N&limit=L&page=P`:
    /// the runs that match the filters given, newest first, paged.
    fn list_runs(&self, repo: &str, query: &str) -> String {
        let param = |k: &str| {
            query
                .split('&')
                .find_map(|p| p.strip_prefix(&format!("{k}=")))
                .map(percent_decode)
        };
        let limit: usize = param("limit").and_then(|l| l.parse().ok()).unwrap_or(30);
        let page: usize = param("page").and_then(|p| p.parse().ok()).unwrap_or(1);
        let filters = [
            ("event", "event"),
            ("head_sha", "commit_sha"),
            ("workflow_id", "workflow_id"),
            ("status", "status"),
            ("run_number", "index_in_repo"),
        ];
        let mut runs: Vec<serde_json::Value> = self
            .runs
            .lock()
            .unwrap()
            .get(repo)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|run| {
                filters.iter().all(|(q, field)| {
                    let have = match (*field, run.get("trigger_event")) {
                        ("event", Some(trigger)) => trigger,
                        _ => &run[*field],
                    };
                    let have = match have {
                        serde_json::Value::Number(n) => n.to_string().into(),
                        have => have.clone(),
                    };
                    param(q).is_none_or(|want| have == want.as_str())
                })
            })
            .collect();
        runs.sort_by_key(|r| std::cmp::Reverse(r["id"].as_u64()));
        let total = runs.len();
        let page: Vec<_> = runs
            .into_iter()
            .skip((page - 1) * limit)
            .take(limit)
            .collect();
        serde_json::json!({ "total_count": total, "workflow_runs": page }).to_string()
    }

    /// `POST .../actions/runs/{id}/cancel`: 204, also for a finished run,
    /// which stays as it is; 404 without such a run; 403 in a repo of
    /// [`FakeApi::refuse_cancel`].
    fn cancel_run(&self, repo: &str, id: &str) -> (String, String) {
        if self.uncancellable.lock().unwrap().contains(repo) {
            return (
                "403 Forbidden".into(),
                r#"{"message":"user does not have permission to cancel the run"}"#.into(),
            );
        }
        let id: u64 = id.parse().unwrap_or(0);
        let mut runs = self.runs.lock().unwrap();
        let run = runs
            .get_mut(repo)
            .and_then(|runs| runs.iter_mut().find(|r| r["id"] == id));
        let Some(run) = run else {
            return ("404 Not Found".into(), r#"{"message":"not found"}"#.into());
        };
        if !matches!(
            run["status"].as_str(),
            Some("success" | "failure" | "cancelled" | "skipped")
        ) {
            run["status"] = "cancelled".into();
        }
        ("204 No Content".into(), String::new())
    }

    /// `GET .../pulls/{base}/{head}`: an MR from the branch `head` (its
    /// `head.label`, which stays when the branch is deleted) into `base`, in
    /// any state; of several, the highest-numbered.
    fn pr_of_branch(&self, repo: &str, base: &str, head: &str) -> Option<String> {
        let prefix = format!("/api/v1/repos/binarin/{repo}/pulls/");
        let prs: Vec<(String, String)> = self
            .responses
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| {
                p.strip_prefix(&prefix)
                    .is_some_and(|n| n.parse::<u64>().is_ok())
            })
            .map(|(p, b)| (p.clone(), b.clone()))
            .collect();
        prs.into_iter()
            .map(|(p, b)| {
                serde_json::from_str::<serde_json::Value>(&self.live(&p, repo, b)).unwrap()
            })
            .filter(|v| v["head"]["label"] == head && v["base"]["ref"] == base)
            .max_by_key(|v| v["number"].as_u64())
            .map(|v| v.to_string())
    }

    /// An open MR as the forge has it: its head, with `follow_pull_refs`;
    /// its `merge_base` with master, as Forgejo computes it on a push (a
    /// merged MR keeps the one it had when it merged).
    fn live(&self, path: &str, repo: &str, body: String) -> String {
        let Some(n) = path.rsplit_once("/pulls/").map(|(_, n)| n.to_string()) else {
            return body;
        };
        let Some(forge) = self.forge.lock().unwrap().clone() else {
            return body;
        };
        let mut v: serde_json::Value = serde_json::from_str(&body).unwrap();
        if v["state"] != "open" {
            return body;
        }
        let dir = forge.join("binarin").join(repo);
        if *self.follow_pull_refs.lock().unwrap()
            && let Some(head) = git_in(
                &dir,
                &[
                    "rev-parse",
                    "--verify",
                    "-q",
                    &format!("refs/pull/{n}/head"),
                ],
            )
        {
            v["head"]["sha"] = head.into();
        }
        let head = v["head"]["sha"].as_str().unwrap_or("").to_string();
        if let Some(mb) = git_in(&dir, &["merge-base", &head, "refs/heads/master"]) {
            v["merge_base"] = mb.into();
        }
        v.to_string()
    }

    fn write(&self, method: &str, path: &str, repo: &str, body: &str) -> (String, String) {
        let req: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        let not_found = || {
            (
                "404 Not Found".to_string(),
                r#"{"message":"not found"}"#.to_string(),
            )
        };
        if method == "PATCH" {
            let mut responses = self.responses.lock().unwrap();
            let Some(pr) = responses.get_mut(path) else {
                return not_found();
            };
            let mut v: serde_json::Value = serde_json::from_str(pr).unwrap();
            if let Some(state) = req["state"].as_str() {
                if self.unclosable.lock().unwrap().contains(path) {
                    return (
                        "403 Forbidden".into(),
                        r#"{"message":"user should have permission to edit pull request"}"#.into(),
                    );
                }
                if state == "open" && self.unreopenable.lock().unwrap().contains(path) {
                    return (
                        "500 Internal Server Error".into(),
                        r#"{"message":"internal error"}"#.into(),
                    );
                }
                v["state"] = state.into();
            }
            if let Some(title) = req["title"].as_str() {
                v["draft"] = title.to_ascii_uppercase().starts_with("WIP:").into();
                v["title"] = title.into();
            }
            if let Some(body) = req["body"].as_str() {
                v["body"] = body.into();
            }
            *pr = v.to_string();
            return ("201 Created".into(), pr.clone());
        }
        if method == "POST" && path == format!("/api/v1/repos/binarin/{repo}/pulls") {
            return self.open_pr(repo, &req);
        }
        if let Some(id) = path
            .strip_prefix(&format!("/api/v1/repos/binarin/{repo}/actions/runs/"))
            .and_then(|r| r.strip_suffix("/cancel"))
            .filter(|_| method == "POST")
        {
            return self.cancel_run(repo, id);
        }
        if let Some(id) = path
            .strip_prefix(&format!("/api/v1/repos/binarin/{repo}/actions/jobs/"))
            .and_then(|r| r.strip_suffix("/rerun"))
            .filter(|_| method == "POST")
        {
            return self.rerun_job(repo, id);
        }
        if path
            .strip_prefix(&format!("/api/v1/repos/binarin/{repo}/issues/"))
            .and_then(|r| r.strip_suffix("/comments"))
            .is_some_and(|n| n.parse::<u64>().is_ok())
            && method == "POST"
        {
            return (
                "201 Created".into(),
                serde_json::json!({ "id": 1, "body": req["body"] }).to_string(),
            );
        }
        if let Some(n) = dependencies_of(path, repo).filter(|_| method == "POST") {
            return self.add_dependency(repo, n, &req);
        }
        let Some(pr_path) = path.strip_suffix("/merge") else {
            return not_found();
        };
        let message = |code: u16, text: &str, msg: &str| {
            (
                format!("{code} {text}"),
                serde_json::json!({ "message": msg }).to_string(),
            )
        };
        if method == "DELETE" {
            return match self.scheduled.lock().unwrap().remove(pr_path) {
                true => ("204 No Content".into(), String::new()),
                false => not_found(),
            };
        }
        if method != "POST" {
            return not_found();
        }
        if req["Do"] == "manually-merged" {
            return self.mark_merged(pr_path, repo, req["MergeCommitID"].as_str().unwrap_or(""));
        }
        if req["delete_branch_after_merge"] == false {
            self.keep_branch.lock().unwrap().insert(pr_path.to_string());
        }
        let reply = self
            .merge_replies
            .lock()
            .unwrap()
            .get_mut(pr_path)
            .and_then(VecDeque::pop_front)
            .unwrap_or(if req["merge_when_checks_succeed"] == true {
                MergeReply::Schedule
            } else {
                MergeReply::MergeNow
            });
        match reply {
            MergeReply::Schedule => {
                if self.scheduled.lock().unwrap().insert(pr_path.to_string()) {
                    ("201 Created".into(), String::new())
                } else {
                    message(
                        409,
                        "Conflict",
                        "pull request is already scheduled to auto merge when checks succeed",
                    )
                }
            }
            MergeReply::ScheduleAsChecksTurnGreen => {
                self.scheduled.lock().unwrap().insert(pr_path.to_string());
                if let Some(head) = self.head(pr_path, repo) {
                    self.set_status_without_event(repo, &head, "success");
                }
                ("201 Created".into(), String::new())
            }
            MergeReply::BaseMovesFirst => {
                let forge = self
                    .forge
                    .lock()
                    .unwrap()
                    .clone()
                    .expect("the forge is set");
                let dir = forge.join("binarin").join(repo);
                let moved = git_in(
                    &dir,
                    &[
                        "-c",
                        "user.name=fake forge",
                        "-c",
                        "user.email=forge@example.org",
                        "commit-tree",
                        "master^{tree}",
                        "-p",
                        "master",
                        "-m",
                        "moved",
                    ],
                )
                .unwrap();
                git_in(&dir, &["update-ref", "refs/heads/master", &moved]).unwrap();
                self.merge_pr(pr_path, repo, req["head_commit_id"].as_str())
            }
            MergeReply::Status(code, msg) => message(code, "Status", &msg),
            MergeReply::MergeNow => self.merge_pr(pr_path, repo, req["head_commit_id"].as_str()),
        }
    }

    /// Opens an MR as Forgejo's `POST /repos/{owner}/{repo}/pulls` does: the
    /// next number, `refs/pull/N/head` at the head branch, 201 with the MR;
    /// 409 when an open MR of that head and base exists, 404 without the
    /// head branch. The list of open MRs then has the repo's unlisted MRs
    /// ([`FakeApi::unlist_until_open`]) again.
    fn open_pr(&self, repo: &str, req: &serde_json::Value) -> (String, String) {
        let message = |code: &str, msg: &str| {
            (
                code.to_string(),
                serde_json::json!({ "message": msg }).to_string(),
            )
        };
        let (head, base) = (
            req["head"].as_str().unwrap_or(""),
            req["base"].as_str().unwrap_or(""),
        );
        let prefix = format!("/api/v1/repos/binarin/{repo}/pulls/");
        self.unlisted
            .lock()
            .unwrap()
            .retain(|p| !p.starts_with(&prefix));
        let mut responses = self.responses.lock().unwrap();
        let mut last = 0;
        for (path, body) in responses.iter() {
            let Some(n) = path
                .strip_prefix(&prefix)
                .and_then(|n| n.parse::<u64>().ok())
            else {
                continue;
            };
            last = last.max(n);
            let v: serde_json::Value = serde_json::from_str(body).unwrap();
            if v["state"] == "open" && v["head"]["ref"] == head && v["base"]["ref"] == base {
                return message(
                    "409 Conflict",
                    "pull request already exists for these targets",
                );
            }
        }
        let forge = self
            .forge
            .lock()
            .unwrap()
            .clone()
            .expect("the forge is set");
        let dir = forge.join("binarin").join(repo);
        let Some(sha) = git_in(
            &dir,
            &["rev-parse", "--verify", "-q", &format!("refs/heads/{head}")],
        ) else {
            return message("404 Not Found", "head branch not found");
        };
        let n = last + 1;
        git_in(&dir, &["update-ref", &format!("refs/pull/{n}/head"), &sha]).unwrap();
        let title = req["title"].as_str().unwrap_or("");
        let body = serde_json::json!({
            "number": n,
            "state": "open",
            "merged": false,
            "draft": title.to_ascii_uppercase().starts_with("WIP:"),
            "title": title,
            "body": req["body"],
            "head": { "sha": sha, "ref": head, "label": head, "repo": { "full_name": format!("binarin/{repo}") } },
            "base": { "ref": base },
            "merge_commit_sha": null,
        })
        .to_string();
        responses.insert(format!("{prefix}{n}"), body.clone());
        ("201 Created".into(), body)
    }

    /// The head of the MR at the API path `pr_path`, as the forge has it.
    fn head(&self, pr_path: &str, repo: &str) -> Option<String> {
        let pr = self.responses.lock().unwrap().get(pr_path).cloned()?;
        let v: serde_json::Value = serde_json::from_str(&self.live(pr_path, repo, pr)).ok()?;
        v["head"]["sha"].as_str().map(str::to_string)
    }

    /// Merges the MR at the API path `pr_path` by fast-forward, as Forgejo
    /// does; with `expected`, only at that head.
    fn merge_pr(&self, pr_path: &str, repo: &str, expected: Option<&str>) -> (String, String) {
        let message = |code: u16, text: &str, msg: &str| {
            (
                format!("{code} {text}"),
                serde_json::json!({ "message": msg }).to_string(),
            )
        };
        let Some(pr) = self.responses.lock().unwrap().get(pr_path).cloned() else {
            return message(404, "Not Found", "not found");
        };
        let mut v: serde_json::Value = serde_json::from_str(&self.live(pr_path, repo, pr)).unwrap();
        let head = v["head"]["sha"].as_str().unwrap_or("").to_string();
        if expected.is_some_and(|e| e != head) {
            return message(409, "Conflict", "head out of date");
        }
        let forge = self
            .forge
            .lock()
            .unwrap()
            .clone()
            .expect("the forge is set");
        let dir = forge.join("binarin").join(repo);
        if git_in(&dir, &["merge-base", "--is-ancestor", "master", &head]).is_none() {
            // Forgejo 17's answer to a fast-forward-only merge it cannot do.
            return message(500, "Internal Server Error", "");
        }
        git_in(&dir, &["update-ref", "refs/heads/master", &head]).unwrap();
        let n = v["number"].clone();
        if !self.keep_branch.lock().unwrap().contains(pr_path) {
            if let Some(branch) = v["head"]["ref"].as_str() {
                git_in(&dir, &["update-ref", "-d", &format!("refs/heads/{branch}")]);
            }
            v["head"]["ref"] = format!("refs/pull/{n}/head").into();
        }
        v["state"] = "closed".into();
        v["merged"] = true.into();
        v["merge_commit_sha"] = head.into();
        self.responses
            .lock()
            .unwrap()
            .insert(pr_path.to_string(), v.to_string());
        self.scheduled.lock().unwrap().remove(pr_path);
        ("200 OK".into(), String::new())
    }

    /// Marks the MR at the API path `pr_path` merged by hand at `commit`, as
    /// Forgejo's `manually-merged` does: 405 for a merged MR, or in a repo
    /// whose settings do not allow it; 404 for a closed one; 409 (with `{}`)
    /// when master does not have the commit. The schedule goes, the branch
    /// stays.
    fn mark_merged(&self, pr_path: &str, repo: &str, commit: &str) -> (String, String) {
        let message = |code: &str, msg: &str| {
            (
                code.to_string(),
                serde_json::json!({ "message": msg }).to_string(),
            )
        };
        let Some(pr) = self.responses.lock().unwrap().get(pr_path).cloned() else {
            return message("404 Not Found", "not found");
        };
        let mut v: serde_json::Value = serde_json::from_str(&self.live(pr_path, repo, pr)).unwrap();
        if v["merged"] == true {
            return message("405 Method Not Allowed", "PR already merged");
        }
        if v["state"] != "open" {
            return message("404 Not Found", "not found");
        }
        if self.no_manual_merge.lock().unwrap().contains(repo) {
            return message(
                "405 Method Not Allowed",
                "manually-merged is not allowed an allowed merge style for this repository",
            );
        }
        let forge = self
            .forge
            .lock()
            .unwrap()
            .clone()
            .expect("the forge is set");
        let dir = forge.join("binarin").join(repo);
        let lagging = {
            let mut lagging = self.lagging_manual_merge.lock().unwrap();
            match lagging.get_mut(pr_path) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            }
        };
        if lagging
            || commit.len() != 40
            || git_in(&dir, &["merge-base", "--is-ancestor", commit, "master"]).is_none()
        {
            return ("409 Conflict".into(), "{}".into());
        }
        v["state"] = "closed".into();
        v["merged"] = true.into();
        v["merge_commit_sha"] = commit.into();
        self.responses
            .lock()
            .unwrap()
            .insert(pr_path.to_string(), v.to_string());
        self.scheduled.lock().unwrap().remove(pr_path);
        ("200 OK".into(), String::new())
    }

    fn list_dependencies(&self, of: &str) -> String {
        let all = self.dependencies.lock().unwrap();
        let listed: Vec<serde_json::Value> = all
            .get(of)
            .into_iter()
            .flatten()
            .map(
                |(repo, n)| serde_json::json!({ "number": n, "repository": { "full_name": repo } }),
            )
            .collect();
        serde_json::Value::from(listed).to_string()
    }

    /// As Forgejo: 404 for who may not write, 500 for one that is there.
    fn add_dependency(&self, repo: &str, n: u64, req: &serde_json::Value) -> (String, String) {
        if self.undependable.lock().unwrap().contains(repo) {
            return ("404 Not Found".into(), r#"{"message":"not found"}"#.into());
        }
        let on = (
            format!(
                "{}/{}",
                req["owner"].as_str().unwrap(),
                req["repo"].as_str().unwrap()
            ),
            req["index"].as_u64().unwrap(),
        );
        let mut all = self.dependencies.lock().unwrap();
        let list = all.entry(format!("{repo}#{n}")).or_default();
        if list.contains(&on) {
            return ("500 Internal Server Error".into(), String::new());
        }
        list.push(on);
        ("201 Created".into(), "{}".into())
    }

    /// The next `times` markings of `repo`'s MR `n` merged by hand answer
    /// 409, as Forgejo does while it does not find the commit in master yet.
    pub fn lag_manual_merge(&self, repo: &str, n: u64, times: usize) {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        self.lagging_manual_merge
            .lock()
            .unwrap()
            .insert(path, times);
    }

    /// Marking an MR of `repo` merged by hand is refused (405), as with
    /// "Allow manual merge" off in its settings.
    pub fn refuse_manual_merge(&self, repo: &str, refused: bool) {
        let mut repos = self.no_manual_merge.lock().unwrap();
        match refused {
            true => repos.insert(repo.to_string()),
            false => repos.remove(repo),
        };
    }

    pub fn base(&self) -> String {
        format!("http://127.0.0.1:{}/api/v1", self.port)
    }

    /// The answers to GETs of `path` (below `/api/v1/`) take `delay`.
    pub fn delay(&self, path: &str, delay: std::time::Duration) {
        self.delays
            .lock()
            .unwrap()
            .insert(format!("/api/v1/{path}"), delay);
    }

    /// Every read (GET) of `repo` answers `code`, as a broken forge does.
    pub fn fail_reads(&self, repo: &str, code: u16) {
        self.failing.lock().unwrap().insert(repo.to_string(), code);
    }

    /// The next `count` reads (GET) of `path` (below `/api/v1/`) answer 500,
    /// as a forge that fails now and then does.
    pub fn fail_next_reads(&self, path: &str, count: usize) {
        self.failing_next
            .lock()
            .unwrap()
            .insert(format!("/api/v1/{path}"), count);
    }

    /// The branch protection of `repo`'s `branch` requires the status
    /// contexts `contexts` (globs), as `GET .../branches/{branch}` says.
    pub fn protect_branch(&self, repo: &str, branch: &str, contexts: &[&str]) {
        let body = serde_json::json!({
            "name": branch,
            "protected": true,
            "enable_status_check": true,
            "status_check_contexts": contexts,
        });
        self.responses.lock().unwrap().insert(
            format!("/api/v1/repos/binarin/{repo}/branches/{branch}"),
            body.to_string(),
        );
    }

    /// The list of open MRs leaves `repo#n` out until the next request to
    /// open an MR in `repo`: a list that lags behind an MR opened meanwhile.
    pub fn unlist_until_open(&self, repo: &str, n: u64) {
        self.unlisted
            .lock()
            .unwrap()
            .insert(format!("/api/v1/repos/binarin/{repo}/pulls/{n}"));
    }

    /// Closing `repo#n` is refused (403), as for a user without the right.
    pub fn refuse_close(&self, repo: &str, n: u64, refused: bool) {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let mut unclosable = self.unclosable.lock().unwrap();
        match refused {
            true => unclosable.insert(path),
            false => unclosable.remove(&path),
        };
    }

    /// Reopening `repo#n` fails (500), as a broken forge answers.
    pub fn fail_reopen(&self, repo: &str, n: u64) {
        self.unreopenable
            .lock()
            .unwrap()
            .insert(format!("/api/v1/repos/binarin/{repo}/pulls/{n}"));
    }

    /// Adds an Actions run of `repo` ([`mr_run`]).
    pub fn add_run(&self, repo: &str, run: serde_json::Value) {
        self.runs
            .lock()
            .unwrap()
            .entry(repo.to_string())
            .or_default()
            .push(run);
    }

    /// The job `id` of `repo`'s run `run`, its latest attempt started at
    /// `started` (RFC 3339).
    pub fn set_job(
        &self,
        repo: &str,
        run: u64,
        id: u64,
        name: &str,
        status: &str,
        started: Option<&str>,
    ) {
        let actions = format!("/api/v1/repos/binarin/{repo}/actions");
        let mut job = serde_json::json!({
            "id": id, "run_id": run, "name": name, "status": status, "attempt": 1,
        });
        let mut responses = self.responses.lock().unwrap();
        let list = responses
            .entry(format!("{actions}/runs/{run}/jobs"))
            .or_insert_with(|| "[]".into());
        let mut jobs: Vec<serde_json::Value> = serde_json::from_str(list).unwrap();
        jobs.retain(|j| j["id"] != id);
        jobs.push(job.clone());
        *list = serde_json::Value::from(jobs).to_string();
        if let Some(started) = started {
            job["steps"] = serde_json::json!([{ "number": 0, "started": started }]);
        }
        responses.insert(format!("{actions}/jobs/{id}"), job.to_string());
    }

    /// `POST .../actions/jobs/{id}/rerun`: 204, and the job waits for a
    /// runner; 400 for one that has not finished; 403 in a repo of
    /// [`FakeApi::refuse_cancel`].
    fn rerun_job(&self, repo: &str, id: &str) -> (String, String) {
        if self.uncancellable.lock().unwrap().contains(repo) {
            return ("403 Forbidden".into(), r#"{"message":"forbidden"}"#.into());
        }
        let path = format!("/api/v1/repos/binarin/{repo}/actions/jobs/{id}");
        let Some(job) = self.responses.lock().unwrap().get(&path).cloned() else {
            return ("404 Not Found".into(), r#"{"message":"not found"}"#.into());
        };
        let job: serde_json::Value = serde_json::from_str(&job).unwrap();
        if matches!(job["status"].as_str(), Some("running" | "waiting")) {
            return (
                "400 Bad Request".into(),
                r#"{"message":"job is still running"}"#.into(),
            );
        }
        self.set_job(
            repo,
            job["run_id"].as_u64().unwrap(),
            job["id"].as_u64().unwrap(),
            job["name"].as_str().unwrap(),
            "waiting",
            None,
        );
        ("204 No Content".into(), String::new())
    }

    /// The status of `repo`'s run `id`.
    pub fn run_status(&self, repo: &str, id: u64) -> String {
        self.runs.lock().unwrap()[repo]
            .iter()
            .find(|r| r["id"] == id)
            .and_then(|r| r["status"].as_str())
            .unwrap_or_else(|| panic!("no run {id} in {repo}"))
            .to_string()
    }

    /// Every list of `repo`'s runs answers `code`; its other reads do not.
    pub fn fail_run_lists(&self, repo: &str, code: u16) {
        self.failing_run_lists
            .lock()
            .unwrap()
            .insert(repo.to_string(), code);
    }

    /// Cancelling the runs of `repo` and rerunning their jobs is refused (403).
    pub fn refuse_cancel(&self, repo: &str, refused: bool) {
        let mut repos = self.uncancellable.lock().unwrap();
        match refused {
            true => repos.insert(repo.to_string()),
            false => repos.remove(repo),
        };
    }

    /// The requests about Actions runs: `METHOD path`.
    pub fn run_requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.contains("/actions/runs"))
            .map(|r| format!("{} {}", r.method, r.path))
            .collect()
    }

    pub fn make_private(&self, repo: &str) {
        self.private.lock().unwrap().insert(repo.to_string());
    }

    /// The answers to the next merge requests of `repo#n`, in order.
    pub fn on_merge(&self, repo: &str, n: u64, replies: &[MergeReply]) {
        self.merge_replies
            .lock()
            .unwrap()
            .entry(format!("/api/v1/repos/binarin/{repo}/pulls/{n}"))
            .or_default()
            .extend(replies.iter().cloned());
    }

    /// Whether `repo#n`'s merge is scheduled.
    pub fn is_scheduled(&self, repo: &str, n: u64) -> bool {
        self.scheduled
            .lock()
            .unwrap()
            .contains(&format!("/api/v1/repos/binarin/{repo}/pulls/{n}"))
    }

    /// The requests other than GET: `METHOD path body`.
    pub fn writes(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method != "GET")
            .map(|r| format!("{} {} {}", r.method, r.path, r.body))
            .collect()
    }

    /// An MR: `state` is `open`, `draft`, `merged` or `closed`. Its
    /// `head.label`, the head branch, is `head_ref`, but for a `refs/pull/…`
    /// one (a deleted branch), which keeps the label it had.
    pub fn set_pr(
        &self,
        repo: &str,
        n: u64,
        state: &str,
        head_ref: &str,
        head: &str,
        merge_commit: Option<&str>,
    ) {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let label = match head_ref.starts_with("refs/") {
            false => serde_json::Value::from(head_ref),
            true => self
                .responses
                .lock()
                .unwrap()
                .get(&path)
                .and_then(|b| serde_json::from_str::<serde_json::Value>(b).ok())
                .map_or(serde_json::Value::Null, |v| v["head"]["label"].clone()),
        };
        let body = serde_json::json!({
            "number": n,
            "state": if matches!(state, "open" | "draft") { "open" } else { "closed" },
            "merged": state == "merged",
            "draft": state == "draft",
            "title": if state == "draft" { "WIP: t" } else { "t" },
            "head": { "sha": head, "ref": head_ref, "label": label, "repo": { "full_name": format!("binarin/{repo}") } },
            "base": { "ref": "master" },
            "merge_commit_sha": merge_commit,
        });
        self.responses
            .lock()
            .unwrap()
            .insert(path, body.to_string());
    }

    /// The state of MR `n` as the API says it: `open`, `merged` or `closed`.
    pub fn pr_state(&self, repo: &str, n: u64) -> String {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let v: serde_json::Value =
            serde_json::from_str(&self.responses.lock().unwrap()[&path]).unwrap();
        match (v["merged"] == true, v["state"].as_str()) {
            (true, _) => "merged".into(),
            (false, state) => state.unwrap_or("").to_string(),
        }
    }

    /// The title of MR `n`, set with [`FakeApi::set_pr`] before.
    pub fn set_pr_title(&self, repo: &str, n: u64, title: &str) {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let mut responses = self.responses.lock().unwrap();
        let pr = responses.get_mut(&path).expect("an MR set before");
        let mut v: serde_json::Value = serde_json::from_str(pr).unwrap();
        v["title"] = title.into();
        *pr = v.to_string();
    }

    /// The branch MR `n` merges into, set with [`FakeApi::set_pr`] or
    /// opened before: another than `master` stacks it.
    pub fn set_pr_base(&self, repo: &str, n: u64, base: &str) {
        let path = format!("/api/v1/repos/binarin/{repo}/pulls/{n}");
        let mut responses = self.responses.lock().unwrap();
        let pr = responses.get_mut(&path).expect("an MR set before");
        let mut v: serde_json::Value = serde_json::from_str(pr).unwrap();
        v["base"]["ref"] = base.into();
        *pr = v.to_string();
    }

    /// A new commit status of `sha`, which becomes its combined status:
    /// `pending`, `success`, `failure`. As on Forgejo, the status event of a
    /// `success` merges the MRs at that head whose merge is scheduled.
    pub fn set_status(&self, repo: &str, sha: &str, state: &str) {
        self.set_status_without_event(repo, sha, state);
        if state != "success" {
            return;
        }
        let prefix = format!("/api/v1/repos/binarin/{repo}/pulls/");
        let due: Vec<String> = self
            .scheduled
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.starts_with(&prefix))
            .cloned()
            .collect();
        for pr_path in due {
            if self.head(&pr_path, repo).as_deref() == Some(sha) {
                self.merge_pr(&pr_path, repo, Some(sha));
            }
        }
    }

    /// The combined commit status of `sha`, without the status event that
    /// would start a scheduled merge.
    pub fn set_status_without_event(&self, repo: &str, sha: &str, state: &str) {
        let body = serde_json::json!({
            "state": state,
            "sha": sha,
            "total_count": 1,
            "statuses": [{ "status": state, "context": "ci" }],
        });
        self.responses.lock().unwrap().insert(
            format!("/api/v1/repos/binarin/{repo}/commits/{sha}/status"),
            body.to_string(),
        );
    }

    /// The commit statuses of `sha`, `(context, state)` each, the combined
    /// one `failure` if any fails, else `success`.
    pub fn set_statuses(&self, repo: &str, sha: &str, statuses: &[(&str, &str)]) {
        let combined = match statuses.iter().all(|(_, s)| *s == "success") {
            true => "success",
            false => "failure",
        };
        let body = serde_json::json!({
            "state": combined,
            "sha": sha,
            "total_count": statuses.len(),
            "statuses": statuses
                .iter()
                .map(|(context, state)| serde_json::json!({ "status": state, "context": context }))
                .collect::<Vec<_>>(),
        });
        self.responses.lock().unwrap().insert(
            format!("/api/v1/repos/binarin/{repo}/commits/{sha}/status"),
            body.to_string(),
        );
    }
}

pub fn find_on_path(path: &str, name: &str) -> PathBuf {
    env::split_paths(path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{name} is not on PATH; this test needs it"))
}

pub fn text(out: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

pub fn stdout(out: &Output) -> String {
    assert!(out.status.success(), "{}", text(out));
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

pub fn failed(out: &Output, code: i32, needle: &str) {
    assert_eq!(out.status.code(), Some(code), "{}", text(out));
    assert!(
        text(out).contains(needle),
        "missing {needle:?} in\n{}",
        text(out)
    );
}

/// The page of `repo`'s MR `n` on the default forge (the tests do not set
/// `SWL_FORGE_GIT`), which output without colour gives near the reference.
pub fn mr_url(repo: &str, n: u64) -> String {
    format!("https://forgejo.lynx-lizard.ts.net/binarin/{repo}/pulls/{n}")
}

/// The first mention of `repo`'s MR `n` in a message without colour:
/// `repo#n (<url>)`.
pub fn mention(repo: &str, n: u64) -> String {
    format!("{repo}#{n} ({})", mr_url(repo, n))
}

/// `repo#n` as an OSC 8 link to its page, as output with colour has it.
pub fn link(repo: &str, n: u64) -> String {
    format!(
        "\x1b]8;;{}\x1b\\\x1b[4m{repo}#{n}\x1b[24m\x1b]8;;\x1b\\",
        mr_url(repo, n)
    )
}

/// `text` naming the workspace at `root` as output with colour has it: a
/// link to `file://<hostname><root>#cd`, then `[tab]`, a link to the same
/// with `#tab`.
pub fn workspace_link(root: &Path, text: &str) -> String {
    let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    let mut path = String::new();
    for &b in root.as_os_str().as_encoded_bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                path.push(b as char)
            }
            _ => path.push_str(&format!("%{b:02X}")),
        }
    }
    let uri = format!("file://{}{path}", host.trim());
    format!(
        "\x1b]8;;{uri}#cd\x1b\\\x1b[4m{text}\x1b[24m\x1b]8;;\x1b\\ \
         \x1b]8;;{uri}#tab\x1b\\\x1b[4m[tab]\x1b[24m\x1b]8;;\x1b\\"
    )
}

/// `s` without its escape sequences: CSI (colours) and OSC 8 (links).
pub fn visible_text(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The line of `out` that starts with `prefix`.
pub fn line<'a>(out: &'a str, prefix: &str) -> &'a str {
    out.lines()
        .find(|l| l.starts_with(prefix))
        .unwrap_or_else(|| panic!("no line starting with {prefix:?} in\n{out}"))
}

pub struct Forge {
    pub root: PathBuf,
    pub forge: PathBuf,
    pub sources: PathBuf,
    pub api: FakeApi,
    pub base_path: String,
    pub nix_config: String,
    /// The fake `direnv` logs its arguments here.
    pub direnv_log: PathBuf,
}

/// A post-receive hook: a pushed branch moves the pull refs at its old head;
/// a deleted one leaves them, as on Forgejo.
const FOLLOW_PULL_REFS: &str = r#"#!/bin/sh
while read old new ref; do
  [ "$new" = 0000000000000000000000000000000000000000 ] && continue
  git for-each-ref --format='%(objectname) %(refname)' 'refs/pull/*/head' |
  while read sha r; do
    if [ "$sha" = "$old" ]; then git update-ref "$r" "$new"; fi
  done
done
"#;

/// A fake `direnv` that logs its calls.
const FAKE_DIRENV: &str = "#!/bin/sh\necho \"$*\" >> \"$DIRENV_LOG\"\n";

/// A fake `notify-send` that logs its calls, a line each, without the
/// `--app-name` option.
const FAKE_NOTIFY_SEND: &str =
    "#!/bin/sh\nshift\nprintf '%s | %s\\n' \"$1\" \"$2\" >> \"$NOTIFY_LOG\"\n";

impl Forge {
    /// Zwanenzang, swan-lake-common (master = current) and a locked
    /// consumer swan-lake on the forge, each with its source.
    pub fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("swl-ws-{name}-{}", std::process::id()));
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
        let f = Self {
            forge: root.join("forge"),
            sources: root.join("sources"),
            api: FakeApi::start(),
            direnv_log: root.join("direnv.log"),
            base_path,
            nix_config,
            root,
        };
        *f.api.forge.lock().unwrap() = Some(f.forge.clone());
        // A fresh store (SWL_TEST_NIX_STORE) gets its database on first use,
        // which the tests of one binary would race on: one call first.
        static STORE_READY: std::sync::Once = std::sync::Once::new();
        STORE_READY.call_once(|| {
            stdout(&f.nix(&f.root, &["store", "info"]));
        });
        let fakebin = f.root.join("fakebin");
        fs::create_dir_all(&fakebin).unwrap();
        fs::write(fakebin.join("direnv"), FAKE_DIRENV).unwrap();
        fs::set_permissions(fakebin.join("direnv"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(fakebin.join("notify-send"), FAKE_NOTIFY_SEND).unwrap();
        fs::set_permissions(
            fakebin.join("notify-send"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        fs::create_dir_all(f.root.join("run")).unwrap();
        let mut config = format!(
            "workspaces = \"{}\"\nurl_patterns = [\"git+file://{}/binarin/{{repo}}\"]\n",
            f.root.join("work").display(),
            f.forge.display()
        );
        for repo in ["zwanenzang", "swan-lake-common", "swan-lake"] {
            config.push_str(&format!(
                "[repos.{repo}]\nsource = \"{}\"\n",
                f.source(repo).display()
            ));
        }
        fs::write(f.root.join("repos.toml"), config).unwrap();

        let seed = f.root.join("seed");
        let zw_seed = seed.join("zwanenzang");
        f.seed(&zw_seed, ZW_FLAKE, "z1");
        f.bare("zwanenzang", &zw_seed);
        let common_seed = seed.join("swan-lake-common");
        f.seed(&common_seed, COMMON_FLAKE, "c1");
        stdout(&f.nix(&common_seed, &["flake", "lock"]));
        f.git(&common_seed, &["add", "flake.lock"]);
        f.git(&common_seed, &["commit", "-qm", "lock"]);
        f.git(&common_seed, &["branch", "current"]);
        f.bare("swan-lake-common", &common_seed);
        let consumer_seed = seed.join("swan-lake");
        f.seed(&consumer_seed, CONSUMER_FLAKE, "consumer-1");
        fs::write(
            consumer_seed.join(".envrc"),
            "source_env_if_exists .envrc.local\nuse flake \"${use_flake_args[@]}\"\n",
        )
        .unwrap();
        stdout(&f.nix(&consumer_seed, &["flake", "lock"]));
        f.git(&consumer_seed, &["add", "flake.lock", ".envrc"]);
        f.git(&consumer_seed, &["commit", "-qm", "lock"]);
        f.bare("swan-lake", &consumer_seed);
        for repo in ["zwanenzang", "swan-lake-common", "swan-lake"] {
            let source = f.source(repo);
            f.git(
                &f.root,
                &["init", "-q", "--bare", &source.display().to_string()],
            );
            f.git(
                &source,
                &[
                    "remote",
                    "add",
                    "origin",
                    &f.forge_repo(repo).display().to_string(),
                ],
            );
            f.git(&source, &["fetch", "-q", "origin"]);
        }
        f
    }

    /// Another consumer like swan-lake, locked to common's `current`, on the
    /// forge, with its source and its `[repos.<repo>]` in the config.
    pub fn add_consumer(&self, repo: &str) {
        self.add_consumer_with(repo, CONSUMER_FLAKE);
    }

    /// Another consumer with its own `flake.nix` (`@FORGE@` for the forge).
    pub fn add_consumer_with(&self, repo: &str, flake: &str) {
        let seed = self.root.join("seed").join(repo);
        self.seed(&seed, flake, &format!("{repo}-1"));
        stdout(&self.nix(&seed, &["flake", "lock"]));
        self.git(&seed, &["add", "flake.lock"]);
        self.git(&seed, &["commit", "-qm", "lock"]);
        self.bare(repo, &seed);
        let source = self.source(repo);
        self.git(
            &self.root,
            &["init", "-q", "--bare", &source.display().to_string()],
        );
        self.git(
            &source,
            &[
                "remote",
                "add",
                "origin",
                &self.forge_repo(repo).display().to_string(),
            ],
        );
        self.git(&source, &["fetch", "-q", "origin"]);
        let config = self.root.join("repos.toml");
        let mut text = fs::read_to_string(&config).unwrap();
        text.push_str(&format!(
            "[repos.{repo}]\nsource = \"{}\"\n",
            source.display()
        ));
        fs::write(config, text).unwrap();
    }

    /// Common gives any commit by its ID, as the real forge does; the env of
    /// swl that reaches it.
    pub fn commits_by_id(&self) -> (&'static str, String) {
        for repo in ["swan-lake-common", "zwanenzang"] {
            self.git(
                &self.forge_repo(repo),
                &["config", "uploadpack.allowAnySHA1InWant", "true"],
            );
        }
        ("SWL_FORGE_GIT", format!("file://{}", self.forge.display()))
    }

    /// Swan-lake's master declares common from GitHub at `branch`, as its
    /// input `common`, locked at common's master.
    pub fn declare_common(&self, branch: &str) {
        let config = self.root.join("repos.toml");
        let text = fs::read_to_string(&config).unwrap();
        if !text.contains("github:") {
            let text = text.replacen(
                "url_patterns = [",
                "url_patterns = [\"github:binarin/{repo}\", ",
                1,
            );
            fs::write(&config, text).unwrap();
        }
        let dir = self.clone_elsewhere("swan-lake", "declare-common");
        let flake = |url: &str| {
            format!(
                "{{\n  inputs.common.url = \"{url}\";\n  outputs = {{ self, common, ... }}: {{\n    \
                 value = builtins.readFile ./value.txt + \"+\" + common.value + \"+\" + common.zw;\n  }};\n}}\n"
            )
        };
        let common = self.forge_repo("swan-lake-common");
        fs::write(
            dir.join("flake.nix"),
            flake(&format!("git+file://{}?ref=master", common.display())),
        )
        .unwrap();
        stdout(&self.nix(&dir, &["flake", "lock"]));
        let path = dir.join("flake.lock");
        let mut lock: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let node = &mut lock["nodes"]["common"];
        let source = serde_json::json!({
            "type": "github", "owner": "binarin", "repo": "swan-lake-common",
        });
        let mut locked = source.clone();
        for k in ["rev", "narHash", "lastModified"] {
            locked[k] = node["locked"][k].clone();
        }
        node["locked"] = locked;
        node["original"] = source;
        node["original"]["ref"] = branch.into();
        fs::write(&path, serde_json::to_string_pretty(&lock).unwrap() + "\n").unwrap();
        fs::write(
            dir.join("flake.nix"),
            flake(&format!("github:binarin/swan-lake-common/{branch}")),
        )
        .unwrap();
        self.git(
            &dir,
            &["commit", "-qam", &format!("common at its {branch}")],
        );
        self.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A mirror of common's forge repo, as GitHub's, which has what the
    /// forge has only after [`Forge::sync_mirror`]: a url pattern of the
    /// config, and what swan-lake's master declares lib from.
    pub fn mirror_common(&self) -> PathBuf {
        let mirror = self.root.join("mirror/binarin/swan-lake-common");
        self.git(
            &self.root,
            &[
                "clone",
                "-q",
                "--bare",
                &self.forge_repo("swan-lake-common").display().to_string(),
                &mirror.display().to_string(),
            ],
        );
        let config = self.root.join("repos.toml");
        let text = fs::read_to_string(&config).unwrap().replacen(
            "url_patterns = [",
            &format!(
                "url_patterns = [\"git+file://{}/mirror/binarin/{{repo}}\", ",
                self.root.display()
            ),
            1,
        );
        fs::write(&config, text).unwrap();
        let seed = self.clone_elsewhere("swan-lake", "mirror-seed");
        let flake = fs::read_to_string(seed.join("flake.nix")).unwrap();
        fs::write(
            seed.join("flake.nix"),
            flake.replace(
                &format!("{}/binarin/swan-lake-common", self.forge.display()),
                &mirror.display().to_string(),
            ),
        )
        .unwrap();
        stdout(&self.nix(&seed, &["flake", "lock"]));
        self.git(&seed, &["commit", "-qam", "lib from the mirror"]);
        self.git(&seed, &["push", "-q", "origin", "HEAD:master"]);
        fs::remove_dir_all(&seed).unwrap();
        mirror
    }

    /// The mirror of [`Forge::mirror_common`] gets the forge's branches.
    pub fn sync_mirror(&self, mirror: &Path) {
        let forge = self.forge_repo("swan-lake-common").display().to_string();
        self.git(
            mirror,
            &["fetch", "-q", &forge, "+refs/heads/*:refs/heads/*"],
        );
    }

    /// A view of `repo`, as the umbrella's checkouts: a worktree of its
    /// source on `master` at `origin/master`, set as `view` in the config.
    pub fn add_view(&self, repo: &str) -> PathBuf {
        let view = self.root.join("umbrella").join(repo);
        self.git(
            &self.source(repo),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "master",
                &view.display().to_string(),
                "origin/master",
            ],
        );
        self.set_view(repo, &view);
        view
    }

    /// Sets `view` of `repo` in the config, after its `source`.
    pub fn set_view(&self, repo: &str, view: &Path) {
        let config = self.root.join("repos.toml");
        let source = format!("source = \"{}\"", self.source(repo).display());
        let text = fs::read_to_string(&config).unwrap();
        let mut lines: Vec<String> = text.lines().map(String::from).collect();
        let at = lines
            .iter()
            .position(|l| *l == source)
            .unwrap_or_else(|| panic!("no {source:?} in\n{text}"));
        let line = format!("view = \"{}\"", view.display());
        match lines.get(at + 1) {
            Some(l) if l.starts_with("view = ") => lines[at + 1] = line,
            _ => lines.insert(at + 1, line),
        }
        fs::write(config, lines.join("\n") + "\n").unwrap();
    }

    /// Sets `cancel_after_merge` of `repo` in the config, after its
    /// `source`.
    pub fn set_cancel_after_merge(&self, repo: &str, workflows: &[&str]) {
        let config = self.root.join("repos.toml");
        let source = format!("source = \"{}\"", self.source(repo).display());
        let text = fs::read_to_string(&config).unwrap();
        let line = format!("cancel_after_merge = {workflows:?}");
        let text = text.replacen(&source, &format!("{source}\n{line}"), 1);
        assert!(text.contains(&line), "no {source:?} in the config");
        fs::write(config, text).unwrap();
    }

    pub fn source(&self, repo: &str) -> PathBuf {
        self.sources.join(format!("{repo}.git"))
    }

    pub fn forge_repo(&self, repo: &str) -> PathBuf {
        self.forge.join("binarin").join(repo)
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
        let dest = self.forge_repo(repo);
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

    /// A clone of the forge repo, for commits made "elsewhere".
    pub fn clone_elsewhere(&self, repo: &str, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        self.git(
            &self.root,
            &[
                "clone",
                "-q",
                &self.forge_repo(repo).display().to_string(),
                &dir.display().to_string(),
            ],
        );
        dir
    }

    /// `consumer`'s master locks common's `branch` as `input` (`common-next…`),
    /// a copy of its `lib` node at that ref, so that common's MR of `branch`
    /// is a running experiment; `None` drops `input` again. Its `flake.nix`
    /// stays: swl reads experiments from the lock.
    pub fn lock_experiment(&self, consumer: &str, input: &str, branch: Option<&str>) {
        self.lock_experiment_at(consumer, input, branch, None);
    }

    /// [`Forge::lock_experiment`], locked at `rev` rather than lib's rev.
    pub fn lock_experiment_at(
        &self,
        consumer: &str,
        input: &str,
        branch: Option<&str>,
        rev: Option<&str>,
    ) {
        let dir = self.clone_elsewhere(consumer, &format!("experiment-{consumer}"));
        let path = dir.join("flake.lock");
        let mut lock: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let root = lock["root"].as_str().unwrap().to_string();
        match branch {
            Some(branch) => {
                let mut node = lock["nodes"]["lib"].clone();
                node["original"]["ref"] = branch.into();
                node["locked"]["ref"] = branch.into();
                if let Some(rev) = rev {
                    node["locked"]["rev"] = rev.into();
                }
                lock["nodes"][input] = node;
                lock["nodes"][&root]["inputs"][input] = input.into();
            }
            None => {
                lock["nodes"].as_object_mut().unwrap().remove(input);
                lock["nodes"][&root]["inputs"]
                    .as_object_mut()
                    .unwrap()
                    .remove(input);
            }
        }
        fs::write(&path, serde_json::to_string_pretty(&lock).unwrap()).unwrap();
        self.git(&dir, &["commit", "-qam", &format!("{input}: {branch:?}")]);
        self.git(&dir, &["push", "-q", "origin", "HEAD:master"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A commit on the forge's `branch` of `repo`, made in a scratch clone;
    /// returns its sha.
    pub fn commit_on_forge(&self, repo: &str, branch: &str, value: &str) -> String {
        self.commit_file_on_forge(repo, branch, "value.txt", value)
    }

    /// Swan-lake's master gets an experiment input of common, `common-next`,
    /// besides `lib`: common's forge branch `next`, one commit `e1` on
    /// common's master. Returns e1.
    pub fn lock_common_next(&self) -> String {
        self.lock_common_next_with(NEXT_FLAKE)
    }

    /// [`Forge::lock_common_next`] with swan-lake's `flake.nix` `flake`
    /// (`@FORGE@` for the forge), which declares common's `next`.
    pub fn lock_common_next_with(&self, flake: &str) -> String {
        let e1 = self.commit_on_forge("swan-lake-common", "next", "e1");
        let seed = self.clone_elsewhere("swan-lake", "next-seed");
        fs::write(
            seed.join("flake.nix"),
            flake.replace("@FORGE@", &self.forge.display().to_string()),
        )
        .unwrap();
        stdout(&self.nix(&seed, &["flake", "lock"]));
        self.git(&seed, &["add", "flake.nix", "flake.lock"]);
        self.git(&seed, &["commit", "-qm", "common-next"]);
        self.git(&seed, &["push", "-q", "origin", "HEAD:master"]);
        fs::remove_dir_all(&seed).unwrap();
        e1
    }

    /// Common's master and `current` move on by a commit per value, and
    /// swan-lake's master relocks `lib` to it, as a bump does. Returns the
    /// new head.
    pub fn bump_common(&self, values: &[&str]) -> String {
        let mut head = String::new();
        for v in values {
            head = self.commit_on_forge("swan-lake-common", "master", v);
        }
        let forge_common = self.forge_repo("swan-lake-common");
        self.git(&forge_common, &["update-ref", "refs/heads/current", &head]);
        let seed = self.clone_elsewhere("swan-lake", "bump-seed");
        stdout(&self.nix(&seed, &["flake", "update", "lib"]));
        self.git(&seed, &["commit", "-qam", "bump lib"]);
        self.git(&seed, &["push", "-q", "origin", "HEAD:master"]);
        fs::remove_dir_all(&seed).unwrap();
        head
    }

    /// A commit of `file` with `value` on the forge's `branch` of `repo`;
    /// returns its sha.
    pub fn commit_file_on_forge(
        &self,
        repo: &str,
        branch: &str,
        file: &str,
        value: &str,
    ) -> String {
        let dir = self.root.join(format!("elsewhere-{repo}-{value}"));
        let url = self.forge_repo(repo).display().to_string();
        self.git(
            &self.root,
            &["clone", "-q", &url, &dir.display().to_string()],
        );
        if self
            .git(
                &dir,
                &["ls-remote", "origin", &format!("refs/heads/{branch}")],
            )
            .is_empty()
        {
            self.git(&dir, &["checkout", "-qb", branch]);
        } else {
            self.git(&dir, &["checkout", "-q", branch]);
        }
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value).unwrap();
        self.git(&dir, &["add", file]);
        self.git(&dir, &["commit", "-qm", &format!("{repo}: {value}")]);
        self.git(&dir, &["push", "-q", "origin", &format!("HEAD:{branch}")]);
        let sha = self.git(&dir, &["rev-parse", "HEAD"]);
        fs::remove_dir_all(&dir).unwrap();
        sha
    }

    /// Makes the forge repo of `repo` move an MR's `refs/pull/N/head` with
    /// pushes to its branch, as Forgejo does, and the fake API report open
    /// MRs at those heads.
    pub fn follow_pull_refs(&self, repo: &str) {
        self.hook(repo, "post-receive", FOLLOW_PULL_REFS);
        *self.api.follow_pull_refs.lock().unwrap() = true;
    }

    /// Makes the forge repo of `repo` take AGit pushes as Forgejo does
    /// ([`AGIT_PRE_RECEIVE`]), refusing branch pushes of a user without
    /// write access (`FAKE_FORGE_USER`), with pull refs followed
    /// ([`Forge::follow_pull_refs`]): a push to an AGit MR's pull ref moves
    /// its head.
    pub fn agit(&self, repo: &str) {
        self.hook(repo, "pre-receive", AGIT_PRE_RECEIVE);
        let dir = self.forge_repo(repo);
        self.git(&dir, &["config", "receive.advertisePushOptions", "true"]);
        self.follow_pull_refs(repo);
    }

    /// Installs (or with `None` removes) a hook in the forge repo.
    pub fn hook_opt(&self, repo: &str, name: &str, script: Option<&str>) {
        let path = self.forge_repo(repo).join("hooks").join(name);
        match script {
            Some(s) => {
                fs::write(&path, s).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            None => {
                let _ = fs::remove_file(&path);
            }
        }
    }

    pub fn hook(&self, repo: &str, name: &str, script: &str) {
        self.hook_opt(repo, name, Some(script));
    }

    /// A fake fj login: keys.json with the token the fake API wants.
    pub fn login(&self) -> PathBuf {
        self.login_with("fj-keys.json", TOKEN, None)
    }

    /// A keys.json with `token`, and an OAuth `expires_at` if given.
    pub fn login_with(
        &self,
        file: &str,
        token: &str,
        expires_at: Option<serde_json::Value>,
    ) -> PathBuf {
        let keys = self.root.join(file);
        let mut host = serde_json::json!({
            "type": "Application", "name": "binarin", "token": token });
        if let Some(at) = expires_at {
            host["type"] = "OAuth".into();
            host["refresh_token"] = "r".into();
            host["expires_at"] = at;
        }
        fs::write(
            &keys,
            serde_json::json!({
                "hosts": { "forgejo.lynx-lizard.ts.net": host },
                "aliases": {},
                "default_ssh": [],
            })
            .to_string(),
        )
        .unwrap();
        keys
    }

    /// The requests to `repo` that carried an Authorization header.
    pub fn authed_requests(&self, repo: &str) -> Vec<String> {
        let prefix = format!("/api/v1/repos/binarin/{repo}/");
        self.api
            .seen_auth
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, a)| p.starts_with(&prefix) && a.is_some())
            .map(|(p, _)| p.clone())
            .collect()
    }

    pub fn env(&self, c: &mut Command, path: &str) {
        let home = self.root.join("home");
        for var in [
            "SWL_FORGE_API",
            "SWL_FORGE_GIT",
            "SWL_FJ_KEYS",
            "SWL_GITHUB_TOKEN",
            "SWL_LOG",
            "SWL_CHANGE_NUMBER",
            "SWL_CHANGE_TIMESTAMP",
            "SWL_SELF",
            "SWL_CD_FILE",
            "NIX_STORE_DIR",
            "NO_COLOR",
            "CLICOLOR",
            "CLICOLOR_FORCE",
        ] {
            c.env_remove(var);
        }
        isolate_git(c);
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
            .env("DIRENV_LOG", &self.direnv_log)
            .env("SWL_FORGE_API", self.api.base())
            // No GitHub source here: nothing may ask the real API.
            .env("SWL_GITHUB_API", "http://127.0.0.1:9")
            // The lander's socket, and its notifications.
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("NOTIFY_LOG", self.root.join("notify.log"))
            .env("SWL_LANDER_INTERVAL", "1")
            .env("SWL_LANDER_IDLE", "5");
    }

    /// The pid of the lander of this umbrella, as its lock names it, while
    /// one holds it.
    pub fn lander_pid(&self) -> Option<u32> {
        let lock = self.root.join(".swl-lander/daemon.lock");
        let file = fs::File::open(&lock).ok()?;
        if file.try_lock().is_ok() {
            let _ = file.unlock();
            return None;
        }
        let text = fs::read_to_string(lock).ok()?;
        text.trim().strip_prefix("pid ")?.parse().ok()
    }

    /// swl `exe` (another build of it) with the fake direnv first on PATH.
    pub fn swl_exe_env(
        &self,
        exe: &Path,
        dir: &Path,
        args: &[&str],
        extra_env: &[(&str, &str)],
    ) -> Output {
        let path = format!("{}:{}", self.root.join("fakebin").display(), self.base_path);
        let mut c = Command::new(exe);
        self.env(&mut c, &path);
        for (k, v) in extra_env {
            c.env(k, v);
        }
        c.current_dir(dir).args(args);
        // An `exe` just copied is busy while a child that another test's
        // thread forked during the copy holds it open, until that child
        // execs.
        let mut tries = 0;
        loop {
            match c.output() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 100 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                out => return out.unwrap(),
            }
        }
    }

    /// Kills the lander, if one runs, and waits until it is gone.
    pub fn kill_lander(&self) {
        let Some(pid) = self.lander_pid() else {
            return;
        };
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while Path::new(&format!("/proc/{pid}/stat")).exists()
            && !fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// What the fake `notify-send` was called with, a line per call.
    pub fn notifications(&self) -> String {
        fs::read_to_string(self.root.join("notify.log")).unwrap_or_default()
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let mut c = Command::new("git");
        self.env(&mut c, &self.base_path);
        stdout(&c.arg("-C").arg(dir).args(args).output().unwrap())
    }

    /// [`Forge::git`] with the tested swl first on `PATH`, as `swl` for
    /// the merge driver that `swl views` configures.
    pub fn git_with_swl(&self, dir: &Path, args: &[&str]) -> Output {
        let swl_dir = Path::new(env!("CARGO_BIN_EXE_swl")).parent().unwrap();
        let mut c = Command::new("git");
        self.env(&mut c, &format!("{}:{}", swl_dir.display(), self.base_path));
        c.arg("-C").arg(dir).args(args).output().unwrap()
    }

    pub fn nix(&self, dir: &Path, args: &[&str]) -> Output {
        let mut c = Command::new(find_on_path(&self.base_path, "nix"));
        self.env(&mut c, &self.base_path);
        c.current_dir(dir).args(args).output().unwrap()
    }

    /// swl with the fake direnv first on PATH.
    pub fn swl(&self, dir: &Path, args: &[&str]) -> Output {
        self.swl_env(dir, args, &[])
    }

    pub fn swl_env(&self, dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let path = format!("{}:{}", self.root.join("fakebin").display(), self.base_path);
        self.swl_path(dir, args, &path, extra_env)
    }

    pub fn swl_path(
        &self,
        dir: &Path,
        args: &[&str],
        path: &str,
        extra_env: &[(&str, &str)],
    ) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_swl"));
        self.env(&mut c, path);
        for (k, v) in extra_env {
            c.env(k, v);
        }
        c.current_dir(dir).args(args).output().unwrap()
    }

    /// [`Forge::swl_env`] started, not waited for: its stdout and stderr
    /// piped.
    pub fn swl_spawn(
        &self,
        dir: &Path,
        args: &[&str],
        extra_env: &[(&str, &str)],
    ) -> std::process::Child {
        let path = format!("{}:{}", self.root.join("fakebin").display(), self.base_path);
        let mut c = Command::new(env!("CARGO_BIN_EXE_swl"));
        self.env(&mut c, &path);
        for (k, v) in extra_env {
            c.env(k, v);
        }
        c.current_dir(dir)
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// A PATH with git, nix and curl (those found) only: no direnv.
    pub fn path_without_direnv(&self) -> String {
        let bin = self.root.join("toolbin");
        fs::create_dir_all(&bin).unwrap();
        for tool in ["git", "nix", "curl"] {
            let link = bin.join(tool);
            let found = env::split_paths(&self.base_path)
                .map(|d| d.join(tool))
                .find(|p| p.is_file());
            if let Some(found) = found
                && !link.exists()
            {
                std::os::unix::fs::symlink(found, &link).unwrap();
            }
        }
        bin.display().to_string()
    }

    pub fn direnv_calls(&self) -> String {
        fs::read_to_string(&self.direnv_log).unwrap_or_default()
    }
}

impl Drop for Forge {
    fn drop(&mut self) {
        self.kill_lander();
        let _ = fs::remove_dir_all(&self.root);
    }
}
