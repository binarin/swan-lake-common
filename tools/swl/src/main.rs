mod agent_hooks;
mod ancestry;
mod behind_promoted;
mod bump;
mod cd;
mod check;
mod ci;
mod ci_common;
mod ci_link;
mod ci_log;
mod ci_rerun;
mod common_next;
mod common_repo;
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
mod publish_switched;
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
mod switched;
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
    about = "Swan Lake cross-repo workspaces: checkouts, overrides, MRs and landing"
)]
struct Cli {
    #[arg(
        long,
        global = true,
        value_name = "FILE",
        display_order = 100,
        help = "Repos config",
        long_help = "Repos config [default: $SWL_CONFIG, else $XDG_CONFIG_HOME/swl/repos.toml]"
    )]
    config: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        value_name = "WHEN",
        display_order = 101,
        default_value = "auto",
        help = "Colour the output",
        long_help = "Colour the output. auto: on a terminal, unless NO_COLOR is set; CLICOLOR_FORCE forces it."
    )]
    color: style::ColorWhen,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    #[command(about = "Add, remove and prune workspaces' checkouts")]
    Ws {
        #[command(subcommand)]
        command: WsCommands,
    },
    #[command(about = "Create or join a workspace for one change")]
    Start {
        #[arg(
            value_name = "NAME|CONSUMER#MR",
            required_unless_present = "from",
            conflicts_with = "from",
            help = "Workspace name, e.g. SL-0060-foo, or a consumer MR to join"
        )]
        name: Option<String>,
        #[arg(
            conflicts_with = "from",
            help = "Consumers and <repo>@<input> checkouts; none when joining"
        )]
        checkouts: Vec<String>,
        #[arg(
            long,
            value_name = "CONSUMER#MR",
            help = "Consumer MR to join, e.g. swan-lake#12"
        )]
        from: Option<String>,
        #[arg(
            long,
            value_name = "DIR",
            help = "Workspace directory [default: under the configured workspaces/]"
        )]
        workspace: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with = "from",
            help = "Branch of every checkout [default: NAME lower-cased]"
        )]
        branch: Option<String>,
        #[arg(long, help = "Do not fetch the sources first")]
        no_fetch: bool,
        #[arg(
            long,
            help = "Print only the workspace directory on stdout; progress to stderr"
        )]
        print_workspace: bool,
    },
    #[command(about = "Write the consumers' .envrc.local and the workspace's wrappers")]
    Env {
        #[arg(
            value_name = "WORKSPACE",
            conflicts_with = "workspace",
            help = "Workspace name, ticket ID or path [default: the enclosing one]"
        )]
        workspace_name: Option<PathBuf>,
        #[arg(long, value_name = "WORKSPACE", help = "As WORKSPACE")]
        workspace: Option<PathBuf>,
        #[arg(long, help = "Overwrite a .envrc.local that swl did not write")]
        force: bool,
    },
    #[command(
        about = "Where a change stands: each checkout's or MR's stage, waits and next step",
        after_long_help = FOLLOW_AFTER_LONG_HELP
    )]
    Status {
        #[arg(
            value_name = "WORKSPACE|CONSUMER#MR",
            conflicts_with = "workspace",
            conflicts_with = "from",
            help = "Workspace name, ticket ID or path, or a published consumer MR [default: the enclosing workspace]"
        )]
        workspace_name: Option<PathBuf>,
        #[arg(
            long,
            value_name = "WORKSPACE",
            conflicts_with = "from",
            help = "As WORKSPACE"
        )]
        workspace: Option<PathBuf>,
        #[arg(
            long,
            value_name = "CONSUMER#MR",
            help = "Published consumer MR, e.g. swan-lake#12"
        )]
        from: Option<String>,
        #[arg(long, help = "Do not fetch; use the refs already known")]
        no_fetch: bool,
        #[arg(
            long,
            short = 'f',
            help_heading = "Following",
            help = FOLLOW_HELP,
            long_help = FOLLOW_LONG_HELP
        )]
        follow: bool,
        #[arg(
            long,
            requires = "follow",
            help_heading = "Following",
            help = UNTIL_SETTLED_HELP,
            long_help = UNTIL_SETTLED_LONG_HELP
        )]
        until_settled: bool,
        #[arg(
            long,
            requires = "follow",
            value_name = "SECONDS",
            help_heading = "Following",
            help = FOLLOW_TIMEOUT_HELP
        )]
        timeout: Option<u64>,
        #[arg(
            long,
            default_value_t = 10,
            requires = "follow",
            value_name = "SECONDS",
            help_heading = "Following",
            help = "Seconds between looks; at least 1"
        )]
        interval: u64,
    },
    #[command(
        about = "All work in progress: workspaces, consumers behind common, MRs in no workspace",
        after_long_help = FOLLOW_AFTER_LONG_HELP
    )]
    Ls {
        #[arg(
            long,
            help = "Do not fetch or ask the forge; use the refs already known"
        )]
        no_fetch: bool,
        #[arg(
            long,
            short = 'l',
            conflicts_with = "no_fetch",
            help = "Only each workspace's checkouts, from local git"
        )]
        local: bool,
        #[arg(
            long,
            conflicts_with = "local",
            value_name = "N",
            value_parser = clap::value_parser!(usize),
            help = "Wrap MR titles at N columns [default: the terminal's width]"
        )]
        width: Option<usize>,
        #[arg(
            long,
            short = 'f',
            conflicts_with = "local",
            help_heading = "Following",
            help = FOLLOW_HELP,
            long_help = FOLLOW_LONG_HELP
        )]
        follow: bool,
        #[arg(
            long,
            requires = "follow",
            help_heading = "Following",
            help = UNTIL_SETTLED_HELP,
            long_help = UNTIL_SETTLED_LONG_HELP
        )]
        until_settled: bool,
        #[arg(
            long,
            requires = "follow",
            value_name = "SECONDS",
            help_heading = "Following",
            help = FOLLOW_TIMEOUT_HELP
        )]
        timeout: Option<u64>,
        #[arg(
            long,
            default_value_t = 10,
            requires = "follow",
            value_name = "SECONDS",
            help_heading = "Following",
            help = "Seconds between looks; at least 1"
        )]
        interval: u64,
    },
    #[command(
        about = "Land changes: queue them for the lander, or land them in-process",
        after_long_help = LAND_AFTER_LONG_HELP
    )]
    Land {
        #[arg(
            value_name = "WORKSPACE|REPO#MR",
            help = "Changes to land: workspaces or published MRs",
            long_help = "Changes to land: a workspace name, ticket ID or path; a consumer MR, e.g. swan-lake#12; or common's MR alone, e.g. swan-lake-common#5. An MR of common that another change's swl.toml names lands with that change. With --drop or --log, the lander's entries."
        )]
        targets: Vec<PathBuf>,
        #[arg(
            long,
            value_name = "WORKSPACE",
            help_heading = "Selecting changes",
            help = "Workspace to land [default: the enclosing one]"
        )]
        workspace: Option<PathBuf>,
        #[arg(
            long,
            value_name = "CONSUMER#MR",
            help_heading = "Selecting changes",
            help = "Published consumer MR to land, e.g. swan-lake#12"
        )]
        from: Option<String>,
        #[arg(
            long,
            conflicts_with_all = ["targets", "workspace", "from", "foreground", "drop", "log"],
            help_heading = "Queueing",
            help = "Queue every change that is ready, after asking",
            long_help = "Queue every change that waits only on the owner or on CI, WIP: drafts included. Without a terminal it refuses unless --yes."
        )]
        all: bool,
        #[arg(
            long,
            requires = "all",
            conflicts_with = "dry_run",
            help_heading = "Queueing",
            help = "With --all: queue without asking"
        )]
        yes: bool,
        #[arg(
            long,
            help_heading = "Queueing",
            help = "Land on its own instead of in a merge train",
            long_help = "Land on its own instead of in a merge train, pushing each MR's head to its base. Does not wait for an MR's own CI; the consumers' CI still gates the shared MRs. Queued, it goes first in its lane."
        )]
        direct: bool,
        #[arg(
            long,
            help_heading = "Queueing",
            help = "As --direct, and merge even when CI is failing",
            long_help = "As --direct, and merge even an MR whose CI is failing, skipping the consumers' CI gate too."
        )]
        force: bool,
        #[arg(
            long,
            help_heading = "Queueing",
            help = "Keep the workspace after everything has landed"
        )]
        keep: bool,
        #[arg(
            long,
            help_heading = "Queueing",
            help = "Run swl bump once nothing else is queued",
            long_help = "Run swl bump once nothing else is in the lander's queue; at the end of a followed --foreground run, even when no consumer is behind. Not with --dry-run."
        )]
        bump: bool,
        #[arg(
            long,
            help_heading = "Landing in-process",
            help = "Land in-process instead of queueing",
            long_help = "Land in-process instead of queueing; stops where the lander holds the repos."
        )]
        foreground: bool,
        #[arg(
            long,
            help_heading = "Landing in-process",
            help = "Print what would be done; write nothing",
            long_help = "Print what would be done; write nothing. Runs in-process, as --foreground. With --all, list what is ready and queue nothing."
        )]
        dry_run: bool,
        #[arg(
            long,
            short = 'f',
            conflicts_with_all = ["drop", "log"],
            help = "Follow until done: the lander's queue, or the --foreground run",
            long_help = "Follow until done: the lander's queue, or the --foreground run. Ctrl-C ends only the view, not the landings. With --foreground, once everything has landed and a consumer is behind common's promotion branch, it runs swl bump."
        )]
        follow: bool,
        #[arg(
            long,
            value_name = "SECONDS",
            help_heading = "Landing in-process",
            help = "With --foreground: seconds to wait [default: 300; 3600 with --follow]",
            long_help = "With --foreground: seconds to wait for the mirror and the forge [default: 300]; with --follow, for the whole run [default: 3600]."
        )]
        timeout: Option<u64>,
        #[arg(
            long,
            value_name = "SECONDS",
            help_heading = "Landing in-process",
            help = "With --foreground: seconds between checks [default: 10]"
        )]
        interval: Option<u64>,
        #[arg(
            long,
            conflicts_with_all = ["foreground", "dry_run", "log", "bump", "direct", "force", "keep"],
            help_heading = "Lander queue",
            help = "Remove the given entries from the lander's queue"
        )]
        drop: bool,
        #[arg(
            long,
            conflicts_with_all = ["foreground", "dry_run", "bump", "direct", "force", "keep"],
            help_heading = "Lander queue",
            help = "Print the lander's newest log, or an entry's lines",
            long_help = "Print the lander's newest log; with an entry, its lines in every log (kept 30 days)."
        )]
        log: bool,
    },
    #[command(
        about = "Rebase the change's open MR branches onto their bases and push them",
        after_long_help = REFRESH_AFTER_LONG_HELP
    )]
    Refresh {
        #[arg(long, help = "Print what would be done; write nothing")]
        dry_run: bool,
        #[arg(
            value_name = "WORKSPACE",
            conflicts_with = "workspace",
            help = "Workspace name, ticket ID or path [default: the enclosing one]"
        )]
        workspace_name: Option<PathBuf>,
        #[arg(long, value_name = "WORKSPACE", help = "As WORKSPACE")]
        workspace: Option<PathBuf>,
        #[arg(
            long,
            default_value_t = 300,
            value_name = "SECONDS",
            help = "Seconds to wait for the forge to show a pushed head"
        )]
        timeout: u64,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "SECONDS",
            help = "Seconds between checks"
        )]
        interval: u64,
    },
    #[command(
        about = "Move common's inputs forward, promote common, then move each consumer to it",
        after_long_help = BUMP_AFTER_LONG_HELP
    )]
    Bump {
        #[arg(long, help = "Print the plan; write nothing")]
        dry_run: bool,
        #[arg(long, help = "Run nix flake check --no-build on each relocked tree")]
        check: bool,
        #[arg(
            long,
            short = 'f',
            help = "Keep going until everything is bumped or waits for someone",
            long_help = "Look again every --interval while a step waits for nobody (CI, a mirror, the forge), until everything is bumped, a step waits for the owner or anyone, or --timeout passes. A table on a terminal."
        )]
        follow: bool,
        #[arg(
            long,
            value_name = "SECONDS",
            help = "Seconds to wait [default: 300; 3600 with --follow]",
            long_help = "Seconds to wait for the mirror and the forge [default: 300]; with --follow, for the whole run [default: 3600]."
        )]
        timeout: Option<u64>,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "SECONDS",
            help = "Seconds between checks; at least 1 with --follow"
        )]
        interval: u64,
    },
    #[command(
        about = "Fast-forward the views, the umbrella's master checkouts, to their bases",
        after_long_help = "\
Exit status:
  0  every view is up to date, fast-forwarded, or skipped with a warning
  2  error"
    )]
    Views {
        #[arg(long, help = "Do not fetch; use the refs already known")]
        no_fetch: bool,
    },
    #[command(
        about = "Fast-forward common's promotion branch to a commit of its master",
        after_long_help = PROMOTE_AFTER_LONG_HELP
    )]
    Promote {
        #[arg(help = "Commit of common's master [default: its origin/master]")]
        rev: Option<String>,
        #[arg(long, help = "Print what would be done; write nothing")]
        dry_run: bool,
        #[arg(
            long,
            default_value_t = 300,
            value_name = "SECONDS",
            help = "Seconds to wait for the mirror"
        )]
        timeout: u64,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "SECONDS",
            help = "Seconds between checks"
        )]
        interval: u64,
    },
    #[command(about = "Move the owner's GitHub fork branches that common's inputs use")]
    Fork {
        #[command(subcommand)]
        command: ForkCommands,
    },
    #[command(
        about = "Start, opt machines in or out of, promote or abandon a common-next experiment"
    )]
    Experiment {
        #[command(subcommand)]
        command: ExperimentCommands,
    },
    #[command(about = "Push the change, open its MRs and record them in the consumer")]
    Publish {
        #[arg(help = "Consumer checkout, e.g. swan-lake")]
        consumer: String,
        #[arg(
            long,
            value_name = "WORKSPACE",
            help = "Workspace name, ticket ID or path [default: the enclosing one]"
        )]
        workspace: Option<PathBuf>,
    },
    #[command(about = "Commit the relock of the landed swl.toml entries on the consumer's branch")]
    Finalize {
        #[arg(help = "Consumer repo [default: current directory]")]
        dir: Option<PathBuf>,
        #[arg(long, help = "Wait until every merged entry is promoted and mirrored")]
        wait: bool,
        #[arg(
            long,
            default_value_t = 300,
            value_name = "SECONDS",
            help = "Seconds to wait with --wait"
        )]
        timeout: u64,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "SECONDS",
            help = "Seconds between checks with --wait"
        )]
        interval: u64,
    },
    #[command(about = "CI gate: an MR's flake.lock and swl.toml, or master's pin policy")]
    Check {
        #[arg(help = "Repo [default: current directory]")]
        dir: Option<PathBuf>,
        #[arg(
            long,
            help = "Event to check [default: from GITHUB_EVENT_NAME and GITHUB_REF]"
        )]
        event: Option<Event>,
        #[arg(
            long,
            value_name = "REV",
            help = "Revision an MR is compared against [default: origin/$GITHUB_BASE_REF, fetched]"
        )]
        base: Option<String>,
        #[arg(
            long,
            value_name = "BRANCH",
            help = "MR's head branch [default: $GITHUB_HEAD_REF]"
        )]
        head_ref: Option<String>,
    },
    #[command(about = "Commands for CI jobs, and reading CI's runs and logs")]
    Ci {
        #[command(subcommand)]
        command: CiCommands,
    },
    #[command(
        about = "Print the shell function swl, which cds after start and cd",
        after_long_help = "Example:\n  eval \"$(swl hook zsh)\""
    )]
    Hook { shell: hook::Shell },
    #[command(about = "Run a tool with the workspace's overrides and guards (for the wrappers)")]
    Shim {
        tool: Tool,
        #[arg(long, value_name = "DIR")]
        workspace: PathBuf,
        #[arg(
            last = true,
            allow_hyphen_values = true,
            help = "Arguments for the tool"
        )]
        args: Vec<OsString>,
    },
    #[command(about = "Change the shell to a workspace or checkout; fzf picks without arguments")]
    Cd {
        #[arg(help = "Workspace: name, ticket or path [default: pick with fzf]")]
        workspace: Option<String>,
        #[arg(help = "Checkout of it: name or unique prefix")]
        checkout: Option<String>,
    },
    #[command(about = "Print the agent instructions bundled with this swl")]
    AgentHooks {
        #[command(subcommand)]
        command: AgentHooksCommands,
    },
    #[command(about = "Git merge drivers that swl views configures")]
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
    #[command(about = "Print the paragraph for a project's agent instructions")]
    Init,
    #[command(about = "Print a bundled document")]
    ShowDocument {
        #[arg(value_name = "TOPIC", help = "Topic; start with overview")]
        topic: String,
    },
}

