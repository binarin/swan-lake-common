//! `swl merge-driver version %O %A %B`: git's merge driver `swl-version`,
//! which common's `.gitattributes` names for `tools/swl/version.nix`, so
//! that two changes that each bump swl's version merge and rebase without a
//! conflict. `swl views` sets it in each repo's shared git config
//! ([`ensure_config`]); swl's own merges and rebases pass it with `-c`
//! ([`git_args`], [`git_args_with_attr_source`]), so that they do not
//! depend on that.
//!
//! Interim until SL-493, which ends the bumps by hand: drop it then, with
//! the attribute and what `swl views` sets.
//!
//! The rule: a side whose `changeNumber` and `changeTimestamp` are the
//! base's did not bump, and the other side's values win; two sides with
//! the same values give them (two identical bumps are one); two different
//! bumps give the larger `changeNumber` plus one and the later
//! `changeTimestamp`, never the current time, so that a merge made twice
//! (rerere, a train built again) gives the same file. The rest of the file
//! is taken from the side that changed it; both changing it, or a file
//! that does not parse, is a conflict: the driver leaves git's conflict
//! markers and exits non-zero.

use std::{fs, path::Path, process::ExitCode};

use anyhow::{Context, Result, bail};

use crate::git::{git, git_ok};

/// The driver's name, as `.gitattributes` names it (`merge=swl-version`).
pub const DRIVER: &str = "swl-version";

/// The command the shared git config runs: `swl` from `PATH`, so that the
/// config names no store path.
pub const CONFIG_COMMAND: &str = "swl merge-driver version %O %A %B";

/// The driver's description in the git config.
pub const CONFIG_NAME: &str = "swl's tools/swl/version.nix merge driver (interim until SL-493)";

/// The key of the driver's `setting` (`driver`, `name`) in the git config.
fn key(setting: &str) -> String {
    format!("merge.{DRIVER}.{setting}")
}

/// `-c merge.swl-version.driver=<this swl> merge-driver version %O %A %B`,
/// for a merge or rebase that swl makes in a work tree, which has
/// `.gitattributes`.
pub fn git_args() -> Result<Vec<String>> {
    let swl = crate::swl_exe()?;
    Ok(vec![
        "-c".into(),
        format!(
            "{}={} merge-driver version %O %A %B",
            key("driver"),
            shell_quoted(&swl)
        ),
    ])
}

/// [`git_args`] and `--attr-source=<attributes>`: for a merge without a
/// work tree (`git merge-tree` in a bare source), where git reads no
/// `.gitattributes` unless it is named a tree to read them from; or one in
/// a work tree that is to read them where its probe without one did.
pub fn git_args_with_attr_source(attributes: &str) -> Result<Vec<String>> {
    let mut args = git_args()?;
    args.push(format!("--attr-source={attributes}"));
    Ok(args)
}

