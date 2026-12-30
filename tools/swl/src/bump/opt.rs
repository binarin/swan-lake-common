//! The consumer MRs that opt machines in to an experiment, or out of it,
//! for `swl experiment start` and `swl experiment opt-in`/`opt-out`; each
//! one commit from a swl-owned branch ([`Bumper::owned_mr`]).
//!
//! - Start ([`Bumper::start_experiment`]), from
//!   `swl-experiment-start-<input>`: the idle slot `<input>` declared at the
//!   experiment's branch (its URL from the idle one's, or from `common`'s
//!   when it follows that: the same source, the ref replaced), locked at the
//!   branch's head as `swl check` relocks, and the named machines'
//!   `common-sets.toml` lines set to `<input>`.
//! - Opt-in and opt-out ([`Bumper::opt_machines`]), from
//!   `swl-experiment-opt-in-<input>` or `swl-experiment-opt-out-<input>`:
//!   the machines' lines alone, to `<input>` or back to `common`.

use std::fs;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::{
    Bumper, Consumer, SETS_FILE, Scratch, base_branch,
    end::{COMMON_SET, declared_url},
    locked_branch, locked_rev,
    owned::OwnedMr,
    relock,
};
use crate::{
    check,
    experiment::START_BRANCH_PREFIX,
    flake_text,
    git::{git, git_ok, short},
    land::{Step, stop},
    pin_policy,
    status::Waits,
    style::Tone,
};

/// The subject (and MR title) of a start commit starts so.
const START_SUBJECT: &str = "swl: start experiment ";
/// The branch of an opt-in MR is this, then the input.
const OPT_IN_BRANCH_PREFIX: &str = "swl-experiment-opt-in-";
/// The branch of an opt-out MR is this, then the input.
const OPT_OUT_BRANCH_PREFIX: &str = "swl-experiment-opt-out-";
/// The subject (and MR title) of an opt-in commit starts so.
const OPT_IN_SUBJECT: &str = "swl: opt in to ";
/// The subject (and MR title) of an opt-out commit starts so.
const OPT_OUT_SUBJECT: &str = "swl: opt out of ";

/// Which way machines go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opt {
    /// To the experiment input.
    In,
    /// Back to `common`, those on the experiment input.
    Out,
}

/// `text` (a `common-sets.toml`, `<machine> = "<set>"`) with each of
/// `machines` on `input` (`Opt::In`), or each of them on `input` back on
/// `common` (`Opt::Out`), the comments and layout kept; and the machines
/// whose line changed. An error naming the machines that have no line.
pub(crate) fn set_machines(
    text: &str,
    machines: &[String],
    opt: Opt,
    input: &str,
) -> Result<(String, Vec<String>)> {
    let mut doc: toml_edit::DocumentMut = text.parse().context("parsing it")?;
    let unknown: Vec<&str> = machines
        .iter()
        .filter(|m| doc.get(m).and_then(|i| i.as_str()).is_none())
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        bail!(
            "no machine {} in it (each machine has a line <machine> = \"<set>\")",
            unknown.join(", ")
        );
    }
    let mut moved = Vec::new();
    for machine in machines {
        let Some(value) = doc.get_mut(machine).and_then(|i| i.as_value_mut()) else {
            continue;
        };
        let to = match (opt, value.as_str()) {
            (Opt::In, Some(set)) if set != input => input,
            (Opt::Out, Some(set)) if set == input => COMMON_SET,
            _ => continue,
        };
        let decor = value.decor().clone();
        *value = toml_edit::Value::from(to);
        *value.decor_mut() = decor;
        if !moved.contains(machine) {
            moved.push(machine.clone());
        }
    }
    Ok((doc.to_string(), moved))
}

