//! An experiment's end in a consumer ([`Bumper::end_experiment`]), for `swl
//! experiment promote`: one MR of the consumer, from the swl-owned branch
//! `swl-experiment-end-<input>`, that moves its `common` to the promoted
//! rev, declares the inputs that ran the experiment as `common` is declared
//! (the idle slot, `github:binarin/swan-lake-common/swan-lake-current`),
//! locked at `common`'s rev, and sets the machines of its
//! `common-sets.toml` that named them back to `common`. Built as `bump`
//! builds its MR: in a scratch worktree of the consumer's base, relocked as
//! `swl check` relocks, held to the pin policy; updated with a lease while
//! it has nothing but its own commit; merged as `land` merges.

use std::{fs, path::Path};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use super::{Bumper, Consumer, Scratch, is_ancestor, locked_rev, relock, rev_parse};
use crate::{
    git::{git, git_ok, short},
    land::{Rejection, Step, push_rejection, stop},
    pin_policy,
    status::Waits,
    style::Tone,
};

/// The branch of a consumer's end MR is this, then the (first) input that
/// ran the experiment.
pub(crate) const END_BRANCH_PREFIX: &str = "swl-experiment-end-";
/// The subject (and MR title) of an end commit starts so.
const END_SUBJECT: &str = "swl: end experiment ";
/// The machines' common sets, in a consumer that has them (swan-lake).
pub(crate) const SETS_FILE: &str = "common-sets.toml";
/// The set of a machine on `common`.
const COMMON_SET: &str = "common";

/// The machines of a `common-sets.toml` (`<machine> = "<set>"`) whose set
/// is `set`.
pub(crate) fn machines_on(text: &str, set: &str) -> Result<Vec<String>> {
    let doc: toml_edit::DocumentMut = text.parse().context("parsing it")?;
    Ok(doc
        .iter()
        .filter(|(_, item)| item.as_str() == Some(set))
        .map(|(machine, _)| machine.to_string())
        .collect())
}

/// `text` (a `common-sets.toml`) with each machine whose set is one of
/// `sets` set back to `common`, the comments and layout kept; and those
/// machines.
pub(crate) fn reset_sets(text: &str, sets: &[String]) -> Result<(String, Vec<String>)> {
    let mut doc: toml_edit::DocumentMut = text.parse().context("parsing it")?;
    let mut moved = Vec::new();
    for (machine, item) in doc.as_table_mut().iter_mut() {
        let Some(value) = item.as_value_mut() else {
            continue;
        };
        if !value.as_str().is_some_and(|s| sets.iter().any(|x| x == s)) {
            continue;
        }
        let decor = value.decor().clone();
        *value = toml_edit::Value::from(COMMON_SET);
        *value.decor_mut() = decor;
        moved.push(machine.get().to_string());
    }
    Ok((doc.to_string(), moved))
}

/// The URL of a root input's declaration in `decls`, when it declares one
/// as a string (beside, maybe, `inputs.<x>.follows` and the like).
fn declared_url<'a>(
    decls: &'a std::collections::BTreeMap<String, Value>,
    name: &str,
) -> Option<&'a str> {
    decls.get(name)?.get("url")?.as_str()
}

/// What an end MR moves: `(input, its locked source, the new rev)` as
/// [`relock`] takes them; the rev the idle slot gets.
struct EndPlan {
    moves: Vec<(String, Value, String)>,
    idle_rev: String,
    /// The common inputs that move, for the title.
    common: Vec<String>,
}

