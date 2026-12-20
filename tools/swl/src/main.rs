mod agent_hooks;
mod ancestry;
mod behind_promoted;
mod bump;
mod check;
mod ci;
mod ci_log;
mod common_next;
mod config;
mod env;
mod experiment;
mod finalize;
mod flake_text;
mod follow;
mod forge;
mod fork;
mod git;
mod github;
mod hook;
mod inherited_failure;
mod land;
mod lander;
mod lock;
mod lock_change;
mod lock_rules;
mod logging;
mod ls;
mod manifest;
mod memo;
mod merge_driver;
mod mr_ref;
mod nix;
mod nix_args;
mod open_mrs;
mod package;
mod pin_policy;
mod promote;
mod publish;
mod refresh;
mod remote_hosts;
mod report;
mod run_lock;
mod shim;
mod stacked;
mod start;
mod status;
mod status_tree;
mod style;
mod tempdir;
mod version;
mod views;
mod workspace;
mod workspace_link;
mod workspace_location;
mod ws_add;
mod ws_clone;
mod ws_prune;
mod ws_remove;

use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use crate::{check::Event, config::Config, forge::AnonApi, shim::Tool, workspace::Workspace};

#[derive(Parser)]
#[command(
    name = "swl",
    version = version::VERSION.as_str(),
    about = "Swan Lake cross-repo workspaces: checkouts, input overrides, the nix/nh/deploy shims, manifests and CI"
)]
struct Cli {
    /// Repos config [default: $SWL_CONFIG, else $XDG_CONFIG_HOME/swl/repos.toml]
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Colour the output: auto is on a terminal, unless NO_COLOR is set (CLICOLOR_FORCE forces it)
    #[arg(long, global = true, value_name = "WHEN", default_value = "auto")]
    color: style::ColorWhen,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Manage the workspace's checkouts
    Ws {
        #[command(subcommand)]
        command: WsCommands,
    },
    // In `about`, not a doc comment, so that rustdoc does not read the
    // placeholders as HTML tags.
    #[command(
        about = "Create or finish a workspace for one change: <name> <consumer>... <repo>@<input>...; or join a published one: <consumer>#<MR> (or --from <consumer>#<MR>)"
    )]
    Start {
        /// Workspace name, e.g. SL-0060-foo, whose lower-case form is the branch; or a published consumer MR to join, e.g. swan-lake#12, as with --from
        #[arg(
            value_name = "NAME|CONSUMER#MR",
            required_unless_present = "from",
            conflicts_with = "from"
        )]
        name: Option<String>,
        /// Checkouts: at least one consumer, and <repo>@<input> shared checkouts; none with a consumer MR
        #[arg(conflicts_with = "from")]
        checkouts: Vec<String>,
        /// Join a published consumer MR, e.g. swan-lake#12, with the shared MRs its swl.toml names: the explicit form of the consumer MR argument
        #[arg(long, value_name = "CONSUMER#MR")]
        from: Option<String>,
        /// Workspace directory [default: configured workspaces/<name or consumer branch>]
        #[arg(long, value_name = "DIR")]
        workspace: Option<PathBuf>,
        /// Branch of every checkout [default: <name> lower-cased]
        #[arg(long, conflicts_with = "from")]
        branch: Option<String>,
        /// Do not fetch the sources; use the refs they already have
        #[arg(long)]
        no_fetch: bool,
        /// On success, print only the absolute workspace directory to stdout; send progress to stderr
        #[arg(long)]
        print_workspace: bool,
    },
    /// Write each consumer's .envrc.local and the workspace's nix, nh and deploy wrappers
    Env {
        /// Workspace name, ticket ID or path (alternative to --workspace)
        #[arg(value_name = "WORKSPACE", conflicts_with = "workspace")]
        workspace_name: Option<PathBuf>,
        /// Workspace name, ticket ID or path [default: enclosing workspace]
        #[arg(long, value_name = "WORKSPACE")]
        workspace: Option<PathBuf>,
        /// Overwrite a .envrc.local that swl did not write
        #[arg(long)]
        force: bool,
    },
    /// Where the change stands: per checkout or MR its stage, the next step and who it waits for
    #[command(
        after_help = "Exit status: 0, but 2 on errors. With --follow, when it stops by itself (settled, or at the deadline), the most actionable of the rows: 0 when nothing waits (landed, or no MR needed), 3 when a row waits for the owner, else 4 for anyone, else 5 when the deadline came while a row waited for nobody (CI, a mirror, the forge; an unknown row too); 2 on errors, also when the first look fails, after 3 failed looks in a row, or a look still failing at the deadline. A followed workspace that is gone (landed or removed) ends it at once with 0. Ctrl-C just stops."
    )]
    Status {
        /// Workspace name, ticket ID or path (alternative to --workspace); or a published consumer MR, e.g. swan-lake#12, as with --from
        #[arg(
            value_name = "WORKSPACE|CONSUMER#MR",
            conflicts_with = "workspace",
            conflicts_with = "from"
        )]
        workspace_name: Option<PathBuf>,
        /// Workspace name, ticket ID or path [default: enclosing workspace]
        #[arg(long, value_name = "WORKSPACE", conflicts_with = "from")]
        workspace: Option<PathBuf>,
        /// A published consumer MR, e.g. swan-lake#12, without a workspace: the explicit form of the consumer MR argument
        #[arg(long, value_name = "CONSUMER#MR")]
        from: Option<String>,
        /// Do not fetch; use the refs already known
        #[arg(long)]
        no_fetch: bool,
        /// Keep reading and redraw it as CI, the mirror and the forge move, with a log of the changes; read-only: it acts on nothing and takes no lock. On a terminal until Ctrl-C (or --timeout); without one, a line per change, until settled
        #[arg(long)]
        follow: bool,
        /// With --follow: stop once nothing can move on its own, when no row waits for nobody; implied without a terminal
        #[arg(long, requires = "follow")]
        until_settled: bool,
        /// With --follow: seconds before it stops [default: none on a terminal, 3600 without]
        #[arg(long, requires = "follow", value_name = "SECONDS")]
        timeout: Option<u64>,
        /// With --follow: seconds between looks; at least 1
        #[arg(
            long,
            default_value_t = 10,
            requires = "follow",
            value_name = "SECONDS"
        )]
        interval: u64,
    },
    /// All work in progress: each workspace's stage, waits and next step, the consumers whose locked experiment of common (common-next…) is behind their locked common, those whose locked common is behind its promotion branch (swl bump moves them), and the forge's open MRs that no workspace holds; with --local, each workspace's checkouts from local git only
    #[command(
        after_help = "Exit status: 0, but 2 on errors. With --follow, when it stops by itself (settled, or at the deadline), the most actionable of every workspace's rows: 0 when nothing waits (landed, or no MR needed), 3 when a row waits for the owner, else 4 for anyone, else 5 when the deadline came while a row waited for nobody (CI, a mirror, the forge; an unknown row too, but with --no-fetch not one unknown only as the forge is not read, which waits for anyone); 2 on errors, also when the first look fails, after 3 failed looks in a row, or a look still failing at the deadline. Ctrl-C just stops."
    )]
    Ls {
        /// Do not fetch or ask the forge: the workspaces and the consumers behind common only, from the refs already known
        #[arg(long)]
        no_fetch: bool,
        /// Each workspace's checkouts from local git only: repo, branch, commits not on origin (+N) and uncommitted changes (dirty); no forge, no network, no stage
        #[arg(long, short = 'l', conflicts_with = "no_fetch")]
        local: bool,
        /// Keep reading and redraw it as CI, the mirror and the forge move, with a log of the changes; read-only: it acts on nothing and takes no lock. On a terminal until Ctrl-C (or --timeout); without one, a line per change, until settled
        #[arg(long, conflicts_with = "local")]
        follow: bool,
        /// With --follow: stop once nothing can move on its own, when no row waits for nobody; implied without a terminal
        #[arg(long, requires = "follow")]
        until_settled: bool,
        /// With --follow: seconds before it stops [default: none on a terminal, 3600 without]
        #[arg(long, requires = "follow", value_name = "SECONDS")]
        timeout: Option<u64>,
        /// With --follow: seconds between looks; at least 1
        #[arg(
            long,
            default_value_t = 10,
            requires = "follow",
            value_name = "SECONDS"
        )]
        interval: u64,
        /// Wrap the MR titles at N columns, continuation lines under the title column; on a terminal they wrap at its width without it
        #[arg(long, conflicts_with = "local", value_name = "N", value_parser = clap::value_parser!(usize))]
        width: Option<usize>,
    },
    /// Land changes: queue them for the lander, which lands them together in a merge train across every repo (a leg swl-train/<repo> per repo, one CI round each, merge commits on master, each consumer relocked to common's head, common promoted; no bump MRs); with --direct or --force, or naming common/zwanenzang, each on its own once its consumer MR is on its base and its CI green against the shared MRs' heads (merge the shared MRs, promote, finalize, push and merge each consumer MR, then remove the workspace); --all queues every change that is ready, after y/N; or land them in-process (--foreground)
    #[command(
        after_help = "swl land X... queues the changes for the lander and returns. The lander is a daemon per user and umbrella that swl land starts when none runs (its socket in $XDG_RUNTIME_DIR; its queue and logs in <umbrella>/.swl-lander). What is queued without --direct or --force, and whose swl.toml names MRs of common only (not common/zwanenzang), rides the merge train: one train at a time across every repo, a leg per repo (common, each consumer, any other repo with an MR aboard): swl-train/<repo> is master plus a --no-ff merge of each MR aboard in queue order (MR branches are never rebased), then for a consumer swl's closing commit 'swl: train <n>: relock ...', which relocks common (and an idle common-next) to common's head in the train and deletes the swl.toml the merges brought (an add/add conflict on swl.toml is none). swl force-pushes each leg, keeps one draft MR 'WIP: swl: train <repo>' per repo whose CI gates the leg (swl ls lists it as a train MR, with no step), and pushes the consumers' legs once common's mirror has common's head. A leg with master's tree (no MR, nothing to relock) has nothing to test: no branch, MR or CI. A leg with the tree of its one MR's head (the MR current with master, nothing to relock) runs no train CI either: no branch or MR, the MR's own CI (its head's combined status) is the leg's, waited for while pending; red parks it as a red train does. A rider behind master gets a train CI run. A shared change boards whole: one of its MRs a draft without a WIP: title, its own CI failing, waiting for a publish, or conflicting with master or an MR ahead of it leaves the whole change out, parked for anyone, in one notification; a WIP: draft boards, marked ready as it boards (its title without the prefix). A master moved, an MR's head moved, or an entry left: the train is built again, with what was queued meanwhile, and a leg that comes out as it was keeps its head and its CI (common's master moved: every leg's CI runs again, the consumers relocking to it; only a consumer's master moved, and nothing new aboard: that leg alone). Red in any leg: a train of one change parks it for anyone, of several parks them all for the owner in one notification naming the red repos. Green in every leg: every master is fetched again (one moved: nothing pushed, built again), then common's master and swan-lake-current are pushed to common's head in one atomic push, then each other master, fast-forward (the owner's pushes, as --direct); a leg whose master moved meanwhile is rolled forward (rebuilt on it, its CI again, then pushed). Each MR of a landed leg is marked merged, its branch deleted, its clean workspace removed; the leg's train MR is marked merged at its head, its branch kept (closed with a comment when the forge refuses), and the next train opens a new one. Once common has landed, the train goes on however often a look fails. No bump follows: the next train's closing commits relock a consumer behind common. What is queued meanwhile boards the next train, or this one when it is built again. The changes with --direct or --force, or naming common/zwanenzang, land on their own as --foreground does, never while a train runs: in a lane per consumer repo, side by side; one queued while others land joins the end of its lane (with --direct or --force, the front; queued already, it takes them from its next run); a landing of common holds the later lanes until it is promoted; no train forms while one of them runs (swl ls: queued, waits for <it>). A change that stops on the owner or anyone, or fails 3 times in a row, stays in the queue (swl ls shows it) until swl land of it queues it again or --drop removes it; one that landed leaves it (swl land --log shows its lines). --bump runs swl bump once nothing else is queued. After each landing (a train's, or a change's on its own) the lander runs swl views quietly: what moved, and each view skipped or failed as a warning, in its log and in --watch (running views meanwhile); no entry's state changes. notify-send tells each stop and the drained queue. Any swl command starts the lander when its queue has work and none runs; it exits after 10 minutes without work, and a newer swl that queues takes over once its run in flight ends.\n\nswl land --all queues every change that is ready: each open MR into its repo's master, in every configured repo, that no other open MR's swl.toml names, with the MRs its swl.toml names, when swl status of it waits only on the owner or on CI (its own CI pending too; a WIP: draft read as ready, which the lander marks ready as it boards; a swl refresh step does not count, the landing rebases or relocks). Left out, each with its reason: swl's own MRs (train MRs, swl-bump-common, a running experiment's), an MR into another branch, a change with an MR closed, a draft without a WIP: title or its own CI failing, one that waits for anyone or for a publish (also in its workspace), or whose status cannot be read. It prints what is ready and what is left out; with --dry-run it queues nothing; else on a terminal it asks y/N first (anything but y or yes queues nothing, exit 2), --yes queues without asking, and without a terminal it refuses unless --yes (exit 2). With nothing ready it queues nothing (exit 0). --all --watch queues, then watches.\n\n--foreground (and --dry-run) lands in-process: one change once (--follow keeps going), several changes followed. Such a run (but a dry run) locks the repos it writes to: another land or bump of them stops, also while the lander holds them. Following, a run that fails (a fetch, the forge) is tried again at the next --interval; the change fails after 3 failures in a row, or when the deadline comes while it fails, or at once on a refusal that running again would not clear (a workspace layout that swl start refuses; common's MR alone that lands with a consumer MR). Common's MR alone, in the workspace of its branch that holds other consumers: refused when one of them names it in its swl.toml (land that consumer MR instead), else landed in a workspace of its own, <workspaces>/<branch>-swan-lake-common. With several changes, an argument naming a workspace that is gone counts as landed when its branch has a merged MR (landing removes the workspace), so that rerunning the same command line resumes; one that names nothing (no workspace, no MR, no merged MR of its branch) fails the run before it lands anything.\n\nExit status: queueing (--drop, --log), 0 when done, 2 on errors; --watch, as --foreground for the changes queued with it (without, every entry). --foreground: 0 when everything has landed or there is nothing to land (and for a dry run), 3 when the next step waits for the owner, 4 for anyone, 5 for nobody (CI, a mirror, the forge: rerun later; following, the deadline came while it waited for nobody), 2 on errors, also when another land or bump holds a repo. Following, the most actionable of the changes' stops."
    )]
    Land {
        /// Print what would be done; write nothing (in-process, as --foreground). With --all: print what is ready and what is left out, and queue nothing
        #[arg(long)]
        dry_run: bool,
        /// Queue every change that is ready: each open MR into its repo's master, in every configured repo, that waits only on the owner or on CI (its own CI pending too), with the MRs its swl.toml names; on a terminal it prints them, and what is left out with why, then asks y/N
        #[arg(long, conflicts_with_all = ["targets", "workspace", "from", "foreground", "follow", "drop", "log"])]
        all: bool,
        /// With --all: queue without asking; without a terminal, --all refuses without it
        #[arg(long, requires = "all", conflicts_with = "dry_run")]
        yes: bool,
        /// Keep the workspace when everything has landed
        #[arg(long)]
        keep: bool,
        /// As the owner: merge each MR by pushing its head to its base, then mark it merged on the forge; does not wait for an MR's own CI (the consumers' gate before shared MRs merge still does). Queued: first in its lane, and on its own rather than in a merge train
        #[arg(long)]
        direct: bool,
        /// Merge also an MR whose CI is failing, and skip the consumers' CI gate; implies --direct
        #[arg(long)]
        force: bool,
        /// Workspace name, ticket ID or path (alternative to --workspace); or a published MR, e.g. swan-lake#12 (as with --from) or swan-lake-common#5 (common's alone). Several: each lands, common first, then its dependents, the given order breaking ties; an MR of common that another's swl.toml names lands with that one. With --drop and --log: the lander's entries
        #[arg(value_name = "WORKSPACE|REPO#MR")]
        targets: Vec<PathBuf>,
        /// Workspace name, ticket ID or path [default: enclosing workspace; with a consumer MR, configured workspaces/<consumer branch>]
        #[arg(long, value_name = "WORKSPACE")]
        workspace: Option<PathBuf>,
        /// A published consumer MR, e.g. swan-lake#12: swl start it first (or reuse its workspace); the explicit form of the consumer MR argument
        #[arg(long, value_name = "CONSUMER#MR")]
        from: Option<String>,
        /// Land in-process instead of queueing for the lander, as for tests and debugging; stops where the lander holds the repos
        #[arg(long)]
        foreground: bool,
        /// With --foreground: keep going where the next step waits for nobody (CI, a mirror, the forge), looking again every --interval, until it has landed, a step waits for the owner or anyone, or --timeout; a table on a terminal. At the end, when everything landed and a consumer locks common behind its promotion branch, swl bump, followed too
        #[arg(long)]
        follow: bool,
        /// swl bump: once nothing else is in the lander's queue; at the end of a followed --foreground run also when no consumer is behind; not with --dry-run
        #[arg(long)]
        bump: bool,
        /// With --foreground: seconds to wait for the mirror and the forge [default: 300]; following, for the whole run [default: 3600]
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u64>,
        /// With --foreground: seconds between checks while waiting [default: 10]; at least 1 when following
        #[arg(long, value_name = "SECONDS")]
        interval: Option<u64>,
        /// Show the lander's queue live, after queueing the changes given (if any), until it has no work, ending with how long each landed entry took from queued to landed and each landed train from its first build to the push of master; Ctrl-C ends the watch, not the landings
        #[arg(long, conflicts_with_all = ["foreground", "dry_run", "drop", "log"])]
        watch: bool,
        /// Remove the entries given from the lander's queue
        #[arg(long, conflicts_with_all = ["foreground", "dry_run", "log", "bump", "direct", "force", "keep"])]
        drop: bool,
        /// Print the lander's newest log; with an entry, its lines in every log (kept 30 days)
        #[arg(long, conflicts_with_all = ["foreground", "dry_run", "bump", "direct", "force", "keep"])]
        log: bool,
    },
    /// Rebase the change's open MR branches onto their bases and push them with a lease, shared MRs first, then the consumers
    #[command(
        after_help = "Exit status: 0 when every MR branch contains its base or was rebased (and for a dry run), 3 when the next step waits for the owner, 4 for anyone, 5 for nobody (the forge: rerun later), 2 on errors."
    )]
    Refresh {
        /// Print what would be rebased and pushed; write nothing
        #[arg(long)]
        dry_run: bool,
        /// Workspace name, ticket ID or path (alternative to --workspace)
        #[arg(value_name = "WORKSPACE", conflicts_with = "workspace")]
        workspace_name: Option<PathBuf>,
        /// Workspace name, ticket ID or path [default: enclosing workspace]
        #[arg(long, value_name = "WORKSPACE")]
        workspace: Option<PathBuf>,
        /// Seconds to wait for the forge to show a pushed head
        #[arg(long, default_value_t = 300, value_name = "SECONDS")]
        timeout: u64,
        /// Seconds between checks while waiting
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        interval: u64,
    },
    /// Bump common's inputs forward and push that to its master, promote it, then a bump MR per consumer moving common there, merged
    #[command(
        after_help = "Exit status: 0 when everything is bumped or there is nothing to bump (and for a dry run), 3 when a step waits for the owner, 4 for anyone, 5 for nobody (CI, a mirror, the forge: rerun later; with --follow, the deadline came while it waited for nobody), 2 on errors, also when another land or bump holds a repo. With --follow, a run that fails (a fetch, the forge) is tried again at the next --interval; it fails after 3 failures in a row, or when the deadline comes while it fails."
    )]
    Bump {
        /// Print the plan; write nothing
        #[arg(long)]
        dry_run: bool,
        /// Run nix flake check --no-build on each relocked tree before committing it
        #[arg(long)]
        check: bool,
        /// Keep going where a step waits for nobody (CI, a mirror, the forge), looking again every --interval, until everything is bumped, a step waits for the owner or anyone, or --timeout; a table on a terminal
        #[arg(long)]
        follow: bool,
        /// Seconds to wait for the mirror and the forge [default: 300]; with --follow, for the whole run [default: 3600]
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u64>,
        /// Seconds between checks while waiting; at least 1 with --follow
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        interval: u64,
    },
    /// Fast-forward each repo's view, its umbrella checkout on master, to the repo's base
    #[command(
        after_help = "Exit status: 0 when every view is up to date, fast-forwarded or skipped with a warning, 2 on errors."
    )]
    Views {
        /// Do not fetch; use the refs already known
        #[arg(long)]
        no_fetch: bool,
    },
    // In `about`, not a doc comment, so that rustdoc does not read the
    // placeholder as an HTML tag.
    #[command(
        about = "Fast-forward common's promotion branch to <rev> of its master, then wait for its declared sources",
        after_help = "Exit status: 0 when promoted and mirrored, also when it was already (and for a dry run), 3 when the next step waits for the owner, 5 for nobody (the mirror: rerun later), 2 on errors."
    )]
    Promote {
        /// A commit of common's master [default: its origin/master]
        rev: Option<String>,
        /// Print what would be pushed; write nothing
        #[arg(long)]
        dry_run: bool,
        /// Seconds to wait for the mirror
        #[arg(long, default_value_t = 300, value_name = "SECONDS")]
        timeout: u64,
        /// Seconds between checks while waiting
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        interval: u64,
    },
    /// Move the branches of the owner's GitHub forks that common's inputs point at
    Fork {
        #[command(subcommand)]
        command: ForkCommands,
    },
    /// A common-next experiment: start it, opt machines in or out, promote it or abandon it
    Experiment {
        #[command(subcommand)]
        command: ExperimentCommands,
    },
    /// Push a consumer's changed shared checkouts and the consumer, open their MRs, and record them in swl.toml
    Publish {
        /// The consumer checkout, e.g. swan-lake
        consumer: String,
        /// Workspace name, ticket ID or path [default: enclosing workspace]
        #[arg(long, value_name = "WORKSPACE")]
        workspace: Option<PathBuf>,
    },
    /// Commit, on the consumer's branch, the relock of the swl.toml entries that have landed
    Finalize {
        /// The consumer repo [default: current directory]
        dir: Option<PathBuf>,
        /// Wait until every merged entry is promoted (and mirrored), up to --timeout
        #[arg(long)]
        wait: bool,
        /// Seconds to wait with --wait
        #[arg(long, default_value_t = 300, value_name = "SECONDS")]
        timeout: u64,
        /// Seconds between checks with --wait
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        interval: u64,
    },
    /// CI gate: on an MR, flake.lock unchanged or changed by a landing, forward moves or experiment retargets, and swl.toml valid; on master, no swl.toml and the pin policy
    Check {
        /// The repo [default: current directory]
        dir: Option<PathBuf>,
        /// [default: from GITHUB_EVENT_NAME and GITHUB_REF]
        #[arg(long)]
        event: Option<Event>,
        /// Revision an MR is compared against [default: origin/$GITHUB_BASE_REF, fetched]
        #[arg(long, value_name = "REV")]
        base: Option<String>,
        /// An MR's head branch; on this repo's merge train leg (swl-train/<repo>, the repo from $GITHUB_REPOSITORY, else the one origin names), common and an idle common-next may be relocked to the head of swl-train/swan-lake-common [default: $GITHUB_HEAD_REF]
        #[arg(long, value_name = "BRANCH")]
        head_ref: Option<String>,
    },
    /// Commands for CI jobs, and reading CI's runs and logs
    Ci {
        #[command(subcommand)]
        command: CiCommands,
    },
    /// Print the shell function `swl`, which changes to the new workspace after `swl start` (and out of a removed one): eval "$(swl hook zsh)"
    Hook { shell: hook::Shell },
    /// Run the real tool with the workspace's overrides and guards (used by the wrappers)
    Shim {
        tool: Tool,
        #[arg(long, value_name = "DIR")]
        workspace: PathBuf,
        /// Arguments for the tool
        #[arg(last = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
    /// Agent instructions bundled with this swl, as plain text; needs no config or workspace
    AgentHooks {
        #[command(subcommand)]
        command: AgentHooksCommands,
    },
    /// Git merge drivers that swl views configures; git runs them (interim until SL-493)
    MergeDriver {
        #[command(subcommand)]
        command: MergeDriverCommands,
    },
    /// The lander, which swl land starts; not for running by hand
    #[command(hide = true)]
    LanderDaemon {
        /// The log, which its stdout and stderr go to too [default: a new one]
        #[arg(long, value_name = "FILE")]
        log_file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum AgentHooksCommands {
    /// Print the paragraph to paste into a project's agent instructions; writes nothing
    Init,
    /// Print a bundled document by topic, starting with overview
    ShowDocument {
        #[arg(value_name = "TOPIC")]
        topic: String,
    },
}

#[derive(Subcommand)]
enum MergeDriverCommands {
    // In `about`, not a doc comment, so that rustdoc does not read the
    // placeholders as HTML tags.
    #[command(
        about = "Merge tools/swl/version.nix (git's driver swl-version, %O %A %B): a bump on both sides gives the larger changeNumber plus one and the later changeTimestamp; the result goes to <OURS>",
        after_help = "Exit status: 0 when merged, 2 when it is left as a conflict (a file that does not parse, or both sides changed more than the version), with git's conflict markers in <OURS>."
    )]
    Version {
        /// The merge base's version (git's %O)
        base: PathBuf,
        /// Ours (git's %A), which gets the result
        ours: PathBuf,
        /// Theirs (git's %B)
        theirs: PathBuf,
    },
}

