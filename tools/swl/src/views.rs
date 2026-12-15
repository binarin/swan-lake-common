//! `swl views`: the umbrella's read-only checkouts on `master`, one per repo
//! that sets `view` in the config, fast-forwarded to the repo's base. Never
//! a rebase: a view with uncommitted changes, on another branch or with
//! commits of its own is skipped with a warning. `land` and `bump` run it
//! quietly at the end of a successful run, and the lander after each
//! landing ([`after_landing`]). `swl views` alone also sets swl's
//! merge driver for `tools/swl/version.nix` in each repo's shared git config
//! (its source's), interim until SL-493 ([`crate::merge_driver`]).

use std::{path::Path, process::ExitCode};

use anyhow::Result;

use crate::{
    bump::{is_ancestor, rev_parse},
    config::Config,
    git::{git, git_ok, short},
    report::Report,
    style::{self, Tone},
    ws_add::{Fetcher, base_remote},
};

const CMD: &str = "swl views";

/// The branch a view is on.
pub(crate) const VIEW_BRANCH: &str = "master";

/// What became of one view.
#[derive(Debug)]
enum Outcome {
    FastForwarded {
        from: String,
        to: String,
    },
    UpToDate(String),
    /// Left as it is, and why.
    Skipped(String),
}

/// The view at `view` fast-forwarded to `base`: its repository's base
/// remote fetched first (the source's, for a worktree of it).
fn update(view: &Path, base: &str, fetcher: &Fetcher) -> Result<Outcome> {
    let skip = |why: String| {
        Ok(Outcome::Skipped(format!(
            "skipped {}: {why}",
            view.display()
        )))
    };
    if !view.exists() {
        return skip("it does not exist".into());
    }
    let top = git_ok(view, &["rev-parse", "--show-toplevel"]);
    let is_top = top.is_some_and(|t| Path::new(&t).canonicalize().ok() == view.canonicalize().ok());
    if !is_top {
        return skip("it is not a git checkout".into());
    }
    match git_ok(view, &["symbolic-ref", "--quiet", "--short", "HEAD"]) {
        Some(b) if b == VIEW_BRANCH => {}
        Some(b) => return skip(format!("it is on the branch {b}, not {VIEW_BRANCH}")),
        None => {
            let head = git(view, &["rev-parse", "HEAD"])?;
            return skip(format!(
                "it is detached at {}, not on {VIEW_BRANCH}",
                short(&head)
            ));
        }
    }
    if !git(view, &["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
        return skip("it has uncommitted changes".into());
    }
    if let Some(remote) = base_remote(view, base)? {
        fetcher.fetch(view, &remote)?;
    }
    let Some(target) = rev_parse(view, base) else {
        return skip(format!("{base} is not known there"));
    };
    let head = git(view, &["rev-parse", "HEAD"])?;
    if head == target {
        return Ok(Outcome::UpToDate(target));
    }
    if !is_ancestor(view, &head, &target) {
        let own = git(view, &["rev-list", "--count", &format!("{target}..{head}")])?;
        return skip(format!(
            "{VIEW_BRANCH} has {own} commit(s) not on {base} (fast-forward only)"
        ));
    }
    git(view, &["merge", "--ff-only", "--quiet", base])?;
    let to = git(view, &["rev-parse", "HEAD"])?;
    Ok(Outcome::FastForwarded { from: head, to })
}

/// The configured views, by repo name: `(repo, view, base, source)`.
fn views(config: &Config) -> Vec<(&str, &Path, &str, &Path)> {
    config
        .repos()
        .filter_map(|(name, rc)| Some((name, rc.view.as_deref()?, rc.base(), rc.source.as_path())))
        .collect()
}

fn ff_line(view: &Path, base: &str, from: &str, to: &str) -> String {
    format!(
        "fast-forwarded {} from {} to {} ({base})",
        view.display(),
        short(from),
        short(to)
    )
}

/// `swl views`: a section per view, closed by its outcome, after a step
/// when it set the merge driver in the source's git config. A view skipped
/// is a warning; a view that git fails to fetch or fast-forward, or a
/// source whose config git fails to set, is an error (exit 2), after the
/// others are done.
pub fn run(config: &Config, fetcher: &Fetcher) -> Result<ExitCode> {
    let report = Report::new(CMD);
    let views = views(config);
    if views.is_empty() {
        report.say(Tone::Plain, "no repo of the config sets view");
        return Ok(ExitCode::SUCCESS);
    }
    let mut errors = Vec::new();
    for (repo, view, base, source) in views {
        report.section(repo);
        match crate::merge_driver::ensure_config(source) {
            Ok(true) => report.step(format!(
                "set the merge driver {} in the git config of {}",
                crate::merge_driver::DRIVER,
                source.display()
            )),
            Ok(false) => {}
            Err(e) => {
                tracing::debug!(repo, "the merge driver's config failed: {e:#}");
                errors.push(format!("{repo}: {e:#}"));
            }
        }
        match update(view, base, fetcher) {
            Ok(Outcome::FastForwarded { from, to }) => {
                report.end(Tone::Good, ff_line(view, base, &from, &to));
            }
            Ok(Outcome::UpToDate(at)) => report.end(
                Tone::Good,
                format!("{} is up to date at {}", view.display(), short(&at)),
            ),
            Ok(Outcome::Skipped(why)) => report.end(Tone::Warn, why),
            Err(e) => {
                tracing::debug!(repo, "the view failed: {e:#}");
                errors.push(format!("{repo}: {e:#}"));
            }
        }
    }
    report.close();
    for e in &errors {
        style::tell(CMD, Tone::Error, format!("error: {e}"));
    }
    Ok(if errors.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}

/// What a quiet run of the views did: each view fast-forwarded
/// ([`Tone::Good`]), or skipped or failed ([`Tone::Warn`]); nothing of
/// those up to date.
fn quiet_outcomes(config: &Config) -> Vec<(Tone, String)> {
    let fetcher = Fetcher::new(true);
    let mut out = Vec::new();
    for (repo, view, base, _) in views(config) {
        match update(view, base, &fetcher) {
            Ok(Outcome::FastForwarded { from, to }) => out.push((
                Tone::Good,
                format!("{repo}: {}", ff_line(view, base, &from, &to)),
            )),
            Ok(Outcome::UpToDate(_)) => {}
            Ok(Outcome::Skipped(why)) => out.push((Tone::Warn, format!("{repo}: {why}"))),
            Err(e) => out.push((
                Tone::Warn,
                format!("{repo}: {e:#}; rerun swl views (or swl views --no-fetch)"),
            )),
        }
    }
    out
}

/// The views after a successful `land` or `bump` (`cmd`): one section,
/// `views`, with what moved or was skipped; failures are warnings too.
pub fn quietly(cmd: &'static str, config: &Config) {
    let report = Report::new(cmd);
    report.section("views");
    for (tone, text) in quiet_outcomes(config) {
        match tone {
            Tone::Warn => report.warn(text),
            tone => report.outcome(tone, text),
        }
    }
}

/// The views after a landing by the lander: a line per view that moved
/// (`swl land: views: <repo>: fast-forwarded …`) or that was skipped or
/// failed (`swl land: views: warning: <repo>: …`), for its log; nothing
/// when every view is up to date. A problem is a warning only.
pub(crate) fn after_landing(config: &Config) -> Vec<String> {
    quiet_outcomes(config)
        .into_iter()
        .map(|(tone, text)| {
            let text = match tone {
                Tone::Warn => format!("warning: {text}"),
                _ => text,
            };
            style::line("swl land: views", tone, text)
        })
        .collect()
}