/// `url`, the declaration of an idle slot or of the `common` it follows,
/// at `branch` instead: the same source with its ref replaced, as
/// `github:<owner>/<repo>/<branch>` (a `?ref=` for a branch with a slash)
/// or a `ref` query parameter; `None` for a URL pinned to a rev or with a
/// fragment. The caller checks what nix parses it as.
pub(crate) fn retarget_url(url: &str, branch: &str) -> Option<String> {
    if url.contains('#') {
        return None;
    }
    let (base, query) = match url.split_once('?') {
        Some((b, q)) => (b, q),
        None => (url, ""),
    };
    let mut params: Vec<&str> = query.split('&').filter(|p| !p.is_empty()).collect();
    if params.iter().any(|p| p.starts_with("rev=")) {
        return None;
    }
    let had_ref = params.iter().any(|p| p.starts_with("ref="));
    params.retain(|p| !p.starts_with("ref="));
    let mut base = base.to_string();
    let mut in_path = false;
    if let Some(rest) = base.strip_prefix("github:") {
        let parts: Vec<&str> = rest.split('/').collect();
        match parts.as_slice() {
            [owner, repo] | [owner, repo, _] => {
                in_path = !had_ref && !branch.contains('/');
                base = match in_path {
                    true => format!("github:{owner}/{repo}/{branch}"),
                    false => format!("github:{owner}/{repo}"),
                };
            }
            _ => return None,
        }
    }
    let ref_param = format!("ref={branch}");
    if !in_path {
        params.push(&ref_param);
    }
    Some(match params.is_empty() {
        true => base,
        false => format!("{base}?{}", params.join("&")),
    })
}