const FORK_EXIT: &str = "Exit status: 0 when done or nothing is to do (and for a dry run), 3 when a step waits for the owner, 5 for nobody (a branch moved: rerun), 2 on errors.";

#[derive(Subcommand)]
enum ForkCommands {
    // In `about`, not a doc comment, so that rustdoc does not read the
    // placeholders as HTML tags.
    #[command(
        about = "Create or fast-forward a fork branch to an upstream ref: <fork> <branch> <upstream-ref>[@rev]; or --auto [<fork>...]: fast-forward the fork branches common declares to the upstream branches they follow",
        after_help = FORK_EXIT
    )]
    Set {
        /// Fast-forward every fork branch that common's master and its running experiments declare (or those of the named forks) to what it follows upstream; with no fork named, a dry run unless --apply
        #[arg(long)]
        auto: bool,
        /// With --auto and no fork named: write
        #[arg(long, requires = "auto", conflicts_with = "dry_run")]
        apply: bool,
        /// Print what would be done; write nothing
        #[arg(long)]
        dry_run: bool,
        /// <fork> <branch> <upstream-ref>[@rev]; with --auto, the forks (<owner>/<repo> or <repo>) to cover [default: all]
        #[arg(value_name = "ARGS")]
        args: Vec<String>,
    },
    #[command(
        about = "Promote an experiment's fork branches: swan-lake-current/<X> created or fast-forwarded to the rev that <common-rev>'s lock pins swan-lake-next/<X> at",
        after_help = FORK_EXIT
    )]
    Promote {
        /// A commit of swan-lake-common, e.g. origin/<experiment branch>
        common_rev: String,
        /// Print what would be done; write nothing
        #[arg(long)]
        dry_run: bool,
    },
    #[command(
        about = "Delete fork branches (<owner>/<repo>:<branch>) and common's experiment branches that no base branch's lock references",
        after_help = FORK_EXIT
    )]
    Cleanup {
        /// <owner>/<repo>:<branch>, a swan-lake-next/* or swan-lake-current/* branch of a fork
        #[arg(value_name = "FORK:BRANCH")]
        branches: Vec<String>,
        /// An experiment branch of swan-lake-common
        #[arg(long = "common-branch", value_name = "BRANCH")]
        common_branches: Vec<String>,
        /// Print what would be deleted; write nothing
        #[arg(long)]
        dry_run: bool,
    },
}

