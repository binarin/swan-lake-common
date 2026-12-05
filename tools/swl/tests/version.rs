//! `swl --version`: one line, the commit time and rev of common that the
//! package's wrapper sets at runtime.

use std::process::Command;

fn version(env: &[(&str, &str)]) -> String {
    let mut c = Command::new(env!("CARGO_BIN_EXE_swl"));
    for var in [
        "SWL_COMMIT",
        "SWL_COMMIT_DATE",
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
fn version_is_one_line_with_the_commit_time_and_rev_from_the_environment() {
    assert_eq!(
        version(&[
            ("SWL_COMMIT", "abc1234"),
            ("SWL_COMMIT_DATE", "2026-11-26 10:05")
        ]),
        "swl 2026-11-26 10:05 (abc1234)\n"
    );
    assert_eq!(
        version(&[
            ("SWL_COMMIT", "abc1234-dirty"),
            ("SWL_COMMIT_DATE", "2026-11-26 10:05")
        ]),
        "swl 2026-11-26 10:05 (abc1234-dirty)\n"
    );
    assert_eq!(
        version(&[("SWL_COMMIT", "abc1234"), ("SWL_COMMIT_DATE", "")]),
        "swl (abc1234)\n"
    );
    assert_eq!(
        version(&[("SWL_COMMIT", ""), ("SWL_COMMIT_DATE", "2026-11-26 10:05")]),
        "swl (unknown)\n"
    );
    assert_eq!(version(&[]), "swl (unknown)\n");
}
