//! Checks of the bundled agent documents' text rather than of swl's code:
//! tests.swl-lint runs them (`cargo test --test agent_documents`), so that
//! a document over its cap fails early, but never the build of swl.
//! `DOCUMENTS` is the table that build.rs generates for every target of the
//! package, so they see the bundle itself.

include!(concat!(env!("OUT_DIR"), "/agent_hooks.rs"));

/// The command an agent runs to read a bundled document.
const SHOW: &str = "swl agent-hooks show-document";

/// The size limits of the bundled documents, in bytes: the overview is
/// what every agent reads first.
const OVERVIEW_MAX: usize = 3584;
const TOPIC_MAX: usize = 5120;

fn document(name: &str) -> Option<&'static str> {
    DOCUMENTS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, text)| *text)
}

/// Every document name but `overview`, sorted.
fn topics() -> Vec<&'static str> {
    DOCUMENTS
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| *n != "overview")
        .collect()
}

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
    assert_eq!(listed, topics());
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
