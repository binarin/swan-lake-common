//! What `swl publish` does for a consumer that declares common at its master
//! ([`switched`]): its lock names the commit of common's open MR, in place of
//! an entry of `swl.toml`, and its MR depends on that one.

use anyhow::{Context, Result, bail};

use crate::{
    bump::{COMMON_REPO, is_ancestor, rev_parse},
    check::{lock_at, merge_base},
    ci_link::{Holder, common_mr, depend},
    common_repo::lock_entry,
    config::Config,
    forge::{ForgeWriter, PrReader},
    git::{git, short},
    manifest::{MANIFEST_FILE, Manifest},
    mr_ref::MrRef,
    report::Report,
    style::Tone,
    switched::{self, Common},
    workspace::Checkout,
};

/// The common of a consumer to publish, when it declares common at its
/// master; refuses one with a `swl.toml`.
pub fn common_of(target: &Checkout, config: &Config) -> Result<Option<Common>> {
    let lock = lock_at(&target.dir, "HEAD")?;
    let Some(common) = lock.and_then(|l| switched::switched(config, &l)) else {
        return Ok(None);
    };
    if Manifest::read(&target.dir)?.is_some() {
        bail!(
            "{}: remove {MANIFEST_FILE}: it declares {COMMON_REPO} at its master, so its \
             flake.lock names the commit of the common MR",
            target.name
        );
    }
    Ok(Some(common))
}

/// Refuses what the consumer's lock cannot name, or what its CI would refuse
/// once common has merged: inputs other than `common`, and a commit without
/// the one that the consumer's `base` locks.
pub fn check_shared(
    target: &Checkout,
    base: &str,
    common: &Common,
    config: &Config,
    shared: &Checkout,
    paths: &[String],
    head: &str,
) -> Result<()> {
    if let Some(p) = paths
        .iter()
        .find(|p| !p.contains('/') && **p != common.input)
    {
        bail!(
            "{}: it declares {COMMON_REPO} at its master, and swl publish locks only its {} at an \
             open MR, not {p}",
            target.name,
            common.input
        );
    }
    if !paths.contains(&common.input) {
        return Ok(());
    }
    let before = lock_at(&target.dir, &merge_base(&target.dir, base)?)?
        .and_then(|l| switched::common(config, &l));
    if let Some(old) = before {
        ensure_commit(shared, &old.rev)?;
        if !is_ancestor(&shared.dir, &old.rev, head) {
            bail!(
                "{}: HEAD does not contain {}, which {} locks at {base}: rebase it onto {}",
                shared.name,
                short(&old.rev),
                target.name,
                config.base_for(COMMON_REPO)
            );
        }
    }
    // lock-entry reads the commit that the entry has now.
    ensure_commit(shared, &common.rev)
}

fn ensure_commit(shared: &Checkout, rev: &str) -> Result<()> {
    if rev_parse(&shared.dir, rev).is_none() {
        git(
            &shared.dir,
            &["fetch", "--quiet", "--no-tags", "origin", rev],
        )?;
    }
    Ok(())
}

/// Commits the consumer's lock with `common` at `head`, a commit that `shared`
/// has.
pub fn lock_common(
    report: &Report,
    target: &Checkout,
    common: &Common,
    shared: &Checkout,
    head: &str,
) -> Result<()> {
    let input = common.input.as_str();
    lock_entry(
        &["write", "--input", input, "--rev", head],
        &target.dir.join("flake.lock"),
        &shared.dir,
    )
    .with_context(|| format!("{}: locking {input} at {}", target.name, short(head)))?;
    let subject = format!("flake.lock: {input} at {}", short(head));
    git(
        &target.dir,
        &["commit", "--quiet", "-m", &subject, "--", "flake.lock"],
    )?;
    report.section(&target.name);
    report.outcome(Tone::Good, format!("{}: committed {subject}", target.name));
    Ok(())
}

/// Makes the consumer's MR `mr` depend on the common MR `known`, else on the
/// open one that has the commit it locks. A login that may not is no
/// failure: CI's `swl ci link` does it.
pub fn link(
    report: &Report,
    reader: &dyn PrReader,
    writer: &dyn ForgeWriter,
    mr: &MrRef,
    rev: &str,
    known: Option<u64>,
) {
    let on = || -> Result<Option<MrRef>> {
        let number = match known {
            Some(n) => n,
            None => match common_mr(reader, rev)? {
                Holder::Mr(p) => p.number,
                Holder::Master | Holder::Nothing => return Ok(None),
            },
        };
        let on = MrRef::new(COMMON_REPO, number);
        depend(reader, writer, mr, &on)?;
        Ok(Some(on))
    };
    match on() {
        Ok(Some(on)) => report.end(
            Tone::Good,
            format!("{}: depends on {}", mr.link(), on.mention()),
        ),
        Ok(None) => {}
        Err(e) => report.end(
            Tone::Plain,
            format!(
                "{}: its dependency on the common MR is not set here ({e:#}); CI's swl ci link \
                 sets it",
                mr.link()
            ),
        ),
    }
}
