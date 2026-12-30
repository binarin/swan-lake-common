//! `swl start`: a workspace for one change, with its checkouts on the
//! change's branches, `swl env` and `direnv allow`. New, or joining a
//! published consumer MR (`<consumer>#<MR>`, or `--from`). Rerunnable:
//! existing checkouts are kept, missing ones are added.

use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, anyhow, bail};

use crate::{
    check, common_input,
    config::Config,
    consumers::{COMMON_REPO, running_experiments},
    experiment::{ExperimentInput, RunningExperiments},
    forge::{PrInfo, PrReader, PrState, pull_ref},
    git::{
        base_branch, checkout_record, force_pushed, force_pushed_message, git, git_ok,
        record_branch, refresh_record, rev_parse, short, unpushed,
    },
    mr_ref::MrRef,
    report::{self, Report},
    shim::find_real_tool,
    style::{self, BOLD, Tone, pad, paint, width},
    workspace::parse_shared_name,
    workspace_link,
    ws_add::{self, Fetcher, Start},
    ws_prune::uncommitted,
};

/// Where a checkout of the workspace should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Branch(String),
    /// On a local branch at the head of the AGit MR `number` (its topic),
    /// with no upstream: no remote branch has it, and `swl publish` pushes
    /// to the MR again.
    Pull {
        branch: String,
        head: String,
        number: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// The checkout directory name.
    pub name: String,
    pub target: Target,
}

/// `<consumer>#<MR>`.
pub fn parse_from(from: &str) -> Result<(String, u64)> {
    let parse = || {
        let (repo, n) = from.split_once('#')?;
        let n: u64 = n.parse().ok().filter(|n| *n > 0)?;
        (!repo.is_empty() && !repo.contains(['@', '/'])).then(|| (repo.to_string(), n))
    };
    parse().ok_or_else(|| anyhow!("--from {from:?} is not <consumer>#<MR>, e.g. swan-lake#12"))
}

/// `(sha, refname)` lines of `git ls-remote`.
pub fn parse_ls_remote(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (sha, name) = l.split_once('\t')?;
            Some((sha.trim().to_string(), name.trim().to_string()))
        })
        .collect()
}

/// The head of `refs/pull/<n>/head` and the one branch at that head, from
/// `ls-remote` lines. The base branch is not a candidate: an MR whose head
/// it is was merged.
pub fn mr_branch(
    refs: &[(String, String)],
    repo: &str,
    n: u64,
    base_branch: &str,
) -> Result<(String, String)> {
    let pull = format!("refs/pull/{n}/head");
    let which = MrRef::new(repo, n).mention();
    let Some((head, _)) = refs.iter().find(|(_, r)| *r == pull) else {
        bail!("{which}: no {pull} on the forge: no such MR");
    };
    let branches: Vec<&str> = refs
        .iter()
        .filter(|(sha, _)| sha == head)
        .filter_map(|(_, r)| r.strip_prefix("refs/heads/"))
        .collect();
    let topics: Vec<&str> = branches
        .iter()
        .copied()
        .filter(|b| *b != base_branch)
        .collect();
    match topics.as_slice() {
        [b] => Ok((head.clone(), b.to_string())),
        [] if branches.contains(&base_branch) => bail!(
            "{which}: its head {} is the head of {base_branch}: the MR is merged; nothing to join",
            short(head)
        ),
        [] => bail!(
            "{which}: its head {} is not the head of any branch: the MR was merged and its \
             branch deleted, or the branch moved on; nothing to join",
            short(head)
        ),
        many => bail!(
            "{which}: its head {} is the head of several branches ({}); use swl start with \
             --branch instead",
            short(head),
            many.join(", ")
        ),
    }
}

/// The head of `refs/pull/<n>/head` in `refs` and the topic of the AGit MR
/// `consumer#n` at that head, as the forge has it; `None` for another MR,
/// or one the forge cannot tell.
fn agit_branch(
    refs: &[(String, String)],
    consumer: &str,
    n: u64,
    reader: &dyn PrReader,
) -> Option<(String, String)> {
    let (head, _) = refs.iter().find(|(_, r)| *r == pull_ref(n))?;
    let info = reader.pr(consumer, n).ok()??;
    let topic = info.agit.filter(|_| info.state == PrState::Open)?.topic;
    (info.head_sha == *head).then(|| (head.clone(), topic))
}

