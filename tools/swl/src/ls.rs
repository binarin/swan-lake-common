//! `swl ls`: all work in progress. One line per workspace below the repos
//! config's `workspaces` directory, with where its change stands (from
//! `swl status`'s rows) and whether `swl ws prune` would remove it, and
//! below it the workspace's open MRs, those that wait for the owner marked;
//! then the
//! consumers whose base locks an experiment of common (`common-next…`)
//! behind their locked common; then the forge's open MRs that no workspace
//! holds, grouped by change, each group with the `swl start --from` that
//! joins it; common's MR of a running experiment is marked so.

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Result, bail};

use crate::{
    bump::{BaseLock, base_locks_by_repo, consumer_names, running_experiments},
    common_next::{self, CommonLocks},
    config::Config,
    forge::{CiState, ForgeReader, PrInfo, PrReader},
    git::git_ok,
    manifest::Manifest,
    mr_ref::{self, MrRef},
    open_mrs::{self, Held, MrLine, OpenMr},
    status::{self, MrRead, Row, RowFacts, Stage, Verdict, WAIT_FOR_ENTRY, Waits},
    status_tree::verdict_style,
    style::{self, BOLD, DIM, OWNER, pad, paint, width},
    workspace::Workspace,
    workspace_link,
    workspace_location::directories,
    ws_add::Fetcher,
    ws_prune,
};

/// What `--no-fetch` answers instead of the forge.
const OFFLINE: &str = "--no-fetch: the forge is not read";

/// The reader of `--no-fetch` (also `swl ws prune`'s and `swl ws
/// remove`'s): no forge request.
pub(crate) struct Offline;

impl PrReader for Offline {
    fn pr(&self, _: &str, _: u64) -> Result<Option<PrInfo>> {
        bail!(OFFLINE)
    }

    fn commit_status(&self, _: &str, _: &str) -> Result<Option<CiState>> {
        bail!(OFFLINE)
    }

    fn pr_of_branch(&self, _: &str, _: &str, _: &str) -> Result<Option<PrInfo>> {
        bail!(OFFLINE)
    }
}

/// One workspace's line.
struct WorkspaceLine {
    name: String,
    /// Its directory, which its name links to.
    root: PathBuf,
    verdict: Verdict,
    removable: bool,
    /// Its open MRs, by repo and number, and whether each waits for the
    /// owner.
    mrs: Vec<(OpenMr, bool)>,
}

fn unknown(e: &anyhow::Error) -> Verdict {
    Verdict {
        stage: Stage::Unknown(format!("{e:#}")),
        next: "rerun swl status".to_string(),
        waits: Waits::Nobody,
        landable: false,
        base_lock_moved: false,
    }
}

/// How far a stage is along the change; `unknown` first.
fn rank(stage: &Stage) -> u8 {
    match stage {
        Stage::Unknown(_) => 0,
        Stage::Local => 1,
        Stage::NeedsPublish | Stage::ForcePushed { .. } => 2,
        Stage::Pushed => 3,
        Stage::MrOpen { .. } | Stage::Obsolete(_) | Stage::Experiment(_) => 4,
        Stage::Ci(_) => 5,
        Stage::Merged => 6,
        Stage::Promoted => 7,
        Stage::LandingPushed { .. } => 8,
        Stage::Landed => 9,
        Stage::NoMrNeeded(_) => 10,
        Stage::NoChange(_) => 11,
        Stage::NotAChange(_) => 12,
    }
}

