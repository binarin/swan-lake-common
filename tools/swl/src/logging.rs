//! Diagnostics with `tracing`, on stderr, filtered by `SWL_LOG` (an
//! `EnvFilter`: `debug`, `swl::forge=trace`, …). The default is `warn`; the
//! shims log nothing unless `SWL_LOG` is set. External commands are logged
//! here, at debug, with their arguments, exit status and duration; words
//! that look like credentials are scrubbed. What runs now is kept too, for
//! the follow display to show ([`doing`]).

use std::{
    borrow::Cow,
    env,
    io::{self, Read},
    path::Path,
    process::{Command, ExitStatus, Output, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use tracing_subscriber::{EnvFilter, fmt::time::uptime};

/// The filter of the diagnostics.
pub const LOG_ENV: &str = "SWL_LOG";

/// Installs the subscriber, unless `only_when_asked` (the shims) and
/// `SWL_LOG` is not set. A filter that does not parse is a warning, and
/// `warn` is used.
pub fn init(only_when_asked: bool, ansi: bool) {
    let asked = env::var(LOG_ENV).ok().filter(|v| !v.trim().is_empty());
    if only_when_asked && asked.is_none() {
        return;
    }
    let (filter, bad) = match &asked {
        Some(v) => match EnvFilter::try_new(v) {
            Ok(f) => (f, None),
            Err(e) => (EnvFilter::new("warn"), Some((v.clone(), e))),
        },
        None => (EnvFilter::new("warn"), None),
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .with_timer(uptime())
        .with_ansi(ansi)
        .try_init();
    if let Some((v, e)) = bad {
        tracing::warn!("{LOG_ENV}={v:?} is not a filter ({e}); using warn");
    }
}

/// Whether a word looks like it carries a credential: an Authorization
/// header, a `token` value.
fn secret_like(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    ["authorization", "token ", "token=", "token:", "bearer "]
        .iter()
        .any(|m| lower.contains(m))
}

/// `word` without credentials: the user info of a URL (`scheme://user:pw@`)
/// and words that look like credentials are replaced.
pub fn scrub(word: &str) -> Cow<'_, str> {
    if secret_like(word) {
        return Cow::Borrowed("<scrubbed>");
    }
    if let Some((scheme, rest)) = word.split_once("://") {
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        if let Some(at) = rest[..authority_end].rfind('@')
            && rest[..at].contains(':')
        {
            return Cow::Owned(format!("{scheme}://<scrubbed>@{}", &rest[at + 1..]));
        }
    }
    Cow::Borrowed(word)
}

/// A word of a command line, quoted (as a Rust string) when it has
/// whitespace, quotes or control characters.
fn quoted(word: &str) -> String {
    if word.is_empty()
        || word
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\'))
    {
        format!("{word:?}")
    } else {
        word.to_string()
    }
}

/// The command line of `cmd` for the log: program and arguments, scrubbed.
/// The argument after one named like a token option (nix's
/// `access-tokens`) is scrubbed too.
pub fn command_line(cmd: &Command) -> String {
    let mut words = vec![quoted(&cmd.get_program().to_string_lossy())];
    let mut hide_next = false;
    for a in cmd.get_args() {
        let a = a.to_string_lossy();
        words.push(if hide_next {
            "<scrubbed>".to_string()
        } else {
            quoted(&scrub(&a))
        });
        let lower = a.to_ascii_lowercase();
        hide_next = !lower.contains([' ', '=', ':'])
            && (lower.ends_with("token") || lower.ends_with("tokens"));
    }
    words.join(" ")
}

/// The commands running now, oldest first, each by its own number, with
/// what it does ([`action`]).
static RUNNING: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());

/// A command being run: [`doing`] until it is dropped, and logged when it
/// ends ([`Running::finished`]).
pub struct Running {
    line: String,
    started: Instant,
    id: u64,
}

impl Running {
    /// `cmd`, about to be started.
    pub fn start(cmd: &Command) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        running().push((id, action(cmd)));
        Self {
            line: command_line(cmd),
            started: Instant::now(),
            id,
        }
    }

    /// Logs its end.
    pub fn finished(&self, status: Result<&ExitStatus, &io::Error>) {
        let (line, ms) = (&self.line, self.started.elapsed().as_millis());
        match status {
            Ok(s) => match s.code() {
                Some(exit) => tracing::debug!(target: "swl::cmd", exit, ms, "{line}"),
                None => tracing::debug!(target: "swl::cmd", status = %s, ms, "{line}"),
            },
            Err(e) => tracing::debug!(target: "swl::cmd", error = %e, ms, "{line}"),
        }
    }

    /// Logs that it was killed, not done in time.
    pub fn timed_out(&self) {
        let ms = self.started.elapsed().as_millis();
        tracing::debug!(target: "swl::cmd", ms, "timed out: {}", self.line);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        running().retain(|(id, _)| *id != self.id);
    }
}

