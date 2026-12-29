//! The forge (Forgejo): MR state and commit status through the REST API,
//! anonymously or with the login of the `fj` CLI (its `keys.json`), and the
//! writes (opening, retitling and merging MRs, cancelling CI runs) with that
//! login. swl never runs `fj`, and has no token configuration of its own.

use std::{
    env,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::{
    memo::Memo,
    mr_ref::MrRef,
    remote_hosts::{self, STALL_SECONDS},
};

/// The curl binary: the package sets `SWL_CURL` at build time.
const CURL: &str = match option_env!("SWL_CURL") {
    Some(c) => c,
    None => "curl",
};

pub const FORGE_HOST: &str = "forgejo.lynx-lizard.ts.net";
pub const FORGE_OWNER: &str = "binarin";

/// Overrides the API base, `https://<host>/api/v1`, e.g. for tests.
pub const API_ENV: &str = "SWL_FORGE_API";
/// Overrides the git base that CI fetches `refs/pull/N/head` from,
/// `https://<host>`; the repo URL is `<base>/<owner>/<repo>`.
pub const GIT_ENV: &str = "SWL_FORGE_GIT";

pub fn api_base() -> String {
    env::var(API_ENV)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("https://{FORGE_HOST}/api/v1"))
}

pub fn git_base() -> String {
    env::var(GIT_ENV)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("https://{FORGE_HOST}"))
}

/// `owner/repo` on the forge.
pub fn slug(repo: &str) -> String {
    format!("{FORGE_OWNER}/{repo}")
}

/// The flake URL CI overrides an input with: the MR's head ref, pinned to
/// the head commit so that the whole job builds one revision.
pub fn pull_head_url(repo: &str, number: u64, head_sha: &str) -> String {
    format!(
        "git+{}/{}?ref=refs/pull/{number}/head&rev={head_sha}",
        git_base().trim_end_matches('/'),
        slug(repo)
    )
}

/// The token of a CI job that writes to the forge.
pub const TOKEN_ENV: &str = "SWL_FORGE_TOKEN";

/// Whether [`TOKEN_ENV`] has a token.
pub fn has_token() -> bool {
    env::var_os(TOKEN_ENV).is_some_and(|t| !t.is_empty())
}

/// [`TOKEN_ENV`]'s token, for the API `base` when that is the forge.
fn env_token(base: &str) -> Result<String> {
    let Some(token) = env::var(TOKEN_ENV).ok().filter(|t| !t.is_empty()) else {
        bail!("no {TOKEN_ENV}");
    };
    if !token_allowed(base) {
        bail!("not sending {TOKEN_ENV} to {base}, which is not the forge");
    }
    Ok(token)
}

/// What the API says about an MR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrInfo {
    pub number: u64,
    pub state: PrState,
    pub head_sha: String,
    /// The head branch while the MR is open; `refs/pull/N/head` once its
    /// branch is gone.
    pub head_ref: String,
    pub title: String,
    /// A draft: `draft` in the API, or a `WIP:` title.
    pub draft: bool,
    /// The branch it merges into, as the API says.
    pub base_ref: Option<String>,
    /// The repo of its head branch, `owner/name` (another one for an MR
    /// from a fork).
    pub head_repo: Option<String>,
    /// The merge base of its head and base as the forge last computed it
    /// (on a push to either); for a merged MR, as it was when it merged.
    pub merge_base: Option<String>,
    /// Opened by a push to `refs/for/<base>/<topic>` (Forgejo's AGit flow,
    /// the API's `flow: 1`): no branch has its head, only its pull ref.
    pub agit: Option<AgitHead>,
}

/// The head of an AGit MR, from the API's `head.label`,
/// `<pusher>/<topic>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgitHead {
    /// The pusher's login, lower-cased, as Forgejo puts it in the label.
    pub pusher: String,
    /// The topic it was pushed with: swl's is the workspace's branch.
    pub topic: String,
}

/// The pull ref of MR `number`, which has its head whatever its flow.
pub fn pull_ref(number: u64) -> String {
    format!("refs/pull/{number}/head")
}

/// The ref that opens an AGit MR from `topic` into `base`, or adds to the
/// open one of the pusher's: `refs/for/<base>/<topic>`.
pub fn agit_ref(base: &str, topic: &str) -> String {
    format!("refs/for/{base}/{topic}")
}

/// Whether a refused push to a branch is the forge's refusal of a user
/// without write access, who can still open an MR through AGit.
pub fn push_not_allowed(error: &str) -> bool {
    error.contains("is not allowed to push to branch")
}

/// The open AGit MRs from `topic` among `open`, any user's, into `base`
/// (`None`: into any branch), lowest-numbered first.
pub fn agit_mrs_of<'a>(open: &'a [PrInfo], base: Option<&str>, topic: &str) -> Vec<&'a PrInfo> {
    let mut mrs: Vec<&PrInfo> = open
        .iter()
        .filter(|p| p.state == PrState::Open)
        .filter(|p| base.is_none_or(|b| p.base_ref.as_deref() == Some(b)))
        .filter(|p| p.agit.as_ref().is_some_and(|a| a.topic == topic))
        .collect();
    mrs.sort_by_key(|p| p.number);
    mrs
}

/// The open AGit MR from `topic` among `open` into `base` (`None`: into any
/// branch): of several, the first of the user's login, else the first.
/// `login` is asked only then, as it may cost a forge request.
pub fn agit_mr_of<'a>(
    open: &'a [PrInfo],
    base: Option<&str>,
    topic: &str,
    login: impl FnOnce() -> Option<String>,
) -> Option<&'a PrInfo> {
    let mrs = agit_mrs_of(open, base, topic);
    if mrs.len() < 2 {
        return mrs.first().copied();
    }
    let own = login().and_then(|l| mrs.iter().find(|p| is_agit_of(p, topic, Some(&l))));
    own.or(mrs.first()).copied()
}

/// Whether `p` is an AGit MR from `topic`, pushed by `login` when given
/// (Forgejo labels it lower-cased).
pub fn is_agit_of(p: &PrInfo, topic: &str, login: Option<&str>) -> bool {
    p.agit
        .as_ref()
        .is_some_and(|a| a.topic == topic && login.is_none_or(|l| a.pusher == l.to_lowercase()))
}

/// The head branch that Forgejo records for an AGit MR of `login` from
/// `topic`, `<login lower-cased>/<topic>`: what its lookup of an MR by head
/// and base branch ([`PrReader::pr_of_branch`]) takes, in any state.
pub fn agit_head_branch(login: &str, topic: &str) -> String {
    format!("{}/{topic}", login.to_lowercase())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrState {
    Open,
    /// Merged; the commit that master got.
    Merged {
        merge_commit: String,
    },
    ClosedUnmerged,
}

impl PrState {
    pub fn describe(&self) -> String {
        match self {
            PrState::Open => "open".into(),
            PrState::Merged { merge_commit } => {
                format!("merged as {}", crate::git::short(merge_commit))
            }
            PrState::ClosedUnmerged => "closed without merging".into(),
        }
    }
}

impl PrInfo {
    /// An explicit title hold is independent of CI and draft status and applies
    /// until the MR merges or the marker is removed.
    pub(crate) fn do_not_land(&self) -> bool {
        !matches!(self.state, PrState::Merged { .. })
            && self.title.to_ascii_uppercase().contains("DO NOT LAND")
    }

    /// The branch it is the MR of: its head branch, an AGit MR's topic.
    /// `refs/pull/N/head` for a merged MR whose branch is gone.
    pub fn branch(&self) -> &str {
        match &self.agit {
            Some(a) => &a.topic,
            None => &self.head_ref,
        }
    }

    pub(crate) fn landing_hold(&self, which: &str) -> Option<String> {
        self.do_not_land().then(|| {
            format!(
                "{which} is marked DO NOT LAND: remove the marker from its title before landing"
            )
        })
    }

    /// Parses `GET /repos/{owner}/{repo}/pulls/{n}`.
    pub fn from_api(v: &Value) -> Result<Self> {
        let s = |p: &str| v.pointer(p).and_then(Value::as_str);
        let number = v
            .get("number")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("no number in the pull request JSON"))?;
        let merged = v.get("merged").and_then(Value::as_bool).unwrap_or(false);
        let state = match (s("/state"), merged) {
            (_, true) => PrState::Merged {
                merge_commit: s("/merge_commit_sha")
                    .filter(|c| !c.is_empty())
                    .ok_or_else(|| anyhow!("MR {number} is merged but has no merge_commit_sha"))?
                    .to_string(),
            },
            (Some("open"), false) => PrState::Open,
            (Some("closed"), false) => PrState::ClosedUnmerged,
            (other, _) => bail!("MR {number} has an unknown state {other:?}"),
        };
        let title = s("/title").unwrap_or_default().to_string();
        let draft = v.get("draft").and_then(Value::as_bool).unwrap_or(false)
            || title.to_ascii_uppercase().starts_with("WIP:");
        Ok(Self {
            number,
            state,
            head_sha: s("/head/sha")
                .ok_or_else(|| anyhow!("MR {number} has no head sha"))?
                .to_string(),
            head_ref: s("/head/ref").unwrap_or_default().to_string(),
            title,
            draft,
            base_ref: s("/base/ref").map(str::to_string),
            head_repo: s("/head/repo/full_name").map(str::to_string),
            merge_base: s("/merge_base")
                .filter(|r| crate::git::is_rev(r))
                .map(str::to_string),
            agit: match v.get("flow").and_then(Value::as_u64) {
                Some(1) => {
                    s("/head/label")
                        .and_then(|l| l.split_once('/'))
                        .map(|(pusher, topic)| AgitHead {
                            pusher: pusher.to_string(),
                            topic: topic.to_string(),
                        })
                }
                _ => None,
            },
        })
    }
}

/// The combined commit status of a revision, as CI reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiState {
    /// No status reported (yet).
    None,
    Pending,
    /// `failure`, `error` or another state that is not a success.
    Failing(String),
    Green,
}

impl CiState {
    /// Parses `GET /repos/{owner}/{repo}/commits/{sha}/status`.
    pub fn from_api(v: &Value) -> Self {
        let state = v.get("state").and_then(Value::as_str).unwrap_or("");
        let count = v.get("total_count").and_then(Value::as_u64).unwrap_or(0);
        match state {
            _ if count == 0 => CiState::None,
            "" | "pending" => CiState::Pending,
            "success" => CiState::Green,
            other => CiState::Failing(other.to_string()),
        }
    }
}

/// One status of a commit, as `GET /repos/{owner}/{repo}/commits/{sha}/status`
/// lists it: its context (`ci`, `build / nix (pull_request)`) and state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusCheck {
    pub context: String,
    pub state: String,
}

impl StatusCheck {
    /// Whether it has not finished: `pending`, or no state yet.
    pub fn pending(&self) -> bool {
        matches!(self.state.as_str(), "" | "pending")
    }
}

/// Whether the status context `context` matches the pattern `pattern` of
/// a branch protection's required checks, as Forgejo matches them: a glob
/// whose `*` stands for any run of characters and `?` for one.
pub fn context_matches(pattern: &str, context: &str) -> bool {
    fn matches(p: &[char], c: &[char]) -> bool {
        match p.split_first() {
            None => c.is_empty(),
            Some(('*', rest)) => (0..=c.len()).any(|i| matches(rest, &c[i..])),
            Some(('?', rest)) => !c.is_empty() && matches(rest, &c[1..]),
            Some((ch, rest)) => c.first() == Some(ch) && matches(rest, &c[1..]),
        }
    }
    let (p, c): (Vec<char>, Vec<char>) = (pattern.chars().collect(), context.chars().collect());
    matches(&p, &c)
}

/// A run of a Forgejo Actions workflow, as `GET
/// /repos/{owner}/{repo}/actions/runs` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRun {
    pub id: u64,
    /// The workflow's file name, `fork-pr.yaml` (the API's `workflow_id`).
    pub workflow: String,
    pub event: String,
    pub status: String,
    /// `#N` for a run of MR N.
    pub prettyref: Option<String>,
    pub commit_sha: String,
    /// The run's number in the repo, which its web page names it by (the
    /// API's `index_in_repo`); 0 when the API gives none.
    pub number: u64,
    /// The run's web page; empty when the API gives none.
    pub html_url: String,
    /// When it was created, in Unix seconds.
    pub created: Option<i64>,
}

