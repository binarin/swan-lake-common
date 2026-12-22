//! Opens a URL in the browser that the current niri-desk project and the
//! rules pick: the default browser's handler for http, https, file and
//! text/html.

mod launch;
mod project;
mod routing;
mod window;

use std::env;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use launch::{Dbus, Launch};
use project::{Project, Source};
use routing::{Browser, Config};
use window::{Choice, Niri, Step};

const USAGE: &str = "\
usage: smart-browser-chooser [--config FILE] [--project NAME] URL [ARG...]
       smart-browser-chooser [--config FILE] [--project NAME] --explain URL
       smart-browser-chooser [--config FILE] --check

  --explain  print the project, the browser, the rule that chose it, the window and the steps; do nothing
  --check    load the config and exit; fails on a missing or invalid config
  --config   default: $XDG_CONFIG_HOME/smart-browser-chooser/config.json
  --project  use this project instead of asking niri-desk

Without a usable config, a URL opens in firefox after a warning.
When niri-desk does not answer, the project is home, and the browser picks the window.";

enum Mode {
    Open,
    Explain,
    Check,
}

fn default_config_path() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("smart-browser-chooser/config.json"))
}

fn load_config(path: Option<&Path>) -> Result<Config, String> {
    let path = path.ok_or("no --config, and neither XDG_CONFIG_HOME nor HOME is set")?;
    std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|text| Config::from_json(&text))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// A link must still open when the config is broken: the error comes back
/// beside `Config::fallback()`.
fn config_or_fallback(path: Option<&Path>) -> (Config, Option<String>) {
    match load_config(path) {
        Ok(config) => (config, None),
        Err(e) => (Config::fallback(), Some(e)),
    }
}

/// The window for the link, and niri to focus it through. Without a project
/// from niri-desk, which also shows the browser slot, no window is chosen.
fn choose_window(
    browser: &Browser,
    profile: Option<&str>,
    project: &Project,
) -> (Choice, Option<Niri>) {
    let skip = |reason: &str| {
        (
            Choice::Skip {
                reason: reason.into(),
            },
            None,
        )
    };
    let Source::Daemon { socket } = &project.source else {
        return skip("the project does not come from niri-desk");
    };
    let Some(app_id) = browser.app_id(profile) else {
        return skip("the browser has no appId");
    };
    let Some(niri_socket) = window::niri_socket_path(env::var_os("NIRI_SOCKET"), socket) else {
        return skip("no niri socket");
    };
    let niri = Niri {
        socket: niri_socket,
    };
    match niri.windows_and_workspaces() {
        Ok((windows, workspaces)) => (
            window::choose(&windows, &workspaces, &project.name, &app_id),
            Some(niri),
        ),
        Err(e) => skip(&e),
    }
}

/// Runs the steps before the browser command. A failed step only warns: the
/// link opens in any case.
fn prepare_window(steps: &[Step], niri: Option<&Niri>, project: &Project) {
    let mut focused = false;
    for step in steps {
        let result = match step {
            Step::ShowSlot { .. } => match &project.source {
                Source::Daemon { socket } => window::show_slot(socket, window::BROWSER_SLOT),
                _ => Err("no niri-desk".into()),
            },
            Step::Focus { window } => niri
                .ok_or_else(|| "no niri".to_string())
                .and_then(|n| n.focus(*window))
                .inspect(|()| focused = true),
            Step::Settle => {
                if focused {
                    std::thread::sleep(window::SETTLE);
                }
                Ok(())
            }
            Step::Open | Step::OpenNewWindow => Ok(()),
        };
        if let Err(e) = result {
            eprintln!("smart-browser-chooser: warning: {step}: {e}");
        }
    }
}

