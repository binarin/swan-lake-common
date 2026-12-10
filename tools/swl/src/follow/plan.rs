//! What each argument of `swl land` lands and needs, and the order of a
//! batch: common first, then its dependents, the given order breaking ties.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::{
    bump::COMMON_REPO, config::Config, manifest::Manifest, start, workspace::Workspace,
    workspace_location, ws_add::Fetcher,
};

use super::{Item, Target};

/// The target that `arg` names: an MR, `<repo>#<N>` (a consumer's, or
/// common's alone), or a workspace (a name, a ticket, a path), resolved as
/// `swl land` resolves it; [`Target::Gone`] for a workspace that is not
/// there, which a landing removed: rerunning a batch goes on past it.
pub(crate) fn target(config: &Config, cwd: &Path, arg: &str) -> Result<Target> {
    if start::parse_from(arg).is_ok() {
        return Ok(Target::Mr {
            from: arg.to_string(),
            workspace: None,
        });
    }
    Ok(
        match workspace_location::find(config, cwd, Path::new(arg))? {
            Some(root) => Target::Workspace(root),
            None => Target::Gone(arg.to_string()),
        },
    )
}

/// The item of `target`, with what it lands: a workspace's consumer
/// checkouts and their `swl.toml` entries, read locally; an MR's repo and
/// the entries of its `swl.toml`, read from the forge's head (none when
/// that cannot be read: a merged MR whose branch is gone has landed them).
pub(crate) fn item(config: &Config, target: Target, fetcher: &Fetcher) -> Result<Item> {
    let mut item = match &target {
        Target::Workspace(root) => Item::workspace(root),
        Target::Mr { from, workspace } => Item::mr(from, workspace.clone()),
        Target::Bump { only_if_behind } => Item::bump(*only_if_behind),
        Target::Gone(arg) => Item::gone(arg),
    };
    match &target {
        Target::Workspace(root) => {
            let ws = Workspace::scan(root)?;
            for c in ws.checkouts.iter().filter(|c| c.is_consumer()) {
                item.consumers.insert(c.name.clone());
                if let Some(m) = Manifest::read(&c.dir)? {
                    item.entries.extend(entries(&m));
                }
            }
        }
        Target::Mr { from, .. } => {
            let (repo, n) = start::parse_from(from)?;
            item.consumers.insert(repo.clone());
            item.own = Some(format!("{repo}#{n}"));
            match start::read_consumer_mr(config, &repo, n, fetcher) {
                Ok(mr) => item.entries.extend(entries(&mr.manifest)),
                Err(e) => tracing::debug!(
                    %from,
                    error = %format!("{e:#}"),
                    "its swl.toml is not read: it names no MR"
                ),
            }
        }
        Target::Bump { .. } | Target::Gone(_) => {}
    }
    Ok(item)
}

/// The MRs that `m`'s entries name, `repo#N`.
fn entries(m: &Manifest) -> impl Iterator<Item = String> + '_ {
    m.inputs.values().map(|e| format!("{}#{}", e.repo, e.mr))
}

/// The items of `args`, each once, in the order they land ([`order`]).
pub(crate) fn items(
    config: &Config,
    cwd: &Path,
    args: &[PathBuf],
    fetcher: &Fetcher,
) -> Result<Vec<Item>> {
    let mut items: Vec<Item> = Vec::new();
    for arg in args {
        let arg = arg.to_string_lossy();
        let item = item(config, target(config, cwd, &arg)?, fetcher)?;
        if let Some(same) = items.iter().find(|i| i.target == item.target) {
            bail!("{arg} is given twice (as {})", same.name);
        }
        items.push(item);
    }
    let order = order(&items);
    let mut slots: Vec<Option<Item>> = items.into_iter().map(Some).collect();
    Ok(order
        .into_iter()
        .map(|i| slots[i].take().expect("each index once"))
        .collect())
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
}
