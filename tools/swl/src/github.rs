//! GitHub's REST API, for ancestry of GitHub sources without fetching them
//! (a nixpkgs history fetch is too large): `GET /repos/{owner}/{repo}/compare/{base}...{head}`.
//! With a token from `SWL_GITHUB_TOKEN`, else from the `github.com` entry of
//! nix's `access-tokens` (read once, when first needed); anonymous without
//! either, limited to 60 requests an hour per address. The token goes only
//! to the API ([`token_allowed`]).

use std::{
    env,
    sync::{
        OnceLock,
        atomic::{AtomicU16, Ordering},
    },
};

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use crate::{
    ancestry::valid_github_name,
    forge::{Request, http},
    style::{self, Tone},
};

/// Overrides the API base, `https://api.github.com`, e.g. for tests.
pub const API_ENV: &str = "SWL_GITHUB_API";
/// A GitHub token for the API; unset means nix's `access-tokens` entry for
/// `github.com`, if any.
pub const TOKEN_ENV: &str = "SWL_GITHUB_TOKEN";

const DEFAULT_API: &str = "https://api.github.com";

/// Overrides the base of GitHub's git URLs, `https://github.com`, e.g. for
/// tests.
pub const GIT_ENV: &str = "SWL_GITHUB_GIT";

const DEFAULT_GIT: &str = "https://github.com";

/// The base of GitHub's git URLs: [`GIT_ENV`], else `https://github.com`.
fn git_base() -> String {
    env::var(GIT_ENV)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GIT.to_string())
}

/// The git URL of `owner/repo` on GitHub: `https://github.com/{owner}/{repo}.git`.
pub fn git_url(owner: &str, repo: &str) -> String {
    format!("{}/{owner}/{repo}.git", git_base().trim_end_matches('/'))
}

/// `(owner, repo)` of a git URL of a repo on GitHub ([`git_url`], with or
/// without `.git`); `None` for another URL.
pub fn repo_of_git_url(url: &str) -> Option<(String, String)> {
    let base = git_base();
    let path = url
        .strip_prefix(base.trim_end_matches('/'))?
        .strip_prefix('/')?;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    (valid_github_name(owner) && valid_github_name(repo))
        .then(|| (owner.to_string(), repo.to_string()))
}

/// The token for `host` in nix's `access-tokens` (`host=token`, separated
/// by spaces), as `nix config show access-tokens` prints it.
fn access_token_for(tokens: &str, host: &str) -> Option<String> {
    tokens
        .split_whitespace()
        .filter_map(|entry| entry.split_once('='))
        .find(|(h, t)| *h == host && !t.is_empty())
        .map(|(_, t)| t.to_string())
}

/// The `github.com` token of nix's `access-tokens`, if nix has one. Its
/// output is never logged.
fn nix_token() -> Option<String> {
    let nix = crate::nix::Nix::find().ok()?;
    match nix.run(&["config", "show", "access-tokens"]) {
        Ok(tokens) => access_token_for(&tokens, "github.com"),
        Err(e) => {
            tracing::debug!(target: "swl::github", error = %format!("{e:#}"), "no token from nix");
            None
        }
    }
}

/// How `head` relates to `base` (the compare API's `status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compare {
    /// `head` descends from `base`.
    Ahead,
    Identical,
    /// `head` is an ancestor of `base`.
    Behind,
    Diverged,
}

impl Compare {
    /// Whether `base` is in `head`'s history.
    pub fn contains_base(self) -> bool {
        matches!(self, Compare::Ahead | Compare::Identical)
    }
}

/// Whether the token may go to `base`: `https://api.github.com` itself, or a
/// test server on the loopback interface.
pub fn token_allowed(base: &str) -> bool {
    let base = base.trim_end_matches('/');
    if base == DEFAULT_API {
        return true;
    }
    let Some(rest) = base.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    !authority.contains('@') && matches!(host, "127.0.0.1" | "localhost")
}

/// Where the token comes from.
enum Token {
    /// [`TOKEN_ENV`], or none: for reads and writes.
    Given(Option<String>),
    /// nix's, read when first needed, for reads only: none when it is not
    /// to go to the API base.
    Nix(OnceLock<Option<String>>),
}

