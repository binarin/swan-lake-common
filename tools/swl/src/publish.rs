//! `swl publish <consumer>`: push the workspace's changed shared checkouts
//! fast-forward only, find or open their MRs, lock the commit of common's MR
//! in the consumer, then push the consumer branch and find or open its MR,
//! which depends on common's. Rerunnable: what is already current is left
//! alone. The forge is asked and written through its REST API with fj's
//! login, never through `fj` itself.
//!
//! An MR of zwanenzang changes no lock: common's "update zwanenzang" MR
//! ([`crate::ci_update`]) moves common to it once it has merged.
//!
//! A checkout of common on a running experiment's branch, or on a branch made
//! from one ([`crate::experiment`]), is not published: an experiment's branch
//! holds only its input declarations, its `flake.lock` and merges of master;
//! fixes go to master. One with commits the experiment's branch on origin
//! lacks is refused; one without is left alone, since the consumers lock the
//! branch itself.
//!
//! A user who may not push branches (a bot's read-only account) publishes
//! through Forgejo's AGit flow: when the forge refuses the push of a
//! branch, a push to `refs/for/<base>/<branch>` opens its MR, titled and
//! described with push options. A branch with an open AGit MR (its topic
//! the branch) is pushed to that MR's pull ref, fast-forward only.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail};

use crate::{
    check::{lock_at, merge_base, swl_toml_refusal},
    ci_link::{Holder, common_mr, depend},
    common_input::{self, Common},
    common_repo::lock_entry,
    config::Config,
    consumers::{COMMON_REPO, running_experiments},
    experiment::{FIX_ON_MASTER, RunningExperiments, UnderExperiment},
    forge::{
        ForgeWriter, PrExists, PrInfo, PrReader, PrState, agit_head_branch, agit_mr_of, agit_ref,
        is_agit_of, pull_ref, push_not_allowed,
    },
    git::{base_branch, git, git_ok, is_ancestor, record_push, rev_parse, short},
    lock::Lock,
    mr_ref::MrRef,
    report::Report,
    style::Tone,
    workspace::{Checkout, Workspace},
    workspace_location::ticket_in,
    ws_add::{Fetcher, behind_warning},
};

/// A branch to bring to origin, checked before anything is pushed.
pub(crate) struct Branch {
    pub(crate) name: String,
    pub(crate) head: String,
    /// The base branch on the forge, e.g. `master`.
    pub(crate) base_branch: String,
    /// The local ref of the base, e.g. `origin/master`.
    pub(crate) base_ref: String,
    /// The ticket that the MR's title and body name.
    pub(crate) ticket: Option<String>,
    /// The branch on origin is already at `head`.
    pub(crate) pushed: bool,
    /// The branch is on origin.
    on_origin: bool,
    /// The open AGit MR of the branch, its topic the branch: pushed to by
    /// its pull ref ([`agit_of_branch`]).
    agit: Option<PrInfo>,
}

/// Brings the remote-tracking ref of an `origin/<branch>` base up to date, so
/// that the "already in the base" checks see merged work.
pub(crate) fn fetch_base(c: &Checkout, base: &str) -> Result<()> {
    if let Some(branch) = base.strip_prefix("origin/") {
        let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
        git(
            &c.dir,
            &["fetch", "--quiet", "--no-tags", "origin", &refspec],
        )?;
    }
    Ok(())
}

/// The checkout's branch, refused when its state cannot be published as is:
/// a detached HEAD, the base branch itself, tracked changes, or as
/// [`branch_at`] (publish never force-pushes).
pub(crate) fn publishable(c: &Checkout, base: &str) -> Result<Branch> {
    let dir = &c.dir;
    let Some(name) = git_ok(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]) else {
        bail!(
            "{}: HEAD is detached; check out a branch to publish",
            c.name
        );
    };
    if name == base_branch(base) {
        bail!(
            "{}: {name} is the base branch; check out a topic branch, swl publish does not push \
             the base branch",
            c.name
        );
    }
    let dirty = git(dir, &["status", "--porcelain", "--untracked-files=no"])?;
    if !dirty.is_empty() {
        bail!(
            "{}: uncommitted changes to tracked files; commit or stash them first:\n{dirty}",
            c.name
        );
    }
    branch_at(c, name, base)
}