fn running() -> std::sync::MutexGuard<'static, Vec<(u64, String)>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the newest command still running does (`fetching swan-lake`,
/// `asking forgejo.example.org`), for the follow display; `None` when none
/// runs.
pub fn doing() -> Option<String> {
    running().last().map(|(_, action)| action.clone())
}

/// What `cmd` does, in a few words: git's fetch, push, `ls-remote` and
/// clone of a repo (named by its URL's last part, or the directory of its
/// `-C`), another git command in a directory, curl asking a host, another
/// program running.
fn action(cmd: &Command) -> String {
    let program = Path::new(cmd.get_program())
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    match program.as_str() {
        "git" => git_action(&args),
        "curl" => match args.iter().rev().find_map(|a| url_host(a)) {
            Some(host) => format!("asking {host}"),
            None => "running curl".to_string(),
        },
        _ => format!("running {program}"),
    }
}

/// What git with `args` does ([`action`]).
fn git_action(args: &[String]) -> String {
    let mut dir = None;
    let mut rest = args.iter();
    let sub = loop {
        match rest.next().map(String::as_str) {
            Some("-C") => dir = rest.next(),
            Some("-c") => {
                rest.next();
            }
            Some(a) if a.starts_with('-') => {}
            Some(sub) => break sub,
            None => return "running git".to_string(),
        }
    };
    let dir_name = dir.and_then(|d| Path::new(d).file_name().map(|n| n.to_string_lossy()));
    let repo = rest
        .rfind(|a| a.contains("://"))
        .and_then(|url| url.trim_end_matches('/').rsplit('/').next())
        .map(Cow::from)
        .or(dir_name.clone())
        .map(|n| n.trim_end_matches(".git").to_string());
    let verb = match sub {
        "fetch" => "fetching",
        "push" => "pushing",
        "ls-remote" => "reading the branches of",
        "clone" => "cloning",
        _ => {
            return match dir_name {
                Some(d) => format!("git {sub} in {d}"),
                None => format!("git {sub}"),
            };
        }
    };
    match repo {
        Some(r) => format!("{verb} {r}"),
        None => verb.to_string(),
    }
}

/// The host of `url` (`https://user@host:port/path`), without user or port.
fn url_host(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    let host = authority.split(':').next()?;
    (!host.is_empty()).then(|| host.to_string())
}

/// `cmd.output()`, logged.
pub fn output(cmd: &mut Command) -> io::Result<Output> {
    let running = Running::start(cmd);
    let out = cmd.output();
    running.finished(out.as_ref().map(|o| &o.status));
    out
}

/// `cmd.output()` with stdin null, logged, but `None` when the command has
/// not exited and closed its stdout and stderr within `timeout`; it is then
/// killed.
pub fn output_within(cmd: &mut Command, timeout: Duration) -> io::Result<Option<Output>> {
    let running = Running::start(cmd);
    let started = Instant::now();
    let spawned = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            running.finished(Err(&e));
            return Err(e);
        }
    };
    let stdout = read_all(child.stdout.take());
    let stderr = read_all(child.stderr.take());
    let deadline = started + timeout;
    loop {
        // Read to the end too: a child it left running may hold the pipes.
        let exited = child.try_wait()?;
        if let Some(status) = exited.filter(|_| stdout.is_finished() && stderr.is_finished()) {
            running.finished(Ok(&status));
            return Ok(Some(Output {
                status,
                stdout: stdout.join().unwrap_or_default(),
                stderr: stderr.join().unwrap_or_default(),
            }));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            running.timed_out();
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// The bytes a child's pipe gives, read on a thread.
fn read_all<R: Read + Send + 'static>(pipe: Option<R>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut bytes);
        }
        bytes
    })
}

