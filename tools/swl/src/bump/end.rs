//! An experiment's end in a consumer ([`Bumper::end_experiment`]), for `swl
//! experiment promote`: one MR of the consumer, from the swl-owned branch
//! `swl-experiment-end-<input>`, that moves its `common` to the promoted
//! rev, declares the inputs that ran the experiment as `common` is declared
//! (the idle slot, `github:binarin/swan-lake-common/swan-lake-current`),
//! locked at `common`'s rev, and sets the machines of its
//! `common-sets.toml` that named them back to `common`. Built as `bump`
//! builds its MR: in a scratch worktree of the consumer's base, relocked as
//! `swl check` relocks, held to the pin policy; updated with a lease while
//! it has nothing but its own commit; merged as `land` merges
//! ([`Bumper::owned_mr`]). `swl experiment abandon` opens the same MR from
//! `swl-experiment-abandon-<input>` with `common` left where it is
//! ([`Ending::Abandoned`]); in a consumer that declares common at its
//! master, the inputs follow `common` again.

use std::{fs, path::Path};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::{
    Bumper, Consumer, Scratch, follows_common, locked_branch, locked_rev, owned::OwnedMr,
    relock_with,
};
use crate::{
    check,
    experiment::START_BRANCH_PREFIX,
    flake_text,
    forge::CloseOutcome,
    git::{git, git_ok, short},
    land::{Rejection, Step, push_rejection, stop},
    mr_ref::MrRef,
    pin_policy,
    status::Waits,
    style::Tone,
};

/// The branch of a consumer's end MR is this, then the (first) input that
/// ran the experiment.
pub(crate) const END_BRANCH_PREFIX: &str = "swl-experiment-end-";
/// The subject (and MR title) of an end commit starts so.
const END_SUBJECT: &str = "swl: end experiment ";
/// The branch of a consumer's MR abandoning an experiment, then the input.
pub(crate) const ABANDON_BRANCH_PREFIX: &str = "swl-experiment-abandon-";
/// The subject (and MR title) of an abandon commit starts so.
const ABANDON_SUBJECT: &str = "swl: abandon experiment ";
/// The machines' common sets, in a consumer that has them (swan-lake).
pub(crate) const SETS_FILE: &str = "common-sets.toml";
/// The set of a machine on `common`.
pub(super) const COMMON_SET: &str = "common";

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
pub(super) fn declared_url<'a>(
    decls: &'a std::collections::BTreeMap<String, Value>,
    name: &str,
) -> Option<&'a str> {
    decls.get(name)?.get("url")?.as_str()
}

/// How an experiment ends in a consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending<'a> {
    /// Promoted as this rev of common: the consumer's common inputs move
    /// forward to it, and the idle slot with them.
    Promoted(&'a str),
    /// Abandoned (`swl experiment abandon`): its common inputs stay, the
    /// idle slot is at `common`'s rev.
    Abandoned,
}

impl Ending<'_> {
    /// The branch of the consumer's MR is this, then the (first) input that
    /// ran the experiment.
    fn branch_prefix(self) -> &'static str {
        match self {
            Ending::Promoted(_) => END_BRANCH_PREFIX,
            Ending::Abandoned => ABANDON_BRANCH_PREFIX,
        }
    }

    /// The subject (and MR title) of its commit starts so.
    fn subject(self) -> &'static str {
        match self {
            Ending::Promoted(_) => END_SUBJECT,
            Ending::Abandoned => ABANDON_SUBJECT,
        }
    }
}

