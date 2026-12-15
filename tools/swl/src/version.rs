//! `swl --version`, and the version of the swl the workspace's wrappers
//! exec, for `swl status`.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
    time::Duration,
};

use crate::{env::wrapper_target, shim::Tool, workspace::WRAPPER_DIR};

/// What `swl --version` prints after `swl `: swl's change number and its
/// time, from tools/swl/version.nix, that the package's wrapper sets at
/// runtime (`SWL_CHANGE_NUMBER`, `SWL_CHANGE_TIMESTAMP`):
/// `change 12 (2026-12-12T10:31:52Z)`.
pub static VERSION: LazyLock<String> = LazyLock::new(|| {
    let package = crate::package::get();
    describe(package.change_number, package.change_timestamp.as_deref())
});

/// `change <number> (<timestamp>)`, or `change <number>` without a
/// timestamp; without a number (a cargo build, run without the package's
/// wrapper) it is `(unknown)`.
fn describe(number: Option<u64>, timestamp: Option<&str>) -> String {
    match (number, timestamp.filter(|t| !t.is_empty())) {
        (Some(number), Some(timestamp)) => format!("change {number} ({timestamp})"),
        (Some(number), None) => format!("change {number}"),
        (None, _) => "(unknown)".to_string(),
    }
}

/// The `swl --version` line of the running swl.
pub fn line() -> String {
    format!("swl {}", *VERSION)
}

/// The change number that a `swl --version` line names: none for
/// `swl (unknown)` or the line of an swl from before change numbers.
fn change_number(line: &str) -> Option<u64> {
    line.strip_prefix("swl change ")?
        .split(' ')
        .next()?
        .parse()
        .ok()
}

/// The swl that the workspace's wrappers exec, as `<ws>/.swl/bin/nix`
/// names it.
#[derive(Debug, PartialEq, Eq)]
pub enum Wrapped {
    /// No wrapper: `swl env` has not run in the workspace.
    Missing(PathBuf),
    /// The swl it execs and the line its `--version` printed.
    Runs { exe: PathBuf, version: String },
    /// The wrapper names no swl, or that swl does not run.
    Broken(String),
}

/// How long the wrappers' swl may take for `--version` before it counts as
/// not running, so that one that hangs does not hang `swl status`.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// Reads the nix wrapper of the workspace at `root` and runs the swl it
/// execs with `--version`.
pub fn wrapped(root: &Path) -> Wrapped {
    wrapped_within(root, VERSION_TIMEOUT)
}

