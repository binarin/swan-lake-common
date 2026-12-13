//! `swl agent-hooks`: agent instructions bundled with the executable, served
//! by topic name. The table is generated from `docs/agent-hooks/` by
//! `build.rs`; lookups never touch the filesystem, so a name cannot reach
//! anything outside it, and the text always matches the swl that runs.

use anyhow::{Result, anyhow};

include!(concat!(env!("OUT_DIR"), "/agent_hooks.rs"));

/// The command an agent runs to read a bundled document.
pub const SHOW: &str = "swl agent-hooks show-document";

/// The text of the document `name`, if the bundle has one.
pub fn document(name: &str) -> Option<&'static str> {
    DOCUMENTS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, text)| *text)
}

/// Every document name but `overview`, sorted.
pub fn topics() -> impl Iterator<Item = &'static str> {
    DOCUMENTS
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| *n != "overview")
}

/// The document `name`, or an error that lists the documents there are.
pub fn show(name: &str) -> Result<&'static str> {
    document(name).ok_or_else(|| {
        let mut message =
            format!("no agent document named {name:?}; start with `{SHOW} overview`, or a topic:");
        for topic in topics() {
            message.push_str(&format!("\n  {SHOW} {topic}"));
        }
        anyhow!(message)
    })
}

/// What `swl agent-hooks init` prints: the paragraph to paste into a
/// project's agent instructions. It names the entry point and the hard
/// rules, nothing machine-local.
pub fn bootstrap() -> String {
    format!(
        "Before changing swan-lake, swan-lake-common or nixos-config, run\n\
         `{SHOW} overview` and follow it; planning and\n\
         ticket-only work does not need it. Never make worktrees by hand, edit\n\
         `flake.lock`, push master or `swan-lake-current`, or land, merge or promote.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_names_list_every_topic() {
        assert!(show("overview").unwrap().starts_with("# "));
        for name in ["nope", "overview.md", "../README", "/etc/passwd", ""] {
            let e = show(name).unwrap_err().to_string();
            assert!(e.contains(&format!("`{SHOW} overview`")), "{e}");
            for topic in topics() {
                assert!(e.contains(&format!("\n  {SHOW} {topic}")), "{e}");
            }
        }
    }

    #[test]
    fn bootstrap_names_the_entry_point_and_the_hard_rules_only() {
        let b = bootstrap();
        for needle in [
            "swan-lake, swan-lake-common or nixos-config",
            "`swl agent-hooks show-document overview` and follow it",
            "planning and\nticket-only work does not need it",
            "Never make worktrees by hand, edit\n`flake.lock`, push master or \
             `swan-lake-current`, or land, merge or promote.",
        ] {
            assert!(b.contains(needle), "{needle:?} missing in\n{b}");
        }
        assert!((3..=4).contains(&b.lines().count()), "{b}");
        assert!(b.lines().all(|l| l.len() <= 80), "{b}");
        // No path of any kind: nothing machine-local or checkout-bound.
        assert!(!b.contains('/') && !b.contains('~'), "{b}");
    }
}