/// The checkout's HEAD as the branch `name`, refused when origin has a
/// commit there that HEAD does not contain.
fn branch_at(c: &Checkout, name: String, base: &str) -> Result<Branch> {
    let dir = &c.dir;
    let head = git(dir, &["rev-parse", "HEAD"])?;
    let remote = git(dir, &["ls-remote", "origin", &format!("refs/heads/{name}")])?;
    let remote = remote.split_whitespace().next().map(str::to_string);
    let pushed = remote.as_deref() == Some(head.as_str());
    if let Some(r) = &remote
        && !pushed
        && git_ok(dir, &["merge-base", "--is-ancestor", r, "HEAD"]).is_none()
    {
        bail!(
            "{}: origin's {name} is at {}, which HEAD does not contain; a push would not be a \
             fast-forward (swl publish never force-pushes): fetch and rebase or merge first",
            c.name,
            crate::git::short(r)
        );
    }
    Ok(Branch {
        ticket: ticket_in(&name),
        name,
        head,
        base_branch: base_branch(base).to_string(),
        base_ref: base.to_string(),
        pushed,
        on_origin: remote.is_some(),
        agit: None,
    })
}

/// Finds the open AGit MR of a branch that is not on origin, its topic the
/// branch ([`agit_mr_of`]; of several, the user's own), for a push to its
/// pull ref. Refuses one at a head that HEAD does not contain: the push
/// would not be a fast-forward. A forge that cannot be asked is an error:
/// a push to the branch could open a second MR.
fn agit_of_branch(
    c: &Checkout,
    repo: &str,
    b: &mut Branch,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
) -> Result<()> {
    if b.on_origin {
        return Ok(());
    }
    let open = reader
        .open_prs(repo)
        .with_context(|| format!("{}: cannot list the open MRs of {repo}", c.name))?
        .unwrap_or_default();
    let Some(info) = agit_mr_of(&open, Some(&b.base_branch), &b.name, || {
        writer.login().ok().flatten()
    })
    .cloned() else {
        return Ok(());
    };
    let which = MrRef::new(repo, info.number).mention();
    let known = |sha: &str| git_ok(&c.dir, &["cat-file", "-e", &format!("{sha}^{{commit}}")]);
    if known(&info.head_sha).is_none() {
        let _ = git(
            &c.dir,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "origin",
                &pull_ref(info.number),
            ],
        );
    }
    if known(&info.head_sha).is_none() {
        bail!(
            "{}: {which}, the MR of {}, is at {}, which cannot be fetched from origin",
            c.name,
            b.name,
            short(&info.head_sha)
        );
    }
    if git_ok(
        &c.dir,
        &["merge-base", "--is-ancestor", &info.head_sha, "HEAD"],
    )
    .is_none()
    {
        bail!(
            "{}: {which}, the MR of {}, is at {}, which HEAD does not contain; a push would not \
             be a fast-forward (swl publish never force-pushes): git -C {} fetch origin {} and \
             rebase or merge onto FETCH_HEAD first",
            c.name,
            b.name,
            short(&info.head_sha),
            c.dir.display(),
            pull_ref(info.number)
        );
    }
    b.pushed = info.head_sha == b.head;
    b.agit = Some(info);
    Ok(())
}

/// Refuses a branch that is not on origin, with commits outside the base,
/// whose MR merged without them (as they were before a rebase): publishing
/// it would open a new MR for landed work. Its MR is the one with it as its
/// head branch, else the user's AGit MR with it as its topic (only the
/// user's: the forge looks a closed AGit MR up by its pusher and topic). A
/// branch with an open AGit MR ([`agit_of_branch`]) is not checked. A forge
/// that cannot be asked is a warning.
pub(crate) fn refuse_merged(
    c: &Checkout,
    repo: &str,
    b: &Branch,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
) -> Result<()> {
    if b.on_origin
        || b.agit.is_some()
        || git_ok(
            &c.dir,
            &["merge-base", "--is-ancestor", &b.head, &b.base_ref],
        )
        .is_some()
    {
        return Ok(());
    }
    let agit = || -> Result<Option<PrInfo>> {
        let Some(login) = writer.login().ok().flatten() else {
            return Ok(None);
        };
        let head = agit_head_branch(&login, &b.name);
        Ok(reader
            .pr_of_branch(repo, &b.base_branch, &head)?
            .filter(|p| is_agit_of(p, &b.name, Some(&login))))
    };
    let found = match reader.pr_of_branch(repo, &b.base_branch, &b.name) {
        Ok(None) => agit(),
        found => found,
    };
    let info = match found {
        Ok(Some(info)) => info,
        Ok(None) => return Ok(()),
        Err(e) => {
            crate::style::tell(
                "swl publish",
                crate::style::Tone::Warn,
                format!(
                    "warning: {}: cannot look up the MR of {}: {e:#}",
                    c.name, b.name
                ),
            );
            return Ok(());
        }
    };
    let PrState::Merged { merge_commit } = &info.state else {
        return Ok(());
    };
    let which = MrRef::new(repo, info.number).mention();
    if git_ok(
        &c.dir,
        &["cat-file", "-e", &format!("{merge_commit}^{{commit}}")],
    )
    .is_none()
    {
        crate::style::tell(
            "swl publish",
            crate::style::Tone::Warn,
            format!(
                "warning: {}: {which}, the MR of {}, is merged as {}, which is not known here: \
                 whether HEAD has it is unknown",
                c.name,
                b.name,
                short(merge_commit)
            ),
        );
        return Ok(());
    }
    if git_ok(
        &c.dir,
        &["merge-base", "--is-ancestor", merge_commit, "HEAD"],
    )
    .is_some()
    {
        return Ok(());
    }
    // An AGit MR's branch was never on origin.
    let gone = match info.agit {
        Some(_) => String::new(),
        None => format!(", and {} is not on origin any more", b.name),
    };
    bail!(
        "{}: {which}, the MR of {}, is merged (as {}){gone}; HEAD has commits outside {} that \
         the merge does not have (as they were before a rebase), so publishing would open a new \
         MR for landed work: remove the workspace, or put new work on a new branch",
        c.name,
        b.name,
        short(merge_commit),
        b.base_ref
    )
}

