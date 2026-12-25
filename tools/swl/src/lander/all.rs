//! `swl land --all`: the set of changes that are ready, which `swl land`
//! queues for the lander once the owner says so ([`confirm`]), or prints
//! with `--dry-run`.
//!
//! The set ([`read`]) is read from the forge's open MRs of every
//! configured repo ([`open_mrs::list`]). A change is an MR that no other
//! open MR's `swl.toml` names, with the MRs its own `swl.toml` names; the
//! MR is what is queued, the MRs it names come with it as they do for `swl
//! land <MR>`. A change is ready when it waits only on the owner or on CI,
//! as `swl status <repo>#<N>` tells it ([`status::collect_from`]), with a
//! `WIP:` draft read as ready, for the lander marks it ready as it boards
//! ([`WipReady`]); an MR whose own CI is still pending is ready too. It is
//! left out, with the reason, when it is swl's own (a train MR, the bump
//! MR, the MR of a running experiment), merges into another branch than
//! its repo's base, or when one of its MRs is closed, a draft without a
//! `WIP:` title, or has its own CI failing; or when its status waits for
//! anyone or for a publish, or cannot be read. A base that moved
//! `flake.lock` (`swl status` says `swl refresh`) does not leave it out:
//! the landing rebases or relocks it. A change whose workspace exists is
//! left out too when that workspace waits for a publish, as the lander
//! leaves it out of a train.

use std::{
    io::{BufRead, IsTerminal, Write},
    path::Path,
};

use anyhow::{Result, bail};

use crate::{
    bump::{self, running_experiments},
    config::Config,
    experiment::RunningExperiments,
    follow::Target,
    forge::{ActionRun, CiState, PrInfo, PrReader, PrState, StatusCheck, has_wip_title},
    memo::parallel_map,
    mr_ref::MrRef,
    open_mrs::{self, OpenMr},
    start,
    status::{self, Row, Stage, Waits},
    style::{self, BOLD, Tone, pad, paint, width},
    workspace::Workspace,
    workspace_link, workspace_location,
    ws_add::Fetcher,
};

const CMD: &str = "swl land";

/// Changes read at a time.
const WORKERS: usize = 8;

/// A change of the set: its MR, which is queued, and the MRs its
/// `swl.toml` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ready {
    pub(crate) mr: MrRef,
    pub(crate) named: Vec<MrRef>,
    /// Its stage as `swl status` says it: `CI green`, `CI pending`.
    pub(crate) stage: String,
}

/// A change left out of the set, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeftOut {
    pub(crate) mr: MrRef,
    pub(crate) named: Vec<MrRef>,
    pub(crate) why: String,
}

/// What `swl land --all` takes: the changes that are ready, in the order
/// of the forge's listing, and those left out; and the repos whose MRs
/// could not be listed, with why.
#[derive(Debug, Default)]
pub(crate) struct Set {
    pub(crate) ready: Vec<Ready>,
    pub(crate) left_out: Vec<LeftOut>,
    pub(crate) unread: Vec<(String, String)>,
}

impl Set {
    /// The targets to queue: each ready change's MR.
    pub(crate) fn targets(&self) -> Vec<Target> {
        self.ready
            .iter()
            .map(|r| Target::Mr {
                from: format!("{}#{}", r.mr.repo, r.mr.number),
                workspace: None,
            })
            .collect()
    }

