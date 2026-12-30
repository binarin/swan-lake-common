//! The consumer's MR of `swl experiment abandon`
//! ([`ConsumerMrs::abandon_experiment`]), from the swl-owned branch
//! `swl-experiment-abandon-<input>`: the inputs that ran the experiment
//! follow `common` again (the idle slot), and the machines of its
//! `common-sets.toml` that named them are back on `common`. Relocked as
//! `swl check` relocks and held to the pin policy.

use std::fs;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::{
    START_BRANCH_PREFIX,
    consumer_mr::{ConsumerMrs, OwnedMr},
};
use crate::{
    check,
    consumers::{Consumer, locked_branch},
    flake_text,
    forge::CloseOutcome,
    git::{Scratch, git, git_ok, short},
    mr_ref::MrRef,
    pin_policy,
    relock::{follows_common, locked_rev, relock_with},
    status::Waits,
    step::{Rejection, Step, push_rejection, stop},
    style::Tone,
    ws_add::Fetcher,
};

/// The branch of a consumer's MR abandoning an experiment, then the input.
const ABANDON_BRANCH_PREFIX: &str = "swl-experiment-abandon-";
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

impl ConsumerMrs<'_> {
    /// `swl experiment abandon` for a consumer whose base locks the
    /// experiment `branch`: its MR making the inputs that run it follow
    /// `common` again.
    pub(crate) fn abandon_experiment(&self, first: &Consumer, branch: &str) -> Result<Step> {
        self.restarting(first, &|c| self.abandon_pass(c, branch))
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
        let cmd = self.steps.rerun();
        let start_branch = format!("{START_BRANCH_PREFIX}{input}");
        if let Some(info) = self.reader.open_pr_from(name, &c.branch, &start_branch)? {
            let mr = MrRef::new(name, info.number);
            self.report().introduce(&mr);
            let which = mr.link();
            let what = format!("close {which}, the start MR of {branch} in {input}");
            if !self.steps.act(&format!("close {which}"), &what)? {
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
            .steps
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
        for (input, tip) in c.start_branches(&Fetcher::new(true))? {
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

    /// One pass of [`ConsumerMrs::abandon_experiment`] on the base as read in
    /// `c`.
    fn abandon_pass(&self, c: &Consumer, branch: &str) -> Result<Step> {
        let _span = tracing::debug_span!("abandon", name = %c.name).entered();
        let name = &c.name;
        let inputs = c.inputs_at(branch);
        let Some(first_input) = inputs.first() else {
            self.report().end(
                Tone::Good,
                format!("{name}: its base does not lock {branch} any more"),
            );
            return Ok(Step::Done);
        };
        let common = c
            .inputs
            .iter()
            .find(|i| i.name == COMMON_SET)
            .ok_or_else(|| anyhow!("{name}: no input {COMMON_SET} for {branch}'s to follow"))?;
        let (names, at) = (inputs.join(", "), short(&common.rev));
        let title = format!("{ABANDON_SUBJECT}{branch}: {names} at {at}");
        let sets = format!("{}:{SETS_FILE}", c.head);
        let sets = match git_ok(&c.source, &["cat-file", "-e", &sets]) {
            Some(_) => format!("; its {SETS_FILE} machines on them back to common"),
            None => String::new(),
        };
        let abandon_branch = format!("{ABANDON_BRANCH_PREFIX}{first_input}");
        let current = |tip: &str| -> Result<bool> {
            let lock = check::lock_at(&c.source, tip)?;
            Ok(lock.is_some_and(|l| inputs.iter().all(|n| follows_common(&l, n))))
        };
        let build = |scratch: &Scratch| self.build_abandon(c, scratch, branch, &inputs, &title);
        let mr = OwnedMr {
            branch: abandon_branch.clone(),
            prefix: ABANDON_SUBJECT,
            own: "swl's abandonment of the experiment",
            kind: "abandon MR",
            title: title.clone(),
            body: format!(
                "Abandons the experiment `{branch}`: has {names} follow common (the idle slot), \
                 at {at}, sets the machines of {SETS_FILE} on it back to common. Opened by \
                 `{}`, which updates `{abandon_branch}` (with a lease on the head it read) while \
                 it has nothing but its own commit.",
                self.steps.cmd
            ),
            push: format!(
                "push {name}'s abandonment of {branch} ({names} at {at}, following common{sets})"
            ),
            current: &current,
            build: &build,
        };
        self.owned_mr(c, &mr)
    }

    /// The abandon commit in the scratch worktree of `c`'s base: `flake.nix`
    /// with `inputs` following `common` (each URL replaced where it stands,
    /// the declarations evaluated again to check that nothing else changed),
    /// `common-sets.toml` (when there is one) with their machines on common,
    /// `flake.lock` relocked so and held to the pin policy; the new HEAD. A
    /// `flake.nix` that this text edit cannot change so waits for anyone.
    fn build_abandon(
        &self,
        c: &Consumer,
        scratch: &Scratch,
        branch: &str,
        inputs: &[String],
        subject: &str,
    ) -> Result<Result<String, Step>> {
        let nix = self.nix()?;
        let dir = &scratch.dir;
        let name = &c.name;
        let by_hand = |why: String| {
            stop(
                Waits::Anyone,
                format!(
                    "{name}: {why}; abandon {branch} there by hand, then rerun {}",
                    self.steps.rerun()
                ),
            )
            .map(Err)
        };
        let decls = nix.declarations(dir)?;
        let path = dir.join("flake.nix");
        let mut text = fs::read_to_string(&path).context("reading flake.nix")?;
        for input in inputs {
            let Some(url) = declared_url(&decls, input) else {
                return by_hand(format!(
                    "flake.nix does not declare {input}'s url as a string"
                ));
            };
            let edited =
                flake_text::replace_attr(&text, input, ("url", url), ("follows", COMMON_SET));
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
                *w = json!({ "follows": COMMON_SET });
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
        let bytes = relock_with(nix, dir, &c.lock, &[], inputs).context("relocking")?;
        let new: Value = serde_json::from_slice(&bytes)?;
        pin_policy::check(&after, &new, &|url| nix.parse_flake_ref(url))
            .context("the abandonment's flake.lock breaks the common pin policy")?;
        fs::write(dir.join("flake.lock"), &bytes).context("writing flake.lock")?;
        let mut body: Vec<String> = inputs
            .iter()
            .map(|input| {
                let old = locked_rev(&c.lock, input).unwrap_or_default();
                format!("{input}: {} ({branch}) -> follows common", short(&old))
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