/// Refuses a branch whose open MR merges into another branch than the base
/// ([`crate::stacked`]): a second MR into the base would carry the parent's
/// commits too.
fn refuse_stacked(
    c: &Checkout,
    repo: &str,
    b: &Branch,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
) -> Result<()> {
    let login = || writer.login().ok().flatten();
    let Some(s) = crate::stacked::of_branch(reader, repo, &b.base_branch, &b.name, login)
        .with_context(|| format!("{}: cannot look up the open MRs of {}", c.name, b.name))?
    else {
        return Ok(());
    };
    let mr = s.mr();
    let parent = match s.parent {
        Some(n) => format!("{}, the MR of {}", MrRef::new(repo, n).mention(), s.onto),
        None => s.onto.clone(),
    };
    bail!(
        "{}: {}, the MR of {}, merges into {}, not {}: it is stacked onto {parent}, and swl \
         publish neither pushes stacked MRs nor opens a second MR for {}; {}, then rerun swl \
         publish",
        c.name,
        mr.mention(),
        b.name,
        s.onto,
        b.base_branch,
        b.name,
        s.next()
    )
}

/// The running experiments, read once for the run.
fn running<'a>(
    read: &'a mut Option<RunningExperiments>,
    config: &Config,
    c: &Checkout,
) -> Result<&'a RunningExperiments> {
    if read.is_none() {
        let running = running_experiments(config, &Fetcher::new(true)).with_context(|| {
            format!(
                "{}: cannot tell whether HEAD is on a running experiment's branch",
                c.name
            )
        })?;
        *read = Some(running);
    }
    Ok(read.as_ref().expect("read above"))
}

/// For a checkout of common, the running experiment whose branch it is on
/// or was made from ([`RunningExperiments::under`]), when HEAD is in that
/// branch on origin: there is nothing to publish. Refuses one with commits
/// that branch lacks, or uncommitted changes. The experiments' branches
/// are fetched first.
fn under_experiment(
    c: &Checkout,
    base: &str,
    running: &RunningExperiments,
) -> Result<Option<UnderExperiment>> {
    for (b, _) in running.iter() {
        let refspec = format!("+refs/heads/{b}:refs/remotes/origin/{b}");
        let _ = git(
            &c.dir,
            &["fetch", "--quiet", "--no-tags", "origin", &refspec],
        );
    }
    let branch = git_ok(&c.dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let Some(under) = running.under(&c.dir, branch.as_deref(), "origin", base) else {
        return Ok(None);
    };
    let dirty = !git(&c.dir, &["status", "--porcelain", "--untracked-files=no"])?.is_empty();
    if under.ahead || dirty {
        bail!(
            "{}: {}: swl publish does not publish work on an experiment; {FIX_ON_MASTER}",
            c.name,
            under.local_work(branch.as_deref(), dirty)
        );
    }
    Ok(Some(under))
}

/// Pushes the branch and finds or opens its MR ([`find_or_open`]): through
/// its open AGit MR's pull ref when it has one; through AGit
/// ([`open_agit`]) when the forge refuses the push of the branch.
#[allow(clippy::too_many_arguments)]
fn publish_branch(
    report: &Report,
    writer: &dyn ForgeWriter,
    reader: &dyn PrReader,
    repo: &str,
    c: &Checkout,
    b: &Branch,
    extra: &str,
    last: bool,
) -> Result<u64> {
    if let Some(info) = &b.agit {
        push_to_pull_ref(report, repo, c, b, info.number)?;
        say_open(report, repo, c, b, info.number, last);
        return Ok(info.number);
    }
    match push(report, c, b) {
        Ok(()) => find_or_open(report, writer, reader, repo, c, b, extra, last),
        Err(e) if push_not_allowed(&format!("{e:#}")) => {
            report.step(format!(
                "{}: origin refuses a push of {} (no write access): opening its MR through \
                 AGit",
                c.name, b.name
            ));
            open_agit(report, writer, reader, repo, c, b, extra, last)
        }
        Err(e) => Err(e),
    }
}

/// Pushes HEAD to the pull ref of the branch's AGit MR `number`,
/// fast-forward only (git refuses another push without force).
fn push_to_pull_ref(report: &Report, repo: &str, c: &Checkout, b: &Branch, n: u64) -> Result<()> {
    report.section(&c.name);
    let which = MrRef::new(repo, n).mention();
    if b.pushed {
        record_push(&c.dir, &b.name, &b.head)?;
        report.step(format!("{}: {} is pushed to {which}", c.name, b.name));
        return Ok(());
    }
    let refspec = format!("{}:{}", b.head, pull_ref(n));
    git(&c.dir, &["push", "--quiet", "origin", &refspec])?;
    record_push(&c.dir, &b.name, &b.head)?;
    report.outcome(
        Tone::Good,
        format!(
            "{}: pushed {} ({}) to {which}",
            c.name,
            b.name,
            short(&b.head)
        ),
    );
    Ok(())
}

/// `s` encoded as base64 (RFC 4648, padded).
pub(crate) fn base64(s: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in s.as_bytes().chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            match i <= chunk.len() {
                true => out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char),
                false => out.push('='),
            }
        }
    }
    out
}

