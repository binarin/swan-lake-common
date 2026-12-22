//! `swl cd [<workspace> [<checkout>]]`: the directory of a workspace or of
//! one of its checkouts, for the shell function of `swl hook` to change to;
//! without arguments, picked with fzf among every local workspace and
//! checkout.

use std::{
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

use anyhow::{Context, Result, bail};

use crate::{
    config::Config,
    git::git_ok,
    hook::{self, CD_FILE_ENV},
    workspace::checkout_dirs,
    workspace_location,
};

/// The exit status of a cancelled pick, as a shell reports Ctrl-C.
const CANCELLED: u8 = 130;

pub fn run(config: &Config, workspace: Option<&str>, checkout: Option<&str>) -> Result<ExitCode> {
    let dir = match workspace {
        None => match pick(config)? {
            Some(dir) => dir,
            None => return Ok(ExitCode::from(CANCELLED)),
        },
        Some(selector) => {
            let root = select_workspace(config, selector)?;
            match checkout {
                None => root,
                Some(prefix) => select_checkout(&root, prefix)?,
            }
        }
    };
    let dir = dir
        .canonicalize()
        .with_context(|| format!("reading {}", dir.display()))?;
    if std::env::var_os(CD_FILE_ENV).is_some_and(|f| !f.is_empty()) {
        hook::write_cd_file("swl cd", &dir);
    } else {
        let mut out = std::io::stdout().lock();
        out.write_all(dir.as_os_str().as_bytes())?;
        out.write_all(b"\n")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// The workspace `selector` names, as the other commands select one. A
/// relative path is taken from the current directory, else from the
/// workspaces root when the current directory is gone.
fn select_workspace(config: &Config, selector: &str) -> Result<PathBuf> {
    let root = config.workspaces()?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| root.clone());
    match workspace_location::find(config, &cwd, Path::new(selector))? {
        Some(dir) if dir.is_dir() => Ok(dir),
        _ => bail!("no workspace {selector:?} in {}", root.display()),
    }
}

/// The checkout of the workspace at `root` named `prefix`, or the only one
/// whose name starts with it.
fn select_checkout(root: &Path, prefix: &str) -> Result<PathBuf> {
    let checkouts = checkout_dirs(root)?;
    if let Some((_, dir)) = checkouts.iter().find(|(name, _)| name == prefix) {
        return Ok(dir.clone());
    }
    let matching: Vec<_> = checkouts
        .iter()
        .filter(|(name, _)| name.starts_with(prefix))
        .collect();
    let names = |list: &mut dyn Iterator<Item = &(String, PathBuf)>| {
        list.map(|(name, _)| format!("  {name}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    match matching.as_slice() {
        [(_, dir)] => Ok(dir.clone()),
        [] if checkouts.is_empty() => {
            bail!("no checkout {prefix:?} in {}: it has none", root.display())
        }
        [] => bail!(
            "no checkout {prefix:?} in {}; its checkouts:\n{}",
            root.display(),
            names(&mut checkouts.iter())
        ),
        _ => bail!(
            "checkout {prefix:?} is ambiguous in {}; candidates:\n{}",
            root.display(),
            names(&mut matching.iter().copied())
        ),
    }
}

/// One line of the picker: what it shows, and the directory it stands for.
struct Candidate {
    line: String,
    dir: PathBuf,
}

/// Every workspace below the workspaces root, each followed by its
/// checkouts with their branches.
fn candidates(config: &Config) -> Result<Vec<Candidate>> {
    let mut list = Vec::new();
    for ws in workspace_location::directories(&config.workspaces()?)? {
        let Some(name) = ws.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        let checkouts = checkout_dirs(&ws)?;
        list.push(Candidate {
            line: name.clone(),
            dir: ws,
        });
        for (checkout, dir) in checkouts {
            let branch = git_ok(&dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
                .unwrap_or_else(|| "detached".to_string());
            list.push(Candidate {
                line: format!("{name}/{checkout}\t{branch}"),
                dir,
            });
        }
    }
    Ok(list)
}

/// The directory picked with fzf; `None` when the pick was cancelled.
fn pick(config: &Config) -> Result<Option<PathBuf>> {
    let list = candidates(config)?;
    if list.is_empty() {
        bail!("no workspaces in {}", config.workspaces()?.display());
    }
    let mut child = match Command::new("fzf")
        .args(["--no-multi", "--delimiter=\t", "--prompt=swl cd> "])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
            "fzf is not on PATH: install fzf, or name the workspace: swl cd <workspace> [<checkout>]"
        ),
        Err(e) => return Err(e).context("running fzf"),
    };
    let input: String = list.iter().map(|c| format!("{}\n", c.line)).collect();
    let mut stdin = child.stdin.take().context("fzf's stdin")?;
    // fzf may exit before reading everything (cancelled at once): a broken
    // pipe is its answer, not an error.
    if let Err(e) = stdin.write_all(input.as_bytes())
        && e.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(e).context("writing to fzf");
    }
    drop(stdin);
    let out = child.wait_with_output().context("running fzf")?;
    let picked = String::from_utf8_lossy(&out.stdout);
    let picked = picked.lines().next().unwrap_or("");
    match out.status.code() {
        Some(0 | 1) if picked.is_empty() => return Ok(None),
        Some(130) | None => return Ok(None),
        Some(0) => {}
        Some(code) => bail!("fzf failed (exit {code})"),
    }
    match list.into_iter().find(|c| c.line == picked) {
        Some(c) => Ok(Some(c.dir)),
        None => bail!("fzf returned {picked:?}, which is not one of the candidates"),
    }
}
