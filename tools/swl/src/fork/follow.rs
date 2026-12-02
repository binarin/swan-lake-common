//! What a fork branch follows upstream ([`Follow`]), the rule of `swl fork
//! set --auto` ([`by_name`]), and the head of it ([`upstream_head`]).

use std::cmp::Ordering;

use super::{CURRENT, NEXT};
use crate::ancestry;

/// What a fork branch follows upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Follow {
    /// The upstream's default branch (its `HEAD`).
    DefaultBranch,
    Branch(String),
    /// A branch, else a tag, of this name.
    Ref(String),
    /// The highest tag matching the glob, by [`version_cmp`].
    Tag(String),
}

/// The rule of `--auto`: `swan-lake-current/<X>` and `swan-lake-next/<X>`
/// follow upstream `<X>`, a bare `swan-lake-current` (or `swan-lake-next`)
/// upstream's default branch. `None` for other branches.
pub(super) fn by_name(branch: &str) -> Option<Follow> {
    if branch == CURRENT || branch == NEXT {
        return Some(Follow::DefaultBranch);
    }
    [CURRENT, NEXT]
        .iter()
        .find_map(|p| branch.strip_prefix(p)?.strip_prefix('/'))
        .filter(|x| !x.is_empty())
        .map(|x| Follow::Branch(x.to_string()))
}

/// The sha that `refs` (from [`ancestry::remote_refs`]) give `name`, a tag
/// peeled to its commit.
pub(super) fn ref_sha(refs: &[(String, String)], name: &str) -> Option<String> {
    let peeled = format!("{name}^{{}}");
    refs.iter()
        .find(|(_, n)| *n == peeled)
        .or_else(|| refs.iter().find(|(_, n)| n == name))
        .map(|(sha, _)| sha.clone())
}

/// The head of what `follow` names in the repo at `url`, and its name for
/// messages.
pub(super) fn upstream_head(url: &str, follow: &Follow) -> Result<(String, String), String> {
    match follow {
        Follow::DefaultBranch => {
            ancestry::remote_head(url, "HEAD").map(|sha| (sha, "default branch".into()))
        }
        Follow::Branch(b) => {
            let refname = format!("refs/heads/{b}");
            let refs = ancestry::remote_refs(url, &[&refname])?;
            ref_sha(&refs, &refname)
                .map(|sha| (sha, b.clone()))
                .ok_or_else(|| format!("no branch {b} in {url}"))
        }
        Follow::Ref(r) => {
            let (branch, tag) = (format!("refs/heads/{r}"), format!("refs/tags/{r}"));
            let peeled = format!("{tag}^{{}}");
            let refs = ancestry::remote_refs(url, &[&branch, &tag, &peeled])?;
            if let Some(sha) = ref_sha(&refs, &branch) {
                return Ok((sha, r.clone()));
            }
            ref_sha(&refs, &tag)
                .map(|sha| (sha, format!("tag {r}")))
                .ok_or_else(|| format!("no branch or tag {r} in {url}"))
        }
        Follow::Tag(glob) => {
            let refs = ancestry::remote_refs(url, &["refs/tags/*"])?;
            let highest = refs
                .iter()
                .filter_map(|(_, n)| n.strip_prefix("refs/tags/"))
                .filter(|n| !n.ends_with("^{}") && glob_match(glob.as_bytes(), n.as_bytes()))
                .max_by(|a, b| version_cmp(a, b));
            let Some(tag) = highest else {
                return Err(format!("no tag matching {glob} in {url}"));
            };
            ref_sha(&refs, &format!("refs/tags/{tag}"))
                .map(|sha| (sha, format!("tag {tag}")))
                .ok_or_else(|| format!("no tag {tag} in {url}"))
        }
    }
}

/// Whether `s` matches the glob `pat`: `*` any run of characters, `?` one,
/// anything else itself.
pub(super) fn glob_match(pat: &[u8], s: &[u8]) -> bool {
    match (pat.first(), s.first()) {
        (None, None) => true,
        (Some(b'*'), _) => glob_match(&pat[1..], s) || (!s.is_empty() && glob_match(pat, &s[1..])),
        (Some(b'?'), Some(_)) => glob_match(&pat[1..], &s[1..]),
        (Some(p), Some(c)) if p == c => glob_match(&pat[1..], &s[1..]),
        _ => false,
    }
}

/// Pre-release suffixes, lowest first: a name that extends another with one
/// of them (or any run starting with `-`) sorts before it.
const PRE_RELEASES: [&str; 4] = ["-pre", "-alpha", "-beta", "-rc"];