impl ActionRun {
    /// Parses one of `workflow_runs`; `None` without an id.
    pub fn from_api(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default();
        Some(Self {
            id: v.get("id").and_then(Value::as_u64)?,
            workflow: s("workflow_id").to_string(),
            event: s("event").to_string(),
            status: s("status").to_string(),
            prettyref: v
                .get("prettyref")
                .and_then(Value::as_str)
                .map(str::to_string),
            commit_sha: s("commit_sha").to_string(),
            number: v.get("index_in_repo").and_then(Value::as_u64).unwrap_or(0),
            html_url: s("html_url").to_string(),
            created: v.get("created").and_then(expiry_seconds),
        })
    }

    /// Whether the run has finished: Forgejo's `success`, `failure`,
    /// `cancelled` and `skipped`; `waiting`, `running`, `blocked` and the
    /// others have not.
    pub fn finished(&self) -> bool {
        matches!(
            self.status.as_str(),
            "success" | "failure" | "cancelled" | "skipped"
        )
    }

    /// Whether this is a run of `workflow` for the MR `number` at `head`:
    /// a `pull_request` event on that commit, its `prettyref` `#N` when the
    /// forge gives one.
    pub fn of_mr(&self, number: u64, head: &str, workflow: &str) -> bool {
        self.workflow == workflow && self.for_mr(number, head)
    }

    /// Whether this is a run of any workflow for the MR `number` at `head`,
    /// as [`ActionRun::of_mr`] tells.
    pub fn for_mr(&self, number: u64, head: &str) -> bool {
        self.event == "pull_request"
            && self.commit_sha == head
            && self
                .prettyref
                .as_deref()
                .is_none_or(|r| r == format!("#{number}"))
    }
}

/// A job of a Forgejo Actions run, as `GET
/// /repos/{owner}/{repo}/actions/runs/{run}/jobs` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionJob {
    pub id: u64,
    /// The job's name; a matrix job's has its values after it in
    /// parentheses, `t:swl (map[label:t:swl name:test-swl])`.
    pub name: String,
    /// As a run's: `success`, `failure`, `running`, ….
    pub status: String,
    /// 1 for the first attempt, one more for each rerun.
    pub attempt: u64,
}

impl ActionJob {
    /// Parses one job of the list; `None` without an id.
    pub fn from_api(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default();
        Some(Self {
            id: v.get("id").and_then(Value::as_u64)?,
            name: s("name").to_string(),
            status: s("status").to_string(),
            attempt: v.get("attempt").and_then(Value::as_u64).unwrap_or(1),
        })
    }
}

/// What a 404 from the anonymous API means: Forgejo answers 404 for a
/// private repo too.
pub const NOT_FOUND: &str = "no such MR (or the repo is not public)";

/// Reads MR state and commit status. `Ok(None)` is a 404: no such MR or
/// revision, or a repo this reader may not see; an error is a forge that
/// could not be asked.
pub trait PrReader {
    fn pr(&self, repo: &str, number: u64) -> Result<Option<PrInfo>>;
    fn commit_status(&self, repo: &str, sha: &str) -> Result<Option<CiState>>;
    /// The open MR from the branch `branch` into `base`, from the forge's
    /// list of open MRs (one that cannot be read is skipped, with a
    /// warning); for a pull ref that lags behind a push.
    fn open_pr_from(&self, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
        let _ = (repo, base, branch);
        bail!("this reader does not list MRs")
    }
    /// The MR from `branch` into `base`, in any state, by the forge's
    /// lookup of head and base branch; also once the branch is deleted.
    fn pr_of_branch(&self, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
        let _ = (repo, base, branch);
        bail!("this reader does not look up MRs by branch")
    }
    /// Every open MR of `repo` (drafts and every author's), from the
    /// forge's list of open MRs, without those it cannot read (a warning
    /// each); `Ok(None)` is a 404.
    fn open_prs(&self, repo: &str) -> Result<Option<Vec<PrInfo>>> {
        let _ = repo;
        bail!("this reader does not list MRs")
    }
    /// The runs of the workflow file `workflow` for the MR `repo#number` at
    /// `head` ([`ActionRun::of_mr`]), finished or not.
    fn mr_runs(
        &self,
        repo: &str,
        number: u64,
        head: &str,
        workflow: &str,
    ) -> Result<Vec<ActionRun>> {
        let _ = (repo, number, head, workflow);
        bail!("this reader does not list CI runs")
    }
    /// Every run of `repo` at the commit `head`, of any workflow and event,
    /// finished or not.
    fn head_runs(&self, repo: &str, head: &str) -> Result<Vec<ActionRun>> {
        let _ = (repo, head);
        bail!("this reader does not list CI runs")
    }
    /// Each status of the commit `sha` of `repo`; `Ok(None)` is a 404.
    fn status_checks(&self, repo: &str, sha: &str) -> Result<Option<Vec<StatusCheck>>> {
        let _ = (repo, sha);
        bail!("this reader does not read commit statuses")
    }
    /// The status contexts (glob patterns, [`context_matches`]) that the
    /// branch protection of `repo`'s `branch` requires before a merge, from
    /// the forge's branch; `Ok(None)` when it requires none, or does not
    /// say (a 404).
    fn required_checks(&self, repo: &str, branch: &str) -> Result<Option<Vec<String>>> {
        let _ = (repo, branch);
        bail!("this reader does not read branch protections")
    }
    /// The MRs and issues that the MR depends on, each `owner/name` and
    /// number, without those the login cannot read.
    fn dependencies(&self, _repo: &str, _number: u64) -> Result<Vec<(String, u64)>> {
        bail!("this reader does not read dependencies")
    }
    /// What a 404 means for this reader.
    fn not_found(&self) -> &'static str {
        NOT_FOUND
    }
}

/// An HTTP request through curl.
pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    /// Sent as `Authorization: token <token>`.
    pub token: Option<&'a str>,
    pub accept: &'a str,
    /// A JSON body.
    pub body: Option<&'a str>,
    /// What the server is, for errors: `forge API`, `GitHub API`.
    pub what: &'a str,
    /// Not sent to a host that could not be reached earlier in the run
    /// ([`crate::remote_hosts`]), which a failure marks
    /// ([`remote_hosts::failed`]); and given up when the transfer stalls
    /// for [`STALL_SECONDS`] seconds.
    pub skip_unreachable: bool,
}