fn usage_error(msg: &str) -> ExitCode {
    eprintln!("smart-browser-chooser: {msg}\n{USAGE}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let mut mode = Mode::Open;
    let mut config_path = None;
    let mut project_flag = None;
    while let Some(first) = args.first() {
        match first.as_str() {
            "--explain" => mode = Mode::Explain,
            "--check" => mode = Mode::Check,
            "--config" => {
                if args.len() < 2 {
                    return usage_error("--config needs a file");
                }
                config_path = Some(PathBuf::from(args.remove(1)));
            }
            "--project" => {
                if args.len() < 2 {
                    return usage_error("--project needs a name");
                }
                project_flag = Some(args.remove(1));
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--" => {
                args.remove(0);
                break;
            }
            _ => break,
        }
        args.remove(0);
    }

    let config_path = config_path.or_else(default_config_path);

    if let Mode::Check = mode {
        if let Err(e) = load_config(config_path.as_deref()) {
            eprintln!("smart-browser-chooser: {e}");
            return ExitCode::FAILURE;
        }
        return if args.is_empty() {
            ExitCode::SUCCESS
        } else {
            usage_error("--check takes no URL")
        };
    }
    let Some((url, extra)) = args.split_first() else {
        return usage_error("no URL");
    };

    let (config, config_error) = config_or_fallback(config_path.as_deref());
    if let Some(e) = &config_error {
        eprintln!("smart-browser-chooser: warning: {e}; opening in firefox");
    }

    let project = match project_flag {
        Some(name) => Project {
            name,
            source: Source::Flag,
        },
        None => project::current(
            project::socket_path(env::var_os("XDG_RUNTIME_DIR"), env::var_os("NIRI_SOCKET")),
            project::TIMEOUT,
        ),
    };

    let decision = config.decide(url, &project.name);
    let browser = &config.browsers[decision.browser];
    let (choice, niri) = choose_window(browser, decision.profile, &project);
    let steps = choice.steps();
    let launch = Launch::new(
        browser,
        decision.profile,
        &decision.url,
        extra,
        env::var_os("XDG_RUNTIME_DIR"),
        choice.new_window(),
    );

    if let Mode::Explain = mode {
        if !extra.is_empty() {
            return usage_error("--explain takes one URL");
        }
        if let Some(e) = &config_error {
            println!("fallback: config unusable ({e}), built-in firefox route");
        }
        println!("project: {} ({})", project.name, project.source);
        match config.projects.get(&project.name) {
            Some(p) => println!(
                "project browser: {} {}{}",
                p.mode,
                p.browser,
                p.profile
                    .as_deref()
                    .map(|pr| format!(", profile {pr}"))
                    .unwrap_or_default()
            ),
            None => println!("project browser: none, the rules and the default browser"),
        }
        println!("browser: {}", decision.browser);
        if let Some(profile) = decision.profile {
            println!("profile: {profile}");
        }
        println!("rule: {}", decision.reason);
        if let Some(app_id) = browser.app_id(decision.profile) {
            println!("app id: {app_id}");
        }
        println!("window: {choice}");
        let steps: Vec<String> = steps.iter().map(Step::to_string).collect();
        println!("steps: {}", steps.join("; "));
        println!("command: {}", launch::show(launch.uwsm_argv()));
        println!(
            "without uwsm: {} in a new session",
            launch::show(&launch.argv)
        );
        match &launch.dbus {
            Dbus::Inherit => {}
            Dbus::Set(addr) => println!("env: DBUS_SESSION_BUS_ADDRESS={}", addr.to_string_lossy()),
            Dbus::Unset => println!("env: unset DBUS_SESSION_BUS_ADDRESS"),
        }
        return ExitCode::SUCCESS;
    }

    prepare_window(&steps, niri.as_ref(), &project);
    match launch.uwsm_command().status() {
        Ok(status) if status.success() => return ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!("smart-browser-chooser: uwsm app: {status}; starting the browser directly")
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => eprintln!("smart-browser-chooser: uwsm: {e}; starting the browser directly"),
    }
    match launch.direct_command().spawn() {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("smart-browser-chooser: {}: {e}", launch.argv[0]);
            ExitCode::from(127)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_falls_back(path: Option<&Path>) {
        let (config, err) = config_or_fallback(path);
        assert!(err.is_some(), "{path:?}");
        let decision = config.decide("https://example.com/", "booking");
        assert_eq!(decision.browser, "firefox");
        let launch = Launch::new(
            &config.browsers[decision.browser],
            decision.profile,
            &decision.url,
            &[],
            Some("/run/user/1000".into()),
            false,
        );
        assert_eq!(launch.argv, ["firefox", "https://example.com/"]);
        assert_ne!(launch.dbus, Dbus::Inherit, "the D-Bus workaround applies");
    }

    #[test]
    fn a_broken_config_falls_back_to_firefox() {
        let dir =
            env::temp_dir().join(format!("smart-browser-chooser-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let invalid = dir.join("invalid.json");
        std::fs::write(&invalid, "{\"browsers\": {}}").unwrap();

        assert_falls_back(Some(&dir.join("missing.json")));
        assert_falls_back(Some(&invalid));
        assert_falls_back(Some(&dir));
        assert_falls_back(None);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_valid_config_does_not_fall_back() {
        let dir = env::temp_dir().join(format!("smart-browser-chooser-ok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"browsers": {"c": {"command": ["chrome"]}}, "defaultBrowser": "c"}"#,
        )
        .unwrap();
        let (config, err) = config_or_fallback(Some(&path));
        assert_eq!((err, config.default_browser.as_str()), (None, "c"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