#[derive(Subcommand)]
enum MergeDriverCommands {
    #[command(
        about = "Merge two bumps of tools/swl/version.nix (git's driver swl-version)",
        after_long_help = "\
Exit status:
  0  merged
  2  left as a conflict, with git's conflict markers in OURS"
    )]
    Version {
        #[arg(help = "The merge base's version (git's %O)")]
        base: PathBuf,
        #[arg(help = "Ours (git's %A), which gets the result")]
        ours: PathBuf,
        #[arg(help = "Theirs (git's %B)")]
        theirs: PathBuf,
    },
}

const FOLLOW_HELP: &str = "Keep reading and redraw as CI, the mirror and the forge move; read-only";
const FOLLOW_LONG_HELP: &str = "Keep reading and redraw as CI, the mirror and the forge move, with a log of the changes. Read-only: acts on nothing, takes no lock. On a terminal until Ctrl-C or --timeout; without one, a line per change until settled.";
const UNTIL_SETTLED_HELP: &str = "Stop once nothing can move on its own";
const UNTIL_SETTLED_LONG_HELP: &str =
    "Stop once nothing can move on its own: no row waits for nobody. Implied without a terminal.";
const FOLLOW_TIMEOUT_HELP: &str =
    "Seconds before it stops [default: none on a terminal, 3600 without]";