impl Bumper<'_> {
    /// Step 5 of `swl experiment promote` for a consumer whose base locks
    /// the experiment `branch` (as [`Consumer::inputs_at`]): its end MR to
    /// the promoted `target`, pushed, opened and merged; started over when
    /// its base moves before a write, as a bump MR is.
    pub(crate) fn end_experiment(
        &self,
        first: &Consumer,
        branch: &str,
        target: &str,
        common_src: &Path,
    ) -> Result<Step> {
        self.restarting(first, &|c| self.end_pass(c, branch, target, common_src))
    }

    /// What `c`'s end MR moves: its common inputs forward to `target`, and
    /// each of `inputs` to the idle slot at the rev `common` gets, as
    /// `common`'s locked source.
    fn plan_end(
        &self,
        c: &Consumer,
        inputs: &[String],
        target: &str,
        common_src: &Path,
    ) -> Result<EndPlan> {
        let mut moves = Vec::new();
        let mut common = Vec::new();
        let mut idle = None;
        for i in &c.inputs {
            let moves_on = i.rev != target
                && self.moves_forward(c, &i.name, &i.rev, target, "the promoted", common_src);
            let rev = if moves_on { target } else { &i.rev };
            if moves_on {
                moves.push((i.name.clone(), i.locked.clone(), target.to_string()));
                common.push(i.name.clone());
            }
            if idle.is_none() || i.name == COMMON_SET {
                idle = Some((i.locked.clone(), rev.to_string()));
            }
        }
        let (locked, idle_rev) =
            idle.ok_or_else(|| anyhow!("{}: no input of common to end the experiment at", c.name))?;
        for input in inputs {
            moves.push((input.clone(), locked.clone(), idle_rev.clone()));
        }
        Ok(EndPlan {
            moves,
            idle_rev,
            common,
        })
    }

    /// One pass of [`Bumper::end_experiment`] on the base as read in `c`.
    fn end_pass(
        &self,
        c: &Consumer,
        branch: &str,
        target: &str,
        common_src: &Path,
    ) -> Result<Step> {
        let _span = tracing::debug_span!("end", name = %c.name).entered();
        let cmd = self.lander.rerun();
        let name = &c.name;
        let inputs = c.inputs_at(branch);
        let Some(first_input) = inputs.first() else {
            self.report().end(
                Tone::Good,
                format!("{name}: its base does not lock {branch} any more"),
            );
            return Ok(Step::Done);
        };
        let end_branch = format!("{END_BRANCH_PREFIX}{first_input}");
        let plan = self.plan_end(c, &inputs, target, common_src)?;
        let mut names = plan.common.clone();
        names.extend(inputs.iter().cloned());
        let title = format!(
            "{END_SUBJECT}{branch}: {} at {}",
            names.join(", "),
            short(&plan.idle_rev)
        );
        let remote_tip = git(
            &c.source,
            &["ls-remote", &c.remote, &format!("refs/heads/{end_branch}")],
        )?;
        let tip = remote_tip.split_whitespace().next().map(str::to_string);
        let mut up_to_date = false;
        if let Some(tip) = &tip {
            if rev_parse(&c.source, tip).is_none() {
                let refspec = format!("refs/heads/{end_branch}");
                git(&c.source, &["fetch", "--quiet", &c.remote, &refspec])?;
            }
            if !is_ancestor(&c.source, tip, &c.head) {
                let commits = git(&c.source, &["rev-list", &format!("{}..{tip}", c.head)])?;
                let subject = git(&c.source, &["log", "-1", "--format=%s", tip])?;
                let parent = format!("{tip}^");
                if commits.lines().count() != 1
                    || !subject.starts_with(END_SUBJECT)
                    || !is_ancestor(&c.source, &parent, &c.head)
                {
                    return stop(
                        Waits::Anyone,
                        format!(
                            "{name}: {end_branch} at {} has commits other than swl's end of the \
                             experiment; swl experiment promote updates that branch only while it \
                             has nothing but its own commit: delete it on the forge, then rerun \
                             {cmd}",
                            short(tip)
                        ),
                    );
                }
                let lock = crate::check::lock_at(&c.source, tip)?;
                up_to_date = subject == title
                    && git_ok(&c.source, &["rev-parse", &parent]).as_deref()
                        == Some(c.head.as_str())
                    && lock.is_some_and(|l| {
                        plan.moves
                            .iter()
                            .all(|(n, _, rev)| locked_rev(&l, n).as_deref() == Some(rev.as_str()))
                    });
            }
        }
        let mut mr = self.reader.open_pr_from(name, &c.branch, &end_branch)?;
        tracing::debug!(?tip, up_to_date, mr = ?mr.as_ref().map(|m| m.number), "the end branch");
        let mut head = tip.clone().unwrap_or_default();
        // Kept until the forge has the pushed head, for await_pull_head.
        let mut _scratch = None;
        if !up_to_date {
            let sets = format!("{}:{SETS_FILE}", c.head);
            let sets = match git_ok(&c.source, &["cat-file", "-e", &sets]) {
                Some(_) => format!("; its {SETS_FILE} machines on them back to common"),
                None => String::new(),
            };
            let what = format!(
                "push {name}'s end of {branch} ({} at {}, {} declared as common is{sets}) as \
                 {}'s {end_branch}{}",
                names.join(", "),
                short(&plan.idle_rev),
                inputs.join(", "),
                c.remote,
                match &tip {
                    Some(t) => format!(" (replacing {})", short(t)),
                    None => String::new(),
                }
            );
            if !self
                .lander
                .act(&format!("push {name} end on {}", c.head), &what)?
            {
                return Ok(Step::Planned(format!(
                    "{} the end MR of {name} and merge it",
                    if mr.is_some() { "update" } else { "open" }
                )));
            }
            let scratch = Scratch::new(&c.source, name, &c.head)?;
            head = match self.build_end(c, &scratch, branch, &inputs, &plan, &title)? {
                Ok(head) => head,
                Err(step) => return Ok(step),
            };
            self.base_unmoved(c, "pushing its end MR")?;
            let lease = format!(
                "--force-with-lease=refs/heads/{end_branch}:{}",
                tip.as_deref().unwrap_or("")
            );
            let refspec = format!("HEAD:refs/heads/{end_branch}");
            if let Err(e) = git(
                &scratch.dir,
                &["push", "--quiet", &lease, &c.remote, &refspec],
            ) {
                return match push_rejection(&format!("{e:#}")) {
                    None => Err(e.context(format!("pushing {name}'s {end_branch}"))),
                    Some(Rejection::Moved) => stop(
                        Waits::Nobody,
                        format!("{name}: {end_branch} moved since it was read; rerun {cmd}"),
                    ),
                    Some(Rejection::Refused(reason)) => stop(
                        Waits::Owner,
                        format!("{name}: the push to {end_branch} was refused: {reason}"),
                    ),
                };
            }
            self.report().outcome(
                Tone::Good,
                format!("{name}: pushed {} to {end_branch}: {title}", short(&head)),
            );
            if let Some(info) = &mr {
                let which = format!("{name}#{}", info.number);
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
        let body = format!(
            "Ends the experiment `{branch}`, promoted in swan-lake-common as {}: {}. Opened by \
             `{}`, which updates `{end_branch}` (with a lease on the head it read) while it has \
             nothing but its own commit.",
            short(target),
            end_description(&plan, &inputs),
            self.lander.cmd
        );
        let info = match mr.take() {
            Some(info) => match self.reader.pr(name, info.number)? {
                Some(fresh) => fresh,
                None => bail!(
                    "{name}#{}: the forge does not show it any more",
                    info.number
                ),
            },
            None => {
                self.base_unmoved(c, "opening its end MR")?;
                let what = format!("open the end MR {title:?} of {name}");
                if !self
                    .lander
                    .act(&format!("open {name} end on {}", c.head), &what)?
                {
                    return Ok(Step::Planned(format!("merge the end MR of {name}")));
                }
                self.writer
                    .create_pr(name, &c.branch, &end_branch, &title, &body)?
            }
        };
        let which = format!("{name}#{}", info.number);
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
        if info.title != title
            && self.lander.act(
                &format!("title {which}"),
                &format!("retitle {which} {title:?} and update its description"),
            )?
        {
            self.writer.set_title(name, info.number, &title)?;
            self.writer.set_body(name, info.number, &body)?;
        }
        let rebase = format!("rerun {cmd}, which rebuilds {end_branch} on {}", c.branch);
        match self.lander.merge(&which, name, &info, &rebase)? {
            Step::Progress => {
                self.report().end(
                    Tone::Good,
                    format!(
                        "{name}: {} idle at {}",
                        inputs.join(", "),
                        short(&plan.idle_rev)
                    ),
                );
                Ok(Step::Done)
            }
            step => Ok(step),
        }
    }

    /// The end commit in the scratch worktree of `c`'s base: `flake.nix`
    /// declaring `inputs` as `common` is (each URL string replaced where it
    /// stands, the declarations evaluated again to check that nothing else
    /// changed), `common-sets.toml` (when there is one) with their machines
    /// on common, `flake.lock` relocked as `plan` says and held to the pin
    /// policy; the new HEAD. A `flake.nix` that this text edit cannot
    /// change so waits for anyone, to end the experiment there by hand.
    fn build_end(
        &self,
        c: &Consumer,
        scratch: &Scratch,
        branch: &str,
        inputs: &[String],
        plan: &EndPlan,
        subject: &str,
    ) -> Result<Result<String, Step>> {
        let nix = self.nix()?;
        let dir = &scratch.dir;
        let name = &c.name;
        let by_hand = |why: String| {
            stop(
                Waits::Anyone,
                format!(
                    "{name}: {why}; end {branch} there by hand, then rerun {}",
                    self.lander.rerun()
                ),
            )
            .map(Err)
        };
        let decls = nix.declarations(dir)?;
        let idle_url = c
            .inputs
            .iter()
            .map(|i| i.name.as_str())
            .find_map(|n| declared_url(&decls, n).filter(|_| n == COMMON_SET))
            .or_else(|| match c.inputs.as_slice() {
                [one] => declared_url(&decls, &one.name),
                _ => None,
            });
        let Some(idle_url) = idle_url.map(str::to_string) else {
            return by_hand(
                "flake.nix does not declare common's url as a string, which the idle slot is \
                 declared as"
                    .to_string(),
            );
        };
        let path = dir.join("flake.nix");
        let mut text = fs::read_to_string(&path).context("reading flake.nix")?;
        for input in inputs {
            let Some(url) = declared_url(&decls, input) else {
                return by_hand(format!(
                    "flake.nix does not declare {input}'s url as a string"
                ));
            };
            let quoted = format!("\"{url}\"");
            match text.matches(&quoted).count() {
                1 => text = text.replacen(&quoted, &format!("\"{idle_url}\""), 1),
                n => return by_hand(format!("flake.nix has {quoted} {n} times, not once")),
            }
        }
        fs::write(&path, &text).context("writing flake.nix")?;
        let after = nix.declarations(dir)?;
        for (input, decl) in &after {
            let mut want = decls.get(input).cloned();
            if inputs.contains(input)
                && let Some(w) = &mut want
            {
                w["url"] = idle_url.as_str().into();
            }
            if Some(decl) != want.as_ref() {
                bail!("{name}: the edit of flake.nix changed the declaration of {input}: {decl}");
            }
        }
        if after.len() != decls.len() {
            bail!("{name}: the edit of flake.nix changed which inputs it declares");
        }
        let mut files = vec!["flake.nix", "flake.lock"];
        let mut machines = Vec::new();
        let sets = dir.join(SETS_FILE);
        if sets.exists() {
            let old = fs::read_to_string(&sets).with_context(|| format!("reading {SETS_FILE}"))?;
            let (new, moved) =
                reset_sets(&old, inputs).with_context(|| format!("{name}'s {SETS_FILE}"))?;
            fs::write(&sets, new).with_context(|| format!("writing {SETS_FILE}"))?;
            files.push(SETS_FILE);
            machines = moved;
        }
        let bytes = relock(nix, dir, &c.lock, &plan.moves).context("relocking")?;
        let new: Value = serde_json::from_slice(&bytes)?;
        pin_policy::check(&after, &new, &|url| nix.parse_flake_ref(url))
            .context("the end's flake.lock breaks the common pin policy")?;
        fs::write(dir.join("flake.lock"), &bytes).context("writing flake.lock")?;
        let mut body: Vec<String> = plan
            .moves
            .iter()
            .map(|(input, _, rev)| {
                let old = locked_rev(&c.lock, input).unwrap_or_default();
                match inputs.contains(input) {
                    true => format!(
                        "{input}: {} ({branch}) -> {} ({idle_url})",
                        short(&old),
                        short(rev)
                    ),
                    false => format!("{input}: {} -> {}", short(&old), short(rev)),
                }
            })
            .collect();
        if !machines.is_empty() {
            body.push(format!(
                "{SETS_FILE}: {} back to common",
                machines.join(", ")
            ));
        }
        let mut args = vec![
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "--no-verify",
            "-m",
            subject,
        ];
        let body = body.join("\n");
        args.extend(["-m", &body, "--"]);
        args.extend(files.iter().copied());
        git(dir, &args)?;
        git(dir, &["rev-parse", "HEAD"]).map(Ok)
    }
}

/// What an end MR does, for its description.
fn end_description(plan: &EndPlan, inputs: &[String]) -> String {
    let rev = short(&plan.idle_rev);
    let mut said = Vec::new();
    if !plan.common.is_empty() {
        said.push(format!("moves {} to {rev}", plan.common.join(", ")));
    }
    said.push(format!(
        "declares {} as common is (the idle slot), locked at {rev}",
        inputs.join(", ")
    ));
    said.push(format!(
        "sets the machines of {SETS_FILE} on it back to common"
    ));
    said.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETS: &str = "# The common set of every machine.\n\
                        # Comments stay.\n\
                        alpha = \"common\"\n\
                        beta = \"common-next\" # tried first\n\
                        gamma = \"common-next-x\"\n\
                        delta = \"common-next\"\n";

    #[test]
    fn an_experiments_machines_go_back_to_common_with_the_comments_kept() {
        let (text, moved) = reset_sets(SETS, &["common-next".to_string()]).unwrap();
        assert_eq!(moved, ["beta", "delta"]);
        assert_eq!(
            text,
            "# The common set of every machine.\n\
             # Comments stay.\n\
             alpha = \"common\"\n\
             beta = \"common\" # tried first\n\
             gamma = \"common-next-x\"\n\
             delta = \"common\"\n"
        );
        assert_eq!(machines_on(SETS, "common").unwrap(), ["alpha"]);
        let (same, none) = reset_sets(SETS, &["common-next-y".to_string()]).unwrap();
        assert_eq!((same.as_str(), none.len()), (SETS, 0));
        assert!(reset_sets("a = ", &[]).is_err());
    }
}
