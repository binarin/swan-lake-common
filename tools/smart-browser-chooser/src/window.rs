//! Which browser window a link opens in, and focusing it before the URL is
//! handed over.
//!
//! Browsers open a URL from the command line in the window that was
//! activated last, so focusing the window first through niri picks where
//! the link lands and leaves the browser in front. Only windows of the
//! current project count.

use std::ffi::OsString;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use niri_desk::projects::placement_slot;
use niri_desk::protocol::{DaemonReply, DaemonRequest};
use niri_desk::routing::Slot;
use niri_ipc::{Action, Reply, Request, Response, Window, Workspace};

/// The slot a project's browser windows live on.
pub const BROWSER_SLOT: u8 = 4;

/// Bounds every request to niri; a link is opened while the human waits.
pub const NIRI_TIMEOUT: Duration = Duration::from_millis(300);

/// niri-desk's `focus` moves and creates workspaces through niri.
pub const DESK_TIMEOUT: Duration = Duration::from_secs(1);

/// The browser learns that its window was activated from a Wayland event it
/// handles some time after niri moved the focus. A URL handed over before
/// that opens in the window it had activated before. Starting the client
/// that hands the URL over usually takes longer than this on its own.
pub const SETTLE: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// No window is looked for; the browser opens the URL where it likes.
    Skip { reason: String },
    /// A target window on a workspace shown on some screen.
    Visible { window: u64, workspace: String },
    /// A target window on the project's browser slot, which is not shown.
    OnSlot { window: u64, workspace: String },
    /// No target window in the project: a new one on the browser slot.
    New { workspace: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// niri-desk's `focus` request, which puts the slot on the screen its
    /// routing picks.
    ShowSlot {
        workspace: String,
    },
    Focus {
        window: u64,
    },
    Settle,
    /// The browser command with the URL.
    Open,
    /// The browser command with its new-window arguments and the URL.
    OpenNewWindow,
}

impl Choice {
    pub fn steps(&self) -> Vec<Step> {
        match self {
            Choice::Skip { .. } => vec![Step::Open],
            Choice::Visible { window, .. } => {
                vec![Step::Focus { window: *window }, Step::Settle, Step::Open]
            }
            Choice::OnSlot { window, workspace } => vec![
                Step::ShowSlot {
                    workspace: workspace.clone(),
                },
                Step::Focus { window: *window },
                Step::Settle,
                Step::Open,
            ],
            Choice::New { workspace } => vec![
                Step::ShowSlot {
                    workspace: workspace.clone(),
                },
                Step::OpenNewWindow,
            ],
        }
    }

    pub fn new_window(&self) -> bool {
        matches!(self, Choice::New { .. })
    }
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Choice::Skip { reason } => write!(f, "none looked for: {reason}"),
            Choice::Visible { window, workspace } => {
                write!(f, "window {window} on {workspace}, which is shown")
            }
            Choice::OnSlot { window, workspace } => {
                write!(f, "window {window} on {workspace}, which is not shown")
            }
            Choice::New { workspace } => write!(f, "a new window on {workspace}"),
        }
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::ShowSlot { workspace } => write!(f, "show {workspace} through niri-desk"),
            Step::Focus { window } => write!(f, "focus window {window}"),
            Step::Settle => write!(f, "wait {}ms", SETTLE.as_millis()),
            Step::Open => write!(f, "hand the URL to the browser"),
            Step::OpenNewWindow => write!(f, "open the URL in a new browser window"),
        }
    }
}