const FOLLOW_AFTER_LONG_HELP: &str = "\
Exit status:
  0  done; with --follow, nothing waits (landed, or no MR needed)
  2  error
  3  a row waits for the owner
  4  a row waits for anyone
  5  the deadline came while a row waited for nobody (CI, a mirror, the forge)
  3 to 5 come from --follow only, when it stops by itself: the most
  actionable of the rows.";

const LAND_AFTER_LONG_HELP: &str = "\
Examples:
  swl land swan-lake#12 --follow
  swl land --all --follow
  swl land --drop swan-lake#12
  swl land --log swan-lake#12

Exit status:
  0  landed, queued, nothing to land, or a dry run
  2  error, also when another land or bump holds a repo
  3  the next step waits for the owner
  4  the next step waits for anyone
  5  the next step waits for nobody (CI, a mirror, the forge): rerun later
  3 to 5 come from --follow and --foreground only; with several changes,
  the most actionable of their stops.";

const REFRESH_AFTER_LONG_HELP: &str = "\
Exit status:
  0  every MR branch contains its base or was rebased, or a dry run
  2  error
  3  the next step waits for the owner
  4  the next step waits for anyone
  5  the next step waits for nobody (the forge): rerun later";

const BUMP_AFTER_LONG_HELP: &str = "\
Exit status:
  0  bumped, nothing to bump, or a dry run
  2  error, also when another land or bump holds a repo
  3  the next step waits for the owner
  4  the next step waits for anyone
  5  the next step waits for nobody (CI, a mirror, the forge): rerun later;
     with --follow, the deadline came while it did";

