//! The one formatter of the workspaces that swl names in its output. With
//! links on (colour on stdout and stderr, as for MR references; see
//! [`crate::mr_ref::set_links`]) the text that names a workspace (its name,
//! or its path) is an OSC 8 hyperlink to the workspace's root,
//! `file://<host><path>#cd`, followed by ` [tab]`, a link to the same with
//! `#tab` instead: a terminal that handles them (herdr-app's swl-links mod,
//! which documents the contract) changes the clicked shell into the
//! workspace, or opens a new tab there. `<host>` is this machine's hostname
//! as `uname -n` prints it, so that a terminal on another machine knows where
//! the workspace is; `<path>` is the absolute root, percent-encoded. Without
//! links, the text alone.
//!
//! For a workspace named as the subject of a message, not in a command to
//! run (`swl env --workspace <path>`: ` [tab]` would break a copied
//! command), nor for one already removed.

use std::{
    fmt::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use crate::{mr_ref::links, style::hyperlink};

/// What follows the linked text: the link that opens a new tab.
const TAB: &str = "[tab]";

/// This machine's hostname, from the kernel (what `uname -n` prints); empty
/// when it cannot be read, which makes the URIs `file:///<path>`, of the
/// machine that opens them.
static HOSTNAME: LazyLock<String> = LazyLock::new(|| {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_string())
        .unwrap_or_default()
});

/// The workspace's name: the last component of its root.
pub(crate) fn name_of(root: &Path) -> String {
    root.file_name().map_or_else(
        || root.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The workspace at `root` by its name, linked when links are on.
pub fn name(root: &Path) -> String {
    render(links(), root, &name_of(root))
}

/// The workspace at `root` by its path, linked when links are on.
pub fn path(root: &Path) -> String {
    render(links(), root, &root.display().to_string())
}

/// `text`, naming the workspace at `root`: with `links`, the cd link and the
/// `[tab]` link after it; without, `text`.
pub(crate) fn render(links: bool, root: &Path, text: &str) -> String {
    match links {
        true => linked(&HOSTNAME, root, text),
        false => text.to_string(),
    }
}

fn linked(host: &str, root: &Path, text: &str) -> String {
    let uri = uri(host, root);
    format!(
        "{} {}",
        hyperlink(&format!("{uri}#cd"), text),
        hyperlink(&format!("{uri}#tab"), TAB)
    )
}

/// `file://<host><root>`, the root made absolute (not canonical), both
/// percent-encoded.
fn uri(host: &str, root: &Path) -> String {
    let root = std::path::absolute(root).unwrap_or_else(|_| PathBuf::from(root));
    format!(
        "file://{}{}",
        percent_encode(host.as_bytes(), false),
        percent_encode(root.as_os_str().as_bytes(), true)
    )
}

/// `bytes` with each but the unreserved characters of RFC 3986 (and `/`,
/// with `slash`) as `%XX`.
fn percent_encode(bytes: &[u8], slash: bool) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || (slash && b == b'/') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::width;

    #[test]
    fn with_links_a_workspace_is_a_cd_link_and_a_tab_link_to_its_root() {
        let root = Path::new("/home/u/workspaces/SL-1-x");
        let uri = "file://host/home/u/workspaces/SL-1-x";
        let shown = linked("host", root, "SL-1-x");
        assert_eq!(
            shown,
            format!(
                "\x1b]8;;{uri}#cd\x1b\\\x1b[4mSL-1-x\x1b[24m\x1b]8;;\x1b\\ \
                 \x1b]8;;{uri}#tab\x1b\\\x1b[4m[tab]\x1b[24m\x1b]8;;\x1b\\"
            )
        );
        // Columns count what is shown, and a stream without colour would
        // strip the links to it.
        assert_eq!(width(&shown), width("SL-1-x [tab]"));
        assert_eq!(
            anstream::adapter::strip_str(&shown).to_string(),
            "SL-1-x [tab]"
        );
        // This machine's hostname, read once.
        assert_eq!(
            render(true, root, "SL-1-x"),
            linked(&HOSTNAME, root, "SL-1-x")
        );
        assert!(!HOSTNAME.contains(char::is_whitespace), "{:?}", *HOSTNAME);
    }

    #[test]
    fn the_uri_is_percent_encoded() {
        assert_eq!(
            uri("host", Path::new("/w s/50%/ü#é?a~b_c-d.e")),
            "file://host/w%20s/50%25/%C3%BC%23%C3%A9%3Fa~b_c-d.e"
        );
        assert_eq!(uri("", Path::new("/w")), "file:///w");
        assert_eq!(uri("a b", Path::new("/w")), "file://a%20b/w");
        // A relative root is made absolute.
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(uri("h", Path::new("rel")), uri("h", &cwd.join("rel")));
    }

    #[test]
    fn without_links_a_workspace_is_its_plain_text() {
        let root = Path::new("/home/u/workspaces/SL-1-x");
        assert_eq!(render(false, root, "SL-1-x"), "SL-1-x");
        assert_eq!(
            render(false, root, "/home/u/workspaces/SL-1-x"),
            "/home/u/workspaces/SL-1-x"
        );
        // Links are off until swl sets them from the colour of its streams.
        assert_eq!(name(root), "SL-1-x");
        assert_eq!(path(root), "/home/u/workspaces/SL-1-x");
    }
}