/// `cmd.status()`, logged.
pub fn status(cmd: &mut Command) -> io::Result<ExitStatus> {
    let running = Running::start(cmd);
    let status = cmd.status();
    running.finished(status.as_ref());
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_command_does_names_its_repo_or_host() {
        let action_of = |program: &str, args: &[&str]| {
            let mut c = Command::new(program);
            c.args(args);
            action(&c)
        };
        let git = "/nix/store/x-git/bin/git";
        assert_eq!(
            action_of(git, &["-C", "/s/swan-lake.git", "fetch", "-q", "origin"]),
            "fetching swan-lake"
        );
        assert_eq!(
            action_of(
                git,
                &[
                    "-c",
                    "http.lowSpeedLimit=1",
                    "-C",
                    "/tmp/x",
                    "fetch",
                    "-q",
                    "--end-of-options",
                    "https://u:p@github.com/binarin/swan-lake-common.git",
                    "abc"
                ]
            ),
            "fetching swan-lake-common"
        );
        assert_eq!(
            action_of(
                git,
                &[
                    "ls-remote",
                    "--end-of-options",
                    "file:///f/nixos-config/",
                    "HEAD"
                ]
            ),
            "reading the branches of nixos-config"
        );
        assert_eq!(
            action_of(git, &["-C", "/w/SL-1-x/swan-lake", "rev-parse", "HEAD"]),
            "git rev-parse in swan-lake"
        );
        assert_eq!(
            action_of(git, &["check-ref-format", "x"]),
            "git check-ref-format"
        );
        assert_eq!(action_of(git, &["--version"]), "running git");
        assert_eq!(
            action_of(
                "curl",
                &["--silent", "https://forge.example.org:443/api/v1/x"]
            ),
            "asking forge.example.org"
        );
        assert_eq!(action_of("/bin/nix", &["eval"]), "running nix");
    }

    #[test]
    fn the_newest_command_running_is_what_swl_does() {
        let first = Running::start(Command::new("git").args(["-C", "/a/one", "fetch"]));
        let second = Running::start(Command::new("git").args(["-C", "/a/two", "push"]));
        // Other tests' commands may run meanwhile: ours are there, in order.
        let ours = |r: &Running| running().iter().position(|(id, _)| *id == r.id);
        assert!(ours(&first) < ours(&second), "{:?}", running());
        assert!(running().iter().any(|(_, a)| a == "pushing two"));
        drop(second);
        assert!(!running().iter().any(|(_, a)| a == "pushing two"));
        assert!(running().iter().any(|(_, a)| a == "fetching one"));
        drop(first);
    }

    #[test]
    fn credentials_are_scrubbed() {
        assert_eq!(scrub("--location"), "--location");
        assert_eq!(scrub("Authorization: token abc"), "<scrubbed>");
        assert_eq!(scrub("header = \"Authorization: token x\""), "<scrubbed>");
        assert_eq!(
            scrub("https://u:secret@example.org/x?y@z"),
            "https://<scrubbed>@example.org/x?y@z"
        );
        // A user without a password is no secret (`ssh://git@host`).
        assert_eq!(
            scrub("git+ssh://forgejo@host/x"),
            "git+ssh://forgejo@host/x"
        );
        let mut c = Command::new("nix");
        c.args([
            "--option",
            "access-tokens",
            "github.com=ghp_x",
            "--header",
            "Authorization: token t",
            "build",
            "Accept: a b",
            "\n%{http_code}",
        ]);
        assert_eq!(
            command_line(&c),
            r#"nix --option access-tokens <scrubbed> --header <scrubbed> build "Accept: a b" "\n%{http_code}""#
        );
    }
}