const PROMOTE_AFTER_LONG_HELP: &str = "\
Exit status:
  0  promoted and mirrored, already promoted, or a dry run
  2  error
  3  the next step waits for the owner
  5  the next step waits for nobody (the mirror): rerun later";

const FORK_AFTER_LONG_HELP: &str = "\
Exit status:
  0  done, nothing to do, or a dry run
  2  error
  3  the next step waits for the owner
  5  the next step waits for nobody (a branch moved): rerun later";

#[derive(Subcommand)]
enum ForkCommands {
    #[command(
        about = "Create or fast-forward a fork branch to an upstream ref, or with --auto the declared ones",
        after_long_help = FORK_AFTER_LONG_HELP
    )]
    Set {
        #[arg(
            long,
            help = "Fast-forward the fork branches common declares to what they follow upstream",
            long_help = "Fast-forward every fork branch that common's master and its running experiments declare (or those of the named forks) to what it follows upstream. With no fork named, a dry run unless --apply."
        )]
        auto: bool,
        #[arg(
            long,
            requires = "auto",
            conflicts_with = "dry_run",
            help = "With --auto and no fork named: write"
        )]
        apply: bool,
        #[arg(long, help = "Print what would be done; write nothing")]
        dry_run: bool,
        #[arg(
            value_name = "ARGS",
            help = "<fork> <branch> <upstream-ref>[@rev]; with --auto, forks to cover [default: all]"
        )]
        args: Vec<String>,
    },
    #[command(
        about = "Promote an experiment's swan-lake-next fork branches to swan-lake-current",
        after_long_help = FORK_AFTER_LONG_HELP
    )]
    Promote {
        #[arg(help = "Commit of swan-lake-common, e.g. origin/<experiment branch>")]
        common_rev: String,
        #[arg(long, help = "Print what would be done; write nothing")]
        dry_run: bool,
    },
    #[command(
        about = "Delete fork and experiment branches that no base branch's lock references",
        after_long_help = FORK_AFTER_LONG_HELP
    )]
    Cleanup {
        #[arg(
            value_name = "FORK:BRANCH",
            help = "A fork's swan-lake-next/* or swan-lake-current/* branch, as <owner>/<repo>:<branch>"
        )]
        branches: Vec<String>,
        #[arg(
            long = "common-branch",
            value_name = "BRANCH",
            help = "An experiment branch of swan-lake-common"
        )]
        common_branches: Vec<String>,
        #[arg(long, help = "Print what would be deleted; write nothing")]
        dry_run: bool,
    },
}

