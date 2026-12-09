//! `swl ws clone`: each repo's source and view made from the config alone,
//! and the check of the sources that the commands needing them run first.
//!
//! A source fetches its remote's branches into remote-tracking branches
//! (`+refs/heads/*:refs/remotes/origin/*`), so that the base
//! (`origin/master`) is known and follows the remote, and keeps `master`
//! as its only local branch when made, with the base as its upstream:
//! `git clone --bare` alone sets no fetch refspec or upstream and copies
//! every remote branch as a local one, which goes stale. The repo's `git_config` is set in the source, which its worktrees
//! share. The check only reports; `swl ws clone` is the repair, since the
//! source is shared by every workspace.

use std::{collections::BTreeSet, fs, path::Path, process::ExitCode};

use anyhow::{Context, Result, anyhow, bail};

use crate::{
    bump::rev_parse,
    config::{Config, RepoConfig},
    env::shell_quote,
    git::{git, git_ok},
    report::Report,
    style::{self, Tone},
    views::VIEW_BRANCH,
    ws_add::base_remote,
};

const CMD: &str = "swl ws clone";

/// The fetch refspec of `remote` in a source.
fn fetch_refspec(remote: &str) -> String {
    format!("+refs/heads/*:refs/remotes/{remote}/*")
}

/// The fetch refspecs of `remote` in the repository at `dir`.
fn fetch_refspecs(dir: &Path, remote: &str) -> Vec<String> {
    git_ok(
        dir,
        &["config", "--get-all", &format!("remote.{remote}.fetch")],
    )
    .map(|out| out.lines().map(str::to_string).collect())
    .unwrap_or_default()
}

/// Whether the remote-tracking branch `base` (`origin/master`) is known in
/// the repository at `dir`.
fn base_known(dir: &Path, base: &str) -> bool {
    rev_parse(dir, &format!("refs/remotes/{base}")).is_some()
}

/// Whether `dir` is a repository of its own: a bare one, or a main
/// checkout, not a directory inside another repository.
fn is_repository(dir: &Path) -> bool {
    let Ok(dir) = dir.canonicalize() else {
        return false;
    };
    ["--absolute-git-dir", "--show-toplevel"].iter().any(|arg| {
        git_ok(&dir, &["rev-parse", arg])
            .and_then(|p| Path::new(&p).canonicalize().ok())
            .is_some_and(|p| p == dir)
    })
}

/// Whether `a` and `b` are the same path, compared absolute, and canonical
/// where they exist.
fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.canonicalize()
            .or_else(|_| std::path::absolute(p))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    norm(a) == norm(b)
}

/// The repo-local value of the git config `key` in the repository at `dir`.
fn local_config(dir: &Path, key: &str) -> Option<String> {
    git_ok(dir, &["config", "--local", "--get", key])
}

/// What is wrong with a source, as [`check`] finds it.
#[derive(Debug, PartialEq, Eq)]
enum Problem {
    Missing,
    NotARepository,
    /// It does not fetch the base's remote into remote-tracking branches.
    NoFetchRefspec(String),
    /// It does, but its base is not known.
    BaseUnknown,
    /// The repo-local value of a configured git config key differs.
    GitConfig {
        key: String,
        want: String,
        have: Option<String>,
    },
}

/// What is wrong with the source of `rc`. A base that names no remote of
/// the source is left to the commands, which say so in their own way.
fn problems(rc: &RepoConfig) -> Result<Vec<Problem>> {
    let source = &rc.source;
    if !source.exists() {
        return Ok(vec![Problem::Missing]);
    }
    if !is_repository(source) {
        return Ok(vec![Problem::NotARepository]);
    }
    let mut found = Vec::new();
    if let Some(remote) = base_remote(source, rc.base())? {
        if !fetch_refspecs(source, &remote).contains(&fetch_refspec(&remote)) {
            found.push(Problem::NoFetchRefspec(remote));
        } else if !base_known(source, rc.base()) {
            found.push(Problem::BaseUnknown);
        }
    }
    for (key, want) in &rc.git_config {
        let have = local_config(source, key);
        if have.as_deref() != Some(want.as_str()) {
            found.push(Problem::GitConfig {
                key: key.clone(),
                want: want.clone(),
                have,
            });
        }
    }
    Ok(found)
}