/// Version order: runs of digits compare as numbers, pre-release suffixes
/// ([`PRE_RELEASES`]) by rank, other runs by bytes; a name that extends
/// another sorts after it, but for an extension that starts with `-` (a
/// pre-release), which sorts before it: `26.11-pre`, `26.11-beta`, `26.11`,
/// `26.11.1`, as `git tag --sort=version:refname` sorts them with
/// `versionsort.suffix=-pre,-alpha,-beta,-rc`.
pub(super) fn version_cmp(a: &str, b: &str) -> Ordering {
    fn runs(s: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let mut start = 0;
        let bytes = s.as_bytes();
        for i in 1..=bytes.len() {
            if i == bytes.len() || bytes[i].is_ascii_digit() != bytes[i - 1].is_ascii_digit() {
                out.push(&s[start..i]);
                start = i;
            }
        }
        out
    }
    let rank = |r: &str| PRE_RELEASES.iter().position(|p| *p == r);
    let (ra, rb) = (runs(a), runs(b));
    for (x, y) in ra.iter().zip(&rb) {
        let digits = |r: &str| r.bytes().all(|c| c.is_ascii_digit());
        let ord = if digits(x) && digits(y) {
            let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
            x.len().cmp(&y.len()).then_with(|| x.cmp(y))
        } else if let (Some(rx), Some(ry)) = (rank(x), rank(y)) {
            rx.cmp(&ry)
        } else {
            x.cmp(y)
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    match ra.len().cmp(&rb.len()) {
        Ordering::Less if rb[ra.len()].starts_with('-') => Ordering::Greater,
        Ordering::Greater if ra[rb.len()].starts_with('-') => Ordering::Less,
        o => o,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branches_follow_upstream_by_name() {
        assert_eq!(by_name("swan-lake-current"), Some(Follow::DefaultBranch));
        assert_eq!(by_name("swan-lake-next"), Some(Follow::DefaultBranch));
        assert_eq!(
            by_name("swan-lake-current/nixos-26.05"),
            Some(Follow::Branch("nixos-26.05".into()))
        );
        assert_eq!(
            by_name("swan-lake-next/release-26.11"),
            Some(Follow::Branch("release-26.11".into()))
        );
        assert_eq!(by_name("swan-lake-current/"), None);
        assert_eq!(by_name("swan-lake-current-nixpkgs-unstable"), None);
        assert_eq!(by_name("master"), None);
    }

    fn highest<'a>(tags: &[&'a str], glob: &str) -> &'a str {
        tags.iter()
            .copied()
            .filter(|t| glob_match(glob.as_bytes(), t.as_bytes()))
            .max_by(|a, b| version_cmp(a, b))
            .unwrap()
    }

    #[test]
    fn version_sort_and_globs() {
        let mut tags = vec![
            "26.11-beta",
            "26.5",
            "26.11",
            "26.05",
            "9.1",
            "26.11.1",
            "26.11-pre",
            "26.11-rc1",
            "26.11-rc2",
            "26.11-alpha",
        ];
        tags.sort_by(|a, b| version_cmp(a, b));
        assert_eq!(
            tags,
            [
                "9.1",
                "26.5",
                "26.05",
                "26.11-pre",
                "26.11-alpha",
                "26.11-beta",
                "26.11-rc1",
                "26.11-rc2",
                "26.11",
                "26.11.1",
            ]
        );
        // NixOS/nixpkgs' tags: the release once there is one, else the
        // latest pre-release.
        let nixpkgs = [
            "26.05-pre",
            "26.05-beta",
            "26.05",
            "26.11-pre",
            "26.11-beta",
        ];
        assert_eq!(highest(&nixpkgs, "26.05*"), "26.05");
        assert_eq!(highest(&nixpkgs, "26.11*"), "26.11-beta");
        // Unknown suffixes compare by bytes, below the bare name.
        assert_eq!(version_cmp("1.0-x", "1.0"), Ordering::Less);
        assert_eq!(version_cmp("1.0-a", "1.0-b"), Ordering::Less);
        assert!(glob_match(b"26.11*", b"26.11-beta"));
        assert!(glob_match(b"26.?1", b"26.11"));
        assert!(glob_match(b"*", b""));
        assert!(!glob_match(b"26.11*", b"26.05"));
        assert!(!glob_match(b"v?", b"v10"));
    }
}