/// `path` quoted for the shell that git runs a merge driver with.
fn shell_quoted(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

/// Sets the driver ([`CONFIG_COMMAND`], [`CONFIG_NAME`]) in the repo-local
/// git config of `source`, which its worktrees share, where it differs.
/// Whether it changed anything.
pub fn ensure_config(source: &Path) -> Result<bool> {
    let mut changed = false;
    for (setting, want) in [("driver", CONFIG_COMMAND), ("name", CONFIG_NAME)] {
        let key = key(setting);
        if git_ok(source, &["config", "--local", "--get", &key]).as_deref() == Some(want) {
            continue;
        }
        git(source, &["config", "--local", "--replace-all", &key, want])?;
        changed = true;
    }
    Ok(changed)
}

/// `swl merge-driver version <base> <ours> <theirs>`: the merge of the three
/// versions of `tools/swl/version.nix` written to `ours`. One that fails
/// leaves `ours` with git's conflict markers, for a merge by hand.
pub fn run(base: &Path, ours: &Path, theirs: &Path) -> Result<ExitCode> {
    match merged_files(base, ours, theirs) {
        Ok(text) => {
            fs::write(ours, text).with_context(|| format!("writing {}", ours.display()))?;
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            leave_conflict(base, ours, theirs);
            Err(e.context("tools/swl/version.nix is left as a conflict to resolve by hand"))
        }
    }
}

fn merged_files(base: &Path, ours: &Path, theirs: &Path) -> Result<String> {
    let read = |which: &str, path: &Path| {
        fs::read_to_string(path).with_context(|| format!("reading {which} {}", path.display()))
    };
    merge(
        &read("the base", base)?,
        &read("ours", ours)?,
        &read("theirs", theirs)?,
    )
}

/// `ours` with git's conflict markers against `theirs`, as git leaves a
/// conflict that no driver resolves; best effort.
fn leave_conflict(base: &Path, ours: &Path, theirs: &Path) {
    let mut cmd = crate::git::command_without_repo();
    cmd.args(["merge-file", "-L", "ours", "-L", "base", "-L", "theirs"])
        .arg(ours)
        .arg(base)
        .arg(theirs);
    if let Err(e) = crate::logging::output(&mut cmd) {
        tracing::debug!("git merge-file failed: {e:#}");
    }
}

/// The version that a `version.nix` sets, and its text around it.
#[derive(Debug)]
struct Parsed {
    number: u64,
    timestamp: String,
    /// The text with [`NUMBER_MARK`] and [`TIMESTAMP_MARK`] for the values.
    template: String,
}

const NUMBER_MARK: &str = "\u{0}changeNumber\u{0}";
const TIMESTAMP_MARK: &str = "\u{0}changeTimestamp\u{0}";

/// The merge of the `version.nix` texts `base`, `ours` and `theirs`.
fn merge(base: &str, ours: &str, theirs: &str) -> Result<String> {
    let parse = |which: &str, text: &str| parse(text).with_context(|| which.to_string());
    let (o, a, b) = (
        parse("the base", base)?,
        parse("ours", ours)?,
        parse("theirs", theirs)?,
    );
    let template = if a.template == b.template || b.template == o.template {
        &a.template
    } else if a.template == o.template {
        &b.template
    } else {
        bail!("both sides changed it besides changeNumber and changeTimestamp");
    };
    let value = |p: &Parsed| (p.number, p.timestamp.clone());
    let (number, timestamp) = match (value(&o), value(&a), value(&b)) {
        (_, a, b) if a == b => a,
        (o, a, b) if a == o => b,
        (o, a, b) if b == o => a,
        (_, a, b) => (a.0.max(b.0) + 1, a.1.max(b.1)),
    };
    Ok(template
        .replace(NUMBER_MARK, &number.to_string())
        .replace(TIMESTAMP_MARK, &format!("\"{timestamp}\"")))
}

/// The one `changeNumber = <n>;` and `changeTimestamp =
/// "YYYY-MM-DDTHH:MM:SSZ";` of `text`, each on a line of its own.
fn parse(text: &str) -> Result<Parsed> {
    let mut number = None;
    let mut timestamp = None;
    let mut template = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if let Some((start, end)) = value_span(line, "changeNumber") {
            let v = &line[start..end];
            if number.is_some() {
                bail!("changeNumber is set twice");
            }
            if v.is_empty() || !v.bytes().all(|c| c.is_ascii_digit()) {
                bail!("changeNumber {v:?} is not a number");
            }
            number = Some(
                v.parse::<u64>()
                    .with_context(|| format!("changeNumber {v:?}"))?,
            );
            template.push_str(&format!("{}{NUMBER_MARK}{}", &line[..start], &line[end..]));
        } else if let Some((start, end)) = value_span(line, "changeTimestamp") {
            let v = &line[start..end];
            if timestamp.is_some() {
                bail!("changeTimestamp is set twice");
            }
            let ts = v
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .filter(|ts| is_timestamp(ts))
                .with_context(|| format!("changeTimestamp {v} is not \"YYYY-MM-DDTHH:MM:SSZ\""))?;
            timestamp = Some(ts.to_string());
            template.push_str(&format!(
                "{}{TIMESTAMP_MARK}{}",
                &line[..start],
                &line[end..]
            ));
        } else {
            template.push_str(line);
        }
    }
    Ok(Parsed {
        number: number.context("no changeNumber = <n>;")?,
        timestamp: timestamp.context("no changeTimestamp = \"…\";")?,
        template,
    })
}

/// Where the value of `<key> = <value>;` is in `line`, by byte offsets.
fn value_span(line: &str, key: &str) -> Option<(usize, usize)> {
    let rest = line.trim_start().strip_prefix(key)?;
    let value = rest.trim_start().strip_prefix('=')?.trim_start();
    let start = line.len() - value.len();
    let len = value[..value.find(';')?].trim_end().len();
    Some((start, start + len))
}

