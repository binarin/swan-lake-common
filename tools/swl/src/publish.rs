//! `swl publish <consumer>`: push the workspace's changed shared checkouts
//! fast-forward only, find or open their MRs as drafts, record them in the
//! consumer's `swl.toml`, then push the consumer branch and find or open its
//! MR. Rerunnable: what is already current is left alone. The forge is
//! asked and written through its REST API with fj's login, never through
//! `fj` itself.
//!
//! A checkout on a running experiment's branch of common
//! ([`crate::experiment`]) is only pushed, and only when HEAD has each rev
//! the consumers lock the experiment at: no MR is looked up or opened and
//! no entry written, since the consumers lock the branch itself, and `swl
//! land` refuses an entry of it.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail};

use crate::{
    bump::{COMMON_REPO, running_experiments},
    config::Config,
    experiment::{ExperimentInput, RunningExperiments},
    forge::{ForgeWriter, PrExists, PrInfo, PrReader, PrState},
    git::{git, git_ok, record_push, short},
    lock::Lock,
    manifest::{Entry, MANIFEST_FILE, Manifest},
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
    /// The branch on origin is already at `head`.
    pub(crate) pushed: bool,
    /// The branch is on origin.
    on_origin: bool,
}

/// The base branch name for MRs from a base revision such as `origin/master`.
fn base_branch(base: &str) -> &str {
    base.strip_prefix("origin/").unwrap_or(base)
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
/// a detached HEAD, the base branch itself, tracked changes, or a branch on
/// origin that HEAD does not contain (publish never force-pushes).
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
        name,
        head,
        base_branch: base_branch(base).to_string(),
        base_ref: base.to_string(),
        pushed,
        on_origin: remote.is_some(),
    })
}

/// Refuses a branch that is not on origin, with commits outside the base,
/// whose MR merged without them (as they were before a rebase): publishing
/// it would open a new MR for landed work. A forge that cannot be asked is a
/// warning.
pub(crate) fn refuse_merged(
    c: &Checkout,
    repo: &str,
    b: &Branch,
    reader: &dyn PrReader,
) -> Result<()> {
    if b.on_origin
        || git_ok(
            &c.dir,
            &["merge-base", "--is-ancestor", &b.head, &b.base_ref],
        )
        .is_some()
    {
        return Ok(());
    }
    let info = match reader.pr_of_branch(repo, &b.base_branch, &b.name) {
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
    bail!(
        "{}: {which}, the MR of {}, is merged (as {}), and {} is not on origin any more; HEAD \
         has commits outside {} that the merge does not have (as they were before a rebase), so \
         publishing would open a new MR for landed work: remove the workspace, or put new work \
         on a new branch",
        c.name,
        b.name,
        short(merge_commit),
        b.name,
        b.base_ref
    )
}

/// Refuses a branch whose open MR merges into another branch than the base
/// ([`crate::stacked`]): swl lands only MRs into the base, and a second MR
/// into the base would carry the parent's commits too.
fn refuse_stacked(c: &Checkout, repo: &str, b: &Branch, reader: &dyn PrReader) -> Result<()> {
    let Some(s) = crate::stacked::of_branch(reader, repo, &b.base_branch, &b.name)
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
         neither publishes nor lands stacked MRs, nor opens a second MR for {}; {}, then rerun \
         swl publish",
        c.name,
        mr.mention(),
        b.name,
        s.onto,
        b.base_branch,
        b.name,
        s.next()
    )
}

/// Refuses to push a running experiment's branch whose HEAD lacks the rev
/// that `input` locks: the branch would lose it, and the mirror with it.
/// The rev, when not known here, is fetched with the branch.
fn has_locked_rev(c: &Checkout, branch: &str, input: &ExperimentInput) -> Result<()> {
    let Some(rev) = &input.rev else {
        bail!(
            "{}: {input} has no full locked rev, so whether {branch} keeps it is not known",
            c.name
        );
    };
    let known = || git_ok(&c.dir, &["cat-file", "-e", &format!("{rev}^{{commit}}")]).is_some();
    if !known() {
        let refspec = format!("refs/heads/{branch}");
        let _ = git(
            &c.dir,
            &["fetch", "--quiet", "--no-tags", "origin", &refspec],
        );
    }
    if !known() {
        bail!(
            "{}: {} that {input} locks is not known here, so whether {branch} keeps it is not \
             known; fetch it first",
            c.name,
            short(rev)
        );
    }
    if git_ok(&c.dir, &["merge-base", "--is-ancestor", rev, "HEAD"]).is_none() {
        bail!(
            "{}: HEAD does not contain {}, which {input} locks: pushing it would drop that rev \
             from {branch} (merge it in first)",
            c.name,
            short(rev)
        );
    }
    Ok(())
}

