//! A consumer's experiment inputs of common (`common-next`,
//! `common-next-<label>`, [`is_next_name`]) against its other common
//! inputs (`common`): whether the locked experiment lacks commits of the
//! locked common, asked of a repository with common's history (its source,
//! or a worktree of it). `swl status` and `swl ls` say so.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::{
    check::node_names_repo,
    config::Config,
    consumers::COMMON_REPO,
    git::{git, git_ok, is_rev},
    lock_change::{resolve, root_inputs},
    pin_policy::is_next_name,
    ws_add::{Fetcher, base_remote},
};

/// How many of the commits that an experiment lacks are named.
const LACKS_SHOWN: usize = 3;

/// The root inputs of common that resolve to one lock node, and the rev it
/// locks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locked {
    /// The inputs' names, `, `-separated (`common-next, common-next-x` for
    /// one that follows the other).
    pub name: String,
    pub rev: String,
    key: String,
}

impl Locked {
    /// `<name> locked <short rev>`.
    fn describe(&self) -> String {
        format!("{} locked {}", self.name, short7(&self.rev))
    }
}

/// A root input of common in a consumer lock: one whose lock node (both
/// its `original` and its `locked` source) names the repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonRoot<'a> {
    /// The input's name (`common`, `common-next…`).
    pub name: String,
    /// The key of the lock node it resolves to, through `follows`.
    pub key: String,
    pub node: &'a Value,
    /// It follows another input (`["common-next"]`) instead of naming a
    /// node of its own.
    pub follows: bool,
}

impl<'a> CommonRoot<'a> {
    /// The full rev its node locks; `None` without one.
    pub fn rev(&self) -> Option<&'a str> {
        self.node
            .pointer("/locked/rev")
            .and_then(Value::as_str)
            .filter(|r| is_rev(r))
    }
}

/// The root inputs of `lock` that are common (`common`, `common-next…`), in
/// the lock's order; an input that follows one does too. Empty for a lock
/// without root inputs; an input whose `follows` does not resolve is left
/// out.
pub fn common_roots<'a>(config: &Config, lock: &'a Value) -> Vec<CommonRoot<'a>> {
    let Ok(inputs) = root_inputs(lock) else {
        return Vec::new();
    };
    inputs
        .into_iter()
        .filter_map(|(name, edge)| {
            let key = resolve(lock, &edge).ok()?;
            let node = &lock["nodes"][key.as_str()];
            node_names_repo(config, node, COMMON_REPO).then(|| CommonRoot {
                name,
                key,
                node,
                follows: !edge.is_string(),
            })
        })
        .collect()
}

/// A consumer lock's root inputs of common ([`common_roots`]) with a full
/// locked rev: the experiment inputs and the others, one entry per lock
/// node.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CommonLocks {
    pub common: Vec<Locked>,
    pub next: Vec<Locked>,
}

impl CommonLocks {
    pub fn of(config: &Config, lock: &Value) -> Self {
        let mut out = Self::default();
        for root in common_roots(config, lock) {
            let Some(rev) = root.rev() else {
                continue;
            };
            let list = if is_next_name(&root.name) {
                &mut out.next
            } else {
                &mut out.common
            };
            match list.iter_mut().find(|l| l.key == root.key) {
                Some(l) => {
                    l.name.push_str(", ");
                    l.name.push_str(&root.name);
                }
                None => list.push(Locked {
                    name: root.name,
                    rev: rev.to_string(),
                    key: root.key,
                }),
            }
        }
        out
    }

    /// Whether the lock has both an experiment input and common.
    pub fn has_both(&self) -> bool {
        !self.common.is_empty() && !self.next.is_empty()
    }
}

/// Common's configured source, its base's remote fetched (once per run, as
/// `fetcher` fetches).
pub fn common_source(config: &Config, fetcher: &Fetcher) -> Result<PathBuf> {
    let source = &config.repo(COMMON_REPO)?.source;
    if let Some(remote) = base_remote(source, config.base_for(COMMON_REPO))? {
        fetcher.fetch(source, &remote)?;
    }
    Ok(source.clone())
}

