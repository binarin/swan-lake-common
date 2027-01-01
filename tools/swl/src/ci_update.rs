//! The MRs that keep an input at the tip of its repo's `master`: a consumer's
//! "update common" and common's "update zwanenzang". `swl ci start-updates`,
//! on the `master` of the upstream repo, starts the [`Upstream::workflow`] of
//! the repos that lock it; that runs `swl ci update-common` or `swl ci
//! update-zwanenzang`, which keeps one MR there.
//!
//! The log of `start-updates` is public and the consumers are not: it names
//! repos, and errors go to `SWL_LOG=debug`.

use std::{env, fs, path::Path, process::ExitCode, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::{
    check::lock_at,
    common_input::{self, Common},
    common_repo::{forge_url, lock_entry},
    config::Config,
    consumers::{COMMON_REPO, ZWANENZANG_REPO},
    forge::{
        CloseOutcome, FORGE_OWNER, FjWriter, ForgeReader, ForgeWriter, PrReader, TOKEN_ENV,
        git_token_env, has_token,
    },
    git::{NO_REPO_DIR, git, git_ok, git_with_env, is_ancestor, short},
    github,
    mr_ref::MrRef,
    step,
    style::{self, Tone},
    tempdir::TempDir,
};

const MASTER: &str = "master";
const START: &str = "swl ci start-updates";

/// A repo whose `master` an input of others follows.
pub struct Upstream {
    repo: &'static str,
    /// What the title calls it.
    name: &'static str,
    /// The command that refreshes the MR.
    command: &'static str,
    /// The workflow that runs it, in the repos that lock this one.
    workflow: &'static str,
    /// The branch of the MR, the only one that is ever force-pushed.
    branch: &'static str,
}

pub const COMMON: Upstream = Upstream {
    repo: COMMON_REPO,
    name: "common",
    command: "swl ci update-common",
    workflow: "update-common.yaml",
    branch: "update-common",
};

pub const ZWANENZANG: Upstream = Upstream {
    repo: ZWANENZANG_REPO,
    name: "zwanenzang",
    command: "swl ci update-zwanenzang",
    workflow: "update-zwanenzang.yaml",
    branch: "update-zwanenzang",
};

impl Upstream {
    /// The one that `repo` locks.
    fn of(repo: &str) -> &'static Self {
        match repo {
            COMMON_REPO => &ZWANENZANG,
            _ => &COMMON,
        }
    }

    fn title(&self) -> String {
        format!("flake.lock: update {}", self.name)
    }

    fn body(&self) -> String {
        format!(
            "\
Moves `{}` to the newest commit of {}'s `master`. A red check means that this repo does not work \
with it yet.

Each push to that `master` replaces the commit here. Once the branch has any other commit, such \
as a fix, it is left alone.

Opened by swl.
",
            self.name, self.repo
        )
    }

    fn say(&self, what: String) {
        style::say(self.command, Tone::Plain, what);
    }
}

/// How long to wait for GitHub's mirror of the upstream, and how often to
/// look.
pub struct MirrorWait {
    pub timeout: Duration,
    pub interval: Duration,
}

/// `swl ci start-updates`. A repo without the workflow is a warning, any
/// other failure also makes the exit status 1.
pub fn start(repos: &[String]) -> Result<ExitCode> {
    if let Some(repo) = repos.iter().find(|r| r.contains(['/', '#'])) {
        bail!("{repo:?} is not a repo's name");
    }
    let writer = match has_token() {
        true => FjWriter::from_token_env()?,
        false => FjWriter::from_env()?,
    };
    let mut complete = true;
    for repo in repos {
        let workflow = Upstream::of(repo).workflow;
        match writer.dispatch(repo, workflow, MASTER) {
            Ok(true) => style::say(START, Tone::Plain, format!("{repo}: started {workflow}")),
            Ok(false) => style::tell(
                START,
                Tone::Warn,
                format!("warning: {repo}: has no {workflow}"),
            ),
            Err(e) => {
                tracing::debug!(repo, error = %format!("{e:#}"), "{START}");
                style::tell(
                    START,
                    Tone::Warn,
                    format!("warning: {repo}: could not start {workflow}"),
                );
                complete = false;
            }
        }
    }
    Ok(ExitCode::from(u8::from(!complete)))
}

const UPSTREAM_MASTER: &str = "refs/upstream/master";

/// The repo that locks `upstream`, in a scratch repository with its `master`
/// and the MR's branch, and with the `master` of `upstream`.
struct Consumer<'a> {
    config: &'a Config,
    upstream: &'a Upstream,
    tmp: TempDir,
    url: String,
    /// What gives git the token.
    auth: Vec<(String, String)>,
    master: String,
    branch: Option<String>,
    /// The head of the upstream's `master`.
    tip: String,
}