const EXPERIMENT_AFTER_LONG_HELP: &str = "\
Exit status:
  0  done, or a dry run
  2  error
  3  the next step waits for the owner
  4  the next step waits for anyone
  5  the next step waits for nobody (CI, a mirror, the forge): rerun later";

const EXPERIMENT_END_AFTER_LONG_HELP: &str = "\
Exit status:
  0  done, or a dry run; branches still referenced stay for a later run
  2  error
  3  the next step waits for the owner
  4  the next step waits for anyone
  5  the next step waits for nobody (CI, a mirror, the forge): rerun later";

#[derive(Subcommand)]
enum ExperimentCommands {
    #[command(
        about = "Start an experiment of the workspace's common branch in a consumer's idle slot",
        after_long_help = EXPERIMENT_AFTER_LONG_HELP
    )]
    Start {
        #[arg(help = "Consumer, e.g. swan-lake")]
        consumer: String,
        #[arg(help = "Machines of its common-sets.toml to opt in")]
        machines: Vec<String>,
        #[arg(
            long,
            default_value = "common-next",
            help = "Slot: common-next, or common-next-<label> that its flake.nix declares"
        )]
        input: String,
        #[arg(
            long,
            value_name = "WORKSPACE",
            help = "Workspace name, ticket ID or path [default: the enclosing one]"
        )]
        workspace: Option<PathBuf>,
        #[arg(long, help = "Print the first write; write nothing")]
        dry_run: bool,
        #[arg(
            long,
            default_value_t = 300,
            value_name = "SECONDS",
            help = "Seconds to wait for the mirror and the forge"
        )]
        timeout: u64,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "SECONDS",
            help = "Seconds between checks"
        )]
        interval: u64,
    },
    #[command(
        about = "Opt machines in to a consumer's running experiment, by an MR",
        after_long_help = EXPERIMENT_AFTER_LONG_HELP
    )]
    OptIn {
        #[arg(help = "Consumer, e.g. swan-lake")]
        consumer: String,
        #[arg(required = true, help = "Machines of its common-sets.toml")]
        machines: Vec<String>,
        #[arg(
            long,
            default_value = "common-next",
            help = "Experiment input: common-next or common-next-<label>"
        )]
        input: String,
        #[arg(long, help = "Print the first write; write nothing")]
        dry_run: bool,
        #[arg(
            long,
            default_value_t = 300,
            value_name = "SECONDS",
            help = "Seconds to wait for the forge"
        )]
        timeout: u64,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "SECONDS",
            help = "Seconds between checks"
        )]
        interval: u64,
    },
    #[command(
        about = "Opt machines out of a consumer's running experiment, back on common, by an MR",
        after_long_help = EXPERIMENT_AFTER_LONG_HELP
    )]
    OptOut {
        #[arg(help = "Consumer, e.g. swan-lake")]
        consumer: String,
        #[arg(required = true, help = "Machines of its common-sets.toml")]
        machines: Vec<String>,
        #[arg(
            long,
            default_value = "common-next",
            help = "Experiment input: common-next or common-next-<label>"
        )]
        input: String,
        #[arg(long, help = "Print the first write; write nothing")]
        dry_run: bool,
        #[arg(
            long,
            default_value_t = 300,
            value_name = "SECONDS",
            help = "Seconds to wait for the forge"
        )]
        timeout: u64,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "SECONDS",
            help = "Seconds between checks"
        )]
        interval: u64,
    },
    #[command(
        about = "Abandon an experiment: close its MR, put the consumers back on common, clean up",
        after_long_help = EXPERIMENT_END_AFTER_LONG_HELP
    )]
    Abandon {
        #[arg(
            value_name = "EXPERIMENT",
            help = "swan-lake-common#<MR> or its branch [default: the one running experiment]"
        )]
        experiment: Option<String>,
        #[arg(long, help = "Print the plan and the first writes; write nothing")]
        dry_run: bool,
        #[arg(
            long,
            default_value_t = 300,
            value_name = "SECONDS",
            help = "Seconds to wait for the forge"
        )]
        timeout: u64,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "SECONDS",
            help = "Seconds between checks"
        )]
        interval: u64,
    },
    #[command(
        about = "Promote a running experiment: land it, end it in the consumers, clean up",
        after_long_help = EXPERIMENT_END_AFTER_LONG_HELP
    )]
    Promote {
        #[arg(
            value_name = "EXPERIMENT",
            help = "swan-lake-common#<MR> or its branch [default: the one running experiment]"
        )]
        experiment: Option<String>,
        #[arg(long, help = "Print the plan and the first write; write nothing")]
        dry_run: bool,
        #[arg(
            long,
            help = "Land common's MR as swl land --direct does",
            long_help = "Land common's MR by pushing its head to master, as swl land --direct does. The consumers' MRs still merge when green."
        )]
        direct: bool,
        #[arg(
            long,
            default_value_t = 300,
            value_name = "SECONDS",
            help = "Seconds to wait for the mirror and the forge"
        )]
        timeout: u64,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "SECONDS",
            help = "Seconds between checks"
        )]
        interval: u64,
    },
}