/// Picks the window for a link in `project` among `app_id`'s windows.
pub fn choose(windows: &[Window], workspaces: &[Workspace], project: &str, app_id: &str) -> Choice {
    let browser_slot = Slot::new(BROWSER_SLOT).expect("a digit");
    let in_project = |ws: &&Workspace| {
        ws.name
            .as_deref()
            .and_then(placement_slot)
            .is_some_and(|(p, _)| p == project)
    };
    // By name, not placement_slot: niri-desk shows `PROJECT/4`, never a
    // pre-project name that placement_slot maps to home's slot 4.
    let slot_name = browser_slot.workspace_name(project);
    let on_slot = |ws: &Workspace| ws.name.as_deref() == Some(slot_name.as_str());
    let candidates: Vec<(&Window, &Workspace)> = windows
        .iter()
        .filter(|w| w.app_id.as_deref() == Some(app_id))
        .filter_map(|w| {
            let ws = workspaces
                .iter()
                .filter(in_project)
                .find(|ws| Some(ws.id) == w.workspace_id)?;
            Some((w, ws))
        })
        .collect();
    let best = |shown: bool| {
        candidates
            .iter()
            .filter(|(_, ws)| {
                if shown {
                    ws.is_active && ws.output.is_some()
                } else {
                    on_slot(ws)
                }
            })
            .max_by_key(|(w, _)| {
                (
                    w.is_focused,
                    w.focus_timestamp.map(|t| (t.secs, t.nanos)),
                    std::cmp::Reverse(w.id),
                )
            })
            .map(|(w, ws)| (w.id, ws.name.clone().unwrap_or_default()))
    };
    if let Some((window, workspace)) = best(true) {
        return Choice::Visible { window, workspace };
    }
    if let Some((window, workspace)) = best(false) {
        return Choice::OnSlot { window, workspace };
    }
    Choice::New {
        workspace: slot_name,
    }
}

/// niri's socket: `$NIRI_SOCKET`, or else the one the niri-desk daemon at
/// `desk_socket` serves, which it names `niri-desk.<niri socket's name>`
/// next to it.
pub fn niri_socket_path(niri_socket: Option<OsString>, desk_socket: &Path) -> Option<PathBuf> {
    if let Some(s) = niri_socket.filter(|s| !s.is_empty()) {
        return Some(s.into());
    }
    let name = desk_socket
        .file_name()?
        .to_str()?
        .strip_prefix("niri-desk.")?;
    Some(desk_socket.with_file_name(name))
}

fn exchange(socket: &Path, request: &[u8], timeout: Duration) -> Result<String, String> {
    let result = (|| -> std::io::Result<String> {
        let mut stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.write_all(request)?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        Ok(line)
    })();
    result.map_err(|e| format!("{}: {e}", socket.display()))
}

fn json_line<T: serde::Serialize>(value: &T) -> Vec<u8> {
    let mut line = serde_json::to_vec(value).expect("requests serialize");
    line.push(b'\n');
    line
}

pub struct Niri {
    pub socket: PathBuf,
}

impl Niri {
    /// One request on its own connection, bounded by `NIRI_TIMEOUT`.
    pub fn request(&self, request: Request) -> Result<Response, String> {
        let line = exchange(&self.socket, &json_line(&request), NIRI_TIMEOUT)?;
        let reply: Reply = serde_json::from_str(&line).map_err(|e| format!("niri: {e}"))?;
        reply.map_err(|e| format!("niri: {e}"))
    }

    pub fn windows_and_workspaces(&self) -> Result<(Vec<Window>, Vec<Workspace>), String> {
        let windows = match self.request(Request::Windows)? {
            Response::Windows(w) => w,
            other => return Err(format!("niri: unexpected reply to Windows: {other:?}")),
        };
        let workspaces = match self.request(Request::Workspaces)? {
            Response::Workspaces(w) => w,
            other => return Err(format!("niri: unexpected reply to Workspaces: {other:?}")),
        };
        Ok((windows, workspaces))
    }

    pub fn focus(&self, window: u64) -> Result<(), String> {
        match self.request(Request::Action(Action::FocusWindow { id: window }))? {
            Response::Handled => Ok(()),
            other => Err(format!("niri: unexpected reply to FocusWindow: {other:?}")),
        }
    }
}

