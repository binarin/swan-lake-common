//! `swl land` without `--foreground`: the changes queued for the lander
//! (or dropped, or the bump asked for), the lander woken or started; then,
//! with `--follow`, the queue shown live. `--all` queues every change that
//! is ready ([`all`]), once the owner says yes. `--log` prints the
//! lander's log. And [`ensure_running`], which any swl command runs.

use std::{
    ffi::{OsStr, OsString},
    fs::OpenOptions,
    io::{BufRead, BufReader, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use crate::{
    config::Config,
    follow::{Flags, Item, Target, plan},
    forge::{self, PrReader, PrState},
    git::git_ok,
    land,
    mr_ref::MrRef,
    start, status,
    style::{self, Tone},
    workspace::{WRAPPER_DIR, Workspace},
    workspace_link, workspace_location,
    ws_add::Fetcher,
};

use super::{
    Hello, Reply, all, follow_queue,
    log::{self, now_secs},
    paths::Paths,
    queue,
    start_failed::{BACKOFF_SECS, StartFailed},
};

/// How long the lander may take to answer a hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a starter waits to hear that the lander started. One that
/// waits for a restarting lander's lock is still not heard of then.
const START_WAIT: Duration = Duration::from_secs(2);

const CMD: &str = "swl land";

/// What `swl land` was asked, without `--foreground`.
#[derive(Debug, Default)]
pub(crate) struct Request {
    /// The changes (workspaces or MRs); the entries' names with `--drop`
    /// and `--log`.
    pub(crate) targets: Vec<PathBuf>,
    pub(crate) workspace: Option<PathBuf>,
    pub(crate) from: Option<String>,
    pub(crate) flags: Flags,
    pub(crate) bump: bool,
    pub(crate) drop: bool,
    pub(crate) follow: bool,
    pub(crate) log: bool,
    /// `--all`: every change that is ready, instead of the targets.
    pub(crate) all: bool,
    /// With `--all`: queue without asking.
    pub(crate) yes: bool,
    /// With `--all`: print the set and queue nothing.
    pub(crate) dry_run: bool,
}

/// `swl land` with `config`, as `request` asks.
pub(crate) fn run(config: &Config, request: Request) -> Result<ExitCode> {
    let paths = Paths::of(config)?;
    let cwd = workspace_location::current_dir()?;
    if request.log {
        return show_log(config, &paths, &cwd, &request.targets);
    }
    if request.drop {
        return drop_entries(config, &paths, &cwd, &request.targets);
    }
    let reader = forge::ForgeReader::from_env();
    let targets = match request.all {
        true => match all_targets(config, &cwd, &request)? {
            Some(targets) => targets,
            None => return Ok(ExitCode::SUCCESS),
        },
        false => targets(config, &cwd, &request, &reader)?,
    };
    for target in &targets {
        if let Target::Workspace(root) = target {
            check_workspace(config, root)?;
        }
    }
    let items = items(config, targets, request.flags, &Fetcher::new(true), &reader)?;
    let mut queued: Vec<String> = Vec::new();
    if !items.is_empty() || request.bump {
        // The lander pushes and merges with fj's login: none, nothing is
        // queued.
        forge::FjWriter::from_env()?;
        paths.socket()?;
        let now = now_secs();
        let (said, work) = queue::update(&paths, |q| {
            let mut said = Vec::new();
            let mut queue_now = Vec::new();
            for item in &items {
                match &item.target {
                    Target::Gone { arg, mr } => {
                        if let Some(i) = q.find(arg).filter(|&i| !q.entries[i].state.live()) {
                            let e = q.entries.remove(i);
                            q.finish(&e.name, "landed", "", None, now);
                        }
                        let text = format!(
                            "landed: no workspace {arg}: the MR of its branch, {mr}, is merged"
                        );
                        said.push((item.name.clone(), Tone::Good, text));
                    }
                    _ => queue_now.push(item.clone()),
                }
            }
            said.extend(q.enqueue(&queue_now, now));
            if request.bump {
                said.push((queue::BUMP.to_string(), Tone::Plain, q.request_bump()));
            }
            (said, q.has_work())
        })?;
        for (name, tone, text) in said {
            style::say(&format!("{CMD}: {name}"), tone, text);
            queued.push(name);
        }
        if work {
            let woke = wake_or_start(config, &paths)?;
            style::say(
                CMD,
                Tone::Plain,
                format!("{woke}; swl land --follow shows the queue, swl ls lists it"),
            );
        }
    }
    match request.follow {
        true => follow_queue::run(config, &paths, &queued),
        false => Ok(ExitCode::SUCCESS),
    }
}

/// What `swl land --all` queues: every change that is ready ([`all::read`]),
/// printed with those left out; once the owner says yes on the terminal,
/// or at once with `--yes`. `None` for `--dry-run`, which queues nothing.
/// Refused without a terminal unless `--yes` (before the forge is read),
/// and when the owner does not say yes (exit 2).
fn all_targets(config: &Config, cwd: &Path, request: &Request) -> Result<Option<Vec<Target>>> {
    let asks = !request.yes && !request.dry_run;
    if asks && !all::can_ask() {
        all::refuse_without_terminal()?;
    }
    if !request.dry_run {
        // The lander pushes and merges with fj's login: none, nothing is
        // asked or queued.
        forge::FjWriter::from_env()?;
    }
    let reader = forge::ForgeReader::from_env().memoised();
    let set = all::read(config, cwd, &reader);
    for line in set.lines() {
        style::out(line);
    }
    if request.dry_run {
        style::say(CMD, Tone::Plain, "--dry-run: nothing was queued");
        return Ok(None);
    }
    if set.ready.is_empty() {
        return Ok(Some(Vec::new()));
    }
    if asks && !all::confirm(set.ready.len())? {
        bail!("not confirmed: nothing was queued");
    }
    Ok(Some(set.targets()))
}

/// What `request` names to queue: each argument, resolved as `swl land`
/// resolves it ([`plan::target`]); else the consumer MR of `--from`, or
/// the workspace of `--workspace` or the one that encloses the current
/// directory (none encloses it: refused); none for `--follow` or `--bump`
/// alone.
fn targets(
    config: &Config,
    cwd: &Path,
    request: &Request,
    reader: &dyn PrReader,
) -> Result<Vec<Target>> {
    if !request.targets.is_empty() {
        return request
            .targets
            .iter()
            .map(|arg| plan::target(config, cwd, &arg.to_string_lossy(), reader))
            .collect();
    }
    let workspace = request
        .workspace
        .as_deref()
        .map(|w| workspace_location::resolve(config, cwd, Some(w)))
        .transpose()?;
    if let Some(from) = &request.from {
        return Ok(vec![Target::Mr {
            from: from.clone(),
            workspace,
        }]);
    }
    if let Some(root) = workspace {
        return Ok(vec![Target::Workspace(root)]);
    }
    if request.follow || request.bump {
        return Ok(Vec::new());
    }
    match workspace_location::enclosing(config, cwd)? {
        Some(root) if workspace_location::is_workspace(config, &root)? => {
            Ok(vec![Target::Workspace(root)])
        }
        _ => bail!("not in a workspace: give the workspace or MR to land"),
    }
}

/// Refuses, before anything is queued, a workspace target that the land
/// run would not land: a directory that is no workspace (neither in the
/// configured workspaces root nor with `.swl`), one without a consumer
/// checkout, or one whose consumer checkouts are each detached or on their
/// base branch: none holds a change.
fn check_workspace(config: &Config, root: &Path) -> Result<()> {
    let shown = workspace_link::path(root);
    if !workspace_location::is_workspace(config, root)? {
        bail!(
            "{shown} is not a workspace (none in {}, and no .swl): give the workspace or MR to \
             land; nothing was queued",
            config.workspaces()?.display()
        );
    }
    let ws = Workspace::scan(root)?;
    let consumers: Vec<_> = ws.checkouts.iter().filter(|c| c.is_consumer()).collect();
    if consumers.is_empty() {
        bail!("{shown} has no consumer checkout: nothing to land; nothing was queued");
    }
    let mut at = Vec::new();
    for c in consumers {
        let base = crate::bump::base_branch(config.base_for(&c.name));
        let branch = git_ok(&c.dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
        match branch.as_deref() {
            None => at.push(format!("{}: detached", c.name)),
            Some(b) if b == base => at.push(format!("{}: on its base branch {base}", c.name)),
            Some(_) => return Ok(()),
        }
    }
    bail!(
        "{shown}: no consumer checkout holds a change ({}): nothing to land; nothing was queued",
        at.join("; ")
    )
}

/// The items of `targets` with `flags`, each once, in the order they
/// land ([`plan::order`]).
fn items(
    config: &Config,
    targets: Vec<Target>,
    flags: Flags,
    fetcher: &Fetcher,
    reader: &dyn PrReader,
) -> Result<Vec<Item>> {
    let mut items: Vec<Item> = Vec::new();
    for target in targets {
        let mut item = plan::item(config, target, fetcher, reader)?;
        check_titles(config, &item, fetcher, reader)?;
        item.flags = flags;
        if let Some(same) = items.iter().find(|i| i.target == item.target) {
            bail!("{} is given twice", same.name);
        }
        items.push(item);
    }
    let order = plan::order(&items);
    let mut slots: Vec<Option<Item>> = items.into_iter().map(Some).collect();
    Ok(order
        .into_iter()
        .map(|i| slots[i].take().expect("each index once"))
        .collect())
}

/// Check the requested MR and its named entries before touching the queue:
/// a hold on one ([`crate::forge::PrInfo::landing_hold`]), or an open one
/// whose head declares `swan-lake-next…` fork branches
/// ([`land::next_forks_hold`]).
fn check_titles(
    config: &Config,
    item: &Item,
    fetcher: &Fetcher,
    reader: &dyn PrReader,
) -> Result<()> {
    for from in item.own.iter().chain(&item.entries) {
        let (repo, n) = start::parse_from(from)?;
        let Some(info) = reader.pr(&repo, n)? else {
            continue;
        };
        if let Some(why) = info.landing_hold(&MrRef::new(&repo, n).link()) {
            bail!("{why}; nothing was queued");
        }
        if info.state == PrState::Open
            && let Some(why) = land::next_forks_hold(config, None, &repo, n, &info.head_sha)?
        {
            bail!("{why}; nothing was queued");
        }
    }
    if let Target::Workspace(root) = &item.target {
        let rows = status::collect(&Workspace::scan(root)?, config, reader, fetcher)?;
        if let Some(why) = status::landing_hold(&rows) {
            bail!("{why}; nothing was queued");
        }
    }
    Ok(())
}

/// The name of the entry that `arg` names: an MR, or the name of the
/// workspace it names, else the argument itself.
fn entry_name(config: &Config, cwd: &Path, arg: &Path) -> String {
    let text = arg.to_string_lossy();
    if start::parse_from(&text).is_ok() {
        return text.into_owned();
    }
    match workspace_location::find(config, cwd, arg) {
        Ok(Some(root)) => workspace_link::name_of(&root),
        _ => text.into_owned(),
    }
}

/// `swl land --drop X…`: each entry removed from the queue; an error for
/// one that is not there.
fn drop_entries(config: &Config, paths: &Paths, cwd: &Path, args: &[PathBuf]) -> Result<ExitCode> {
    if args.is_empty() {
        bail!("--drop: name the entries to drop (swl ls lists the queue)");
    }
    let names: Vec<String> = args.iter().map(|a| entry_name(config, cwd, a)).collect();
    let now = now_secs();
    let dropped = queue::update(paths, |q| {
        names
            .iter()
            .map(|n| (n.clone(), q.drop_entry(n, now)))
            .collect::<Vec<_>>()
    })?;
    let mut missing = Vec::new();
    for (name, was) in dropped {
        match was {
            Some(was) => style::say(
                &format!("{CMD}: {name}"),
                Tone::Plain,
                format!("dropped (it was {was})"),
            ),
            None => missing.push(name),
        }
    }
    if paths.lander_runs() {
        let _ = hello(paths, &super::version());
    }
    if !missing.is_empty() {
        bail!(
            "not in the lander's queue: {} (swl ls lists it)",
            missing.join(", ")
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// `swl land --log [X]`: the newest log, or the lines about the entry X
/// in every log.
fn show_log(config: &Config, paths: &Paths, cwd: &Path, args: &[PathBuf]) -> Result<ExitCode> {
    let name = match args {
        [] => None,
        [arg] => Some(entry_name(config, cwd, arg)),
        _ => bail!("--log takes one entry at most"),
    };
    if log::latest(&paths.logs()).is_none() {
        style::say(
            CMD,
            Tone::Plain,
            format!("the lander has no log in {}", paths.logs().display()),
        );
        return Ok(ExitCode::SUCCESS);
    }
    let mut stdout = anstream::stdout();
    for line in log::read(&paths.logs(), name.as_deref())? {
        let _ = writeln!(stdout, "{line}");
    }
    Ok(ExitCode::SUCCESS)
}

/// Says `version` to the lander of `paths`; its reply.
pub(crate) fn hello(paths: &Paths, version: &str) -> Result<Reply> {
    let socket = paths.socket()?;
    let stream = UnixStream::connect(socket)
        .with_context(|| format!("connecting to {}", socket.display()))?;
    stream.set_read_timeout(Some(HELLO_TIMEOUT))?;
    stream.set_write_timeout(Some(HELLO_TIMEOUT))?;
    let hello = Hello {
        version: version.to_string(),
    };
    (&stream).write_all(format!("{}\n", serde_json::to_string(&hello)?).as_bytes())?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    serde_json::from_str(&line).with_context(|| format!("reading the lander's reply {line:?}"))
}

/// Wakes the lander, so that it takes up the queue now; or starts this
/// swl as the lander, when none answers, or when the one that answers
/// runs another swl (it restarts once its run in flight ends, and this
/// one waits for it). What it did.
pub(crate) fn wake_or_start(config: &Config, paths: &Paths) -> Result<String> {
    match hello(paths, &super::version()) {
        Ok(Reply::Woken) => Ok("the lander takes it up".to_string()),
        Ok(Reply::Restart { version }) => {
            start(config, paths)?;
            Ok(format!(
                "the lander ran {version}: it ends its run in flight, then this swl takes over"
            ))
        }
        Err(e) if paths.lander_runs() => {
            tracing::debug!(error = %format!("{e:#}"), "the lander does not answer yet");
            Ok("the lander takes it up".to_string())
        }
        Err(_) => {
            start(config, paths)?;
            Ok("started the lander".to_string())
        }
    }
}

/// Makes the calling process's child the leader of a new session, with no
/// controlling terminal, so that it outlives the terminal.
fn new_session() -> std::io::Result<()> {
    unsafe extern "C" {
        fn setsid() -> i32;
    }
    // SAFETY: setsid takes no arguments and only changes the process's own
    // session; it is async-signal-safe, as a pre_exec hook must be.
    match unsafe { setsid() } {
        -1 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// What a dev shell, direnv or a workspace's `.envrc.local` set, which the
/// lander must not pass on to what it runs.
const STARTER_ONLY_VARS: &[&str] = &[
    "DIRENV_DIR",
    "DIRENV_FILE",
    "DIRENV_DIFF",
    "DIRENV_WATCHES",
    "IN_NIX_SHELL",
    "SWAN_LAKE_OVERRIDES",
];

/// `path` (a `PATH`) without the directories of a workspace: its wrappers
/// would apply that workspace's overrides to every nix the lander runs,
/// and the workspace may be removed while the lander lives on.
fn lander_path(path: &OsStr, workspaces: &Path) -> OsString {
    let real = workspaces.canonicalize().ok();
    let kept = std::env::split_paths(path).filter(|dir| {
        !(dir.ends_with(WRAPPER_DIR)
            || dir.starts_with(workspaces)
            || real.as_deref().is_some_and(|r| dir.starts_with(r)))
    });
    std::env::join_paths(kept).unwrap_or_else(|_| path.to_os_string())
}

/// Starts this swl as the lander of `paths`, detached: in a session of its
/// own, in the umbrella, its stdout and stderr in a new log. Its
/// environment is its starter's without what belongs to a workspace or a
/// dev shell ([`lander_path`], [`STARTER_ONLY_VARS`]). Waits up to
/// [`START_WAIT`] for it to answer a hello, or to end: one that ends
/// without another lander of this swl running is an error, saying why.
pub(crate) fn start(config: &Config, paths: &Paths) -> Result<()> {
    paths.make_dir()?;
    let log_path = log::new_file(&paths.logs(), now_secs());
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("opening the log {}", log_path.display()))?;
    let mut cmd = Command::new(crate::swl_exe()?);
    if let Some(p) = config.explicit_path() {
        cmd.arg("--config").arg(p);
    }
    cmd.args(["--color", "never", "lander-daemon", "--log-file"])
        .arg(&log_path)
        .current_dir(&paths.umbrella)
        .stdin(Stdio::null())
        .stdout(log_file.try_clone()?)
        .stderr(log_file);
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", lander_path(&path, &config.workspaces()?));
    }
    for var in STARTER_ONLY_VARS {
        cmd.env_remove(var);
    }
    // SAFETY: the hook only calls setsid ([`new_session`]).
    unsafe {
        cmd.pre_exec(new_session);
    }
    let mut child = cmd.spawn().context("starting the lander")?;
    let mine = super::version();
    let deadline = Instant::now() + START_WAIT;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            let why = StartFailed::read(paths)
                .filter(|f| f.pid == child.id())
                .map(|f| f.error)
                .or_else(|| last_line(&log_path))
                .unwrap_or_else(|| format!("it exited with {status}"));
            bail!(
                "the lander did not start: {why} (its log: {})",
                log_path.display()
            );
        }
        if matches!(hello(paths, &mine), Ok(Reply::Woken)) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// The last line of the file at `path`, if any.
fn last_line(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().last().map(str::to_string)
}

/// Starts the lander when its queue has work and none runs: what every swl
/// command but the lander's own (and the shims) does first, so that a
/// crash or a reboot loses nothing. Quiet, but for a lander that would not
/// start: for [`BACKOFF_SECS`] after a failed start of this swl it says
/// why and starts none.
pub(crate) fn ensure_running(config: &Config) {
    let Ok(paths) = Paths::of(config) else {
        return;
    };
    if paths.socket.is_none() || !paths.queue().exists() || paths.lander_runs() {
        return;
    }
    if !queue::read(&paths).is_ok_and(|q| q.has_work()) {
        return;
    }
    let now = now_secs();
    if let Some(failed) = StartFailed::read(&paths).filter(|f| f.holds_back(&super::version(), now))
    {
        style::tell(
            "swl",
            Tone::Warn,
            format!(
                "the lander's queue has work, but {}; swl tries again from {}, swl land of a \
                 change at once",
                failed.text(),
                log::timestamp(failed.at + BACKOFF_SECS)
            ),
        );
        return;
    }
    if let Err(e) = start(config, &paths) {
        style::tell(
            "swl",
            Tone::Warn,
            format!("the lander's queue has work, but {e:#}"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lander_path_drops_wrapper_dirs_and_whatever_lies_in_a_workspace() {
        let path = OsStr::new(
            "/ws/SL-1-x/.swl/bin:/nix/store/abc-git/bin:/elsewhere/SL-2/.swl/bin:\
             /ws/SL-3-y/swan-lake/bin:/usr/bin:/wsx/bin",
        );
        assert_eq!(
            lander_path(path, Path::new("/ws")),
            OsString::from("/nix/store/abc-git/bin:/usr/bin:/wsx/bin")
        );
        assert_eq!(
            lander_path(OsStr::new("/usr/bin"), Path::new("/ws")),
            OsString::from("/usr/bin")
        );
    }
}
