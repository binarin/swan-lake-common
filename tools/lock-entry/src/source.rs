//! What a lock entry needs from a commit, read from a local git repository
//! without a checkout.
//!
//! The commit may be anybody's: a merge request can lock any commit that the
//! repository has. Its size is checked before git unpacks it, and it is read
//! through an empty repository of our own that only borrows the objects.
//! That keeps out the settings of the real one (`filter.*`, `tar.*`,
//! `info/attributes`), which would change the archive.

use std::{
    ffi::OsStr,
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};

use crate::nar::Tree;

const MAX_ENTRIES: usize = 100_000;
const MAX_BYTES: u64 = 512 << 20;

pub struct Source {
    pub rev: String,
    /// The commit's committer time.
    pub last_modified: i64,
    pub tree: Tree,
}

/// Whether `rev` is a full SHA-1 commit ID, in the only form that is ever
/// given to git.
pub fn is_rev(rev: &str) -> bool {
    rev.len() == 40 && rev.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The commit at the tip of `branch`.
pub fn branch_tip(repo: &Path, branch: &str) -> Result<String> {
    let tip = output(
        git()
            .arg("-C")
            .arg(repo)
            .args(["show-ref", "--verify", "--hash"])
            .arg(format!("refs/heads/{branch}")),
    )
    .with_context(|| format!("no branch {branch:?} in {}", repo.display()))?;
    ensure!(is_rev(&tip), "{branch:?} is at no SHA-1 commit");
    Ok(tip)
}

pub fn read(repo: &Path, rev: &str) -> Result<Source> {
    ensure!(is_rev(rev), "{rev:?} is not a full commit ID");
    let objects = output(git().arg("-C").arg(repo).args([
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "objects",
    ]))?;
    let own = tempfile::tempdir()?;
    std::fs::write(own.path().join("HEAD"), "ref: refs/heads/none\n")?;
    std::fs::create_dir(own.path().join("refs"))?;
    let git = || {
        let mut git = git();
        git.env("GIT_DIR", own.path())
            .env("GIT_OBJECT_DIRECTORY", &objects)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            // A partial clone would fetch what it lacks.
            .env("GIT_NO_LAZY_FETCH", "1")
            // Without these, git reads the user's own attributes file.
            .env("HOME", own.path())
            .env("XDG_CONFIG_HOME", own.path());
        git
    };

    let kind = output(git().args(["cat-file", "-t", rev]))
        .with_context(|| format!("commit {rev} is not in {}", repo.display()))?;
    ensure!(kind == "commit", "{rev} is a {kind}, not a commit");
    let last_modified = output(git().args(["log", "--no-walk", "--format=%ct", rev]))?
        .parse()
        .context("the commit has no valid time")?;

    pipe(
        git().args(["ls-tree", "-r", "-t", "-l", "-z", rev]),
        |out| check_size(out, MAX_ENTRIES, MAX_BYTES),
    )?;
    let tree = pipe(git().args(["archive", "--format=tar", rev]), |mut out| {
        // `export-subst` can still make the files larger than listed.
        let tree = Tree::from_tar((&mut out).take(2 * MAX_BYTES))?;
        // The padding after the last entry, which git expects to be read.
        std::io::copy(&mut out, &mut std::io::sink())?;
        Ok(tree)
    })?;
    Ok(Source {
        rev: rev.to_string(),
        last_modified,
        tree,
    })
}

/// Checks the listing of a commit's files. A small repository can hold a
/// tree that unpacks to any size, by using the same subtree many times.
fn check_size(listing: impl Read, max_entries: usize, max_bytes: u64) -> Result<()> {
    let mut bytes = 0;
    for (i, line) in BufReader::new(listing).split(0).enumerate() {
        let line = line?;
        ensure!(i < max_entries, "the commit has too many files");
        // <mode> <type> <object> <size>\t<path>, the size being "-" for a tree.
        let line = String::from_utf8_lossy(&line);
        let mut fields = line.split_ascii_whitespace().skip(1);
        match fields.next() {
            // GitHub's tarball has an empty directory there, which Nix drops.
            Some("commit") => bail!("the commit has a submodule"),
            Some("blob") => {
                let size: u64 = fields.nth(1).context("git lists no size")?.parse()?;
                bytes += size;
                ensure!(bytes <= max_bytes, "the commit's files are too large");
            }
            _ => {}
        }
    }
    Ok(())
}

/// `git` without the variables that a git which runs us has set for its own
/// repository.
fn git() -> Command {
    let mut git = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            git.env_remove(name);
        }
    }
    git.stdin(Stdio::null());
    git
}

fn describe(command: &Command) -> String {
    let args: Vec<_> = command.get_args().map(OsStr::to_string_lossy).collect();
    format!("git {}", args.join(" "))
}

fn output(command: &mut Command) -> Result<String> {
    let out = command.output().context("running git")?;
    if !out.status.success() {
        let error = String::from_utf8_lossy(&out.stderr);
        bail!("{}: {}", describe(command), error.trim());
    }
    Ok(String::from_utf8(out.stdout)?.trim_end().to_string())
}

/// Gives the command's output to `read`, and stops the command when `read`
/// fails.
fn pipe<T>(command: &mut Command, read: impl FnOnce(&mut dyn Read) -> Result<T>) -> Result<T> {
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .context("running git")?;
    let result = read(child.stdout.as_mut().context("git has no output")?);
    if result.is_err() {
        // It may have ended by itself.
        let _ = child.kill();
    }
    let status = child.wait()?;
    let value = result.with_context(|| describe(command))?;
    ensure!(status.success(), "{} failed", describe(command));
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revs() {
        assert!(is_rev(&"0a".repeat(20)));
        for bad in ["", "HEAD", "--output=x", &"0A".repeat(20), &"0a".repeat(32)] {
            assert!(!is_rev(bad), "{bad}");
        }
        assert!(read(Path::new("/nonexistent"), "--help").is_err());
    }

    #[test]
    fn listings_are_bounded() {
        let blob = "100644 blob 00      60\ta b\0";
        let check = |s: String| check_size(s.as_bytes(), 3, 100);
        check(format!("040000 tree 00       -\td\0{blob}")).unwrap();
        assert!(check(blob.repeat(2)).is_err());
        assert!(check("040000 tree 00       -\td\0".repeat(4)).is_err());
        assert!(check("160000 commit 00       -\tsub\0".into()).is_err());
    }
}