/// The workspace's one line from its rows: of the roots of `status`'s tree
/// (the consumers, and rows under no consumer), whose verdicts already wait
/// for the rows below them, and the rows of a running experiment (a
/// consumer at its base does not wait for its checkout on the experiment's
/// branch), an unknown one first, else the least advanced that has a next
/// step, else the least advanced. Its next step ends with
/// the other roots that have a next step at another stage, `(+ <row>:
/// <stage>, …)`.
fn summary(ws: &Workspace, rows: &[Row]) -> Verdict {
    if ws.checkouts.is_empty() {
        return Verdict {
            stage: Stage::NoChange("no checkouts".to_string()),
            next: "-".to_string(),
            waits: Waits::Nobody,
            landable: false,
            base_lock_moved: false,
        };
    }
    let roots: Vec<&Row> = rows
        .iter()
        .filter(|r| r.under.is_empty() || matches!(r.verdict.stage, Stage::Experiment(_)))
        .collect();
    let Some((chosen, _)) = roots.iter().enumerate().min_by_key(|(i, r)| {
        let v = &r.verdict;
        let class = match (&v.stage, v.next == "-") {
            (Stage::Unknown(_), _) => 0,
            (_, false) => 1,
            (_, true) => 2,
        };
        (class, rank(&v.stage), *i)
    }) else {
        return unknown(&anyhow::anyhow!("no rows"));
    };
    let mut verdict = roots[chosen].verdict.clone();
    let others: Vec<String> = roots
        .iter()
        .enumerate()
        .filter(|(i, r)| *i != chosen && r.verdict.next != "-" && r.verdict.stage != verdict.stage)
        .map(|(_, r)| format!("{}: {}", r.label(), r.verdict.stage))
        .collect();
    if !others.is_empty() {
        verdict.next = format!("{} (+ {})", verdict.next, others.join(", "));
    }
    verdict
}

/// What the workspace holds of the forge's MRs: its checkouts' branches,
/// the workspace's branch (its name lower-cased, as `swl start` names
/// branches) in its consumers' repos, also with the checkout detached or on
/// another branch, and its consumers' `swl.toml` entries.
pub(crate) fn hold(ws: &Workspace, held: &mut Held) {
    let ws_branch = ws
        .root
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase());
    for c in &ws.checkouts {
        let repo = c
            .shared
            .as_ref()
            .map_or(c.name.as_str(), |(r, _)| r.as_str());
        let branches = held.branches.entry(repo.to_string()).or_default();
        if let Some(b) = git_ok(&c.dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]) {
            branches.push(b);
        }
        if !c.is_consumer() {
            continue;
        }
        branches.extend(ws_branch.clone());
        match Manifest::read(&c.dir) {
            Ok(Some(m)) => held
                .entries
                .extend(m.inputs.values().map(|e| format!("{}#{}", e.repo, e.mr))),
            Ok(None) => {}
            Err(e) => {
                tracing::debug!(
                    target: "swl::ls",
                    checkout = %c.name,
                    error = %format!("{e:#}"),
                    "its entries hold nothing"
                );
            }
        }
    }
}

/// The open MRs that `rows` follow or are (a consumer's own, and the
/// workspace branch's of a consumer at its base on another branch), by repo
/// and number, each with whether its row waits for the owner (as `status`
/// colours it), on the MR itself: not a consumer's that waits for an
/// entry whose MR is listed too, marked on its own line; but one that waits
/// for an entry no longer open (merged, to be promoted) is marked.
fn open_mrs(rows: &[Row]) -> Vec<(OpenMr, bool)> {
    let mut found: Vec<(OpenMr, &Row)> = Vec::new();
    for row in rows {
        let own = match (row.mr_read(), row.mr()) {
            (Some((_, MrRead::Open { info, .. })), Some(which)) => Some((which.repo, info)),
            _ => None,
        };
        let workspace = match &row.facts {
            RowFacts::Consumer(f) => f
                .workspace_mr
                .as_ref()
                .map(|(info, _)| (f.name.clone(), &**info)),
            _ => None,
        };
        for (repo, info) in own.into_iter().chain(workspace) {
            if !found
                .iter()
                .any(|(m, _)| m.repo == repo && m.info.number == info.number)
            {
                let mr = OpenMr {
                    repo,
                    info: info.clone(),
                };
                found.push((mr, row));
            }
        }
    }
    found.sort_by(|(a, _), (b, _)| (&a.repo, a.info.number).cmp(&(&b.repo, b.info.number)));
    let listed = |e: &MrRef| {
        found
            .iter()
            .any(|(m, _)| m.repo == e.repo && m.info.number == e.number)
    };
    found
        .iter()
        .map(|(mr, row)| {
            let waits_for_listed = row.verdict.next.starts_with(WAIT_FOR_ENTRY)
                && matches!(&row.facts, RowFacts::Consumer(f)
                    if f.waited_entry().is_some_and(|(e, _)| listed(e)));
            (
                mr.clone(),
                verdict_style(&row.verdict).1 && !waits_for_listed,
            )
        })
        .collect()
}