pub struct GitHub {
    base: String,
    token: Token,
    /// Asks no more once GitHub could not be reached ([`Request::skip_unreachable`]).
    skip_unreachable: bool,
    /// The HTTP status (401 or 403) of the first request whose token GitHub
    /// rejected; 0 before.
    rejected: AtomicU16,
}

impl GitHub {
    /// With [`TOKEN_ENV`]'s token when set, else nix's.
    pub fn from_env() -> Self {
        let base = env::var(API_ENV)
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_API.to_string());
        match env::var(TOKEN_ENV).ok().filter(|t| !t.is_empty()) {
            Some(token) => Self::new(base, Some(token)),
            None => Self {
                base,
                token: Token::Nix(OnceLock::new()),
                skip_unreachable: false,
                rejected: AtomicU16::new(0),
            },
        }
    }

    /// This client, asking no more once GitHub could not be reached.
    pub fn skipping_unreachable(self) -> Self {
        Self {
            skip_unreachable: true,
            ..self
        }
    }

    fn token(&self) -> Option<&str> {
        match &self.token {
            Token::Given(t) => t.as_deref(),
            Token::Nix(t) => t
                .get_or_init(|| nix_token().filter(|_| token_allowed(&self.base)))
                .as_deref(),
        }
    }

    pub fn new(base: String, token: Option<String>) -> Self {
        let token = token.filter(|_| {
            let ok = token_allowed(&base);
            if !ok {
                style::tell(
                    "swl",
                    Tone::Warn,
                    format!("warning: not sending {TOKEN_ENV} to {base}, which is not GitHub"),
                );
            }
            ok
        });
        Self {
            base,
            token: Token::Given(token),
            skip_unreachable: false,
            rejected: AtomicU16::new(0),
        }
    }

    fn get(&self, path: &str) -> Result<Value, String> {
        self.get_found(path)?.ok_or_else(|| {
            format!("GitHub API: GET {path}: not found (an unknown revision or repo)")
        })
    }

    /// [`GitHub::get`], `None` for a 404.
    fn get_found(&self, path: &str) -> Result<Option<Value>, String> {
        let url = format!("{}/{path}", self.base.trim_end_matches('/'));
        let token = self.token();
        let (code, body) = http(&Request {
            method: "GET",
            url: &url,
            token,
            accept: "application/vnd.github+json",
            body: None,
            what: "GitHub API",
            skip_unreachable: self.skip_unreachable,
        })
        .map_err(|e| format!("{e:#}"))?;
        let message = || {
            serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v.get("message")?.as_str().map(str::to_string))
                .unwrap_or_default()
        };
        if token.is_some() && matches!(code, 401 | 403) {
            let _ = self
                .rejected
                .compare_exchange(0, code, Ordering::SeqCst, Ordering::SeqCst);
        }
        match code {
            200 => serde_json::from_str(&body)
                .map(Some)
                .map_err(|e| format!("GET {path}: not JSON: {e}")),
            403 | 429 if token.is_none() => Err(format!(
                "GitHub API: HTTP {code} ({}); anonymous requests are limited to 60 an hour, \
                 set {TOKEN_ENV} for more",
                message()
            )),
            404 => Ok(None),
            _ => Err(format!(
                "GitHub API: GET {path}: HTTP {code} ({})",
                message()
            )),
        }
    }

    /// How `head` relates to `base` in `owner/repo`; `head` may be a branch.
    pub fn compare(
        &self,
        owner: &str,
        repo: &str,
        base: &str,
        head: &str,
    ) -> Result<Compare, String> {
        let v = self.get(&format!(
            "{}/compare/{}...{}?per_page=1",
            repo_path(owner, repo)?,
            encode(base),
            encode(head)
        ))?;
        parse_compare(&v).map_err(|e| format!("{e:#}"))
    }

    /// [`GitHub::compare`], `None` when GitHub does not know `base` or
    /// `head` (404).
    pub fn compare_if_known(
        &self,
        owner: &str,
        repo: &str,
        base: &str,
        head: &str,
    ) -> Result<Option<Compare>, String> {
        let found = self.get_found(&format!(
            "{}/compare/{}...{}?per_page=1",
            repo_path(owner, repo)?,
            encode(base),
            encode(head)
        ))?;
        found
            .map(|v| parse_compare(&v).map_err(|e| format!("{e:#}")))
            .transpose()
    }

    /// The default branch of `owner/repo`.
    pub fn default_branch(&self, owner: &str, repo: &str) -> Result<String, String> {
        let v = self.get(&repo_path(owner, repo)?)?;
        v.get("default_branch")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("GitHub API: {owner}/{repo} has no default_branch"))
    }

    /// The repo that `owner/repo` is a fork of (`owner/repo`), `None` for a
    /// repo that is no fork.
    pub fn parent(&self, owner: &str, repo: &str) -> Result<Option<String>, String> {
        let v = self.get(&repo_path(owner, repo)?)?;
        Ok(v.pointer("/parent/full_name")
            .and_then(Value::as_str)
            .map(str::to_string))
    }

    /// Whether reads have a token to go with.
    pub fn has_token(&self) -> bool {
        self.token().is_some()
    }

    /// The HTTP status (401 or 403) with which GitHub rejected the token
    /// earlier in the run, if it did.
    pub fn token_rejected(&self) -> Option<u16> {
        match self.rejected.load(Ordering::SeqCst) {
            0 => None,
            code => Some(code),
        }
    }

    /// The token for writes: [`TOKEN_ENV`]'s only, never nix's, which is
    /// for reads.
    fn write_token(&self) -> Option<&str> {
        match &self.token {
            Token::Given(t) => t.as_deref(),
            Token::Nix(_) => None,
        }
    }

    /// Whether writes have a token to go with.
    pub fn has_write_token(&self) -> bool {
        self.write_token().is_some()
    }

    /// Creates the branch `branch` of `owner/repo` at `sha` (`POST
    /// /repos/{owner}/{repo}/git/refs`).
    pub fn create_branch(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        sha: &str,
    ) -> Result<RefWrite, String> {
        let body = serde_json::json!({ "ref": format!("refs/heads/{branch}"), "sha": sha });
        self.write_ref(
            "POST",
            &format!("{}/git/refs", repo_path(owner, repo)?),
            &body,
        )
    }

    /// Moves the branch `branch` of `owner/repo` to `sha`, never forced: GitHub
    /// refuses a move that is not a fast-forward (`PATCH
    /// /repos/{owner}/{repo}/git/refs/heads/{branch}` with `force: false`).
    pub fn fast_forward_branch(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        sha: &str,
    ) -> Result<RefWrite, String> {
        let body = serde_json::json!({ "sha": sha, "force": false });
        let path = format!(
            "{}/git/refs/heads/{}",
            repo_path(owner, repo)?,
            encode(branch)
        );
        self.write_ref("PATCH", &path, &body)
    }

    fn write_ref(&self, method: &str, path: &str, body: &Value) -> Result<RefWrite, String> {
        let token = self
            .write_token()
            .ok_or_else(|| format!("no {TOKEN_ENV} to write with"))?;
        let url = format!("{}/{path}", self.base.trim_end_matches('/'));
        let body = body.to_string();
        let (code, answer) = http(&Request {
            method,
            url: &url,
            token: Some(token),
            accept: "application/vnd.github+json",
            body: Some(&body),
            what: "GitHub API",
            skip_unreachable: self.skip_unreachable,
        })
        .map_err(|e| format!("{e:#}"))?;
        if matches!(code, 200 | 201) {
            return Ok(RefWrite::Written);
        }
        let message = serde_json::from_str::<Value>(&answer)
            .ok()
            .and_then(|v| v.get("message")?.as_str().map(str::to_string))
            .unwrap_or_default();
        Ok(RefWrite::Refused { code, message })
    }
}