const EXPERIMENT_EXIT: &str = "Exit status: 0 when done, and for a dry run; 3 when the next step waits for the owner, 4 for anyone, 5 for nobody (CI, a mirror, the forge: rerun later), 2 on errors.";

#[derive(Subcommand)]
enum ExperimentCommands {
    // In `about`, not a doc comment, so that rustdoc does not read the
    // placeholders as HTML tags.
    #[command(
        about = "Start the experiment of the workspace's common branch: push it, its draft MR, then <consumer>'s MR retargeting its idle slot to it, with <machine>... on it",
        after_help = EXPERIMENT_EXIT
    )]
    Start {
        /// The consumer, e.g. swan-lake
        consumer: String,
        /// Machines of its common-sets.toml to opt in
        machines: Vec<String>,
        /// The consumer's slot: common-next, or common-next-<label> that its flake.nix declares
        #[arg(long, default_value = "common-next")]
        input: String,
        /// Workspace name, ticket ID or path [default: enclosing workspace]
        #[arg(long, value_name = "WORKSPACE")]
        workspace: Option<PathBuf>,
        /// Print the first write; write nothing
        #[arg(long)]
        dry_run: bool,
        /// Seconds to wait for the mirror and the forge
        #[arg(long, default_value_t = 300, value_name = "SECONDS")]
        timeout: u64,
        /// Seconds between checks while waiting
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        interval: u64,
    },
    #[command(
        about = "Opt machines of <consumer>'s common-sets.toml in to its running experiment, by an MR",
        after_help = EXPERIMENT_EXIT
    )]
    OptIn {
        /// The consumer, e.g. swan-lake
        consumer: String,
        /// Machines of its common-sets.toml
        #[arg(required = true)]
        machines: Vec<String>,
        /// The experiment input: common-next or common-next-<label>
        #[arg(long, default_value = "common-next")]
        input: String,
        /// Print the first write; write nothing
        #[arg(long)]
        dry_run: bool,
        /// Seconds to wait for the forge
        #[arg(long, default_value_t = 300, value_name = "SECONDS")]
        timeout: u64,
        /// Seconds between checks while waiting
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        interval: u64,
    },
    #[command(
        about = "Opt machines of <consumer>'s common-sets.toml out of its running experiment, back on common, by an MR",
        after_help = EXPERIMENT_EXIT
    )]
    OptOut {
        /// The consumer, e.g. swan-lake
        consumer: String,
        /// Machines of its common-sets.toml
        #[arg(required = true)]
        machines: Vec<String>,
        /// The experiment input: common-next or common-next-<label>
        #[arg(long, default_value = "common-next")]
        input: String,
        /// Print the first write; write nothing
        #[arg(long)]
        dry_run: bool,
        /// Seconds to wait for the forge
        #[arg(long, default_value_t = 300, value_name = "SECONDS")]
        timeout: u64,
        /// Seconds between checks while waiting
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        interval: u64,
    },
    #[command(
        about = "Abandon an experiment: close its common MR, put the consumers' inputs back to the idle slot and their machines on common by MRs, clean up its branches",
        after_help = "Exit status: 0 when abandoned (branches still referenced are left for a later run), and for a dry run; 3 when the next step waits for the owner, 4 for anyone, 5 for nobody (CI, the forge: rerun later), 2 on errors."
    )]
    Abandon {
        /// swan-lake-common#<MR> or the experiment's branch [default: the one running experiment]
        #[arg(value_name = "EXPERIMENT")]
        experiment: Option<String>,
        /// Print the plan and the first writes; write nothing
        #[arg(long)]
        dry_run: bool,
        /// Seconds to wait for the forge
        #[arg(long, default_value_t = 300, value_name = "SECONDS")]
        timeout: u64,
        /// Seconds between checks while waiting
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        interval: u64,
    },
    // In `about`, not a doc comment, so that rustdoc does not read the
    // placeholders as HTML tags.
    #[command(
        about = "Promote a running experiment: level its branch, its fork branches as swan-lake-current, flip, land its common MR, end it in the consumers, clean up",
        after_help = "Exit status: 0 when promoted and ended (branches still referenced are left for a later run), and for a dry run; 3 when the next step waits for the owner, 4 for anyone, 5 for nobody (CI, a mirror, the forge: rerun later), 2 on errors."
    )]
    Promote {
        /// swan-lake-common#<MR> or the experiment's branch [default: the one running experiment]
        #[arg(value_name = "EXPERIMENT")]
        experiment: Option<String>,
        /// Print the plan and the first write; write nothing
        #[arg(long)]
        dry_run: bool,
        /// As the owner: land common's MR by pushing its head to master, as swl land --direct does; the consumers' MRs still merge when green
        #[arg(long)]
        direct: bool,
        /// Seconds to wait for the mirror and the forge
        #[arg(long, default_value_t = 300, value_name = "SECONDS")]
        timeout: u64,
        /// Seconds between checks while waiting
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        interval: u64,
    },
}

