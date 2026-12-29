//! Writes, checks and merges the `flake.lock` entries of flakes whose git
//! repositories are at hand, without evaluating Nix and without the network.

mod entry;
mod lock;
mod merge;
mod nar;
mod source;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

use anyhow::{Context, Result, bail, ensure};
use lexopt::prelude::*;

use crate::{
    lock::{Edge, Lock, Node, difference},
    merge::Ours,
};

const USAGE: &str = "\
Usage:
  lock-entry write --input NAME --repo DIR --rev COMMIT [--lock FILE]
      Lock the input NAME, which FILE already has, at COMMIT (a full ID).
  lock-entry check --input NAME --repo DIR [--lock FILE]
      Check that the entry of NAME is the one its commit gives.
  lock-entry merge --repositories DIR --ours NAME=OWNER/REPO... BASE A B
      Git's merge driver (%O %A %B): merge into A. Inputs NAME, and others
      from the same sources, are checked against DIR/OWNER/REPO.git, and
      locked at its branch's tip when both sides changed them.

--repo is a git repository that has the commits; FILE is flake.lock by default.
Exit status: 0 done, 1 not (a difference, a conflict, an error).
";

#[derive(Default)]
struct Args {
    command: String,
    input: Option<String>,
    repo: Option<PathBuf>,
    rev: Option<String>,
    lock: Option<PathBuf>,
    repositories: Option<PathBuf>,
    ours: BTreeMap<String, (String, String)>,
    files: Vec<OsString>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lock-entry: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn parse_args() -> Result<Args> {
    let mut args = Args::default();
    let mut parser = lexopt::Parser::from_env();
    while let Some(arg) = parser.next()? {
        match arg {
            Long("input") => args.input = Some(parser.value()?.string()?),
            Long("repo") => args.repo = Some(parser.value()?.into()),
            Long("rev") => args.rev = Some(parser.value()?.string()?),
            Long("lock") => args.lock = Some(parser.value()?.into()),
            Long("repositories") => args.repositories = Some(parser.value()?.into()),
            Long("ours") => {
                let value = parser.value()?.string()?;
                let (name, source) = parse_ours(&value)
                    .with_context(|| format!("--ours {value}: not NAME=OWNER/REPO"))?;
                args.ours.insert(name, source);
            }
            Short('h') | Long("help") => args.command = "help".into(),
            Value(value) if args.command.is_empty() => args.command = value.string()?,
            Value(value) => args.files.push(value),
            _ => return Err(arg.unexpected().into()),
        }
    }
    Ok(args)
}

fn parse_ours(value: &str) -> Option<(String, (String, String))> {
    let (name, source) = value.split_once('=')?;
    let (owner, repo) = source.split_once('/')?;
    let plain = |s: &str| !s.is_empty() && !s.starts_with('.') && !s.contains('/');
    (plain(name) && plain(owner) && plain(repo)).then(|| (name.into(), (owner.into(), repo.into())))
}

fn run() -> Result<()> {
    let args = parse_args()?;
    let file = args.lock.unwrap_or_else(|| "flake.lock".into());
    match args.command.as_str() {
        "write" => write(
            &file,
            &args.input.context("--input is missing")?,
            &args.repo.context("--repo is missing")?,
            &args.rev.context("--rev is missing")?,
        ),
        "check" => check(
            &file,
            &args.input.context("--input is missing")?,
            &args.repo.context("--repo is missing")?,
        ),
        "merge" => {
            let ours = Ours {
                repositories: args.repositories.context("--repositories is missing")?,
                inputs: args.ours,
            };
            ensure!(!ours.inputs.is_empty(), "--ours is missing");
            let [base, a, b] = args.files.as_slice() else {
                bail!("merge needs the files BASE, A and B");
            };
            drive(Path::new(base), Path::new(a), Path::new(b), &ours)
        }
        "help" => {
            print!("{USAGE}");
            Ok(())
        }
        _ => bail!("no such command\n{USAGE}"),
    }
}

/// Reads no more than a lock can have, so that a huge file ends as an error.
fn read(path: &Path) -> Result<Vec<u8>> {
    let mut text = Vec::new();
    File::open(path)
        .and_then(|f| f.take(lock::MAX_BYTES + 1).read_to_end(&mut text))
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(text)
}

fn node<'a>(lock: &'a mut Lock, name: &str) -> Result<&'a mut Node> {
    match lock.inputs.get_mut(name) {
        Some(Edge::Node(node)) => Ok(node),
        Some(Edge::Follows(path)) => bail!("{name} has no entry, it follows {}", path.join("/")),
        None => bail!("the lock has no input {name}"),
    }
}

