//! `swl ci override`: passes the failed required checks of an MR, at the
//! commit it had when a trusted user added the label [`LABEL`]. For a
//! `pull_request_target` job on `labeled`.
//!
//! The label, sender and head commit come from the forge's event, so the MR's
//! author cannot forge them. The author does choose the names of the checks,
//! so those are printed on one line, and as code in the comment.

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::{
    ci::full_sha,
    ci_link::ci_event,
    forge::{FjWriter, ForgeReader, PrReader, PrState, StatusCheck},
    git::short,
    glob::Glob,
    mr_ref::MrRef,
    style::{self, Tone},
};

const CMD: &str = "swl ci override";

pub const LABEL: &str = "override-checks";

struct Labeled {
    label: String,
    user: String,
    /// The MR's head when the label was added.
    head: String,
    mr: MrRef,
}

impl Labeled {
    /// `None` for an event that adds no label.
    fn from_event(repo: &str, event: &Value) -> Result<Option<Self>> {
        // Forgejo sends `label_updated`; workflows call it `labeled`.
        let action = event["action"].as_str();
        if !matches!(action, Some("label_updated" | "labeled")) {
            return Ok(None);
        }
        let field = |path: &str| {
            let value = event.pointer(path).and_then(Value::as_str);
            value
                .map(str::to_string)
                .with_context(|| format!("no {path} in the CI event"))
        };
        let head = field("/pull_request/head/sha")?;
        if !full_sha(&head) {
            bail!("the head commit in the CI event is not a full SHA-1 commit ID");
        }
        let number = event
            .pointer("/pull_request/number")
            .and_then(Value::as_u64);
        Ok(Some(Self {
            label: field("/label/name")?,
            user: field("/sender/login")?,
            head,
            mr: MrRef::new(repo, number.context("the CI event is of no MR")?),
        }))
    }
}

/// The required checks that do not pass.
#[derive(Default, Debug, PartialEq, Eq)]
struct Blocking {
    failed: Vec<String>,
    pending: Vec<String>,
    /// Patterns that no check matches.
    missing: Vec<String>,
}

fn blocking(required: &[String], checks: &[StatusCheck]) -> Blocking {
    let globs: Vec<(&String, Glob)> = required
        .iter()
        .filter_map(|p| Some((p, Glob::parse(p)?)))
        .collect();
    let mut out = Blocking::default();
    for check in checks {
        if !globs.iter().any(|(_, g)| g.matches(&check.context)) {
            continue;
        }
        match check.state.as_str() {
            "success" | "skipped" => {}
            _ if check.pending() => out.pending.push(check.context.clone()),
            _ => out.failed.push(check.context.clone()),
        }
    }
    out.missing = globs
        .iter()
        .filter(|(_, g)| !checks.iter().any(|c| g.matches(&c.context)))
        .map(|(p, _)| p.to_string())
        .collect();
    out
}

/// What the comment says, and whether all was done.
struct Outcome {
    comment: String,
    done: bool,
}

fn refused(why: String) -> Result<Outcome> {
    Ok(Outcome {
        comment: format!("Checks not overridden: {why}."),
        done: false,
    })
}

fn one_line(name: &str) -> String {
    name.replace(char::is_control, " ")
}

fn listed(names: &[String]) -> String {
    let names: Vec<String> = names
        .iter()
        .map(|n| format!("`{}`", one_line(n).replace('`', "'")))
        .collect();
    names.join(", ")
}

fn warn(what: String) {
    style::tell(CMD, Tone::Warn, format!("warning: {what}"));
}

