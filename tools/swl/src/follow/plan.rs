//! What each argument of `swl land` lands and needs, and the order of a
//! batch: common first, then its dependents, the given order breaking ties.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::{
    bump::{self, COMMON_REPO},
    config::Config,
    forge::{PrReader, PrState},
    manifest::Manifest,
    start,
    workspace::Workspace,
    workspace_location,
    ws_add::Fetcher,
};

use super::{Item, Target};

/// The target that `arg` names: an MR, `<repo>#<N>` (a consumer's, or
/// common's alone), or a workspace (a name, a ticket, a path), resolved as
/// `swl land` resolves it; [`Target::Gone`] for a workspace that is not
/// there but whose branch has a merged MR ([`landed_mr`]), which a landing
/// removed: rerunning a batch goes on past it. An error for an argument
/// that names none of these, such as a typo, so that the batch fails
/// before it lands anything.
pub(crate) fn target(
    config: &Config,
    cwd: &Path,
    arg: &str,
    reader: &dyn PrReader,
) -> Result<Target> {
    if start::parse_from(arg).is_ok() {
        return Ok(Target::Mr {
            from: arg.to_string(),
            workspace: None,
        });
    }
    if let Some(root) = workspace_location::find(config, cwd, Path::new(arg))? {
        return Ok(Target::Workspace(root));
    }
    if arg.contains('#') {
        bail!(
            "{arg} is not an MR, <repo>#<N> (e.g. swan-lake#12; several are separate \
             arguments), and names no workspace; nothing was landed"
        );
    }
    let branch = branch_of(arg);
    match landed_mr(config, &branch, reader) {
        Ok(Some(mr)) => Ok(Target::Gone {
            arg: arg.to_string(),
            mr,
        }),
        Ok(None) => bail!(
            "no workspace {arg}, and no merged MR of a branch {branch}: it names nothing to \
             land; nothing was landed"
        ),
        Err(e) => bail!(
            "no workspace {arg}, and whether a branch {branch} landed cannot be told: {e:#}; \
             nothing was landed"
        ),
    }
}

/// The branch of the workspace that the argument `arg` named, as `swl
/// start` names it: the workspace's name, lower-cased.
fn branch_of(arg: &str) -> String {
    Path::new(arg)
        .file_name()
        .map_or(arg.into(), |n| n.to_string_lossy())
        .to_lowercase()
}

