//! A consumer's MR from a branch that swl owns ([`ConsumerMrs::owned_mr`]),
//! as the experiment commands open them: an experiment's start or
//! abandonment, a machine's opt-in or opt-out. One commit on the
//! consumer's base, built in a scratch worktree of it; the branch updated
//! with a lease while it has nothing but that commit. The owner merges it.

use anyhow::{Result, bail};

use crate::{
    config::Config,
    consumers::{Consumer, consumer_of, consumers},
    forge::{ForgeWriter, PrReader},
    git::{Scratch, git, git_ok, is_ancestor, rev_parse, short},
    mr_ref::MrRef,
    nix::Nix,
    report::Report,
    status::Waits,
    step::{Options, Rejection, Step, Steps, push_rejection, stop},
    style::Tone,
    ws_add::Fetcher,
};

/// The consumer's base branch moved on the forge since the step read it: the
/// step starts over rather than push a commit on the old one.
#[derive(Debug)]
struct BaseMoved {
    /// The branch's head on the forge now; empty when it is gone.
    now: String,
    /// The write it was found before.
    before: String,
}

impl std::fmt::Display for BaseMoved {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let now = if self.now.is_empty() {
            "nothing"
        } else {
            short(&self.now)
        };
        write!(f, "moved to {now} (found before {})", self.before)
    }
}

impl std::error::Error for BaseMoved {}

/// How often one run starts a consumer's step over when its base moved
/// ([`BaseMoved`]) before it stops, for a rerun.
const BASE_RESTARTS: usize = 3;

/// What [`ConsumerMrs::owned_mr`] opens.
pub(crate) struct OwnedMr<'s> {
    /// The branch, e.g. `swl-experiment-opt-in-common-next`.
    pub(crate) branch: String,
    /// The subject (and MR title) of its commit starts so.
    pub(crate) prefix: &'static str,
    /// Its commit, for a branch with others: `swl's opt-in`.
    pub(crate) own: &'static str,
    /// The MR, for the plans: `opt-in MR`.
    pub(crate) kind: &'static str,
    pub(crate) title: String,
    pub(crate) body: String,
    /// What the commit does, for the push: `push swan-lake's opt-in …`.
    pub(crate) push: String,
    /// Whether the commit at a tip of the branch (one commit, titled
    /// [`OwnedMr::title`], on the base) has what the MR is to have.
    pub(crate) current: &'s dyn Fn(&str) -> Result<bool>,
    /// Builds the commit in a scratch worktree of the base: the new HEAD,
    /// or the stop of a commit that cannot be built so.
    pub(crate) build: &'s dyn Fn(&Scratch) -> Result<Result<String, Step>>,
}

/// The consumers' MRs of one run of an experiment command.
pub(crate) struct ConsumerMrs<'a> {
    pub(super) config: &'a Config,
    pub(super) reader: &'a dyn PrReader,
    pub(super) writer: &'a dyn ForgeWriter,
    pub(crate) steps: Steps<'a>,
    nix: std::cell::OnceCell<Nix>,
}

impl<'a> ConsumerMrs<'a> {
    pub(crate) fn new(
        cmd: &'static str,
        config: &'a Config,
        reader: &'a dyn PrReader,
        writer: &'a dyn ForgeWriter,
        opts: &'a Options,
    ) -> Self {
        Self {
            config,
            reader,
            writer,
            steps: Steps::new(cmd, opts),
            nix: std::cell::OnceCell::new(),
        }
    }

    /// The consumers ([`consumers`]), each fetched.
    pub(crate) fn consumers(&self) -> Result<Vec<Consumer>> {
        consumers(self.config, &Fetcher::new(true))
    }

    pub(super) fn nix(&self) -> Result<&Nix> {
        if self.nix.get().is_none() {
            let _ = self.nix.set(Nix::find()?);
        }
        Ok(self.nix.get().expect("set above"))
    }

    pub(super) fn report(&self) -> &Report {
        &self.steps.report
    }