/// `(HTTP status, body)` of a request through curl, or an error when the
/// server is unreachable. A token goes to curl on stdin, never on its command
/// line, and a request with it follows no redirect. At most
/// [`remote_hosts::PER_HOST`] requests run at a host at a time.
pub fn http(req: &Request) -> Result<(u16, String)> {
    let url = req.url;
    let host = remote_hosts::host_of(url);
    let permit = host.as_deref().map(remote_hosts::permit);
    if req.skip_unreachable
        && let Some(why) = host.as_deref().and_then(remote_hosts::unreachable)
    {
        bail!("{} unreachable: {} {url}: {why}", req.what, req.method);
    }
    let mut cmd = Command::new(CURL);
    cmd.args([
        "--silent",
        "--show-error",
        "--globoff",
        "--max-time",
        "30",
        "--connect-timeout",
        &remote_hosts::CONNECT_TIMEOUT.as_secs().to_string(),
        "--request",
        req.method,
        "--header",
        &format!("Accept: {}", req.accept),
        "--write-out",
        "\n%{http_code} %{num_connects} %{time_appconnect}",
    ]);
    if req.skip_unreachable {
        cmd.args([
            "--speed-limit",
            "1",
            "--speed-time",
            &STALL_SECONDS.to_string(),
        ]);
    }
    if let Some(body) = req.body {
        cmd.args([
            "--header",
            "Content-Type: application/json",
            "--data-binary",
            body,
        ]);
    }
    match req.token {
        Some(_) => cmd.args(["--config", "-"]),
        None => cmd.arg("--location"),
    };
    cmd.arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let running = crate::logging::Running::start(&cmd);
    let mut child = cmd.spawn().with_context(|| format!("running {CURL}"))?;
    let mut stdin = child.stdin.take().expect("piped");
    if let Some(token) = req.token {
        let token = token.replace('\\', "\\\\").replace('"', "\\\"");
        writeln!(stdin, "header = \"Authorization: token {token}\"")
            .context("passing the token to curl")?;
    }
    drop(stdin);
    let out = child.wait_with_output();
    running.finished(out.as_ref().map(|o| &o.status));
    drop(running);
    let out = out.with_context(|| format!("running {CURL}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, written) = text.rsplit_once('\n').unwrap_or(("", &text));
    let mut written = written.split_whitespace();
    let (code, connects, tls_done) = (written.next(), written.next(), written.next());
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if req.skip_unreachable
            && let Some(host) = &host
        {
            // Past connecting: a TCP connection, and for https its TLS
            // handshake done.
            let connected = connects.is_some_and(|n| n != "0")
                && (url.starts_with("http://")
                    || tls_done.and_then(|t| t.parse::<f64>().ok()) > Some(0.0));
            remote_hosts::failed(host, connected, &why);
        }
        bail!("{} unreachable: {} {url}: {why}", req.what, req.method);
    }
    if let Some(permit) = &permit {
        permit.answered();
    }
    let code: u16 = code
        .unwrap_or("")
        .parse()
        .with_context(|| format!("{} {url}: no HTTP status", req.method))?;
    tracing::debug!(
        target: "swl::forge",
        api = req.what,
        authed = req.token.is_some(),
        status = code,
        "{} {}",
        req.method,
        crate::logging::scrub(url)
    );
    tracing::trace!(target: "swl::forge", "{} {}: {body}", req.method, crate::logging::scrub(url));
    Ok((code, body.to_string()))
}

/// `(HTTP status, body)` of a GET of `<base>/<path>` on the forge API.
fn api_get(
    base: &str,
    path: &str,
    token: Option<&str>,
    skip_unreachable: bool,
) -> Result<(u16, String)> {
    http(&Request {
        method: "GET",
        url: &format!("{}/{path}", base.trim_end_matches('/')),
        token,
        accept: "application/json",
        body: None,
        what: "forge API",
        skip_unreachable,
    })
}

/// The forge API's answer to a GET.
#[derive(Debug, Clone)]
struct Answer {
    code: u16,
    body: String,
    /// Whether fj's token went with the request.
    authed: bool,
}

/// How a read asks the forge API: a GET of a path below the API base.
type Get<'a> = &'a dyn Fn(&str) -> Result<Answer>;

/// What a 401 or 403 to a request with fj's token means.
pub const LOGIN_REJECTED: &str = "fj login rejected: run fj auth login";

/// The error for an HTTP status other than 200 and 404, explained by
/// whether the request was anonymous.
fn http_error(path: &str, answer: &Answer) -> anyhow::Error {
    match (answer.authed, answer.code) {
        (true, 401 | 403) => anyhow!(LOGIN_REJECTED),
        (true, code) => anyhow!("GET {path}: HTTP {code} ({AUTH_HINT})"),
        (false, code) => anyhow!("GET {path}: HTTP {code} ({ANON_HINT})"),
    }
}

/// The reads over a [`Get`].
fn read_pr(get: Get, repo: &str, number: u64) -> Result<Option<PrInfo>> {
    let path = format!("repos/{}/pulls/{number}", slug(repo));
    let answer = get(&path)?;
    match answer.code {
        200 => {
            let v: Value = serde_json::from_str(&answer.body)
                .with_context(|| format!("GET {path}: not JSON"))?;
            PrInfo::from_api(&v).map(Some)
        }
        404 => Ok(None),
        _ => Err(http_error(&path, &answer)),
    }
}

fn read_commit_status(get: Get, repo: &str, sha: &str) -> Result<Option<CiState>> {
    let path = format!("repos/{}/commits/{sha}/status", slug(repo));
    let answer = get(&path)?;
    match answer.code {
        200 => {
            let v: Value = serde_json::from_str(&answer.body)
                .with_context(|| format!("GET {path}: not JSON"))?;
            Ok(Some(CiState::from_api(&v)))
        }
        404 => Ok(None),
        _ => Err(http_error(&path, &answer)),
    }
}

fn read_status_checks(get: Get, repo: &str, sha: &str) -> Result<Option<Vec<StatusCheck>>> {
    let path = format!("repos/{}/commits/{sha}/status", slug(repo));
    let answer = get(&path)?;
    match answer.code {
        200 => {
            let v: Value = serde_json::from_str(&answer.body)
                .with_context(|| format!("GET {path}: not JSON"))?;
            let checks = match v.get("statuses") {
                Some(Value::Array(s)) => s.as_slice(),
                _ => &[],
            };
            let s = |c: &Value, k: &str| c.get(k).and_then(Value::as_str).map(str::to_string);
            Ok(Some(
                checks
                    .iter()
                    .map(|c| StatusCheck {
                        context: s(c, "context").unwrap_or_default(),
                        state: s(c, "status").or_else(|| s(c, "state")).unwrap_or_default(),
                    })
                    .collect(),
            ))
        }
        404 => Ok(None),
        _ => Err(http_error(&path, &answer)),
    }
}

/// The required status contexts of `repo`'s `branch`, from `GET
/// /repos/{owner}/{repo}/branches/{branch}` (its `enable_status_check` and
/// `status_check_contexts`, which any reader of the repo sees).
fn read_required_checks(get: Get, repo: &str, branch: &str) -> Result<Option<Vec<String>>> {
    let path = format!(
        "repos/{}/branches/{}",
        slug(repo),
        encode_path(branch, true)
    );
    let answer = get(&path)?;
    match answer.code {
        200 => {
            let v: Value = serde_json::from_str(&answer.body)
                .with_context(|| format!("GET {path}: not JSON"))?;
            if v.get("enable_status_check").and_then(Value::as_bool) != Some(true) {
                return Ok(None);
            }
            let contexts: Vec<String> = match v.get("status_check_contexts") {
                Some(Value::Array(c)) => c
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                _ => Vec::new(),
            };
            Ok((!contexts.is_empty()).then_some(contexts))
        }
        404 => Ok(None),
        _ => Err(http_error(&path, &answer)),
    }
}

/// Pages of `GET /repos/{owner}/{repo}/pulls?state=open` hold this many MRs.
const OPEN_PAGE_LIMIT: usize = 50;

/// Page `page` of the open MRs of `repo`; `Ok(None)` is a 404.
fn read_open_page(get: Get, repo: &str, page: usize) -> Result<Option<Vec<Value>>> {
    let path = format!(
        "repos/{}/pulls?state=open&limit={OPEN_PAGE_LIMIT}&page={page}",
        slug(repo)
    );
    let answer = get(&path)?;
    let prs = match answer.code {
        200 => serde_json::from_str::<Value>(&answer.body)
            .with_context(|| format!("GET {path}: not JSON"))?,
        404 => return Ok(None),
        _ => return Err(http_error(&path, &answer)),
    };
    match prs {
        Value::Array(prs) => Ok(Some(prs)),
        _ => bail!("GET {path}: not a list"),
    }
}

/// An MR of a list of open MRs, or `None`, with a warning naming `repo#N`,
/// when it cannot be read: one malformed MR does not hide the others.
fn listed_pr(repo: &str, pr: &Value) -> Option<PrInfo> {
    match PrInfo::from_api(pr) {
        Ok(info) => Some(info),
        Err(e) => {
            crate::style::tell(
                "swl",
                crate::style::Tone::Warn,
                skipped_warning(repo, pr, &e),
            );
            None
        }
    }
}

/// The warning for an MR of a list of open MRs that cannot be read.
fn skipped_warning(repo: &str, pr: &Value, e: &anyhow::Error) -> String {
    let which = pr.get("number").and_then(Value::as_u64).map_or_else(
        || format!("{repo}#?"),
        |n| crate::mr_ref::MrRef::new(repo, n).mention(),
    );
    format!("warning: skipping {which}, an open MR that swl cannot read: {e:#}")
}

/// The open MR from `branch` into `base` on a page of open MRs, by its head
/// and base branch; one of them that cannot be read is skipped.
fn open_pr_on_page(repo: &str, prs: &[Value], base: &str, branch: &str) -> Option<PrInfo> {
    prs.iter()
        .filter(|pr| {
            pr.pointer("/head/ref").and_then(Value::as_str) == Some(branch)
                && pr.pointer("/base/ref").and_then(Value::as_str) == Some(base)
        })
        .find_map(|pr| listed_pr(repo, pr))
}

/// The MRs of a page of open MRs, without those that cannot be read.
fn open_prs_on_page(repo: &str, prs: &[Value]) -> Vec<PrInfo> {
    prs.iter().filter_map(|pr| listed_pr(repo, pr)).collect()
}

/// The open MR from `branch` into `base`, from `GET
/// /repos/{owner}/{repo}/pulls?state=open`, page by page.
fn read_open_pr_from(get: Get, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
    for page in 1..=20 {
        let Some(prs) = read_open_page(get, repo, page)? else {
            return Ok(None);
        };
        if let Some(pr) = open_pr_on_page(repo, &prs, base, branch) {
            return Ok(Some(pr));
        }
        if prs.len() < OPEN_PAGE_LIMIT {
            break;
        }
    }
    Ok(None)
}

/// Every open MR of `repo`, from `GET /repos/{owner}/{repo}/pulls?state=open`,
/// page by page (up to 20 pages), without those that cannot be read;
/// `Ok(None)` is a 404.
fn read_open_prs(get: Get, repo: &str) -> Result<Option<Vec<PrInfo>>> {
    let mut out = Vec::new();
    for page in 1..=20 {
        let Some(prs) = read_open_page(get, repo, page)? else {
            return Ok(None);
        };
        out.extend(open_prs_on_page(repo, &prs));
        if prs.len() < OPEN_PAGE_LIMIT {
            break;
        }
    }
    Ok(Some(out))
}

/// Pages of `GET /repos/{owner}/{repo}/actions/runs` hold this many runs,
/// the most Forgejo gives.
const RUNS_PAGE_LIMIT: usize = 50;

/// The runs of `workflow` for the MR `repo#number` at `head`, from `GET
/// /repos/{owner}/{repo}/actions/runs` filtered by head sha and workflow,
/// page by page (up to 20 pages), and matched here ([`ActionRun::of_mr`]).
/// Not by `event=pull_request`: Forgejo 17's filter leaves out the runs
/// of a push to the MR's branch (`synchronize`), though it lists them as
/// `pull_request` runs.
fn read_mr_runs(
    get: Get,
    repo: &str,
    number: u64,
    head: &str,
    workflow: &str,
) -> Result<Vec<ActionRun>> {
    let mut runs = read_head_runs(get, repo, head, Some(workflow))?;
    runs.retain(|r| r.of_mr(number, head, workflow));
    Ok(runs)
}

/// The runs of `repo` at the commit `head` (of `workflow` only, when
/// given), from `GET /repos/{owner}/{repo}/actions/runs` filtered by head
/// sha (and workflow), page by page (up to 20 pages).
fn read_head_runs(
    get: Get,
    repo: &str,
    head: &str,
    workflow: Option<&str>,
) -> Result<Vec<ActionRun>> {
    let mut out = Vec::new();
    let workflow = workflow.map_or(String::new(), |w| {
        format!("&workflow_id={}", encode_path(w, false))
    });
    for page in 1..=20 {
        let path = format!(
            "repos/{}/actions/runs?head_sha={}{workflow}&limit={RUNS_PAGE_LIMIT}&page={page}",
            slug(repo),
            encode_path(head, false),
        );
        let answer = get(&path)?;
        let body = match answer.code {
            200 => answer.body,
            _ => return Err(http_error(&path, &answer)),
        };
        let v: Value =
            serde_json::from_str(&body).with_context(|| format!("GET {path}: not JSON"))?;
        let runs = match v.get("workflow_runs") {
            Some(Value::Array(runs)) => runs.as_slice(),
            Some(Value::Null) | None => &[],
            Some(_) => bail!("GET {path}: workflow_runs is not a list"),
        };
        out.extend(
            runs.iter()
                .filter_map(ActionRun::from_api)
                .filter(|r| r.commit_sha == head),
        );
        if runs.len() < RUNS_PAGE_LIMIT {
            break;
        }
    }
    Ok(out)
}

/// The newest runs of `repo` that a push started, up to
/// [`RUNS_PAGE_LIMIT`]. Without `page`, Forgejo 17 lists every run.
fn read_push_runs(get: Get, repo: &str) -> Result<Vec<ActionRun>> {
    let path = format!(
        "repos/{}/actions/runs?event=push&limit={RUNS_PAGE_LIMIT}&page=1",
        slug(repo)
    );
    let answer = get(&path)?;
    if answer.code != 200 {
        return Err(http_error(&path, &answer));
    }
    let v: Value =
        serde_json::from_str(&answer.body).with_context(|| format!("GET {path}: not JSON"))?;
    let runs = v.get("workflow_runs").and_then(Value::as_array);
    Ok(runs
        .into_iter()
        .flatten()
        .filter_map(ActionRun::from_api)
        .collect())
}

/// When the latest attempt of the job `job` started, in Unix seconds: the
/// start of its first step, by the same clock as a run's `created`.
fn read_job_started(get: Get, repo: &str, job: u64) -> Result<Option<i64>> {
    let path = format!("repos/{}/actions/jobs/{job}", slug(repo));
    let answer = get(&path)?;
    if answer.code != 200 {
        return Err(http_error(&path, &answer));
    }
    let v: Value =
        serde_json::from_str(&answer.body).with_context(|| format!("GET {path}: not JSON"))?;
    Ok(v.pointer("/steps/0/started").and_then(expiry_seconds))
}

/// The run `id` of `repo`, from `GET /repos/{owner}/{repo}/actions/runs/{id}`.
fn read_action_run(get: Get, repo: &str, id: u64) -> Result<Option<ActionRun>> {
    let path = format!("repos/{}/actions/runs/{id}", slug(repo));
    let answer = get(&path)?;
    match answer.code {
        200 => {
            let v: Value = serde_json::from_str(&answer.body)
                .with_context(|| format!("GET {path}: not JSON"))?;
            ActionRun::from_api(&v)
                .map(Some)
                .ok_or_else(|| anyhow!("GET {path}: no run id"))
        }
        404 => Ok(None),
        _ => Err(http_error(&path, &answer)),
    }
}

/// The run of `repo` whose number in the repo is `number` (as its web page
/// names it), from `GET /repos/{owner}/{repo}/actions/runs?run_number=`,
/// checked against each run's `index_in_repo` in case the forge ignores the
/// filter.
fn read_run_by_number(get: Get, repo: &str, number: u64) -> Result<Option<ActionRun>> {
    let path = format!(
        "repos/{}/actions/runs?run_number={number}&limit={RUNS_PAGE_LIMIT}",
        slug(repo)
    );
    let answer = get(&path)?;
    let body = match answer.code {
        200 => answer.body,
        404 => return Ok(None),
        _ => return Err(http_error(&path, &answer)),
    };
    let v: Value = serde_json::from_str(&body).with_context(|| format!("GET {path}: not JSON"))?;
    let runs = match v.get("workflow_runs") {
        Some(Value::Array(runs)) => runs.as_slice(),
        Some(Value::Null) | None => &[],
        Some(_) => bail!("GET {path}: workflow_runs is not a list"),
    };
    Ok(runs
        .iter()
        .filter_map(ActionRun::from_api)
        .find(|r| r.number == number))
}

/// The jobs of the run `run` of `repo`, from `GET
/// /repos/{owner}/{repo}/actions/runs/{run}/jobs`: Forgejo 17 answers a
/// list of every job, unpaged; a `jobs` field holding it is read too.
fn read_run_jobs(get: Get, repo: &str, run: u64) -> Result<Option<Vec<ActionJob>>> {
    let path = format!("repos/{}/actions/runs/{run}/jobs", slug(repo));
    let answer = get(&path)?;
    match answer.code {
        200 => {
            let v: Value = serde_json::from_str(&answer.body)
                .with_context(|| format!("GET {path}: not JSON"))?;
            let jobs = match v.get("jobs").unwrap_or(&v) {
                Value::Array(jobs) => jobs.as_slice(),
                Value::Null => &[],
                _ => bail!("GET {path}: not a list of jobs"),
            };
            Ok(Some(jobs.iter().filter_map(ActionJob::from_api).collect()))
        }
        404 => Ok(None),
        _ => Err(http_error(&path, &answer)),
    }
}

/// The log of the job `job` of `repo`, as text, from `GET
/// /repos/{owner}/{repo}/actions/jobs/{job}/logs`: of its `attempt`
/// (1-based, as the job list's `attempt`), else of its latest.
fn read_job_log(get: Get, repo: &str, job: u64, attempt: Option<u64>) -> Result<Option<String>> {
    let mut path = format!("repos/{}/actions/jobs/{job}/logs", slug(repo));
    if let Some(a) = attempt {
        path.push_str(&format!("?attempt={a}"));
    }
    let answer = get(&path)?;
    match answer.code {
        200 => Ok(Some(answer.body)),
        404 => Ok(None),
        _ => Err(http_error(&path, &answer)),
    }
}

/// The full sha of the commit `rev` of `repo` (a sha, short or full, or a
/// branch), from `GET /repos/{owner}/{repo}/git/commits/{rev}`.
fn read_commit_sha(get: Get, repo: &str, rev: &str) -> Result<Option<String>> {
    let path = format!(
        "repos/{}/git/commits/{}?stat=false&verification=false&files=false",
        slug(repo),
        encode_path(rev, false)
    );
    let answer = get(&path)?;
    match answer.code {
        200 => {
            let v: Value = serde_json::from_str(&answer.body)
                .with_context(|| format!("GET {path}: not JSON"))?;
            v.get("sha")
                .and_then(Value::as_str)
                .filter(|s| crate::git::is_rev(s))
                .map(|s| Some(s.to_string()))
                .ok_or_else(|| anyhow!("GET {path}: no commit sha"))
        }
        404 => Ok(None),
        _ => Err(http_error(&path, &answer)),
    }
}

/// The dependencies of an MR, from `GET
/// /repos/{owner}/{repo}/issues/{n}/dependencies`, page by page (up to 20
/// pages). Forgejo lists one that the caller cannot read without its repo;
/// such ones are left out.
fn read_dependencies(get: Get, repo: &str, number: u64) -> Result<Option<Vec<(String, u64)>>> {
    let mut out = Vec::new();
    for page in 1..=20 {
        let path = format!(
            "repos/{}/issues/{number}/dependencies?limit={OPEN_PAGE_LIMIT}&page={page}",
            slug(repo)
        );
        let answer = get(&path)?;
        let listed: Vec<Value> = match answer.code {
            200 => serde_json::from_str::<Option<_>>(&answer.body)
                .with_context(|| format!("GET {path}: not a JSON list"))?
                .unwrap_or_default(),
            404 => return Ok(None),
            _ => return Err(http_error(&path, &answer)),
        };
        out.extend(listed.iter().filter_map(|i| {
            let name = i.pointer("/repository/full_name")?.as_str()?;
            Some((name.to_string(), i.get("number")?.as_u64()?))
        }));
        if listed.len() < OPEN_PAGE_LIMIT {
            break;
        }
    }
    Ok(Some(out))
}

/// `s` for a URL path: anything but letters, digits, `._-` and, with
/// `keep_slash`, `/` percent-encoded.
fn encode_path(s: &str, keep_slash: bool) -> String {
    s.bytes()
        .map(|b| match b {
            b'/' if keep_slash => "/".to_string(),
            b if b.is_ascii_alphanumeric() || b"._-".contains(&b) => (b as char).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// `repos/{owner}/{repo}/pulls/{base}/{branch}`, percent-encoded: the
/// branch keeps its `/`, which the route's `*` takes; the base's `/` is
/// `%2F`, which the route's `{base}` would otherwise end at.
fn pr_of_branch_path(repo: &str, base: &str, branch: &str) -> String {
    format!(
        "repos/{}/pulls/{}/{}",
        slug(repo),
        encode_path(base, false),
        encode_path(branch, true)
    )
}

/// The MR from `branch` into `base`, from `GET
/// /repos/{owner}/{repo}/pulls/{base}/{branch}`. Forgejo (17) answers with
/// an MR of that head and base branch, open, closed or merged, also after
/// its branch was deleted, and 404 without one; of several, any one.
fn read_pr_of_branch(get: Get, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
    let path = pr_of_branch_path(repo, base, branch);
    let answer = get(&path)?;
    match answer.code {
        200 => {
            let v: Value = serde_json::from_str(&answer.body)
                .with_context(|| format!("GET {path}: not JSON"))?;
            PrInfo::from_api(&v).map(Some)
        }
        404 => Ok(None),
        _ => Err(http_error(&path, &answer)),
    }
}

/// The anonymous Forgejo API, through curl. The manifest repos must be
/// public for this to work.
pub struct AnonApi {
    pub base: String,
}

impl AnonApi {
    pub fn from_env() -> Self {
        Self { base: api_base() }
    }

    fn get(&self, path: &str) -> Result<Answer> {
        let (code, body) = api_get(&self.base, path, None, false)?;
        Ok(Answer {
            code,
            body,
            authed: false,
        })
    }
}

const ANON_HINT: &str = "the repo must be public; see `swl agent-hooks show-document forge`";

impl PrReader for AnonApi {
    fn pr(&self, repo: &str, number: u64) -> Result<Option<PrInfo>> {
        read_pr(&|p| self.get(p), repo, number)
    }

    fn commit_status(&self, repo: &str, sha: &str) -> Result<Option<CiState>> {
        read_commit_status(&|p| self.get(p), repo, sha)
    }

    fn open_pr_from(&self, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
        read_open_pr_from(&|p| self.get(p), repo, base, branch)
    }

    fn pr_of_branch(&self, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
        read_pr_of_branch(&|p| self.get(p), repo, base, branch)
    }

    fn open_prs(&self, repo: &str) -> Result<Option<Vec<PrInfo>>> {
        read_open_prs(&|p| self.get(p), repo)
    }
}

/// Overrides the path of fj's `keys.json`, e.g. for tests.
pub const FJ_KEYS_ENV: &str = "SWL_FJ_KEYS";

/// fj's logins: `$SWL_FJ_KEYS`, else `$XDG_DATA_HOME/forgejo-cli/keys.json`
/// (`~/.local/share/forgejo-cli/keys.json`).
pub fn fj_keys_path() -> Option<PathBuf> {
    let var = |k: &str| env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(p) = var(FJ_KEYS_ENV) {
        return Some(p);
    }
    let data = var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share")))?;
    Some(data.join("forgejo-cli/keys.json"))
}

/// fj's login to the forge host in a `keys.json`.
#[derive(Debug, PartialEq, Eq)]
pub enum FjLogin {
    None,
    Token(String),
    /// An OAuth login whose `expires_at` has passed.
    Expired,
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Unix seconds of a timestamp of the forge or fj: the `time` crate's default form
/// `[year, ordinal, hour, minute, second, nanosecond, offset h, m, s]` that
/// fj writes, Unix seconds, or RFC 3339. `None` for anything else.
pub fn expiry_seconds(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::Array(a) => {
            let n: Vec<i64> = a.iter().map(Value::as_i64).collect::<Option<_>>()?;
            let (year, ordinal, h, m, sec) =
                (n.first()?, n.get(1)?, n.get(2)?, n.get(3)?, n.get(4)?);
            let offset = n.get(6).unwrap_or(&0) * 3600
                + n.get(7).unwrap_or(&0) * 60
                + n.get(8).unwrap_or(&0);
            let days = days_from_civil(*year, 1, 1) + ordinal - 1;
            Some(days * 86400 + h * 3600 + m * 60 + sec - offset)
        }
        Value::String(s) => {
            let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
            let days = days_from_civil(num(0..4)?, num(5..7)?, num(8..10)?);
            let secs = days * 86400 + num(11..13)? * 3600 + num(14..16)? * 60 + num(17..19)?;
            let rest = s
                .get(19..)?
                .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
            let offset = match rest {
                "Z" | "z" => 0,
                _ => {
                    let sign = match rest.get(..1)? {
                        "+" => 1,
                        "-" => -1,
                        _ => return None,
                    };
                    let oh: i64 = rest.get(1..3)?.parse().ok()?;
                    let om: i64 = rest.get(4..6)?.parse().ok()?;
                    sign * (oh * 3600 + om * 60)
                }
            };
            Some(secs - offset)
        }
        _ => None,
    }
}

/// The login to the forge host in fj's `keys.json`, judged at Unix time
/// `now`. An `expires_at` that cannot be read is taken as not expired: a
/// rejected token is reported when it is used.
pub fn fj_login(keys_json: &str, now: i64) -> Result<FjLogin> {
    let v: Value = serde_json::from_str(keys_json).context("fj's keys.json is not JSON")?;
    let Some(host) = v.pointer(&format!("/hosts/{FORGE_HOST}")) else {
        return Ok(FjLogin::None);
    };
    let Some(token) = host
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        return Ok(FjLogin::None);
    };
    if host
        .get("expires_at")
        .and_then(expiry_seconds)
        .is_some_and(|t| t <= now)
    {
        return Ok(FjLogin::Expired);
    }
    Ok(FjLogin::Token(token.to_string()))
}

/// Whether the API base may receive the token: `https://` to the forge
/// itself, or a test server on the loopback interface. An authority with
/// user info (`@`) is refused.
pub fn token_allowed(base: &str) -> bool {
    let (https, rest) = match (base.strip_prefix("https://"), base.strip_prefix("http://")) {
        (Some(rest), _) => (true, rest),
        (None, Some(rest)) => (false, rest),
        (None, None) => return false,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    (https && host == FORGE_HOST) || matches!(host, "127.0.0.1" | "localhost")
}

/// The reader for `status`, `ls`, `start`, `land` and `bump`: with fj's
/// login when there is one, which reads private repos (the consumers) and
/// public ones alike; anonymously without one. When the forge rejects the
/// token (401 or 403), one warning, and the rest of the run reads
/// anonymously: what that cannot see is [`LOGIN_REJECTED`]. Reads only.
/// The token never reaches a command line or the output.
///
/// A [`ForgeReader::memoised`] reader asks each URL once per run, its
/// threads sharing the answers, and asks no more once the forge could not
/// be reached.
pub struct ForgeReader {
    base: String,
    token: Option<String>,
    /// Set when the forge rejected the token.
    rejected: AtomicBool,
    /// The answer to each GET, by path, in a memoised reader.
    answers: Option<Memo<String, Result<Answer, String>>>,
}

/// What a 404 means without an fj login.
pub const NOT_FOUND_WITHOUT_LOGIN: &str =
    "not readable anonymously, and no fj login: no such MR, or the repo is private";

const AUTH_HINT: &str = "with fj's login";

impl ForgeReader {
    /// With fj's login to the forge host, if there is a usable one; a login
    /// that cannot be used is a warning.
    pub fn from_env() -> Self {
        let base = api_base();
        let token = match Self::fj_token(&base) {
            Ok(t) => t,
            Err(e) => {
                crate::style::tell(
                    "swl",
                    crate::style::Tone::Warn,
                    format!("warning: not using fj's login: {e:#}"),
                );
                None
            }
        };
        Self {
            base,
            token,
            rejected: AtomicBool::new(false),
            answers: None,
        }
    }

    /// With [`TOKEN_ENV`]'s token.
    pub fn from_token_env() -> Result<Self> {
        let base = api_base();
        Ok(Self {
            token: Some(env_token(&base)?),
            base,
            rejected: AtomicBool::new(false),
            answers: None,
        })
    }

    /// This reader, asking each URL once and an unreachable forge no more.
    pub fn memoised(self) -> Self {
        Self {
            answers: Some(Memo::default()),
            ..self
        }
    }

    /// fj's usable token for the API `base`, if any; an expired login, or a
    /// base that is not the forge, is an error.
    pub fn fj_token(base: &str) -> Result<Option<String>> {
        let Some(path) = fj_keys_path() else {
            return Ok(None);
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        match fj_login(&text, now).with_context(|| path.display().to_string())? {
            FjLogin::None => Ok(None),
            FjLogin::Expired => {
                bail!("it has expired; run fj auth login")
            }
            FjLogin::Token(_) if !token_allowed(base) => {
                bail!("not sending fj's token to {base}, which is not the forge")
            }
            FjLogin::Token(t) => Ok(Some(t)),
        }
    }

    /// The answer to a GET of `path`, once per path in a memoised reader.
    fn get(&self, path: &str) -> Result<Answer> {
        match &self.answers {
            None => self.ask(path),
            Some(answers) => answers
                .get_or(path.to_string(), || {
                    self.ask(path).map_err(|e| format!("{e:#}"))
                })
                .map_err(anyhow::Error::msg),
        }
    }

    /// A GET of `path` with the token, unless there is none or the forge
    /// rejected it; then anonymously. The first rejection is a warning.
    fn ask(&self, path: &str) -> Result<Answer> {
        let memoised = self.answers.is_some();
        if let Some(token) = self.token.as_deref()
            && !self.rejected.load(Ordering::SeqCst)
        {
            let (code, body) = api_get(&self.base, path, Some(token), memoised)?;
            if !matches!(code, 401 | 403) {
                return Ok(Answer {
                    code,
                    body,
                    authed: true,
                });
            }
            if !self.rejected.swap(true, Ordering::SeqCst) {
                crate::style::tell_at_once(
                    "swl",
                    crate::style::Tone::Warn,
                    format!(
                        "warning: {LOGIN_REJECTED} (HTTP {code}); reading the forge anonymously"
                    ),
                );
            }
        }
        let (code, body) = api_get(&self.base, path, None, memoised)?;
        Ok(Answer {
            code,
            body,
            authed: false,
        })
    }

    /// `read`, but nothing found once the forge rejected the token is
    /// [`LOGIN_REJECTED`]: what the anonymous API cannot see may be there.
    fn found<T>(&self, read: Result<Option<T>>) -> Result<Option<T>> {
        match read {
            Ok(None) if self.rejected.load(Ordering::SeqCst) => bail!(LOGIN_REJECTED),
            read => read,
        }
    }
}

impl PrReader for ForgeReader {
    fn pr(&self, repo: &str, number: u64) -> Result<Option<PrInfo>> {
        self.found(read_pr(&|p| self.get(p), repo, number))
    }

    fn commit_status(&self, repo: &str, sha: &str) -> Result<Option<CiState>> {
        self.found(read_commit_status(&|p| self.get(p), repo, sha))
    }

    fn open_pr_from(&self, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
        self.found(read_open_pr_from(&|p| self.get(p), repo, base, branch))
    }

    fn pr_of_branch(&self, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
        self.found(read_pr_of_branch(&|p| self.get(p), repo, base, branch))
    }

    fn open_prs(&self, repo: &str) -> Result<Option<Vec<PrInfo>>> {
        self.found(read_open_prs(&|p| self.get(p), repo))
    }

    /// With fj's login, as the cancels that follow are asked; anonymously
    /// without one (a dry run). Once the forge rejected the token, an
    /// anonymous 404 is [`LOGIN_REJECTED`]: the repo may be private.
    fn mr_runs(
        &self,
        repo: &str,
        number: u64,
        head: &str,
        workflow: &str,
    ) -> Result<Vec<ActionRun>> {
        let get = |p: &str| {
            let answer = self.get(p)?;
            if answer.code == 404 && !answer.authed && self.rejected.load(Ordering::SeqCst) {
                bail!(LOGIN_REJECTED);
            }
            Ok(answer)
        };
        read_mr_runs(&get, repo, number, head, workflow)
    }

    fn head_runs(&self, repo: &str, head: &str) -> Result<Vec<ActionRun>> {
        let get = |p: &str| {
            let answer = self.get(p)?;
            if answer.code == 404 && !answer.authed && self.rejected.load(Ordering::SeqCst) {
                bail!(LOGIN_REJECTED);
            }
            Ok(answer)
        };
        read_head_runs(&get, repo, head, None)
    }

    fn dependencies(&self, repo: &str, number: u64) -> Result<Vec<(String, u64)>> {
        self.found(read_dependencies(&|p| self.get(p), repo, number))?
            .with_context(|| self.missing(repo, &format!("MR {number}")))
    }

    fn status_checks(&self, repo: &str, sha: &str) -> Result<Option<Vec<StatusCheck>>> {
        self.found(read_status_checks(&|p| self.get(p), repo, sha))
    }

    fn required_checks(&self, repo: &str, branch: &str) -> Result<Option<Vec<String>>> {
        read_required_checks(&|p| self.get(p), repo, branch)
    }

    fn not_found(&self) -> &'static str {
        match self.token {
            Some(_) => "no such MR",
            None => NOT_FOUND_WITHOUT_LOGIN,
        }
    }
}

/// The reads of `swl ci log`: runs, jobs and job logs, with fj's login as
/// the other reads; `Ok(None)` is a 404.
impl ForgeReader {
    pub fn action_run(&self, repo: &str, id: u64) -> Result<Option<ActionRun>> {
        self.found(read_action_run(&|p| self.get(p), repo, id))
    }

    pub fn run_by_number(&self, repo: &str, number: u64) -> Result<Option<ActionRun>> {
        self.found(read_run_by_number(&|p| self.get(p), repo, number))
    }

    pub fn run_jobs(&self, repo: &str, run: u64) -> Result<Option<Vec<ActionJob>>> {
        self.found(read_run_jobs(&|p| self.get(p), repo, run))
    }

    /// The newest runs that a push to `repo` started.
    pub fn push_runs(&self, repo: &str) -> Result<Vec<ActionRun>> {
        read_push_runs(&|p| self.get(p), repo)
    }

    /// When the latest attempt of a job started, in Unix seconds; `None` for
    /// one that no runner has taken.
    pub fn job_started(&self, repo: &str, job: u64) -> Result<Option<i64>> {
        read_job_started(&|p| self.get(p), repo, job)
    }

    pub fn job_log(&self, repo: &str, job: u64, attempt: Option<u64>) -> Result<Option<String>> {
        self.found(read_job_log(&|p| self.get(p), repo, job, attempt))
    }

    /// The text of the file at `path` in the commit `rev`; `None` when the
    /// commit has none.
    pub fn file_at(&self, repo: &str, path: &str, rev: &str) -> Result<Option<String>> {
        let path = format!(
            "repos/{}/raw/{}?ref={}",
            slug(repo),
            encode_path(path, true),
            encode_path(rev, false)
        );
        let answer = self.get(&path)?;
        self.found(match answer.code {
            200 => Ok(Some(answer.body)),
            404 => Ok(None),
            _ => Err(http_error(&path, &answer)),
        })
    }

    pub fn commit_sha(&self, repo: &str, rev: &str) -> Result<Option<String>> {
        self.found(read_commit_sha(&|p| self.get(p), repo, rev))
    }

    /// What a 404 of `what` (`run 12`, `commit abc`) of `repo` means for
    /// this reader.
    pub fn missing(&self, repo: &str, what: &str) -> String {
        match self.token {
            Some(_) => format!("{repo}: no {what}"),
            None => format!(
                "{repo}: {what} not readable anonymously, and no fj login (fj auth login): \
                 no such {what}, or the repo is private"
            ),
        }
    }
}

/// What the forge said to a merge request (`POST .../pulls/{n}/merge`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// Merged now.
    Merged,
    /// Scheduled: it merges when its checks succeed (also when it was
    /// scheduled before).
    Scheduled,
    /// A 405 with an empty message: Forgejo's answer for an MR merged
    /// already. Only a re-read of the MR confirms it.
    AlreadyMerged,
    /// The user may not merge it (permissions, the merge whitelist, a merge
    /// style the repo does not allow): for the owner.
    Refused(String),
    /// Branch protection: a required status check has not passed (yet).
    ChecksPending(String),
    /// Branch protection: approvals are missing, changes are requested, or
    /// official reviews are requested.
    NeedsApproval(String),
    /// Not mergeable by fast-forward: the base moved, rebase the branch.
    NotFastForward(String),
    /// The MR head is not the commit asked for: it moved.
    HeadMoved(String),
    /// The forge is not ready (still checking mergeability); try again.
    TryLater(String),
    /// HTTP 500: what Forgejo (17) answers to a fast-forward-only merge of
    /// a head that does not contain the base, with an empty message. The
    /// caller tells it by git ancestry ([`crate::land::Lander`]).
    ServerError(String),
}

/// The outcome of a merge request from Forgejo's answer: 200 merged, 201
/// scheduled for when checks succeed, 403 and 405 refusals, 409 conflicts.
/// A 405 of branch protection (`not allowed to merge [reason: …]`) is told
/// by its reason, as Forgejo's source words it (not verified against a
/// running Forgejo): required status checks, a head behind the base,
/// approvals and reviews; one with an empty message is
/// [`MergeOutcome::AlreadyMerged`]; anything else is a refusal. A 500 is
/// [`MergeOutcome::ServerError`].
pub fn merge_outcome(code: u16, body: &str) -> Result<MergeOutcome> {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("message")?.as_str().map(|m| m.trim().to_string()))
        .unwrap_or_else(|| body.trim().to_string());
    let lower = message.to_ascii_lowercase();
    let why = if message.is_empty() {
        format!("HTTP {code}")
    } else {
        format!("HTTP {code}: {message}")
    };
    Ok(match code {
        200 | 204 => MergeOutcome::Merged,
        201 | 202 => MergeOutcome::Scheduled,
        409 if lower.contains("already scheduled") => MergeOutcome::Scheduled,
        409 if lower.contains("head out of date") || lower.contains("does not match") => {
            MergeOutcome::HeadMoved(why)
        }
        409 => MergeOutcome::NotFastForward(why),
        405 if message.is_empty() => MergeOutcome::AlreadyMerged,
        405 if lower.contains("try again later") => MergeOutcome::TryLater(why),
        405 if lower.contains("status check") => MergeOutcome::ChecksPending(why),
        405 if ["behind", "not up to date", "rebase"]
            .iter()
            .any(|m| lower.contains(m)) =>
        {
            MergeOutcome::NotFastForward(why)
        }
        405 if [
            "approval",
            "requested changes",
            "changes requested",
            "review",
        ]
        .iter()
        .any(|m| lower.contains(m)) =>
        {
            MergeOutcome::NeedsApproval(why)
        }
        401 => bail!(LOGIN_REJECTED),
        403 | 405 => MergeOutcome::Refused(why),
        500 => MergeOutcome::ServerError(why),
        _ => bail!("merge request: {why}"),
    })
}

/// What the forge said to cancelling a scheduled merge (`DELETE
/// .../pulls/{n}/merge`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelOutcome {
    /// 204: the scheduled merge is cancelled.
    Cancelled,
    /// 404: none was scheduled.
    NoneScheduled,
    /// 403: the user may not cancel another user's schedule.
    Refused(String),
}

/// The outcome of a cancel request from Forgejo's answer.
pub fn cancel_outcome(code: u16, body: &str) -> Result<CancelOutcome> {
    Ok(match code {
        200 | 204 => CancelOutcome::Cancelled,
        404 => CancelOutcome::NoneScheduled,
        401 => bail!(LOGIN_REJECTED),
        403 => CancelOutcome::Refused(api_why(code, body)),
        _ => bail!("cancelling a scheduled merge: {}", api_why(code, body)),
    })
}

/// What the forge said to marking an MR merged by hand (`POST
/// .../pulls/{n}/merge` with `manually-merged`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkOutcome {
    /// 200: the MR is merged, at the commit given.
    Marked,
    /// 403, 404 (a closed MR) or 405: manual merges are not allowed in the
    /// repo's settings, or the user may not merge.
    Refused(String),
    /// A 405 with an empty message: Forgejo's answer for an MR merged
    /// already. Only a re-read of the MR confirms it.
    AlreadyMerged,
    /// 409: the forge does not find the commit in the base branch.
    Conflict(String),
}