#[derive(Subcommand)]
enum CiCommands {
    #[command(
        about = "Print the shared inputs that CI builds this checkout with, as one JSON line"
    )]
    Snapshot {
        #[arg(help = "Repo CI checked out [default: current directory]")]
        dir: Option<PathBuf>,
    },
    #[command(about = "Put CI's nix wrappers on $GITHUB_PATH")]
    Env {
        #[arg(help = "Repo CI checked out [default: current directory]")]
        dir: Option<PathBuf>,
        #[arg(
            long,
            value_name = "FILE|-",
            help = "Use this CI snapshot, with no MR lookup; - for stdin"
        )]
        snapshot: Option<PathBuf>,
    },
    #[command(
        about = "Check that a moved common is in common's master and is no step back",
        after_long_help = "\
Exit status:
  0  it is, or this MR leaves common alone
  1  it is not
  2  error"
    )]
    LandingCheck {
        #[arg(help = "Repo CI checked out [default: current directory]")]
        dir: Option<PathBuf>,
        #[arg(
            long,
            value_name = "REV",
            help = "Compare with the merge base with REV [default: origin/master, fetched]"
        )]
        base: Option<String>,
    },
    #[command(
        about = "Check flake.lock's entry of common against its commit on the forge",
        after_long_help = "\
Exit status:
  0  it is what the commit gives
  1  it is not
  2  error"
    )]
    LockCheck {
        #[arg(help = "Repo CI checked out [default: current directory]")]
        dir: Option<PathBuf>,
    },
    #[command(
        about = "Make an MR depend on the common MR it locks and on the MR it targets",
        after_long_help = "\
Needs $SWL_FORGE_TOKEN, a token that may edit the MR.

