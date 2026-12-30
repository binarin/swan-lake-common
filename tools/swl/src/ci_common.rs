//! CI of a consumer: the common that its jobs build with, and the checks of
//! a move of `common`.
//!
//! An MR that moves `common` is built with a test merge of the locked commit
//! into common's current master, as both will be once merged. The commits
//! are read once ([`resolve`]), and each job makes the same merge commit of
//! them again ([`install`]); it is never pushed. The inputs of running
//! experiments are built as they are locked.

use std::{
    env, fs,
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    check::{Event, event_from_env, fetch_base, lock_at, merge_base},
    ci::{checkout_head, checkout_root, full_sha, install_overrides, wrapper_dir},
    common_input::{self, Common},
    common_repo::{CommonRepo, forge_flake, lock_entry},
    config::Config,
    consumers::{COMMON_REPO, ZWANENZANG_REPO},
    git::short,
    shim::OverrideArgs,
    style::{self, Tone},
};

/// The version of [`Snapshot`].
pub const VERSION: u32 = 2;

/// The variable that names the flake of the common a job builds with.
const COMMON_ENV: &str = "SWL_COMMON";

/// The common that every job of a CI run builds a checkout with.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    version: u32,
    checkout: String,
    /// The commit in the checkout's `flake.lock`.
    locked: String,
    /// The commit built with: `locked`, common's master when it contains
    /// `locked`, or the merge of `locked` into `master`.
    tested: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    master: Option<String>,
    /// What `tested` locks its zwanenzang at.
    #[serde(skip_serializing_if = "Option::is_none")]
    zwanenzang: Option<String>,
}

impl Snapshot {
    pub fn parse(json: &str) -> Result<Self> {
        let s: Self = serde_json::from_str(json).context("parsing CI snapshot")?;
        ensure!(
            s.version == VERSION,
            "unsupported CI snapshot version {}",
            s.version
        );
        for rev in [&s.checkout, &s.locked, &s.tested]
            .into_iter()
            .chain(&s.master)
            .chain(&s.zwanenzang)
        {
            ensure!(full_sha(rev), "invalid revision {rev:?} in CI snapshot");
        }
        Ok(s)
    }
}

fn var(k: &str) -> Option<String> {
    env::var(k).ok()
}

/// The commit of common locked at the merge base of HEAD and `base` (this
/// repo's `origin/master`, fetched, without one), whatever branch the MR
/// targets; `None` when it locked none there.
fn common_before(root: &Path, config: &Config, base: Option<&str>) -> Result<Option<String>> {
    let base = match base {
        Some(b) => b.to_string(),
        None => fetch_base(root, "master")?,
    };
    let lock = lock_at(root, &merge_base(root, &base)?)?;
    Ok(lock
        .and_then(|l| common_input::direct(config, &l))
        .map(|c| c.rev))
}

/// The common to build `common`'s checkout with, and what to say of it.
fn choose(common: &Common, moved: bool) -> Result<(String, Option<String>, Option<Value>, String)> {
    let locked = common.rev.as_str();
    if !moved {
        let note = format!("common as locked, {}", short(locked));
        return Ok((locked.into(), None, None, note));
    }
    let repo = CommonRepo::scratch()?;
    let master = repo.master()?;
    if repo.resolve(&format!("{locked}^{{commit}}")).is_none() {
        repo.fetch(&[], &[locked])?;
    }
    let (locked7, master7) = (short(locked), short(&master));
    let (tested, merged, note) = if repo.contains(&master, locked) {
        let note = format!("common's master {master7}, which has the locked {locked7}");
        (master, None, note)
    } else if repo.contains(locked, &master) {
        let note = format!("common as locked, {locked7}, which has common's master {master7}");
        (locked.to_string(), None, note)
    } else {
        match repo.merge(&master, locked)? {
            Some(merge) => {
                let note = format!(
                    "a test merge {} of the locked {locked7} into common's master {master7}",
                    short(&merge)
                );
                (merge, Some(master), note)
            }
            None => {
                let note = format!(
                    "common as locked, {locked7}, NOT merged: it conflicts with common's master \
                     {master7}; rebase the common MR"
                );
                (locked.to_string(), None, note)
            }
        }
    };
    let lock = repo.lock_at(&tested)?;
    Ok((tested, merged, Some(lock), note))
}