/// The outcome of marking an MR merged from Forgejo's answer.
pub fn mark_outcome(code: u16, body: &str) -> Result<MarkOutcome> {
    Ok(match code {
        200 | 204 => MarkOutcome::Marked,
        401 => bail!(LOGIN_REJECTED),
        405 if api_message(body).is_empty() => MarkOutcome::AlreadyMerged,
        403..=405 => MarkOutcome::Refused(api_why(code, body)),
        409 => MarkOutcome::Conflict(api_why(code, body)),
        _ => bail!("marking merged: {}", api_why(code, body)),
    })
}

/// `HTTP <code>: <the message of the API's answer>`; JSON without a message
/// (Forgejo's 409 to a wrong merge commit is `{}`) is none.
fn api_why(code: u16, body: &str) -> String {
    let message = api_message(body);
    match message.is_empty() {
        true => format!("HTTP {code}"),
        false => format!("HTTP {code}: {message}"),
    }
}

/// The message of the API's answer, trimmed: empty for JSON without one.
fn api_message(body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(v) => v["message"].as_str().unwrap_or("").trim().to_string(),
        Err(_) => body.trim().to_string(),
    }
}

/// When a requested merge happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeWhen {
    /// Now: the checks are green already.
    Now,
    /// When the checks succeed (Forgejo's `merge_when_checks_succeed`). Forgejo
    /// merges a scheduled MR on a later commit status event only, so this is
    /// for checks that have not finished.
    ChecksSucceed,
}

