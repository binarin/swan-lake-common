//! Opens a URL in the browser that the current niri-desk project and the
//! rules pick: the default browser's handler for http, https, file and
//! text/html.

mod project;
mod routing;

use std::env;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use project::{Project, Source};
use routing::{Browser, Config};

const USAGE: &str = "\
usage: smart-browser-chooser [--config FILE] [--project NAME] URL [ARG...]
       smart-browser-chooser [--config FILE] [--project NAME] --explain URL
       smart-browser-chooser [--config FILE] --check

  --explain  print the project, the browser, the rule that chose it and the command; launch nothing
  --check    load the config and exit; fails on a missing or invalid config
  --config   default: $XDG_CONFIG_HOME/smart-browser-chooser/config.json
  --project  use this project instead of asking niri-desk

Without a usable config, a URL opens in firefox after a warning.
When niri-desk does not answer, the project is home.";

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

fn usage_error(msg: &str) -> ExitCode {
    eprintln!("smart-browser-chooser: {msg}\n{USAGE}");
    ExitCode::from(2)
}

/// The value DBUS_SESSION_BUS_ADDRESS gets for a browser that needs the real
/// session bus: `None` unsets it.
///
/// Inside the shitty-shit slice DBUS_SESSION_BUS_ADDRESS points at a filtered
/// xdg-dbus-proxy socket. A newly started Firefox then cannot see the running
/// instance's org.mozilla.firefox.* name, which it uses for remoting, and
/// tries to start a second instance against the locked profile.
fn real_session_bus(runtime_dir: Option<OsString>) -> Option<OsString> {
    runtime_dir.filter(|d| !d.is_empty()).map(|d| {
        let mut addr = OsString::from("unix:path=");
        addr.push(d);
        addr.push("/bus");
        addr
    })
}

fn command(browser: &Browser, profile: Option<&str>, url: &str, extra: &[String]) -> Command {
    let argv = browser.argv(profile);
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).arg(url).args(extra);
    if browser.real_session_bus {
        match real_session_bus(env::var_os("XDG_RUNTIME_DIR")) {
            Some(addr) => cmd.env("DBUS_SESSION_BUS_ADDRESS", addr),
            None => cmd.env_remove("DBUS_SESSION_BUS_ADDRESS"),
        };
    }
    cmd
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
    let cmd = command(browser, decision.profile, &decision.url, extra);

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
        let argv: Vec<_> = std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        println!("command: {argv:?}");
        for (key, value) in cmd.get_envs() {
            match value {
                Some(v) => println!("env: {}={}", key.to_string_lossy(), v.to_string_lossy()),
                None => println!("env: unset {}", key.to_string_lossy()),
            }
        }
        return ExitCode::SUCCESS;
    }

    let mut cmd = cmd;
    let err = cmd.exec();
    eprintln!("smart-browser-chooser: {}: {err}", browser.command[0]);
    ExitCode::from(127)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_session_bus_is_under_the_runtime_dir() {
        assert_eq!(
            real_session_bus(Some("/run/user/1000".into())),
            Some("unix:path=/run/user/1000/bus".into())
        );
        assert_eq!(real_session_bus(Some("".into())), None);
        assert_eq!(real_session_bus(None), None);
    }

    fn assert_falls_back(path: Option<&Path>) {
        let (config, err) = config_or_fallback(path);
        assert!(err.is_some(), "{path:?}");
        let decision = config.decide("https://example.com/", "booking");
        assert_eq!(decision.browser, "firefox");
        let cmd = command(
            &config.browsers[decision.browser],
            decision.profile,
            &decision.url,
            &[],
        );
        assert_eq!(cmd.get_program(), "firefox");
        assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["https://example.com/"]);
        assert!(
            cmd.get_envs().any(|(k, _)| k == "DBUS_SESSION_BUS_ADDRESS"),
            "the D-Bus workaround applies"
        );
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