/// [`wrapped`], with `--version` given `timeout`.
fn wrapped_within(root: &Path, timeout: Duration) -> Wrapped {
    let wrapper = root.join(WRAPPER_DIR).join(Tool::Nix.name());
    let text = match std::fs::read_to_string(&wrapper) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Wrapped::Missing(wrapper),
        Err(e) => return Wrapped::Broken(format!("reading {}: {e}", wrapper.display())),
    };
    let Some(exe) = wrapper_target(&text) else {
        return Wrapped::Broken(format!(
            "{} execs no swl as swl env writes it",
            wrapper.display()
        ));
    };
    let out = match crate::logging::output_within(Command::new(&exe).arg("--version"), timeout) {
        Ok(Some(out)) => out,
        Ok(None) => {
            return Wrapped::Broken(format!(
                "{} --version did not finish in {}s",
                exe.display(),
                timeout.as_secs_f64()
            ));
        }
        Err(e) => return Wrapped::Broken(format!("running {}: {e}", exe.display())),
    };
    let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || version.is_empty() {
        return Wrapped::Broken(format!(
            "{} --version printed no version ({}): {}",
            exe.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Wrapped::Runs { exe, version }
}

/// The lines `swl status` prints about the running swl (`running`, its
/// `--version` line, at `exe`) and the wrappers' one, and the warning when
/// the wrappers' swl is another version or does not run. When both lines
/// name a change number, the bigger one is the newer swl and equal numbers
/// are the same version; otherwise the lines are compared whole.
pub fn status_lines(running: &str, exe: &Path, wrapped: &Wrapped) -> (Vec<String>, Option<String>) {
    let mut lines = vec![format!("running swl: {running} at {}", exe.display())];
    let warning = match wrapped {
        Wrapped::Missing(wrapper) => {
            lines.push(format!(
                "wrappers' swl: none yet ({} is missing; swl env writes it)",
                wrapper.display()
            ));
            None
        }
        Wrapped::Runs { exe, version } => {
            lines.push(format!("wrappers' swl: {version} at {}", exe.display()));
            match (change_number(version), change_number(running)) {
                (Some(wrapped), Some(this)) if wrapped == this => None,
                (Some(wrapped), Some(this)) if wrapped > this => Some(format!(
                    "warning: the wrappers exec {version}, newer than the running {running}; \
                     run swl env with that swl, not this one"
                )),
                _ if version == running => None,
                _ => Some(format!(
                    "warning: the wrappers exec {version}, not the running {running}; rerun swl env"
                )),
            }
        }
        Wrapped::Broken(reason) => {
            lines.push(format!("wrappers' swl: unknown ({reason})"));
            Some(format!(
                "warning: the wrappers' swl does not run ({reason}); rerun swl env"
            ))
        }
    };
    (lines, warning)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_names_the_change_number_and_time_when_the_build_has_them() {
        assert_eq!(
            describe(Some(12), Some("2026-12-12T10:31:52Z")),
            "change 12 (2026-12-12T10:31:52Z)"
        );
        assert_eq!(describe(Some(12), None), "change 12");
        assert_eq!(describe(Some(12), Some("")), "change 12");
        assert_eq!(describe(None, None), "(unknown)");
        assert_eq!(describe(None, Some("2026-12-12T10:31:52Z")), "(unknown)");
        assert!(line().starts_with("swl "));
    }

    #[test]
    fn change_number_reads_the_number_of_a_version_line() {
        assert_eq!(
            change_number("swl change 12 (2026-12-12T10:31:52Z)"),
            Some(12)
        );
        assert_eq!(change_number("swl change 3"), Some(3));
        assert_eq!(change_number("swl (unknown)"), None);
        assert_eq!(change_number("swl 2026-11-26 10:05 (abc1234)"), None);
        assert_eq!(change_number("swl change x (2026-12-12T10:31:52Z)"), None);
    }

    #[test]
    fn a_wrappers_swl_that_hangs_on_version_is_broken_after_the_timeout() {
        use std::{fs, os::unix::fs::PermissionsExt, time::Instant};

        let tmp = crate::tempdir::TempDir::new("swl-version-test").unwrap();
        let exe = tmp.path().join("swl");
        fs::write(&exe, "#!/bin/sh\nexec sleep 30\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let bin = tmp.path().join(WRAPPER_DIR);
        fs::create_dir_all(&bin).unwrap();
        fs::write(
            bin.join(Tool::Nix.name()),
            format!(
                "#!/bin/sh\nexec {} shim nix -- \"$@\"\n",
                crate::env::shell_quote(exe.as_os_str())
            ),
        )
        .unwrap();
        // A child that another test's thread forks while `exe` is open for
        // writing holds it until it execs: running `exe` meanwhile fails
        // with ETXTBSY, so try again for a while.
        let busy_until = Instant::now() + Duration::from_secs(5);
        let (started, wrapped) = loop {
            let started = Instant::now();
            let wrapped = wrapped_within(tmp.path(), Duration::from_millis(200));
            match &wrapped {
                Wrapped::Broken(why)
                    if why.contains("Text file busy") && Instant::now() < busy_until =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => break (started, wrapped),
            }
        };
        assert_eq!(
            wrapped,
            Wrapped::Broken(format!(
                "{} --version did not finish in 0.2s",
                exe.display()
            ))
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn status_compares_change_numbers_and_the_bigger_one_is_newer() {
        let running = "swl change 5 (2026-12-12T10:31:52Z)";
        let exe = Path::new("/bin/swl");
        let runs = |version: &str| Wrapped::Runs {
            exe: PathBuf::from("/s/swl"),
            version: version.into(),
        };
        // The same number is the same version, whatever the time says.
        assert_eq!(
            status_lines(running, exe, &runs("swl change 5 (2026-12-13T08:00:00Z)")).1,
            None
        );
        assert_eq!(
            status_lines(running, exe, &runs("swl change 4 (2026-12-20T08:00:00Z)")).1,
            Some(
                "warning: the wrappers exec swl change 4 (2026-12-20T08:00:00Z), not the running \
                 swl change 5 (2026-12-12T10:31:52Z); rerun swl env"
                    .to_string()
            )
        );
        assert_eq!(
            status_lines(running, exe, &runs("swl change 6 (2026-12-01T08:00:00Z)")).1,
            Some(
                "warning: the wrappers exec swl change 6 (2026-12-01T08:00:00Z), newer than the \
                 running swl change 5 (2026-12-12T10:31:52Z); run swl env with that swl, not this one"
                    .to_string()
            )
        );
        // An swl from before change numbers is another version.
        assert_eq!(
            status_lines(running, exe, &runs("swl 2026-11-26 10:05 (abc1234)")).1,
            Some(
                "warning: the wrappers exec swl 2026-11-26 10:05 (abc1234), not the running \
                 swl change 5 (2026-12-12T10:31:52Z); rerun swl env"
                    .to_string()
            )
        );
    }

    #[test]
    fn status_warns_only_when_the_wrappers_swl_differs_or_does_not_run() {
        let running = "swl change 5 (2026-12-12T10:31:52Z)";
        let exe = Path::new("/bin/swl");
        let runs = |version: &str| Wrapped::Runs {
            exe: PathBuf::from("/s/swl"),
            version: version.into(),
        };
        assert_eq!(
            status_lines(running, exe, &runs(running)),
            (
                vec![
                    "running swl: swl change 5 (2026-12-12T10:31:52Z) at /bin/swl".to_string(),
                    "wrappers' swl: swl change 5 (2026-12-12T10:31:52Z) at /s/swl".to_string(),
                ],
                None
            )
        );
        // Without a number on either side, the whole lines are compared.
        assert_eq!(
            status_lines("swl (unknown)", exe, &runs("swl (unknown)")).1,
            None
        );
        let (lines, warning) = status_lines(running, exe, &runs("swl (unknown)"));
        assert_eq!(lines[1], "wrappers' swl: swl (unknown) at /s/swl");
        assert_eq!(
            warning.as_deref(),
            Some(
                "warning: the wrappers exec swl (unknown), not the running swl change 5 (2026-12-12T10:31:52Z); rerun swl env"
            )
        );
        let (lines, warning) = status_lines(
            running,
            exe,
            &Wrapped::Missing(PathBuf::from("/w/.swl/bin/nix")),
        );
        assert_eq!(
            lines[1],
            "wrappers' swl: none yet (/w/.swl/bin/nix is missing; swl env writes it)"
        );
        assert_eq!(warning, None);
        let (lines, warning) = status_lines(running, exe, &Wrapped::Broken("gone".into()));
        assert_eq!(lines[1], "wrappers' swl: unknown (gone)");
        assert_eq!(
            warning.as_deref(),
            Some("warning: the wrappers' swl does not run (gone); rerun swl env")
        );
    }
}