fn workspace_line(
    dir: &Path,
    config: &Config,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
    held: &mut Held,
) -> WorkspaceLine {
    let name = dir.file_name().map_or_else(
        || dir.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let _span = tracing::debug_span!("workspace", %name).entered();
    let ws = match Workspace::scan(dir) {
        Ok(ws) => ws,
        Err(e) => {
            return WorkspaceLine {
                name,
                root: dir.to_path_buf(),
                verdict: unknown(&e),
                removable: false,
                mrs: Vec::new(),
            };
        }
    };
    hold(&ws, held);
    let (verdict, mrs) = match status::collect(&ws, config, reader, fetcher) {
        Ok(rows) => (summary(&ws, &rows), open_mrs(&rows)),
        Err(e) => (unknown(&e), Vec::new()),
    };
    let removable = match ws_prune::keep_reason(dir, &ws, config, reader) {
        Ok(None) => true,
        Ok(Some(why)) => {
            tracing::debug!(target: "swl::ls", %why, "kept");
            false
        }
        Err(e) => {
            tracing::debug!(target: "swl::ls", error = %format!("{e:#}"), "kept");
            false
        }
    };
    WorkspaceLine {
        name,
        root: dir.to_path_buf(),
        verdict,
        removable,
        mrs,
    }
}

/// `<name>  [removable]  <stage>  waits: <who>  next: <step>`, the columns
/// aligned and coloured as `status` colours a row, the name a link to the
/// workspace with `links` ([`workspace_link`]); below each, its open MRs'
/// lines ([`open_mrs::mr_lines`], aligned across the workspaces).
fn local_lines(lines: &[WorkspaceLine], colour: bool, links: bool) -> Vec<String> {
    let items: Vec<MrLine> = lines
        .iter()
        .flat_map(|l| &l.mrs)
        .map(|(mr, owner)| MrLine {
            mr,
            note: None,
            owner: *owner,
        })
        .collect();
    let mut mr_lines = open_mrs::mr_lines(&items, colour).into_iter();
    let names: Vec<String> = lines
        .iter()
        .map(|l| workspace_link::render(links, &l.root, &l.name))
        .collect();
    let name_w = names.iter().map(|n| width(n)).max().unwrap_or(0);
    let any_removable = lines.iter().any(|l| l.removable);
    let stage_w = lines
        .iter()
        .map(|l| width(&l.verdict.stage.to_string()))
        .max()
        .unwrap_or(0);
    let waits_w = lines
        .iter()
        .map(|l| width(&format!("waits: {}", l.verdict.waits)))
        .max()
        .unwrap_or(0);
    let mut out = Vec::new();
    for (l, name) in lines.iter().zip(&names) {
        let v = &l.verdict;
        let (color, owner) = verdict_style(v);
        let stage = v.stage.to_string();
        let waits = format!("waits: {}", v.waits);
        let marker = match (any_removable, l.removable) {
            (false, _) => String::new(),
            (true, true) => "removable  ".to_string(),
            (true, false) => " ".repeat(width("removable  ")),
        };
        out.push(format!(
            "  {}{}  {marker}{}{}  {}{}  next: {}",
            paint(BOLD, name),
            pad(name_w, width(name)),
            paint(color, &stage),
            pad(stage_w, width(&stage)),
            paint(color, &waits),
            pad(waits_w, width(&waits)),
            if owner {
                paint(OWNER, &v.next)
            } else {
                v.next.clone()
            },
        ));
        out.extend(mr_lines.by_ref().take(l.mrs.len()));
    }
    out
}

/// For each consumer whose base locks an experiment input of common
/// (`common-next…`) behind its locked common, `<consumer> <base>: <next>
/// locked <rev> is behind <common> locked <rev> by N`
/// ([`common_next::behind_lines`]), compared in common's source; for a
/// repo that cannot be read, `<repo>: unknown (<why>)`. `bases`: each repo
/// but common, as [`base_locks_by_repo`] reads it.
fn next_behind_lines(
    config: &Config,
    fetcher: &Fetcher,
    bases: &[(String, Result<Option<BaseLock>>)],
) -> Vec<String> {
    let mut source = None;
    let mut out = Vec::new();
    for (name, read) in bases {
        let b = match read {
            Ok(Some(b)) => b,
            Ok(None) => continue,
            Err(e) => {
                // Without the repo's name that a reason may start with.
                let why = format!("{e:#}");
                let why = why.strip_prefix(&format!("{name}: ")).unwrap_or(&why);
                out.push(format!("  {}: unknown ({why})", paint(BOLD, name)));
                continue;
            }
        };
        let locks = CommonLocks::of(config, &b.lock);
        if !locks.has_both() {
            continue;
        }
        let dir = source.get_or_insert_with(|| {
            common_next::common_source(config, fetcher).map_err(|e| format!("{e:#}"))
        });
        let dir = dir.as_deref().map_err(String::as_str);
        for l in common_next::behind_lines(dir, &locks, false) {
            out.push(format!(
                "  {} {}: {l}",
                paint(BOLD, &b.repo),
                config.base_for(&b.repo)
            ));
        }
    }
    out
}

/// `swl ls [--no-fetch]`. Each workspace's rows come from `swl status`'s
/// computation, one workspace after another, with one fetcher, so that
/// each source is fetched once. `--no-fetch` neither fetches nor asks the
/// forge, and lists no open MRs.
pub fn run(config: &Config, no_fetch: bool) -> Result<()> {
    let root = config.workspaces()?;
    let fetcher = Fetcher::new(!no_fetch);
    let forge = (!no_fetch).then(ForgeReader::from_env);
    let reader: &dyn PrReader = match &forge {
        Some(r) => r,
        None => &Offline,
    };
    let mut held = Held::default();
    let lines: Vec<WorkspaceLine> = directories(&root)?
        .iter()
        .map(|dir| workspace_line(dir, config, reader, &fetcher, &mut held))
        .collect();
    let bases = base_locks_by_repo(config, &fetcher);
    let mut stdout = anstream::stdout();
    if lines.is_empty() {
        let _ = writeln!(stdout, "no workspaces in {}", root.display());
    } else {
        let _ = writeln!(stdout, "workspaces in {}:", root.display());
        for l in local_lines(&lines, style::stdout_colored(), mr_ref::links()) {
            let _ = writeln!(stdout, "{l}");
        }
    }
    let behind = next_behind_lines(config, &fetcher, &bases);
    if !behind.is_empty() {
        let _ = writeln!(
            stdout,
            "\nexperiments behind common, at the consumers' bases:"
        );
        for l in behind {
            let _ = writeln!(stdout, "{l}");
        }
    }
    let Some(reader) = &forge else {
        let _ = writeln!(
            stdout,
            "\n{}",
            paint(DIM, format!("{OFFLINE}: its open MRs are not listed"))
        );
        return Ok(());
    };
    let listing = open_mrs::list(config, reader);
    let groups = open_mrs::groups(listing.mrs.into_iter().filter(|m| !held.holds(m)));
    let _ = writeln!(stdout);
    if groups.is_empty() && listing.unread.is_empty() {
        let _ = writeln!(stdout, "no open MR on the forge that no workspace holds");
        return Ok(());
    }
    let _ = writeln!(stdout, "open on the forge, in no workspace:");
    let consumers = if groups.is_empty() {
        Ok(Vec::new())
    } else {
        consumer_names(config, &fetcher).map_err(|e| format!("{e:#}"))
    };
    let experiments = match groups.is_empty() {
        true => Default::default(),
        false => running_experiments(config, &fetcher, "swl ls").unwrap_or_else(|e| {
            tracing::debug!(
                target: "swl::ls",
                error = %format!("{e:#}"),
                "no MR is shown as a running experiment"
            );
            Default::default()
        }),
    };
    for l in open_mrs::lines(&groups, &consumers, &experiments) {
        let _ = writeln!(stdout, "{l}");
    }
    for (repo, why) in &listing.unread {
        let _ = writeln!(stdout, "  {}: not read ({why})", paint(BOLD, repo));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::{status::RowFacts, workspace::Checkout};

    fn row(name: &str, under: &[(&str, &str)], stage: Stage, next: &str) -> Row {
        Row {
            name: name.into(),
            follows: None,
            under: under
                .iter()
                .map(|(c, p)| (c.to_string(), p.to_string()))
                .collect(),
            verdict: Verdict {
                stage,
                next: next.into(),
                waits: Waits::Anyone,
                landable: false,
                base_lock_moved: false,
            },
            details: Vec::new(),
            facts: RowFacts::None,
        }
    }

    fn workspace() -> Workspace {
        Workspace {
            root: PathBuf::from("/ws"),
            checkouts: vec![Checkout {
                name: "swan-lake".into(),
                dir: PathBuf::from("/ws/swan-lake"),
                shared: None,
            }],
        }
    }

    #[test]
    fn a_workspace_line_is_its_least_advanced_root_with_a_step() {
        let ws = workspace();
        let landed = || row("a", &[], Stage::Landed, "-");
        let open = || row("b", &[], Stage::MrOpen { draft: false }, "wait for CI");
        let local = || row("c", &[], Stage::Local, "swl publish c");
        let pick = |rows: &[Row]| summary(&ws, rows).next;
        assert_eq!(pick(&[landed(), open()]), "wait for CI");
        // The other roots with a step at another stage are named.
        assert_eq!(
            pick(&[landed(), open(), local()]),
            "swl publish c (+ b: MR open)"
        );
        let merged = row("n", &[], Stage::Merged, "remove the workspace");
        let ci = |name| row(name, &[], Stage::Ci(CiState::Green), "swl land");
        assert_eq!(pick(&[ci("s"), merged]), "swl land (+ n: merged)");
        assert_eq!(pick(&[ci("s"), ci("t")]), "swl land");
        // Rows below a consumer count through the consumer's verdict only.
        let child = row("x@lib", &[("a", "lib")], Stage::Local, "swl publish a");
        assert_eq!(pick(&[child, landed(), open()]), "wait for CI");
        let unknown = row("d", &[], Stage::Unknown("x".into()), "-");
        assert_eq!(
            summary(&ws, &[local(), unknown]).stage,
            Stage::Unknown("x".into())
        );
        let no_change = row(
            "e",
            &[],
            Stage::NoChange("HEAD is in origin/master".into()),
            "-",
        );
        assert_eq!(summary(&ws, &[no_change, landed()]).stage, Stage::Landed);
        let empty = Workspace {
            root: PathBuf::from("/ws"),
            checkouts: Vec::new(),
        };
        assert_eq!(
            summary(&empty, &[]).stage,
            Stage::NoChange("no checkouts".into())
        );
    }

    #[test]
    fn workspace_names_link_to_their_roots_and_the_columns_stay_aligned() {
        let line = |name: &str, stage: Stage, removable: bool| WorkspaceLine {
            name: name.into(),
            root: PathBuf::from("/w").join(name),
            verdict: Verdict {
                stage,
                next: "swl land".into(),
                waits: Waits::Owner,
                landable: false,
                base_lock_moved: false,
            },
            removable,
            mrs: Vec::new(),
        };
        let lines = [
            line("SL-1-a", Stage::Merged, true),
            line("SL-0002-longer name", Stage::Local, false),
        ];
        let plain = local_lines(&lines, false, false);
        let linked = local_lines(&lines, true, true);
        let visible: Vec<String> = linked
            .iter()
            .map(|l| anstream::adapter::strip_str(l).to_string())
            .collect();
        assert_eq!(
            visible,
            [
                "  SL-1-a [tab]               removable  merged  waits: owner  next: swl land",
                "  SL-0002-longer name [tab]             local   waits: owner  next: swl land",
            ]
        );
        // Without links the same columns, without `[tab]`.
        let plain: Vec<String> = plain
            .iter()
            .map(|l| anstream::adapter::strip_str(l).to_string())
            .collect();
        assert_eq!(
            plain,
            [
                "  SL-1-a               removable  merged  waits: owner  next: swl land",
                "  SL-0002-longer name             local   waits: owner  next: swl land",
            ]
        );
        assert!(!local_lines(&lines, false, false)[0].contains("\x1b]8;"));
        let uri = |name: &str| workspace_link::render(true, &PathBuf::from("/w").join(name), name);
        assert!(linked[0].contains(&uri("SL-1-a")), "{:?}", linked[0]);
        assert!(
            linked[1].contains(&uri("SL-0002-longer name")),
            "{:?}",
            linked[1]
        );
        assert!(linked[1].contains("file://"), "{:?}", linked[1]);
        assert!(
            linked[1].contains("/w/SL-0002-longer%20name#tab"),
            "{:?}",
            linked[1]
        );
    }
}