#[derive(Subcommand)]
enum CiCommands {
    /// Resolve swl.toml once for this checkout; print one compact CI snapshot JSON line
    Snapshot {
        /// The repo CI checked out [default: current directory]
        dir: Option<PathBuf>,
    },
    /// Put CI wrappers on $GITHUB_PATH, using a snapshot or resolving the MRs' heads
    Env {
        /// The repo CI checked out [default: current directory]
        dir: Option<PathBuf>,
        /// Use only the given CI snapshot, with no MR lookup (use - for stdin)
        #[arg(long, value_name = "FILE|-")]
        snapshot: Option<PathBuf>,
    },
    // In `about`, not a doc comment, so that rustdoc does not read the
    // placeholders as HTML tags.
    #[command(
        about = "Print CI's runs and jobs at an MR's head, a commit or a run, and the failed jobs' logs (or a job's): read with fj's login, read-only",
        after_help = "A log is its last 60 lines, after the failing lines before them (error, fail, panicked; at most 30), unless --full. Exit status: 0 when printed, also when CI failed; 2 on errors."
    )]
    Log {
        /// <repo>#<MR> (the runs at its head), <repo>@<commit> (a sha, short or full, or a branch), or <repo> with --run
        #[arg(value_name = "REPO#MR|REPO@COMMIT|REPO")]
        target: String,
        /// The job whose log to print: its id, its name (a matrix job's also without its values in parentheses), or a part of its name that only it has [default: every failed job]
        job: Option<String>,
        /// A run, by its API id (13193), not the number in its web URL (runs/1480)
        #[arg(long, value_name = "ID")]
        run: Option<u64>,
        /// Print the whole log
        #[arg(long)]
        full: bool,
    },
    /// What the wrapper of `ci env` runs
    #[command(hide = true)]
    Shim {
        #[arg(long, value_name = "DIR")]
        flake: PathBuf,
        #[arg(long = "override", num_args = 2, value_names = ["INPUT", "URL"], conflicts_with = "snapshot_json")]
        overrides: Vec<String>,
        #[arg(long, value_enum, requires = "snapshot_json")]
        client: Option<shim::CiClient>,
        #[arg(long, requires = "client")]
        snapshot_json: Option<String>,
        /// Arguments for the Nix client
        #[arg(last = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
}