/// `problem` of the source of `repo`, with its fix.
fn describe(repo: &str, rc: &RepoConfig, problem: &Problem) -> String {
    let source = rc.source.display();
    let clone = format!("swl ws clone {repo}");
    match problem {
        Problem::Missing => {
            let fix = match rc.remote_url {
                Some(_) => clone,
                None => format!("set remote_url in [repos.{repo}] of the swl config, then {clone}"),
            };
            format!("{repo}: its source {source} does not exist; fix: {fix}")
        }
        Problem::NotARepository => format!(
            "{repo}: its source {source} is not a git repository; fix: move it away, then {clone}"
        ),
        Problem::NoFetchRefspec(remote) => format!(
            "{repo}: its source {source} does not fetch {remote}'s branches into remote-tracking \
             branches (remote.{remote}.fetch has no {}), so its base {} does not follow \
             {remote}; fix: {clone}",
            fetch_refspec(remote),
            rc.base()
        ),
        Problem::BaseUnknown => format!(
            "{repo}: its base {} is not known in its source {source}; fix: {clone}",
            rc.base()
        ),
        Problem::GitConfig { key, want, have } => {
            let have = match have {
                Some(h) => format!("is {h:?}"),
                None => "is not set".to_string(),
            };
            format!(
                "{repo}: git config {key} of its source {source} {have}, not {want:?} as \
                 configured; fix: {clone} (or git -C {} config {key} {})",
                shell_quote(rc.source.as_os_str()),
                shell_quote(want.as_ref())
            )
        }
    }
}

/// Refuses the sources of `repos` that are not set up as swl needs, before
/// a command uses them: each problem on a line, with its fix. Writes
/// nothing.
pub fn check<'a>(config: &Config, repos: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    for repo in repos {
        if !seen.insert(repo) {
            continue;
        }
        let rc = config.repo(repo)?;
        for problem in problems(rc)? {
            lines.push(describe(repo, rc, &problem));
        }
    }
    match lines.is_empty() {
        true => Ok(()),
        false => bail!("{}", lines.join("\n")),
    }
}

/// [`check`] of every configured repo.
pub fn check_all(config: &Config) -> Result<()> {
    check(config, config.repos().map(|(name, _)| name))
}

/// Clones the missing source of `rc` from its `remote_url`: bare, or, when
/// it is its own view, a checkout on [`VIEW_BRANCH`]. Its remote is the
/// one the base names.
fn clone(repo: &str, rc: &RepoConfig, in_place: bool, report: &Report) -> Result<()> {
    let source = &rc.source;
    let url = rc.remote_url.as_deref().ok_or_else(|| {
        anyhow!(
            "{} does not exist, and [repos.{repo}] of the swl config sets no remote_url to clone \
             it from",
            source.display()
        )
    })?;
    let Some((remote, _)) = rc.base().split_once('/') else {
        bail!(
            "its base {} names no remote to clone {} from",
            rc.base(),
            source.display()
        );
    };
    let parent = source
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let dest = source.to_string_lossy();
    let mut args = vec!["clone", "--quiet", "--origin", remote];
    match in_place {
        true => args.extend(["--branch", VIEW_BRANCH]),
        false => args.push("--bare"),
    }
    args.extend(["--", url, &dest]);
    git(parent, &args)?;
    report.step(format!("cloned {url} into {}", source.display()));
    Ok(())
}

/// Drops every local branch of the source at `dir` but [`VIEW_BRANCH`]:
/// the copies of the remote's branches that a bare clone makes.
fn keep_only_view_branch(dir: &Path, report: &Report) -> Result<()> {
    let keep = format!("refs/heads/{VIEW_BRANCH}");
    let refs = git(dir, &["for-each-ref", "--format=%(refname)", "refs/heads"])?;
    let mut dropped = 0;
    for r in refs.lines().filter(|r| *r != keep) {
        git(dir, &["update-ref", "-d", r])?;
        dropped += 1;
    }
    if dropped > 0 {
        report.step(format!(
            "kept {VIEW_BRANCH} as the only local branch, dropped {dropped} other(s)"
        ));
    }
    Ok(())
}

/// Makes the source at `rc.source` fetch the base's `remote` into
/// remote-tracking branches, and fetches it when it did not, or when the
/// base is not known; for a new bare source, `prune_branches`, also drops
/// the local branches but [`VIEW_BRANCH`]. Whether it changed anything.
fn fetch_remote_tracking(
    rc: &RepoConfig,
    remote: &str,
    created: bool,
    prune_branches: bool,
    report: &Report,
) -> Result<bool> {
    let source = &rc.source;
    let base = rc.base();
    let refspec = fetch_refspec(remote);
    let no_refspec = !fetch_refspecs(source, remote).contains(&refspec);
    if no_refspec {
        git(
            source,
            &[
                "config",
                "--add",
                &format!("remote.{remote}.fetch"),
                &refspec,
            ],
        )?;
        report.step(format!("set remote.{remote}.fetch {refspec}"));
    }
    if !(created || no_refspec || !base_known(source, base)) {
        return Ok(false);
    }
    git(source, &["fetch", "--quiet", "--prune", remote])?;
    report.step(format!("fetched {remote}"));
    if prune_branches {
        keep_only_view_branch(source, report)?;
    }
    git(source, &["remote", "set-head", remote, "--auto"])?;
    report.step(format!("set {remote}/HEAD to {remote}'s default branch"));
    if !base_known(source, base) {
        bail!(
            "its base {base} is not known in {} after fetching {remote}",
            source.display()
        );
    }
    Ok(true)
}

