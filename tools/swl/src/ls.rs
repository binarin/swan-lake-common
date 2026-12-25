//! `swl ls`: all work in progress. One line per workspace below the repos
//! config's `workspaces` directory, with where its change stands (from
//! `swl status`'s rows) and whether `swl ws prune` would remove it, and
//! below it the workspace's open MRs, those that wait for the owner marked;
//! then the
//! consumers whose base locks an experiment of common (`common-next…`)
//! behind their locked common; then those whose base locks common behind
//! its promotion branch (`swan-lake-current`), which `swl bump` moves
//! ([`behind_promoted`]); then the forge's open MRs that no workspace
//! holds, grouped by change, each group with the `swl start --from` that
//! joins it; common's MR of a running experiment is marked so.
//!
//! The workspaces are read on up to [`WORKERS`] threads, beside the
//! consumers' base locks and the forge's open MRs, with one memoised forge
//! reader and fetcher ([`ForgeReader::memoised`], [`Fetcher::memoised`]);
//! the output is as if they were read one after another. `--local` lists
//! each workspace's checkouts from local git alone.

use std::{
    io::Write,
    path::{Path, PathBuf},
    thread,
};

use anyhow::{Result, bail};

use crate::{
    behind_promoted,
    bump::{BaseLock, base_locks_by_repo, consumer_names, running_experiments},
    common_next::{self, CommonLocks},
    config::Config,
    follow::display,
    forge::{self, CiState, ForgeReader, PrInfo, PrReader},
    git::{checkout_record, git, git_ok},
    manifest::Manifest,
    memo::parallel_map,
    mr_ref::{self, MrRef},
    open_mrs::{self, Held, Listing, MrLine, OpenMr},
    remote_hosts,
    status::{self, MrRead, Row, RowFacts, Stage, Verdict, WAIT_FOR_ENTRY, Waits},
    status_tree::verdict_style,
    style::{self, BOLD, DIM, OWNER, Tone, pad, paint, width},
    workspace::Workspace,
    workspace_link,
    workspace_location::directories,
    ws_add::{Fetcher, base_remote},
    ws_prune,
};

/// Workspaces read at a time.
const WORKERS: usize = 8;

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

/// Whether `v` is unknown only because `--no-fetch` does not read the forge
/// ([`Offline`]).
pub(crate) fn unread_offline(v: &Verdict) -> bool {
    matches!(&v.stage, Stage::Unknown(why) if why.contains(OFFLINE))
}

