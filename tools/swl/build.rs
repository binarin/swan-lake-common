//! Bundles `docs/agent-hooks/` into the executable as a table of document
//! names and texts, so that `swl agent-hooks show-document` needs no files
//! at run time and always matches the swl that runs. A document's name is
//! its file name without `.md`; the directory is flat, and `overview.md`
//! must be there.

use std::fs;
use std::path::{Path, PathBuf};

const SOURCE: &str = "docs/agent-hooks";

fn main() {
    println!("cargo::rerun-if-changed={SOURCE}");
    let root = Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join(SOURCE);
    let mut docs: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(&root).unwrap_or_else(|e| panic!("{}: {e}", root.display())) {
        let entry = entry.unwrap();
        let path = entry.path();
        let file = entry.file_name().into_string().expect("UTF-8 file name");
        // Dotfiles are an editor's (Emacs's `.#overview.md` lock), not documents.
        if file.starts_with('.') {
            continue;
        }
        assert!(
            entry.file_type().unwrap().is_file(),
            "unexpected entry {}",
            path.display()
        );
        let name = file
            .strip_suffix(".md")
            .unwrap_or_else(|| panic!("{} is not a .md file", path.display()));
        docs.push((name.to_string(), path));
    }
    docs.sort();
    assert!(
        docs.iter().any(|(n, _)| n == "overview"),
        "{SOURCE}/overview.md is missing"
    );
    let mut out = String::from("pub static DOCUMENTS: &[(&str, &str)] = &[\n");
    for (name, path) in &docs {
        let path = path.to_str().expect("UTF-8 source path");
        out.push_str(&format!("    ({name:?}, include_str!({path:?})),\n"));
    }
    out.push_str("];\n");
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("agent_hooks.rs");
    fs::write(dest, out).unwrap();
}