/// A merged MR, `repo#N`, from `branch` into its base in a configured
/// repo, found also once the branch is deleted; `None` when there is none.
/// An error only when no repo says merged and one could not be asked.
fn landed_mr(config: &Config, branch: &str, reader: &dyn PrReader) -> Result<Option<String>> {
    let mut failed = None;
    for (repo, _) in config.repos() {
        let base = bump::base_branch(config.base_for(repo));
        match reader.pr_of_branch(repo, base, branch) {
            Ok(Some(info)) if matches!(info.state, PrState::Merged { .. }) => {
                return Ok(Some(format!("{repo}#{}", info.number)));
            }
            Ok(_) => {}
            Err(e) => {
                failed.get_or_insert(e.context(format!("looking up the MR of {branch} in {repo}")));
            }
        }
    }
    match failed {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

/// The item of `target`, with what it lands: a workspace's consumer
/// checkouts and their `swl.toml` entries, read locally; an MR's repo and
/// the entries of its `swl.toml`, read from the forge's head (none when
/// that cannot be read: a merged MR whose branch is gone has landed them).
pub(crate) fn item(
    config: &Config,
    target: Target,
    fetcher: &Fetcher,
    reader: &dyn PrReader,
) -> Result<Item> {
    let mut item = match &target {
        Target::Workspace(root) => Item::workspace(root),
        Target::Mr { from, workspace } => Item::mr(from, workspace.clone()),
        Target::Bump { only_if_behind } => Item::bump(*only_if_behind),
        Target::Gone { arg, mr } => Item::gone(arg, mr),
    };
    match &target {
        Target::Workspace(root) => {
            let ws = Workspace::scan(root)?;
            for c in ws.checkouts.iter().filter(|c| c.is_consumer()) {
                item.consumers.insert(c.name.clone());
                if let Some(m) = Manifest::read(&c.dir)? {
                    refuse_nested(&c.name, &m)?;
                    item.entries.extend(entries(&m));
                }
            }
        }
        Target::Mr { from, .. } => {
            let (repo, n) = start::parse_from(from)?;
            item.consumers.insert(repo.clone());
            item.own = Some(format!("{repo}#{n}"));
            match start::read_consumer_mr(config, &repo, n, fetcher, reader) {
                Ok(mr) => {
                    refuse_nested(from, &mr.manifest)?;
                    item.entries.extend(entries(&mr.manifest))
                }
                Err(e) => tracing::debug!(
                    %from,
                    error = %format!("{e:#}"),
                    "its swl.toml is not read: it names no MR"
                ),
            }
        }
        Target::Bump { .. } | Target::Gone { .. } => {}
    }
    Ok(item)
}

/// Refuses the manifest `m` of `what` (an MR, a checkout) with a nested
/// entry ([`Manifest::nested_refusal`]).
fn refuse_nested(what: &str, m: &Manifest) -> Result<()> {
    match m.nested_refusal() {
        Some(why) => bail!("{what}: {why}; nothing was landed"),
        None => Ok(()),
    }
}

/// The MRs that `m`'s entries name, `repo#N`.
fn entries(m: &Manifest) -> impl Iterator<Item = String> + '_ {
    m.inputs.values().map(|e| format!("{}#{}", e.repo, e.mr))
}

/// The items of `args`, each once, in the order they land ([`order`]),
/// each MR of common that another names folded into it ([`fold`]).
pub(crate) fn items(
    config: &Config,
    cwd: &Path,
    args: &[PathBuf],
    fetcher: &Fetcher,
    reader: &dyn PrReader,
) -> Result<Vec<Item>> {
    let mut items: Vec<Item> = Vec::new();
    for arg in args {
        let arg = arg.to_string_lossy();
        let item = item(config, target(config, cwd, &arg, reader)?, fetcher, reader)?;
        if let Some(same) = items.iter().find(|i| i.target == item.target) {
            bail!("{arg} is given twice (as {})", same.name);
        }
        items.push(item);
    }
    let order = order(&items);
    let mut slots: Vec<Option<Item>> = items.into_iter().map(Some).collect();
    let mut items: Vec<Item> = order
        .into_iter()
        .map(|i| slots[i].take().expect("each index once"))
        .collect();
    fold(&mut items);
    Ok(items)
}

/// Folds each item that is an MR of common, which the `swl.toml` entries
/// of another item name, into the first of those (in `items`' order): its
/// [`Item::lands_with`]. That item lands the MR as its entry; landed on
/// its own, the MR would join that item's workspace (found by the branch
/// they share) as a consumer checkout of common, which its layout
/// refuses.
pub(crate) fn fold(items: &mut [Item]) {
    for i in 0..items.len() {
        let Some(own) = items[i].own.clone() else {
            continue;
        };
        if own
            .rsplit_once('#')
            .is_none_or(|(repo, _)| repo != COMMON_REPO)
        {
            continue;
        }
        items[i].lands_with = items
            .iter()
            .enumerate()
            .find(|(j, other)| {
                *j != i && other.lands_with.is_none() && other.entries.contains(&own)
            })
            .map(|(_, other)| other.name.clone());
    }
}

/// How early an item lands: common's own change first, then the changes
/// that land an MR of common, then the rest.
fn rank(item: &Item) -> u8 {
    match (item.consumers.contains(COMMON_REPO), item.lands_common()) {
        (true, _) => 0,
        (false, true) => 1,
        (false, false) => 2,
    }
}

/// The order in which `items` land, as indexes: an item after each other
/// that lands an MR it needs (its `swl.toml` entries), else by [`rank`],
/// ties by the given order. Should items need each other, the rank and
/// the given order alone decide among them.
pub(crate) fn order(items: &[Item]) -> Vec<usize> {
    let mut left: Vec<usize> = (0..items.len()).collect();
    let mut out = Vec::new();
    while !left.is_empty() {
        let needs_another = |i: usize| {
            left.iter().any(|&j| {
                j != i
                    && items[i]
                        .entries
                        .iter()
                        .any(|e| items[j].own.as_ref() == Some(e))
            })
        };
        let ready: Vec<usize> = left
            .iter()
            .copied()
            .filter(|&i| !needs_another(i))
            .collect();
        let pool = match ready.is_empty() {
            true => &left,
            false => &ready,
        };
        let next = *pool
            .iter()
            .min_by_key(|&&i| (rank(&items[i]), i))
            .expect("a non-empty pool");
        left.retain(|&i| i != next);
        out.push(next);
    }
    out
}

/// The MR of `items[i]` that `items[j]` needs: its own, which an entry of
/// `items[j]` names. An MR that both land as an entry is no such need:
/// whichever runs first lands it, and the other stops at it too when it
/// cannot.
pub(crate) fn needs(items: &[Item], j: usize, i: usize) -> Option<&str> {
    let own = items[i].own.as_deref()?;
    items[j].entries.contains(own).then_some(own)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::{CiState, PrInfo};

    fn mr(from: &str, entries: &[&str]) -> Item {
        let mut item = Item::mr(from, None);
        let (repo, _) = from.split_once('#').unwrap();
        item.consumers.insert(repo.into());
        item.own = Some(from.into());
        item.entries = entries.iter().map(|e| e.to_string()).collect();
        item
    }

    fn names(items: &[Item]) -> Vec<&str> {
        order(items)
            .into_iter()
            .map(|i| items[i].name.as_str())
            .collect()
    }

    #[test]
    fn common_lands_first_then_its_dependents_then_the_given_order() {
        let items = [
            mr("nixos-config#20", &[]),
            mr("swan-lake#10", &["swan-lake-common#5"]),
            mr("swan-lake-common#5", &[]),
            mr("beaking-cove#3", &[]),
        ];
        assert_eq!(
            names(&items),
            [
                "swan-lake-common#5",
                "swan-lake#10",
                "nixos-config#20",
                "beaking-cove#3"
            ]
        );
    }

    #[test]
    fn an_item_lands_after_the_one_whose_mr_it_needs() {
        // zwanenzang's change is no common one, but swan-lake#10 needs it.
        let items = [
            mr("swan-lake#10", &["zwanenzang#7"]),
            mr("zwanenzang#7", &[]),
        ];
        assert_eq!(names(&items), ["zwanenzang#7", "swan-lake#10"]);
        // Needing each other: the rank and the given order.
        let items = [mr("a#1", &["b#2"]), mr("b#2", &["a#1"])];
        assert_eq!(names(&items), ["a#1", "b#2"]);
    }

    #[test]
    fn a_common_mr_that_another_names_lands_with_the_first_of_them() {
        let mut items = [
            mr("swan-lake-common#5", &[]),
            mr("swan-lake-common#6", &[]),
            mr("swan-lake#10", &["swan-lake-common#5"]),
            mr("nixos-config#20", &["swan-lake-common#5"]),
            mr("zwanenzang#7", &[]),
            mr("beaking-cove#3", &["zwanenzang#7"]),
        ];
        fold(&mut items);
        let with: Vec<Option<&str>> = items.iter().map(|i| i.lands_with.as_deref()).collect();
        // Common's #6, which none names, lands on its own; so does an MR
        // of another repo that another names (it lands before that one).
        assert_eq!(with, [Some("swan-lake#10"), None, None, None, None, None]);
    }

    #[test]
    fn a_change_needs_the_mr_of_another_that_it_names() {
        let items = [
            mr("swan-lake-common#5", &[]),
            mr("swan-lake#10", &["swan-lake-common#5"]),
            mr("nixos-config#20", &["swan-lake-common#5"]),
            mr("beaking-cove#3", &[]),
        ];
        assert_eq!(needs(&items, 1, 0), Some("swan-lake-common#5"));
        assert_eq!(needs(&items, 2, 0), Some("swan-lake-common#5"));
        assert_eq!(needs(&items, 3, 0), None);
        // Both land common#5 with them: neither needs the other.
        assert_eq!(needs(&items, 2, 1), None);
    }

    /// MRs by repo and branch; a repo in `failing` cannot be asked.
    struct Branches {
        mrs: Vec<(&'static str, &'static str, u64, PrState)>,
        failing: Vec<&'static str>,
    }

    impl PrReader for Branches {
        fn pr(&self, _: &str, _: u64) -> Result<Option<PrInfo>> {
            bail!("not asked")
        }

        fn commit_status(&self, _: &str, _: &str) -> Result<Option<CiState>> {
            bail!("not asked")
        }

        fn pr_of_branch(&self, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
            assert_eq!(base, "master");
            if self.failing.contains(&repo) {
                bail!("the forge is down");
            }
            Ok(self
                .mrs
                .iter()
                .find(|(r, b, _, _)| *r == repo && *b == branch)
                .map(|(_, b, number, state)| PrInfo {
                    agit: None,
                    number: *number,
                    state: state.clone(),
                    head_sha: "c0ffee".into(),
                    head_ref: b.to_string(),
                    title: String::new(),
                    draft: false,
                    base_ref: Some("master".into()),
                    head_repo: None,
                    merge_base: None,
                }))
        }
    }

    #[test]
    fn a_gone_workspace_landed_only_when_a_repo_has_its_branch_merged() {
        let config = Config::parse(
            "[repos.nixos-config]\nsource = \"/srv/nc\"\n[repos.swan-lake]\nsource = \"/srv/sl\"\n",
        )
        .unwrap();
        let merged = PrState::Merged {
            merge_commit: "c0ffee".into(),
        };
        assert_eq!(branch_of("/w/workspaces/SL-0020-Land"), "sl-0020-land");
        assert_eq!(branch_of("SL-0020-land"), "sl-0020-land");
        let reader = Branches {
            mrs: vec![
                ("nixos-config", "sl-1-open", 3, PrState::Open),
                ("nixos-config", "sl-2-x", 4, PrState::ClosedUnmerged),
                ("swan-lake", "sl-2-x", 7, merged.clone()),
            ],
            failing: vec![],
        };
        let landed = |branch: &str, reader: &Branches| {
            landed_mr(&config, branch, reader).map_err(|e| format!("{e:#}"))
        };
        assert_eq!(landed("sl-2-x", &reader), Ok(Some("swan-lake#7".into())));
        assert_eq!(landed("sl-1-open", &reader), Ok(None));
        assert_eq!(landed("sl-9-typo", &reader), Ok(None));
        // A repo that cannot be asked: merged elsewhere is enough; else it
        // cannot be told.
        let reader = Branches {
            failing: vec!["nixos-config"],
            ..reader
        };
        assert_eq!(landed("sl-2-x", &reader), Ok(Some("swan-lake#7".into())));
        assert_eq!(
            landed("sl-9-typo", &reader),
            Err("looking up the MR of sl-9-typo in nixos-config: the forge is down".into())
        );
    }
}
