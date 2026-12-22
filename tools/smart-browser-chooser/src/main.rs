//! Opens a URL in the browser its rules pick: the default browser's handler
//! for http, https, file and text/html.

mod routing;

use std::env;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use routing::{Browser, Config};

const USAGE: &str = "\
usage: smart-browser-chooser [--config FILE] URL [ARG...]
       smart-browser-chooser [--config FILE] --explain URL
       smart-browser-chooser [--config FILE] --check

  --explain  print the browser, the rule that chose it and the command; launch nothing
  --check    load the config and exit
  --config   default: $XDG_CONFIG_HOME/smart-browser-chooser/config.json";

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

fn command(browser: &Browser, url: &str, extra: &[String]) -> Command {
    let mut cmd = Command::new(&browser.command[0]);
    cmd.args(&browser.command[1..]).arg(url).args(extra);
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

    let Some(config_path) = config_path.or_else(default_config_path) else {
        return usage_error("no --config, and neither XDG_CONFIG_HOME nor HOME is set");
    };
    let config = match std::fs::read_to_string(&config_path)
        .map_err(|e| e.to_string())
        .and_then(|text| Config::from_json(&text))
    {
        Ok(config) => config,
        Err(e) => {
            eprintln!("smart-browser-chooser: {}: {e}", config_path.display());
            return ExitCode::FAILURE;
        }
    };

    if let Mode::Check = mode {
        return if args.is_empty() {
            ExitCode::SUCCESS
        } else {
            usage_error("--check takes no URL")
        };
    }
    let Some((url, extra)) = args.split_first() else {
        return usage_error("no URL");
    };

    let decision = config.decide(url);
    let browser = &config.browsers[decision.browser];
    let cmd = command(browser, &decision.url, extra);

    if let Mode::Explain = mode {
        if !extra.is_empty() {
            return usage_error("--explain takes one URL");
        }
        println!("browser: {}", decision.browser);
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
}