/// The remote of the repo's source to read MRs and branches from: the one
/// its base names, else `origin`.
pub fn source_remote(config: &Config, repo: &str) -> Result<(PathBuf, String)> {
    let rc = config.repo(repo)?;
    let remote = match ws_add::base_remote(&rc.source, rc.base())? {
        Some(r) => r,
        None if git(&rc.source, &["remote"])?.lines().any(|r| r == "origin") => "origin".into(),
        None => bail!(
            "{repo}: the source {} has no remote to read MRs from",
            rc.source.display()
        ),
    };
    Ok((rc.source.clone(), remote))
}

/// A published consumer MR: its branch, its head, and the open common MR it
/// waits for.
pub struct ConsumerMr {
    /// Its head branch; an AGit MR's topic.
    pub branch: String,
    /// An AGit MR: no remote branch has its head.
    pub agit: bool,
    pub number: u64,
    pub head: String,
    /// The input of common, and the MR.
    pub common: Option<(String, PrInfo)>,
}

/// Reads `consumer#n` with git (consumer repos are private, the anonymous
/// API cannot see them): `ls-remote` for the MR head and its branch, then the
/// head fetched into the source for its `flake.lock`. A head that no branch
/// has is an AGit MR's when the forge says so: its topic is the branch.
pub fn read_consumer_mr(
    config: &Config,
    consumer: &str,
    n: u64,
    fetcher: &Fetcher,
    reader: &dyn PrReader,
) -> Result<ConsumerMr> {
    let (source, remote) = source_remote(config, consumer)?;
    let which = MrRef::new(consumer, n).mention();
    let pull = pull_ref(n);
    let refs = git(&source, &["ls-remote", &remote, &pull, "refs/heads/*"])
        .with_context(|| format!("reading {which} from {remote}"))?;
    let base = config.base_for(consumer);
    let base_branch = base.split_once('/').map_or(base, |(_, b)| b);
    let refs = parse_ls_remote(&refs);
    let (head, branch, agit) = match mr_branch(&refs, consumer, n, base_branch) {
        Ok((head, branch)) => (head, branch, false),
        Err(e) => match agit_branch(&refs, consumer, n, reader) {
            Some((head, topic)) => (head, topic, true),
            None => return Err(e),
        },
    };
    fetcher.fetch(&source, &remote)?;
    let present =
        |sha: &str| git_ok(&source, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_some();
    if fetcher.enabled() {
        git(&source, &["fetch", "--quiet", &remote, &pull])?;
    } else if !present(&head) {
        bail!(
            "{which}: its head {} is not in {} yet; rerun without --no-fetch",
            &head[..12.min(head.len())],
            source.display()
        );
    }
    let common =
        match check::lock_at(&source, &head)?.and_then(|l| common_input::common(config, &l)) {
            Some(c) => common_input::open_common_mr(reader, &MrRef::new(consumer, n), &branch)?
                .map(|pr| (c.input, pr)),
            None => None,
        };
    Ok(ConsumerMr {
        branch,
        agit,
        number: n,
        head,
        common,
    })
}

/// The checkouts for a consumer MR: the consumer on its branch, and common
/// on that of the open MR it waits for.
fn from_items(consumer: &str, mr: &ConsumerMr) -> Result<Vec<Item>> {
    let target = match mr.agit {
        true => Target::Pull {
            branch: mr.branch.clone(),
            head: mr.head.clone(),
            number: mr.number,
        },
        false => Target::Branch(mr.branch.clone()),
    };
    let mut items = vec![Item {
        name: consumer.to_string(),
        target,
    }];
    if let Some((input, pr)) = &mr.common {
        let target = match &pr.agit {
            Some(a) => Target::Pull {
                branch: a.topic.clone(),
                head: pr.head_sha.clone(),
                number: pr.number,
            },
            None if !pr.head_ref.is_empty() && !pr.head_ref.starts_with("refs/") => {
                Target::Branch(pr.head_ref.clone())
            }
            None => bail!(
                "{input}: {}: the MR is open but names no head branch",
                MrRef::new(COMMON_REPO, pr.number).mention()
            ),
        };
        items.push(Item {
            name: format!("{COMMON_REPO}@{input}"),
            target,
        });
    }
    Ok(items)
}

/// The checkouts that join common's MR `which` of the running experiment on
/// `branch`, which `inputs` of the consumers' bases lock: each of those
/// consumers on `ws_branch` (new ones at their base), and
/// `swan-lake-common@<input>` on `branch`. Only that checkout overrides
/// the consumers' input, so their machines build against the experiment;
/// common alone, as its own consumer, would override nothing. Inputs of
/// different names are refused: one checkout overrides one name.
fn experiment_items(
    which: &str,
    branch: &str,
    ws_branch: &str,
    inputs: &[&ExperimentInput],
) -> Result<Vec<Item>> {
    let mut names: Vec<&str> = inputs.iter().map(|i| i.input.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let [input] = names.as_slice() else {
        bail!(
            "{which}: the consumers lock its branch {branch} as different inputs ({}), and one \
             {COMMON_REPO}@<input> checkout overrides only one; nothing was changed",
            inputs
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
    };
    let mut items: Vec<Item> = Vec::new();
    for i in inputs {
        if items.iter().all(|item| item.name != i.consumer) {
            items.push(Item {
                name: i.consumer.clone(),
                target: Target::Branch(ws_branch.to_string()),
            });
        }
    }
    items.push(Item {
        name: format!("{COMMON_REPO}@{input}"),
        target: Target::Branch(branch.to_string()),
    });
    Ok(items)
}

/// The checkouts of `swl start <name> <checkout>...`, all on `branch`.
pub fn new_items(config: &Config, checkouts: &[String], branch: &str) -> Result<Vec<Item>> {
    let mut items: Vec<Item> = Vec::new();
    for name in checkouts {
        config.repo(&ws_add::checkout_repo(name)?)?;
        if items.iter().any(|i| &i.name == name) {
            bail!("{name} is named twice");
        }
        items.push(Item {
            name: name.clone(),
            target: Target::Branch(branch.to_string()),
        });
    }
    if !items
        .iter()
        .any(|i| parse_shared_name(&i.name).is_ok_and(|s| s.is_none()))
    {
        return Err(NoConsumer.into());
    }
    Ok(items)
}

/// [`new_items`]' refusal of a start that names no consumer checkout.
#[derive(Debug)]
struct NoConsumer;

impl std::fmt::Display for NoConsumer {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("name at least one consumer checkout (a repo without @, e.g. swan-lake)")
    }
}

impl std::error::Error for NoConsumer {}

/// The refusal of `swl start <name>` without a consumer: when `name` or
/// `branch` is a running experiment's branch, it names the join of the
/// experiment's common MR (`mr`, when found), which gives its consumers.
fn no_consumer_refusal(
    candidates: &[&str],
    running: &RunningExperiments,
    mr: impl Fn(&str) -> Option<u64>,
) -> anyhow::Error {
    let Some((branch, inputs)) = candidates
        .iter()
        .map(|b| (*b, running.locked_by_bases(b)))
        .find(|(_, inputs)| !inputs.is_empty())
    else {
        return NoConsumer.into();
    };
    let join = match mr(branch) {
        Some(n) => format!("swl start {}", MrRef::new(COMMON_REPO, n).link()),
        None => format!("swl start {COMMON_REPO}#<MR>, its MR of {branch}"),
    };
    anyhow!(
        "{NoConsumer}; {branch} is the running experiment {}: to build or inspect it, {join}",
        inputs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// Where an existing checkout is: its branch, or `detached at <sha>`.
fn describe_head(dir: &Path) -> Result<(Option<String>, String)> {
    let branch = git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let head = git(dir, &["rev-parse", "HEAD"])?;
    Ok((branch, head))
}

/// The canonical git common directory of the repository at `dir`.
pub fn common_dir(dir: &Path) -> Option<PathBuf> {
    let common = git_ok(dir, &["rev-parse", "--git-common-dir"])?;
    dir.join(common).canonicalize().ok()
}

/// Keeps an existing checkout and says where it is against `target`. It must
/// be a worktree of the repo's configured `source`. One on its branch that
/// the head of `<remote>/<branch>` contains gets that head recorded
/// ([`refresh_record`]). When joining an MR (`--from`), one on the
/// target's branch whose HEAD does not contain the MR head is moved there
/// when it is clean and all its commits came from the remote
/// ([`move_to_mr_head`]); a joined checkout elsewhere stops it.
fn keep(
    dest: &Path,
    source: &Path,
    remote: Option<&str>,
    target: &Target,
    joining: bool,
) -> Result<String> {
    let top = git(dest, &["rev-parse", "--show-toplevel"])
        .ok()
        .map(PathBuf::from)
        .and_then(|t| t.canonicalize().ok());
    if top.as_deref() != Some(dest) {
        bail!("{} exists but is not a git checkout", dest.display());
    }
    if common_dir(dest).is_none() || common_dir(dest) != common_dir(source) {
        bail!(
            "{} exists but is not a worktree of {}; move it away",
            dest.display(),
            source.display()
        );
    }
    if let Some(r) = remote {
        refresh_record(dest, r)?;
    }
    let (branch, head) = describe_head(dest)?;
    let at = short(&head);
    let mr_branch = |b: &str| {
        remote.and_then(|r| {
            let tracking = format!("{r}/{b}");
            let theirs = git_ok(
                dest,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/remotes/{tracking}^{{commit}}"),
                ],
            )?;
            Some((tracking, theirs))
        })
    };
    let elsewhere = |now: String, b: &str| {
        bail!(
            "{} is {now}, not on {b}, the branch of the MR: git -C {0} switch {b}, or swl ws \
             remove the workspace, then rerun; nothing was changed",
            dest.display()
        )
    };
    // The MR head a joined checkout on its branch should have: the remote
    // branch's, or an AGit MR's, which no remote branch has.
    let theirs = |b: &str| match target {
        Target::Pull { head, .. } => Some((None, head.clone())),
        _ => mr_branch(b).map(|(tracking, theirs)| (Some(tracking), theirs)),
    };
    Ok(match (target, branch) {
        (Target::Branch(b) | Target::Pull { branch: b, .. }, Some(cur)) if *b == cur => {
            match theirs(b) {
                Some((tracking, theirs))
                    if joining
                        && theirs != head
                        && git_ok(dest, &["merge-base", "--is-ancestor", &theirs, &head])
                            .is_none() =>
                {
                    let mr = MrHead {
                        tracking: tracking.as_deref(),
                        head: &theirs,
                    };
                    move_to_mr_head(dest, source, remote, b, &head, &mr)?
                }
                _ => format!("kept, on {cur}"),
            }
        }
        (Target::Branch(b) | Target::Pull { branch: b, .. }, Some(cur)) if joining => {
            return elsewhere(format!("on {cur}"), b);
        }
        (Target::Branch(b) | Target::Pull { branch: b, .. }, Some(cur)) => {
            format!("kept, on {cur}, not {b}; not changed")
        }
        (Target::Branch(b) | Target::Pull { branch: b, .. }, None) if joining => {
            return elsewhere(format!("detached at {at}"), b);
        }
        (Target::Branch(b) | Target::Pull { branch: b, .. }, None) => {
            format!("kept, detached at {at}, not on {b}; not changed")
        }
    })
}

/// The head of the MR that a joined checkout should be at: `<remote>/<branch>`
/// (`tracking`; none for an AGit MR's) at `head`.
struct MrHead<'a> {
    tracking: Option<&'a str>,
    head: &'a str,
}

/// Moves the joined checkout at `dest`, on `branch` at `head`, to the MR head
/// `mr`, when it has no uncommitted or untracked files and its commits all
/// came from the remote ([`unpushed`] against the base `remote`, the MR branch
/// and the recorded remote commit it came from): a fast-forward when `head` is
/// in the MR head, else a reset (the MR was force-pushed); the MR head is
/// recorded for it then. Says `moved from <old> to <new>…`. Otherwise it
/// stops, naming the files and the commits of its own, with how to keep or
/// drop them (for a branch whose MR was force-pushed,
/// [`force_pushed_message`]); nothing is changed.
fn move_to_mr_head(
    dest: &Path,
    source: &Path,
    remote: Option<&str>,
    branch: &str,
    head: &str,
    mr: &MrHead,
) -> Result<String> {
    let changed = uncommitted(dest)?;
    let recorded = checkout_record(dest);
    let tracking_ref = mr.tracking.map(|t| format!("refs/remotes/{t}"));
    let commits = unpushed(
        dest,
        "HEAD",
        remote,
        tracking_ref.as_deref(),
        recorded.as_deref(),
    )?;
    let (from, to) = (short(head), short(mr.head));
    let behind = git_ok(dest, &["merge-base", "--is-ancestor", head, mr.head]).is_some();
    if changed.is_empty() && commits.is_empty() {
        if behind {
            git(dest, &["merge", "--quiet", "--ff-only", mr.head])?;
        } else {
            git(dest, &["reset", "--quiet", "--keep", mr.head])?;
        }
        record_branch(dest, branch, mr.head)?;
        let how = match behind {
            true => ", a fast-forward",
            false => ": the MR was force-pushed",
        };
        return Ok(format!("moved from {from} to {to}{how}"));
    }
    let what = format!("{} (on {branch} at {from})", dest.display());
    let files = if changed.is_empty() {
        String::new()
    } else {
        format!(
            "\nit has uncommitted or untracked files, which stay as they are: {}",
            changed.join(", ")
        )
    };
    let not_moved = format!("not moved to the MR head {to}; nothing was changed");
    match (mr.tracking, &recorded) {
        (Some(t), Some(r)) if !commits.is_empty() && force_pushed(dest, r, mr.head) => {
            bail!(
                "{}{files}\n{not_moved}",
                force_pushed_message(&what, &commits, source, branch, t, r, Some(dest))
            )
        }
        _ if commits.is_empty() => bail!(
            "{what} is not at the MR head {to}{files}\nstash or remove them, then rerun to \
             move it; {not_moved}"
        ),
        (Some(t), _) => bail!(
            "{what} is not at the MR head {to}, and has commits on no remote branch:\n  {}{files}\n\
             to keep them: git -C {} rebase {t}, then swl publish; to drop them: swl ws remove \
             --force, then git -C {} branch -D {branch}; {not_moved}",
            commits.join("\n  "),
            dest.display(),
            source.display()
        ),
        _ => bail!(
            "{what} is not at the MR head {to}, and has commits on no remote branch:\n  {}{files}\n\
             to keep them: git -C {} rebase {}, then swl publish; to drop them: swl ws remove \
             --force, then git -C {} branch -D {branch}; {not_moved}",
            commits.join("\n  "),
            dest.display(),
            mr.head,
            source.display()
        ),
    }
}

/// `direnv allow` for each consumer that has an `.envrc`, or a note when
/// direnv is not on PATH. What direnv writes is read, never left to the
/// terminal: its stdout as progress ([`style::out`]), its stderr as told
/// lines ([`style::replay`]), so that a run that captures both keeps them in
/// its lines.
fn direnv_allow(consumers: &[PathBuf]) {
    let consumers: Vec<&PathBuf> = consumers
        .iter()
        .filter(|d| d.join(".envrc").is_file())
        .collect();
    if consumers.is_empty() {
        return;
    }
    let Ok(direnv) = find_real_tool("direnv", None) else {
        let dirs: Vec<String> = consumers.iter().map(|d| d.display().to_string()).collect();
        style::out(format!(
            "direnv is not on PATH; run `direnv allow` in {}",
            dirs.join(", ")
        ));
        return;
    };
    for dir in consumers {
        let mut command = Command::new(&direnv);
        command.arg("allow").arg(dir).stdin(Stdio::null());
        let output = crate::logging::output(&mut command);
        if let Ok(o) = &output {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .for_each(style::out);
            style::replay(
                String::from_utf8_lossy(&o.stderr)
                    .lines()
                    .map(str::to_string)
                    .collect(),
            );
        }
        match output.map(|o| o.status) {
            Ok(s) if s.success() => style::out(format!("direnv allow {}", dir.display())),
            Ok(s) => style::tell(
                "swl start",
                Tone::Warn,
                format!("warning: direnv allow {} {s}", dir.display()),
            ),
            Err(e) => style::tell(
                "swl start",
                Tone::Warn,
                format!("warning: running direnv: {e}"),
            ),
        }
    }
}

/// A workspace that `swl start` set up.
#[derive(Debug)]
pub struct Started {
    pub root: PathBuf,
    /// The first consumer's checkout, which the `cd` hint names.
    pub cd: Option<PathBuf>,
}

impl Started {
    /// A single plain path record, with the actual bytes of the workspace name.
    pub fn print_workspace(&self) -> Result<()> {
        let path = self.root.as_os_str().as_encoded_bytes();
        let mut stdout = io::stdout().lock();
        stdout.write_all(path)?;
        stdout.write_all(b"\n")?;
        Ok(())
    }
}

/// Where a new checkout of `target` starts.
fn start_of(target: &Target) -> Start<'_> {
    match target {
        Target::Branch(b) => Start::Branch(b),
        Target::Pull { branch, head, .. } => Start::BranchAt(branch, head),
    }
}

/// Adds the missing checkouts, keeps the existing ones ([`keep`]; `joining`
/// for `--from`), then `swl env` and `direnv allow`. First, a layout with a
/// checkout that would override nothing it is meant to is refused, before
/// anything is added.
pub fn execute(
    config: &Config,
    root: &Path,
    items: &[Item],
    fetcher: &Fetcher,
    swl: &Path,
    joining: bool,
) -> Result<Started> {
    let adding: Vec<(&str, Start)> = items
        .iter()
        .map(|i| (i.name.as_str(), start_of(&i.target)))
        .collect();
    ws_add::check_layout(config, root, &adding, fetcher, None)?;
    std::fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
    let root = root.canonicalize()?;
    if style::progress_to_stderr() && root.as_os_str().as_encoded_bytes().contains(&b'\n') {
        bail!("--print-workspace cannot emit a path containing a newline: {root:?}");
    }
    let report = Report::new("swl start");
    let mut summary = Vec::new();
    for item in items {
        let dest = root.join(&item.name);
        if dest.exists() {
            let rc = config.repo(&ws_add::checkout_repo(&item.name)?)?;
            let remote = ws_add::base_remote(&rc.source, rc.base())?;
            if let Some(r) = &remote {
                fetcher.fetch(&rc.source, r)?;
            }
            let how = keep(&dest, &rc.source, remote.as_deref(), &item.target, joining)?;
            style::out(format!("{}: {how}", dest.display()));
        } else {
            ws_add::add(
                config,
                &root,
                &item.name,
                start_of(&item.target),
                fetcher,
                &report,
            )?;
        }
        let (branch, head) = describe_head(&dest)?;
        let at = branch.unwrap_or_else(|| format!("detached at {}", short(&head)));
        summary.push((item.name.as_str(), at));
    }
    ws_add::env_after_add(config, &root, swl, "the checkouts were")?;
    let consumers: Vec<PathBuf> = items
        .iter()
        .filter(|i| parse_shared_name(&i.name).is_ok_and(|s| s.is_none()))
        .map(|i| root.join(&i.name))
        .collect();
    direnv_allow(&consumers);
    let name_w = summary.iter().map(|(n, _)| width(n)).max().unwrap_or(0);
    let children: Vec<String> = summary
        .iter()
        .map(|(n, at)| format!("{}{}  {at}", paint(BOLD, n), pad(name_w, width(n))))
        .collect();
    style::out("");
    let title = format!("workspace {}:", workspace_link::path(&root));
    for line in report::tree(title, &children) {
        style::out(line);
    }
    let cd = consumers.into_iter().next();
    if let Some(first) = &cd {
        style::out(format!("cd {}", first.display()));
    }
    Ok(Started { root, cd })
}

/// `swl start <name> <checkout>...`.
#[allow(clippy::too_many_arguments)]
pub fn run_new(
    config: &Config,
    cwd: &Path,
    name: &str,
    checkouts: &[String],
    workspace: Option<&Path>,
    branch: Option<&str>,
    fetcher: &Fetcher,
    reader: &dyn PrReader,
    swl: &Path,
) -> Result<Started> {
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        bail!("{name:?} is not a workspace name, e.g. SL-0060-foo");
    }
    // A `<consumer>#<MR>` argument joins that MR, so no name or branch has
    // a `#`.
    if name.contains('#') {
        bail!("{name:?} is not a workspace name: # is reserved for <consumer>#<MR>");
    }
    if let Some(b) = branch.filter(|b| b.contains('#')) {
        bail!("--branch {b:?}: # is reserved for <consumer>#<MR>");
    }
    let branch = branch.map_or_else(|| name.to_lowercase(), str::to_string);
    let items = new_items(config, checkouts, &branch).map_err(|e| {
        if !e.is::<NoConsumer>() {
            return e;
        }
        let Ok(running) = running_experiments(config, fetcher) else {
            return e;
        };
        let master = base_branch(config.base_for(COMMON_REPO));
        let mr = |b: &str| Some(reader.open_pr_from(COMMON_REPO, master, b).ok()??.number);
        no_consumer_refusal(&[name, &branch], &running, mr)
    })?;
    check_sources(config, &items)?;
    let root = crate::workspace_location::for_start(config, cwd, name, workspace)?;
    execute(config, &root, &items, fetcher, swl, false)
}