/// Sets the configured git config of the source where its repo-local value
/// differs. Whether it changed anything.
fn apply_git_config(rc: &RepoConfig, report: &Report) -> Result<bool> {
    let mut changed = false;
    for (key, want) in &rc.git_config {
        if local_config(&rc.source, key).as_deref() == Some(want.as_str()) {
            continue;
        }
        git(
            &rc.source,
            &["config", "--local", "--replace-all", key, want],
        )?;
        report.step(format!("set git config {key} {want:?}"));
        changed = true;
    }
    Ok(changed)
}

/// Makes the missing view of `rc`, a worktree of the source on
/// [`VIEW_BRANCH`]: the local branch, else a new one at the base. Whether
/// it made one.
fn make_view(rc: &RepoConfig, view: &Path, report: &Report) -> Result<bool> {
    if view.exists() {
        return Ok(false);
    }
    if let Some(parent) = view.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let dest = view.to_string_lossy();
    let local = format!("refs/heads/{VIEW_BRANCH}");
    let mut args = vec!["worktree", "add", "--quiet"];
    match rev_parse(&rc.source, &local) {
        Some(_) => args.extend([&*dest, VIEW_BRANCH]),
        None => args.extend(["-b", VIEW_BRANCH, &dest, rc.base()]),
    }
    git(&rc.source, &args)?;
    report.step(format!(
        "made the view {}, a worktree of the source on {VIEW_BRANCH}",
        view.display()
    ));
    Ok(true)
}

/// Makes the base (`origin/master`: `branch.master.remote origin`,
/// `branch.master.merge refs/heads/master`) the upstream of the source's
/// local [`VIEW_BRANCH`], so that `git pull` works in the view, when it
/// has none: no `branch.master.merge`, as `git clone --bare` leaves it. A
/// source without the local branch is left. Whether it changed anything.
fn track_base(rc: &RepoConfig, remote: &str, branch: &str, report: &Report) -> Result<bool> {
    let source = &rc.source;
    if rev_parse(source, &format!("refs/heads/{VIEW_BRANCH}")).is_none()
        || local_config(source, &format!("branch.{VIEW_BRANCH}.merge")).is_some()
    {
        return Ok(false);
    }
    git(
        source,
        &["config", &format!("branch.{VIEW_BRANCH}.remote"), remote],
    )?;
    git(
        source,
        &[
            "config",
            &format!("branch.{VIEW_BRANCH}.merge"),
            &format!("refs/heads/{branch}"),
        ],
    )?;
    report.step(format!(
        "set the upstream of {VIEW_BRANCH} to {}",
        rc.base()
    ));
    Ok(true)
}

/// Sets up the source of `repo` and its view as [`run`] says. Whether it
/// changed anything.
fn set_up(repo: &str, rc: &RepoConfig, report: &Report) -> Result<bool> {
    let source = &rc.source;
    let view = rc.view.as_deref();
    let in_place = view.is_some_and(|v| same_path(v, source));
    let created = !source.exists();
    if created {
        clone(repo, rc, in_place, report)?;
    } else if !is_repository(source) {
        bail!(
            "{} is not a git repository; move it away, and swl ws clone makes it",
            source.display()
        );
    }
    let mut changed = created;
    if let Some((remote, _)) = rc.base().split_once('/') {
        if base_remote(source, rc.base())?.is_none() {
            bail!(
                "{} has no remote {remote}, which its base {} names; add it: git -C {} remote \
                 add {remote} <url>",
                source.display(),
                rc.base(),
                shell_quote(source.as_os_str())
            );
        }
        let prune_branches = created && !in_place;
        changed |= fetch_remote_tracking(rc, remote, created, prune_branches, report)?;
    }
    changed |= apply_git_config(rc, report)?;
    if let Some(view) = view.filter(|_| !in_place) {
        changed |= make_view(rc, view, report)?;
    }
    if let Some((remote, branch)) = rc.base().split_once('/') {
        changed |= track_base(rc, remote, branch, report)?;
    }
    Ok(changed)
}

