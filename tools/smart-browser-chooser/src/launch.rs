//! Starting the browser detached from the caller, so that Ctrl-C in the
//! terminal that ran `xdg-open`, or closing that terminal, does not kill a
//! browser instance the link started.
//!
//! The browser runs as a transient user service through `uwsm app`: a scope
//! would keep it in the caller's session and process group. The user manager
//! spawns the service with the session's environment, not the caller's; only
//! the D-Bus address is set explicitly. The unit lasts as long as the browser
//! process, so a URL handed to a running instance ends it at once.
//!
//! Without uwsm, or when it fails, the browser is spawned directly in a new
//! session with its stdio on /dev/null.

use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::routing::Browser;

const DBUS_VAR: &str = "DBUS_SESSION_BUS_ADDRESS";

/// What the browser's DBUS_SESSION_BUS_ADDRESS is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dbus {
    /// The caller's, or, under uwsm, the session's.
    Inherit,
    Set(OsString),
    Unset,
}

/// The value DBUS_SESSION_BUS_ADDRESS gets for a browser that needs the real
/// session bus: `None` unsets it.
///
/// Inside the shitty-shit slice DBUS_SESSION_BUS_ADDRESS points at a filtered
/// xdg-dbus-proxy socket. A newly started Firefox then cannot see the running
/// instance's org.mozilla.firefox.* name, which it uses for remoting, and
/// tries to start a second instance against the locked profile.
pub fn real_session_bus(runtime_dir: Option<OsString>) -> Option<OsString> {
    runtime_dir.filter(|d| !d.is_empty()).map(|d| {
        let mut addr = OsString::from("unix:path=");
        addr.push(d);
        addr.push("/bus");
        addr
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub argv: Vec<String>,
    pub dbus: Dbus,
}

impl Launch {
    pub fn new(
        browser: &Browser,
        profile: Option<&str>,
        url: &str,
        extra: &[String],
        runtime_dir: Option<OsString>,
        new_window: bool,
    ) -> Launch {
        let mut argv = browser.argv(profile);
        if new_window {
            argv.extend(browser.new_window_args.iter().cloned());
        }
        argv.push(url.to_owned());
        argv.extend(extra.iter().cloned());
        let dbus = if browser.real_session_bus {
            match real_session_bus(runtime_dir) {
                Some(addr) => Dbus::Set(addr),
                None => Dbus::Unset,
            }
        } else {
            Dbus::Inherit
        };
        Launch { argv, dbus }
    }

    /// `uwsm app` starting the browser as a user service.
    pub fn uwsm_argv(&self) -> Vec<OsString> {
        let app_name = Path::new(&self.argv[0])
            .file_name()
            .map(|n| n.to_owned())
            .unwrap_or_else(|| self.argv[0].clone().into());
        let mut out: Vec<OsString> = ["uwsm", "app", "-t", "service", "-a"]
            .into_iter()
            .map(OsString::from)
            .collect();
        out.push(app_name);
        // Wrappers that start their app through uwsm skip that when it is set.
        out.push("-p".into());
        out.push("Environment=_UWSM_WRAPPED=1".into());
        match &self.dbus {
            Dbus::Inherit => {}
            Dbus::Set(addr) => {
                let mut prop = OsString::from(format!("Environment={DBUS_VAR}="));
                prop.push(addr);
                out.push("-p".into());
                out.push(prop);
            }
            Dbus::Unset => {
                out.push("-p".into());
                out.push(format!("UnsetEnvironment={DBUS_VAR}").into());
            }
        }
        out.push("--".into());
        out.extend(self.argv.iter().map(|a| escape_dollars(a).into()));
        out
    }

    pub fn uwsm_command(&self) -> Command {
        let argv = self.uwsm_argv();
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]).stdin(Stdio::null());
        cmd
    }

    /// The browser in a new session, without the caller's terminal.
    pub fn direct_command(&self) -> Command {
        let mut cmd = Command::new(&self.argv[0]);
        cmd.args(&self.argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match &self.dbus {
            Dbus::Inherit => {}
            Dbus::Set(addr) => {
                cmd.env(DBUS_VAR, addr);
            }
            Dbus::Unset => {
                cmd.env_remove(DBUS_VAR);
            }
        }
        // SAFETY: setsid is async-signal-safe and touches no memory.
        unsafe {
            cmd.pre_exec(|| {
                if setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd
    }
}

unsafe extern "C" {
    fn setsid() -> i32;
}

/// systemd expands `$VAR` and `${VAR}` in a service's command line; `$$` is a
/// literal `$`. `uwsm app` does not turn that expansion off.
fn escape_dollars(arg: &str) -> String {
    arg.replace('$', "$$")
}

/// Renders an argv for `--explain`.
pub fn show(argv: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>) -> String {
    let argv: Vec<_> = argv
        .into_iter()
        .map(|a| a.as_ref().to_string_lossy().into_owned())
        .collect();
    format!("{argv:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser(command: &[&str], real_session_bus: bool) -> Browser {
        Browser {
            command: command.iter().map(|s| s.to_string()).collect(),
            real_session_bus,
            profile_args: vec!["-P".into(), "{profile}".into()],
            new_window_args: vec!["--new-window".into()],
            ..Browser::default()
        }
    }

    fn strs(argv: &[OsString]) -> Vec<&str> {
        argv.iter().map(|a| a.to_str().unwrap()).collect()
    }

    #[test]
    fn real_session_bus_is_under_the_runtime_dir() {
        assert_eq!(
            real_session_bus(Some("/run/user/1000".into())),
            Some("unix:path=/run/user/1000/bus".into())
        );
        assert_eq!(real_session_bus(Some("".into())), None);
        assert_eq!(real_session_bus(None), None);
    }

    #[test]
    fn uwsm_starts_a_service_with_the_real_bus() {
        let launch = Launch::new(
            &browser(&["firefox"], true),
            Some("forcode"),
            "https://example.com/",
            &[],
            Some("/run/user/1000".into()),
            false,
        );
        assert_eq!(
            strs(&launch.uwsm_argv()),
            [
                "uwsm",
                "app",
                "-t",
                "service",
                "-a",
                "firefox",
                "-p",
                "Environment=_UWSM_WRAPPED=1",
                "-p",
                "Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus",
                "--",
                "firefox",
                "-P",
                "forcode",
                "https://example.com/",
            ]
        );
    }

    #[test]
    fn uwsm_unsets_the_bus_without_a_runtime_dir() {
        let launch = Launch::new(&browser(&["firefox"], true), None, "u", &[], None, false);
        let argv = launch.uwsm_argv();
        assert!(
            strs(&argv).contains(&"UnsetEnvironment=DBUS_SESSION_BUS_ADDRESS"),
            "{argv:?}"
        );
    }

    #[test]
    fn uwsm_leaves_the_bus_alone_for_other_browsers() {
        let launch = Launch::new(
            &browser(&["/nix/store/x-chrome/bin/google-chrome-stable"], false),
            None,
            "https://example.com/",
            &["--new-window".into()],
            Some("/run/user/1000".into()),
            false,
        );
        assert_eq!(
            strs(&launch.uwsm_argv()),
            [
                "uwsm",
                "app",
                "-t",
                "service",
                "-a",
                "google-chrome-stable",
                "-p",
                "Environment=_UWSM_WRAPPED=1",
                "--",
                "/nix/store/x-chrome/bin/google-chrome-stable",
                "https://example.com/",
                "--new-window",
            ]
        );
    }

    #[test]
    fn new_window_args_go_before_the_url() {
        let launch = Launch::new(
            &browser(&["firefox"], false),
            Some("forcode"),
            "https://example.com/",
            &["--extra".into()],
            None,
            true,
        );
        assert_eq!(
            launch.argv,
            [
                "firefox",
                "-P",
                "forcode",
                "--new-window",
                "https://example.com/",
                "--extra"
            ]
        );
    }

    #[test]
    fn uwsm_escapes_dollars_for_systemd() {
        let launch = Launch::new(
            &browser(&["firefox"], false),
            None,
            "https://example.com/?a=${HOME}&b=$$",
            &[],
            None,
            false,
        );
        assert_eq!(
            launch.uwsm_argv().last().unwrap(),
            "https://example.com/?a=$${HOME}&b=$$$$"
        );
    }

    #[test]
    fn direct_command_keeps_argv_and_bus() {
        let launch = Launch::new(
            &browser(&["firefox"], true),
            None,
            "https://example.com/?a=$x",
            &[],
            Some("/run/user/1000".into()),
            false,
        );
        let cmd = launch.direct_command();
        assert_eq!(cmd.get_program(), "firefox");
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            ["https://example.com/?a=$x"]
        );
        assert_eq!(
            cmd.get_envs().collect::<Vec<_>>(),
            [(
                std::ffi::OsStr::new(DBUS_VAR),
                Some(std::ffi::OsStr::new("unix:path=/run/user/1000/bus"))
            )]
        );

        let unset = Launch::new(&browser(&["firefox"], true), None, "u", &[], None, false);
        assert_eq!(
            unset.direct_command().get_envs().collect::<Vec<_>>(),
            [(std::ffi::OsStr::new(DBUS_VAR), None)]
        );
        let inherit = Launch::new(&browser(&["chrome"], false), None, "u", &[], None, false);
        assert_eq!(inherit.direct_command().get_envs().count(), 0);
    }
}