fn write(file: &Path, name: &str, repo: &Path, rev: &str) -> Result<()> {
    let mut lock = Lock::parse(&read(file)?)?;
    let node = node(&mut lock, name)?;
    // Anything else that the entry has beyond its commit would be lost. A
    // wrong hash or time is no reason to refuse, it is replaced.
    let old = entry::rebuild(name, node, repo).context("the entry before the change")?;
    let unlocked = |n: &Node| {
        let mut n = n.clone();
        n.attrs.remove("locked");
        Edge::Node(n)
    };
    if let Some(d) = difference(name, &unlocked(node), &unlocked(&old)) {
        bail!("the entry before the change is not what its commit gives: {d}");
    }
    let overrides = entry::overrides(name, node);
    let source = source::read(repo, rev)?;
    *node = entry::build(name, &node.attrs["original"], &overrides, &source)?;
    lock.check_follows()?;
    fs::write(file, lock.to_text()?).with_context(|| format!("writing {}", file.display()))
}

fn check(file: &Path, name: &str, repo: &Path) -> Result<()> {
    let mut lock = Lock::parse(&read(file)?)?;
    lock.check_follows()?;
    entry::check(name, node(&mut lock, name)?, repo)
}

/// The merge driver: leaves the merged lock in `a`, or a conflict.
fn drive(base: &Path, a: &Path, b: &Path, ours: &Ours) -> Result<()> {
    let texts = [read(base)?, read(a)?, read(b)?];
    match merge_texts(&texts, ours) {
        Ok(Some(text)) => Ok(fs::write(a, text)?),
        Ok(None) => {
            let status = Command::new("git")
                .arg("merge-file")
                .args(["-L", "ours", "-L", "base", "-L", "theirs", "--"])
                .args([a, base, b])
                .status()
                .context("running git merge-file")?;
            ensure!(status.success(), "flake.lock: conflict in git's text merge");
            Ok(())
        }
        Err(e) => {
            // This must not leave a valid lock: when there are several merge
            // bases, git merges those first and uses this text as the base.
            // With one side's version there, that side would look unchanged.
            let [_, ours, theirs] = &texts;
            let conflict = [
                b"<<<<<<< ours\n",
                &ours[..],
                b"\n=======\n",
                theirs,
                b"\n>>>>>>> theirs\n",
            ];
            fs::write(a, conflict.concat())?;
            Err(e.context("flake.lock: conflict"))
        }
    }
}

/// The merged text, or nothing when none of the versions has one of our
/// inputs and the file is git's to merge.
fn merge_texts([base, a, b]: &[Vec<u8>; 3], ours: &Ours) -> Result<Option<String>> {
    // Git gives an empty base when both sides added the file.
    let base = match base.as_slice() {
        [] => Lock::default(),
        text => Lock::parse(text).context("the merge base")?,
    };
    let a = Lock::parse(a).context("our side")?;
    let b = Lock::parse(b).context("their side")?;
    if ![&base, &a, &b].iter().any(|lock| ours.any_in(lock)) {
        return Ok(None);
    }
    merge::merge(&base, &a, &b, ours)?.to_text().map(Some)
}