/// `machines` moved (as [`set_machines`]) in the `common-sets.toml` of the
/// worktree `dir`, written back; its new text, `None` without the file.
fn edit_sets(
    dir: &std::path::Path,
    machines: &[String],
    opt: Opt,
    input: &str,
) -> Result<Option<String>> {
    let path = dir.join(SETS_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let old = fs::read_to_string(&path).with_context(|| format!("reading {SETS_FILE}"))?;
    let (new, _) =
        set_machines(&old, machines, opt, input).with_context(|| format!("editing {SETS_FILE}"))?;
    fs::write(&path, &new).with_context(|| format!("writing {SETS_FILE}"))?;
    Ok(Some(new))
}

/// Commits `files` in the scratch worktree `dir` with `subject` and
/// `body`, without the source's hooks; the new HEAD.
fn commit(dir: &std::path::Path, subject: &str, body: &str, files: &[&str]) -> Result<String> {
    let mut args = vec![
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--quiet",
        "--no-verify",
        "-m",
        subject,
        "-m",
        body,
        "--",
    ];
    args.extend(files.iter().copied());
    git(dir, &args)?;
    git(dir, &["rev-parse", "HEAD"])
}

/// Whether two texts of a file are the same but for trailing whitespace
/// (which `git show` drops).
fn same_text(a: Option<&str>, b: Option<&str>) -> bool {
    a.map(str::trim_end) == b.map(str::trim_end)
}

/// The consumer's `common-sets.toml` at `rev` (without its trailing
/// newline), `None` without one.
fn sets_at(c: &Consumer, rev: &str) -> Result<Option<String>> {
    let spec = format!("{rev}:{SETS_FILE}");
    match git_ok(&c.source, &["cat-file", "-e", &spec]) {
        Some(_) => git(&c.source, &["show", &spec]).map(Some),
        None => Ok(None),
    }
}

impl Bumper<'_> {
    /// `swl experiment start`'s MR in `first`: its idle slot `input`
    /// (declared at common's `promoted` branch) retargeted to the
    /// experiment `branch` at `head`, and `machines` on it; started over
    /// when its base moves before a write.
    pub(crate) fn start_experiment(
        &self,
        first: &Consumer,
        input: &str,
        branch: &str,
        head: &str,
        promoted: &str,
        machines: &[String],
    ) -> Result<Step> {
        self.restarting(first, &|c| {
            self.start_pass(c, input, branch, head, promoted, machines)
        })
    }

    /// `swl experiment opt-in` (or `opt-out`) in `first`: its MR moving
    /// `machines` on `input`, a running experiment of its base, or back to
    /// common; nothing when they are so already.
    pub(crate) fn opt_machines(
        &self,
        first: &Consumer,
        input: &str,
        promoted: &str,
        machines: &[String],
        opt: Opt,
    ) -> Result<Step> {
        self.restarting(first, &|c| self.opt_pass(c, input, promoted, machines, opt))
    }

    /// The start branch of `c`'s `input` (not in its base) when it starts
    /// an experiment other than `branch`: its tip, and the branch it starts.
    pub(crate) fn other_start(
        &self,
        c: &Consumer,
        input: &str,
        branch: &str,
        promoted: &str,
    ) -> Result<Option<(String, String)>> {
        for (i, tip) in c.start_branches(&crate::ws_add::Fetcher::new(true))? {
            if i != input {
                continue;
            }
            let other = check::lock_at(&c.source, &tip)?
                .and_then(|l| locked_branch(self.config, &l, input))
                .filter(|b| b != branch && b != promoted);
            if let Some(other) = other {
                return Ok(Some((tip, other)));
            }
        }
        Ok(None)
    }

    /// One pass of [`Bumper::start_experiment`] on the base as read in `c`.
    fn start_pass(
        &self,
        c: &Consumer,
        input: &str,
        branch: &str,
        head: &str,
        promoted: &str,
        machines: &[String],
    ) -> Result<Step> {
        let _span = tracing::debug_span!("start", name = %c.name).entered();
        let name = &c.name;
        let cmd = self.lander.rerun();
        match c.next_branch(input) {
            _ if c.idle(self.config, input, promoted) => {}
            Some(b) if b == branch && machines.is_empty() => {
                self.report()
                    .end(Tone::Good, format!("{name}: {input} runs {branch} already"));
                return Ok(Step::Done);
            }
            Some(b) if b == branch => {
                return self.opt_pass(c, input, promoted, machines, Opt::In);
            }
            Some(b) => {
                return stop(
                    Waits::Anyone,
                    format!(
                        "{name}: {input} runs {b} now, not idle; start {branch} in another \
                         slot (--input common-next-<label>), then rerun {cmd}"
                    ),
                );
            }
            None => bail!("{name}: its base declares no {input} at a branch of common"),
        }
        let start_branch = format!("{START_BRANCH_PREFIX}{input}");
        if let Some((tip, other)) = self.other_start(c, input, branch, promoted)? {
            return stop(
                Waits::Anyone,
                format!(
                    "{name}: {start_branch} at {} starts {other} in {input}: abandon that one \
                     first (swl experiment abandon {other}), or start {branch} in another slot \
                     (--input common-next-<label>); then rerun {cmd}",
                    short(&tip)
                ),
            );
        }
        let old_sets = sets_at(c, &c.head)?;
        let new_sets = match &old_sets {
            Some(text) => Some(
                set_machines(text, machines, Opt::In, input)
                    .with_context(|| format!("{name}'s {SETS_FILE}"))?
                    .0,
            ),
            None if machines.is_empty() => None,
            None => bail!("{name} has no {SETS_FILE}, which the machines' opt-ins are in"),
        };
        let on: Vec<String> = match &new_sets {
            Some(text) => super::machines_on(text, input)?,
            None => Vec::new(),
        };
        let mut title = format!("{START_SUBJECT}{branch}: {input} at {}", short(head));
        let mut push = format!(
            "push {name}'s start of {branch} ({input} declared at {branch}, locked at {}",
            short(head)
        );
        if !on.is_empty() {
            title.push_str(&format!(", for {}", on.join(", ")));
            push.push_str(&format!("; {SETS_FILE}: {} on it", on.join(", ")));
        }
        push.push(')');
        let body = format!(
            "Starts the experiment `{branch}` of swan-lake-common: declares {input}, the idle \
             slot, at `{branch}`, locked at {}{}. Opened by `{}`, which updates \
             `{start_branch}` (with a lease on the head it read) while it has nothing but its \
             own commit.",
            short(head),
            match on.is_empty() {
                true => String::new(),
                false => format!(", and sets {} on it in {SETS_FILE}", on.join(", ")),
            },
            self.lander.cmd
        );
        let current = |tip: &str| -> Result<bool> {
            let Some(lock) = check::lock_at(&c.source, tip)? else {
                return Ok(false);
            };
            Ok(
                locked_branch(self.config, &lock, input).as_deref() == Some(branch)
                    && locked_rev(&lock, input).as_deref() == Some(head)
                    && same_text(sets_at(c, tip)?.as_deref(), new_sets.as_deref()),
            )
        };
        let build =
            |scratch: &Scratch| self.build_start(c, scratch, input, branch, head, machines, &title);
        let mr = OwnedMr {
            branch: start_branch.clone(),
            prefix: START_SUBJECT,
            own: "swl's start of an experiment",
            kind: "start MR",
            title: title.clone(),
            body,
            push,
            merged: format!("{name}: {input} runs {branch} at {}", short(head)),
            current: &current,
            build: &build,
        };
        self.owned_mr(c, &mr)
    }

    /// The start commit in the scratch worktree of `c`'s base: `flake.nix`
    /// declaring `input` at `branch` (its URL string replaced where it
    /// stands, the declarations evaluated again to check that nothing else
    /// changed), `flake.lock` relocked with it at `head` and held to the
    /// pin policy, `machines` on it in `common-sets.toml` (when there is
    /// one); the new HEAD. A `flake.nix`
    /// that this text edit cannot change so waits for anyone.
    #[allow(clippy::too_many_arguments)]
    fn build_start(
        &self,
        c: &Consumer,
        scratch: &Scratch,
        input: &str,
        branch: &str,
        head: &str,
        machines: &[String],
        subject: &str,
    ) -> Result<Result<String, Step>> {
        let nix = self.nix()?;
        let dir = &scratch.dir;
        let name = &c.name;
        let by_hand = |why: String| {
            stop(
                Waits::Anyone,
                format!(
                    "{name}: {why}; declare {input} at {branch} there by hand (an MR), then rerun \
                     {}",
                    self.lander.rerun()
                ),
            )
            .map(Err)
        };
        let decls = nix.declarations(dir)?;
        let follows = decls
            .get(input)
            .is_some_and(pin_policy::is_idle_declaration);
        let source = if follows { COMMON_SET } else { input };
        let Some(url) = declared_url(&decls, source).map(str::to_string) else {
            return by_hand(format!(
                "flake.nix does not declare {source}'s url as a string"
            ));
        };
        let Some(new_url) = retarget_url(&url, branch) else {
            return by_hand(format!(
                "{source}'s url {url:?} cannot be moved to a branch"
            ));
        };
        let mut want = nix.parse_flake_ref(&url)?;
        if let Some(o) = want.as_object_mut() {
            o.remove("rev");
        }
        want["ref"] = branch.into();
        let parsed = nix.parse_flake_ref(&new_url)?;
        if parsed != want {
            return by_hand(format!(
                "{new_url:?}, {input}'s url at {branch}, is {parsed}, not {want}"
            ));
        }
        let path = dir.join("flake.nix");
        let mut text = fs::read_to_string(&path).context("reading flake.nix")?;
        let edited = match follows {
            true => {
                flake_text::replace_attr(&text, input, ("follows", COMMON_SET), ("url", &new_url))
            }
            false => flake_text::replace_url(&text, input, &url, &new_url),
        };
        let Some(edited) = edited else {
            return by_hand(match follows {
                true => format!(
                    "flake.nix does not have follows = \"{COMMON_SET}\" once, nor once on a line \
                     that names {input}"
                ),
                false => flake_text::not_found(input, &url),
            });
        };
        text = edited;
        fs::write(&path, &text).context("writing flake.nix")?;
        let after = nix.declarations(dir)?;
        for (i, decl) in &after {
            let mut want = decls.get(i).cloned();
            if i == input
                && let Some(w) = &mut want
            {
                if follows {
                    *w = json!({});
                }
                w["url"] = new_url.as_str().into();
            }
            if Some(decl) != want.as_ref() {
                return by_hand(format!(
                    "the edit of flake.nix changed the declaration of {i}: {decl}"
                ));
            }
        }
        if after.len() != decls.len() {
            return by_hand("the edit of flake.nix changed which inputs it declares".into());
        }
        let key = crate::lock_change::resolve_path(&c.lock, input)
            .map_err(|e| anyhow!("{name}: {input}: {e}"))?;
        let mut locked = c.lock["nodes"][&key]["locked"].clone();
        if locked.get("ref").is_some() {
            locked["ref"] = branch.into();
        }
        let moves = vec![(input.to_string(), locked, head.to_string())];
        let bytes = relock(nix, dir, &c.lock, &moves).context("relocking")?;
        let new: Value = serde_json::from_slice(&bytes)?;
        pin_policy::check(&after, &new, &|u| nix.parse_flake_ref(u))
            .context("the start's flake.lock breaks the common pin policy")?;
        fs::write(dir.join("flake.lock"), &bytes).context("writing flake.lock")?;
        let old = locked_rev(&c.lock, input).unwrap_or_default();
        let mut body = vec![format!(
            "{input}: {} ({}) -> {} ({branch})",
            short(&old),
            c.next_branch(input).unwrap_or(COMMON_SET),
            short(head)
        )];
        let mut files = vec!["flake.nix", "flake.lock"];
        if let Some(sets) = edit_sets(dir, machines, Opt::In, input)? {
            files.push(SETS_FILE);
            let on = super::machines_on(&sets, input)?;
            if !on.is_empty() {
                body.push(format!("{SETS_FILE}: {} on {input}", on.join(", ")));
            }
        }
        commit(dir, subject, &body.join("\n"), &files).map(Ok)
    }

    /// One pass of [`Bumper::opt_machines`] on the base as read in `c`.
    fn opt_pass(
        &self,
        c: &Consumer,
        input: &str,
        promoted: &str,
        machines: &[String],
        opt: Opt,
    ) -> Result<Step> {
        let _span = tracing::debug_span!("opt", name = %c.name).entered();
        let name = &c.name;
        let master = base_branch(self.config.base_for(super::COMMON_REPO));
        let Some(branch) = c
            .next_branch(input)
            .filter(|b| *b != promoted && *b != master)
        else {
            bail!(
                "{name}: {input} is not a running experiment (its base does not lock it at an \
                 experiment's branch of common)"
            );
        };
        let Some(old) = sets_at(c, &c.head)? else {
            bail!("{name} has no {SETS_FILE}, which the machines' opt-ins are in");
        };
        let (new, moved) = set_machines(&old, machines, opt, input)
            .with_context(|| format!("{name}'s {SETS_FILE}"))?;
        if moved.is_empty() {
            let how = match opt {
                Opt::In => format!("on {input}"),
                Opt::Out => format!("not on {input}"),
            };
            self.report().end(
                Tone::Good,
                format!(
                    "{name}: {} {how} in {SETS_FILE} already",
                    machines.join(", ")
                ),
            );
            return Ok(Step::Done);
        }
        let (prefix, subject, verb, to) = match opt {
            Opt::In => (OPT_IN_BRANCH_PREFIX, OPT_IN_SUBJECT, "opt-in", input),
            Opt::Out => (
                OPT_OUT_BRANCH_PREFIX,
                OPT_OUT_SUBJECT,
                "opt-out",
                COMMON_SET,
            ),
        };
        let opt_branch = format!("{prefix}{input}");
        let title = format!("{subject}{input} ({branch}): {}", moved.join(", "));
        let body = format!(
            "Sets {} to {to} in {SETS_FILE} ({input} runs `{branch}`). Opened by `{}`, which \
             updates `{opt_branch}` (with a lease on the head it read) while it has nothing but \
             its own commit.",
            moved.join(", "),
            self.lander.cmd
        );
        let current =
            |tip: &str| -> Result<bool> { Ok(same_text(sets_at(c, tip)?.as_deref(), Some(&new))) };
        let build = |scratch: &Scratch| -> Result<Result<String, Step>> {
            edit_sets(&scratch.dir, machines, opt, input)?;
            let body = format!("{SETS_FILE}: {} on {to}", moved.join(", "));
            commit(&scratch.dir, &title, &body, &[SETS_FILE]).map(Ok)
        };
        let mr = OwnedMr {
            branch: opt_branch.clone(),
            prefix: subject,
            own: match opt {
                Opt::In => "swl's opt-in",
                Opt::Out => "swl's opt-out",
            },
            kind: match opt {
                Opt::In => "opt-in MR",
                Opt::Out => "opt-out MR",
            },
            title: title.clone(),
            body,
            push: format!(
                "push {name}'s {verb} ({SETS_FILE}: {} on {to})",
                moved.join(", ")
            ),
            merged: format!("{name}: {} on {to}", moved.join(", ")),
            current: &current,
            build: &build,
        };
        self.owned_mr(c, &mr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETS: &str = "# The common set of every machine.\n\
                        alpha = \"common\"\n\
                        beta = \"common-next\" # tried first\n\
                        gamma = \"common-next-x\"\n";

    #[test]
    fn machines_opt_in_and_out_with_the_comments_kept() {
        let s = |v: &[&str]| v.iter().map(|m| m.to_string()).collect::<Vec<_>>();
        let (text, moved) =
            set_machines(SETS, &s(&["alpha", "beta"]), Opt::In, "common-next").unwrap();
        assert_eq!(moved, ["alpha"]);
        assert_eq!(
            text,
            SETS.replace("alpha = \"common\"", "alpha = \"common-next\"")
        );
        let (text, moved) =
            set_machines(SETS, &s(&["beta", "gamma"]), Opt::Out, "common-next").unwrap();
        assert_eq!(moved, ["beta"]);
        assert_eq!(
            text,
            SETS.replace("beta = \"common-next\" #", "beta = \"common\" #")
        );
        let e =
            set_machines(SETS, &s(&["beta", "omega", "psi"]), Opt::In, "common-next").unwrap_err();
        assert!(
            format!("{e:#}").contains("no machine omega, psi in it"),
            "{e:#}"
        );
    }

    #[test]
    fn an_idle_slot_url_moves_to_the_branch() {
        let at = |u: &str, b: &str| retarget_url(u, b);
        assert_eq!(
            at(
                "github:binarin/swan-lake-common/swan-lake-current",
                "sl-0147-x"
            )
            .as_deref(),
            Some("github:binarin/swan-lake-common/sl-0147-x")
        );
        assert_eq!(
            at("github:binarin/swan-lake-common/swan-lake-current", "exp/x").as_deref(),
            Some("github:binarin/swan-lake-common?ref=exp/x")
        );
        assert_eq!(
            at("github:binarin/swan-lake-common", "x").as_deref(),
            Some("github:binarin/swan-lake-common/x")
        );
        assert_eq!(
            at("git+file:///f/swan-lake-common?ref=current", "x").as_deref(),
            Some("git+file:///f/swan-lake-common?ref=x")
        );
        assert_eq!(
            at("git+https://h/swan-lake-common?dir=a&ref=current", "x").as_deref(),
            Some("git+https://h/swan-lake-common?dir=a&ref=x")
        );
        assert_eq!(
            at("git+https://h/swan-lake-common", "x").as_deref(),
            Some("git+https://h/swan-lake-common?ref=x")
        );
        assert_eq!(at("git+https://h/c?rev=0123", "x"), None);
        assert_eq!(at("github:a/b/c/d", "x"), None);
    }
}
