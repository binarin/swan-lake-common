//! Consumers whose base locks common behind its promotion branch
//! (`swan-lake-current`): a change of common landed and promoted that `swl
//! bump` has not moved them to yet; and common's master ahead of that
//! branch: a bump relocked on master but not promoted (interrupted). `swl
//! ls` and `swl status` say so; a batch `swl land` bumps at its end.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::{
    bump::{
        BaseLock, COMMON_REPO, PromotionTarget, promotion_target, promotion_target_of, rev_parse,
    },
    common_next::{CommonLocks, Lag, common_source, lag},
    config::Config,
    style::{BOLD, paint},
    ws_add::{Fetcher, base_remote},
};

/// The tip of common's promotion branch, as fetched into common's source.
#[derive(Debug, Clone)]
pub(crate) struct PromotedTip {
    /// The branch the consumers declare for common (`swan-lake-current`).
    pub(crate) branch: String,
    pub(crate) rev: String,
    /// Common's source, which has the history to compare in.
    source: PathBuf,
    /// Common's base branch (`master`), which `swl bump` promotes from, and
    /// its tip, as fetched with the branch; `None` when not known.
    master: Option<(String, String)>,
}

/// The tip of the branch that the consumers declare for common
/// ([`promotion_target`]), in common's source after `fetcher` fetched it;
/// `cmd` names who reads it.
pub(crate) fn promoted_tip(config: &Config, fetcher: &Fetcher, cmd: &str) -> Result<PromotedTip> {
    tip_of(config, fetcher, promotion_target(config, fetcher, cmd)?)
}

/// [`promoted_tip`], the branch read from the consumers among `repos`
/// alone ([`promotion_target_of`]): only they and common are fetched.
pub(crate) fn promoted_tip_of(
    config: &Config,
    fetcher: &Fetcher,
    repos: &[&str],
    cmd: &str,
) -> Result<PromotedTip> {
    tip_of(
        config,
        fetcher,
        promotion_target_of(config, fetcher, repos, cmd)?,
    )
}

/// The tip of `target`'s branch, in common's source after `fetcher`
/// fetched it.
fn tip_of(config: &Config, fetcher: &Fetcher, target: PromotionTarget) -> Result<PromotedTip> {
    let source = common_source(config, fetcher)?;
    let base = config.base_for(COMMON_REPO);
    let remote = base_remote(&source, base)?
        .with_context(|| format!("{base} names no remote of {}", source.display()))?;
    let tracking = format!("refs/remotes/{remote}/{}", target.branch);
    let rev = rev_parse(&source, &tracking)
        .with_context(|| format!("{tracking} is not known in {}", source.display()))?;
    let master = crate::bump::base_branch(base).to_string();
    let master =
        rev_parse(&source, &format!("refs/remotes/{remote}/{master}")).map(|r| (master, r));
    Ok(PromotedTip {
        branch: target.branch,
        rev,
        source,
        master,
    })
}

impl PromotedTip {
    /// Whether the branch has `commit`; not when common's source lacks it.
    pub(crate) fn has(&self, commit: &str) -> bool {
        crate::bump::is_ancestor(&self.source, commit, &self.rev)
    }

    /// When common's master has commits that the branch lacks (a bump
    /// relocked on master, its promotion not done): `<branch> at <rev> is
    /// behind common's <master> at <rev> by N (swl bump promotes them)`.
    pub(crate) fn unpromoted(&self) -> Option<String> {
        let (master, master_rev) = self.master.as_ref()?;
        match lag(&self.source, &self.rev, master_rev) {
            Lag::Behind { count, .. } => Some(format!(
                "{} at {} is behind common's {master} at {} by {count} (swl bump promotes them)",
                self.branch,
                short7(&self.rev),
                short7(master_rev)
            )),
            Lag::Level | Lag::Unknown(_) => None,
        }
    }
}

/// For each input of common (not an experiment, `common-next…`) that the
/// consumer's base lock `base` locks behind `tip`: `<input> locked <rev> is
/// behind <branch> at <rev> by N`; for one that cannot be compared, `<input>
/// locked <rev> against <branch> at <rev>: unknown (<why>)`. Nothing for one
/// at the tip or ahead of it.
pub(crate) fn lines(config: &Config, base: &BaseLock, tip: &PromotedTip) -> Vec<String> {
    let mut out = Vec::new();
    for common in CommonLocks::of(config, &base.lock).common {
        let at = format!("{} at {}", tip.branch, short7(&tip.rev));
        let locked = format!("{} locked {}", common.name, short7(&common.rev));
        match lag(&tip.source, &common.rev, &tip.rev) {
            Lag::Level => {}
            Lag::Behind { count, .. } => out.push(format!("{locked} is behind {at} by {count}")),
            Lag::Unknown(why) => out.push(format!("{locked} against {at}: unknown ({why})")),
        }
    }
    out
}

/// [`lines`] for each base lock of `bases`, as `  <repo> <base>: <line>`;
/// a repo that cannot be read, or not a consumer, says nothing here.
pub(crate) fn base_lines(
    config: &Config,
    bases: &[(String, Result<Option<BaseLock>>)],
    tip: &PromotedTip,
) -> Vec<String> {
    let mut out = Vec::new();
    for (_, read) in bases {
        let Ok(Some(b)) = read else {
            continue;
        };
        for l in lines(config, b, tip) {
            out.push(format!(
                "  {} {}: {l}",
                paint(BOLD, &b.repo),
                config.base_for(&b.repo)
            ));
        }
    }
    out
}

/// Every consumer of the config whose base locks common behind its
/// promotion branch, as [`base_lines`] says it, after the tip; for the
/// end of a batch `swl land`, which bumps them. `cmd` names who reads it.
pub(crate) fn consumers_behind(
    config: &Config,
    fetcher: &Fetcher,
    cmd: &str,
) -> Result<(PromotedTip, Vec<String>)> {
    let tip = promoted_tip(config, fetcher, cmd)?;
    let bases = crate::bump::base_locks_by_repo(config, fetcher);
    let lines = base_lines(config, &bases, &tip);
    Ok((tip, lines))
}

/// The heading of the lines of [`base_lines`].
pub(crate) fn heading(tip: &PromotedTip) -> String {
    format!(
        "consumers behind {} at {}, at their bases (swl bump moves them):",
        tip.branch,
        short7(&tip.rev)
    )
}

fn short7(rev: &str) -> &str {
    rev.get(..7).unwrap_or(rev)
}