/// GitHub's answer to a branch write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefWrite {
    Written,
    /// Any other HTTP status, with GitHub's message: 401, 403 or 404 for a
    /// token that may not write, 422 for a move that is not a fast-forward
    /// (`Update is not a fast forward`), a branch that exists already, or a
    /// commit that the fork does not know (`Object does not exist`).
    Refused {
        code: u16,
        message: String,
    },
}

/// `repos/{owner}/{repo}`, for names that cannot leave that path.
fn repo_path(owner: &str, repo: &str) -> Result<String, String> {
    if valid_github_name(owner) && valid_github_name(repo) {
        Ok(format!("repos/{owner}/{repo}"))
    } else {
        Err(format!(
            "{owner:?}/{repo:?} is not a GitHub repository name"
        ))
    }
}

/// A revision or branch name as a path segment: anything but letters,
/// digits and `._/-` percent-encoded.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"._/-".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub fn parse_compare(v: &Value) -> Result<Compare> {
    let status = v
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("the compare answer has no status"))
        .context("GitHub API")?;
    Ok(match status {
        "ahead" => Compare::Ahead,
        "identical" => Compare::Identical,
        "behind" => Compare::Behind,
        "diverged" => Compare::Diverged,
        other => return Err(anyhow!("GitHub API: unknown compare status {other:?}")),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
        thread,
    };

    use super::*;

    #[test]
    fn compare_statuses() {
        let c = |s: &str| parse_compare(&serde_json::json!({ "status": s }));
        assert_eq!(c("ahead").unwrap(), Compare::Ahead);
        assert!(c("identical").unwrap().contains_base());
        assert!(!c("behind").unwrap().contains_base());
        assert!(!c("diverged").unwrap().contains_base());
        assert!(c("weird").is_err());
        assert!(parse_compare(&serde_json::json!({})).is_err());
    }

    #[test]
    fn the_token_goes_only_to_github_or_a_local_test_server() {
        assert!(token_allowed("https://api.github.com"));
        assert!(token_allowed("https://api.github.com/"));
        assert!(token_allowed("http://127.0.0.1:4711"));
        assert!(!token_allowed("http://api.github.com"));
        assert!(!token_allowed("https://api.github.com.example.org"));
        assert!(!token_allowed("http://127.0.0.1@evil.example/"));
        assert!(!token_allowed("https://example.org"));
    }

    /// A server that answers each request with the next `(status, body)`
    /// and records the request line and Authorization header.
    pub(crate) fn serve(
        answers: Vec<(&'static str, &'static str)>,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        thread::spawn(move || {
            for ((status, body), stream) in answers.into_iter().zip(listener.incoming()) {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let mut auth = String::from("-");
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if lower.starts_with("authorization:") {
                        auth = line.trim().to_string();
                    } else if let Some(n) = lower.strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap_or(0);
                    }
                }
                let mut request_body = vec![0; length];
                let _ = std::io::Read::read_exact(&mut reader, &mut request_body);
                log.lock()
                    .unwrap()
                    .push(format!("{} {auth}", request.trim()));
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (base, seen)
    }

    #[test]
    fn compare_and_rate_limits() {
        let (base, seen) = serve(vec![
            ("200 OK", r#"{"status":"ahead","ahead_by":3}"#),
            (
                "403 Forbidden",
                r#"{"message":"API rate limit exceeded for 192.0.2.1."}"#,
            ),
            ("404 Not Found", r#"{"message":"Not Found"}"#),
            ("200 OK", r#"{"default_branch":"master"}"#),
        ]);
        let gh = GitHub::new(base, None);
        assert_eq!(gh.compare("o", "r", "a", "b"), Ok(Compare::Ahead));
        let limited = gh.compare("o", "r", "a", "b").unwrap_err();
        assert!(limited.contains("limited to 60 an hour"), "{limited}");
        assert!(limited.contains("rate limit exceeded"), "{limited}");
        let missing = gh.compare("o", "r", "a", "b").unwrap_err();
        assert!(missing.contains("not found"), "{missing}");
        assert_eq!(gh.default_branch("o", "r").as_deref(), Ok("master"));
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[0], "GET /repos/o/r/compare/a...b?per_page=1 HTTP/1.1 -",
            "{seen:?}"
        );
        assert_eq!(seen[3], "GET /repos/o/r HTTP/1.1 -");
    }

    #[test]
    fn names_and_refs_stay_in_their_path_segments() {
        assert_eq!(encode("feature/x#1"), "feature/x%231");
        assert!(repo_path("o", "..").is_err());
        assert!(repo_path("o/p", "r").is_err());
        let gh = GitHub::new("http://127.0.0.1:9".into(), None);
        assert!(
            gh.compare("..", "r", "a", "b")
                .unwrap_err()
                .contains("not a GitHub")
        );
    }

    #[test]
    fn the_default_branch_through_remote_history() {
        use crate::ancestry::{History, RemoteHistory, Source};
        let (base, seen) = serve(vec![
            ("200 OK", r#"{"default_branch":"nixos-unstable"}"#),
            ("200 OK", r#"{"status":"behind"}"#),
        ]);
        let h = RemoteHistory::new(GitHub::new(base, None));
        let src = Source::GitHub {
            owner: "NixOS".into(),
            repo: "nixpkgs".into(),
        };
        let rev = "a".repeat(40);
        assert_eq!(h.in_branch(&src, &rev, None), Ok(false));
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], "GET /repos/NixOS/nixpkgs HTTP/1.1 -");
        assert_eq!(
            seen[1],
            format!(
                "GET /repos/NixOS/nixpkgs/compare/{rev}...nixos-unstable?per_page=1 HTTP/1.1 -"
            )
        );
    }

    #[test]
    fn branch_writes_and_the_parent() {
        let (base, seen) = serve(vec![
            ("200 OK", r#"{"parent":{"full_name":"NixOS/nixpkgs"}}"#),
            ("200 OK", r#"{"full_name":"o/plain"}"#),
            ("201 Created", r#"{"ref":"refs/heads/swan-lake-next/x"}"#),
            (
                "422 Unprocessable Entity",
                r#"{"message":"Update is not a fast forward"}"#,
            ),
        ]);
        let gh = GitHub::new(base.clone(), Some("gh-secret".into()));
        assert_eq!(
            gh.parent("binarin", "nixpkgs").unwrap().as_deref(),
            Some("NixOS/nixpkgs")
        );
        assert_eq!(gh.parent("o", "plain").unwrap(), None);
        let rev = "a".repeat(40);
        assert_eq!(
            gh.create_branch("binarin", "nixpkgs", "swan-lake-next/x", &rev),
            Ok(RefWrite::Written)
        );
        assert_eq!(
            gh.fast_forward_branch("binarin", "nixpkgs", "swan-lake-next/x", &rev),
            Ok(RefWrite::Refused {
                code: 422,
                message: "Update is not a fast forward".into()
            })
        );
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[2],
            "POST /repos/binarin/nixpkgs/git/refs HTTP/1.1 Authorization: token gh-secret"
        );
        assert_eq!(
            seen[3],
            "PATCH /repos/binarin/nixpkgs/git/refs/heads/swan-lake-next/x HTTP/1.1 \
             Authorization: token gh-secret"
        );
        let anonymous = GitHub::new(base, None);
        assert!(!anonymous.has_token());
        assert!(!anonymous.has_write_token());
        assert!(
            anonymous
                .create_branch("o", "r", "b", &rev)
                .unwrap_err()
                .contains(TOKEN_ENV)
        );
    }

    #[test]
    fn a_token_only_when_set() {
        let (base, seen) = serve(vec![("200 OK", r#"{"status":"identical"}"#)]);
        let gh = GitHub::new(base, Some("gh-secret".into()));
        assert_eq!(gh.compare("o", "r", "a", "a"), Ok(Compare::Identical));
        assert!(
            seen.lock().unwrap()[0].ends_with("Authorization: token gh-secret"),
            "{:?}",
            seen.lock().unwrap()
        );
        let gh = GitHub::new("https://example.org".into(), Some("gh-secret".into()));
        assert!(gh.token().is_none());
    }

    #[test]
    fn nix_access_tokens_and_github_git_urls() {
        let tokens = " example.org=x github.com=gh-from-nix gitlab.com=y\n";
        assert_eq!(
            access_token_for(tokens, "github.com").as_deref(),
            Some("gh-from-nix")
        );
        assert_eq!(access_token_for("github.com=", "github.com"), None);
        assert_eq!(access_token_for("", "github.com"), None);
        if env::var_os(GIT_ENV).is_none() {
            let r = |u: &str| repo_of_git_url(u);
            let want = Some(("binarin".to_string(), "swan-lake-common".to_string()));
            assert_eq!(r("https://github.com/binarin/swan-lake-common.git"), want);
            assert_eq!(r("https://github.com/binarin/swan-lake-common"), want);
            assert_eq!(r("https://github.com/binarin/a/b"), None);
            assert_eq!(r("https://github.com.example/binarin/x"), None);
            assert_eq!(r("https://forgejo.example/binarin/x"), None);
        }
    }
}