/// The snapshot of the checkout at `root`, which declares `common`.
pub fn resolve(root: &Path, config: &Config, common: &Common) -> Result<Snapshot> {
    let is_mr = event_from_env(&var).is_ok_and(|e| e == Event::Mr);
    let moved = is_mr && common_before(root, config, None)?.as_ref() != Some(&common.rev);
    let (tested, master, lock, note) = choose(common, moved)?;
    style::tell("swl ci", Tone::Plain, format!("building with {note}"));
    let zwanenzang = match lock {
        Some(l) => common_input::zwanenzang(config, &l)?,
        None => lock_at(root, "HEAD")?
            .and_then(|l| common_input::nested_zwanenzang(config, &l, &common.input)),
    };
    Ok(Snapshot {
        version: VERSION,
        checkout: checkout_head(root)?,
        locked: common.rev.clone(),
        tested,
        master,
        zwanenzang: zwanenzang.map(|(_, rev)| rev),
    })
}

/// Puts wrappers of the job's Nix clients on its `PATH` that build the
/// checkout with `snapshot`, and names its common's flake in [`COMMON_ENV`]
/// for the job's later steps.
pub fn install(
    root: &Path,
    config: &Config,
    common: &Common,
    snapshot: &Snapshot,
    swl: &Path,
) -> Result<ExitCode> {
    let head = checkout_head(root)?;
    ensure!(
        snapshot.checkout == head,
        "CI snapshot checkout {} does not match HEAD {head}",
        snapshot.checkout
    );
    ensure!(
        snapshot.locked == common.rev,
        "CI snapshot common {} is not the locked {}",
        snapshot.locked,
        common.rev
    );
    let bin = wrapper_dir()?;
    let flake = match &snapshot.master {
        None => forge_flake(COMMON_REPO, &snapshot.tested),
        Some(master) => {
            let repo = CommonRepo::create(&bin.join("common.git"))?;
            repo.fetch(&[], &[master, &snapshot.locked])?;
            let merge = repo.merge(master, &snapshot.locked)?;
            ensure!(
                merge.as_ref() == Some(&snapshot.tested),
                "the test merge of common is {merge:?}, not the CI snapshot's {}",
                snapshot.tested
            );
            format!(
                "git+file://{}?rev={}",
                repo.dir().display(),
                snapshot.tested
            )
        }
    };
    let mut args: OverrideArgs = vec![(common.input.clone(), flake.clone())];
    // An input that the consumer makes follow one of its own stays so.
    let lock = lock_at(root, "HEAD")?.context("no flake.lock")?;
    let nested = common_input::nested_zwanenzang(config, &lock, &common.input);
    if let (Some((name, _)), Some(rev)) = (nested, &snapshot.zwanenzang) {
        args.push((
            format!("{}/{name}", common.input),
            forge_flake(ZWANENZANG_REPO, rev),
        ));
    }
    // The snapshot leaves these out: every job reads the same from the lock.
    for (input, rev) in common_input::running(config, &lock) {
        args.push((input.clone(), forge_flake(COMMON_REPO, &rev)));
        if let Some((name, rev)) = common_input::nested_zwanenzang(config, &lock, &input) {
            args.push((
                format!("{input}/{name}"),
                forge_flake(ZWANENZANG_REPO, &rev),
            ));
        }
    }
    append_env(COMMON_ENV, &flake)?;
    install_overrides(&bin, swl, root, &args)
}

/// `swl ci snapshot`: prints what [`run_env`] of the run's jobs takes.
pub fn run_snapshot(dir: &Path, config: &Config) -> Result<ExitCode> {
    let root = checkout_root(dir)?;
    let snapshot = resolve(&root, config, &locked_common(&root, config)?)?;
    writeln!(io::stdout().lock(), "{}", serde_json::to_string(&snapshot)?)?;
    Ok(ExitCode::SUCCESS)
}

