//! `swl bump`: moves common's inputs forward in one MR of common. Each root
//! input whose declared branch (the forks' `swan-lake-current…`, the default
//! branch without a ref) has moved forward of the locked rev is relocked at
//! that branch's head; one whose head does not descend from the locked rev
//! is left and reported. The commit goes on the branch [`BRANCH`], published
//! as `swl publish` publishes ([`crate::publish`]).
//!
//! A rerun updates the open MR, always by fast-forward: it starts at the
//! MR's head, so that commits added to it stay, with master merged into it
//! (a conflict in `flake.lock` alone takes master's, relocked again).
//!
//! The work is done in a scratch worktree of common's source. `--dry-run`
//! writes nothing.

use std::{fs, path::Path};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::{
    ancestry::{self, History, Source},
    check,
    config::Config,
    consumers::COMMON_REPO,
    forge::{ForgeWriter, PrInfo, PrReader, agit_mr_of, is_agit_of, pull_ref},
    git::{
        Scratch, base_branch, command, git, is_ancestor, is_rev, rev_parse, short, valid_branch,
    },
    lock_change,
    merge_driver::git_args_with_attr_source,
    mr_ref::MrRef,
    nix::Nix,
    publish,
    relock::relock,
    report::Report,
    style::Tone,
    workspace::Checkout,
    ws_add::Fetcher,
};

const CMD: &str = "swl bump";

/// The branch of the bump MR, and the topic of an AGit one.
pub(crate) const BRANCH: &str = "swl-bump";

/// The remote that `swl publish` pushes to.
const REMOTE: &str = "origin";

/// How one of common's inputs stands against its declared branch.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Judged {
    Current,
    /// The branch's head descends from the locked rev.
    Forward(String),
    /// The branch's head does not descend from the locked rev (a rebased
    /// fork): left.
    NotForward(String),
    /// Not judged, with the reason: left.
    Unknown(String),
}

#[derive(Debug)]
struct InputPlan {
    name: String,
    /// The lock node's `locked`, and its rev.
    locked: Value,
    old: String,
    /// The declared branch, for messages.
    branch: String,
    judged: Judged,
}

/// How each of common's root inputs stands against the head of its
/// declared ref (from its lock node's `original`; the default branch
/// without one), by `ls-remote`, and whether that is a forward move, asked
/// of its source as `swl check` does.
fn plan_inputs(lock: &Value, history: &dyn History) -> Result<Vec<InputPlan>> {
    let mut plans = Vec::new();
    for (name, edge) in lock_change::root_inputs(lock)? {
        let Some(key) = edge.as_str() else { continue };
        let node = &lock["nodes"][key];
        let locked = node.get("locked").cloned().unwrap_or(Value::Null);
        let original = node.get("original").cloned().unwrap_or(Value::Null);
        let old = locked
            .get("rev")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let declared_ref = original.get("ref").and_then(Value::as_str);
        let branch = declared_ref.unwrap_or("the default branch").to_string();
        let judged = judge(&locked, &original, &old, declared_ref, history);
        tracing::debug!(%name, %old, ?judged, "common's input against its declared branch");
        plans.push(InputPlan {
            name,
            locked,
            old,
            branch,
            judged,
        });
    }
    Ok(plans)
}

fn judge(
    locked: &Value,
    original: &Value,
    old: &str,
    declared_ref: Option<&str>,
    history: &dyn History,
) -> Judged {
    if original.get("rev").is_some() {
        return Judged::Unknown("flake.nix pins it to a rev".into());
    }
    if !is_rev(old) {
        return Judged::Unknown("no full locked rev".into());
    }
    let source = match Source::of(locked) {
        Ok(s) => s,
        Err(e) => return Judged::Unknown(e),
    };
    let Some(url) = ancestry::git_url(locked) else {
        return Judged::Unknown("not a git source".into());
    };
    let refname = match declared_ref {
        None => "HEAD".to_string(),
        Some(r) if r.starts_with("refs/") => r.to_string(),
        Some(r) if valid_branch(r) => format!("refs/heads/{r}"),
        Some(r) => return Judged::Unknown(format!("its ref {r:?} is not a branch name")),
    };
    let tip = match ancestry::remote_head(&url, &refname) {
        Ok(t) => t,
        Err(e) => return Judged::Unknown(format!("cannot read {refname} of {url}: {e}")),
    };
    if tip == old {
        return Judged::Current;
    }
    match history.contains(&source, old, &tip) {
        Ok(true) => Judged::Forward(tip),
        Ok(false) => Judged::NotForward(tip),
        Err(e) => Judged::Unknown(format!(
            "cannot determine whether {} -> {} is a forward move: {e}",
            short(old),
            short(&tip)
        )),
    }
}