/// Opens the branch's MR through Forgejo's AGit flow: HEAD pushed to
/// `refs/for/<base>/<branch>`, titled and described by push options (the
/// description base64-encoded, as push options have no newlines), then
/// the MR found among the open AGit MRs of the branch at HEAD.
#[allow(clippy::too_many_arguments)]
fn open_agit(
    report: &Report,
    writer: &dyn ForgeWriter,
    reader: &dyn PrReader,
    repo: &str,
    c: &Checkout,
    b: &Branch,
    extra: &str,
    last: bool,
) -> Result<u64> {
    let (title, body) = title_and_body(c, b, extra)?;
    let refspec = format!("{}:{}", b.head, agit_ref(&b.base_branch, &b.name));
    let title_option = format!("title={title}");
    let description = format!("description={{base64}}{}", base64(&body));
    git(
        &c.dir,
        &[
            "push",
            "--quiet",
            "-o",
            &title_option,
            "-o",
            &description,
            "origin",
            &refspec,
        ],
    )?;
    record_push(&c.dir, &b.name, &b.head)?;
    let open = reader
        .open_prs(repo)
        .with_context(|| format!("{}: cannot list the open MRs of {repo}", c.name))?
        .unwrap_or_default();
    let at_head: Vec<PrInfo> = open
        .iter()
        .filter(|p| p.head_sha == b.head)
        .cloned()
        .collect();
    let Some(info) = agit_mr_of(&at_head, Some(&b.base_branch), &b.name, || {
        writer.login().ok().flatten()
    }) else {
        bail!(
            "{}: pushed {} to {} on origin, but the forge lists no open AGit MR of it at {}",
            c.name,
            b.name,
            agit_ref(&b.base_branch, &b.name),
            short(&b.head)
        );
    };
    let msg = format!(
        "{}: opened MR {} through AGit: {title}",
        c.name,
        MrRef::new(repo, info.number).mention()
    );
    match last {
        true => report.end(Tone::Good, msg),
        false => report.outcome(Tone::Good, msg),
    }
    Ok(info.number)
}

/// Says that the MR `n` is open for the branch, as the end of `c`'s
/// section when it is `last`.
fn say_open(report: &Report, repo: &str, c: &Checkout, b: &Branch, n: u64, last: bool) {
    let msg = format!(
        "{}: MR {} is open for {}",
        c.name,
        MrRef::new(repo, n).mention(),
        b.name
    );
    match last {
        true => report.end(Tone::Plain, msg),
        false => report.step(msg),
    }
}

fn push(report: &Report, c: &Checkout, b: &Branch) -> Result<()> {
    report.section(&c.name);
    if b.pushed {
        record_push(&c.dir, &b.name, &b.head)?;
        report.step(format!("{}: {} is pushed", c.name, b.name));
        return Ok(());
    }
    let refspec = format!("{}:refs/heads/{}", b.head, b.name);
    git(&c.dir, &["push", "--quiet", "origin", &refspec])?;
    record_push(&c.dir, &b.name, &b.head)?;
    report.outcome(
        Tone::Good,
        format!("{}: pushed {} ({})", c.name, b.name, short(&b.head)),
    );
    Ok(())
}