/// `swl ws clone [REPO...]`, every configured repo without one: a section
/// per repo. A missing source is cloned from `remote_url` (bare, or a
/// checkout when it is its own view), fetches into remote-tracking
/// branches, keeps only [`VIEW_BRANCH`] as a local branch, has its
/// remote's HEAD and the configured git config; a missing view is made;
/// the local [`VIEW_BRANCH`] tracks the base. An existing source gets the
/// fetch refspec (then a fetch), the git config and the upstream it
/// lacks; its branches are left. A repo that fails is an error
/// (exit 2) after the others are done.
pub fn run(config: &Config, repos: &[String]) -> Result<ExitCode> {
    let selected: Vec<(&str, &RepoConfig)> = match repos.is_empty() {
        true => config.repos().collect(),
        false => repos
            .iter()
            .map(|r| Ok((r.as_str(), config.repo(r)?)))
            .collect::<Result<_>>()?,
    };
    let report = Report::new(CMD);
    if selected.is_empty() {
        report.say(Tone::Plain, "no repo is configured");
        return Ok(ExitCode::SUCCESS);
    }
    let mut errors = Vec::new();
    let mut seen = BTreeSet::new();
    for (repo, rc) in selected {
        if !seen.insert(repo) {
            continue;
        }
        report.section(repo);
        match set_up(repo, rc, &report) {
            Ok(true) => report.end(Tone::Good, format!("set up {}", rc.source.display())),
            Ok(false) => report.end(
                Tone::Good,
                format!("{} is set up already", rc.source.display()),
            ),
            Err(e) => {
                tracing::debug!(repo, "the source failed: {e:#}");
                errors.push(format!("{repo}: {e:#}"));
            }
        }
    }
    report.close();
    for e in &errors {
        style::tell(CMD, Tone::Error, format!("error: {e}"));
    }
    Ok(match errors.is_empty() {
        true => ExitCode::SUCCESS,
        false => ExitCode::from(2),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::TempDir;

    fn g(dir: &Path, args: &[&str]) -> String {
        let out = crate::git::command()
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn problems_name_each_fix() {
        let tmp = TempDir::new("swl-ws-clone-test").unwrap();
        let remote = tmp.path().join("remote");
        fs::create_dir(&remote).unwrap();
        g(&remote, &["init", "-q", "-b", "master"]);
        g(&remote, &["commit", "-q", "--allow-empty", "-m", "a"]);
        let plain = tmp.path().join("plain.git");
        g(
            tmp.path(),
            &[
                "clone",
                "-q",
                "--bare",
                &remote.to_string_lossy(),
                &plain.to_string_lossy(),
            ],
        );
        let not_repo = tmp.path().join("not-a-repo");
        fs::create_dir(&not_repo).unwrap();
        let config = Config::parse(&format!(
            "[repos.plain]\nsource = \"{}\"\n[repos.plain.git_config]\nuser.name = \"P Q\"\n\
             [repos.gone]\nsource = \"{}/gone.git\"\n\
             [repos.odd]\nsource = \"{}\"\n",
            plain.display(),
            tmp.path().display(),
            not_repo.display()
        ))
        .unwrap();
        let err = check(&config, ["plain", "gone", "odd", "plain"])
            .unwrap_err()
            .to_string();
        let lines: Vec<&str> = err.lines().collect();
        let p = plain.display();
        assert_eq!(
            lines,
            [
                format!(
                    "plain: its source {p} does not fetch origin's branches into remote-tracking \
                     branches (remote.origin.fetch has no +refs/heads/*:refs/remotes/origin/*), \
                     so its base origin/master does not follow origin; fix: swl ws clone plain"
                ),
                format!(
                    "plain: git config user.name of its source {p} is not set, not \"P Q\" as \
                     configured; fix: swl ws clone plain (or git -C {p} config user.name 'P Q')"
                ),
                format!(
                    "gone: its source {}/gone.git does not exist; fix: set remote_url in \
                     [repos.gone] of the swl config, then swl ws clone gone",
                    tmp.path().display()
                ),
                format!(
                    "odd: its source {} is not a git repository; fix: move it away, then swl ws \
                     clone odd",
                    not_repo.display()
                ),
            ]
        );

        // The refspec alone: the base is not known until fetched.
        g(
            &plain,
            &[
                "config",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ],
        );
        g(&plain, &["config", "user.name", "P Q"]);
        let err = check(&config, ["plain"]).unwrap_err().to_string();
        assert_eq!(
            err,
            format!(
                "plain: its base origin/master is not known in its source {p}; fix: swl ws clone plain"
            )
        );
        g(&plain, &["fetch", "-q", "origin"]);
        check(&config, ["plain"]).unwrap();
    }
}