fn subject(input: &str, rev: &str) -> String {
    format!("flake.lock: {input} at {}", short(rev))
}

impl<'a> Consumer<'a> {
    fn fetch(repo: &str, upstream: &'a Upstream, config: &'a Config) -> Result<Self> {
        let tmp = TempDir::new("swl-update")?;
        let auth = git_token_env()?;
        let url = forge_url(repo);
        let (master, branch) = (
            format!("refs/heads/{MASTER}"),
            format!("refs/heads/{}", upstream.branch),
        );
        let path = tmp.path().to_string_lossy().into_owned();
        git(
            Path::new(NO_REPO_DIR),
            &["init", "--quiet", "--bare", "--initial-branch=none", &path],
        )?;
        let on_forge = git_with_env(tmp.path(), &auth, &["ls-remote", &url, &master, &branch])?;
        let specs: Vec<String> = on_forge
            .lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .map(|r| format!("+{r}:{r}"))
            .collect();
        let mut args = vec!["fetch", "--quiet", "--no-tags", &url];
        args.extend(specs.iter().map(String::as_str));
        git_with_env(tmp.path(), &auth, &args)?;
        // After the branch: what the branch locks is then no newer than the
        // tip.
        let of = forge_url(upstream.repo);
        let refspec = format!("+{master}:{UPSTREAM_MASTER}");
        git(
            tmp.path(),
            &["fetch", "--quiet", "--no-tags", &of, &refspec],
        )?;
        let at = |r: &str| git_ok(tmp.path(), &["rev-parse", "--verify", "--quiet", r]);
        Ok(Self {
            master: at(&master).with_context(|| format!("{repo} has no {MASTER}"))?,
            branch: at(&branch),
            tip: at(UPSTREAM_MASTER)
                .with_context(|| format!("{} has no {MASTER}", upstream.repo))?,
            config,
            upstream,
            url,
            auth,
            tmp,
        })
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        git(self.tmp.path(), args)
    }

    /// The input of the upstream that `commit` locks, and its rev.
    fn locked(&self, commit: &str) -> Result<(String, String)> {
        let repo = self.upstream.repo;
        let lock = lock_at(self.tmp.path(), commit)?.context("no flake.lock")?;
        match repo {
            ZWANENZANG_REPO => common_input::zwanenzang(self.config, &lock)?,
            _ => common_input::common(self.config, &lock).map(|Common { input, rev }| (input, rev)),
        }
        .with_context(|| format!("flake.lock has no input of {repo} at its master"))
    }

    /// Whether the history of `tip` has `commit`.
    fn contains(&self, tip: &str, commit: &str) -> bool {
        is_ancestor(self.tmp.path(), commit, tip)
    }

    /// The tree of `base` with its `input` locked at `rev`.
    fn relocked(&self, base: &str, input: &str, rev: &str) -> Result<String> {
        let lock = self.tmp.path().join("swl-flake.lock");
        fs::write(&lock, self.git(&["show", &format!("{base}:flake.lock")])?)?;
        lock_entry(
            &["write", "--input", input, "--rev", rev],
            &lock,
            self.tmp.path(),
        )?;
        let blob = self.git(&["hash-object", "-w", "--no-filters", &lock.to_string_lossy()])?;
        self.git(&["read-tree", base])?;
        self.git(&[
            "update-index",
            "--cacheinfo",
            &format!("100644,{blob},flake.lock"),
        ])?;
        self.git(&["write-tree"])
    }

    /// Whether `commit` is one that this command makes: the same message and
    /// tree come out when it is made again from its parent. The author does
    /// not tell, as a consumer's CI may commit under a person's name.
    fn is_ours(&self, commit: &str) -> Result<bool> {
        let log = self.git(&["log", "-1", "--format=%P%n%T%n%B", commit])?;
        let mut lines = log.splitn(3, '\n');
        let (Some(parent), Some(tree), Some(message)) = (lines.next(), lines.next(), lines.next())
        else {
            return Ok(false);
        };
        let Ok((input, rev)) = self.locked(commit) else {
            return Ok(false);
        };
        if parent.contains(' ') || message.trim_end() != subject(&input, &rev) {
            return Ok(false);
        }
        // An error is an entry that lock-entry refuses.
        Ok(self.relocked(parent, &input, &rev).is_ok_and(|t| t == tree))
    }

