//! `swl ci merge-experiments`, on each push to common's `master`: merges it
//! into the branches of the experiments.
//!
//! Its log is public: it names only branches, commits and files of common.
//! Errors of git and nix go to `SWL_LOG=debug`.

use std::{fs, process::ExitCode};

use anyhow::{Context, Result, ensure};

use crate::{
    check::lock_at,
    ci_update::tree_with_lock,
    common_repo::{CommonRepo, forge_url},
    consumers::COMMON_REPO,
    experiment::BRANCH_PREFIX,
    forge::{TOKEN_ENV, git_token_env, has_token},
    git::{git, git_with_env, short},
    lock_merge,
    nix::Nix,
    step::{Rejection, push_rejection},
    style::{self, Tone},
    tempdir::TempDir,
};

const CMD: &str = "swl ci merge-experiments";

enum Merge {
    Commit(String),
    /// The files in conflict.
    Conflict(Vec<String>),
}

pub fn run(dry_run: bool) -> Result<ExitCode> {
    ensure!(has_token(), "no {TOKEN_ENV}");
    let say = |what: String| style::say(CMD, Tone::Plain, what);
    let auth = git_token_env()?;
    let repo = CommonRepo::scratch()?;
    let refs = format!("refs/heads/{BRANCH_PREFIX}*");
    repo.fetch(&[], &[&format!("+{refs}:{refs}")])?;
    let master = repo.master()?;
    let heads = git(
        repo.dir(),
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname:lstrip=2)",
            &format!("refs/heads/{BRANCH_PREFIX}"),
        ],
    )?;
    let mut complete = true;
    for (head, branch) in heads.lines().filter_map(|l| l.split_once(' ')) {
        if repo.contains(head, &master) {
            say(format!("{branch} has master's {}", short(&master)));
            continue;
        }
        if repo.contains(&master, head) {
            say(format!("{branch} has nothing that master lacks"));
            continue;
        }
        let subject = format!("Merge master ({}) into {branch}", short(&master));
        let failure = match merge(&repo, head, &master, &subject) {
            Ok(Merge::Conflict(files)) => format!(
                "conflicts with master in {}: merge master by hand",
                files.join(", ")
            ),
            Ok(Merge::Commit(_)) if dry_run => {
                say(format!("would push \"{subject}\""));
                continue;
            }
            Ok(Merge::Commit(commit)) => match push(&repo, &auth, branch, head, &commit) {
                Ok(()) => {
                    say(format!("pushed \"{subject}\""));
                    continue;
                }
                Err(e) => {
                    let e = format!("{e:#}");
                    tracing::debug!(branch, error = %e, "{CMD}");
                    match push_rejection(&e) {
                        Some(Rejection::Moved) => "moved meanwhile".to_string(),
                        Some(Rejection::Refused(_)) => "the forge refused the push".to_string(),
                        None => "could not push the merge".to_string(),
                    }
                }
            },
            Err(e) => {
                tracing::debug!(branch, error = %format!("{e:#}"), "{CMD}");
                "could not merge master; SWL_LOG=debug says why".to_string()
            }
        };
        style::tell(
            CMD,
            Tone::Warn,
            format!("warning: {branch}: {failure}; left as it is"),
        );
        complete = false;
    }
    Ok(ExitCode::from(u8::from(!complete)))
}

/// The commit that merges `master` into `head`. `flake.lock` is merged by
/// input even where git finds no conflict in its text.
fn merge(repo: &CommonRepo, head: &str, master: &str, subject: &str) -> Result<Merge> {
    let dir = repo.dir();
    let (tree, mut conflicts) = repo.merge_tree(head, master, master)?;
    conflicts.retain(|f| f != "flake.lock");
    if !conflicts.is_empty() {
        return Ok(Merge::Conflict(conflicts));
    }
    let base = git(dir, &["merge-base", head, master])?;
    let lock = |rev: &str| lock_at(dir, rev)?.context("no flake.lock");
    let wanted = lock_merge::merge(&lock(&base)?, &lock(head)?, &lock(master)?)?;

    // Nix reads no other file to lock the inputs.
    let flake = TempDir::new("swl-experiment")?;
    let text = git(dir, &["show", &format!("{tree}:flake.nix")])?;
    fs::write(flake.path().join("flake.nix"), text)?;
    let locks = TempDir::new("swl-experiment-lock")?;
    let (reference, merged) = (
        locks.path().join("reference.lock"),
        locks.path().join("flake.lock"),
    );
    fs::write(&reference, serde_json::to_vec_pretty(&wanted)?)?;
    Nix::find()?.lock_from(flake.path(), &reference, &[], &merged)?;
    let got = serde_json::from_slice(&fs::read(&merged).context("nix wrote no lock")?)?;
    let unlike = lock_merge::unlike(&wanted, &got)?;
    if !unlike.is_empty() {
        return Ok(Merge::Conflict(vec![format!(
            "flake.lock ({})",
            unlike.join(", ")
        )]));
    }

    let tree = tree_with_lock(dir, &tree, &merged)?;
    // Fail without a configured identity.
    let commit = git(
        dir,
        &[
            "-c",
            "user.useConfigOnly=true",
            "commit-tree",
            "-p",
            head,
            "-p",
            master,
            "-m",
            subject,
            &tree,
        ],
    )?;
    Ok(Merge::Commit(commit))
}

/// Pushes `commit`, which descends from `head`. The lease forces nothing: it
/// keeps a branch deleted meanwhile from being made again.
fn push(
    repo: &CommonRepo,
    auth: &[(String, String)],
    branch: &str,
    head: &str,
    commit: &str,
) -> Result<()> {
    git_with_env(
        repo.dir(),
        auth,
        &[
            "push",
            "--quiet",
            &format!("--force-with-lease=refs/heads/{branch}:{head}"),
            &forge_url(COMMON_REPO),
            &format!("{commit}:refs/heads/{branch}"),
        ],
    )
    .map(|_| ())
}