/// `swl ci env`, with the snapshot in the file `source` (`-` for stdin),
/// else one resolved here.
pub fn run_env(dir: &Path, source: Option<&Path>, config: &Config, swl: &Path) -> Result<ExitCode> {
    let root = checkout_root(dir)?;
    let common = locked_common(&root, config)?;
    let snapshot = match source {
        None => resolve(&root, config, &common)?,
        Some(source) => Snapshot::parse(&match source.as_os_str() == "-" {
            true => {
                io::read_to_string(io::stdin().lock()).context("reading CI snapshot from stdin")?
            }
            false => fs::read_to_string(source)
                .with_context(|| format!("reading CI snapshot {}", source.display()))?,
        })?,
    };
    install(&root, config, &common, &snapshot, swl)
}

fn append_env(name: &str, value: &str) -> Result<()> {
    let Some(file) = env::var_os("GITHUB_ENV").filter(|p| !p.is_empty()) else {
        style::say("swl ci env", Tone::Plain, format!("{name}={value}"));
        return Ok(());
    };
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&file)
        .and_then(|mut f| writeln!(f, "{name}={value}"))
        .with_context(|| format!("appending to $GITHUB_ENV {}", file.to_string_lossy()))
}

fn passed(cmd: &str, what: String) -> Result<ExitCode> {
    style::say(cmd, Tone::Good, what);
    Ok(ExitCode::SUCCESS)
}

fn refused(cmd: &str, why: String) -> Result<ExitCode> {
    style::tell(cmd, Tone::Error, format!("error: {why}"));
    Ok(ExitCode::from(1))
}

/// The checkout's direct input of common; an error when it locks none.
fn locked_common(root: &Path, config: &Config) -> Result<Common> {
    let Some(lock) = lock_at(root, "HEAD")? else {
        bail!("no flake.lock");
    };
    common_input::common(config, &lock)
        .with_context(|| format!("flake.lock has no direct input of {COMMON_REPO} at its master"))
}

/// `swl ci landing-check`: a move of `common` goes to a commit that common's
/// master has, and that contains the one locked before.
pub fn run_landing_check(dir: &Path, base: Option<&str>, config: &Config) -> Result<ExitCode> {
    const CMD: &str = "swl ci landing-check";
    let root = checkout_root(dir)?;
    let common = locked_common(&root, config)?;
    let rev = common.rev.as_str();
    let before = common_before(&root, config, base)?;
    if before.as_deref() == Some(rev) {
        return passed(
            CMD,
            format!("this MR leaves {} at {}", common.input, short(rev)),
        );
    }
    let repo = CommonRepo::scratch()?;
    let master = repo.master()?;
    if !repo.contains(&master, rev) {
        return refused(
            CMD,
            format!(
                "{}: {} is not in {COMMON_REPO}'s master (at {}); merge its MR first, then rerun \
                 this job",
                common.input,
                short(rev),
                short(&master)
            ),
        );
    }
    if let Some(old) = before.filter(|old| !repo.contains(rev, old)) {
        return refused(
            CMD,
            format!(
                "{}: {} does not contain {}, locked at the merge base with master; lock a newer \
                 commit of {COMMON_REPO}",
                common.input,
                short(rev),
                short(&old)
            ),
        );
    }
    passed(
        CMD,
        format!(
            "{}: {} is in {COMMON_REPO}'s master",
            common.input,
            short(rev)
        ),
    )
}

/// `swl ci lock-check`: the entry of `common` is the one that its commit
/// gives, as Forgejo has it.
pub fn run_lock_check(dir: &Path, config: &Config) -> Result<ExitCode> {
    const CMD: &str = "swl ci lock-check";
    let root = checkout_root(dir)?;
    let common = locked_common(&root, config)?;
    let repo = CommonRepo::scratch()?;
    repo.fetch(&["--depth=1"], &[&common.rev])?;
    match lock_entry(
        &["check", "--input", &common.input],
        &root.join("flake.lock"),
        repo.dir(),
    ) {
        Ok(()) => passed(
            CMD,
            format!(
                "{}: flake.lock has what {} gives",
                common.input,
                short(&common.rev)
            ),
        ),
        Err(e) => refused(CMD, format!("{}: {e:#}", common.input)),
    }
}
