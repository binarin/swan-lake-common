//! What the package tells the binary at runtime. `packages.swl` in
//! modules/swl.nix is a wrapper around the binary (`swl-unwrapped`) that
//! sets `SWL_CHANGE_NUMBER` and `SWL_CHANGE_TIMESTAMP`, swl's change number
//! and its time (`YYYY-MM-DDTHH:MM:SSZ`) from tools/swl/version.nix, for
//! `swl --version`, and `SWL_SELF`, the wrapper's own path, for what `swl
//! env` pins. Without the wrapper (a cargo build) they are unset.

use std::{path::PathBuf, sync::OnceLock};

pub const CHANGE_NUMBER_ENV: &str = "SWL_CHANGE_NUMBER";
pub const CHANGE_TIMESTAMP_ENV: &str = "SWL_CHANGE_TIMESTAMP";
pub const SELF_ENV: &str = "SWL_SELF";

#[derive(Debug, Default)]
pub struct PackageEnv {
    /// Unset also when the variable is not a number.
    pub change_number: Option<u64>,
    pub change_timestamp: Option<String>,
    pub self_path: Option<PathBuf>,
}

static PACKAGE_ENV: OnceLock<PackageEnv> = OnceLock::new();

fn non_empty(var: &str) -> Option<String> {
    std::env::var(var).ok().filter(|v| !v.is_empty())
}

/// The variables as the process got them; empty ones count as unset.
pub fn get() -> &'static PackageEnv {
    PACKAGE_ENV.get_or_init(|| PackageEnv {
        change_number: non_empty(CHANGE_NUMBER_ENV).and_then(|n| n.parse().ok()),
        change_timestamp: non_empty(CHANGE_TIMESTAMP_ENV),
        self_path: non_empty(SELF_ENV).map(PathBuf::from),
    })
}

/// Reads the variables, then removes them from the environment, so that
/// what swl runs (nix, a dev shell, another swl in it) does not inherit the
/// version and the path of this one.
///
/// # Safety
///
/// No other thread may be running: call it first in `main`.
pub unsafe fn take() {
    get();
    for var in [CHANGE_NUMBER_ENV, CHANGE_TIMESTAMP_ENV, SELF_ENV] {
        // SAFETY: the caller guarantees a single thread.
        unsafe { std::env::remove_var(var) };
    }
}