/// Refuses the sources of the repos of `items` that are not set up as swl
/// needs ([`crate::ws_clone::check`]).
fn check_sources(config: &Config, items: &[Item]) -> Result<()> {
    let repos = items
        .iter()
        .map(|i| ws_add::checkout_repo(&i.name))
        .collect::<Result<Vec<_>>>()?;
    crate::ws_clone::check(config, repos.iter().map(String::as_str))
}

/// Refuses, before anything is added, a checkout of `items` at the head of an
/// AGit MR ([`Target::Pull`]) that its repo's source does not have after
/// fetching the MR's pull ref (not with `--no-fetch`): `git worktree add` and
/// the layout check could not use it.
fn check_agit_heads(config: &Config, items: &[Item], fetcher: &Fetcher) -> Result<()> {
    for item in items {
        let Target::Pull { head, number, .. } = &item.target else {
            continue;
        };
        let rc = config.repo(&ws_add::checkout_repo(&item.name)?)?;
        let remote = ws_add::base_remote(&rc.source, rc.base())?;
        if let (Some(r), true) = (&remote, fetcher.enabled())
            && rev_parse(&rc.source, head).is_none()
        {
            let _ = git(
                &rc.source,
                &["fetch", "--quiet", "--no-tags", r, &pull_ref(*number)],
            );
        }
        if rev_parse(&rc.source, head).is_some() {
            continue;
        }
        let what = format!("the head {} of its AGit MR #{number}", short(head));
        let (name, source) = (&item.name, rc.source.display());
        match fetcher.enabled() {
            false => bail!("{name}: {what} is not in {source} yet; rerun without --no-fetch"),
            true => bail!(
                "{name}: {what} is not in {source}: fetch it there, then rerun; nothing was \
                 changed"
            ),
        }
    }
    Ok(())
}