    /// Pushes a commit on `master` that locks `input` at the tip as the
    /// branch, unless that is what the branch has. With `wait`, GitHub's
    /// mirror has the tip first.
    fn push(&self, input: &str, wait: Option<&MirrorWait>, dry_run: bool) -> Result<()> {
        let (up, tip) = (self.upstream, self.tip.as_str());
        let branch = up.branch;
        let subject = subject(input, tip);
        if let Some(old) = &self.branch
            && self.git(&["rev-parse", &format!("{old}~")]).ok().as_ref() == Some(&self.master)
            && self.locked(old)?.1 == tip
        {
            up.say(format!("{branch} has \"{subject}\" on {MASTER}"));
            return Ok(());
        }
        let tree = self.relocked(&self.master, input, tip)?;
        if dry_run {
            up.say(format!("would push \"{subject}\" to {branch}"));
            return Ok(());
        }
        if let Some(MirrorWait { timeout, interval }) = wait {
            let url = github::git_url(FORGE_OWNER, up.repo);
            step::await_commit(&url, MASTER, tip, *timeout, *interval, |m| up.say(m)).map_err(
                |why| {
                    anyhow!(
                        "{url} {MASTER} does not have {} after {}s ({why}); nothing was pushed",
                        short(tip),
                        timeout.as_secs()
                    )
                },
            )?;
        }
        // Without an identity git fails rather than makes one up.
        let commit = self.git(&[
            "-c",
            "user.useConfigOnly=true",
            "commit-tree",
            "-p",
            &self.master,
            "-m",
            &subject,
            &tree,
        ])?;
        let lease = self.branch.as_deref().unwrap_or_default();
        git_with_env(
            self.tmp.path(),
            &self.auth,
            &[
                "push",
                "--quiet",
                &format!("--force-with-lease=refs/heads/{branch}:{lease}"),
                &self.url,
                &format!("{commit}:refs/heads/{branch}"),
            ],
        )?;
        up.say(format!("pushed \"{subject}\" to {branch}"));
        Ok(())
    }
}

/// `swl ci update-common` and `swl ci update-zwanenzang`, for `repo`, else
/// the one that CI runs in.
pub fn update(
    upstream: &Upstream,
    repo: Option<String>,
    wait: Option<&MirrorWait>,
    dry_run: bool,
    config: &Config,
) -> Result<ExitCode> {
    let repo = match repo {
        Some(r) => r,
        None => env::var("GITHUB_REPOSITORY").context("no GITHUB_REPOSITORY; name the repo")?,
    };
    let repo = repo.rsplit('/').next().unwrap_or(&repo);
    ensure!(has_token(), "no {TOKEN_ENV}");
    let reader = ForgeReader::from_token_env()?;
    let writer = FjWriter::from_token_env()?;

    let Upstream { branch, .. } = upstream;
    let consumer = Consumer::fetch(repo, upstream, config)?;
    let tip = consumer.tip.as_str();

    if let Some(head) = &consumer.branch {
        let range = format!("{}..{head}", consumer.master);
        let commits = consumer.git(&["rev-list", &range])?;
        for commit in commits.lines() {
            if commits.lines().count() > 1 || !consumer.is_ours(commit)? {
                style::tell(
                    upstream.command,
                    Tone::Warn,
                    format!(
                        "warning: {branch} has commits that are not this command's; leaving it \
                         and its MR as they are"
                    ),
                );
                return Ok(ExitCode::SUCCESS);
            }
        }
    }

    let (input, locked) = consumer.locked(&consumer.master)?;
    let open = reader.open_pr_from(repo, MASTER, branch)?;
    if consumer.contains(&locked, tip) {
        upstream.say(format!("{MASTER} locks {}'s {}", upstream.repo, short(tip)));
        if let Some(p) = open {
            let mr = MrRef::new(repo, p.number).mention();
            if dry_run {
                upstream.say(format!("would close {mr}"));
            } else if let CloseOutcome::Refused(why) = writer.close_pr(repo, p.number)? {
                bail!("could not close {mr}: {why}");
            } else {
                upstream.say(format!("closed {mr}"));
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    ensure!(
        consumer.contains(tip, &locked),
        "{MASTER} locks {}, which is not in {}'s {MASTER}",
        short(&locked),
        upstream.repo
    );
    consumer.push(&input, wait, dry_run)?;
    let mention = |n| MrRef::new(repo, n).mention();
    match open {
        Some(p) => upstream.say(format!("{} is open", mention(p.number))),
        None if dry_run => upstream.say(format!("would open an MR of {branch}")),
        None => {
            let p = writer.create_pr(repo, MASTER, branch, &upstream.title(), &upstream.body())?;
            upstream.say(format!("opened {}", mention(p.number)));
        }
    }
    Ok(ExitCode::SUCCESS)
}