    /// `pass` on the consumer `first`, started over on its base read again
    /// when it moved before a write ([`BaseMoved`]), up to
    /// [`BASE_RESTARTS`] times; then it waits for nobody.
    pub(super) fn restarting(
        &self,
        first: &Consumer,
        pass_on: &dyn Fn(&Consumer) -> Result<Step>,
    ) -> Result<Step> {
        let mut reread: Option<Consumer> = None;
        for pass in 0..=BASE_RESTARTS {
            let c = reread.as_ref().unwrap_or(first);
            let moved = match pass_on(c) {
                Err(e) => e.downcast::<BaseMoved>()?,
                done => return done,
            };
            let (name, base) = (&c.name, format!("{}/{}", c.remote, c.branch));
            let moved = format!("{name}: {base} at {} {moved}", short(&c.head));
            if pass == BASE_RESTARTS {
                return stop(
                    Waits::Nobody,
                    format!(
                        "{moved}, {} times in this run; rerun {}",
                        pass + 1,
                        self.steps.rerun()
                    ),
                );
            }
            self.report()
                .step(format!("{moved}: starting {name} over on it"));
            match self.reread(c)? {
                Some(next) => reread = Some(next),
                None => {
                    self.report().end(
                        Tone::Plain,
                        format!("{name}: {base} does not lock common now"),
                    );
                    return Ok(Step::Done);
                }
            }
        }
        unreachable!("the last pass returns")
    }