    /// What `--all` prints of the set: the ready changes, then those left
    /// out, each line `  <MR> (with <MRs it names>)  <stage or reason>`,
    /// the second column aligned across both lists; then a warning per repo
    /// whose MRs could not be listed.
    pub(crate) fn lines(&self) -> Vec<String> {
        let label = |mr: &MrRef, named: &[MrRef]| match named {
            [] => mr.link(),
            named => format!(
                "{} (with {})",
                mr.link(),
                named.iter().map(MrRef::link).collect::<Vec<_>>().join(", ")
            ),
        };
        let ready: Vec<(String, &str)> = self
            .ready
            .iter()
            .map(|r| (label(&r.mr, &r.named), r.stage.as_str()))
            .collect();
        let left_out: Vec<(String, &str)> = self
            .left_out
            .iter()
            .map(|l| (label(&l.mr, &l.named), l.why.as_str()))
            .collect();
        let w = ready
            .iter()
            .chain(&left_out)
            .map(|(l, _)| width(l))
            .max()
            .unwrap_or(0);
        let row = |(l, text): &(String, &str)| {
            format!("  {}{}  {text}", paint(BOLD, l), pad(w, width(l)))
        };
        let mut out = vec![match ready.len() {
            0 => style::line(CMD, Tone::Plain, "--all: no change is ready"),
            1 => style::line(CMD, Tone::Owner, "--all: 1 change is ready:"),
            n => style::line(CMD, Tone::Owner, format!("--all: {n} changes are ready:")),
        }];
        out.extend(ready.iter().map(row));
        if !left_out.is_empty() {
            out.push(style::line(
                CMD,
                Tone::Plain,
                format!("--all: {} left out:", left_out.len()),
            ));
            out.extend(left_out.iter().map(row));
        }
        for (repo, why) in &self.unread {
            out.push(style::line(
                CMD,
                Tone::Warn,
                format!("--all: warning: the open MRs of {repo} cannot be listed ({why})"),
            ));
        }
        out
    }
}

/// A reader that reads a draft with a `WIP:` title as ready, as the lander
/// marks it ready when it boards: for the stage of `swl status`, which
/// would say `MR open (draft)` rather than its CI.
struct WipReady<'a>(&'a (dyn PrReader + Sync));

/// `info`, a `WIP:` draft read as ready.
fn wip_ready(mut info: PrInfo) -> PrInfo {
    if info.draft && has_wip_title(&info) {
        info.draft = false;
    }
    info
}

impl PrReader for WipReady<'_> {
    fn pr(&self, repo: &str, number: u64) -> Result<Option<PrInfo>> {
        Ok(self.0.pr(repo, number)?.map(wip_ready))
    }

    fn commit_status(&self, repo: &str, sha: &str) -> Result<Option<CiState>> {
        self.0.commit_status(repo, sha)
    }

    fn open_pr_from(&self, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
        Ok(self.0.open_pr_from(repo, base, branch)?.map(wip_ready))
    }

    fn pr_of_branch(&self, repo: &str, base: &str, branch: &str) -> Result<Option<PrInfo>> {
        Ok(self.0.pr_of_branch(repo, base, branch)?.map(wip_ready))
    }

    fn open_prs(&self, repo: &str) -> Result<Option<Vec<PrInfo>>> {
        Ok(self
            .0
            .open_prs(repo)?
            .map(|prs| prs.into_iter().map(wip_ready).collect()))
    }

    fn mr_runs(
        &self,
        repo: &str,
        number: u64,
        head: &str,
        workflow: &str,
    ) -> Result<Vec<ActionRun>> {
        self.0.mr_runs(repo, number, head, workflow)
    }

    fn head_runs(&self, repo: &str, head: &str) -> Result<Vec<ActionRun>> {
        self.0.head_runs(repo, head)
    }

    fn status_checks(&self, repo: &str, sha: &str) -> Result<Option<Vec<StatusCheck>>> {
        self.0.status_checks(repo, sha)
    }

    fn required_checks(&self, repo: &str, branch: &str) -> Result<Option<Vec<String>>> {
        self.0.required_checks(repo, branch)
    }

    fn not_found(&self) -> &'static str {
        self.0.not_found()
    }
}

/// Why `mr` is swl's own, which `--all` leaves out: a train MR, the bump
/// MR, or common's MR of a running experiment.
fn swls_own(mr: &OpenMr, experiments: &RunningExperiments) -> Option<String> {
    if mr.is_train() {
        return Some("swl's own: the lander's train MR".to_string());
    }
    if mr.is_bump() {
        return Some("swl's own: the MR of swl bump".to_string());
    }
    let inputs = experiments.of_mr(&mr.repo, &mr.info.head_ref);
    if !inputs.is_empty() {
        let inputs: Vec<String> = inputs.iter().map(ToString::to_string).collect();
        return Some(format!(
            "swl's own: the MR of the running experiment {}",
            inputs.join(", ")
        ));
    }
    None
}