/// Asks the niri-desk daemon to show `slot` of its current project.
pub fn show_slot(desk_socket: &Path, slot: u8) -> Result<(), String> {
    let request = DaemonRequest::Focus {
        slot: slot.to_string(),
    };
    let line = exchange(desk_socket, &json_line(&request), DESK_TIMEOUT)?;
    let reply: DaemonReply =
        serde_json::from_str(&line).map_err(|e| format!("niri-desk: bad reply: {e}"))?;
    match reply.error {
        Some(e) => Err(format!("niri-desk: {e}")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use niri_ipc::{Timestamp, WindowLayout};
    use std::os::unix::net::UnixListener;

    fn workspace(id: u64, name: &str, output: &str, is_active: bool) -> Workspace {
        Workspace {
            id,
            idx: 1,
            name: (!name.is_empty()).then(|| name.into()),
            output: Some(output.into()),
            is_urgent: false,
            is_active,
            is_focused: false,
            active_window_id: None,
        }
    }

    fn window(id: u64, app_id: &str, workspace_id: u64, focused_at: u64) -> Window {
        Window {
            id,
            title: None,
            app_id: Some(app_id.into()),
            pid: None,
            workspace_id: Some(workspace_id),
            is_focused: false,
            is_floating: false,
            is_urgent: false,
            layout: WindowLayout {
                pos_in_scrolling_layout: None,
                tile_size: (100.0, 100.0),
                window_size: (100, 100),
                tile_pos_in_workspace_view: None,
                window_offset_in_tile: (0.0, 0.0),
            },
            focus_timestamp: Some(Timestamp {
                secs: focused_at,
                nanos: 0,
            }),
        }
    }

    const FF: &str = "firefox-forcode";

    /// forcode is current: forcode/1 on the main screen and home/5 pinned on
    /// the laptop's; forcode/4 and home/4 exist but are not shown.
    fn workspaces() -> Vec<Workspace> {
        vec![
            workspace(1, "forcode/1", "DP-1", true),
            workspace(2, "forcode/4", "DP-1", false),
            workspace(3, "home/5", "eDP-1", true),
            workspace(4, "home/4", "DP-1", false),
            workspace(5, "", "DP-1", false),
            workspace(6, "browser", "eDP-1", false),
        ]
    }

    #[test]
    fn a_shown_window_in_the_project_wins() {
        let windows = [
            window(10, FF, 2, 50),
            window(11, FF, 1, 10),
            window(12, FF, 1, 20),
            window(13, "foot", 1, 99),
        ];
        assert_eq!(
            choose(&windows, &workspaces(), "forcode", FF),
            Choice::Visible {
                window: 12,
                workspace: "forcode/1".into()
            }
        );
    }

    #[test]
    fn the_focused_window_beats_a_later_timestamp() {
        let mut windows = [window(11, FF, 1, 10), window(12, FF, 1, 20)];
        windows[0].is_focused = true;
        assert_eq!(
            choose(&windows, &workspaces(), "forcode", FF),
            Choice::Visible {
                window: 11,
                workspace: "forcode/1".into()
            }
        );
    }

    #[test]
    fn otherwise_a_window_on_the_browser_slot() {
        let windows = [window(10, FF, 2, 5), window(14, FF, 2, 7)];
        assert_eq!(
            choose(&windows, &workspaces(), "forcode", FF),
            Choice::OnSlot {
                window: 14,
                workspace: "forcode/4".into()
            }
        );
    }

    #[test]
    fn a_window_elsewhere_in_the_project_is_not_used() {
        let mut ws = workspaces();
        ws.push(workspace(7, "forcode/2", "DP-1", false));
        let windows = [window(10, FF, 7, 5)];
        assert_eq!(
            choose(&windows, &ws, "forcode", FF),
            Choice::New {
                workspace: "forcode/4".into()
            }
        );
    }

    #[test]
    fn none_opens_a_new_window_on_the_browser_slot() {
        assert_eq!(
            choose(&[], &workspaces(), "forcode", FF),
            Choice::New {
                workspace: "forcode/4".into()
            }
        );
    }

    #[test]
    fn windows_of_other_projects_are_ignored() {
        let windows = [
            // On a pinned screen showing home/5.
            window(20, FF, 3, 90),
            // On another project's browser slot.
            window(21, FF, 4, 90),
            // On a workspace without a name, which belongs to no project.
            window(22, FF, 5, 90),
            // Without a workspace.
            Window {
                workspace_id: None,
                ..window(23, FF, 0, 90)
            },
        ];
        assert_eq!(
            choose(&windows, &workspaces(), "forcode", FF),
            Choice::New {
                workspace: "forcode/4".into()
            }
        );
    }

    #[test]
    fn a_pinned_screen_of_another_project_is_ignored_for_home_too() {
        // home is current; forcode/1 is pinned on the laptop's screen.
        let ws = vec![
            workspace(1, "home/1", "DP-1", true),
            workspace(2, "forcode/1", "eDP-1", true),
        ];
        let ff = "firefox-devedition";
        let windows = [window(10, ff, 2, 50)];
        assert_eq!(
            choose(&windows, &ws, "home", ff),
            Choice::New {
                workspace: "home/4".into()
            }
        );
    }

    #[test]
    fn legacy_workspace_names_are_homes() {
        let ff = "firefox-devedition";
        let mut ws = workspaces();
        let windows = [window(10, ff, 6, 50)];
        assert_eq!(
            choose(&windows, &ws, "forcode", ff),
            Choice::New {
                workspace: "forcode/4".into()
            }
        );
        // Not shown, it is not home's browser slot.
        assert_eq!(
            choose(&windows, &ws, "home", ff),
            Choice::New {
                workspace: "home/4".into()
            }
        );
        ws[5].is_active = true;
        assert_eq!(
            choose(&windows, &ws, "home", ff),
            Choice::Visible {
                window: 10,
                workspace: "browser".into()
            }
        );
    }

    #[test]
    fn steps_per_choice() {
        let ws = || "p/4".to_string();
        assert_eq!(
            Choice::Visible {
                window: 1,
                workspace: ws()
            }
            .steps(),
            [Step::Focus { window: 1 }, Step::Settle, Step::Open]
        );
        assert_eq!(
            Choice::OnSlot {
                window: 1,
                workspace: ws()
            }
            .steps(),
            [
                Step::ShowSlot { workspace: ws() },
                Step::Focus { window: 1 },
                Step::Settle,
                Step::Open
            ]
        );
        assert_eq!(
            Choice::New { workspace: ws() }.steps(),
            [Step::ShowSlot { workspace: ws() }, Step::OpenNewWindow]
        );
        assert_eq!(Choice::Skip { reason: "x".into() }.steps(), [Step::Open]);
    }

    #[test]
    fn the_niri_socket_comes_from_the_daemon_socket_without_niri_socket() {
        let desk = Path::new("/run/user/1000/niri-desk.niri.wayland-1.42.sock");
        assert_eq!(
            niri_socket_path(Some("/x/niri.sock".into()), desk),
            Some("/x/niri.sock".into())
        );
        assert_eq!(
            niri_socket_path(None, desk),
            Some("/run/user/1000/niri.wayland-1.42.sock".into())
        );
        assert_eq!(niri_socket_path(Some("".into()), Path::new("/tmp/x")), None);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "smart-browser-chooser-window-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Answers one connection with `reply` and returns the request line.
    fn fake_server(socket: &Path, reply: &'static str) -> std::thread::JoinHandle<String> {
        let listener = UnixListener::bind(socket).unwrap();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            (&stream).write_all(reply.as_bytes()).unwrap();
            request
        })
    }

    #[test]
    fn focus_and_show_slot_speak_the_protocols() {
        let dir = temp_dir("protocols");
        let niri = Niri {
            socket: dir.join("niri.sock"),
        };
        let server = fake_server(&niri.socket, "{\"Ok\":\"Handled\"}\n");
        assert_eq!(niri.focus(42), Ok(()));
        assert_eq!(
            server.join().unwrap(),
            "{\"Action\":{\"FocusWindow\":{\"id\":42}}}\n"
        );

        let server = fake_server(&niri.socket.with_extension("err"), "{\"Err\":\"no\"}\n");
        let err = Niri {
            socket: niri.socket.with_extension("err"),
        }
        .focus(1)
        .unwrap_err();
        assert!(err.contains("no"), "{err}");
        server.join().unwrap();

        let desk = dir.join("niri-desk.niri.sock");
        let server = fake_server(&desk, "{}\n");
        assert_eq!(show_slot(&desk, 4), Ok(()));
        assert_eq!(
            server.join().unwrap(),
            "{\"request\":\"focus\",\"slot\":\"4\"}\n"
        );
        let desk = dir.join("niri-desk.err");
        let server = fake_server(&desk, "{\"error\":\"no niri\"}\n");
        assert_eq!(show_slot(&desk, 4), Err("niri-desk: no niri".into()));
        server.join().unwrap();

        assert!(show_slot(&dir.join("missing"), 4).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