/// Says how common's inputs stand.
fn report_plan(report: &Report, plans: &[InputPlan]) {
    let current: Vec<&str> = plans
        .iter()
        .filter(|p| p.judged == Judged::Current)
        .map(|p| p.name.as_str())
        .collect();
    if !current.is_empty() {
        report.list("common: up to date", &current);
    }
    for p in plans {
        let (old, name) = (short(&p.old), &p.name);
        match &p.judged {
            Judged::Current => {}
            Judged::Forward(new) => report.step(format!(
                "common: {name} {old} -> {} ({})",
                short(new),
                p.branch
            )),
            Judged::NotForward(new) => report.warn(format!(
                "common: {name}: not bumped: {old} -> {} ({}) is not a forward move, the new rev \
                 does not descend from the locked one; left at {old}",
                short(new),
                p.branch
            )),
            Judged::Unknown(why) => {
                report.warn(format!("common: {name}: not bumped: {why}; left at {old}"))
            }
        }
    }
}

/// The open bump MR, and the head that a rerun goes on from.
struct Open {
    /// The tip of [`BRANCH`] on the forge, or of its AGit MR, unless master
    /// has it.
    tip: Option<String>,
    mr: Option<PrInfo>,
}

fn open_bump(
    src: &Path,
    master: &str,
    head: &str,
    reader: &dyn PrReader,
    login: impl FnOnce() -> Option<String>,
) -> Result<Open> {
    let open = reader
        .open_prs(COMMON_REPO)
        .with_context(|| format!("cannot list the open MRs of {COMMON_REPO}"))?
        .unwrap_or_default();
    let ours = |p: &&PrInfo| match p.agit {
        Some(_) => is_agit_of(p, BRANCH, None),
        None => p.head_ref == BRANCH,
    };
    if let Some((p, onto)) = open.iter().filter(ours).find_map(|p| {
        let onto = p.base_ref.as_deref().filter(|b| *b != master)?;
        Some((p, onto))
    }) {
        bail!(
            "{}, the MR of {BRANCH}, merges into {onto}, not {master}: retarget it to {master}, \
             then rerun swl bump",
            MrRef::new(COMMON_REPO, p.number).mention()
        );
    }
    let refname = format!("refs/heads/{BRANCH}");
    let on_origin = git(src, &["ls-remote", REMOTE, &refname])?;
    let on_origin = on_origin.split_whitespace().next().map(str::to_string);
    let (tip, refname, mr) = match on_origin {
        Some(tip) => {
            let mr = open
                .into_iter()
                .find(|p| p.agit.is_none() && p.head_ref == BRANCH);
            (tip, refname, mr)
        }
        None => match agit_mr_of(&open, Some(master), BRANCH, login).cloned() {
            Some(mr) => (mr.head_sha.clone(), pull_ref(mr.number), Some(mr)),
            None => {
                return Ok(Open {
                    tip: None,
                    mr: None,
                });
            }
        },
    };
    if rev_parse(src, &tip).is_none() {
        git(src, &["fetch", "--quiet", "--no-tags", REMOTE, &refname])?;
    }
    Ok(Open {
        tip: (!is_ancestor(src, &tip, head)).then_some(tip),
        mr,
    })
}

/// What the bump starts from.
struct Start {
    rev: String,
    /// The master to merge into `rev` first.
    merge: Option<String>,
    /// That merge takes master's `flake.lock`, which conflicts.
    masters_lock: bool,
    /// `flake.lock` after the merge.
    lock: Value,
}

