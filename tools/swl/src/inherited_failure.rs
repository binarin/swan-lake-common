//! Whether an open MR's failing CI failed in builds that the MR did not
//! change: each failing job is a CI matrix entry whose derivation at the
//! MR head is the one at its merge base with the base branch. Such a
//! failure is the base's (fixed, or being fixed, there), and `swl refresh`
//! is the step, not a fix in the MR.
//!
//! The consumers' MR workflows title each matrix job by the entry's label,
//! and Forgejo puts the job's matrix values after it in the status
//! context: `<workflow> / t:swl (map[label:t:swl name:test-swl])
//! (pull_request)`. The `name` there is the entry of
//! `ciMatrix.<system>`. Any other failing job (`swl check`, `nix flake
//! check`, a format check), a context without a usable name, or an
//! evaluation that fails leaves the failure the MR's.
//!
//! Each derivation is evaluated by its own nix process: an entry may be a
//! whole system, and nix keeps every configuration it evaluates until it
//! exits. The MR head is evaluated with the inputs that CI overrides by its
//! `swl.toml` (the MRs' heads), its merge base without overrides: the base
//! branch never has a `swl.toml`.

use std::{path::Path, sync::OnceLock};

use crate::{
    ci::manifest_overrides,
    forge::PrReader,
    git::{git, git_ok, short},
    manifest::{MANIFEST_FILE, Manifest},
    memo::Memo,
    mr_ref::MrRef,
    nix::Nix,
    shim::OverrideArgs,
    style::{self, Tone},
};

/// The system whose `ciMatrix` the MR workflows build.
const CI_SYSTEM: &str = "x86_64-linux";

/// The matrix entry of a CI job's status context: the `name` of the
/// matrix values Forgejo puts after the job's title; `None` for a job that
/// is no matrix entry, or a name that is no plain attribute name.
pub fn matrix_entry(context: &str) -> Option<&str> {
    // Without the event, `(pull_request)`, the context ends with the values.
    let (job, _event) = context.strip_suffix(')')?.rsplit_once(" (")?;
    let values = job.strip_suffix("])")?;
    let (_, values) = values.rsplit_once("(map[")?;
    // Go prints a map's keys sorted: `name` comes after `label` (and the
    // gate's `gateResult`), so it is the last field.
    let name = match values.rsplit_once(" name:") {
        Some((_, name)) => name,
        None => values.strip_prefix("name:")?,
    };
    let plain = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    plain.then_some(name)
}

/// A status state that fails the combined status: not `success`, and
/// finished.
fn failing(state: &str) -> bool {
    !matches!(state, "success" | "pending" | "")
}

/// `ciMatrix.<system>.<entry>.drvPath` of the flake in `dir` at `rev`,
/// with `overrides`; kept for the run, as several rows of one change may
/// ask for the same MR.
fn drv_path(
    nix: &Nix,
    dir: &Path,
    rev: &str,
    overrides: &OverrideArgs,
    entry: &str,
) -> Result<String, String> {
    type Key = (String, OverrideArgs, String);
    static DRVS: OnceLock<Memo<Key, Result<String, String>>> = OnceLock::new();
    let flake = format!("git+file://{}?rev={rev}", dir.display());
    DRVS.get_or_init(Memo::default).get_or(
        (flake.clone(), overrides.clone(), entry.to_string()),
        || {
            let attr = format!("{flake}#ciMatrix.{CI_SYSTEM}.{entry}.drvPath");
            let mut args = vec!["eval", "--raw", "--no-write-lock-file", &attr];
            for (input, url) in overrides {
                args.extend(["--override-input", input, url]);
            }
            nix.run(&args)
                .map(|out| out.trim().to_string())
                .map_err(|e| format!("{e:#}"))
        },
    )
}

/// The `--override-input` arguments CI builds `rev` with: its `swl.toml`
/// entries' MR heads; none without a `swl.toml`.
fn overrides_at(dir: &Path, rev: &str, reader: &dyn PrReader) -> Result<OverrideArgs, String> {
    let file = format!("{rev}:{MANIFEST_FILE}");
    if git_ok(dir, &["cat-file", "-e", &file]).is_none() {
        return Ok(Vec::new());
    }
    let text = git(dir, &["show", &file]).map_err(|e| format!("{e:#}"))?;
    let manifest = Manifest::parse(&text).map_err(|e| format!("{e:#}"))?;
    manifest_overrides(&manifest, reader).map_err(|errors| errors.join("; "))
}

/// The failing CI matrix entries of the open MR `mr` at `head`, when every
/// failing job is one and each builds the same derivation as at the merge
/// base of `head` and `base` in `dir`; `None` otherwise, or when anything
/// needed cannot be read. Says on stderr what it evaluates.
pub fn inherited(
    nix: &Nix,
    reader: &dyn PrReader,
    dir: &Path,
    base: &str,
    mr: &MrRef,
    head: &str,
) -> Option<Vec<String>> {
    let checks = reader.status_checks(&mr.repo, head).ok()??;
    let mut entries = Vec::new();
    for check in checks.iter().filter(|c| failing(&c.state)) {
        entries.push(matrix_entry(&check.context)?.to_string());
    }
    if entries.is_empty() {
        return None;
    }
    entries.sort();
    entries.dedup();
    git_ok(dir, &["cat-file", "-e", &format!("{head}^{{commit}}")])?;
    let merge_base = git_ok(dir, &["merge-base", head, base])?;
    let overrides = overrides_at(dir, head, reader).ok()?;
    for entry in &entries {
        style::tell(
            "swl status",
            Tone::Plain,
            format!(
                "{}: CI failing in {entry}: comparing its build at {} with its merge base {}",
                mr.mention(),
                short(head),
                short(&merge_base)
            ),
        );
        let at_head = drv_path(nix, dir, head, &overrides, entry).ok()?;
        let at_base = drv_path(nix, dir, &merge_base, &Vec::new(), entry).ok()?;
        if at_head != at_base {
            return None;
        }
    }
    Some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_matrix_jobs_context_names_its_entry() {
        let of = matrix_entry;
        assert_eq!(
            of(
                "Swan Lake Common MR checks / t:swl (map[label:t:swl name:test-swl]) (pull_request)"
            ),
            Some("test-swl")
        );
        assert_eq!(
            of(
                "checks / d:system:raum (map[label:d:system:raum name:deploy-system-raum]) \
                (pull_request)"
            ),
            Some("deploy-system-raum")
        );
        assert_eq!(
            of(
                "c / t:swl gate result (map[gateResult:true label:t:swl gate result \
                name:__swl_gate_result]) (pull_request)"
            ),
            Some("__swl_gate_result")
        );
        assert_eq!(
            of("c / x (map[name:test-x]) (pull_request)"),
            Some("test-x")
        );
    }

    #[test]
    fn other_contexts_name_no_entry() {
        for context in [
            "Swan Lake Common MR checks / swl check (pull_request)",
            "Swan Lake Common MR checks / nix flake check (pull_request)",
            "ci",
            "c / x (map[label:x]) (pull_request)",
            "c / x (map[label:x name:]) (pull_request)",
            "c / x (map[label:x name:a.b]) (pull_request)",
            "c / x (map[label:x name:a\"b]) (pull_request)",
        ] {
            assert_eq!(matrix_entry(context), None, "{context}");
        }
    }

    #[test]
    fn only_finished_unsuccessful_states_fail() {
        assert!(failing("failure"));
        assert!(failing("error"));
        assert!(!failing("success"));
        assert!(!failing("pending"));
        assert!(!failing(""));
    }
}
