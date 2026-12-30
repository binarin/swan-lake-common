//! Stacked MRs: an open MR into another branch than the repo's base, such
//! as one made by hand onto another MR's branch. swl supports no stacks:
//! `publish` opens no second MR for such a branch and stops, `status` names
//! the branch it merges into, and the person who made the stack retargets
//! it by hand once its parent merged. Found by the head branch, or an AGit
//! MR's topic, whatever the base.

use anyhow::Result;

use crate::{
    forge::{PrInfo, PrReader, PrState, agit_mr_of, is_agit_of, slug},
    mr_ref::MrRef,
};

/// An open MR of `repo` that merges into `onto`, not the repo's base
/// branch `base`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stacked {
    pub repo: String,
    pub number: u64,
    /// The branch it merges into.
    pub onto: String,
    /// The repo's base branch, e.g. `master`.
    pub base: String,
    /// The open MR whose head branch is `onto`: the one to merge first.
    pub parent: Option<u64>,
}

impl Stacked {
    pub fn mr(&self) -> MrRef {
        MrRef::new(&self.repo, self.number)
    }

    fn parent_mr(&self) -> Option<MrRef> {
        self.parent.map(|n| MrRef::new(&self.repo, n))
    }

    /// `<repo>#B merges into <onto>, not <base>: stacked onto <repo>#A`,
    /// for a row's detail line.
    pub fn detail(&self) -> String {
        let onto = match self.parent_mr() {
            Some(p) => format!("stacked onto {}, the MR of {}", p.link(), self.onto),
            None => format!(
                "stacked onto {}, which no open MR has as its head",
                self.onto
            ),
        };
        format!(
            "{} merges into {}, not {}: {onto}",
            self.mr().link(),
            self.onto,
            self.base
        )
    }

    /// The step that unstacks it, by hand: merge the parent, then retarget.
    pub fn next(&self) -> String {
        let retarget = format!("retarget {} to {}", self.mr().link(), self.base);
        match self.parent_mr() {
            Some(p) => format!("merge {} first, then {retarget}", p.link()),
            None => retarget,
        }
    }
}

/// Whether `pr`'s head is `branch` of `repo` itself, not of a fork; a head
/// of an unnamed repo counts as `repo`'s.
pub fn own_head(pr: &PrInfo, repo: &str, branch: &str) -> bool {
    pr.head_ref == branch
        && pr
            .head_repo
            .as_deref()
            .is_none_or(|r| r.eq_ignore_ascii_case(&slug(repo)))
}

/// `info` as a stacked MR when it is open and merges into another branch
/// than `base`, its parent from `open`, the repo's open MRs.
pub fn of(repo: &str, base: &str, info: &PrInfo, open: &[PrInfo]) -> Option<Stacked> {
    if info.state != PrState::Open {
        return None;
    }
    let onto = info.base_ref.as_deref().filter(|b| *b != base)?;
    let parent = open
        .iter()
        .filter(|p| p.number != info.number && own_head(p, repo, onto))
        .map(|p| p.number)
        .min();
    Some(Stacked {
        repo: repo.to_string(),
        number: info.number,
        onto: onto.to_string(),
        base: base.to_string(),
        parent,
    })
}

/// The open MR of `branch` of `repo` into another branch than `base`, when
/// it has none into `base`, from the forge's list of open MRs (not readable,
/// a 404: none). An MR of the branch is one with it as its head branch, else
/// an AGit MR with it as its topic, as publish finds those
/// ([`agit_mr_of`]: of several, the one of the user's `login`).
pub fn of_branch(
    reader: &dyn PrReader,
    repo: &str,
    base: &str,
    branch: &str,
    login: impl FnOnce() -> Option<String>,
) -> Result<Option<Stacked>> {
    let Some(open) = reader.open_prs(repo)? else {
        return Ok(None);
    };
    let mine = |p: &&PrInfo| own_head(p, repo, branch) || is_agit_of(p, branch, None);
    if open
        .iter()
        .filter(mine)
        .any(|p| p.base_ref.as_deref() == Some(base))
    {
        return Ok(None);
    }
    Ok(open
        .iter()
        .filter(|p| own_head(p, repo, branch))
        .min_by_key(|p| p.number)
        .or_else(|| agit_mr_of(&open, None, branch, login))
        .and_then(|p| of(repo, base, p, &open)))
}

/// `info` as a stacked MR ([`of`]), its parent from the forge's list of
/// open MRs; without the parent when that list cannot be read.
pub fn of_open(reader: &dyn PrReader, repo: &str, base: &str, info: &PrInfo) -> Option<Stacked> {
    of(repo, base, info, &[])?;
    let open = reader.open_prs(repo).ok().flatten().unwrap_or_default();
    of(repo, base, info, &open)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(number: u64, head: &str, base: &str) -> PrInfo {
        PrInfo {
            agit: None,
            number,
            state: PrState::Open,
            head_sha: "0".repeat(40),
            head_ref: head.into(),
            title: "t".into(),
            draft: false,
            base_ref: Some(base.into()),
            head_repo: Some("binarin/swan-lake-common".into()),
            merge_base: None,
        }
    }

    #[test]
    fn an_mr_into_another_branch_is_stacked_onto_that_branchs_open_mr() {
        let a = pr(1, "a", "master");
        let b = pr(2, "b", "a");
        let open = [a.clone(), b.clone()];
        let s = of("swan-lake-common", "master", &b, &open).unwrap();
        assert_eq!(s.parent, Some(1));
        assert_eq!(
            s.detail(),
            "swan-lake-common#2 merges into a, not master: stacked onto swan-lake-common#1, the \
             MR of a"
        );
        assert_eq!(
            s.next(),
            "merge swan-lake-common#1 first, then retarget swan-lake-common#2 to master"
        );
        assert_eq!(of("swan-lake-common", "master", &a, &open), None);
    }

    #[test]
    fn a_stacked_mr_without_an_open_parent_is_to_retarget() {
        let mut fork = pr(1, "a", "master");
        fork.head_repo = Some("someone/swan-lake-common".into());
        let b = pr(2, "b", "a");
        let s = of("swan-lake-common", "master", &b, &[fork, b.clone()]).unwrap();
        assert_eq!(s.parent, None);
        assert_eq!(s.next(), "retarget swan-lake-common#2 to master");
        let mut closed = b;
        closed.state = PrState::ClosedUnmerged;
        assert_eq!(of("swan-lake-common", "master", &closed, &[]), None);
    }
}