/// Why the MR `mr`, as `info` reads it, keeps its change out of the set:
/// closed, into another branch than `base_branch`, a draft without a
/// `WIP:` title, or its own CI failing. `None` for one that may land,
/// also one merged already.
fn forge_reason(
    mr: &MrRef,
    info: &PrInfo,
    base_branch: &str,
    reader: &dyn PrReader,
) -> Result<Option<String>> {
    let which = mr.link();
    if let Some(why) = info.landing_hold(&which) {
        return Ok(Some(why));
    }
    match &info.state {
        PrState::Merged { .. } => return Ok(None),
        PrState::ClosedUnmerged => {
            return Ok(Some(format!("{which} is closed without merging")));
        }
        PrState::Open => {}
    }
    if info.base_ref.as_deref() != Some(base_branch) {
        return Ok(Some(format!(
            "{which} merges into {}, not {base_branch}",
            info.base_ref
                .as_deref()
                .unwrap_or("a branch the forge does not name")
        )));
    }
    if info.draft && !has_wip_title(info) {
        return Ok(Some(format!(
            "{which} is a draft without a WIP: title: mark it ready"
        )));
    }
    if let Some(CiState::Failing(s)) = reader.commit_status(&mr.repo, &info.head_sha)? {
        return Ok(Some(format!("{which}: its own CI is failing ({s})")));
    }
    Ok(None)
}

/// Why `rows` wait for a publish: the first row whose next step is `swl
/// publish`.
fn publish_wait(rows: &[Row]) -> Option<String> {
    rows.iter()
        .find(|r| r.verdict.next.contains("swl publish"))
        .map(|r| format!("waits for a publish ({}: {})", r.label(), r.verdict.next))
}

/// The change of `mr` as `swl status` tells it, read with `reader` (a
/// `WIP:` draft as ready): its stage when it waits only on the owner or on
/// nobody (CI), or on a rebase that the landing makes; else why it is left
/// out. Its workspace, when there is one, must not wait for a publish.
fn status_reason(
    config: &Config,
    cwd: &Path,
    mr: &OpenMr,
    reader: &dyn PrReader,
    fetcher: &Fetcher,
) -> Result<String, String> {
    let rows = status::collect_from(config, &mr.which(), reader, fetcher)
        .map_err(|e| format!("its status cannot be read: {e:#}"))?;
    if let Some(why) = status::landing_hold(&rows) {
        return Err(why.to_string());
    }
    if let Some(why) = publish_wait(&rows) {
        return Err(why);
    }
    let workspace = workspace_location::for_land_from(config, cwd, mr.info.branch(), None)
        .ok()
        .filter(|w| w.is_dir());
    if let Some(dir) = workspace {
        let name = workspace_link::name_of(&dir);
        let rows = Workspace::scan(&dir)
            .and_then(|ws| status::collect(&ws, config, reader, fetcher))
            .map_err(|e| format!("the status of its workspace {name} cannot be read: {e:#}"))?;
        if let Some(why) = status::landing_hold(&rows) {
            return Err(why.to_string());
        }
        if let Some(why) = publish_wait(&rows) {
            return Err(format!("its workspace {name} {why}"));
        }
    }
    let Some(v) = rows.iter().rfind(|r| r.name == mr.repo).map(|r| &r.verdict) else {
        return Err("swl status has no row of it".to_string());
    };
    match &v.stage {
        Stage::Unknown(why) => return Err(format!("unknown ({why})")),
        Stage::Experiment(_) => return Err(format!("swl's own: {}", v.stage)),
        _ => {}
    }
    if v.waits == Waits::Anyone && !v.base_lock_moved {
        return Err(format!("waits for anyone: {}", v.next));
    }
    Ok(v.stage.to_string())
}

