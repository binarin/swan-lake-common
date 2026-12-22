//! The current niri-desk project, asked from the niri-desk daemon over its
//! socket (the protocol is in tools/niri-desk/src/protocol.rs).

use std::ffi::OsString;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

/// The project used when niri-desk does not answer.
pub const FALLBACK: &str = "home";

/// A link is opened while the human waits: a busy or hung daemon must not
/// hold it up for long.
pub const TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Debug, PartialEq, Eq)]
pub enum Source {
    /// `--project` on the command line.
    Flag,
    Daemon {
        socket: PathBuf,
    },
    Fallback {
        error: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    pub source: Source,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Flag => write!(f, "from --project"),
            Source::Daemon { socket } => write!(f, "from niri-desk at {}", socket.display()),
            Source::Fallback { error } => {
                write!(f, "fallback, niri-desk did not answer: {error}")
            }
        }
    }
}

/// The daemon's socket, as niri-desk names it: `niri-desk.<basename of
/// $NIRI_SOCKET>` in the runtime directory. Without NIRI_SOCKET (a caller
/// started outside niri's environment), the only niri-desk socket there.
pub fn socket_path(
    runtime_dir: Option<OsString>,
    niri_socket: Option<OsString>,
) -> Result<PathBuf, String> {
    let dir = runtime_dir
        .filter(|d| !d.is_empty())
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    if let Some(instance) = niri_socket
        .as_deref()
        .and_then(|s| Path::new(s).file_name())
    {
        let mut name = OsString::from("niri-desk.");
        name.push(instance);
        return Ok(dir.join(name));
    }
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let sockets: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("niri-desk."))
        .filter(|e| e.file_type().is_ok_and(|t| t.is_socket()))
        .map(|e| e.path())
        .collect();
    match <[PathBuf; 1]>::try_from(sockets) {
        Ok([socket]) => Ok(socket),
        Err(sockets) => Err(format!(
            "NIRI_SOCKET is unset and {} has {} niri-desk sockets",
            dir.display(),
            sockets.len()
        )),
    }
}

#[derive(Deserialize)]
struct Reply {
    error: Option<String>,
    project: Option<String>,
}

/// One `project` request to the daemon at `socket`.
pub fn ask(socket: &Path, timeout: Duration) -> Result<String, String> {
    let result = (|| -> Result<String, String> {
        let mut stream = UnixStream::connect(socket).map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(timeout))
            .and_then(|()| stream.set_write_timeout(Some(timeout)))
            .map_err(|e| e.to_string())?;
        stream
            .write_all(b"{\"request\":\"project\",\"watch\":false}\n")
            .map_err(|e| e.to_string())?;
        let mut line = String::new();
        BufReader::new(&stream)
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        let reply: Reply = serde_json::from_str(&line).map_err(|e| format!("bad reply: {e}"))?;
        match (reply.error, reply.project) {
            (Some(e), _) => Err(e),
            (None, Some(project)) if !project.is_empty() => Ok(project),
            (None, _) => Err("the reply names no project".into()),
        }
    })();
    result.map_err(|e| format!("{}: {e}", socket.display()))
}

/// The current project, or `FALLBACK` with the reason.
pub fn current(socket: Result<PathBuf, String>, timeout: Duration) -> Project {
    match socket.and_then(|s| ask(&s, timeout).map(|name| (name, s))) {
        Ok((name, socket)) => Project {
            name,
            source: Source::Daemon { socket },
        },
        Err(error) => Project {
            name: FALLBACK.into(),
            source: Source::Fallback { error },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::time::Instant;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "smart-browser-chooser-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A daemon that answers one connection with `reply`, or never when
    /// `reply` is None.
    fn fake_daemon(socket: &Path, reply: Option<&'static str>) -> std::thread::JoinHandle<()> {
        let listener = UnixListener::bind(socket).unwrap();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            assert_eq!(request, "{\"request\":\"project\",\"watch\":false}\n");
            match reply {
                Some(reply) => (&stream).write_all(reply.as_bytes()).unwrap(),
                None => std::thread::sleep(TIMEOUT * 2),
            }
        })
    }

    #[test]
    fn the_socket_is_named_after_the_niri_instance() {
        assert_eq!(
            socket_path(
                Some("/run/user/1000".into()),
                Some("/run/user/1000/niri.wayland-1.42.sock".into())
            ),
            Ok("/run/user/1000/niri-desk.niri.wayland-1.42.sock".into())
        );
    }

    #[test]
    fn without_niri_socket_the_only_daemon_socket_is_used() {
        let dir = temp_dir("sockets");
        std::fs::write(dir.join("niri-desk.niri.wayland-1.42.sock.json"), "{}").unwrap();
        assert!(socket_path(Some(dir.clone().into()), None).is_err());
        let socket = dir.join("niri-desk.niri.wayland-1.42.sock");
        let _first = UnixListener::bind(&socket).unwrap();
        assert_eq!(socket_path(Some(dir.clone().into()), None), Ok(socket));
        let _second = UnixListener::bind(dir.join("niri-desk.niri.wayland-2.7.sock")).unwrap();
        let err = socket_path(Some(dir.clone().into()), None).unwrap_err();
        assert!(err.contains("2 niri-desk sockets"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_daemon_names_the_project() {
        let dir = temp_dir("daemon");
        let socket = dir.join("niri-desk.test");
        let daemon = fake_daemon(
            &socket,
            Some("{\"project\":\"booking\",\"project_key\":3}\n"),
        );
        assert_eq!(
            current(Ok(socket.clone()), TIMEOUT),
            Project {
                name: "booking".into(),
                source: Source::Daemon { socket }
            }
        );
        daemon.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn assert_falls_back(project: Project, needle: &str) {
        assert_eq!(project.name, "home");
        match project.source {
            Source::Fallback { error } => assert!(error.contains(needle), "{error}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn niri_desk_unavailable_is_home() {
        let dir = temp_dir("unavailable");
        assert_falls_back(current(Ok(dir.join("missing")), TIMEOUT), "missing");
        assert_falls_back(current(Err("no socket".into()), TIMEOUT), "no socket");

        let socket = dir.join("error");
        let daemon = fake_daemon(&socket, Some("{\"error\":\"no niri\"}\n"));
        assert_falls_back(current(Ok(socket), TIMEOUT), "no niri");
        daemon.join().unwrap();

        let socket = dir.join("silent");
        let daemon = fake_daemon(&socket, None);
        let started = Instant::now();
        assert_falls_back(current(Ok(socket), TIMEOUT), "silent");
        assert!(started.elapsed() < Duration::from_secs(1));
        daemon.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
