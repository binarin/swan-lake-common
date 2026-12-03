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

    /// The size limits of the bundled documents, in bytes: the overview is
    /// what every agent reads first.
    const OVERVIEW_MAX: usize = 3584;
    const TOPIC_MAX: usize = 5120;

    /// Every `swl agent-hooks show-document NAME` mentioned in `text`.
    fn references(text: &str) -> Vec<&str> {
        let mut out = Vec::new();
        // A command may be wrapped across a line break inside backquotes.
        let flat: Vec<&str> = text.split_whitespace().collect();
        let words: Vec<&str> = SHOW.split(' ').collect();
        for w in flat.windows(words.len() + 1) {
            let head: Vec<&str> = w[..words.len()]
                .iter()
                .map(|s| s.trim_start_matches('`'))
                .collect();
            if head == words {
                out.push(w[words.len()].trim_end_matches(['`', '.', ',', ':', ';', ')', '|']));
            }
        }
        out
    }

    #[test]
    fn documents_stay_within_their_size_limits() {
        for (name, text) in DOCUMENTS {
            let max = if *name == "overview" {
                OVERVIEW_MAX
            } else {
                TOPIC_MAX
            };
            assert!(
                text.len() <= max,
                "{name} is {} bytes, over {max}",
                text.len()
            );
        }
    }

    #[test]
    fn references_resolve_and_the_overview_routes_to_every_topic() {
        for (name, text) in DOCUMENTS {
            for r in references(text) {
                assert!(document(r).is_some(), "{name} refers to unknown {r:?}");
            }
        }
        let mut listed: Vec<&str> = references(document("overview").unwrap())
            .into_iter()
            .filter(|r| *r != "overview")
            .collect();
        listed.sort();
        listed.dedup();
        assert_eq!(listed, topics().collect::<Vec<_>>());
    }

    #[test]
    fn documents_hold_no_paths_readme_or_file_links() {
        for (name, text) in DOCUMENTS {
            for bad in ["/home/", "/nix/store", "~/", ".md", "README"] {
                assert!(!text.contains(bad), "{name} contains {bad:?}");
            }
            let mut rest = *text;
            while let Some(i) = rest.find("](") {
                rest = &rest[i + 2..];
                assert!(
                    rest.starts_with('#') || rest.starts_with("http"),
                    "{name} links to a file: {}",
                    &rest[..rest.len().min(40)]
                );
            }
        }
    }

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