/// The changes among `named`, the MRs that each MR's `swl.toml` names (by
/// index in the same order): the indexes of the MRs that no other MR's
/// `swl.toml` names.
fn roots(mrs: &[OpenMr], named: &[Vec<MrRef>]) -> Vec<usize> {
    (0..mrs.len())
        .filter(|&i| {
            let me = mrs[i].mr_ref();
            !named
                .iter()
                .enumerate()
                .any(|(j, names)| j != i && names.contains(&me))
        })
        .collect()
}

/// What one change is: ready, or left out.
enum Verdict {
    Ready(Ready),
    LeftOut(LeftOut),
}

/// The set of `swl land --all`, from the forge's open MRs, read with
/// `reader`; workspaces are looked up from `cwd`.
pub(crate) fn read(config: &Config, cwd: &Path, reader: &(dyn PrReader + Sync)) -> Set {
    let fetcher = Fetcher::memoised(true);
    let listing = open_mrs::list(config, reader);
    let (experiments, told) = style::captured(|| {
        running_experiments(config, &fetcher, CMD).unwrap_or_else(|e| {
            tracing::debug!(
                error = %format!("{e:#}"),
                "no MR is taken for a running experiment's; swl status still tells"
            );
            RunningExperiments::default()
        })
    });
    style::replay(told);
    let mrs = listing.mrs;
    let named: Vec<Result<Vec<MrRef>, String>> = parallel_map(&mrs, WORKERS, |mr| {
        if mr.is_train() || mr.is_bump() {
            return Ok(Vec::new());
        }
        let c = start::read_consumer_mr(config, &mr.repo, mr.info.number, &fetcher, reader)
            .map_err(|e| format!("its swl.toml cannot be read: {e:#}"))?;
        if let Some(why) = c.manifest.nested_refusal() {
            return Err(why);
        }
        Ok(c.manifest
            .inputs
            .values()
            .map(|e| MrRef::new(&e.repo, e.mr))
            .collect())
    });
    let names: Vec<Vec<MrRef>> = named
        .iter()
        .map(|n| n.clone().unwrap_or_default())
        .collect();
    let changes = roots(&mrs, &names);
    let wip_ready = WipReady(reader);
    let judged: Vec<(Verdict, Vec<String>)> = parallel_map(&changes, WORKERS, |&i| {
        style::captured(|| {
            judge(
                config,
                cwd,
                &mrs[i],
                &named[i],
                &mrs,
                &experiments,
                reader,
                &wip_ready,
                &fetcher,
            )
        })
    });
    let mut set = Set {
        unread: listing.unread,
        ..Set::default()
    };
    for (verdict, told) in judged {
        style::replay(told);
        match verdict {
            Verdict::Ready(r) => set.ready.push(r),
            Verdict::LeftOut(l) => set.left_out.push(l),
        }
    }
    set
}

/// Whether the change of `mr`, whose `swl.toml` names `named` (or could
/// not be read), is ready; `listed` are the forge's open MRs, which need
/// no second read.
#[allow(clippy::too_many_arguments)]
fn judge(
    config: &Config,
    cwd: &Path,
    mr: &OpenMr,
    named: &Result<Vec<MrRef>, String>,
    listed: &[OpenMr],
    experiments: &RunningExperiments,
    reader: &dyn PrReader,
    wip_ready: &dyn PrReader,
    fetcher: &Fetcher,
) -> Verdict {
    let names = named.clone().unwrap_or_default();
    let left_out = |why: String| {
        Verdict::LeftOut(LeftOut {
            mr: mr.mr_ref(),
            named: names.clone(),
            why,
        })
    };
    if let Some(why) = swls_own(mr, experiments) {
        return left_out(why);
    }
    if let Err(why) = named {
        return left_out(why.clone());
    }
    let mut each = vec![(mr.mr_ref(), Some(mr.info.clone()))];
    for n in &names {
        let info = listed
            .iter()
            .find(|l| l.repo == n.repo && l.info.number == n.number)
            .map(|l| l.info.clone());
        each.push((n.clone(), info));
    }
    for (which, info) in each {
        let info = match info {
            Some(info) => info,
            None => match reader.pr(&which.repo, which.number) {
                Ok(Some(info)) => info,
                Ok(None) => {
                    return left_out(format!("{}: {}", which.link(), reader.not_found()));
                }
                Err(e) => return left_out(format!("{} cannot be read: {e:#}", which.link())),
            },
        };
        let base_branch = bump::base_branch(config.base_for(&which.repo));
        match forge_reason(&which, &info, base_branch, reader) {
            Ok(None) => {}
            Ok(Some(why)) => return left_out(why),
            Err(e) => return left_out(format!("the CI of {} cannot be read: {e:#}", which.link())),
        }
    }
    match status_reason(config, cwd, mr, wip_ready, fetcher) {
        Ok(stage) => Verdict::Ready(Ready {
            mr: mr.mr_ref(),
            named: names,
            stage,
        }),
        Err(why) => left_out(why),
    }
}