/// `YYYY-MM-DDTHH:MM:SSZ`, which compares as text as it does as a time.
fn is_timestamp(ts: &str) -> bool {
    ts.len() == 20
        && ts.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            10 => c == b'T',
            13 | 16 => c == b':',
            19 => c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::TempDir;

    const HEADER: &str = "# swl's version.\n# Bump it by hand.\n";

    fn version(number: u64, timestamp: &str) -> String {
        format!(
            "{HEADER}{{\n  changeNumber = {number};\n  changeTimestamp = \"{timestamp}\";\n}}\n"
        )
    }

    const T0: &str = "2026-12-14T18:46:32Z";
    const T1: &str = "2026-12-15T09:00:00Z";
    const T2: &str = "2026-12-15T10:30:00Z";

    #[test]
    fn two_bumps_give_one_more_than_the_larger_and_the_later_time_either_way() {
        let base = version(17, T0);
        let want = version(19, T2);
        assert_eq!(
            merge(&base, &version(18, T1), &version(18, T2)).unwrap(),
            want
        );
        assert_eq!(
            merge(&base, &version(18, T2), &version(18, T1)).unwrap(),
            want
        );
        // Larger on one side, later on the other.
        assert_eq!(
            merge(&base, &version(20, T1), &version(18, T2)).unwrap(),
            version(21, T2)
        );
        // The same number at another time is a bump of each.
        assert_eq!(
            merge(&base, &version(17, T1), &version(18, T1)).unwrap(),
            version(19, T1)
        );
    }

    #[test]
    fn a_bump_on_one_side_is_taken_as_it_is() {
        let base = version(17, T0);
        assert_eq!(
            merge(&base, &version(18, T1), &base).unwrap(),
            version(18, T1)
        );
        assert_eq!(
            merge(&base, &base, &version(18, T1)).unwrap(),
            version(18, T1)
        );
        // Even one whose time is older than the base's.
        assert_eq!(
            merge(&version(17, T2), &version(17, T2), &version(18, T1)).unwrap(),
            version(18, T1)
        );
    }

    #[test]
    fn identical_sides_merge_into_one() {
        let base = version(17, T0);
        assert_eq!(
            merge(&base, &version(18, T1), &version(18, T1)).unwrap(),
            version(18, T1)
        );
        assert_eq!(merge(&base, &base, &base).unwrap(), base);
    }

    #[test]
    fn the_rest_of_the_file_comes_from_the_side_that_changed_it() {
        let base = version(17, T0);
        let edited = |n, t| version(n, t).replace("by hand", "by hand, once");
        assert_eq!(
            merge(&base, &edited(18, T1), &version(18, T2)).unwrap(),
            edited(19, T2)
        );
        assert_eq!(
            merge(&base, &version(18, T1), &edited(17, T0)).unwrap(),
            edited(18, T1)
        );
        let other = |n, t| version(n, t).replace("by hand", "with care");
        let e = merge(&base, &edited(18, T1), &other(18, T2)).unwrap_err();
        assert!(
            format!("{e:#}").contains("both sides changed it besides"),
            "{e:#}"
        );
    }

    /// The shape of tools/swl/version.nix, whose comments name the keys;
    /// the build sees only swl's fileset, which has not the file itself.
    const LIKE_THE_REPOS: &str = "# swl's version.
#
# Bump it by hand: changeNumber one higher, changeTimestamp the current time
# (`date -u +%Y-%m-%dT%H:%M:%SZ`). A bump on both sides: the larger
# changeNumber plus one and the later changeTimestamp.
{
  changeNumber = 18;
  changeTimestamp = \"2026-12-14T18:46:32Z\";
}
";

    #[test]
    fn a_file_like_the_repos_parses_past_its_comments() {
        let p = parse(LIKE_THE_REPOS).unwrap();
        assert_eq!((p.number, p.timestamp.as_str()), (18, T0));
        let bumped = |t| LIKE_THE_REPOS.replace("= 18", "= 19").replace(T0, t);
        assert_eq!(
            merge(LIKE_THE_REPOS, &bumped(T1), &bumped(T2)).unwrap(),
            LIKE_THE_REPOS.replace("= 18", "= 20").replace(T0, T2)
        );
    }

    #[test]
    fn unparseable_input_is_an_error() {
        let base = version(17, T0);
        let good = version(18, T1);
        for (bad, why) in [
            ("{ }\n".to_string(), "no changeNumber"),
            (
                good.replace("changeNumber = 18", "changeNumber = 1 + 17"),
                "is not a number",
            ),
            (
                good.replace("changeNumber = 18", "changeNumber = -1"),
                "is not a number",
            ),
            (
                good.replace("  changeTimestamp", "  # changeTimestamp"),
                "no changeTimestamp",
            ),
            (
                good.replace(T1, "2026-12-15 09:00:00"),
                "is not \"YYYY-MM-DDTHH:MM:SSZ\"",
            ),
            (
                good.replace(
                    "changeNumber = 18;",
                    "changeNumber = 18;\n  changeNumber = 18;",
                ),
                "changeNumber is set twice",
            ),
            (
                "<<<<<<< ours\n  changeNumber = 18;\n=======\n".to_string() + &good,
                "changeNumber is set twice",
            ),
        ] {
            for (o, a, b) in [
                (&bad, &good, &good),
                (&base, &bad, &good),
                (&base, &good, &bad),
            ] {
                let e = merge(o, a, b).unwrap_err();
                assert!(format!("{e:#}").contains(why), "{why:?} in {e:#}");
            }
        }
    }

    #[test]
    fn run_writes_the_merge_to_ours_or_leaves_the_conflict_and_fails() {
        let tmp = TempDir::new("swl-merge-driver-test").unwrap();
        let path = |name: &str| tmp.path().join(name);
        let write = |name: &str, text: &str| fs::write(path(name), text).unwrap();
        write("base", &version(17, T0));
        write("ours", &version(18, T1));
        write("theirs", &version(18, T2));
        let code = run(&path("base"), &path("ours"), &path("theirs")).unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(fs::read_to_string(path("ours")).unwrap(), version(19, T2));
        assert_eq!(fs::read_to_string(path("theirs")).unwrap(), version(18, T2));

        write(
            "ours",
            &version(18, T1).replace("changeNumber = 18", "changeNumber = x"),
        );
        let e = run(&path("base"), &path("ours"), &path("theirs")).unwrap_err();
        assert!(
            format!("{e:#}").starts_with(
                "tools/swl/version.nix is left as a conflict to resolve by hand: ours: \
                 changeNumber \"x\" is not a number"
            ),
            "{e:#}"
        );
        let left = fs::read_to_string(path("ours")).unwrap();
        assert!(
            left.contains("<<<<<<< ours\n  changeNumber = x;\n")
                && left.contains("=======\n  changeNumber = 18;\n")
                && left.contains(">>>>>>> theirs\n"),
            "{left}"
        );
        // A missing file is an error too.
        assert!(run(&path("gone"), &path("ours"), &path("theirs")).is_err());
    }

    #[test]
    fn the_command_quotes_this_swl_for_the_shell() {
        assert_eq!(shell_quoted(Path::new("/a b/swl")), "'/a b/swl'");
        assert_eq!(shell_quoted(Path::new("/it's/swl")), r"'/it'\''s/swl'");
        let args = git_args_with_attr_source("abc").unwrap();
        assert_eq!(args[0], "-c");
        assert!(
            args[1].starts_with("merge.swl-version.driver='/")
                && args[1].ends_with("' merge-driver version %O %A %B"),
            "{args:?}"
        );
        assert_eq!(args[2], "--attr-source=abc");
    }

    #[test]
    fn ensure_config_sets_the_driver_once() {
        let tmp = TempDir::new("swl-merge-driver-config").unwrap();
        let source = tmp.path().join("source.git");
        git(
            tmp.path(),
            &["init", "-q", "--bare", &source.to_string_lossy()],
        )
        .unwrap();
        assert!(ensure_config(&source).unwrap());
        assert!(!ensure_config(&source).unwrap());
        assert_eq!(
            git(&source, &["config", "--get", "merge.swl-version.driver"]).unwrap(),
            CONFIG_COMMAND
        );
        git(&source, &["config", "merge.swl-version.driver", "other"]).unwrap();
        assert!(ensure_config(&source).unwrap());
        assert_eq!(
            git(
                &source,
                &["config", "--get-all", "merge.swl-version.driver"]
            )
            .unwrap(),
            CONFIG_COMMAND
        );
    }
}