/// What the forge said to closing an MR (`PATCH .../pulls/{n}` with
/// `state: closed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseOutcome {
    Closed,
    /// The user may not close it (HTTP 403): for the owner.
    Refused(String),
}

/// The forge writes of `swl land`, `swl bump` and `swl publish`: marking an
/// MR ready, opening one, requesting its merge, commenting on one and
/// closing one; for `swl land --direct`, cancelling a scheduled merge and
/// marking an MR merged; cancelling a landed MR's CI runs.
pub trait ForgeWriter {
    /// Makes the MR `repo#number` depend on `on`: it merges only after it.
    /// Forgejo answers an existing dependency with HTTP 500: ask
    /// [`PrReader::dependencies`] first.
    fn add_dependency(&self, _repo: &str, _number: u64, _on: &MrRef) -> Result<()> {
        bail!("this writer does not set dependencies")
    }
    /// Sets the MR's title (a draft is marked ready by dropping `WIP:`).
    fn set_title(&self, repo: &str, number: u64, title: &str) -> Result<()>;
    /// Sets the MR's description.
    fn set_body(&self, repo: &str, number: u64, body: &str) -> Result<()>;
    /// Requests a fast-forward merge of `head`, now or when checks succeed,
    /// deleting the branch after the merge unless `keep_branch`.
    fn request_merge(
        &self,
        repo: &str,
        number: u64,
        head: &str,
        when: MergeWhen,
        keep_branch: bool,
    ) -> Result<MergeOutcome>;
    /// Opens an MR of the branch `head` into `base`; the MR as the forge
    /// has it. A [`PrExists`] error when the forge has one already.
    fn create_pr(
        &self,
        repo: &str,
        base: &str,
        head: &str,
        title: &str,
        body: &str,
    ) -> Result<PrInfo>;
    /// Adds a comment to the MR.
    fn comment(&self, repo: &str, number: u64, body: &str) -> Result<()>;
    /// Closes the MR without merging it.
    fn close_pr(&self, repo: &str, number: u64) -> Result<CloseOutcome>;
    /// Reopens the closed MR: its CI runs again (the workflows' `reopened`
    /// event). `Some(why)` when the forge refused it (HTTP 403).
    fn reopen_pr(&self, repo: &str, number: u64) -> Result<Option<String>>;
    /// Cancels the MR's scheduled merge, if any.
    fn cancel_scheduled_merge(&self, repo: &str, number: u64) -> Result<CancelOutcome>;
    /// Marks the MR merged by hand at `commit`, which its base branch has.
    fn mark_merged(&self, repo: &str, number: u64, commit: &str) -> Result<MarkOutcome>;
    /// Cancels the Actions run `run` (also a finished one: nothing to do).
    fn cancel_run(&self, repo: &str, run: u64) -> Result<()>;
    /// The login of the user it writes as; `None` when not known.
    fn login(&self) -> Result<Option<String>> {
        Ok(None)
    }
}