Exit status:
  0  done
  1  the MR targets another branch than master
  2  error"
    )]
    Link {
        #[arg(value_name = "REPO#MR", help = "The MR [default: the one CI runs for]")]
        mr: Option<String>,
    },
    #[command(
        about = "Rerun the consumers' landing checks that waited for common's master",
        after_long_help = "\
Uses $SWL_FORGE_TOKEN, else fj's login; it needs write access to the consumers.

Exit status:
  0  done, also when there is nothing to rerun
  1  something could not be read or rerun, or still runs after --timeout
  2  error"
    )]
    RerunLanding {
        #[arg(
            required = true,
            value_name = "CONSUMER",
            help = "Consumers' repo names"
        )]
        consumers: Vec<String>,
        #[arg(long, help = "Print the reruns, change nothing")]
        dry_run: bool,
        #[arg(
            long,
            default_value_t = 900,
            value_name = "SECONDS",
            help = "Seconds to wait for running landing jobs"
        )]
        timeout: u64,
        #[arg(
            long,
            default_value_t = 10,
            value_name = "SECONDS",
            help = "Seconds between checks"
        )]
        interval: u64,
    },
    #[command(
        about = "Print CI's runs and jobs, and the failed jobs' logs; read-only",
        after_long_help = "\
Exit status:
  0  printed, also when CI failed
  2  error"
    )]
    Log {
        #[arg(
            value_name = "REPO#MR|REPO@COMMIT|URL|REPO",
            help = "MR (runs at its head), commit or branch, run/job web URL, or a repo with --run"
        )]
        target: String,
        #[arg(help = "Job whose log to print: id, name or part of it [default: every failed job]")]
        job: Option<String>,
        #[arg(
            long,
            value_name = "ID",
            help = "Run by its API id, as swl ci log lists it"
        )]
        run: Option<u64>,
        #[arg(
            long,
            help = "Print the whole log",
            long_help = "Print the whole log, not just the failing lines and the last 60."
        )]
        full: bool,
    },
    /// What the wrapper of `ci env` runs
    #[command(hide = true)]
    Shim {
        #[arg(long, value_name = "DIR")]
        flake: PathBuf,
        #[arg(long = "override", num_args = 2, value_names = ["INPUT", "URL"], conflicts_with = "snapshot_json")]
        overrides: Vec<String>,
        #[arg(long, value_enum)]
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
    #[command(about = "Add a checkout to the workspace")]
    Add {
        #[arg(value_name = "CHECKOUT", help = "A consumer, or <repo>@<input>")]
        name: String,
        #[arg(long, help = "Branch to check out [default: the workspace's]")]
        branch: Option<String>,
        #[arg(
            long,
            conflicts_with = "branch",
            help = "Detach at the base, for a checkout only built against"
        )]
        detached: bool,
        #[arg(
            long,
            value_name = "WORKSPACE",
            help = "Workspace name, ticket ID or path [default: the enclosing one]"
        )]
        workspace: Option<PathBuf>,
        #[arg(long, help = "Do not fetch the source first")]
        no_fetch: bool,
        #[arg(long, help = "Do not run swl env afterwards")]
        no_env: bool,
    },
    #[command(
        about = "Make missing sources and views, and repair the sources' git config",
        after_long_help = "\
Exit status:
  0  every repo's source is set up
  2  error, after the other repos are done"
    )]
    Clone {
        #[arg(help = "Repos of the config [default: all]")]
        repos: Vec<String>,
    },
    #[command(about = "Remove a workspace: its worktrees, pushed branches and directory")]
    Remove {
        #[arg(
            value_name = "WORKSPACE",
            conflicts_with = "workspace",
            help = "Workspace name, ticket ID or path [default: the enclosing one]"
        )]
        workspace_name: Option<PathBuf>,
        #[arg(long, value_name = "WORKSPACE", help = "As WORKSPACE")]
        workspace: Option<PathBuf>,
        #[arg(
            long,
            help = "Remove dirty or unpushed checkouts too",
            long_help = "Remove checkouts with uncommitted or untracked files, or commits on no remote branch, too. A branch with commits on no remote branch is kept, unless its checkout is clean and its MR merged it rebased."
        )]
        force: bool,
        #[arg(long, help = "Do not fetch the sources or ask the forge")]
        no_fetch: bool,
    },
    #[command(about = "Remove every workspace that swl ls marks removable")]
    Prune {
        #[arg(long, help = "Print what would be removed; write nothing")]
        dry_run: bool,
        #[arg(long, help = "Do not fetch or ask the forge")]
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
            | Commands::Cd { .. }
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
                    &forge::ForgeReader::from_env(),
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
                if follow && dry_run {
                    bail!("--follow with --all --dry-run: a dry run queues nothing to follow");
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
                    follow,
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
                    let item = follow::plan::item(&config, target, &fetcher, &reader)?;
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
        } => {
            return ci::run_snapshot(
                &workspace_dir(dir)?,
                &Config::load(config_flag)?,
                &AnonApi::from_env(),
            );
        }
        Commands::Ci {
            command: CiCommands::LandingCheck { dir, base },
        } => {
            return ci_common::run_landing_check(
                &workspace_dir(dir)?,
                base.as_deref(),
                &Config::load(config_flag)?,
            );
        }
        Commands::Ci {
            command: CiCommands::LockCheck { dir },
        } => return ci_common::run_lock_check(&workspace_dir(dir)?, &Config::load(config_flag)?),
        Commands::Ci {
            command: CiCommands::Link { mr },
        } => return ci_link::run(mr.as_deref(), &Config::load(config_flag)?),
        Commands::Ci {
            command:
                CiCommands::RerunLanding {
                    consumers,
                    dry_run,
                    timeout,
                    interval,
                },
        } => {
            let options = ci_rerun::Options {
                dry_run,
                timeout: Duration::from_secs(timeout),
                interval: Duration::from_secs(interval),
            };
            return ci_rerun::run(&consumers, &options, &Config::load(config_flag)?);
        }
        Commands::Ci {
            command: CiCommands::Env { dir, snapshot },
        } => {
            let dir = workspace_dir(dir)?;
            let config = Config::load(config_flag)?;
            let swl = swl_exe()?;
            return match snapshot {
                Some(source) => ci::run_env_snapshot(&dir, &source, &config, &swl),
                None => ci::run_env(&dir, &config, &AnonApi::from_env(), &swl),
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
            let pairs = overrides
                .chunks(2)
                .map(|p| (p[0].clone(), p[1].clone()))
                .collect();
            return match (client, snapshot_json) {
                (Some(client), Some(json)) => shim::run_ci_snapshot(&flake, client, &json, args),
                (Some(client), None) => shim::run_ci_fixed(&flake, client, pairs, args),
                (None, _) => shim::run_ci(&flake, pairs, args),
            };
        }
        Commands::LanderDaemon { log_file } => {
            return lander::daemon::run(&Config::load(config_flag)?, log_file.as_deref());
        }
        Commands::MergeDriver {
            command: MergeDriverCommands::Version { base, ours, theirs },
        } => return merge_driver::run(&base, &ours, &theirs),
        Commands::Hook { shell } => print!("{}", hook::script(shell)),
        Commands::Cd {
            workspace,
            checkout,
        } => {
            return cd::run(
                &Config::load(config_flag)?,
                workspace.as_deref(),
                checkout.as_deref(),
            );
        }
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
    // say so: refused at once, but by the shims (nix's to say), the
    // commands that only print, and `swl cd`, which leaves the removed
    // directory.
    let exempt = matches!(
        cli.command,
        Commands::Hook { .. } | Commands::Cd { .. } | Commands::AgentHooks { .. }
    );
    let ran = match shim || exempt {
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

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::{Cli, Commands};

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn f_is_follow_on_land_bump_status_and_ls() {
        let follows = |args: &[&str]| {
            let cli = Cli::try_parse_from([&["swl"], args].concat()).unwrap();
            match cli.command {
                Commands::Land { follow, .. }
                | Commands::Bump { follow, .. }
                | Commands::Status { follow, .. }
                | Commands::Ls { follow, .. } => follow,
                _ => unreachable!(),
            }
        };
        for args in [
            &["land", "swan-lake#12", "-f"][..],
            &["land", "-f"],
            &["land", "--all", "-f"],
            &["land", "--foreground", "swan-lake#12", "-f"],
            &["bump", "-f"],
            &["status", "-f"],
            &["ls", "-f"],
        ] {
            assert!(follows(args), "{args:?}");
        }
        assert!(!follows(&["land", "swan-lake#12"]));
    }
}