#[derive(Subcommand)]
enum WsCommands {
    // In `about`, not a doc comment, so that rustdoc does not read the
    // placeholders as HTML tags.
    #[command(about = "Add a worktree checkout: <consumer> or <repo>@<input>")]
    Add {
        name: String,
        /// Check out this branch: the local one, else one tracking the remote's, else a new one at the base [default: the workspace's branch: the one its checkouts are on, else its name lower-cased]
        #[arg(long)]
        branch: Option<String>,
        /// Detach the checkout at the base instead, for a checkout that is only built against
        #[arg(long, conflicts_with = "branch")]
        detached: bool,
        /// Workspace name, ticket ID or path [default: enclosing workspace]
        #[arg(long, value_name = "WORKSPACE")]
        workspace: Option<PathBuf>,
        /// Do not fetch the source first; use the refs it already has
        #[arg(long)]
        no_fetch: bool,
        /// Do not run `swl env` afterwards
        #[arg(long)]
        no_env: bool,
    },
    /// Make each repo's missing source and view from the config, and repair a source's fetch refspec and git config
    #[command(
        after_help = "Exit status: 0 when every repo's source is set up, 2 on errors (after the other repos are done)."
    )]
    Clone {
        /// Repos of the config [default: all]
        repos: Vec<String>,
    },
    /// Remove a workspace: each checkout's worktree, its branch when the branch is pushed or merged rebased, then the directory
    Remove {
        /// Workspace name, ticket ID or path (alternative to --workspace)
        #[arg(value_name = "WORKSPACE", conflicts_with = "workspace")]
        workspace_name: Option<PathBuf>,
        /// Workspace name, ticket ID or path [default: enclosing workspace]
        #[arg(long, value_name = "WORKSPACE")]
        workspace: Option<PathBuf>,
        /// Remove checkouts with uncommitted or untracked files, or commits on no remote branch, too; a branch with commits on no remote branch is kept, unless its checkout is clean and its MR merged it rebased (the forge asked)
        #[arg(long)]
        force: bool,
        /// Do not fetch the sources or ask the forge; use the refs they already have
        #[arg(long)]
        no_fetch: bool,
    },
    /// Remove every workspace whose checkouts hold nothing that is not in their bases (what swl ls marks removable)
    Prune {
        /// Print what would be removed; write nothing
        #[arg(long)]
        dry_run: bool,
        /// Do not fetch or ask the forge: judge by the refs already known
        #[arg(long)]
        no_fetch: bool,
    },
}

/// The swl that the workspace's wrappers and CI's nix wrapper exec, and
/// that `status` reports as running: the package's wrapper when it set
/// `SWL_SELF`, else this executable.
fn swl_exe() -> Result<PathBuf> {
    if let Some(path) = &package::get().self_path {
        return Ok(path.clone());
    }
    std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .context("locating the swl executable")
}

/// The positional argument of `start`, `status` and `land`, and their
/// `--from`: a positional that `--from` takes (`<consumer>#<MR>`) is the
/// consumer MR, as if given with `--from`, and no workspace; anything else
/// stays the positional. Refuses the MR both ways.
fn positional_mr<T: AsRef<OsStr>>(
    positional: Option<T>,
    from: Option<String>,
) -> Result<(Option<T>, Option<String>)> {
    let mr = positional
        .as_ref()
        .and_then(|p| p.as_ref().to_str())
        .filter(|p| start::parse_from(p).is_ok())
        .map(str::to_string);
    match (mr, from) {
        (Some(mr), Some(from)) => {
            bail!("the consumer MR {mr} cannot be used with --from {from}: give it once")
        }
        (Some(mr), None) => Ok((None, Some(mr))),
        (None, from) => Ok((positional, from)),
    }
}

/// `--timeout` of `land`: for the mirror and the forge.
const WAIT_TIMEOUT: u64 = 300;
/// `--timeout` of `land --follow`: for the whole run.
const FOLLOW_TIMEOUT: u64 = 3600;

fn workspace_dir(flag: Option<PathBuf>) -> Result<PathBuf> {
    match flag {
        Some(dir) => Ok(dir),
        None => workspace_location::current_dir(),
    }
}

/// The options of an experiment command other than promote: the
/// consumers' MRs merge when green.
fn experiment_options(dry_run: bool, timeout: u64, interval: u64) -> bump::Options {
    bump::Options {
        land: land::Options {
            dry_run,
            keep: false,
            direct: false,
            force: false,
            follow: false,
            timeout: Duration::from_secs(timeout),
            interval: Duration::from_secs(interval),
        },
        check: false,
    }
}

/// The forge writer of an experiment command: none for a dry run, which
/// then needs no fj login.
fn experiment_writer(dry_run: bool) -> Result<Box<dyn forge::ForgeWriter>> {
    Ok(match dry_run {
        true => Box::new(land::DryRunWriter),
        false => Box::new(forge::FjWriter::from_env()?),
    })
}

/// `cmd <consumer> [--input <input>] <machine>...`, to rerun.
fn experiment_rerun(cmd: &str, consumer: &str, input: &str, machines: &[String]) -> String {
    let mut rerun = format!("{cmd} {consumer}");
    if input != "common-next" {
        rerun.push_str(&format!(" --input {input}"));
    }
    for m in machines {
        rerun.push_str(&format!(" {m}"));
    }
    rerun
}

/// `swl experiment opt-in` or `opt-out`.
fn run_opt(
    config_flag: Option<&std::path::Path>,
    opt: bump::Opt,
    consumer: &str,
    machines: &[String],
    input: &str,
    opts: &bump::Options,
) -> Result<ExitCode> {
    let config = Config::load(config_flag)?;
    let cmd = match opt {
        bump::Opt::In => "swl experiment opt-in",
        bump::Opt::Out => "swl experiment opt-out",
    };
    let writer = experiment_writer(opts.land.dry_run)?;
    let args = experiment::opt::OptArgs {
        consumer,
        input,
        machines,
        opt,
        rerun: experiment_rerun(cmd, consumer, input, machines),
    };
    experiment::opt::run_opt(
        &config,
        &args,
        &forge::ForgeReader::from_env(),
        writer.as_ref(),
        &ancestry::RemoteHistory::from_env(),
        opts,
    )
}

