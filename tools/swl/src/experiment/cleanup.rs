//! The cleanup after an abandoned experiment: which fork branches another
//! experiment still needs.

use std::collections::BTreeMap;

use anyhow::Result;

use super::{START_BRANCH_PREFIX, abandon::Abandon};
use crate::{
    check,
    common_next::common_roots,
    consumers::{COMMON_REPO, Consumer, locked_branch},
    fork::{Candidate, Repo, declared_fork_branches},
    git::{git, rev_parse, short},
};

/// `owner/repo branch`, lower-cased, to compare fork branches.
pub(super) fn fork_key((repo, branch): &(Repo, String)) -> String {
    format!("{repo} {branch}").to_ascii_lowercase()
}

/// `candidates` of the cleanup after the experiment `branch` (its MR
/// `number`) without the fork branches that another experiment needs
/// before any base lock references them: those that the head of another
/// open MR of common declares, or common's lock at a rev that a consumer's
/// start branch locks (an experiment set up, or starting; not `branch`'s
/// own start branch, which goes before the cleanup). When that cannot be
/// read, no fork branch is a candidate. Each kept one is said.
pub(super) fn without_kept_forks(
    p: &Abandon,
    consumers: &[Consumer],
    number: u64,
    branch: &str,
    candidates: Vec<Candidate>,
) -> Result<Vec<Candidate>> {
    let report = p.report();
    let mut kept: BTreeMap<String, String> = BTreeMap::new();
    let mut keep = |lock: &serde_json::Value, by: &str| -> Result<()> {
        for fb in declared_fork_branches(lock)? {
            kept.entry(fork_key(&fb)).or_insert_with(|| by.to_string());
        }
        Ok(())
    };
    let known = |rev: &str, fetch: Option<&str>| {
        if rev_parse(&p.src, rev).is_none()
            && let Some(refspec) = fetch
        {
            let _ = git(&p.src, &["fetch", "--quiet", &p.remote, refspec]);
        }
        rev_parse(&p.src, rev)
    };
    let mut unread = Vec::new();
    match p.mrs.reader.open_prs(COMMON_REPO) {
        Ok(Some(prs)) => {
            for pr in prs.iter().filter(|pr| pr.number != number) {
                let which = crate::mr_ref::MrRef::new(COMMON_REPO, pr.number).mention();
                let refspec = format!("refs/pull/{}/head", pr.number);
                match known(&pr.head_sha, Some(&refspec))
                    .map(|h| check::lock_at(&p.src, &h))
                    .transpose()?
                {
                    Some(Some(lock)) => keep(&lock, &which)?,
                    Some(None) => {}
                    None => unread.push(format!("{which}'s head {}", short(&pr.head_sha))),
                }
            }
        }
        Ok(None) => unread.push(format!(
            "the open MRs of {COMMON_REPO} ({})",
            p.mrs.reader.not_found()
        )),
        Err(e) => unread.push(format!("the open MRs of {COMMON_REPO} ({e:#})")),
    }
    for c in consumers {
        for (input, tip) in c.start_branches(&crate::ws_add::Fetcher::new(true))? {
            let by = format!("{}'s {START_BRANCH_PREFIX}{input}", c.name);
            let Some(lock) = check::lock_at(&c.source, &tip)? else {
                continue;
            };
            if locked_branch(p.mrs.config, &lock, &input).as_deref() == Some(branch) {
                continue;
            }
            for root in common_roots(p.mrs.config, &lock)
                .into_iter()
                .filter(|r| !r.follows)
            {
                let Some(rev) = root.node.pointer("/locked/rev").and_then(|r| r.as_str()) else {
                    continue;
                };
                match known(rev, None)
                    .map(|r| check::lock_at(&p.src, &r))
                    .transpose()?
                {
                    Some(Some(common)) => keep(&common, &by)?,
                    Some(None) => {}
                    None => unread.push(format!("{COMMON_REPO} at {} ({by})", short(rev))),
                }
            }
        }
    }
    if !unread.is_empty() {
        report.warn(format!(
            "what other experiments declare cannot all be read ({}): no fork branch is a \
             candidate (swl fork cleanup takes them by name)",
            unread.join("; ")
        ));
        return Ok(candidates
            .into_iter()
            .filter(|c| matches!(c, Candidate::Common(_)))
            .collect());
    }
    Ok(candidates
        .into_iter()
        .filter(|c| {
            let Candidate::Fork(repo, b) = c else {
                return true;
            };
            match kept.get(&fork_key(&(repo.clone(), b.clone()))) {
                Some(by) => {
                    report.step(format!("{repo} {b} is kept: {by} declares it"));
                    false
                }
                None => true,
            }
        })
        .collect())
}