/// Asks on the terminal whether to queue the `n` changes; whether the
/// answer is yes (`y`, `yes`). No terminal: refused before anything is
/// read, for `--all` queues only what the owner saw.
pub(crate) fn confirm(n: usize) -> Result<bool> {
    let question = match n {
        1 => "queue this change for the lander? [y/N] ".to_string(),
        n => format!("queue these {n} changes for the lander? [y/N] "),
    };
    let mut stdout = anstream::stdout();
    write!(stdout, "{}", style::line(CMD, Tone::Owner, question))?;
    stdout.flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(is_yes(&answer))
}

/// Whether `answer` to [`confirm`]'s question is yes.
fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Whether there is a terminal to ask on: stdin is one.
pub(crate) fn can_ask() -> bool {
    std::io::stdin().is_terminal()
}

/// Refuses `--all` that would ask without a terminal to ask on.
pub(crate) fn refuse_without_terminal() -> Result<()> {
    bail!(
        "--all asks before it queues, and there is no terminal to ask on: give --yes to queue \
         what is ready, or --dry-run to see it; nothing was queued"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(repo: &str, number: u64, branch: &str, title: &str, draft: bool) -> OpenMr {
        OpenMr {
            repo: repo.into(),
            info: PrInfo {
                agit: None,
                number,
                state: PrState::Open,
                head_sha: format!("{number:040}"),
                head_ref: branch.into(),
                title: title.into(),
                draft,
                base_ref: Some("master".into()),
                head_repo: None,
                merge_base: None,
            },
        }
    }

    /// The CI of each head: failing for `failing`, green else.
    struct Ci {
        failing: Vec<String>,
    }

    impl PrReader for Ci {
        fn pr(&self, _: &str, _: u64) -> Result<Option<PrInfo>> {
            bail!("not asked")
        }

        fn commit_status(&self, _: &str, sha: &str) -> Result<Option<CiState>> {
            Ok(Some(match self.failing.iter().any(|f| f == sha) {
                true => CiState::Failing("failure".into()),
                false => CiState::Green,
            }))
        }
    }

    #[test]
    fn a_change_is_an_mr_that_no_other_names_with_those_it_names() {
        let mrs = [
            open("swan-lake-common", 1, "sl-1", "t", false),
            open("swan-lake", 2, "sl-1", "t", false),
            open("nixos-config", 3, "sl-3", "t", false),
            open("swan-lake-common", 4, "sl-4", "t", false),
        ];
        let named = [
            vec![],
            vec![MrRef::new("swan-lake-common", 1)],
            vec![],
            vec![],
        ];
        // Common's #1 comes with swan-lake#2; common's #4 is a change alone.
        assert_eq!(roots(&mrs, &named), [1, 2, 3]);
    }

    #[test]
    fn swls_own_mrs_are_the_trains_the_bumps_and_a_running_experiments() {
        let none = RunningExperiments::default();
        let train = open(
            "swan-lake",
            7,
            "swl-train/swan-lake",
            "WIP: swl: train",
            true,
        );
        assert_eq!(
            swls_own(&train, &none).as_deref(),
            Some("swl's own: the lander's train MR")
        );
        // Another repo's train branch is no train MR of this one.
        let other = open("nixos-config", 8, "swl-train/swan-lake", "x", false);
        assert_eq!(swls_own(&other, &none), None);
        let bump = open("swan-lake", 9, "swl-bump-common", "swl: bump common", false);
        assert_eq!(
            swls_own(&bump, &none).as_deref(),
            Some("swl's own: the MR of swl bump")
        );
        assert_eq!(
            swls_own(&open("swan-lake", 2, "sl-2", "t", false), &none),
            None
        );
    }

    #[test]
    fn an_mr_into_another_branch_a_draft_without_wip_and_red_ci_keep_a_change_out() {
        let reader = Ci {
            failing: vec![format!("{:040}", 3)],
        };
        let reason = |mr: &OpenMr| {
            forge_reason(&mr.mr_ref(), &mr.info, "master", &reader)
                .unwrap()
                .map(|s| anstream::adapter::strip_str(&s).to_string())
        };
        assert_eq!(reason(&open("swan-lake", 1, "sl-1", "t", false)), None);
        // A `WIP:` draft is taken: the lander marks it ready.
        assert_eq!(reason(&open("swan-lake", 1, "sl-1", "WIP: t", true)), None);
        assert_eq!(reason(&open("swan-lake", 1, "sl-1", "[WIP] t", true)), None);
        assert_eq!(
            reason(&open("swan-lake", 2, "sl-2", "t", true)).as_deref(),
            Some("swan-lake#2 is a draft without a WIP: title: mark it ready")
        );
        assert_eq!(
            reason(&open("swan-lake", 3, "sl-3", "t", false)).as_deref(),
            Some("swan-lake#3: its own CI is failing (failure)")
        );
        let mut other = open("swan-lake", 4, "sl-4", "t", false);
        other.info.base_ref = Some("next".into());
        assert_eq!(
            reason(&other).as_deref(),
            Some("swan-lake#4 merges into next, not master")
        );
        let mut closed = open("swan-lake", 5, "sl-5", "t", false);
        closed.info.state = PrState::ClosedUnmerged;
        assert_eq!(
            reason(&closed).as_deref(),
            Some("swan-lake#5 is closed without merging")
        );
        let mut merged = open("swan-lake", 3, "sl-3", "t", false);
        merged.info.state = PrState::Merged {
            merge_commit: "c0ffee".into(),
        };
        assert_eq!(reason(&merged), None, "merged: its CI is not asked");
    }

    #[test]
    fn a_wip_draft_reads_as_ready_and_a_draft_without_wip_as_it_is() {
        let wip = wip_ready(open("swan-lake-common", 1, "sl-1", "WIP: t", true).info);
        assert!(!wip.draft);
        let draft = wip_ready(open("swan-lake-common", 1, "sl-1", "t", true).info);
        assert!(draft.draft);
    }

    #[test]
    fn the_set_lists_the_ready_changes_then_those_left_out_aligned() {
        let set = Set {
            ready: vec![Ready {
                mr: MrRef::new("swan-lake", 2),
                named: vec![MrRef::new("swan-lake-common", 1)],
                stage: "CI green".into(),
            }],
            left_out: vec![LeftOut {
                mr: MrRef::new("nixos-config", 3),
                named: Vec::new(),
                why: "nixos-config#3: its own CI is failing (failure)".into(),
            }],
            unread: Vec::new(),
        };
        let lines: Vec<String> = set
            .lines()
            .iter()
            .map(|l| anstream::adapter::strip_str(l).to_string())
            .collect();
        assert_eq!(
            lines,
            [
                "swl land: --all: 1 change is ready:",
                "  swan-lake#2 (with swan-lake-common#1)  CI green",
                "swl land: --all: 1 left out:",
                "  nixos-config#3                         nixos-config#3: its own CI is failing \
                 (failure)",
            ]
        );
        assert!(is_yes("y\n") && is_yes(" YES ") && !is_yes("\n") && !is_yes("n"));
    }
}
