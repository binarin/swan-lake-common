//! The MRs that keep an input at the tip of a branch of its repo: a consumer's
//! "update common" and common's "update zwanenzang", at `master`, and a
//! consumer's "update common-next" for each experiment that it runs. `swl ci
//! start-updates`, in the CI of the upstream repo, starts the
//! [`Upstream::workflow`] of the repos that lock it; that runs `swl ci
//! update-common` or `swl ci update-zwanenzang`, which keeps the MRs there.
//!
//! The log of `start-updates` is public and the consumers are not: it names
//! repos, and errors go to `SWL_LOG=debug`.

use std::{collections::BTreeMap, env, fs, path::Path, process::ExitCode, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::{
    check::lock_at,
    common_input::{self, Common},
    common_repo::{forge_url, lock_entry},
    config::Config,
    consumers::{COMMON_REPO, ZWANENZANG_REPO, locked_branch},
    forge::{
        CloseOutcome, FORGE_OWNER, FjWriter, ForgeReader, ForgeWriter, PrReader, TOKEN_ENV,
        git_token_env, has_token,
    },
    git::{NO_REPO_DIR, git, git_ok, git_with_env, is_ancestor, short, valid_branch},
    github,
    mr_ref::MrRef,
    pin_policy::is_next_name,
    step,
    style::{self, Tone},
    tempdir::TempDir,
};

const MASTER: &str = "master";
const START: &str = "swl ci start-updates";

/// A branch of a repo that an input of others is kept at.
pub struct Upstream<'a> {
    repo: &'static str,
    tracks: &'a str,
    /// What the title calls it; an experiment's is the input's name.
    name: &'a str,
    /// The command that refreshes the MR.
    command: &'static str,
    /// The workflow that runs it, in the repos that lock this one.
    workflow: &'static str,
    /// The branch of the MR, the only one that is ever force-pushed.
    branch: &'a str,
}

pub const COMMON: Upstream = Upstream {
    repo: COMMON_REPO,
    tracks: MASTER,
    name: "common",
    command: "swl ci update-common",
    workflow: "update-common.yaml",
    branch: "update-common",
};

pub const ZWANENZANG: Upstream = Upstream {
    repo: ZWANENZANG_REPO,
    tracks: MASTER,
    name: "zwanenzang",
    command: "swl ci update-zwanenzang",
    workflow: "update-zwanenzang.yaml",
    branch: "update-zwanenzang",
};

/// The branch of the MR that moves an experiment's input: this, then the
/// input.
const BRANCH_PREFIX: &str = "update-";

impl Upstream<'_> {
    /// The one that `repo` locks.
    fn of(repo: &str) -> &'static Upstream<'static> {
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
Moves `{}` to the newest commit of {}'s `{}`. A red check means that this repo does not work \
with it yet.

Each push there replaces the commit here. Once this branch has any other commit, such as a fix, it \
is left alone.

Opened by swl.
",
            self.name, self.repo, self.tracks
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

const UPSTREAM_TIP: &str = "refs/upstream/tip";

/// The repo that locks `upstream`, in a scratch repository with its `master`
/// and the MR's branch, and with the branch of `upstream`.
struct Consumer<'a> {
    repo: &'a str,
    config: &'a Config,
    upstream: &'a Upstream<'a>,
    reader: ForgeReader,
    writer: FjWriter,
    tmp: TempDir,
    url: String,
    /// What gives git the token.
    auth: Vec<(String, String)>,
    master: String,
    branch: Option<String>,
    /// The head of the upstream's branch.
    tip: String,
}

/// The tree of `base` with the file `lock` as its `flake.lock`, in the bare
/// repository `repo`.
pub(crate) fn tree_with_lock(repo: &Path, base: &str, lock: &Path) -> Result<String> {
    let blob = git(
        repo,
        &["hash-object", "-w", "--no-filters", &lock.to_string_lossy()],
    )?;
    git(repo, &["read-tree", base])?;
    let entry = format!("100644,{blob},flake.lock");
    git(repo, &["update-index", "--add", "--cacheinfo", &entry])?;
    git(repo, &["write-tree"])
}

fn subject(input: &str, rev: &str) -> String {
    format!("flake.lock: {input} at {}", short(rev))
}