/// The lock of the flake in `dir` (its `flake.lock` file); `None` without one.
pub fn read_lock(dir: &Path) -> Result<Option<Value>> {
    let path = dir.join("flake.lock");
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("parsing {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The commits of one rev that another lacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lag {
    /// It lacks none.
    Level,
    /// It lacks `count` commits; the newest of them as `<short sha>
    /// <subject>`, at most [`LACKS_SHOWN`].
    Behind { count: u64, lacks: Vec<String> },
    /// Not known: why.
    Unknown(String),
}

impl Lag {
    /// `(lacks: <sha> <subject>; …; and N more)`.
    fn lacks_text(count: u64, lacks: &[String]) -> String {
        let mut s = format!("(lacks: {}", lacks.join("; "));
        let more = count.saturating_sub(lacks.len() as u64);
        if more > 0 {
            s.push_str(&format!("; and {more} more"));
        }
        s.push(')');
        s
    }

    /// ` (lacks: …)` when behind; empty otherwise.
    pub fn lacks_suffix(&self) -> String {
        match self {
            Lag::Behind { count, lacks } if !lacks.is_empty() => {
                format!(" {}", Self::lacks_text(*count, lacks))
            }
            _ => String::new(),
        }
    }
}

fn short7(rev: &str) -> &str {
    rev.get(..7).unwrap_or(rev)
}

fn known(dir: &Path, rev: &str) -> bool {
    git_ok(dir, &["cat-file", "-e", &format!("{rev}^{{commit}}")]).is_some()
}

/// The commits of `of` that `rev` lacks (`git rev-list rev..of`), in the
/// repository at `dir`.
pub fn lag(dir: &Path, rev: &str, of: &str) -> Lag {
    for r in [rev, of] {
        if !known(dir, r) {
            return Lag::Unknown(format!("{} is not in the local repo", short7(r)));
        }
    }
    let range = format!("{rev}..{of}");
    let count = match git(dir, &["rev-list", "--count", &range]) {
        Ok(c) => match c.parse() {
            Ok(n) => n,
            Err(_) => return Lag::Unknown(format!("git rev-list --count said {c:?}")),
        },
        Err(e) => return Lag::Unknown(format!("{e:#}")),
    };
    if count == 0 {
        return Lag::Level;
    }
    let max = format!("--max-count={LACKS_SHOWN}");
    let lacks = match git(dir, &["log", &max, "--format=%H %s", &range]) {
        Ok(log) => log
            .lines()
            .filter_map(|l| l.split_once(' '))
            .map(|(sha, subject)| format!("{} {subject}", short7(sha)))
            .collect(),
        Err(e) => return Lag::Unknown(format!("{e:#}")),
    };
    Lag::Behind { count, lacks }
}

/// For each experiment input and common of `locks` whose locked common
/// has commits that the locked experiment lacks, in the repository at
/// `dir`: `<next> locked <rev> is behind <common> locked <rev> by N`, with
/// ` (lacks: …)` when `with_lacks`; for one that cannot be compared,
/// `<next> locked <rev> against <common> locked <rev>: unknown (<why>)`.
/// Nothing for one that is not behind.
pub fn behind_lines(
    dir: Result<&Path, &str>,
    locks: &CommonLocks,
    with_lacks: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    for next in &locks.next {
        for common in &locks.common {
            let lag = match dir {
                Ok(dir) => lag(dir, &next.rev, &common.rev),
                Err(why) => Lag::Unknown(why.to_string()),
            };
            let (next_d, common_d) = (next.describe(), common.describe());
            match &lag {
                Lag::Level => {}
                Lag::Behind { count, .. } => out.push(format!(
                    "{next_d} is behind {common_d} by {count}{}",
                    if with_lacks {
                        lag.lacks_suffix()
                    } else {
                        String::new()
                    }
                )),
                Lag::Unknown(why) => {
                    out.push(format!("{next_d} against {common_d}: unknown ({why})"))
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const C1: &str = "1111111111111111111111111111111111111111";
    const N1: &str = "2222222222222222222222222222222222222222";

    fn node(rev: Option<&str>, owner: &str) -> Value {
        let mut locked = json!({"type": "github", "owner": owner, "repo": "swan-lake-common"});
        if let Some(r) = rev {
            locked["rev"] = json!(r);
        }
        json!({
            "locked": locked,
            "original": {"type": "github", "owner": owner, "repo": "swan-lake-common"},
        })
    }

    #[test]
    fn the_locks_of_common_and_its_experiments_by_name() {
        let lock = json!({
            "root": "root",
            "version": 7,
            "nodes": {
                "root": {"inputs": {
                    "common": "common",
                    "common-next": "next",
                    "common-next-disko": ["common-next"],
                    "common-nextish": "nextish",
                    "elsewhere": "elsewhere",
                    "common-next-unlocked": "unlocked",
                    "common-next-x": "next-x",
                }},
                "common": node(Some(C1), "binarin"),
                "next": node(Some(N1), "binarin"),
                "next-x": node(Some(N1), "binarin"),
                "nextish": node(Some(C1), "binarin"),
                "elsewhere": node(Some(C1), "someone"),
                "unlocked": node(None, "binarin"),
            },
        });
        let locks = CommonLocks::of(&Config::default(), &lock);
        let l = |name: &str, rev: &str, key: &str| Locked {
            name: name.into(),
            rev: rev.into(),
            key: key.into(),
        };
        assert_eq!(
            locks.common,
            [
                l("common", C1, "common"),
                l("common-nextish", C1, "nextish")
            ]
        );
        // One entry per node: an input that follows another is named with it.
        assert_eq!(
            locks.next,
            [
                l("common-next, common-next-disko", N1, "next"),
                l("common-next-x", N1, "next-x"),
            ]
        );
        assert!(locks.has_both());
        assert!(!CommonLocks::of(&Config::default(), &json!({})).has_both());
    }

    #[test]
    fn common_s_root_inputs_say_which_follow_another() {
        let lock = json!({
            "root": "root",
            "version": 7,
            "nodes": {
                "root": {"inputs": {
                    "common": "common",
                    "common-next": "next",
                    "common-next-disko": ["common-next"],
                    "common-next-lost": ["nowhere"],
                    "elsewhere": "elsewhere",
                }},
                "common": node(Some(C1), "binarin"),
                "next": node(None, "binarin"),
                "elsewhere": node(Some(C1), "someone"),
            },
        });
        let roots = common_roots(&Config::default(), &lock);
        let got: Vec<_> = roots
            .iter()
            .map(|r| (r.name.as_str(), r.key.as_str(), r.follows, r.rev()))
            .collect();
        assert_eq!(
            got,
            [
                ("common", "common", false, Some(C1)),
                ("common-next", "next", false, None),
                ("common-next-disko", "next", true, None),
            ]
        );
        assert!(common_roots(&Config::default(), &json!({})).is_empty());
    }

    #[test]
    fn the_lacking_commits_are_named_up_to_a_few() {
        let lag = |count, n: usize| Lag::Behind {
            count,
            lacks: (0..n).map(|i| format!("abc{i} c{i}")).collect(),
        };
        assert_eq!(lag(1, 1).lacks_suffix(), " (lacks: abc0 c0)");
        assert_eq!(
            lag(5, 3).lacks_suffix(),
            " (lacks: abc0 c0; abc1 c1; abc2 c2; and 2 more)"
        );
        assert_eq!(Lag::Level.lacks_suffix(), "");
    }

    #[test]
    fn unknown_without_common_s_repository() {
        let locks = CommonLocks {
            common: vec![Locked {
                name: "common".into(),
                rev: C1.into(),
                key: "common".into(),
            }],
            next: vec![Locked {
                name: "common-next".into(),
                rev: N1.into(),
                key: "next".into(),
            }],
        };
        assert_eq!(
            behind_lines(Err("no source"), &locks, true),
            ["common-next locked 2222222 against common locked 1111111: unknown (no source)"]
        );
    }
}