fn push(report: &Report, c: &Checkout, b: &Branch) -> Result<()> {
    report.section(&c.name);
    if b.pushed {
        record_push(&c.dir, &b.name, &b.head)?;
        report.step(format!("{}: {} is pushed", c.name, b.name));
        return Ok(());
    }
    let refspec = format!("refs/heads/{0}:refs/heads/{0}", b.name);
    git(&c.dir, &["push", "--quiet", "origin", &refspec])?;
    record_push(&c.dir, &b.name, &b.head)?;
    report.outcome(
        Tone::Good,
        format!("{}: pushed {} ({})", c.name, b.name, short(&b.head)),
    );
    Ok(())
}

/// The MR title and body from the branch's commits since its base, the
/// body ending with `extra` and the command that opened it, `opener`.
pub(crate) fn title_and_body(
    c: &Checkout,
    b: &Branch,
    extra: &str,
    opener: &str,
) -> Result<(String, String)> {
    let range = format!("{}..HEAD", b.base_ref);
    let subjects = git(&c.dir, &["log", "--reverse", "--format=%s", &range])?;
    let subjects: Vec<&str> = subjects.lines().collect();
    Ok(compose_title_and_body(&b.name, &subjects, extra, opener))
}

/// The MR title and body for `branch` with commit `subjects`, oldest
/// first. A ticket ID in the branch name ([`ticket_in`]), written as
/// `SL-349`, prefixes the title unless the subject names it already
/// ([`names_ticket`]), and is a `Ticket:` line before the subjects in the
/// body.
fn compose_title_and_body(
    branch: &str,
    subjects: &[&str],
    extra: &str,
    opener: &str,
) -> (String, String) {
    let ticket = ticket_in(branch);
    let subject = subjects
        .iter()
        .find(|s| !s.starts_with("swl: manifest for "))
        .or(subjects.first())
        .map(|s| s.to_string())
        .unwrap_or_else(|| branch.to_string());
    let mut body = String::new();
    let title = match &ticket {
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
    body.push_str(&format!("\nOpened by `{opener}`.\n"));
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
/// open MRs, or opened (a `WIP: ` title makes it a draft on Forgejo). When
/// the forge refuses to open it because it has one already, that one is
/// looked up again. Said as the end of `c`'s section when it is `last`.
#[allow(clippy::too_many_arguments)]
fn find_or_open(
    report: &Report,
    writer: &dyn ForgeWriter,
    reader: &dyn PrReader,
    repo: &str,
    c: &Checkout,
    b: &Branch,
    draft: bool,
    extra: &str,
    last: bool,
) -> Result<u64> {
    report.section(&c.name);
    let lookup = || reader.open_pr_from(repo, &b.base_branch, &b.name);
    let found = |info: PrInfo| {
        let msg = format!(
            "{}: MR {} is open for {}",
            c.name,
            MrRef::new(repo, info.number).mention(),
            b.name
        );
        match last {
            true => report.end(Tone::Plain, msg),
            false => report.step(msg),
        }
        info.number
    };
    if let Some(info) = lookup()? {
        return Ok(found(info));
    }
    let (title, body) = title_and_body(c, b, extra, "swl publish")?;
    let title = if draft {
        format!("WIP: {title}")
    } else {
        title
    };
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
            report.section(&checkout.name);
            report.end(
                Tone::Plain,
                format!(
                    "{}: HEAD is already in {base}; that is a lock bump, not an MR",
                    checkout.name
                ),
            );
            continue;
        }
        let branch = publishable(checkout, base)?;
        refuse_merged(checkout, repo, &branch, reader)?;
        refuse_stacked(checkout, repo, &branch, reader)?;
        if let Some(w) = behind_warning(&branch.name, &checkout.dir, base) {
            report.section(&checkout.name);
            report.warn(format!("warning: {w}"));
        }
        let experiment: Vec<ExperimentInput> = match repo == COMMON_REPO {
            true => {
                if experiments.is_none() {
                    let read = running_experiments(config, &Fetcher::new(true), "swl publish")
                        .with_context(|| {
                            format!(
                                "{}: cannot tell whether {} is a running experiment's branch",
                                checkout.name, branch.name
                            )
                        })?;
                    experiments = Some(read);
                }
                let running = experiments.as_ref().expect("read above");
                running.of_mr(repo, &branch.name).to_vec()
            }
            false => Vec::new(),
        };
        for input in &experiment {
            has_locked_rev(checkout, &branch.name, input)?;
        }
        shared.push((checkout, repo.as_str(), paths, branch, experiment));
    }
    fetch_base(target, config.base_for(consumer))?;
    let consumer_branch = publishable(target, config.base_for(consumer))?;
    refuse_merged(target, consumer, &consumer_branch, reader)?;
    refuse_stacked(target, consumer, &consumer_branch, reader)?;
    if let Some(e) = crate::check::lock_change(&target.dir, config.base_for(consumer))? {
        bail!("{consumer}: {e}");
    }

    let mut manifest = Manifest::read(&target.dir)?.unwrap_or_default();
    let mut depends = String::new();
    let mut entries = false;
    for (checkout, repo, paths, branch, experiment) in &shared {
        push(report, checkout, branch)?;
        if !experiment.is_empty() {
            let inputs: Vec<String> = experiment.iter().map(ToString::to_string).collect();
            let lock = match inputs.len() {
                1 => "locks",
                _ => "lock",
            };
            report.end(
                Tone::Plain,
                format!(
                    "{}: {} is the running experiment {}, which {lock} the branch itself, not \
                     a {MANIFEST_FILE} entry: none is written for {consumer}'s {}; swl \
                     experiment promote lands its MR",
                    checkout.name,
                    branch.name,
                    inputs.join(", "),
                    paths.join(", ")
                ),
            );
            continue;
        }
        entries = true;
        let extra = format!("\nUsed by {consumer} as {}.\n", paths.join(", "));
        let mr = find_or_open(
            report, writer, reader, repo, checkout, branch, true, &extra, false,
        )?;
        for p in paths {
            depends.push_str(&format!("- {repo}#{mr} ({p})\n"));
            manifest.inputs.insert(
                p.clone(),
                Entry {
                    repo: repo.to_string(),
                    mr,
                },
            );
        }
    }
    // Only published entries are written; an existing file is otherwise left
    // as it is.
    if entries && manifest.write(&target.dir)? {
        let names: Vec<String> = manifest
            .inputs
            .values()
            .map(|e| format!("{}#{}", e.repo, e.mr))
            .collect();
        git(&target.dir, &["add", "--", MANIFEST_FILE])?;
        git(
            &target.dir,
            &[
                "commit",
                "--quiet",
                "-m",
                &format!("swl: manifest for {}", names.join(", ")),
                "--",
                MANIFEST_FILE,
            ],
        )?;
        let mut seen = Vec::new();
        let mentions: Vec<String> = manifest
            .inputs
            .values()
            .map(|e| {
                let mr = MrRef::new(&e.repo, e.mr);
                match seen.contains(&mr) {
                    true => mr.link(),
                    false => {
                        let mention = mr.mention();
                        seen.push(mr);
                        mention
                    }
                }
            })
            .collect();
        report.section(consumer);
        report.outcome(
            Tone::Good,
            format!(
                "{consumer}: committed {MANIFEST_FILE}: {}",
                mentions.join(", ")
            ),
        );
    } else if !manifest.is_empty() {
        report.section(consumer);
        report.step(format!("{consumer}: {MANIFEST_FILE} is current"));
    }

    // Again, now that the manifest commit may be on top.
    let consumer_branch = publishable(target, config.base_for(consumer))?;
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
    push(report, target, &consumer_branch)?;
    let extra = if depends.is_empty() {
        String::new()
    } else {
        format!("\nDepends on (see {MANIFEST_FILE}):\n{depends}")
    };
    find_or_open(
        report,
        writer,
        reader,
        consumer,
        target,
        &consumer_branch,
        false,
        &extra,
        true,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_and_body_name_the_branch_ticket_without_zero_padding() {
        let (title, body) =
            compose_title_and_body("sl-0349-foo", &["swl: a", "swl: b"], "", "swl publish");
        assert_eq!(title, "SL-349: swl: a");
        assert_eq!(
            body,
            "Ticket: SL-349\n\n- swl: a\n- swl: b\n\nOpened by `swl publish`.\n"
        );
    }

    #[test]
    fn title_and_body_are_the_commits_alone_without_a_ticket() {
        let (title, body) = compose_title_and_body("feature", &["swl: a"], "", "swl publish");
        assert_eq!(title, "swl: a");
        assert_eq!(body, "- swl: a\n\nOpened by `swl publish`.\n");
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
            let (title, body) = compose_title_and_body("sl-0349-foo", &[subject], "", "o");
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
            let (title, _) = compose_title_and_body("sl-0349-foo", &[subject], "", "o");
            assert_eq!(title, format!("SL-349: {subject}"));
        }
    }

    #[test]
    fn title_skips_the_manifest_commit_and_falls_back_to_the_branch() {
        let subjects = ["swl: manifest for swan-lake-common#1", "consumer: x"];
        let (title, _) = compose_title_and_body("feature/SL-7-x", &subjects, "", "o");
        assert_eq!(title, "SL-7: consumer: x");
        let (title, _) = compose_title_and_body("sl-0007-x", &[], "", "o");
        assert_eq!(title, "sl-0007-x");
    }
}