/// `swl start <consumer>#<MR>`, or with `--from`.
pub fn run_from(
    config: &Config,
    cwd: &Path,
    from: &str,
    workspace: Option<&Path>,
    fetcher: &Fetcher,
    reader: &dyn PrReader,
    swl: &Path,
) -> Result<Started> {
    let (consumer, n) = parse_from(from)?;
    crate::ws_clone::check(config, [consumer.as_str()])?;
    let mr = read_consumer_mr(config, &consumer, n, fetcher, reader)?;
    style::out(format!(
        "{}: branch {} at {}",
        MrRef::new(&consumer, n).mention(),
        mr.branch,
        short(&mr.head)
    ));
    let mut items = from_items(&consumer, &mr)?;
    for item in &items[1..] {
        config.repo(&ws_add::checkout_repo(&item.name)?)?;
    }
    if consumer == COMMON_REPO && !mr.agit {
        let running = running_experiments(config, fetcher)
            .context("reading the running experiments, to tell whether the MR is one")?;
        let inputs = running.locked_by_bases(&mr.branch);
        if !inputs.is_empty() {
            let which = MrRef::new(&consumer, n).mention();
            let joined = experiment_items(&which, &mr.branch, &mr.branch.to_lowercase(), &inputs)?;
            style::out(format!(
                "{which} is the running experiment {}: its consumers, and {} on {}",
                inputs
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
                joined.last().map_or("", |i| i.name.as_str()),
                mr.branch
            ));
            items.splice(0..1, joined);
        }
    }
    check_sources(config, &items)?;
    check_agit_heads(config, &items, fetcher)?;
    let root = crate::workspace_location::for_start_from(config, cwd, &mr.branch, workspace)?;
    execute(config, &root, &items, fetcher, swl, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(lines: &[(&str, &str)]) -> Vec<(String, String)> {
        lines
            .iter()
            .map(|(s, r)| (s.to_string(), r.to_string()))
            .collect()
    }

    #[test]
    fn from_spec() {
        assert_eq!(
            parse_from("swan-lake#12").unwrap(),
            ("swan-lake".into(), 12)
        );
        for bad in [
            "swan-lake",
            "swan-lake#",
            "#3",
            "swan-lake#0",
            "a@b#1",
            "x#y",
        ] {
            assert!(parse_from(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_branch_of_an_mr_is_the_one_at_its_head() {
        let text = "aaa\trefs/heads/master\nbbb\trefs/heads/sl-1-x\nbbb\trefs/pull/3/head\nccc\trefs/pull/2/head\n";
        let r = parse_ls_remote(text);
        assert_eq!(
            mr_branch(&r, "swan-lake", 3, "master").unwrap(),
            ("bbb".into(), "sl-1-x".into())
        );
        let e = mr_branch(&r, "swan-lake", 2, "master")
            .unwrap_err()
            .to_string();
        assert!(e.contains("not the head of any branch"), "{e}");
        let e = mr_branch(&r, "swan-lake", 9, "master")
            .unwrap_err()
            .to_string();
        assert!(e.contains("no such MR"), "{e}");
        let two = refs(&[
            ("bbb", "refs/heads/a"),
            ("bbb", "refs/heads/b"),
            ("bbb", "refs/pull/3/head"),
        ]);
        let e = mr_branch(&two, "swan-lake", 3, "master")
            .unwrap_err()
            .to_string();
        assert!(e.contains("several branches (a, b)"), "{e}");
        let merged = refs(&[
            ("aaa", "refs/heads/master"),
            ("aaa", "refs/heads/sl-1-x"),
            ("aaa", "refs/pull/4/head"),
            ("bbb", "refs/pull/5/head"),
            ("bbb", "refs/heads/master"),
        ]);
        // A branch at master's head is still joinable; master itself is not.
        assert_eq!(
            mr_branch(&merged, "swan-lake", 4, "master").unwrap().1,
            "sl-1-x"
        );
        let e = mr_branch(&merged, "swan-lake", 5, "master")
            .unwrap_err()
            .to_string();
        assert!(
            e.ends_with("is the head of master: the MR is merged; nothing to join"),
            "{e}"
        );
    }

    fn inputs(of: &[(&str, &str)]) -> Vec<ExperimentInput> {
        of.iter()
            .map(|(consumer, input)| ExperimentInput {
                consumer: consumer.to_string(),
                input: input.to_string(),
                rev: None,
                starting: false,
            })
            .collect()
    }

    #[test]
    fn a_running_experiment_is_joined_with_its_consumers_and_its_input_checkout() {
        let locking = inputs(&[
            ("swan-lake", "common-next"),
            ("nixos-config", "common-next"),
        ]);
        let items = experiment_items(
            "swan-lake-common#331",
            "Bump-All",
            "bump-all",
            &locking.iter().collect::<Vec<_>>(),
        )
        .unwrap();
        let got: Vec<(&str, &Target)> =
            items.iter().map(|i| (i.name.as_str(), &i.target)).collect();
        assert_eq!(
            got,
            [
                ("swan-lake", &Target::Branch("bump-all".into())),
                ("nixos-config", &Target::Branch("bump-all".into())),
                (
                    "swan-lake-common@common-next",
                    &Target::Branch("Bump-All".into())
                ),
            ]
        );

        let differ = inputs(&[
            ("swan-lake", "common-next-x"),
            ("nixos-config", "common-next"),
        ]);
        let e = experiment_items(
            "swan-lake-common#331",
            "bump-all",
            "bump-all",
            &differ.iter().collect::<Vec<_>>(),
        )
        .unwrap_err();
        assert_eq!(
            e.to_string(),
            "swan-lake-common#331: the consumers lock its branch bump-all as different inputs \
             (common-next-x of swan-lake, common-next of nixos-config), and one \
             swan-lake-common@<input> checkout overrides only one; nothing was changed"
        );
    }

    #[test]
    fn a_start_without_a_consumer_on_a_running_experiments_branch_names_its_join() {
        let running =
            RunningExperiments::of_branch("bump-all", &[("swan-lake", "common-next", false)]);
        let link = MrRef::new("swan-lake-common", 331).link();
        let e = no_consumer_refusal(&["Bump-All", "bump-all"], &running, |b| {
            (b == "bump-all").then_some(331)
        });
        assert_eq!(
            e.to_string(),
            format!(
                "name at least one consumer checkout (a repo without @, e.g. swan-lake); \
                 bump-all is the running experiment common-next of swan-lake: to build or \
                 inspect it, swl start {link}"
            )
        );
        let e = no_consumer_refusal(&["bump-all"], &running, |_| None);
        assert!(
            e.to_string()
                .ends_with("swl start swan-lake-common#<MR>, its MR of bump-all"),
            "{e}"
        );
        // Another branch, or one only starting: the plain refusal.
        let starting =
            RunningExperiments::of_branch("bump-all", &[("swan-lake", "common-next", true)]);
        for (branch, running) in [("sl-1-x", &running), ("bump-all", &starting)] {
            let e = no_consumer_refusal(&[branch], running, |_| Some(331));
            assert!(e.is::<NoConsumer>(), "{e}");
        }
    }

    #[test]
    fn items_from_a_consumer_mr() {
        let mr = |head_ref: &str| ConsumerMr {
            branch: "sl-1-x".into(),
            agit: false,
            number: 1,
            head: "h".into(),
            common: Some((
                "common".into(),
                PrInfo {
                    agit: None,
                    number: 7,
                    state: PrState::Open,
                    head_sha: "h".into(),
                    head_ref: head_ref.into(),
                    title: String::new(),
                    draft: false,
                    base_ref: None,
                    head_repo: None,
                    merge_base: None,
                },
            )),
        };
        let items = from_items("swan-lake", &mr("feature")).unwrap();
        let got: Vec<(&str, &Target)> =
            items.iter().map(|i| (i.name.as_str(), &i.target)).collect();
        assert_eq!(
            got,
            [
                ("swan-lake", &Target::Branch("sl-1-x".into())),
                ("swan-lake-common@common", &Target::Branch("feature".into())),
            ]
        );
        assert!(from_items("swan-lake", &mr("refs/pull/7/head")).is_err());
    }

    #[test]
    fn new_items_need_a_consumer() {
        let config = Config::parse(
            "[repos.swan-lake]\nsource = \"/s\"\n[repos.swan-lake-common]\nsource = \"/c\"\n",
        )
        .unwrap();
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let items = new_items(
            &config,
            &names(&["swan-lake", "swan-lake-common@common"]),
            "b",
        )
        .unwrap();
        assert_eq!(items.len(), 2);
        let e = new_items(&config, &names(&["swan-lake-common@common"]), "b").unwrap_err();
        assert!(e.is::<NoConsumer>(), "{e}");
        assert!(new_items(&config, &names(&["swan-lake", "swan-lake"]), "b").is_err());
        assert!(new_items(&config, &names(&["swan-lake", "unknown@x"]), "b").is_err());
    }
}
