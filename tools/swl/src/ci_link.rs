//! `swl ci link`: makes an MR of a consumer wait for the MRs it builds on: the
//! open common MR that has the commit it locks, and the MR whose branch it
//! targets. For a `pull_request_target` job: it asks the forge for all it
//! reads of the MR, and takes it as data.

use std::{env, fs, process::ExitCode};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::{
    common_input::{self, Common},
    common_repo::CommonRepo,
    config::Config,
    consumers::COMMON_REPO,
    forge::{FjWriter, ForgeReader, ForgeWriter, PrInfo, PrReader, PrState, slug},
    git::short,
    mr_ref::MrRef,
    start::parse_from,
    style::{self, Tone},
};

const CMD: &str = "swl ci link";

/// The CI job's repo, from `GITHUB_REPOSITORY`, and the payload of its event.
pub fn ci_event() -> Result<(String, Value)> {
    let repo = env::var("GITHUB_REPOSITORY").context("no GITHUB_REPOSITORY")?;
    let repo = repo.rsplit('/').next().unwrap_or(&repo).to_string();
    let path = env::var_os("GITHUB_EVENT_PATH").context("no GITHUB_EVENT_PATH")?;
    let event = serde_json::from_str(&fs::read_to_string(&path)?)
        .with_context(|| format!("parsing {}", path.to_string_lossy()))?;
    Ok((repo, event))
}

fn mr_of_event() -> Result<MrRef> {
    let (repo, event) = ci_event().context("no MR named, and none from CI")?;
    let number = event
        .pointer("/pull_request/number")
        .and_then(Value::as_u64)
        .context("the CI event is of no MR")?;
    Ok(MrRef::new(repo, number))
}

/// Where common has the locked `rev`: its master, else an open MR (of
/// several stacked ones, the one with the fewest commits after it), else
/// nowhere.
pub fn common_mr(reader: &dyn PrReader, rev: &str) -> Result<Holder> {
    let repo = CommonRepo::scratch()?;
    let master = repo.master()?;
    if repo.contains(&master, rev) {
        return Ok(Holder::Master);
    }
    let open = reader
        .open_prs(COMMON_REPO)?
        .with_context(|| format!("cannot list the open MRs of {COMMON_REPO}"))?;
    let heads: Vec<&str> = open.iter().map(|p| p.head_sha.as_str()).collect();
    if !heads.is_empty() {
        repo.fetch(&[], &heads)?;
    }
    let mut holders = Vec::new();
    for p in open {
        if repo.contains(&p.head_sha, rev) {
            holders.push((repo.ahead(rev, &p.head_sha)?, p.number, p));
        }
    }
    holders.sort_by_key(|(ahead, number, _)| (*ahead, *number));
    Ok(match holders.into_iter().next() {
        Some((.., p)) => Holder::Mr(Box::new(p)),
        None => Holder::Nothing,
    })
}

pub enum Holder {
    Master,
    Mr(Box<PrInfo>),
    Nothing,
}

/// Makes `mr` depend on `on`; false when it did already.
pub fn depend(
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    mr: &MrRef,
    on: &MrRef,
) -> Result<bool> {
    let known = reader.dependencies(&mr.repo, mr.number)?;
    let on_slug = slug(&on.repo);
    if known
        .iter()
        .any(|(repo, n)| repo.eq_ignore_ascii_case(&on_slug) && *n == on.number)
    {
        return Ok(false);
    }
    writer.add_dependency(&mr.repo, mr.number, on)?;
    Ok(true)
}

fn link(reader: &ForgeReader, writer: &FjWriter, mr: &MrRef, on: &MrRef) -> Result<()> {
    let what = match depend(reader, writer, mr, on)? {
        true => "now depends on",
        false => "depends on",
    };
    style::say(
        CMD,
        Tone::Plain,
        format!("{} {what} {}", mr.link(), on.mention()),
    );
    Ok(())
}

pub fn run(mr: Option<&str>, config: &Config) -> Result<ExitCode> {
    let mr = match mr {
        Some(m) => {
            let (repo, number) = parse_from(m).map_err(|_| anyhow!("{m:?} is not <repo>#<MR>"))?;
            MrRef::new(repo, number)
        }
        None => mr_of_event()?,
    };
    let reader = ForgeReader::from_token_env()?;
    let writer = FjWriter::from_token_env()?;
    let pr = reader
        .pr(&mr.repo, mr.number)?
        .with_context(|| format!("{}: {}", mr.mention(), reader.not_found()))?;
    if pr.state != PrState::Open {
        style::say(CMD, Tone::Plain, format!("{} is not open", mr.mention()));
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(common) = locked(&reader, &mr, &pr, config)? {
        match common_mr(&reader, &common.rev)? {
            Holder::Master => style::say(
                CMD,
                Tone::Plain,
                format!("{COMMON_REPO}'s master has {}", short(&common.rev)),
            ),
            Holder::Mr(p) => link(&reader, &writer, &mr, &MrRef::new(COMMON_REPO, p.number))?,
            Holder::Nothing => style::tell(
                CMD,
                Tone::Warn,
                format!(
                    "warning: no open MR of {COMMON_REPO} has the locked {}",
                    short(&common.rev)
                ),
            ),
        }
    }
    let Some(target) = pr.base_ref.as_deref().filter(|b| *b != "master") else {
        return Ok(ExitCode::SUCCESS);
    };
    let below = reader
        .open_prs(&mr.repo)?
        .unwrap_or_default()
        .into_iter()
        .find(|p| p.number != mr.number && p.branch() == target);
    if let Some(p) = below {
        link(&reader, &writer, &mr, &MrRef::new(&mr.repo, p.number))?;
        return Ok(ExitCode::SUCCESS);
    }
    style::tell(
        CMD,
        Tone::Error,
        format!(
            "error: {} targets {target}, which has no open MR to wait for; retarget it to master",
            mr.link()
        ),
    );
    Ok(ExitCode::from(1))
}

/// The common that the MR's head locks, declared at common's master.
fn locked(
    reader: &ForgeReader,
    mr: &MrRef,
    pr: &PrInfo,
    config: &Config,
) -> Result<Option<Common>> {
    let Some(text) = reader.file_at(&mr.repo, "flake.lock", &pr.head_sha)? else {
        return Ok(None);
    };
    let Ok(lock) = serde_json::from_str::<Value>(&text) else {
        bail!("{}: flake.lock is not JSON", mr.mention());
    };
    Ok(common_input::common(config, &lock))
}