fn override_checks(
    reader: &ForgeReader,
    writer: &FjWriter,
    labeled: &Labeled,
    by: &[String],
) -> Result<Outcome> {
    let Labeled { user, head, mr, .. } = labeled;
    if !by.iter().any(|b| b.eq_ignore_ascii_case(user)) {
        return refused(format!("{user} may not do that"));
    }
    let pr = reader
        .pr(&mr.repo, mr.number)?
        .with_context(|| format!("{}: {}", mr.mention(), reader.not_found()))?;
    if pr.state != PrState::Open {
        return refused("the merge request is not open".into());
    }
    if pr.head_sha != *head {
        return refused(format!(
            "the label was added at {}, and the merge request is at {} now",
            short(head),
            short(&pr.head_sha)
        ));
    }
    let target = pr.base_ref.context("the MR has no target branch")?;
    let required = reader.required_checks(&mr.repo, &target)?;
    let checks = reader.all_status_checks(&mr.repo, head)?;
    let Blocking {
        failed,
        pending,
        missing,
    } = blocking(&required, &checks);

    let mut overridden = Vec::new();
    let mut kept = Vec::new();
    for context in failed {
        let name = one_line(&context);
        match writer.pass_check(&mr.repo, head, &context, &format!("overridden by {user}")) {
            Ok(()) => {
                style::say(CMD, Tone::Plain, format!("{}: overrode {name}", mr.link()));
                overridden.push(context);
            }
            Err(e) => {
                warn(format!("{}: could not override {name}: {e:#}", mr.link()));
                kept.push(context);
            }
        }
    }

    let at = short(head);
    let mut comment = match (overridden.is_empty(), kept.is_empty()) {
        (false, _) => format!(
            "Checks of {at} overridden by {user}: {}.",
            listed(&overridden)
        ),
        (true, true) => format!("No required check of {at} has failed."),
        (true, false) => format!("No check of {at} overridden."),
    };
    for (what, names) in [
        ("Failed to override", &kept),
        ("Still pending", &pending),
        ("Not reported yet", &missing),
    ] {
        if !names.is_empty() {
            comment.push_str(&format!(" {what}: {}.", listed(names)));
        }
    }
    Ok(Outcome {
        comment,
        done: kept.is_empty(),
    })
}

pub fn run(by: &[String]) -> Result<ExitCode> {
    let (repo, event) = ci_event()?;
    let labeled = Labeled::from_event(&repo, &event)?.filter(|l| l.label == LABEL);
    let Some(labeled) = labeled else {
        style::say(CMD, Tone::Plain, format!("the event does not add {LABEL}"));
        return Ok(ExitCode::SUCCESS);
    };
    let reader = ForgeReader::from_token_env()?;
    let writer = FjWriter::from_token_env()?;
    let mr = &labeled.mr;

    let result = override_checks(&reader, &writer, &labeled, by);
    let (comment, mut done) = match &result {
        Ok(o) => (o.comment.clone(), o.done),
        Err(_) => (
            "Checks not overridden: an error, see the log of the CI job.".into(),
            false,
        ),
    };
    style::say(
        CMD,
        Tone::Plain,
        format!("{}: {}", mr.link(), one_line(&comment)),
    );
    if let Err(e) = writer.comment(&mr.repo, mr.number, &comment) {
        warn(format!("{}: could not comment: {e:#}", mr.link()));
        done = false;
    }
    if let Err(e) = writer.remove_label(&mr.repo, mr.number, LABEL) {
        warn(format!("{}: could not remove {LABEL}: {e:#}", mr.link()));
        done = false;
    }
    result?;
    Ok(ExitCode::from(u8::from(!done)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(context: &str, state: &str) -> StatusCheck {
        StatusCheck {
            context: context.into(),
            state: state.into(),
        }
    }

    #[test]
    fn each_failed_check_of_a_required_pattern_blocks() {
        let strings = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let checks = [
            check("CI / build a (pull_request)", "failure"),
            check("CI / build b (pull_request)", "error"),
            check("CI / build c (pull_request)", "warning"),
            check("CI / build d (pull_request)", "success"),
            check("CI / build e (pull_request)", "skipped"),
            check("CI / build f (pull_request)", "pending"),
            check("lint", "failure"),
        ];
        let required = strings(&["*/ build * (pull_request)", "*/ landing"]);
        assert_eq!(
            blocking(&required, &checks),
            Blocking {
                failed: strings(&[
                    "CI / build a (pull_request)",
                    "CI / build b (pull_request)",
                    "CI / build c (pull_request)",
                ]),
                pending: strings(&["CI / build f (pull_request)"]),
                missing: strings(&["*/ landing"]),
            }
        );
        assert_eq!(blocking(&[], &checks), Blocking::default());
    }

    #[test]
    fn a_check_name_is_code_on_one_line() {
        assert_eq!(
            listed(&["a`\n::x::@b".into(), "c".into()]),
            "`a' ::x::@b`, `c`"
        );
    }

    #[test]
    fn only_an_event_that_adds_a_label_counts() {
        let mut event = serde_json::json!({
            "action": "label_updated",
            "label": { "name": LABEL },
            "sender": { "login": "owner" },
            "pull_request": { "number": 7, "head": { "sha": "a".repeat(40) } },
        });
        let labeled = Labeled::from_event("r", &event).unwrap().unwrap();
        assert_eq!((labeled.user.as_str(), labeled.mr.number), ("owner", 7));
        event["pull_request"]["head"]["sha"] = "../../x".into();
        assert!(Labeled::from_event("r", &event).is_err());
        event["action"] = "label_cleared".into();
        assert!(Labeled::from_event("r", &event).unwrap().is_none());
    }
}