impl<'a> Consumer<'a> {
    fn fetch(repo: &'a str, upstream: &'a Upstream<'a>, config: &'a Config) -> Result<Self> {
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
        let refspec = format!("+refs/heads/{}:{UPSTREAM_TIP}", upstream.tracks);
        git(
            tmp.path(),
            &["fetch", "--quiet", "--no-tags", &of, &refspec],
        )?;
        let at = |r: &str| git_ok(tmp.path(), &["rev-parse", "--verify", "--quiet", r]);
        Ok(Self {
            master: at(&master).with_context(|| format!("{repo} has no {MASTER}"))?,
            branch: at(&branch),
            tip: at(UPSTREAM_TIP)
                .with_context(|| format!("{} has no {}", upstream.repo, upstream.tracks))?,
            reader: ForgeReader::from_token_env()?,
            writer: FjWriter::from_token_env()?,
            repo,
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
        let Upstream {
            repo, name, tracks, ..
        } = self.upstream;
        let lock = lock_at(self.tmp.path(), commit)?.context("no flake.lock")?;
        match *repo {
            ZWANENZANG_REPO => common_input::zwanenzang(self.config, &lock)?,
            _ if is_next_name(name) => common_input::running(self.config, &lock)
                .into_iter()
                .find(|(input, _)| input == name),
            _ => common_input::common(self.config, &lock).map(|Common { input, rev }| (input, rev)),
        }
        .with_context(|| format!("flake.lock has no input of {repo} at its {tracks}"))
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
        tree_with_lock(self.tmp.path(), base, &lock)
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
            step::await_commit(&url, up.tracks, tip, *timeout, *interval, |m| up.say(m)).map_err(
                |why| {
                    anyhow!(
                        "{url} {} does not have {} after {}s ({why}); nothing was pushed",
                        up.tracks,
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

    fn close(&self, number: u64, dry_run: bool) -> Result<()> {
        let mr = MrRef::new(self.repo, number).mention();
        if dry_run {
            self.upstream.say(format!("would close {mr}"));
            return Ok(());
        }
        if let CloseOutcome::Refused(why) = self.writer.close_pr(self.repo, number)? {
            bail!("could not close {mr}: {why}");
        }
        self.upstream.say(format!("closed {mr}"));
        Ok(())
    }

    /// Makes the MR what it should be now.
    fn refresh(&self, wait: Option<&MirrorWait>, dry_run: bool) -> Result<()> {
        let up = self.upstream;
        let (branch, tip) = (up.branch, self.tip.as_str());
        if let Some(head) = &self.branch {
            let commits = self.git(&["rev-list", &format!("{}..{head}", self.master)])?;
            for commit in commits.lines() {
                if commits.lines().count() > 1 || !self.is_ours(commit)? {
                    style::tell(
                        up.command,
                        Tone::Warn,
                        format!(
                            "warning: {branch} has commits that are not this command's; leaving \
                             it and its MR as they are"
                        ),
                    );
                    return Ok(());
                }
            }
        }

        let (input, locked) = self.locked(&self.master)?;
        let open = self.reader.open_pr_from(self.repo, MASTER, branch)?;
        if self.contains(&locked, tip) {
            up.say(format!("{MASTER} locks {}'s {}", up.repo, short(tip)));
            return open.map_or(Ok(()), |p| self.close(p.number, dry_run));
        }
        ensure!(
            self.contains(tip, &locked),
            "{MASTER} locks {}, which is not in {}'s {}",
            short(&locked),
            up.repo,
            up.tracks
        );
        self.push(&input, wait, dry_run)?;
        let mention = |n| MrRef::new(self.repo, n).mention();
        match open {
            Some(p) => up.say(format!("{} is open", mention(p.number))),
            None if dry_run => up.say(format!("would open an MR of {branch}")),
            None => {
                let p =
                    self.writer
                        .create_pr(self.repo, MASTER, branch, &up.title(), &up.body())?;
                up.say(format!("opened {}", mention(p.number)));
            }
        }
        Ok(())
    }

    /// The branches of `url` that match `pattern`, and their heads.
    fn heads(&self, url: &str, pattern: &str) -> Result<BTreeMap<String, String>> {
        let refs = git_with_env(
            self.tmp.path(),
            &self.auth,
            &["ls-remote", url, &format!("refs/heads/{pattern}")],
        )?;
        Ok(refs
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .filter_map(|(sha, r)| Some((r.strip_prefix("refs/heads/")?.into(), sha.into())))
            .collect())
    }

    /// The experiments that `master` runs: each input with its branch of
    /// common. One whose branch is gone has landed or was abandoned.
    fn experiments(&self) -> Result<Vec<(String, String)>> {
        let lock = lock_at(self.tmp.path(), &self.master)?.context("no flake.lock")?;
        let mut running = Vec::new();
        for (input, _) in common_input::running(self.config, &lock) {
            let Some(tracks) = locked_branch(self.config, &lock, &input) else {
                continue;
            };
            ensure!(
                valid_branch(&tracks),
                "{input}: {tracks:?} is not a branch name"
            );
            if self
                .heads(&forge_url(COMMON_REPO), &tracks)?
                .contains_key(&tracks)
            {
                running.push((input, tracks));
            } else {
                self.upstream
                    .say(format!("{input}: {COMMON_REPO} has no {tracks} any more"));
            }
        }
        Ok(running)
    }

    /// Closes the MRs of the experiments that are not `running`. Deletes the
    /// branches too: a later experiment in the same slot would take an old
    /// commit there for somebody's fix.
    fn end_experiments(&self, running: &[(String, String)], dry_run: bool) -> Result<()> {
        for (branch, head) in self.heads(&self.url, &format!("{BRANCH_PREFIX}*"))? {
            let ended = branch
                .strip_prefix(BRANCH_PREFIX)
                .is_some_and(|i| is_next_name(i) && running.iter().all(|(r, _)| r != i));
            if !ended {
                continue;
            }
            if let Some(p) = self.reader.open_pr_from(self.repo, MASTER, &branch)? {
                self.close(p.number, dry_run)?;
            }
            if dry_run {
                self.upstream.say(format!("would delete {branch}"));
                continue;
            }
            git_with_env(
                self.tmp.path(),
                &self.auth,
                &[
                    "push",
                    "--quiet",
                    &format!("--force-with-lease=refs/heads/{branch}:{head}"),
                    &self.url,
                    &format!(":refs/heads/{branch}"),
                ],
            )?;
            self.upstream.say(format!("deleted {branch}"));
        }
        Ok(())
    }
}

/// The name of `repo`, else of the one that CI runs in.
fn repo_name(repo: Option<String>) -> Result<String> {
    ensure!(has_token(), "no {TOKEN_ENV}");
    let repo = match repo {
        Some(r) => r,
        None => env::var("GITHUB_REPOSITORY").context("no GITHUB_REPOSITORY; name the repo")?,
    };
    Ok(repo.rsplit('/').next().unwrap_or(&repo).to_string())
}

/// `swl ci update-zwanenzang`.
pub fn update_zwanenzang(wait: &MirrorWait, dry_run: bool, config: &Config) -> Result<ExitCode> {
    let repo = repo_name(Some(COMMON_REPO.to_string()))?;
    Consumer::fetch(&repo, &ZWANENZANG, config)?.refresh(Some(wait), dry_run)?;
    Ok(ExitCode::SUCCESS)
}

/// `swl ci update-common`: common first, then each running experiment, whose
/// commit `swl check` reads from GitHub's mirror. Each is done whatever
/// becomes of the others.
pub fn update_common(
    repo: Option<String>,
    wait: &MirrorWait,
    dry_run: bool,
    config: &Config,
) -> Result<ExitCode> {
    let repo = repo_name(repo)?;
    let common = Consumer::fetch(&repo, &COMMON, config)?;
    let mut results = vec![common.refresh(None, dry_run)];
    match common.experiments() {
        Err(e) => results.push(Err(e)),
        Ok(running) => {
            results.push(common.end_experiments(&running, dry_run));
            results.extend(running.iter().map(|(input, tracks)| {
                let branch = format!("{BRANCH_PREFIX}{input}");
                let next = Upstream {
                    tracks,
                    name: input,
                    branch: &branch,
                    ..COMMON
                };
                Consumer::fetch(&repo, &next, config)?
                    .refresh(Some(wait), dry_run)
                    .with_context(|| input.clone())
            }));
        }
    }
    let mut code = ExitCode::SUCCESS;
    for e in results.into_iter().filter_map(Result::err) {
        style::tell(COMMON.command, Tone::Error, format!("{e:#}"));
        code = ExitCode::from(2);
    }
    Ok(code)
}