    /// The consumer `c` read again: its base branch fetched.
    fn reread(&self, c: &Consumer) -> Result<Option<Consumer>> {
        let (remote, branch) = (&c.remote, &c.branch);
        let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote}/{branch}");
        git(&c.source, &["fetch", "--quiet", remote, &refspec])?;
        consumer_of(
            self.config,
            &c.name,
            self.config.repo(&c.name)?,
            remote.clone(),
        )
    }

    /// A [`BaseMoved`] error when the consumer's base branch on the forge,
    /// asked by `ls-remote`, is not at the head read; `before` names the
    /// write that then is not done.
    fn base_unmoved(&self, c: &Consumer, before: impl Into<String>) -> Result<()> {
        let refname = format!("refs/heads/{}", c.branch);
        let at = git(&c.source, &["ls-remote", &c.remote, &refname])?;
        let now = at.split_whitespace().next().unwrap_or("");
        tracing::debug!(consumer = %c.name, read = %c.head, %now, "the base before a write");
        if now == c.head {
            return Ok(());
        }
        Err(BaseMoved {
            now: now.to_string(),
            before: before.into(),
        }
        .into())
    }

    /// `mr` of the consumer `c` as its base is read: its branch built and
    /// pushed unless it is current, its MR opened (or retitled), for the
    /// owner to merge. A `BaseMoved` error when the base moved before a write.
    pub(crate) fn owned_mr(&self, c: &Consumer, mr: &OwnedMr) -> Result<Step> {
        let cmd = self.steps.rerun();
        let name = &c.name;
        let branch = &mr.branch;
        let remote_tip = git(
            &c.source,
            &["ls-remote", &c.remote, &format!("refs/heads/{branch}")],
        )?;
        let tip = remote_tip.split_whitespace().next().map(str::to_string);
        let mut up_to_date = false;
        if let Some(tip) = &tip {
            if rev_parse(&c.source, tip).is_none() {
                let refspec = format!("refs/heads/{branch}");
                git(&c.source, &["fetch", "--quiet", &c.remote, &refspec])?;
            }
            if !is_ancestor(&c.source, tip, &c.head) {
                let commits = git(&c.source, &["rev-list", &format!("{}..{tip}", c.head)])?;
                let subject = git(&c.source, &["log", "-1", "--format=%s", tip])?;
                let parent = format!("{tip}^");
                if commits.lines().count() != 1
                    || !subject.starts_with(mr.prefix)
                    || !is_ancestor(&c.source, &parent, &c.head)
                {
                    return stop(
                        Waits::Anyone,
                        format!(
                            "{name}: {branch} at {} has commits other than {}; {} updates that \
                             branch only while it has nothing but its own commit: delete it on \
                             the forge, then rerun {cmd}",
                            short(tip),
                            mr.own,
                            self.steps.cmd
                        ),
                    );
                }
                up_to_date = subject == mr.title
                    && git_ok(&c.source, &["rev-parse", &parent]).as_deref()
                        == Some(c.head.as_str())
                    && (mr.current)(tip)?;
            }
        }
        let mut open = self.reader.open_pr_from(name, &c.branch, branch)?;
        tracing::debug!(%branch, ?tip, up_to_date, mr = ?open.as_ref().map(|m| m.number), "a branch of swl's");
        let mut head = tip.clone().unwrap_or_default();
        // Kept until the forge has the pushed head, for await_pull_head.
        let mut _scratch = None;
        if !up_to_date {
            let what = format!(
                "{} as {}'s {branch}{}",
                mr.push,
                c.remote,
                match &tip {
                    Some(t) => format!(" (replacing {})", short(t)),
                    None => String::new(),
                }
            );
            if !self
                .steps
                .act(&format!("push {name} {branch} on {}", c.head), &what)?
            {
                return Ok(Step::Planned(format!(
                    "{} the {} of {name}",
                    if open.is_some() { "update" } else { "open" },
                    mr.kind
                )));
            }
            let scratch = Scratch::new(&c.source, name, &c.head)?;
            head = match (mr.build)(&scratch)? {
                Ok(head) => head,
                Err(step) => return Ok(step),
            };
            self.base_unmoved(c, format!("pushing its {}", mr.kind))?;
            let lease = format!(
                "--force-with-lease=refs/heads/{branch}:{}",
                tip.as_deref().unwrap_or("")
            );
            let refspec = format!("HEAD:refs/heads/{branch}");
            if let Err(e) = git(
                &scratch.dir,
                &["push", "--quiet", &lease, &c.remote, &refspec],
            ) {
                return match push_rejection(&format!("{e:#}")) {
                    None => Err(e.context(format!("pushing {name}'s {branch}"))),
                    Some(Rejection::Moved) => stop(
                        Waits::Nobody,
                        format!("{name}: {branch} moved since it was read; rerun {cmd}"),
                    ),
                    Some(Rejection::Refused(reason)) => stop(
                        Waits::Owner,
                        format!("{name}: the push to {branch} was refused: {reason}"),
                    ),
                };
            }
            self.report().outcome(
                Tone::Good,
                format!("{name}: pushed {} to {branch}: {}", short(&head), mr.title),
            );
            if let Some(info) = &open {
                let mr = MrRef::new(name, info.number);
                self.report().introduce(&mr);
                let which = mr.link();
                match self
                    .steps
                    .await_pull_head(&scratch.dir, &c.remote, &which, info.number)?
                {
                    Step::Done => {}
                    step => return Ok(step),
                }
            }
            _scratch = Some(scratch);
        }
        let info = match open.take() {
            Some(info) => match self.reader.pr(name, info.number)? {
                Some(fresh) => fresh,
                None => bail!(
                    "{}: the forge does not show it any more",
                    MrRef::new(name, info.number).mention()
                ),
            },
            None => {
                self.base_unmoved(c, format!("opening its {}", mr.kind))?;
                let what = format!("open the {} {:?} of {name}", mr.kind, mr.title);
                if !self
                    .steps
                    .act(&format!("open {name} {branch} on {}", c.head), &what)?
                {
                    return Ok(Step::Planned(format!(
                        "the owner merges the {} of {name}",
                        mr.kind
                    )));
                }
                self.writer
                    .create_pr(name, &c.branch, branch, &mr.title, &mr.body)?
            }
        };
        let which = MrRef::new(name, info.number);
        self.report().introduce(&which);
        let which = which.link();
        if info.head_sha != head {
            return stop(
                Waits::Nobody,
                format!(
                    "{which}: the forge has its head at {}, not {} yet; rerun {cmd}",
                    short(&info.head_sha),
                    short(&head)
                ),
            );
        }
        if info.title != mr.title
            && self.steps.act(
                &format!("title {which}"),
                &format!("retitle {which} {:?} and update its description", mr.title),
            )?
        {
            self.writer.set_title(name, info.number, &mr.title)?;
            self.writer.set_body(name, info.number, &mr.body)?;
        }
        stop(
            Waits::Owner,
            format!("merge {which} on the forge once its CI is green, then rerun {cmd}"),
        )
    }
}
