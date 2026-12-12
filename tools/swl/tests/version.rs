//! `swl --version`: one line, swl's change number and time that the
//! package's wrapper sets at runtime.

use std::process::Command;

fn version(env: &[(&str, &str)]) -> String {
    let mut c = Command::new(env!("CARGO_BIN_EXE_swl"));
    for var in [
        "SWL_CHANGE_NUMBER",
        "SWL_CHANGE_TIMESTAMP",
        "SWL_SELF",
        "SWL_GITHUB_TOKEN",
    ] {
        c.env_remove(var);
    }
    let out = c
        .envs(env.iter().copied())
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn version_is_one_line_with_the_change_number_and_time_from_the_environment() {
    assert_eq!(
        version(&[
            ("SWL_CHANGE_NUMBER", "12"),
            ("SWL_CHANGE_TIMESTAMP", "2026-12-12T10:31:52Z")
        ]),
        "swl change 12 (2026-12-12T10:31:52Z)\n"
    );
    assert_eq!(
        version(&[("SWL_CHANGE_NUMBER", "12"), ("SWL_CHANGE_TIMESTAMP", "")]),
        "swl change 12\n"
    );
    assert_eq!(
        version(&[
            ("SWL_CHANGE_NUMBER", ""),
            ("SWL_CHANGE_TIMESTAMP", "2026-12-12T10:31:52Z")
        ]),
        "swl (unknown)\n"
    );
    assert_eq!(
        version(&[("SWL_CHANGE_NUMBER", "twelve")]),
        "swl (unknown)\n"
    );
    assert_eq!(version(&[]), "swl (unknown)\n");
}
