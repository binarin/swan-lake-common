//! `swl agent-hooks`: the bundled agent documents and the AGENTS.md
//! paragraph, served without a config, a workspace or any write.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// A new empty directory for one test, as the current directory, HOME and
/// config home of the runs.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("swl-agent-hooks-{name}-{}", std::process::id()));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// `swl <args>` in `dir`, with no usable config: `SWL_CONFIG` names a file
/// that does not exist.
fn swl(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_swl"))
        .current_dir(dir)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("SWL_CONFIG", dir.join("no-such-repos.toml"))
        .env("NO_COLOR", "1")
        .env_remove("SWL_GITHUB_TOKEN")
        .args(args)
        .output()
        .unwrap()
}

fn text(o: &Output) -> (String, String) {
    (
        String::from_utf8(o.stdout.clone()).unwrap(),
        String::from_utf8(o.stderr.clone()).unwrap(),
    )
}

#[test]
fn show_document_prints_the_bundled_overview_without_a_config() {
    let dir = scratch("show");
    let o = swl(&dir, &["agent-hooks", "show-document", "overview"]);
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(out.starts_with("# swl for agents\n"), "{out}");
    assert!(
        out.contains("swl agent-hooks show-document workspace"),
        "{out}"
    );
    assert!(err.is_empty(), "{err}");
    let o = swl(&dir, &["agent-hooks", "show-document", "workspace"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(text(&o).0.starts_with("# Workspaces\n"));
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "it wrote nothing");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_unknown_topic_fails_listing_the_topics() {
    let dir = scratch("unknown");
    for name in ["nope", "overview.md", "../README.md", "/etc/passwd"] {
        let o = swl(&dir, &["agent-hooks", "show-document", name]);
        let (out, err) = text(&o);
        assert_eq!(o.status.code(), Some(2), "{name}: {err}");
        assert!(out.is_empty(), "{name}: {out}");
        assert!(err.starts_with("swl: no agent document named"), "{err}");
        assert!(
            err.contains("`swl agent-hooks show-document overview`"),
            "{err}"
        );
        for topic in ["workspace", "start", "publish", "status", "experiment"] {
            assert!(
                err.contains(&format!("\n  swl agent-hooks show-document {topic}\n")),
                "{topic} missing in {err}"
            );
        }
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn init_prints_the_agents_paragraph_and_writes_nothing() {
    let dir = scratch("init");
    let o = swl(&dir, &["agent-hooks", "init"]);
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(err.is_empty(), "{err}");
    assert!(
        out.contains("`swl agent-hooks show-document overview` and follow it"),
        "{out}"
    );
    assert!(!out.contains("# swl for agents"), "not the overview itself");
    assert!(!out.contains('/'), "no paths: {out}");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "it wrote nothing");
    fs::remove_dir_all(&dir).unwrap();
}