/// One workspace's line.
struct WorkspaceLine {
    name: String,
    /// Its directory, which its name links to.
    root: PathBuf,
    verdict: Verdict,
    /// The verdicts of all its rows (`verdict` alone when they cannot be
    /// read), for `swl ls --follow`.
    verdicts: Vec<Verdict>,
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
        Stage::MrOpen { .. }
        | Stage::Obsolete(_)
        | Stage::Experiment(_)
        | Stage::DoNotLand
        | Stage::Stacked(_) => 4,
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
        .filter(|r| {
            r.under.is_empty() || matches!(r.verdict.stage, Stage::Experiment(_) | Stage::DoNotLand)
        })
        .collect();
    let Some((chosen, _)) = roots.iter().enumerate().min_by_key(|(i, r)| {
        let v = &r.verdict;
        let class = match (&v.stage, v.next == "-") {
            (Stage::DoNotLand, _) => 0,
            (Stage::Unknown(_), _) => 1,
            (_, false) => 2,
            (_, true) => 3,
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
/// the workspace's branch ([`Workspace::branch`]) in its consumers' repos, also with the checkout detached or on
/// another branch, and its consumers' `swl.toml` entries.
pub(crate) fn hold(ws: &Workspace, config: &Config, held: &mut Held) {
    let ws_branch = ws.branch(config);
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
                .filter(|(info, _)| info.state == crate::forge::PrState::Open)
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
    let name = workspace_link::name_of(dir);
    let _span = tracing::debug_span!("workspace", %name).entered();
    let ws = match Workspace::scan(dir) {
        Ok(ws) => ws,
        Err(e) => {
            return WorkspaceLine {
                name,
                root: dir.to_path_buf(),
                verdict: unknown(&e),
                verdicts: vec![unknown(&e)],
                removable: false,
                mrs: Vec::new(),
            };
        }
    };
    hold(&ws, config, held);
    let (verdict, verdicts, mrs) = match status::collect(&ws, config, reader, fetcher) {
        Ok(rows) => (
            summary(&ws, &rows),
            rows.iter().map(|r| r.verdict.clone()).collect(),
            open_mrs(&rows),
        ),
        Err(e) => (unknown(&e), vec![unknown(&e)], Vec::new()),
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
        verdicts,
        removable,
        mrs,
    }
}

/// `<name>  [removable]  <stage>  waits: <who>  next: <step>`, the columns
/// aligned and coloured as `status` colours a row, the name a link to the
/// workspace with `links` ([`workspace_link`]); below each, its open MRs'
/// lines ([`open_mrs::mr_blocks`], aligned across the workspaces, the
/// titles wrapped at `wrap_width` when there is one).
fn local_lines(
    lines: &[WorkspaceLine],
    colour: bool,
    links: bool,
    wrap_width: Option<usize>,
) -> Vec<String> {
    let items: Vec<MrLine> = lines
        .iter()
        .flat_map(|l| &l.mrs)
        .map(|(mr, owner)| MrLine {
            mr,
            note: None,
            owner: *owner,
        })
        .collect();
    let mut mr_blocks = open_mrs::mr_blocks(&items, colour, wrap_width).into_iter();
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
        out.extend(mr_blocks.by_ref().take(l.mrs.len()).flatten());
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

/// The consumers whose base locks common behind its promotion branch
/// ([`behind_promoted`]): the heading and a line per input behind; then
/// the line of common's master ahead of the branch, if it is
/// ([`behind_promoted::PromotedTip::unpromoted`]). `None` when the branch
/// or its tip cannot be read (no consumer, not fetched yet), which the
/// other sections say.
fn promoted_behind_lines(
    config: &Config,
    fetcher: &Fetcher,
    bases: &[(String, Result<Option<BaseLock>>)],
) -> Option<(String, Vec<String>, Option<String>)> {
    let tip = match behind_promoted::promoted_tip(config, fetcher, "swl ls") {
        Ok(tip) => tip,
        Err(e) => {
            tracing::debug!(
                target: "swl::ls",
                error = %format!("{e:#}"),
                "no consumer is shown behind the promoted common"
            );
            return None;
        }
    };
    Some((
        behind_promoted::heading(&tip),
        behind_promoted::base_lines(config, bases, &tip),
        tip.unpromoted().map(|u| u.line),
    ))
}

/// Joins a thread of [`thread::scope`], passing on its panic.
fn joined<T>(handle: thread::ScopedJoinHandle<'_, T>) -> T {
    handle
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// What `swl ls` prints, in its order.
pub(crate) enum Printed {
    /// A line on stdout.
    Out(String),
    /// Lines told on stderr ([`style::replay`]).
    Told(Vec<String>),
}

/// One reading of `swl ls`: what it prints, and each workspace's name, the
/// verdict of its line and the verdicts of all its rows.
pub(crate) struct Look {
    pub(crate) printed: Vec<Printed>,
    pub(crate) workspaces: Vec<(String, Verdict, Vec<Verdict>)>,
}

/// The width `swl ls` wraps its MR titles at: `--width`, else the
/// terminal's columns when stdout is one ([`display::terminal_size`]);
/// `None`, wrapping nothing, for other output.
pub(crate) fn wrap_width(flag: Option<usize>) -> Option<usize> {
    use std::io::IsTerminal;
    flag.or_else(|| match std::io::stdout().is_terminal() {
        true => display::terminal_size().map(|(_, cols)| cols),
        false => None,
    })
}

/// `swl ls [--no-fetch] [--width N]`: [`look`], printed, the MR titles
/// wrapped at `wrap_width`.
pub fn run(config: &Config, no_fetch: bool, wrap_width: Option<usize>) -> Result<()> {
    let mut stdout = anstream::stdout();
    for p in look(config, no_fetch, wrap_width)?.printed {
        match p {
            Printed::Out(line) => {
                let _ = writeln!(stdout, "{line}");
            }
            Printed::Told(lines) => style::replay(lines),
        }
    }
    Ok(())
}

/// What `swl ls [--no-fetch]` prints. Each workspace's rows come from `swl
/// status`'s computation, the workspaces on [`WORKERS`] threads, with one
/// fetcher, so that each source is fetched once; the consumers' base locks
/// and the forge's open MRs are read beside them. What the threads tell on
/// stderr comes in the order of reading one after another. `--no-fetch`
/// neither fetches nor asks the forge, and lists no open MRs. A host that
/// could not be reached is not asked again, and is named at the end. The
/// MR titles wrap at `wrap_width` when there is one ([`open_mrs::mr_blocks`]).
pub(crate) fn look(config: &Config, no_fetch: bool, wrap_width: Option<usize>) -> Result<Look> {
    let root = config.workspaces()?;
    let fetcher = Fetcher::memoised(!no_fetch);
    let forge = (!no_fetch).then(|| ForgeReader::from_env().memoised());
    let reader: &(dyn PrReader + Sync) = match &forge {
        Some(r) => r,
        None => &Offline,
    };
    let dirs = directories(&root)?;
    let (read, bases_told, (behind, behind_told), promoted, listing) = thread::scope(|s| {
        let fetcher = &fetcher;
        let bases = s.spawn(move || {
            let (bases, told) = style::captured(|| base_locks_by_repo(config, fetcher));
            let behind = style::captured(|| next_behind_lines(config, fetcher, &bases));
            let promoted = promoted_behind_lines(config, fetcher, &bases);
            (told, behind, promoted)
        });
        let listing = forge
            .as_ref()
            .map(|r| s.spawn(move || style::captured(|| open_mrs::list(config, r))));
        let read = parallel_map(&dirs, WORKERS, |dir| {
            style::captured(|| {
                let mut held = Held::default();
                let line = workspace_line(dir, config, reader, fetcher, &mut held);
                (line, held)
            })
        });
        let (bases_told, behind, promoted) = joined(bases);
        (read, bases_told, behind, promoted, listing.map(joined))
    });
    let mut printed = Vec::new();
    let out = |printed: &mut Vec<Printed>, line: String| printed.push(Printed::Out(line));
    let mut held = Held::default();
    let mut lines = Vec::new();
    for ((line, h), told) in read {
        printed.push(Printed::Told(told));
        for (repo, branches) in h.branches {
            held.branches.entry(repo).or_default().extend(branches);
        }
        held.entries.extend(h.entries);
        lines.push(line);
    }
    printed.push(Printed::Told(bases_told));
    if lines.is_empty() {
        out(&mut printed, format!("no workspaces in {}", root.display()));
    } else {
        out(&mut printed, format!("workspaces in {}:", root.display()));
        for l in local_lines(&lines, style::stdout_colored(), mr_ref::links(), wrap_width) {
            out(&mut printed, l);
        }
    }
    let lander = crate::lander::ls_lines(config, style::stdout_colored());
    if !lander.is_empty() {
        out(&mut printed, String::new());
        for l in lander {
            out(&mut printed, l);
        }
    }
    printed.push(Printed::Told(behind_told));
    if !behind.is_empty() {
        out(&mut printed, String::new());
        out(
            &mut printed,
            "experiments behind common, at the consumers' bases:".to_string(),
        );
        for l in behind {
            out(&mut printed, l);
        }
    }
    if let Some((heading, lines, unpromoted)) = promoted {
        if !lines.is_empty() {
            out(&mut printed, String::new());
            out(&mut printed, heading);
            for l in lines {
                out(&mut printed, l);
            }
        }
        if let Some(line) = unpromoted {
            out(&mut printed, String::new());
            out(&mut printed, line);
        }
    }
    match listing {
        None => {
            out(&mut printed, String::new());
            out(
                &mut printed,
                paint(DIM, format!("{OFFLINE}: its open MRs are not listed")),
            );
        }
        Some((listing, told)) => {
            printed.push(Printed::Told(told));
            printed.extend(forge_lines(config, &fetcher, listing, &held, wrap_width));
        }
    }
    if let Some(hint) = unreachable_hint(&remote_hosts::unreachable_hosts()) {
        printed.push(Printed::Told(vec![style::line("swl ls", Tone::Warn, hint)]));
    }
    let workspaces = lines
        .into_iter()
        .map(|l| (l.name, l.verdict, l.verdicts))
        .collect();
    Ok(Look {
        printed,
        workspaces,
    })
}

/// The forge's open MRs that no workspace `held`, grouped by change, as
/// printed, the titles wrapped at `wrap_width` when there is one.
fn forge_lines(
    config: &Config,
    fetcher: &Fetcher,
    listing: Listing,
    held: &Held,
    wrap_width: Option<usize>,
) -> Vec<Printed> {
    let mut printed = vec![Printed::Out(String::new())];
    let groups = open_mrs::groups(listing.mrs.into_iter().filter(|m| !held.holds(m)));
    if groups.is_empty() && listing.unread.is_empty() {
        printed.push(Printed::Out(
            "no open MR on the forge that no workspace holds".to_string(),
        ));
        return printed;
    }
    printed.push(Printed::Out(
        "open on the forge, in no workspace:".to_string(),
    ));
    let ((consumers, experiments), told) = style::captured(|| {
        let consumers = if groups.is_empty() {
            Ok(Vec::new())
        } else {
            consumer_names(config, fetcher).map_err(|e| format!("{e:#}"))
        };
        let experiments = match groups.is_empty() {
            true => Default::default(),
            false => running_experiments(config, fetcher, "swl ls").unwrap_or_else(|e| {
                tracing::debug!(
                    target: "swl::ls",
                    error = %format!("{e:#}"),
                    "no MR is shown as a running experiment"
                );
                Default::default()
            }),
        };
        (consumers, experiments)
    });
    printed.push(Printed::Told(told));
    for l in open_mrs::lines(&groups, &consumers, &experiments, wrap_width) {
        printed.push(Printed::Out(l));
    }
    for (repo, why) in &listing.unread {
        printed.push(Printed::Out(format!(
            "  {}: not read ({why})",
            paint(BOLD, repo)
        )));
    }
    printed
}

/// The hint after a run in which hosts (`host:port`) could not be reached:
/// the forge's (its API's or git's) first.
fn unreachable_hint(hosts: &[String]) -> Option<String> {
    let forge_hosts = [forge::api_base(), forge::git_base()].map(|b| remote_hosts::host_of(&b));
    let what = match hosts {
        [] => return None,
        _ if hosts.iter().any(|h| forge_hosts.contains(&Some(h.clone()))) => "forge".to_string(),
        _ => hosts.join(", "),
    };
    Some(format!("{what} unreachable: try swl ls --no-fetch"))
}

/// A checkout's cell of `swl ls --local`: `<repo> <branch>`, or
/// `(detached)`, then `+N` for the commits on no remote-tracking branch of
/// its base's remote, nor in the remote commit it was recorded at (an AGit
/// MR's head, which no branch has: [`checkout_record`]), and `dirty` for
/// uncommitted changes or untracked files (but swl's generated
/// `.envrc.local`).
fn local_cell(config: &Config, repo: &str, dir: &Path) -> String {
    let branch = git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .unwrap_or_else(|| "(detached)".to_string());
    let mut cell = format!("{repo} {branch}");
    let ahead = match base_remote(dir, config.base_for(repo)) {
        Ok(Some(remote)) => {
            let remotes = format!("--remotes={remote}");
            let recorded = checkout_record(dir);
            let mut args = vec!["rev-list", "--count", "HEAD", "--not", &remotes];
            args.extend(recorded.as_deref());
            git(dir, &args).map(|n| n.parse::<u64>().unwrap_or(0))
        }
        Ok(None) => Ok(0),
        Err(e) => Err(e),
    };
    match ahead {
        Ok(0) => {}
        Ok(n) => cell.push_str(&format!(" +{n}")),
        Err(e) => cell.push_str(&format!(" +? ({e:#})")),
    }
    match ws_prune::uncommitted(dir) {
        Ok(changes) if changes.is_empty() => {}
        Ok(_) => cell.push_str(" dirty"),
        Err(e) => cell.push_str(&format!(" dirty? ({e:#})")),
    }
    cell
}

/// The cells of a workspace's `swl ls --local` line, one per checkout.
fn local_cells(config: &Config, dir: &Path) -> Vec<String> {
    let ws = match Workspace::scan(dir) {
        Ok(ws) => ws,
        Err(e) => return vec![format!("unknown ({e:#})")],
    };
    if ws.checkouts.is_empty() {
        return vec!["no checkouts".to_string()];
    }
    ws.checkouts
        .iter()
        .map(|c| {
            let repo = c
                .shared
                .as_ref()
                .map_or(c.name.as_str(), |(r, _)| r.as_str());
            local_cell(config, repo, &c.dir)
        })
        .collect()
}

/// `  <name>  <cell>  <cell> …`: the names linked with `links`
/// ([`workspace_link`]) and aligned, and each column of cells too.
fn local_listing(lines: &[(PathBuf, Vec<String>)], links: bool) -> Vec<String> {
    let names: Vec<String> = lines
        .iter()
        .map(|(root, _)| workspace_link::render(links, root, &workspace_link::name_of(root)))
        .collect();
    let name_w = names.iter().map(|n| width(n)).max().unwrap_or(0);
    let columns = lines.iter().map(|(_, c)| c.len()).max().unwrap_or(0);
    let cell_w: Vec<usize> = (0..columns)
        .map(|i| {
            lines
                .iter()
                .filter_map(|(_, c)| c.get(i))
                .map(|c| width(c))
                .max()
                .unwrap_or(0)
        })
        .collect();
    lines
        .iter()
        .zip(&names)
        .map(|((_, cells), name)| {
            let mut line = format!("  {}", paint(BOLD, name));
            let mut used = width(name);
            let mut w = name_w;
            for (cell, cw) in cells.iter().zip(&cell_w) {
                line.push_str(&pad(w, used));
                line.push_str("  ");
                line.push_str(cell);
                (used, w) = (width(cell), *cw);
            }
            line
        })
        .collect()
}

/// `swl ls --local`: per workspace its checkouts from local git only, read
/// on [`WORKERS`] threads: no forge, no fetch, no status.
pub fn run_local(config: &Config) -> Result<()> {
    let root = config.workspaces()?;
    let dirs = directories(&root)?;
    let lines: Vec<(PathBuf, Vec<String>)> = parallel_map(&dirs, WORKERS, |dir| {
        (dir.clone(), local_cells(config, dir))
    });
    let mut stdout = anstream::stdout();
    if lines.is_empty() {
        let _ = writeln!(stdout, "no workspaces in {}", root.display());
    } else {
        let _ = writeln!(stdout, "workspaces in {}:", root.display());
        for l in local_listing(&lines, mr_ref::links()) {
            let _ = writeln!(stdout, "{l}");
        }
    }
    let lander = crate::lander::ls_lines(config, style::stdout_colored());
    if !lander.is_empty() {
        let _ = writeln!(stdout);
        for l in lander {
            let _ = writeln!(stdout, "{l}");
        }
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
            verdicts: Vec::new(),
            removable,
            mrs: Vec::new(),
        };
        let lines = [
            line("SL-1-a", Stage::Merged, true),
            line("SL-0002-longer name", Stage::Local, false),
        ];
        let plain = local_lines(&lines, false, false, None);
        let linked = local_lines(&lines, true, true, None);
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
        assert!(!plain[0].contains("\x1b]8;"), "{:?}", plain[0]);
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
        let link = |name: &str| workspace_link::render(true, &PathBuf::from("/w").join(name), name);
        assert!(linked[0].contains(&link("SL-1-a")), "{:?}", linked[0]);
        assert!(
            linked[1].contains(&link("SL-0002-longer name")),
            "{:?}",
            linked[1]
        );
        assert!(
            linked[1].contains("/w/SL-0002-longer%20name#tab"),
            "{:?}",
            linked[1]
        );
    }

    #[test]
    fn a_wrapped_title_stays_in_its_mrs_block_under_its_workspace() {
        let mr = |repo: &str, number: u64, branch: &str, title: &str| OpenMr {
            repo: repo.into(),
            info: PrInfo {
                agit: None,
                number,
                state: forge::PrState::Open,
                head_sha: "0".repeat(40),
                head_ref: branch.into(),
                title: title.into(),
                draft: false,
                base_ref: Some("master".into()),
                head_repo: None,
                merge_base: None,
            },
        };
        let line = |name: &str, mrs: Vec<(OpenMr, bool)>| WorkspaceLine {
            name: name.into(),
            root: PathBuf::from("/w").join(name),
            verdict: Verdict {
                stage: Stage::Local,
                next: "swl publish".into(),
                waits: Waits::Anyone,
                landable: false,
                base_lock_moved: false,
            },
            verdicts: Vec::new(),
            removable: false,
            mrs,
        };
        let long = mr(
            "swan-lake",
            4,
            "sl-1-a",
            "Wrap the MR titles as a table column",
        );
        let short = mr("zwanenzang", 12, "sl-2-b", "t");
        let lines = [
            line("SL-1-a", vec![(long.clone(), false)]),
            line("SL-2-b", vec![(short.clone(), false)]),
        ];
        let out: Vec<String> = local_lines(&lines, false, false, Some(50))
            .iter()
            .map(|l| anstream::adapter::strip_str(l).to_string())
            .collect();
        // The title column starts at 33 for both MRs: 16 columns of room.
        assert_eq!(
            out,
            [
                "  SL-1-a  local  waits: anyone  next: swl publish".to_string(),
                "    swan-lake#4    open  sl-1-a  Wrap the MR".to_string(),
                format!("{}titles as a", " ".repeat(33)),
                format!("{}table column{}", " ".repeat(33), long.mr_ref().line_end()),
                "  SL-2-b  local  waits: anyone  next: swl publish".to_string(),
                format!(
                    "    zwanenzang#12  open  sl-2-b  t{}",
                    short.mr_ref().line_end()
                ),
            ]
        );
    }
}
