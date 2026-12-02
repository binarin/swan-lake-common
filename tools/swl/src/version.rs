//! `swl --version`, and the version of the swl the workspace's wrappers
//! exec, for `swl status`.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
    time::Duration,
};

use crate::{env::wrapper_target, shim::Tool, workspace::WRAPPER_DIR};

/// What `swl --version` prints after `swl `: the commit time (UTC, to the
/// minute) and short rev of common that the package's wrapper sets at
/// runtime (`SWL_COMMIT_DATE`, `SWL_COMMIT`): `2026-11-26 10:05 (abc1234)`.
pub static VERSION: LazyLock<String> = LazyLock::new(|| {
    let package = crate::package::get();
    describe(package.commit.as_deref(), package.commit_date.as_deref())
});

/// `<date> (<commit>)`, or `(<commit>)` without a date; without a commit (a
/// cargo build, run without the package's wrapper) it is `(unknown)`.
fn describe(commit: Option<&str>, date: Option<&str>) -> String {
    match (
        commit.filter(|c| !c.is_empty()),
        date.filter(|d| !d.is_empty()),
    ) {
        (Some(commit), Some(date)) => format!("{date} ({commit})"),
        (Some(commit), None) => format!("({commit})"),
        (None, _) => "(unknown)".to_string(),
    }
}

/// The `swl --version` line of the running swl.
pub fn line() -> String {
    format!("swl {}", *VERSION)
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
/// the wrappers' swl differs or does not run.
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
            (version != running).then(|| {
                format!(
                    "warning: the wrappers exec {version}, not the running {running}; rerun swl env"
                )
            })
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
    fn describe_names_the_commit_time_and_rev_when_the_build_has_them() {
        assert_eq!(
            describe(Some("abc1234"), Some("2026-11-26 10:05")),
            "2026-11-26 10:05 (abc1234)"
        );
        assert_eq!(
            describe(Some("abc1234-dirty"), Some("2026-11-26 10:05")),
            "2026-11-26 10:05 (abc1234-dirty)"
        );
        assert_eq!(describe(Some("abc1234"), None), "(abc1234)");
        assert_eq!(describe(None, None), "(unknown)");
        assert_eq!(describe(Some(""), Some("")), "(unknown)");
        assert_eq!(describe(None, Some("2026-11-26 10:05")), "(unknown)");
        assert!(line().starts_with("swl "));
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
        let started = Instant::now();
        assert_eq!(
            wrapped_within(tmp.path(), Duration::from_millis(200)),
            Wrapped::Broken(format!(
                "{} --version did not finish in 0.2s",
                exe.display()
            ))
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn status_warns_only_when_the_wrappers_swl_differs_or_does_not_run() {
        let running = "swl 2026-11-26 10:05 (abc1234)";
        let exe = Path::new("/bin/swl");
        let runs = |version: &str| Wrapped::Runs {
            exe: PathBuf::from("/s/swl"),
            version: version.into(),
        };
        assert_eq!(
            status_lines(running, exe, &runs(running)),
            (
                vec![
                    "running swl: swl 2026-11-26 10:05 (abc1234) at /bin/swl".to_string(),
                    "wrappers' swl: swl 2026-11-26 10:05 (abc1234) at /s/swl".to_string(),
                ],
                None
            )
        );
        let (lines, warning) = status_lines(running, exe, &runs("swl 2026-11-20 08:00 (0123abc)"));
        assert_eq!(
            lines[1],
            "wrappers' swl: swl 2026-11-20 08:00 (0123abc) at /s/swl"
        );
        assert_eq!(
            warning.as_deref(),
            Some(
                "warning: the wrappers exec swl 2026-11-20 08:00 (0123abc), not the running swl 2026-11-26 10:05 (abc1234); rerun swl env"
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