/// What an end MR moves: `(input, its locked source, the new rev)` as
/// [`relock`] takes them; the rev the idle slot gets.
struct EndPlan {
    moves: Vec<(String, Value, String)>,
    /// The inputs that follow `common` again.
    follows: Vec<String>,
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
        let ending = Ending::Promoted(target);
        self.restarting(first, &|c| self.end_pass(c, branch, ending, common_src))
    }

    /// `swl experiment abandon` for a consumer whose base locks the
    /// experiment `branch`: its MR putting the inputs that run it back to
    /// the idle slot at `common`'s rev, as [`Bumper::end_experiment`] does.
    pub(crate) fn abandon_experiment(
        &self,
        first: &Consumer,
        branch: &str,
        common_src: &Path,
    ) -> Result<Step> {
        self.restarting(first, &|c| {
            self.end_pass(c, branch, Ending::Abandoned, common_src)
        })
    }

    /// `swl experiment abandon` for `c`'s start branch of `input` at `tip`,
    /// which starts the abandoned experiment `branch`: its open MR closed,
    /// then the branch deleted with a lease on `tip`, so that it is not
    /// merged later, and common's MR is no starting experiment.
    pub(crate) fn drop_start(
        &self,
        c: &Consumer,
        input: &str,
        branch: &str,
        tip: &str,
    ) -> Result<Step> {
        let name = &c.name;
        let cmd = self.lander.rerun();
        let start_branch = format!("{START_BRANCH_PREFIX}{input}");
        if let Some(info) = self.reader.open_pr_from(name, &c.branch, &start_branch)? {
            let mr = MrRef::new(name, info.number);
            self.report().introduce(&mr);
            let which = mr.link();
            let what = format!("close {which}, the start MR of {branch} in {input}");
            if !self.lander.act(&format!("close {which}"), &what)? {
                return Ok(Step::Planned(format!("delete {name}'s {start_branch}")));
            }
            match self.writer.close_pr(name, info.number)? {
                CloseOutcome::Closed => {
                    self.report().outcome(Tone::Good, format!("closed {which}"))
                }
                CloseOutcome::Refused(why) => {
                    return stop(
                        Waits::Owner,
                        format!(
                            "close {} on the forge (the forge refused: {why}); then rerun \
                             {cmd}, which deletes {start_branch}",
                            mr.mention()
                        ),
                    );
                }
            }
        }
        let what = format!(
            "delete {start_branch} on {} (with a lease on {})",
            c.remote,
            short(tip)
        );
        if !self
            .lander
            .act(&format!("delete {name}'s {start_branch}"), &what)?
        {
            return Ok(Step::Planned(format!("{name} is done")));
        }
        let lease = format!("--force-with-lease=refs/heads/{start_branch}:{tip}");
        let refname = format!("refs/heads/{start_branch}");
        let push = ["push", "--quiet", &lease, "--delete", &c.remote, &refname];
        if let Err(e) = git(&c.source, &push) {
            return match push_rejection(&format!("{e:#}")) {
                None => Err(e.context(format!("deleting {name}'s {start_branch}"))),
                Some(Rejection::Moved) => stop(
                    Waits::Nobody,
                    format!("{name}: {start_branch} moved since it was read; rerun {cmd}"),
                ),
                Some(Rejection::Refused(reason)) => stop(
                    Waits::Owner,
                    format!(
                        "{name}: delete {start_branch}: git -C {} push --delete {} \
                         {start_branch} (the push was refused: {reason})",
                        c.source.display(),
                        c.remote
                    ),
                ),
            };
        }
        self.report()
            .outcome(Tone::Good, format!("{name}: deleted {start_branch}"));
        Ok(Step::Done)
    }

    /// The start branches of `c` (not in its base) that start the
    /// experiment `branch`: `(input, tip)`.
    pub(crate) fn starts_of(&self, c: &Consumer, branch: &str) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        for (input, tip) in c.start_branches(&crate::ws_add::Fetcher::new(true))? {
            let lock = check::lock_at(&c.source, &tip)?;
            if lock
                .and_then(|l| locked_branch(self.config, &l, &input))
                .as_deref()
                == Some(branch)
            {
                out.push((input, tip));
            }
        }
        Ok(out)
    }

    /// What `c`'s end MR moves: its common inputs forward to the promoted
    /// rev (none when abandoned), and each of `inputs` to the idle slot:
    /// at the rev `common` gets, as `common`'s locked source, or following
    /// `common`.
    fn plan_end(
        &self,
        c: &Consumer,
        inputs: &[String],
        ending: Ending,
        common_src: &Path,
    ) -> Result<EndPlan> {
        let mut moves = Vec::new();
        let mut common = Vec::new();
        let mut idle = None;
        for i in &c.inputs {
            let moves_on = match ending {
                Ending::Promoted(target) => {
                    i.rev != target
                        && self.moves_forward(
                            c,
                            &i.name,
                            &i.rev,
                            target,
                            "the promoted",
                            common_src,
                        )
                }
                Ending::Abandoned => false,
            };
            let rev = match ending {
                Ending::Promoted(target) if moves_on => target,
                _ => &i.rev,
            };
            if moves_on {
                moves.push((i.name.clone(), i.locked.clone(), rev.to_string()));
                common.push(i.name.clone());
            }
            if idle.is_none() || i.name == COMMON_SET {
                idle = Some((i.locked.clone(), rev.to_string()));
            }
        }
        let (locked, idle_rev) =
            idle.ok_or_else(|| anyhow!("{}: no input of common to end the experiment at", c.name))?;
        let mut follows = Vec::new();
        if ending == Ending::Abandoned && c.switched(self.config) {
            follows = inputs.to_vec();
        } else {
            for input in inputs {
                moves.push((input.clone(), locked.clone(), idle_rev.clone()));
            }
        }
        Ok(EndPlan {
            moves,
            follows,
            idle_rev,
            common,
        })
    }

    /// One pass of [`Bumper::end_experiment`] (or abandon) on the base as
    /// read in `c`.
    fn end_pass(
        &self,
        c: &Consumer,
        branch: &str,
        ending: Ending,
        common_src: &Path,
    ) -> Result<Step> {
        let _span = tracing::debug_span!("end", name = %c.name).entered();
        let name = &c.name;
        let inputs = c.inputs_at(branch);
        let Some(first_input) = inputs.first() else {
            self.report().end(
                Tone::Good,
                format!("{name}: its base does not lock {branch} any more"),
            );
            return Ok(Step::Done);
        };
        let plan = self.plan_end(c, &inputs, ending, common_src)?;
        let mut names = plan.common.clone();
        names.extend(inputs.iter().cloned());
        let title = format!(
            "{}{branch}: {} at {}",
            ending.subject(),
            names.join(", "),
            short(&plan.idle_rev)
        );
        let sets = format!("{}:{SETS_FILE}", c.head);
        let sets = match git_ok(&c.source, &["cat-file", "-e", &sets]) {
            Some(_) => format!("; its {SETS_FILE} machines on them back to common"),
            None => String::new(),
        };
        let (verb, kind, own) = match ending {
            Ending::Promoted(_) => ("end", "end MR", "swl's end of the experiment"),
            Ending::Abandoned => (
                "abandonment",
                "abandon MR",
                "swl's abandonment of the experiment",
            ),
        };
        let push = format!(
            "push {name}'s {verb} of {branch} ({} at {}, {} {}{sets})",
            names.join(", "),
            short(&plan.idle_rev),
            inputs.join(", "),
            match plan.follows.is_empty() {
                true => "declared as common is",
                false => "following common",
            },
        );
        let said = match ending {
            Ending::Promoted(target) => format!(
                "Ends the experiment `{branch}`, promoted in swan-lake-common as {}",
                short(target)
            ),
            Ending::Abandoned => format!("Abandons the experiment `{branch}`"),
        };
        let end_branch = format!("{}{first_input}", ending.branch_prefix());
        let body = format!(
            "{said}: {}. Opened by `{}`, which updates `{end_branch}` (with a lease on the head \
             it read) while it has nothing but its own commit.",
            end_description(&plan, &inputs),
            self.lander.cmd
        );
        let current = |tip: &str| -> Result<bool> {
            let lock = crate::check::lock_at(&c.source, tip)?;
            Ok(lock.is_some_and(|l| {
                plan.moves
                    .iter()
                    .all(|(n, _, rev)| locked_rev(&l, n).as_deref() == Some(rev.as_str()))
                    && plan.follows.iter().all(|n| follows_common(&l, n))
            }))
        };
        let build = |scratch: &Scratch| self.build_end(c, scratch, branch, &inputs, &plan, &title);
        let mr = OwnedMr {
            branch: end_branch.clone(),
            prefix: ending.subject(),
            own,
            kind,
            title: title.clone(),
            body,
            push,
            merged: format!(
                "{name}: {} idle at {}",
                inputs.join(", "),
                short(&plan.idle_rev)
            ),
            current: &current,
            build: &build,
        };
        self.owned_mr(c, &mr)
    }

    /// The end commit in the scratch worktree of `c`'s base: `flake.nix`
    /// declaring `inputs` as `common` is, or following it (each URL replaced
    /// where it stands, the declarations evaluated again to check that
    /// nothing else changed), `common-sets.toml` (when there is one) with
    /// their machines on common, `flake.lock` relocked as `plan` says and
    /// held to the pin policy; the new HEAD. A `flake.nix` that this text
    /// edit cannot change so waits for anyone, to end the experiment there
    /// by hand.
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
            let edited = match plan.follows.contains(input) {
                true => {
                    flake_text::replace_attr(&text, input, ("url", url), ("follows", COMMON_SET))
                }
                false => flake_text::replace_url(&text, input, url, &idle_url),
            };
            match edited {
                Some(edited) => text = edited,
                None => return by_hand(flake_text::not_found(input, url)),
            }
        }
        fs::write(&path, &text).context("writing flake.nix")?;
        let after = nix.declarations(dir)?;
        for (input, decl) in &after {
            let mut want = decls.get(input).cloned();
            if inputs.contains(input)
                && let Some(w) = &mut want
            {
                if plan.follows.contains(input) {
                    *w = json!({ "follows": COMMON_SET });
                } else {
                    w["url"] = idle_url.as_str().into();
                }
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
        let bytes =
            relock_with(nix, dir, &c.lock, &plan.moves, &plan.follows).context("relocking")?;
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
        for input in &plan.follows {
            let old = locked_rev(&c.lock, input).unwrap_or_default();
            body.push(format!(
                "{input}: {} ({branch}) -> {} (follows common)",
                short(&old),
                short(&plan.idle_rev)
            ));
        }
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
    said.push(match plan.follows.is_empty() {
        true => format!(
            "declares {} as common is (the idle slot), locked at {rev}",
            inputs.join(", ")
        ),
        false => format!(
            "has {} follow common (the idle slot), at {rev}",
            inputs.join(", ")
        ),
    });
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