/// The MR title and body from the branch's commits since its base, the
/// body ending with `extra`.
pub(crate) fn title_and_body(c: &Checkout, b: &Branch, extra: &str) -> Result<(String, String)> {
    let range = format!("{}..HEAD", b.base_ref);
    let subjects = git(&c.dir, &["log", "--reverse", "--format=%s", &range])?;
    let subjects: Vec<&str> = subjects.lines().collect();
    Ok(compose_title_and_body(
        &b.name,
        b.ticket.as_deref(),
        &subjects,
        extra,
    ))
}

/// The MR title and body for `branch` with commit `subjects`, oldest
/// first. The `ticket` (as [`ticket_in`] gives it), written as `SL-349`,
/// prefixes the title unless the subject names it already
/// ([`names_ticket`]), and is a `Ticket:` line before the subjects in the
/// body.
fn compose_title_and_body(
    branch: &str,
    ticket: Option<&str>,
    subjects: &[&str],
    extra: &str,
) -> (String, String) {
    let subject = subjects
        .first()
        .map(|s| s.to_string())
        .unwrap_or_else(|| branch.to_string());
    let mut body = String::new();
    let title = match ticket {
        Some(ticket) => {
            let id = ticket.to_uppercase();
            body.push_str(&format!("Ticket: {id}\n\n"));
            if names_ticket(&subject, ticket) {
                subject
            } else {
                format!("{id}: {subject}")
            }
        }
        None => subject,
    };
    for s in subjects {
        body.push_str(&format!("- {s}\n"));
    }
    body.push_str(extra);
    body.push_str("\nOpened by swl.\n");
    (title, body)
}

