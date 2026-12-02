//! A consumer's MR from a branch that swl owns ([`Bumper::owned_mr`]), as
//! the experiment commands open them: an experiment's end or abandonment,
//! its start, a machine's opt-in or opt-out. One commit on the consumer's
//! base, built in a scratch worktree of it; the branch updated with a lease
//! while it has nothing but that commit; the MR opened, and merged as
//! `land` merges.

use anyhow::{Result, bail};

use super::{Bumper, Consumer, Scratch, is_ancestor, rev_parse};
use crate::{
    git::{git, git_ok, short},
    land::{Rejection, Step, push_rejection, stop},
    mr_ref::MrRef,
    status::Waits,
    style::Tone,
};

/// What [`Bumper::owned_mr`] opens.
pub(crate) struct OwnedMr<'s> {
    /// The branch, e.g. `swl-experiment-end-common-next`.
    pub(crate) branch: String,
    /// The subject (and MR title) of its commit starts so.
    pub(crate) prefix: &'static str,
    /// Its commit, for a branch with others: `swl's end of the experiment`.
    pub(crate) own: &'static str,
    /// The MR, for the plans: `end MR`.
    pub(crate) kind: &'static str,
    pub(crate) title: String,
    pub(crate) body: String,
    /// What the commit does, for the push: `push swan-lake's end of …`.
    pub(crate) push: String,
    /// Said once it merged.
    pub(crate) merged: String,
    /// Whether the commit at a tip of the branch (one commit, titled
    /// [`OwnedMr::title`], on the base) has what the MR is to have.
    pub(crate) current: &'s dyn Fn(&str) -> Result<bool>,
    /// Builds the commit in a scratch worktree of the base: the new HEAD,
    /// or the stop of a commit that cannot be built so.
    pub(crate) build: &'s dyn Fn(&Scratch) -> Result<Result<String, Step>>,
}

impl Bumper<'_> {
    /// `mr` of the consumer `c` as its base is read: its branch built and
    /// pushed unless it is current, its MR opened (or retitled) and merged.
    /// A `BaseMoved` error when the base moved before a write.
    pub(crate) fn owned_mr(&self, c: &Consumer, mr: &OwnedMr) -> Result<Step> {
        let cmd = self.lander.rerun();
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
                            self.lander.cmd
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
                .lander
                .act(&format!("push {name} {branch} on {}", c.head), &what)?
            {
                return Ok(Step::Planned(format!(
                    "{} the {} of {name} and merge it",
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
                    .lander
                    .await_pull_head(&scratch.dir, &c.remote, &which, info.number)?
                {
                    Step::Progress => {}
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
                    .lander
                    .act(&format!("open {name} {branch} on {}", c.head), &what)?
                {
                    return Ok(Step::Planned(format!("merge the {} of {name}", mr.kind)));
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
            && self.lander.act(
                &format!("title {which}"),
                &format!("retitle {which} {:?} and update its description", mr.title),
            )?
        {
            self.writer.set_title(name, info.number, &mr.title)?;
            self.writer.set_body(name, info.number, &mr.body)?;
        }
        let rebase = format!("rerun {cmd}, which rebuilds {branch} on {}", c.branch);
        match self.lander.merge(&which, name, &info, &rebase)? {
            Step::Progress => {
                self.report().end(Tone::Good, mr.merged.clone());
                Ok(Step::Done)
            }
            step => Ok(step),
        }
    }
}
