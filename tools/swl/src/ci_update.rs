//! The "update common" MRs. `swl ci start-updates`, on common's master,
//! starts [`WORKFLOW`] in the consumers; that runs `swl ci update-common`,
//! which keeps one MR of its consumer that moves `common` to the tip of
//! common's master.
//!
//! The log of `start-updates` is public and the consumers are not: it names
//! repos, and errors go to `SWL_LOG=debug`.

use std::{env, fs, path::Path, process::ExitCode};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    check::lock_at,
    common_input::{self, Common},
    common_repo::{CommonRepo, forge_url, lock_entry},
    config::Config,
    consumers::COMMON_REPO,
    forge::{
        CloseOutcome, FjWriter, ForgeReader, ForgeWriter, PrReader, TOKEN_ENV, git_token_env,
        has_token,
    },
    git::{NO_REPO_DIR, git, git_ok, git_with_env, is_ancestor, short},
    mr_ref::MrRef,
    style::{self, Tone},
    tempdir::TempDir,
};

/// The consumers' workflow that runs `swl ci update-common`.
pub const WORKFLOW: &str = "update-common.yaml";
/// The branch of the MR, the only one that is ever force-pushed.
const BRANCH: &str = "update-common";
const MASTER: &str = "master";
const TITLE: &str = "flake.lock: update common";
const BODY: &str = "\
Moves `common` to the newest commit of swan-lake-common's `master`. A red check means that this \
repo does not work with it yet.

Each push to that `master` replaces the commit here. Once the branch has any other commit, such \
as a fix, it is left alone.

Opened by swl.
";

const START: &str = "swl ci start-updates";
const UPDATE: &str = "swl ci update-common";

/// `swl ci start-updates`. A consumer without the workflow is a warning, any
/// other failure also makes the exit status 1.
pub fn start(consumers: &[String]) -> Result<ExitCode> {
    if let Some(repo) = consumers.iter().find(|r| r.contains(['/', '#'])) {
        bail!("{repo:?} is not a repo's name");
    }
    let writer = match has_token() {
        true => FjWriter::from_token_env()?,
        false => FjWriter::from_env()?,
    };
    let mut complete = true;
    for repo in consumers {
        match writer.dispatch(repo, WORKFLOW, MASTER) {
            Ok(true) => style::say(START, Tone::Plain, format!("{repo}: started {WORKFLOW}")),
            Ok(false) => style::tell(
                START,
                Tone::Warn,
                format!("warning: {repo}: has no {WORKFLOW}"),
            ),
            Err(e) => {
                tracing::debug!(repo, error = %format!("{e:#}"), "{START}");
                style::tell(
                    START,
                    Tone::Warn,
                    format!("warning: {repo}: could not start {WORKFLOW}"),
                );
                complete = false;
            }
        }
    }
    Ok(ExitCode::from(u8::from(!complete)))
}

/// The consumer, in a scratch repository with its `master` and [`BRANCH`].
struct Consumer<'a> {
    config: &'a Config,
    tmp: TempDir,
    url: String,
    /// What gives git the token.
    auth: Vec<(String, String)>,
    master: String,
    branch: Option<String>,
}

fn subject(input: &str, rev: &str) -> String {
    format!("flake.lock: {input} at {}", short(rev))
}