/// The MR's page on the forge, where it can be closed by hand.
pub fn pr_url(repo: &str, number: u64) -> String {
    format!(
        "{}/{}/pulls/{number}",
        git_base().trim_end_matches('/'),
        slug(repo)
    )
}

/// The title without a draft prefix (Forgejo's `WIP:` and `[WIP]`).
pub fn ready_title(title: &str) -> String {
    let t = title.trim_start();
    for prefix in ["WIP:", "[WIP]"] {
        if t.len() >= prefix.len() && t[..prefix.len()].eq_ignore_ascii_case(prefix) {
            return t[prefix.len()..].trim_start().to_string();
        }
    }
    t.to_string()
}

/// Whether the draft `info` has a `WIP:` (or `[WIP]`) title, which it
/// loses as it boards the lander's train ([`ready_title`]); a draft without
/// one is for anyone to mark ready.
pub fn has_wip_title(info: &PrInfo) -> bool {
    ready_title(&info.title) != info.title.trim_start()
}

/// The REST API with fj's login, for writes. The token goes to curl on
/// stdin, only to the forge (or a loopback test server), and no redirect is
/// followed.
pub struct FjWriter {
    base: String,
    token: String,
    /// The answer of [`ForgeWriter::login`], once it had one.
    login: std::sync::OnceLock<Option<String>>,
}

impl FjWriter {
    pub fn from_env() -> Result<Self> {
        let base = api_base();
        match ForgeReader::fj_token(&base)? {
            Some(token) => Ok(Self {
                base,
                token,
                login: std::sync::OnceLock::new(),
            }),
            None => bail!(
                "swl writes to the forge with fj's login, and there is none for {FORGE_HOST}: \
                 run fj auth login"
            ),
        }
    }

    /// With [`TOKEN_ENV`]'s token.
    pub fn from_token_env() -> Result<Self> {
        let base = api_base();
        Ok(Self {
            token: env_token(&base)?,
            base,
            login: std::sync::OnceLock::new(),
        })
    }

    fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, String)> {
        http(&Request {
            method,
            url: &format!("{}/{path}", self.base.trim_end_matches('/')),
            token: Some(&self.token),
            accept: "application/json",
            body: body.map(Value::to_string).as_deref(),
            what: "forge API",
            skip_unreachable: false,
        })
    }
}

impl FjWriter {
    /// Reruns the finished job `job` and those that need it; Forgejo answers
    /// 400 while the job runs or waits.
    pub fn rerun_job(&self, repo: &str, job: u64) -> Result<()> {
        let path = format!("repos/{}/actions/jobs/{job}/rerun", slug(repo));
        match self.send("POST", &path, None)? {
            (200 | 204, _) => Ok(()),
            (401, _) => bail!(LOGIN_REJECTED),
            (code, text) => bail!("POST {path}: {}", api_why(code, &text)),
        }
    }

    /// `PATCH /repos/{owner}/{repo}/pulls/{n}` with `fields`.
    fn edit_pr(&self, repo: &str, number: u64, fields: Value) -> Result<()> {
        let path = format!("repos/{}/pulls/{number}", slug(repo));
        match self.send("PATCH", &path, Some(&fields))? {
            (200 | 201, _) => Ok(()),
            (401, _) => bail!(LOGIN_REJECTED),
            (code, body) => bail!("PATCH {path}: HTTP {code}: {}", body.trim()),
        }
    }
}

/// The body of a merge request: fast-forward only, at `head`, deleting the
/// branch unless `keep_branch`; with `merge_when_checks_succeed` for
/// [`MergeWhen::ChecksSucceed`].
pub fn merge_request_body(head: &str, when: MergeWhen, keep_branch: bool) -> Value {
    let mut body = serde_json::json!({
        "Do": "fast-forward-only",
        "delete_branch_after_merge": !keep_branch,
        "head_commit_id": head,
    });
    if when == MergeWhen::ChecksSucceed {
        body["merge_when_checks_succeed"] = true.into();
    }
    body
}

/// The body of marking an MR merged by hand at `commit` (Forgejo's
/// `MergePullRequestOption`, whose `MergeCommitID` has no JSON name of its
/// own).
pub fn mark_merged_body(commit: &str) -> Value {
    serde_json::json!({ "Do": "manually-merged", "MergeCommitID": commit })
}

impl FjWriter {
    /// Sets the MR's state, `open` or `closed`; `Some(why)` when the forge
    /// refused it (HTTP 403).
    fn set_pr_state(&self, repo: &str, number: u64, state: &str) -> Result<Option<String>> {
        let path = format!("repos/{}/pulls/{number}", slug(repo));
        let fields = serde_json::json!({ "state": state });
        match self.send("PATCH", &path, Some(&fields))? {
            (200 | 201, _) => Ok(None),
            (401, _) => bail!(LOGIN_REJECTED),
            (403, text) => Ok(Some(format!(
                "HTTP 403: {}",
                serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v.get("message")?.as_str().map(str::to_string))
                    .unwrap_or_else(|| text.trim().to_string())
            ))),
            (code, text) => bail!("PATCH {path}: HTTP {code}: {}", text.trim()),
        }
    }
}

impl ForgeWriter for FjWriter {
    fn add_dependency(&self, repo: &str, number: u64, on: &MrRef) -> Result<()> {
        let path = format!("repos/{}/issues/{number}/dependencies", slug(repo));
        let on_slug = slug(&on.repo);
        let (owner, name) = on_slug.split_once('/').unwrap_or(("", &on_slug));
        let body = serde_json::json!({ "owner": owner, "repo": name, "index": on.number });
        match self.send("POST", &path, Some(&body))? {
            (200 | 201, _) => Ok(()),
            (401, _) => bail!(LOGIN_REJECTED),
            (code @ (403 | 404), _) => bail!(
                "HTTP {code}: the login may not set dependencies of {repo} (it needs write access \
                 and the scope write:issue)"
            ),
            (code, text) => bail!("POST {path}: {}", api_why(code, &text)),
        }
    }

    fn set_title(&self, repo: &str, number: u64, title: &str) -> Result<()> {
        self.edit_pr(repo, number, serde_json::json!({ "title": title }))
    }

    fn set_body(&self, repo: &str, number: u64, body: &str) -> Result<()> {
        self.edit_pr(repo, number, serde_json::json!({ "body": body }))
    }

    fn request_merge(
        &self,
        repo: &str,
        number: u64,
        head: &str,
        when: MergeWhen,
        keep_branch: bool,
    ) -> Result<MergeOutcome> {
        let path = format!("repos/{}/pulls/{number}/merge", slug(repo));
        let body = merge_request_body(head, when, keep_branch);
        let (code, text) = self.send("POST", &path, Some(&body))?;
        merge_outcome(code, &text).with_context(|| format!("POST {path}"))
    }

