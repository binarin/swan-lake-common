//! The one formatter of the MR references that swl prints, `repo#N`, with
//! the URL of the MR's page ([`pr_url`]). With colour on stdout and stderr
//! (`--color always`, or `auto` on a terminal; see [`crate::style`]) a
//! reference is an OSC 8 hyperlink to the page, underlined so that it looks
//! like one, the URL not shown. Without,
//! no escape bytes: the plain URL is printed near the reference instead,
//! where its use says:
//!
//! - a listing line (`swl ls`'s MR lines, `swl status`'s `repo#N: open, …`
//!   detail lines) ends with it: [`MrRef::line_end`];
//! - a column or a next step (`next: merge repo#N`, `swl ls`'s workspace
//!   line) has none, the MR's own listing line having it: [`MrRef::link`];
//! - another message has ` (<url>)` after the first mention of each MR:
//!   [`MrRef::mention`], [`MrRef::link`] for the mentions after.
//!
//! Not for keys or comparisons, commit messages or MR texts: those spell
//! `repo#N` themselves.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::forge::pr_url;

/// Whether references are links: set once by [`set_links`], from the colour
/// of both streams; off until then (unit tests).
static LINKS: AtomicBool = AtomicBool::new(false);

/// References are OSC 8 links from now on, or plain with URLs near them.
pub fn set_links(on: bool) {
    LINKS.store(on, Ordering::Relaxed);
}

fn links() -> bool {
    LINKS.load(Ordering::Relaxed)
}

/// An MR of a repo, as swl prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MrRef {
    pub repo: String,
    pub number: u64,
}

impl MrRef {
    pub fn new(repo: impl Into<String>, number: u64) -> Self {
        Self {
            repo: repo.into(),
            number,
        }
    }

    /// The URL of the MR's page on the forge.
    pub fn url(&self) -> String {
        pr_url(&self.repo, self.number)
    }

    fn text(&self) -> String {
        format!("{}#{}", self.repo, self.number)
    }

    fn render_link(&self, links: bool) -> String {
        match links {
            // Underline on and off (SGR 4/24), not a full reset, so that the
            // style of the message around the link stays.
            true => format!(
                "\x1b]8;;{}\x1b\\\x1b[4m{}\x1b[24m\x1b]8;;\x1b\\",
                self.url(),
                self.text()
            ),
            false => self.text(),
        }
    }

    fn render_mention(&self, links: bool) -> String {
        match links {
            true => self.render_link(true),
            false => format!("{} ({})", self.text(), self.url()),
        }
    }

    fn render_line_end(&self, links: bool) -> String {
        match links {
            true => String::new(),
            false => format!("  {}", self.url()),
        }
    }

    /// `repo#N`, a link to the MR with colour: in a column or a next step,
    /// and for a mention after the first in a message.
    pub fn link(&self) -> String {
        self.render_link(links())
    }

    /// The first mention of the MR in a message: the link with colour, else
    /// `repo#N (<url>)`.
    pub fn mention(&self) -> String {
        self.render_mention(links())
    }

    /// The end of a listing line about the MR: `  <url>` without colour,
    /// nothing with (its reference is the link).
    pub fn line_end(&self) -> String {
        self.render_line_end(links())
    }

    /// `msg`, made of texts that say [`MrRef::link`] (a row's stage and
    /// next step), with its first mention of the MR as [`MrRef::mention`];
    /// as it is when that mention has its URL already.
    pub fn mention_in(&self, msg: &str) -> String {
        self.render_mention_in(links(), msg)
    }

    fn render_mention_in(&self, links: bool, msg: &str) -> String {
        let link = self.render_link(links);
        let mut from = 0;
        while let Some(i) = msg[from..].find(&link).map(|i| i + from) {
            let end = i + link.len();
            // `repo#1` is neither the start of `repo#12` nor the end of
            // `other-repo#1`.
            if msg[end..].starts_with(|c: char| c.is_ascii_digit())
                || msg[..i].ends_with(|c: char| c.is_ascii_alphanumeric() || "-_.".contains(c))
            {
                from = end;
                continue;
            }
            let mention = self.render_mention(links);
            if msg[i..].starts_with(&mention) {
                return msg.to_string();
            }
            return format!("{}{mention}{}", &msg[..i], &msg[end..]);
        }
        msg.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::width;

    #[test]
    fn with_colour_a_reference_is_an_osc_8_link_to_its_page() {
        let mr = MrRef::new("swan-lake", 31);
        let url = mr.url();
        assert!(url.ends_with("/binarin/swan-lake/pulls/31"), "{url}");
        let link = format!("\x1b]8;;{url}\x1b\\\x1b[4mswan-lake#31\x1b[24m\x1b]8;;\x1b\\");
        assert_eq!(mr.render_link(true), link);
        assert_eq!(mr.render_mention(true), link);
        assert_eq!(mr.render_line_end(true), "");
        assert_eq!(
            mr.render_mention_in(true, &format!("merge {link}")),
            format!("merge {link}")
        );
        // Columns are as wide as the visible text, and a stream without
        // colour would strip the link to it.
        assert_eq!(width(&link), width("swan-lake#31"));
        assert_eq!(
            anstream::adapter::strip_str(&format!("x {link} y")).to_string(),
            "x swan-lake#31 y"
        );
    }

    #[test]
    fn without_colour_a_reference_is_plain_with_the_url_near_it() {
        let mr = MrRef::new("swan-lake", 31);
        let url = mr.url();
        assert_eq!(mr.render_link(false), "swan-lake#31");
        assert_eq!(mr.render_mention(false), format!("swan-lake#31 ({url})"));
        assert_eq!(mr.render_line_end(false), format!("  {url}"));
        assert_eq!(
            mr.render_mention_in(
                false,
                "swan-lake#310, old-swan-lake#31, then merge swan-lake#31; swan-lake#31"
            ),
            format!(
                "swan-lake#310, old-swan-lake#31, then merge swan-lake#31 ({url}); swan-lake#31"
            )
        );
        assert_eq!(mr.render_mention_in(false, "nothing"), "nothing");
        let mentioned = format!("close swan-lake#31 ({url}) on the forge");
        assert_eq!(mr.render_mention_in(false, &mentioned), mentioned);
        for s in [
            mr.render_link(false),
            mr.render_mention(false),
            mr.render_line_end(false),
        ] {
            assert!(!s.contains('\x1b'), "{s:?}");
        }
    }
}