/// Whether `text` has the ticket ID `ticket` (as [`ticket_in`] gives it)
/// as a whole token anywhere, in any case and zero padding: `x (SL-0349)`
/// names `sl-349`; `SL-3490` and `xSL-349` do not.
fn names_ticket(text: &str, ticket: &str) -> bool {
    let lower = text.to_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("sl-").map(|i| i + from) {
        from = i + 1;
        if lower[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        {
            continue;
        }
        let rest = &lower[i + 3..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty()
            || rest[digits.len()..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric)
        {
            continue;
        }
        if ticket_in(&format!("sl-{digits}")).as_deref() == Some(ticket) {
            return true;
        }
    }
    false
}

/// The open MR from the branch into its base, found in the forge's list of
/// open MRs, or opened. When the forge refuses to open it because it has one
/// already, that one is looked up again. Said as the end of `c`'s section when
/// it is `last`.
#[allow(clippy::too_many_arguments)]
fn find_or_open(
    report: &Report,
    writer: &dyn ForgeWriter,
    reader: &dyn PrReader,
    repo: &str,
    c: &Checkout,
    b: &Branch,
    extra: &str,
    last: bool,
) -> Result<u64> {
    report.section(&c.name);
    let lookup = || reader.open_pr_from(repo, &b.base_branch, &b.name);
    let found = |info: PrInfo| {
        say_open(report, repo, c, b, info.number, last);
        info.number
    };
    if let Some(info) = lookup()? {
        return Ok(found(info));
    }
    let (title, body) = title_and_body(c, b, extra)?;
    match writer.create_pr(repo, &b.base_branch, &b.name, &title, &body) {
        Ok(info) => {
            let msg = format!(
                "{}: opened MR {}: {title}",
                c.name,
                MrRef::new(repo, info.number).mention()
            );
            match last {
                true => report.end(Tone::Good, msg),
                false => report.outcome(Tone::Good, msg),
            }
            Ok(info.number)
        }
        Err(e) if e.is::<PrExists>() => match lookup()? {
            Some(info) => Ok(found(info)),
            None => Err(e.context(format!(
                "{}: the forge has an MR of {} into {} already, but not among the open MRs \
                 it lists",
                c.name, b.name, b.base_branch
            ))),
        },
        Err(e) => Err(e),
    }
}

/// Refuses what `swl check` would, before anything is pushed.
fn refuse_swl_toml(c: &Checkout) -> Result<()> {
    match swl_toml_refusal(&c.dir) {
        Some(e) => bail!("{}: {e}", c.name),
        None => Ok(()),
    }
}

/// The input of common that a publish of `target` locks, when it has one;
/// refuses one that is not declared at common's master.
fn common_of(target: &Checkout, config: &Config) -> Result<Option<Common>> {
    refuse_swl_toml(target)?;
    let Some(lock) = lock_at(&target.dir, "HEAD")? else {
        return Ok(None);
    };
    let common = common_input::common(config, &lock);
    if common.is_none() && common_input::direct(config, &lock).is_some() {
        bail!(
            "{}: it does not declare {COMMON_REPO} at its {}: rebase it onto {}, which does",
            target.name,
            base_branch(config.base_for(COMMON_REPO)),
            config.base_for(&target.name)
        );
    }
    Ok(common)
}

/// Refuses what the consumer's lock cannot name, or what its CI would refuse
/// once common has merged: inputs other than `common`, and a commit without
/// the one that the consumer's `base` locks.
fn check_shared(
    target: &Checkout,
    base: &str,
    common: &Common,
    config: &Config,
    shared: &Checkout,
    paths: &[String],
    head: &str,
) -> Result<()> {
    if let Some(p) = paths
        .iter()
        .find(|p| !p.contains('/') && **p != common.input)
    {
        bail!(
            "{}: swl publish locks only its {} at an open MR, not {p}",
            target.name,
            common.input
        );
    }
    if !paths.contains(&common.input) {
        return Ok(());
    }
    let before = lock_at(&target.dir, &merge_base(&target.dir, base)?)?
        .and_then(|l| common_input::direct(config, &l));
    if let Some(old) = before {
        ensure_commit(shared, &old.rev)?;
        if !is_ancestor(&shared.dir, &old.rev, head) {
            bail!(
                "{}: HEAD does not contain {}, which {} locks at {base}: rebase it onto {}",
                shared.name,
                short(&old.rev),
                target.name,
                config.base_for(COMMON_REPO)
            );
        }
    }
    // lock-entry reads the commit that the entry has now.
    ensure_commit(shared, &common.rev)
}

fn ensure_commit(shared: &Checkout, rev: &str) -> Result<()> {
    if rev_parse(&shared.dir, rev).is_none() {
        git(
            &shared.dir,
            &["fetch", "--quiet", "--no-tags", "origin", rev],
        )?;
    }
    Ok(())
}

/// Commits the consumer's lock with `common` at `head`, a commit that `shared`
/// has.
fn lock_common(
    report: &Report,
    target: &Checkout,
    common: &Common,
    shared: &Checkout,
    head: &str,
) -> Result<()> {
    let input = common.input.as_str();
    lock_entry(
        &["write", "--input", input, "--rev", head],
        &target.dir.join("flake.lock"),
        &shared.dir,
    )
    .with_context(|| format!("{}: locking {input} at {}", target.name, short(head)))?;
    let subject = format!("flake.lock: {input} at {}", short(head));
    git(
        &target.dir,
        &["commit", "--quiet", "-m", &subject, "--", "flake.lock"],
    )?;
    report.section(&target.name);
    report.outcome(Tone::Good, format!("{}: committed {subject}", target.name));
    Ok(())
}

/// Makes the consumer's MR `mr` depend on the common MR `known`, else on the
/// open one that has the commit it locks. A login that may not is no
/// failure: CI's `swl ci link` does it.
fn link(
    report: &Report,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    mr: &MrRef,
    rev: &str,
    known: Option<u64>,
) {
    let on = || -> Result<Option<MrRef>> {
        let at_head = || -> Result<Option<u64>> {
            let open = reader.open_prs(COMMON_REPO)?.unwrap_or_default();
            Ok(open.iter().find(|p| p.head_sha == rev).map(|p| p.number))
        };
        let number = match known.map_or_else(at_head, |n| Ok(Some(n)))? {
            Some(n) => n,
            None => match common_mr(reader, rev)? {
                Holder::Mr(p) => p.number,
                Holder::Master | Holder::Nothing => return Ok(None),
            },
        };
        let on = MrRef::new(COMMON_REPO, number);
        depend(reader, writer, mr, &on)?;
        Ok(Some(on))
    };
    match on() {
        Ok(Some(on)) => report.end(
            Tone::Good,
            format!("{}: depends on {}", mr.link(), on.mention()),
        ),
        Ok(None) => {}
        Err(e) => report.end(
            Tone::Plain,
            format!(
                "{}: its dependency on the common MR is not set here ({e:#}); CI's swl ci link \
                 sets it",
                mr.link()
            ),
        ),
    }
}

/// Publishes HEAD of `c`, a checkout of `repo` that is on no branch, as the
/// branch `name`; the number of its MR, whose description ends with `extra`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn publish_head(
    report: &Report,
    writer: &dyn ForgeWriter,
    reader: &dyn PrReader,
    repo: &str,
    c: &Checkout,
    name: &str,
    base: &str,
    extra: &str,
) -> Result<u64> {
    let mut branch = branch_at(c, name.to_string(), base)?;
    agit_of_branch(c, repo, &mut branch, reader, writer)?;
    publish_branch(report, writer, reader, repo, c, &branch, extra, true)
}

pub fn run(
    ws: &Workspace,
    config: &Config,
    consumer: &str,
    writer: &dyn ForgeWriter,
    reader: &dyn PrReader,
) -> Result<()> {
    let target = ws
        .checkouts
        .iter()
        .find(|c| c.name == consumer && c.is_consumer())
        .ok_or_else(|| anyhow!("no consumer checkout {consumer:?} in {}", ws.root.display()))?;
    let report = &Report::new("swl publish");
    let common = common_of(target, config)?;
    let lock = Lock::read(&target.dir)?;
    // input paths per shared checkout whose HEAD differs from the consumer's lock.
    let mut changed: BTreeMap<&str, (&Checkout, Vec<String>)> = BTreeMap::new();
    for o in ws.overrides_for(config, target)? {
        let checkout = ws
            .checkouts
            .iter()
            .find(|c| c.name == o.checkout)
            .expect("overrides name workspace checkouts");
        let head = git(&checkout.dir, &["rev-parse", "HEAD"])?;
        let path: Vec<String> = o.input_path.split('/').map(str::to_string).collect();
        if lock.as_ref().and_then(|l| l.locked_rev(&path)).as_deref() == Some(head.as_str()) {
            report.section(&checkout.name);
            report.step(format!(
                "{}: at the rev {consumer} locks for {}",
                checkout.name, o.input_path
            ));
            continue;
        }
        changed
            .entry(checkout.name.as_str())
            .or_insert_with(|| (checkout, Vec::new()))
            .1
            .push(o.input_path);
    }

    // Check everything before pushing anything.
    let mut shared = Vec::new();
    let mut experiments: Option<RunningExperiments> = None;
    for (checkout, paths) in changed.into_values() {
        let (repo, _) = checkout
            .shared
            .as_ref()
            .expect("overrides come from shared checkouts");
        let base = config.base_for(repo);
        fetch_base(checkout, base)?;
        let head = git(&checkout.dir, &["rev-parse", "HEAD"])?;
        if git_ok(&checkout.dir, &["merge-base", "--is-ancestor", &head, base]).is_some() {
            let how = match &common {
                Some(common) if paths.contains(&common.input) => format!(
                    " (lock-entry write --input {} --repo {} --rev {head})",
                    common.input,
                    checkout.dir.display()
                ),
                _ => "; CI's MR \"update zwanenzang\" moves common to it".to_string(),
            };
            report.section(&checkout.name);
            report.end(
                Tone::Plain,
                format!(
                    "{}: HEAD is already in {base}; that is a lock bump, not an MR{how}",
                    checkout.name
                ),
            );
            continue;
        }
        refuse_swl_toml(checkout)?;
        if repo == COMMON_REPO {
            let running = running(&mut experiments, config, checkout)?;
            if let Some(under) = under_experiment(checkout, base, running)? {
                let lock = match under.inputs.len() {
                    1 => "locks",
                    _ => "lock",
                };
                report.section(&checkout.name);
                report.end(
                    Tone::Plain,
                    format!(
                        "{}: HEAD is in {}, the running experiment {}, which {lock} the branch \
                         itself: nothing to publish for {consumer}'s {}",
                        checkout.name,
                        under.remote_branch,
                        under.inputs_text(),
                        paths.join(", ")
                    ),
                );
                continue;
            }
        }
        let mut branch = publishable(checkout, base)?;
        if !config.ticket_ids(repo) {
            branch.ticket = None;
        }
        if let Some(w) = behind_warning(&branch.name, &checkout.dir, base) {
            report.section(&checkout.name);
            report.warn(format!("warning: {w}"));
        }
        agit_of_branch(checkout, repo, &mut branch, reader, writer)?;
        refuse_merged(checkout, repo, &branch, reader, writer)?;
        refuse_stacked(checkout, repo, &branch, reader, writer)?;
        shared.push((checkout, repo.as_str(), paths, branch));
    }
    fetch_base(target, config.base_for(consumer))?;
    if consumer == COMMON_REPO {
        let running = running(&mut experiments, config, target)?;
        if let Some(under) = under_experiment(target, config.base_for(consumer), running)? {
            report.section(consumer);
            report.end(
                Tone::Plain,
                format!(
                    "{consumer}: HEAD is in {}, the running experiment {}: nothing to publish",
                    under.remote_branch,
                    under.inputs_text()
                ),
            );
            return Ok(());
        }
    }
    let mut consumer_branch = publishable(target, config.base_for(consumer))?;
    agit_of_branch(target, consumer, &mut consumer_branch, reader, writer)?;
    refuse_merged(target, consumer, &consumer_branch, reader, writer)?;
    refuse_stacked(target, consumer, &consumer_branch, reader, writer)?;
    let consumer_agit = consumer_branch.agit.take();
    if let Some(common) = &common {
        for (checkout, _, paths, branch) in &shared {
            check_shared(
                target,
                config.base_for(consumer),
                common,
                config,
                checkout,
                paths,
                &branch.head,
            )?;
        }
    }

    let mut depends = String::new();
    let mut common_mr = None;
    for (checkout, repo, paths, branch) in &shared {
        let extra = format!("\nUsed by {consumer} as {}.\n", paths.join(", "));
        let mr = publish_branch(
            report, writer, reader, repo, checkout, branch, &extra, false,
        )?;
        match common.as_ref().filter(|c| paths.contains(&c.input)) {
            Some(common) => {
                lock_common(report, target, common, checkout, &branch.head)?;
                common_mr = Some(mr);
            }
            None => report.end(
                Tone::Plain,
                format!(
                    "{}: {COMMON_REPO}'s flake.lock is unchanged: once {} has merged, CI \
                     opens the MR \"update zwanenzang\"",
                    checkout.name,
                    MrRef::new(*repo, mr).link()
                ),
            ),
        }
        for p in paths {
            depends.push_str(&format!("- {repo}#{mr} ({p})\n"));
        }
    }

    // Again, now that the lock's commit may be on top.
    let mut consumer_branch = publishable(target, config.base_for(consumer))?;
    if !config.ticket_ids(consumer) {
        consumer_branch.ticket = None;
    }
    if let Some(info) = consumer_agit {
        consumer_branch.pushed = info.head_sha == consumer_branch.head;
        consumer_branch.agit = Some(info);
    }
    if git_ok(
        &target.dir,
        &[
            "merge-base",
            "--is-ancestor",
            "HEAD",
            &consumer_branch.base_ref,
        ],
    )
    .is_some()
    {
        report.section(consumer);
        report.end(
            Tone::Plain,
            format!(
                "{consumer}: HEAD is already in {}; no consumer MR to open",
                consumer_branch.base_ref
            ),
        );
        return Ok(());
    }
    let extra = if depends.is_empty() {
        String::new()
    } else {
        format!("\nDepends on:\n{depends}")
    };
    let mr = publish_branch(
        report,
        writer,
        reader,
        consumer,
        target,
        &consumer_branch,
        &extra,
        common.is_none(),
    )?;
    if let Some(common) = common_of(target, config)? {
        let mr = MrRef::new(consumer, mr);
        link(report, reader, writer, &mr, &common.rev, common_mr);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_is_padded_rfc_4648() {
        for (s, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("a\nb", "YQpi"),
        ] {
            assert_eq!(base64(s), want, "{s:?}");
        }
    }

    #[test]
    fn title_and_body_name_the_branch_ticket_without_zero_padding() {
        let (title, body) =
            compose_title_and_body("sl-0349-foo", Some("sl-349"), &["swl: a", "swl: b"], "");
        assert_eq!(title, "SL-349: swl: a");
        assert_eq!(
            body,
            "Ticket: SL-349\n\n- swl: a\n- swl: b\n\nOpened by swl.\n"
        );
    }

    #[test]
    fn title_and_body_are_the_commits_alone_without_a_ticket() {
        let (title, body) = compose_title_and_body("feature", None, &["swl: a"], "");
        assert_eq!(title, "swl: a");
        assert_eq!(body, "- swl: a\n\nOpened by swl.\n");
    }

    #[test]
    fn title_keeps_a_subject_that_names_the_ticket() {
        for subject in [
            "SL-349: x",
            "sl-0349 x",
            "Sl-00349-x",
            "x SL-349",
            "foo: bar (SL-349)",
            "foo: bar (SL-0349)",
            "foo: bar (sl-00349)",
            "x (SL-3490, SL-349)",
        ] {
            let (title, body) =
                compose_title_and_body("sl-0349-foo", Some("sl-349"), &[subject], "");
            assert_eq!(title, subject);
            assert!(body.starts_with("Ticket: SL-349\n"), "{body}");
        }
        // Another ticket, or the ID inside a longer token, is not it.
        for subject in [
            "SL-34: x",
            "SL-3490: x",
            "x (SL-34)",
            "x (SL-3490)",
            "xSL-349",
            "x SL-349a",
        ] {
            let (title, _) = compose_title_and_body("sl-0349-foo", Some("sl-349"), &[subject], "");
            assert_eq!(title, format!("SL-349: {subject}"));
        }
    }

    #[test]
    fn title_falls_back_to_the_branch() {
        let (title, _) = compose_title_and_body("sl-0007-x", Some("sl-7"), &[], "");
        assert_eq!(title, "sl-0007-x");
    }
}