impl<'a> Consumer<'a> {
    fn fetch(repo: &str, config: &'a Config) -> Result<Self> {
        let tmp = TempDir::new("swl-update-common")?;
        let auth = git_token_env()?;
        let url = forge_url(repo);
        let (master, branch) = (
            format!("refs/heads/{MASTER}"),
            format!("refs/heads/{BRANCH}"),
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
        let at = |r: &str| git_ok(tmp.path(), &["rev-parse", "--verify", "--quiet", r]);
        Ok(Self {
            master: at(&master).with_context(|| format!("{repo} has no {MASTER}"))?,
            branch: at(&branch),
            config,
            url,
            auth,
            tmp,
        })
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        git(self.tmp.path(), args)
    }

    /// The common that `commit` locks, declared at common's master.
    fn locked(&self, commit: &str) -> Result<Common> {
        lock_at(self.tmp.path(), commit)?
            .and_then(|l| common_input::common(self.config, &l))
            .with_context(|| format!("flake.lock has no input of {COMMON_REPO} at its master"))
    }

    /// The tree of `base` with its `input` locked at `rev`.
    fn relocked(&self, base: &str, input: &str, rev: &str, common: &CommonRepo) -> Result<String> {
        let lock = self.tmp.path().join("swl-flake.lock");
        fs::write(&lock, self.git(&["show", &format!("{base}:flake.lock")])?)?;
        lock_entry(
            &["write", "--input", input, "--rev", rev],
            &lock,
            common.dir(),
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
    fn is_ours(&self, commit: &str, common: &CommonRepo) -> Result<bool> {
        let log = self.git(&["log", "-1", "--format=%P%n%T%n%B", commit])?;
        let mut lines = log.splitn(3, '\n');
        let (Some(parent), Some(tree), Some(message)) = (lines.next(), lines.next(), lines.next())
        else {
            return Ok(false);
        };
        let Ok(Common { input, rev }) = self.locked(commit) else {
            return Ok(false);
        };
        if parent.contains(' ') || message.trim_end() != subject(&input, &rev) {
            return Ok(false);
        }
        // An error is an entry that lock-entry refuses.
        Ok(self
            .relocked(parent, &input, &rev, common)
            .is_ok_and(|t| t == tree))
    }

    /// Pushes a commit on `master` that locks `input` at `tip` as the
    /// branch, unless that is what the branch has.
    fn push(&self, input: &str, tip: &str, common: &CommonRepo, dry_run: bool) -> Result<()> {
        let subject = subject(input, tip);
        if let Some(old) = &self.branch
            && self.git(&["rev-parse", &format!("{old}~")]).ok().as_ref() == Some(&self.master)
            && self.locked(old)?.rev == tip
        {
            say(format!("{BRANCH} has \"{subject}\" on {MASTER}"));
            return Ok(());
        }
        let tree = self.relocked(&self.master, input, tip, common)?;
        if dry_run {
            say(format!("would push \"{subject}\" to {BRANCH}"));
            return Ok(());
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
                &format!("--force-with-lease=refs/heads/{BRANCH}:{lease}"),
                &self.url,
                &format!("{commit}:refs/heads/{BRANCH}"),
            ],
        )?;
        say(format!("pushed \"{subject}\" to {BRANCH}"));
        Ok(())
    }
}

fn say(what: String) {
    style::say(UPDATE, Tone::Plain, what);
}

/// `swl ci update-common`, for `repo`, else the one that CI runs in.
pub fn update(repo: Option<String>, dry_run: bool, config: &Config) -> Result<ExitCode> {
    let repo = match repo {
        Some(r) => r,
        None => env::var("GITHUB_REPOSITORY").context("no GITHUB_REPOSITORY; name the repo")?,
    };
    let repo = repo.rsplit('/').next().unwrap_or(&repo);
    ensure!(has_token(), "no {TOKEN_ENV}");
    let reader = ForgeReader::from_token_env()?;
    let writer = FjWriter::from_token_env()?;

    // The branch before common's master: what the branch locks is then no
    // newer than the tip.
    let consumer = Consumer::fetch(repo, config)?;
    let common = CommonRepo::scratch()?;
    let tip = common.master()?;

    if let Some(branch) = &consumer.branch {
        let range = format!("{}..{branch}", consumer.master);
        let commits = consumer.git(&["rev-list", &range])?;
        for commit in commits.lines() {
            if commits.lines().count() > 1 || !consumer.is_ours(commit, &common)? {
                style::tell(
                    UPDATE,
                    Tone::Warn,
                    format!(
                        "warning: {BRANCH} has commits that are not this command's; leaving it \
                         and its MR as they are"
                    ),
                );
                return Ok(ExitCode::SUCCESS);
            }
        }
    }

    let locked = consumer.locked(&consumer.master)?;
    let open = reader.open_pr_from(repo, MASTER, BRANCH)?;
    if is_ancestor(common.dir(), &tip, &locked.rev) {
        say(format!("{MASTER} locks {COMMON_REPO}'s {}", short(&tip)));
        if let Some(p) = open {
            let mr = MrRef::new(repo, p.number).mention();
            if dry_run {
                say(format!("would close {mr}"));
            } else if let CloseOutcome::Refused(why) = writer.close_pr(repo, p.number)? {
                bail!("could not close {mr}: {why}");
            } else {
                say(format!("closed {mr}"));
            }
        }
        return Ok(ExitCode::SUCCESS);
    }
    ensure!(
        common.contains(&tip, &locked.rev),
        "{MASTER} locks {}, which is not in {COMMON_REPO}'s {MASTER}",
        short(&locked.rev)
    );
    consumer.push(&locked.input, &tip, &common, dry_run)?;
    match open {
        Some(p) => say(format!("{} is open", MrRef::new(repo, p.number).mention())),
        None if dry_run => say(format!("would open an MR of {BRANCH}")),
        None => {
            let p = writer.create_pr(repo, MASTER, BRANCH, TITLE, BODY)?;
            say(format!("opened {}", MrRef::new(repo, p.number).mention()));
        }
    }
    Ok(ExitCode::SUCCESS)
}