/// The bump MR's head with master at `head`, else master.
fn start(src: &Path, tip: Option<&str>, head: &str) -> Result<Start> {
    let lock_at = |rev: &str| {
        check::lock_at(src, rev)?
            .ok_or_else(|| anyhow!("{COMMON_REPO} has no flake.lock at {}", short(rev)))
    };
    let at = |rev: &str| -> Result<Start> {
        Ok(Start {
            rev: rev.to_string(),
            merge: None,
            masters_lock: false,
            lock: lock_at(rev)?,
        })
    };
    let Some(tip) = tip else {
        return at(head);
    };
    if is_ancestor(src, head, tip) {
        return at(tip);
    }
    let out = command()
        .arg("-C")
        .arg(src)
        .args(git_args_with_attr_source(head)?)
        .args([
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            tip,
            head,
        ])
        .output()
        .context("running git merge-tree")?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let tree = lines.next().unwrap_or("").to_string();
    let conflicts: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();
    let masters_lock = match (out.status.code(), conflicts.as_slice()) {
        (Some(0), _) => false,
        (Some(1), ["flake.lock"]) => true,
        (Some(1), files) => bail!(
            "{BRANCH} at {} conflicts with master in {}: merge master into it, push it, then \
             rerun {CMD}",
            short(tip),
            files.join(", ")
        ),
        _ => bail!(
            "git merge-tree {tip} {head} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    };
    Ok(Start {
        rev: tip.to_string(),
        merge: Some(head.to_string()),
        masters_lock,
        lock: lock_at(if masters_lock { head } else { &tree })?,
    })
}

/// `git` in the scratch worktree `dir`, without the source's hooks: they are
/// for its checkouts, which may have tools that a scratch worktree lacks.
fn git_no_hooks(dir: &Path, args: &[&str]) -> Result<String> {
    git(dir, &[&["-c", "core.hooksPath=/dev/null"], args].concat())
}

/// Commits the bump in the scratch worktree `dir` of `start`.
fn commit(
    dir: &Path,
    start: &Start,
    moves: &[(String, Value, String)],
    subject: &str,
    body: &str,
) -> Result<()> {
    if let Some(master) = &start.merge {
        let args = git_args_with_attr_source(master)?;
        let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
        args.extend(["merge", "--quiet", "--no-ff", "--no-commit", master]);
        let merged = git_no_hooks(dir, &args);
        if !start.masters_lock {
            merged?;
        } else {
            git(dir, &["checkout", "--quiet", master, "--", "flake.lock"])?;
        }
    }
    if !moves.is_empty() {
        let bytes = relock(&Nix::find()?, dir, &start.lock, moves)?;
        fs::write(dir.join("flake.lock"), bytes).context("writing flake.lock")?;
        git(dir, &["add", "--", "flake.lock"])?;
    }
    let mut args = vec!["commit", "--quiet", "--no-verify", "-m", subject];
    if !body.is_empty() {
        args.extend(["-m", body]);
    }
    git_no_hooks(dir, &args).map(|_| ())
}

/// The commit's body: each input moved, and those left because their branch
/// is no forward move.
fn describe(plans: &[InputPlan]) -> String {
    let lines: Vec<String> = plans
        .iter()
        .filter_map(|p| match &p.judged {
            Judged::Forward(new) => Some(format!(
                "- {}: {} -> {} ({})",
                p.name,
                short(&p.old),
                short(new),
                p.branch
            )),
            Judged::NotForward(new) => Some(format!(
                "- {}: left at {}: {} is not a forward move",
                p.name,
                short(&p.old),
                short(new)
            )),
            _ => None,
        })
        .collect();
    lines.join("\n")
}

/// `swl bump`. `writer` is `None` for a dry run.
pub fn run(
    config: &Config,
    reader: &dyn PrReader,
    writer: Option<&dyn ForgeWriter>,
    history: &dyn History,
) -> Result<()> {
    let report = &Report::new(CMD);
    let rc = config.repo(COMMON_REPO)?;
    let (src, base) = (&rc.source, rc.base());
    let master = base_branch(base);
    report.section("common");
    Fetcher::new(true).fetch(src, REMOTE)?;
    let head = rev_parse(src, base)
        .ok_or_else(|| anyhow!("{COMMON_REPO}: {base} is not known in {}", src.display()))?;
    let login = || writer?.login().ok().flatten();
    let open = open_bump(src, master, &head, reader, login)?;
    let start = start(src, open.tip.as_deref(), &head)?;
    let mr = open.mr.map(|p| MrRef::new(COMMON_REPO, p.number));
    if let (Some(tip), Some(mr)) = (&open.tip, &mr) {
        report.step(format!(
            "common: {} is open at {}: going on from it",
            mr.mention(),
            short(tip)
        ));
    }
    let plans = plan_inputs(&start.lock, history)?;
    report_plan(report, &plans);
    let moves: Vec<(String, Value, String)> = plans
        .iter()
        .filter_map(|p| match &p.judged {
            Judged::Forward(new) => Some((p.name.clone(), p.locked.clone(), new.clone())),
            _ => None,
        })
        .collect();
    if moves.is_empty() && !start.masters_lock {
        match (&open.tip, &mr) {
            (None, _) => {
                report.end(
                    Tone::Good,
                    format!("common: nothing to bump at {}", short(&head)),
                );
                return Ok(());
            }
            (Some(_), Some(mr)) => {
                report.end(Tone::Good, format!("common: {} is up to date", mr.link()));
                return Ok(());
            }
            // Pushed by an earlier run, which opened no MR.
            (Some(_), None) => {}
        }
    }
    let names: Vec<&str> = moves.iter().map(|(n, _, _)| n.as_str()).collect();
    let subject = match names.is_empty() {
        true => format!("swl: merge {master} into {BRANCH}"),
        false => format!("swl: bump {}", names.join(", ")),
    };
    let Some(writer) = writer else {
        let target = match &mr {
            Some(mr) => format!("update {}", mr.link()),
            None => format!("open an MR of {COMMON_REPO}"),
        };
        report.end(
            Tone::Plain,
            format!("dry run, nothing was written; it would commit {subject:?} and {target}"),
        );
        return Ok(());
    };
    let scratch = Scratch::new(src, COMMON_REPO, &start.rev)?;
    let body = describe(&plans);
    if !moves.is_empty() || start.masters_lock {
        commit(&scratch.dir, &start, &moves, &subject, &body)?;
    }
    let extra = match body.is_empty() {
        true => String::new(),
        false => format!("\n{body}\n"),
    };
    let checkout = Checkout {
        name: COMMON_REPO.to_string(),
        dir: scratch.dir.clone(),
        shared: None,
    };
    let number = publish::publish_head(
        report,
        writer,
        reader,
        COMMON_REPO,
        &checkout,
        BRANCH,
        base,
        &extra,
    )?;
    if let Some(mr) = mr.filter(|mr| mr.number != number) {
        report.warn(format!(
            "warning: {} is open too, which this login may not push to: close one of them",
            mr.mention()
        ));
    }
    Ok(())
}
