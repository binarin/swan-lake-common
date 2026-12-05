//! A fake GitHub for the tests of `swl fork` and `swl experiment promote`.

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};

use serde_json::{Value, json};

use super::{TOKEN, git_in};

/// GitHub's API over the bare repos `<root>/<owner>/<repo>.git`: `GET
/// /repos/{o}/{r}` (with its parent), the compare API, and branch writes
/// (`POST .../git/refs`, `PATCH .../git/refs/heads/{branch}` with `force`),
/// which need the token and answer 422 as GitHub does.
#[derive(Clone, Default)]
pub struct FakeGitHub {
    pub port: u16,
    pub root: PathBuf,
    pub parents: Arc<Mutex<BTreeMap<String, String>>>,
    /// Writes answer 403, as for a token that may not write.
    pub refuse: Arc<Mutex<bool>>,
    /// Requests with a token answer 401, as for an expired token.
    pub bad_credentials: Arc<Mutex<bool>>,
    /// `METHOD path body` of each write.
    pub writes: Arc<Mutex<Vec<String>>>,
    /// `METHOD path` and the Authorization header (`-` without one) of
    /// each request.
    pub requests: Arc<Mutex<Vec<String>>>,
}

impl FakeGitHub {
    pub fn start(root: PathBuf) -> Self {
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
                server.requests.lock().unwrap().push(format!(
                    "{method} {path} {}",
                    auth.as_deref().unwrap_or("-")
                ));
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

    pub fn base(&self) -> String {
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
        if auth.is_some() && *self.bad_credentials.lock().unwrap() {
            return reply("401 Unauthorized", "Bad credentials");
        }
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