    fn create_pr(
        &self,
        repo: &str,
        base: &str,
        head: &str,
        title: &str,
        body: &str,
    ) -> Result<PrInfo> {
        let path = format!("repos/{}/pulls", slug(repo));
        let request =
            serde_json::json!({ "base": base, "head": head, "title": title, "body": body });
        match self.send("POST", &path, Some(&request))? {
            (201, text) => {
                let v: Value = serde_json::from_str(&text)
                    .with_context(|| format!("POST {path}: not JSON"))?;
                PrInfo::from_api(&v)
            }
            (401, _) => bail!(LOGIN_REJECTED),
            (code @ (409 | 422), text) => {
                Err(PrExists(format!("POST {path}: HTTP {code}: {}", text.trim())).into())
            }
            (code, text) => bail!("POST {path}: HTTP {code}: {}", text.trim()),
        }
    }

    fn comment(&self, repo: &str, number: u64, body: &str) -> Result<()> {
        let path = format!("repos/{}/issues/{number}/comments", slug(repo));
        match self.send("POST", &path, Some(&serde_json::json!({ "body": body })))? {
            (200 | 201, _) => Ok(()),
            (401, _) => bail!(LOGIN_REJECTED),
            (code, text) => bail!("POST {path}: {}", api_why(code, &text)),
        }
    }

    fn close_pr(&self, repo: &str, number: u64) -> Result<CloseOutcome> {
        Ok(match self.set_pr_state(repo, number, "closed")? {
            None => CloseOutcome::Closed,
            Some(why) => CloseOutcome::Refused(why),
        })
    }

    fn reopen_pr(&self, repo: &str, number: u64) -> Result<Option<String>> {
        self.set_pr_state(repo, number, "open")
    }

    fn cancel_scheduled_merge(&self, repo: &str, number: u64) -> Result<CancelOutcome> {
        let path = format!("repos/{}/pulls/{number}/merge", slug(repo));
        let (code, text) = self.send("DELETE", &path, None)?;
        cancel_outcome(code, &text).with_context(|| format!("DELETE {path}"))
    }

    fn mark_merged(&self, repo: &str, number: u64, commit: &str) -> Result<MarkOutcome> {
        let path = format!("repos/{}/pulls/{number}/merge", slug(repo));
        let (code, text) = self.send("POST", &path, Some(&mark_merged_body(commit)))?;
        mark_outcome(code, &text).with_context(|| format!("POST {path}"))
    }

    fn cancel_run(&self, repo: &str, run: u64) -> Result<()> {
        let path = format!("repos/{}/actions/runs/{run}/cancel", slug(repo));
        match self.send("POST", &path, None)? {
            (200 | 204, _) => Ok(()),
            (401, _) => bail!(LOGIN_REJECTED),
            (code, text) => bail!("POST {path}: {}", api_why(code, &text)),
        }
    }

    /// `GET /user`, asked once.
    fn login(&self) -> Result<Option<String>> {
        if let Some(login) = self.login.get() {
            return Ok(login.clone());
        }
        let login = match self.send("GET", "user", None)? {
            (200, text) => serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("login")?.as_str().map(str::to_string)),
            (401, _) => bail!(LOGIN_REJECTED),
            (code, text) => bail!("GET user: {}", api_why(code, &text)),
        };
        Ok(self.login.get_or_init(|| login).clone())
    }
}

/// The error of [`ForgeWriter::create_pr`] when the forge answers 409 or 422:
/// it has an MR of that head and base branch already.
#[derive(Debug)]
pub struct PrExists(String);