fn run(cli: Cli) -> Result<ExitCode> {
    let config_flag = cli.config.as_deref();
    // Any command but the lander's own, CI's and the printing ones starts
    // the lander when its queue has work and none runs; `swl land` itself
    // does when it queues.
    let starts_lander = !matches!(
        cli.command,
        Commands::Shim { .. }
            | Commands::Ci { .. }
            | Commands::Check { .. }
            | Commands::Finalize { .. }
            | Commands::Hook { .. }
            | Commands::AgentHooks { .. }
            | Commands::MergeDriver { .. }
            | Commands::LanderDaemon { .. }
            | Commands::Land { .. }
    );
    if starts_lander && let Ok(config) = Config::load(config_flag) {
        lander::client::ensure_running(&config);
    }
    match cli.command {
        Commands::Ws {
            command:
                WsCommands::Add {
                    name,
                    branch,
                    detached,
                    workspace,
                    no_fetch,
                    no_env,
                },
        } => {
            let config = Config::load(config_flag)?;
            let swl = if no_env { None } else { Some(swl_exe()?) };
            ws_add::run(
                &config,
                &workspace_location::resolve(
                    &config,
                    &workspace_location::current_dir()?,
                    workspace.as_deref(),
                )?,
                &name,
                branch.as_deref(),
                detached,
                &ws_add::Fetcher::new(!no_fetch),
                swl.as_deref(),
            )?;
        }
        Commands::Ws {
            command:
                WsCommands::Remove {
                    workspace_name,
                    workspace,
                    force,
                    no_fetch,
                },
        } => {
            let config = Config::load(config_flag)?;
            let cwd = workspace_location::current_dir()?;
            let workspace = workspace.or(workspace_name);
            let forge = (!no_fetch).then(forge::ForgeReader::from_env);
            let reader: &dyn forge::PrReader = match &forge {
                Some(r) => r,
                None => &ls::Offline,
            };
            ws_remove::run(
                &config,
                &workspace_location::resolve(&config, &cwd, workspace.as_deref())?,
                &cwd,
                force,
                &ws_add::Fetcher::new(!no_fetch),
                reader,
            )?;
        }
        Commands::Ws {
            command: WsCommands::Clone { repos },
        } => {
            return ws_clone::run(&Config::load(config_flag)?, &repos);
        }
        Commands::Ws {
            command: WsCommands::Prune { dry_run, no_fetch },
        } => {
            let config = Config::load(config_flag)?;
            let cwd = workspace_location::current_dir()?;
            let forge = (!no_fetch).then(|| forge::ForgeReader::from_env().memoised());
            let reader: &dyn forge::PrReader = match &forge {
                Some(r) => r,
                None => &ls::Offline,
            };
            ws_prune::run(
                &config,
                &cwd,
                dry_run,
                &ws_add::Fetcher::memoised(!no_fetch),
                reader,
            )?;
        }
        Commands::Start {
            name,
            checkouts,
            from,
            workspace,
            branch,
            no_fetch,
            print_workspace,
        } => {
            let (name, from) = positional_mr(name, from)?;
            if let Some(from) = &from {
                if !checkouts.is_empty() {
                    bail!(
                        "the checkouts {} cannot be used with the consumer MR {from}: its swl.toml names them",
                        checkouts.join(" ")
                    );
                }
                if branch.is_some() {
                    bail!(
                        "--branch cannot be used with the consumer MR {from}: its checkouts go on the MRs' branches"
                    );
                }
            }
            let config = Config::load(config_flag)?;
            let cwd = workspace_location::current_dir()?;
            let fetcher = ws_add::Fetcher::new(!no_fetch);
            let swl = swl_exe()?;
            let started = match from {
                Some(from) => start::run_from(
                    &config,
                    &cwd,
                    &from,
                    workspace.as_deref(),
                    &fetcher,
                    &forge::ForgeReader::from_env(),
                    &swl,
                )?,
                None => start::run_new(
                    &config,
                    &cwd,
                    name.as_deref()
                        .expect("required by clap without a consumer MR"),
                    &checkouts,
                    workspace.as_deref(),
                    branch.as_deref(),
                    &fetcher,
                    &swl,
                )?,
            };
            if print_workspace {
                started.print_workspace()?;
            }
            if let Some(dir) = &started.cd {
                hook::write_cd_file("swl start", dir);
            }
        }
        Commands::Env {
            workspace,
            workspace_name,
            force,
        } => {
            let config = Config::load(config_flag)?;
            let workspace = workspace.or(workspace_name);
            let ws = Workspace::scan(&workspace_location::resolve(
                &config,
                &workspace_location::current_dir()?,
                workspace.as_deref(),
            )?)?;
            env::run(&ws, &config, &swl_exe()?, force)?;
        }
        Commands::Status {
            workspace_name,
            workspace,
            from,
            no_fetch,
            follow,
            until_settled,
            timeout,
            interval,
        } => {
            let (workspace_name, from) = positional_mr(workspace_name, from)?;
            let config = Config::load(config_flag)?;
            let workspace = workspace.or(workspace_name);
            if follow {
                let target = match from {
                    Some(from) => follow::read_only::StatusTarget::Mr(from),
                    None => {
                        follow::read_only::StatusTarget::Workspace(workspace_location::resolve(
                            &config,
                            &workspace_location::current_dir()?,
                            workspace.as_deref(),
                        )?)
                    }
                };
                let mut source = follow::read_only::StatusSource::new(&config, target, no_fetch);
                let flags = follow::read_only::Flags {
                    until_settled,
                    timeout,
                    interval,
                };
                let what = source.what();
                return Ok(follow::read_only::run(
                    "swl status",
                    &what,
                    &mut source,
                    flags,
                ));
            }
            let fetcher = ws_add::Fetcher::memoised(!no_fetch);
            let reader = forge::ForgeReader::from_env().memoised();
            match from {
                Some(from) => status::run_from(&config, &from, &reader, &fetcher)?,
                None => status::run(
                    &Workspace::scan(&workspace_location::resolve(
                        &config,
                        &workspace_location::current_dir()?,
                        workspace.as_deref(),
                    )?)?,
                    &config,
                    &reader,
                    &fetcher,
                )?,
            }
        }
        Commands::Ls {
            no_fetch,
            local,
            follow,
            until_settled,
            timeout,
            interval,
            width,
        } => {
            let config = Config::load(config_flag)?;
            if follow {
                let mut source = follow::read_only::LsSource::new(&config, no_fetch, width);
                let flags = follow::read_only::Flags {
                    until_settled,
                    timeout,
                    interval,
                };
                return Ok(follow::read_only::run(
                    "swl ls",
                    "every workspace",
                    &mut source,
                    flags,
                ));
            }
            match local {
                true => ls::run_local(&config)?,
                false => ls::run(&config, no_fetch, ls::wrap_width(width))?,
            }
        }
        Commands::Land {
            mut targets,
            dry_run,
            all,
            yes,
            keep,
            direct,
            force,
            workspace,
            from,
            foreground,
            follow,
            bump,
            timeout,
            interval,
            watch,
            drop,
            log,
        } => {
            let config = Config::load(config_flag)?;
            if all || !(foreground || dry_run) {
                if let Some(t) = timeout {
                    bail!(
                        "--timeout {t} is for --foreground: the lander follows each change until \
                         it lands or stops"
                    );
                }
                if let Some(i) = interval {
                    bail!("--interval {i} is for --foreground: the lander looks every 10s");
                }
                if follow {
                    bail!(
                        "--follow is for --foreground: swl land queues the changes for the lander, \
                         which follows them; --watch shows its queue live"
                    );
                }
                if !targets.is_empty() && (workspace.is_some() || from.is_some()) {
                    bail!(
                        "--workspace and --from name one change: give the changes as arguments \
                         instead"
                    );
                }
                let request = lander::client::Request {
                    targets,
                    workspace,
                    from,
                    flags: follow::Flags {
                        direct: direct || force,
                        force,
                        keep,
                    },
                    bump,
                    drop,
                    watch,
                    log,
                    all,
                    yes,
                    dry_run,
                };
                return lander::client::run(&config, request);
            }
            let interval = interval.unwrap_or(10);
            let batch = targets.len() > 1;
            if batch {
                if let Some(w) = &workspace {
                    bail!(
                        "--workspace {} cannot be used with several changes: give each as an argument",
                        w.display()
                    );
                }
                if let Some(from) = &from {
                    bail!(
                        "--from {from} cannot be used with several changes: give each as an argument"
                    );
                }
            }
            if bump && dry_run {
                bail!(
                    "--bump with --dry-run: a dry run of land stops before the bump; swl bump --dry-run shows it"
                );
            }
            if bump && !(follow || batch) {
                bail!(
                    "--bump bumps at the end of a followed run: give --follow, or several changes"
                );
            }
            let follow = (follow || batch) && !dry_run;
            let timeout = timeout.unwrap_or(match follow {
                true => FOLLOW_TIMEOUT,
                false => WAIT_TIMEOUT,
            });
            let cwd = workspace_location::current_dir()?;
            let opts = land::Options {
                dry_run,
                keep,
                direct: direct || force,
                force,
                follow: false,
                timeout: Duration::from_secs(timeout),
                interval: Duration::from_secs(interval),
            };
            let follow_opts = follow::Options {
                timeout: Some(Duration::from_secs(timeout)),
                interval: Duration::from_secs(interval),
            };
            let fetcher = ws_add::Fetcher::new(true);
            let reader = forge::ForgeReader::from_env();
            // What the changes land, in their order: for the lock, and to
            // follow them. Not for one change's dry run, which needs neither.
            let items = match batch {
                true => follow::plan::items(&config, &cwd, &targets, &fetcher, &reader)?,
                false => Vec::new(),
            };
            let writer: Box<dyn forge::ForgeWriter> = if dry_run {
                Box::new(land::DryRunWriter)
            } else {
                Box::new(forge::FjWriter::from_env()?)
            };
            let writer = writer.as_ref();
            let history = ancestry::RemoteHistory::from_env();
            let swl = swl_exe()?;
            let mut driver = follow::LandDriver::new(
                &config,
                &cwd,
                &reader,
                writer,
                &history,
                &swl,
                follow::inner_options(&opts),
            );
            let code = if batch && dry_run {
                follow::dry_run(&items, &driver, &opts)
            } else if batch {
                driver.lock = Some(run_lock::acquire(
                    &config,
                    &follow::repos(&items),
                    &run_lock::command_line(),
                )?);
                let mut items = items;
                items.push(follow::Item::bump(!bump));
                follow::run("swl land", items, &mut driver, follow_opts)
            } else {
                let (workspace_name, from) = positional_mr(targets.pop(), from)?;
                if let (Some(name), Some(_)) = (&workspace_name, &workspace) {
                    bail!(
                        "the workspace {} cannot be used with --workspace: give it once",
                        name.display()
                    );
                }
                let workspace = workspace.or(workspace_name);
                let workspace = if from.is_none() {
                    Some(workspace_location::resolve(
                        &config,
                        &cwd,
                        workspace.as_deref(),
                    )?)
                } else {
                    workspace
                };
                if !dry_run {
                    let target = match &from {
                        Some(from) => follow::Target::Mr {
                            from: from.clone(),
                            workspace: workspace.clone(),
                        },
                        None => follow::Target::Workspace(
                            workspace
                                .clone()
                                .expect("resolved above without a consumer MR"),
                        ),
                    };
                    let item = follow::plan::item(&config, target, &fetcher)?;
                    driver.lock = Some(run_lock::acquire(
                        &config,
                        &follow::repos(std::slice::from_ref(&item)),
                        &run_lock::command_line(),
                    )?);
                    if follow {
                        let items = vec![item, follow::Item::bump(!bump)];
                        let code = follow::run("swl land", items, &mut driver, follow_opts);
                        if code == ExitCode::SUCCESS {
                            views::quietly("swl land", &config);
                        }
                        return Ok(code);
                    }
                }
                match from {
                    Some(from) => land::run_from(
                        &config,
                        &cwd,
                        &from,
                        workspace.as_deref(),
                        &reader,
                        writer,
                        &swl,
                        &opts,
                    )?,
                    None => land::run(
                        workspace
                            .as_deref()
                            .expect("resolved above without a consumer MR"),
                        &config,
                        &reader,
                        writer,
                        &opts,
                    )?,
                }
            };
            if code == ExitCode::SUCCESS && !dry_run {
                views::quietly("swl land", &config);
            }
            return Ok(code);
        }
        Commands::Refresh {
            workspace_name,
            dry_run,
            workspace,
            timeout,
            interval,
        } => {
            let config = Config::load(config_flag)?;
            let workspace = workspace.or(workspace_name);
            let opts = land::Options {
                dry_run,
                keep: false,
                direct: false,
                force: false,
                follow: false,
                timeout: Duration::from_secs(timeout),
                interval: Duration::from_secs(interval),
            };
            return refresh::run(
                &workspace_location::resolve(
                    &config,
                    &workspace_location::current_dir()?,
                    workspace.as_deref(),
                )?,
                &config,
                &forge::ForgeReader::from_env(),
                &opts,
            );
        }
        Commands::Bump {
            dry_run,
            check,
            follow,
            timeout,
            interval,
        } => {
            let follow = follow && !dry_run;
            let timeout = timeout.unwrap_or(match follow {
                true => FOLLOW_TIMEOUT,
                false => WAIT_TIMEOUT,
            });
            let config = Config::load(config_flag)?;
            ws_clone::check_all(&config)?;
            let lock = match dry_run {
                true => None,
                false => Some(run_lock::acquire(
                    &config,
                    &config.repos().map(|(name, _)| name.to_string()).collect(),
                    &run_lock::command_line(),
                )?),
            };
            let opts = bump::Options {
                land: land::Options {
                    dry_run,
                    keep: false,
                    direct: false,
                    force: false,
                    follow: false,
                    timeout: Duration::from_secs(timeout),
                    interval: Duration::from_secs(interval),
                },
                check,
            };
            let writer: Box<dyn forge::ForgeWriter> = if dry_run {
                Box::new(land::DryRunWriter)
            } else {
                Box::new(forge::FjWriter::from_env()?)
            };
            let reader = forge::ForgeReader::from_env();
            let history = ancestry::RemoteHistory::from_env();
            let code = match follow {
                true => {
                    let cwd = workspace_location::current_dir()?;
                    let swl = swl_exe()?;
                    let mut driver = follow::LandDriver::new(
                        &config,
                        &cwd,
                        &reader,
                        writer.as_ref(),
                        &history,
                        &swl,
                        follow::inner_options(&opts.land),
                    );
                    driver.check = check;
                    driver.lock = lock;
                    let follow_opts = follow::Options {
                        timeout: Some(Duration::from_secs(timeout)),
                        interval: Duration::from_secs(interval),
                    };
                    let items = vec![follow::Item::bump(false)];
                    follow::run("swl bump", items, &mut driver, follow_opts)
                }
                false => bump::run(&config, &reader, writer.as_ref(), &history, &opts)?,
            };
            if code == ExitCode::SUCCESS && !dry_run {
                views::quietly("swl bump", &config);
            }
            return Ok(code);
        }
        Commands::Views { no_fetch } => {
            return views::run(
                &Config::load(config_flag)?,
                &ws_add::Fetcher::new(!no_fetch),
            );
        }
        Commands::Promote {
            rev,
            dry_run,
            timeout,
            interval,
        } => {
            let config = Config::load(config_flag)?;
            let opts = land::Options {
                dry_run,
                keep: false,
                direct: false,
                force: false,
                follow: false,
                timeout: Duration::from_secs(timeout),
                interval: Duration::from_secs(interval),
            };
            return promote::run(&config, rev.as_deref(), &opts);
        }
        Commands::Fork { command } => {
            let config = Config::load(config_flag)?;
            return match command {
                ForkCommands::Set {
                    auto: true,
                    apply,
                    dry_run,
                    args,
                } => fork::run_set_auto(&config, &args, apply, dry_run),
                ForkCommands::Set { args, dry_run, .. } => fork::run_set(&config, &args, dry_run),
                ForkCommands::Promote {
                    common_rev,
                    dry_run,
                } => fork::run_promote(&config, &common_rev, dry_run),
                ForkCommands::Cleanup {
                    branches,
                    common_branches,
                    dry_run,
                } => fork::run_cleanup(&config, &branches, &common_branches, dry_run),
            };
        }
        Commands::Experiment {
            command:
                ExperimentCommands::Promote {
                    experiment,
                    dry_run,
                    direct,
                    timeout,
                    interval,
                },
        } => {
            let config = Config::load(config_flag)?;
            let opts = bump::Options {
                land: land::Options {
                    dry_run,
                    keep: false,
                    direct,
                    force: false,
                    follow: false,
                    timeout: Duration::from_secs(timeout),
                    interval: Duration::from_secs(interval),
                },
                check: false,
            };
            let writer: Box<dyn forge::ForgeWriter> = if dry_run {
                Box::new(land::DryRunWriter)
            } else {
                Box::new(forge::FjWriter::from_env()?)
            };
            let code = experiment::promote::run(
                &config,
                experiment.as_deref(),
                &forge::ForgeReader::from_env(),
                writer.as_ref(),
                &ancestry::RemoteHistory::from_env(),
                &opts,
            )?;
            if code == ExitCode::SUCCESS && !dry_run {
                views::quietly("swl experiment promote", &config);
            }
            return Ok(code);
        }
        Commands::Experiment {
            command:
                ExperimentCommands::Start {
                    consumer,
                    machines,
                    input,
                    workspace,
                    dry_run,
                    timeout,
                    interval,
                },
        } => {
            let config = Config::load(config_flag)?;
            let dir = workspace_location::resolve(
                &config,
                &workspace_location::current_dir()?,
                workspace.as_deref(),
            )?;
            let mut rerun = experiment_rerun("swl experiment start", &consumer, &input, &machines);
            if let Some(w) = &workspace {
                rerun.push_str(&format!(" --workspace {}", w.display()));
            }
            let opts = experiment_options(dry_run, timeout, interval);
            let writer = experiment_writer(dry_run)?;
            let args = experiment::start::StartArgs {
                workspace: &dir,
                consumer: &consumer,
                input: &input,
                machines: &machines,
                rerun,
            };
            return experiment::start::run_start(
                &config,
                &args,
                &forge::ForgeReader::from_env(),
                writer.as_ref(),
                &ancestry::RemoteHistory::from_env(),
                &opts,
            );
        }
        Commands::Experiment {
            command:
                ExperimentCommands::OptIn {
                    consumer,
                    machines,
                    input,
                    dry_run,
                    timeout,
                    interval,
                },
        } => {
            let opts = experiment_options(dry_run, timeout, interval);
            return run_opt(
                config_flag,
                bump::Opt::In,
                &consumer,
                &machines,
                &input,
                &opts,
            );
        }
        Commands::Experiment {
            command:
                ExperimentCommands::OptOut {
                    consumer,
                    machines,
                    input,
                    dry_run,
                    timeout,
                    interval,
                },
        } => {
            let opts = experiment_options(dry_run, timeout, interval);
            return run_opt(
                config_flag,
                bump::Opt::Out,
                &consumer,
                &machines,
                &input,
                &opts,
            );
        }
        Commands::Experiment {
            command:
                ExperimentCommands::Abandon {
                    experiment,
                    dry_run,
                    timeout,
                    interval,
                },
        } => {
            let config = Config::load(config_flag)?;
            let opts = experiment_options(dry_run, timeout, interval);
            let writer = experiment_writer(dry_run)?;
            let code = experiment::abandon::run(
                &config,
                experiment.as_deref(),
                &forge::ForgeReader::from_env(),
                writer.as_ref(),
                &ancestry::RemoteHistory::from_env(),
                &opts,
            )?;
            if code == ExitCode::SUCCESS && !dry_run {
                views::quietly("swl experiment abandon", &config);
            }
            return Ok(code);
        }
        Commands::Publish {
            consumer,
            workspace,
        } => {
            let config = Config::load(config_flag)?;
            let ws = Workspace::scan(&workspace_location::resolve(
                &config,
                &workspace_location::current_dir()?,
                workspace.as_deref(),
            )?)?;
            // fj's login, before anything is pushed.
            let writer = forge::FjWriter::from_env()?;
            publish::run(
                &ws,
                &config,
                &consumer,
                &writer,
                &forge::ForgeReader::from_env(),
            )?;
        }
        Commands::Finalize {
            dir,
            wait,
            timeout,
            interval,
        } => {
            let wait = wait.then(|| finalize::Wait {
                timeout: Duration::from_secs(timeout),
                interval: Duration::from_secs(interval),
            });
            return finalize::run(&workspace_dir(dir)?, wait, &AnonApi::from_env());
        }
        Commands::Check {
            dir,
            event,
            base,
            head_ref,
        } => {
            let config = Config::load(config_flag)?;
            return check::run(
                &workspace_dir(dir)?,
                event,
                base.as_deref(),
                head_ref.as_deref(),
                &config,
                &AnonApi::from_env(),
                &ancestry::RemoteHistory::from_env(),
            );
        }
        Commands::Ci {
            command: CiCommands::Snapshot { dir },
        } => return ci::run_snapshot(&workspace_dir(dir)?, &AnonApi::from_env()),
        Commands::Ci {
            command: CiCommands::Env { dir, snapshot },
        } => {
            let dir = workspace_dir(dir)?;
            let swl = swl_exe()?;
            return match snapshot {
                Some(source) => ci::run_env_snapshot(&dir, &source, &swl),
                None => ci::run_env(&dir, &AnonApi::from_env(), &swl),
            };
        }
        Commands::Ci {
            command:
                CiCommands::Log {
                    target,
                    job,
                    run,
                    full,
                },
        } => {
            let parsed = ci_log::Target::parse(&target, run)?;
            let again = match run {
                Some(id) => format!("swl ci log {target} --run {id}"),
                None => format!("swl ci log {target}"),
            };
            return ci_log::run(
                &forge::ForgeReader::from_env(),
                &parsed,
                job.as_deref(),
                full,
                &again,
            );
        }
        Commands::Ci {
            command:
                CiCommands::Shim {
                    flake,
                    overrides,
                    client,
                    snapshot_json,
                    args,
                },
        } => {
            if let Some((client, json)) = client.zip(snapshot_json) {
                return shim::run_ci_snapshot(&flake, client, &json, args);
            }
            let pairs = overrides
                .chunks(2)
                .map(|p| (p[0].clone(), p[1].clone()))
                .collect();
            return shim::run_ci(&flake, pairs, args);
        }
        Commands::LanderDaemon { log_file } => {
            return lander::daemon::run(&Config::load(config_flag)?, log_file.as_deref());
        }
        Commands::MergeDriver {
            command: MergeDriverCommands::Version { base, ours, theirs },
        } => return merge_driver::run(&base, &ours, &theirs),
        Commands::Hook { shell } => print!("{}", hook::script(shell)),
        Commands::AgentHooks {
            command: AgentHooksCommands::Init,
        } => print!("{}", agent_hooks::bootstrap()),
        Commands::AgentHooks {
            command: AgentHooksCommands::ShowDocument { topic },
        } => print!("{}", agent_hooks::show(&topic)?),
        Commands::Shim {
            tool,
            workspace,
            args,
        } => {
            return shim::run(tool, &workspace, config_flag, args);
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    // SAFETY: first in main, before any thread is started.
    unsafe { package::take() };
    let cli = Cli::parse();
    // The shims stay silent on stderr unless SWL_LOG asks for diagnostics.
    let shim = matches!(
        cli.command,
        Commands::Shim { .. }
            | Commands::Ci {
                command: CiCommands::Shim { .. }
            }
    );
    let progress_to_stderr = matches!(
        cli.command,
        Commands::Start {
            print_workspace: true,
            ..
        }
    );
    style::init(cli.color, progress_to_stderr);
    logging::init(shim, style::stderr_colored());
    // A removed current directory fails git and direnv in ways that do not
    // say so: refused at once, but by the shims (nix's to say) and the
    // commands that only print.
    let prints = matches!(
        cli.command,
        Commands::Hook { .. } | Commands::AgentHooks { .. }
    );
    let ran = match shim || prints {
        true => run(cli),
        false => workspace_location::current_dir().and_then(|_| run(cli)),
    };
    match ran {
        Ok(code) => code,
        Err(e) => {
            style::tell("swl", style::Tone::Error, format!("{e:#}"));
            ExitCode::from(2)
        }
    }
}