impl std::fmt::Display for PrExists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PrExists {}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(json: &str) -> Result<PrInfo> {
        PrInfo::from_api(&serde_json::from_str(json).unwrap())
    }

    #[test]
    fn the_anonymous_hint_names_a_bundled_topic() {
        let topic = ANON_HINT
            .split_once(&format!("`{} ", crate::agent_hooks::SHOW))
            .and_then(|(_, rest)| rest.strip_suffix('`'))
            .expect("ANON_HINT names a topic");
        let text = crate::agent_hooks::document(topic).expect("the topic is bundled");
        assert!(text.contains("public"), "{topic} does not say why");
    }

    #[test]
    fn after_a_rejected_login_a_404_of_ci_runs_is_the_rejection() {
        let (base, seen) = crate::github::tests::serve(vec![
            ("401 Unauthorized", r#"{"message":"token is required"}"#),
            ("404 Not Found", "{}"),
        ]);
        let reader = ForgeReader {
            base: format!("{base}/api/v1"),
            token: Some("fj-secret".into()),
            rejected: AtomicBool::new(false),
            answers: None,
        };
        let head = "a".repeat(40);
        let e = reader.mr_runs("swan-lake", 2, &head, "ci.yml").unwrap_err();
        assert_eq!(format!("{e:#}"), LOGIN_REJECTED);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(
            seen[0].ends_with("Authorization: token fj-secret"),
            "{seen:?}"
        );
        assert!(seen[1].ends_with(" -"), "{seen:?}");
    }

    #[test]
    fn the_mr_of_a_branch_is_asked_for_percent_encoded() {
        assert_eq!(
            pr_of_branch_path("swan-lake", "master", "sl-0091-x"),
            "repos/binarin/swan-lake/pulls/master/sl-0091-x"
        );
        // A `#` or `%` would end or change the path; the branch's `/` is
        // the route's `*`, the base's is not.
        assert_eq!(
            pr_of_branch_path("swan-lake", "release/1.0", "a#b%c/d e"),
            "repos/binarin/swan-lake/pulls/release%2F1.0/a%23b%25c/d%20e"
        );
    }

    #[test]
    fn api_states() {
        let open = api(r#"{"number":24,"state":"open","merged":false,"title":"t","head":{"sha":"abc","ref":"b"},"merge_commit_sha":null}"#).unwrap();
        assert_eq!(open.state, PrState::Open);
        assert_eq!(open.head_sha, "abc");
        let merged = api(r#"{"number":23,"state":"closed","merged":true,"head":{"sha":"abc","ref":"refs/pull/23/head"},"merge_commit_sha":"def"}"#).unwrap();
        assert_eq!(
            merged.state,
            PrState::Merged {
                merge_commit: "def".into()
            }
        );
        let closed = api(
            r#"{"number":2,"state":"closed","merged":false,"head":{"sha":"abc"},"merge_commit_sha":null}"#,
        )
        .unwrap();
        assert_eq!(closed.state, PrState::ClosedUnmerged);
        assert!(
            api(r#"{"number":2,"state":"closed","merged":true,"head":{"sha":"abc"}}"#).is_err()
        );
        assert!(api(r#"{"number":2,"state":"weird","merged":false,"head":{"sha":"a"}}"#).is_err());
        assert!(api(r#"{"state":"open"}"#).is_err());
    }

    #[test]
    fn api_head_ref_and_draft() {
        let open = api(r#"{"number":24,"state":"open","merged":false,"title":"t","draft":false,"head":{"sha":"abc","ref":"sl-1-x"}}"#).unwrap();
        assert_eq!(open.head_ref, "sl-1-x");
        assert!(!open.draft);
        assert_eq!((open.base_ref, open.head_repo), (None, None));
        let fork = api(r#"{"number":24,"state":"open","merged":false,"title":"t","head":{"sha":"abc","ref":"b","repo":{"full_name":"someone/fork"}},"base":{"ref":"master"}}"#).unwrap();
        assert_eq!(fork.base_ref.as_deref(), Some("master"));
        assert_eq!(fork.head_repo.as_deref(), Some("someone/fork"));
        let wip = api(r#"{"number":24,"state":"open","merged":false,"title":"WIP: t","head":{"sha":"abc","ref":"b"}}"#).unwrap();
        assert!(wip.draft);
        let draft = api(r#"{"number":24,"state":"open","merged":false,"title":"t","draft":true,"head":{"sha":"abc","ref":"b"}}"#).unwrap();
        assert!(draft.draft);
    }

    /// An open MR from `head` into `base`, as the list of open MRs has it.
    fn listed(n: u64, head: &str, base: &str) -> Value {
        serde_json::json!({
            "number": n, "state": "open", "merged": false, "title": "t",
            "head": { "sha": format!("sha{n}"), "ref": head }, "base": { "ref": base },
        })
    }

    /// An open MR that swl cannot read (as fj could not read swan-lake#53):
    /// no head sha, and null lists.
    fn malformed(n: u64, head: &str, base: &str) -> Value {
        serde_json::json!({
            "number": n, "state": "open", "merged": false, "title": "t",
            "head": { "sha": null, "ref": head }, "base": { "ref": base },
            "labels": null, "assignees": null,
        })
    }

    #[test]
    fn a_list_of_open_mrs_skips_those_it_cannot_read() {
        let page = [
            listed(1, "a", "master"),
            malformed(53, "b", "master"),
            serde_json::json!({ "state": "open" }),
            listed(54, "c", "master"),
        ];
        let numbers: Vec<u64> = open_prs_on_page("swan-lake", &page)
            .iter()
            .map(|p| p.number)
            .collect();
        assert_eq!(numbers, [1, 54]);
        let e = PrInfo::from_api(&page[1]).unwrap_err();
        assert_eq!(
            skipped_warning("swan-lake", &page[1], &e),
            format!(
                "warning: skipping swan-lake#53 ({}), an open MR that swl cannot read: MR 53 has \
                 no head sha",
                pr_url("swan-lake", 53)
            )
        );
        let e = PrInfo::from_api(&page[2]).unwrap_err();
        assert_eq!(
            skipped_warning("swan-lake", &page[2], &e),
            "warning: skipping swan-lake#?, an open MR that swl cannot read: no number in the pull \
             request JSON"
        );
    }

    #[test]
    fn the_open_mr_of_a_branch_matches_head_and_base_and_skips_those_it_cannot_read() {
        let page = [
            malformed(53, "other", "master"),
            listed(2, "feat", "release"),
            malformed(3, "feat", "master"),
            listed(4, "feat", "master"),
        ];
        let found = |base: &str, branch: &str| {
            open_pr_on_page("swan-lake", &page, base, branch).map(|p| p.number)
        };
        assert_eq!(found("master", "feat"), Some(4));
        assert_eq!(found("release", "feat"), Some(2));
        assert_eq!(found("master", "other"), None);
        assert_eq!(found("main", "feat"), None);
    }

    #[test]
    fn combined_commit_status() {
        let ci = |json: &str| CiState::from_api(&serde_json::from_str(json).unwrap());
        assert_eq!(
            ci(r#"{"state":"","sha":"","total_count":0,"statuses":null}"#),
            CiState::None
        );
        assert_eq!(
            ci(r#"{"state":"pending","total_count":2}"#),
            CiState::Pending
        );
        assert_eq!(ci(r#"{"state":"success","total_count":4}"#), CiState::Green);
        assert_eq!(
            ci(r#"{"state":"failure","total_count":4}"#),
            CiState::Failing("failure".into())
        );
    }

    /// A GET of one path answering `code` with `body`; 404 for any other.
    fn one_answer(path: &str, code: u16, body: &str) -> impl Fn(&str) -> Result<Answer> {
        let (path, body) = (path.to_string(), body.to_string());
        move |p: &str| {
            Ok(Answer {
                code: if p == path { code } else { 404 },
                body: body.clone(),
                authed: true,
            })
        }
    }

    #[test]
    fn a_commits_status_checks_and_a_branchs_required_ones() {
        let get = one_answer(
            "repos/binarin/c/commits/abc/status",
            200,
            r#"{"state":"pending","total_count":2,"statuses":[
                {"context":"ci","status":"success"},
                {"context":"build / nix (pull_request)","status":"pending"}]}"#,
        );
        let checks = read_status_checks(&get, "c", "abc").unwrap().unwrap();
        assert_eq!(
            checks
                .iter()
                .map(|c| (c.context.as_str(), c.pending()))
                .collect::<Vec<_>>(),
            [("ci", false), ("build / nix (pull_request)", true)]
        );
        assert_eq!(read_status_checks(&get, "c", "def").unwrap(), None);

        let branch = |json: &str| {
            let get = one_answer("repos/binarin/c/branches/master", 200, json);
            read_required_checks(&get, "c", "master").unwrap()
        };
        assert_eq!(
            branch(
                r#"{"name":"master","enable_status_check":true,"status_check_contexts":["ci","check / *"]}"#
            ),
            Some(vec!["ci".to_string(), "check / *".to_string()])
        );
        assert_eq!(
            branch(
                r#"{"name":"master","enable_status_check":false,"status_check_contexts":["ci"]}"#
            ),
            None
        );
        assert_eq!(
            branch(r#"{"name":"master","enable_status_check":true,"status_check_contexts":[]}"#),
            None
        );
        let get = one_answer("repos/binarin/c/branches/master", 200, "{}");
        assert_eq!(read_required_checks(&get, "c", "release").unwrap(), None);
    }

    #[test]
    fn required_contexts_are_globs() {
        assert!(context_matches("ci", "ci"));
        assert!(!context_matches("ci", "ci2"));
        assert!(context_matches("check / *", "check / nix (pull_request)"));
        assert!(!context_matches("check / *", "pr / nix (pull_request)"));
        assert!(context_matches("*/nix?", "a/nix1"));
        assert!(!context_matches("*/nix?", "a/nix"));
    }

    #[test]
    fn fj_login_token() {
        let keys = r#"{"hosts":{"forgejo.lynx-lizard.ts.net":{"type":"Application","name":"u","token":"t0k"}},"aliases":{},"default_ssh":[]}"#;
        assert_eq!(fj_login(keys, 0).unwrap(), FjLogin::Token("t0k".into()));
        assert_eq!(
            fj_login(r#"{"hosts":{"codeberg.org":{"token":"x"}}}"#, 0).unwrap(),
            FjLogin::None
        );
        assert_eq!(fj_login(r#"{"hosts":{}}"#, 0).unwrap(), FjLogin::None);
        assert!(fj_login("not json", 0).is_err());
    }

    #[test]
    fn an_expired_oauth_login_is_no_login() {
        // 2026-11-25T08:00:00Z, as the time crate writes it, and as text.
        let at = 1_795_593_600;
        for expires in [
            "[2026,329,8,0,0,0,0,0,0]",
            "1795593600",
            "\"2026-11-25T08:00:00Z\"",
            "\"2026-11-25T09:00:00.5+01:00\"",
        ] {
            let keys = format!(
                r#"{{"hosts":{{"forgejo.lynx-lizard.ts.net":{{"type":"OAuth","name":"u","token":"t","refresh_token":"r","expires_at":{expires}}}}}}}"#
            );
            assert_eq!(
                expiry_seconds(&serde_json::from_str(expires).unwrap()),
                Some(at),
                "{expires}"
            );
            assert_eq!(
                fj_login(&keys, at - 1).unwrap(),
                FjLogin::Token("t".into()),
                "{expires}"
            );
            assert_eq!(fj_login(&keys, at).unwrap(), FjLogin::Expired, "{expires}");
        }
        let unreadable =
            r#"{"hosts":{"forgejo.lynx-lizard.ts.net":{"token":"t","expires_at":"soon"}}}"#;
        assert_eq!(
            fj_login(unreadable, i64::MAX).unwrap(),
            FjLogin::Token("t".into())
        );
    }

    #[test]
    fn the_token_goes_only_to_the_forge_or_a_local_test_server() {
        assert!(token_allowed("https://forgejo.lynx-lizard.ts.net/api/v1"));
        assert!(token_allowed("http://127.0.0.1:4711/api/v1"));
        assert!(token_allowed("http://localhost/api/v1"));
        assert!(!token_allowed("http://forgejo.lynx-lizard.ts.net/api/v1"));
        assert!(!token_allowed("https://example.org/api/v1"));
        assert!(!token_allowed(
            "https://forgejo.lynx-lizard.ts.net.example.org/api/v1"
        ));
        assert!(!token_allowed("https://127.0.0.1@example.org/api/v1"));
        assert!(!token_allowed(
            "https://forgejo.lynx-lizard.ts.net:443@evil.example/api/v1"
        ));
        assert!(!token_allowed("http://127.0.0.1:1@evil.example/"));
        // `?` ends the authority: this host is 127.0.0.1, as for curl.
        assert!(token_allowed("http://127.0.0.1?@evil.example/"));
        assert!(!token_allowed("ftp://127.0.0.1/"));
    }

    #[test]
    fn merge_answers() {
        let o = |code, body| merge_outcome(code, body).unwrap();
        assert_eq!(o(200, ""), MergeOutcome::Merged);
        assert_eq!(o(201, ""), MergeOutcome::Scheduled);
        assert_eq!(
            o(
                409,
                r#"{"message":"pull request is already scheduled to auto merge when checks succeed"}"#
            ),
            MergeOutcome::Scheduled
        );
        assert_eq!(
            o(405, r#"{"message":"User not allowed to merge PR"}"#),
            MergeOutcome::Refused("HTTP 405: User not allowed to merge PR".into())
        );
        assert!(matches!(o(403, "{}"), MergeOutcome::Refused(_)));
        // Forgejo's answer to a merge of an MR merged already.
        let merged = r#"{"message":"","url":"https://forge.example/api/swagger"}"#;
        assert_eq!(o(405, merged), MergeOutcome::AlreadyMerged);
        assert!(matches!(o(403, merged), MergeOutcome::Refused(_)));
        assert!(matches!(
            o(409, r#"{"message":"head out of date"}"#),
            MergeOutcome::HeadMoved(_)
        ));
        assert!(matches!(
            o(409, r#"{"message":"Not fast-forward"}"#),
            MergeOutcome::NotFastForward(_)
        ));
        assert!(matches!(
            o(405, r#"{"message":"Please try again later"}"#),
            MergeOutcome::TryLater(_)
        ));
        let protected = |reason: &str| {
            let body = serde_json::json!({
                "message": format!("not allowed to merge [reason: {reason}]")
            });
            merge_outcome(405, &body.to_string()).unwrap()
        };
        assert!(matches!(
            protected("Not all required status checks successful"),
            MergeOutcome::ChecksPending(_)
        ));
        assert!(matches!(
            protected("The head branch is behind the base branch"),
            MergeOutcome::NotFastForward(_)
        ));
        for reason in [
            "Does not have enough approvals",
            "There are requested changes",
            "There are official review requests",
        ] {
            assert!(
                matches!(protected(reason), MergeOutcome::NeedsApproval(_)),
                "{reason}"
            );
        }
        assert!(matches!(
            protected("Changed protected files"),
            MergeOutcome::Refused(_)
        ));
        assert_eq!(
            merge_outcome(401, "").unwrap_err().to_string(),
            LOGIN_REJECTED
        );
        assert_eq!(
            o(500, r#"{"message":""}"#),
            MergeOutcome::ServerError("HTTP 500".into())
        );
        assert!(merge_outcome(502, "boom").is_err());
    }

    #[test]
    fn merge_request_bodies() {
        assert_eq!(
            merge_request_body("abc", MergeWhen::Now, false),
            serde_json::json!({"Do": "fast-forward-only", "delete_branch_after_merge": true,
                               "head_commit_id": "abc"})
        );
        assert_eq!(
            merge_request_body("abc", MergeWhen::ChecksSucceed, false),
            serde_json::json!({"Do": "fast-forward-only", "delete_branch_after_merge": true,
                               "head_commit_id": "abc", "merge_when_checks_succeed": true})
        );
        // An experiment's branch stays when its MR merges.
        assert_eq!(
            merge_request_body("abc", MergeWhen::Now, true),
            serde_json::json!({"Do": "fast-forward-only", "delete_branch_after_merge": false,
                               "head_commit_id": "abc"})
        );
    }

    #[test]
    fn cancel_and_mark_outcomes() {
        assert_eq!(cancel_outcome(204, "").unwrap(), CancelOutcome::Cancelled);
        assert_eq!(
            cancel_outcome(404, r#"{"message":"not found"}"#).unwrap(),
            CancelOutcome::NoneScheduled
        );
        assert_eq!(
            cancel_outcome(403, r#"{"message":"no permission"}"#).unwrap(),
            CancelOutcome::Refused("HTTP 403: no permission".into())
        );
        assert!(cancel_outcome(401, "").is_err());
        assert!(cancel_outcome(500, "").is_err());
        assert_eq!(mark_outcome(200, "").unwrap(), MarkOutcome::Marked);
        let merged = r#"{"message":"","url":"https://forge.example/api/swagger"}"#;
        assert_eq!(
            mark_outcome(405, merged).unwrap(),
            MarkOutcome::AlreadyMerged
        );
        assert_eq!(
            mark_outcome(404, merged).unwrap(),
            MarkOutcome::Refused("HTTP 404".into())
        );
        assert_eq!(
            mark_outcome(
                405,
                r#"{"message":"manually-merged is not allowed an allowed merge style for this repository"}"#
            )
            .unwrap(),
            MarkOutcome::Refused(
                "HTTP 405: manually-merged is not allowed an allowed merge style for this \
                 repository"
                    .into()
            )
        );
        assert_eq!(
            mark_outcome(409, r#"{"message":"Wrong commit ID"}"#).unwrap(),
            MarkOutcome::Conflict("HTTP 409: Wrong commit ID".into())
        );
        assert_eq!(
            mark_outcome(409, "{}").unwrap(),
            MarkOutcome::Conflict("HTTP 409".into())
        );
        assert!(mark_outcome(401, "").is_err());
        assert!(mark_outcome(500, "").is_err());
        assert_eq!(
            mark_merged_body("abc"),
            serde_json::json!({"Do": "manually-merged", "MergeCommitID": "abc"})
        );
    }

    #[test]
    fn the_runs_of_an_mr_are_its_pull_request_runs_of_the_workflow_at_its_head() {
        // As Forgejo 17 lists them (nixos-config#395's run 9923).
        let run = |id: u64, workflow: &str, event: &str, status: &str, r: Option<&str>| {
            let mut v = serde_json::json!({
                "id": id, "workflow_id": workflow, "event": event, "status": status,
                "commit_sha": "6e97ce2b10", "title": "t",
            });
            if let Some(r) = r {
                v["prettyref"] = r.into();
            }
            ActionRun::from_api(&v).unwrap()
        };
        let fork_pr = run(
            9923,
            "fork-pr.yaml",
            "pull_request",
            "cancelled",
            Some("#395"),
        );
        assert_eq!(fork_pr.id, 9923);
        assert!(fork_pr.of_mr(395, "6e97ce2b10", "fork-pr.yaml"));
        assert!(fork_pr.finished());
        assert!(!fork_pr.of_mr(396, "6e97ce2b10", "fork-pr.yaml"));
        assert!(!fork_pr.of_mr(395, "0000000000", "fork-pr.yaml"));
        assert!(!fork_pr.of_mr(395, "6e97ce2b10", "check.yaml"));
        let push = run(1, "fork-pr.yaml", "push", "running", Some("master"));
        assert!(!push.of_mr(395, "6e97ce2b10", "fork-pr.yaml"));
        let unnamed = run(2, "fork-pr.yaml", "pull_request", "waiting", None);
        assert!(unnamed.of_mr(395, "6e97ce2b10", "fork-pr.yaml"));
        for status in ["waiting", "running", "blocked", "unknown"] {
            assert!(!run(3, "w", "e", status, None).finished(), "{status}");
        }
        for status in ["success", "failure", "skipped"] {
            assert!(run(3, "w", "e", status, None).finished(), "{status}");
        }
        assert_eq!(
            ActionRun::from_api(&serde_json::json!({ "status": "running" })),
            None
        );
    }

    #[test]
    fn ready_titles() {
        assert_eq!(ready_title("WIP: swl: x"), "swl: x");
        assert_eq!(ready_title("wip:swl: x"), "swl: x");
        assert_eq!(ready_title("[WIP] swl: x"), "swl: x");
        assert_eq!(ready_title("swl: x"), "swl: x");
    }

    #[test]
    fn pull_head_urls() {
        // The default applies only without SWL_FORGE_GIT.
        if env::var_os(GIT_ENV).is_none() {
            assert_eq!(
                pull_head_url("swan-lake-common", 24, "72f1eec"),
                "git+https://forgejo.lynx-lizard.ts.net/binarin/swan-lake-common?ref=refs/pull/24/head&rev=72f1eec"
            );
        }
    }
}
