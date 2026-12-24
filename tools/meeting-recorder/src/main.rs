//! Records a meeting on demand: the mic and the remote side as two
//! channels, tagged with niri-desk's current project, queued on tmpfs for
//! transcription; kept audio is also encrypted into a store. The
//! transcriber turns the queue into transcripts with whisper. README.md has
//! both queues' formats.

mod audio;
mod capture;
mod commands;
mod config;
mod pipewire;
mod queue;
mod store;
mod transcribe;
mod transcript;
mod waybar;
mod whisper;

use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use anyhow::{Result, anyhow};
use clap::{Parser, Subcommand};
use log::LevelFilter;
use niri_desk::protocol::{DaemonRequest, ask_daemon};

use crate::audio::Ffmpeg;
use crate::commands::{Ctx, KeepMode, Systemd, now};
use crate::config::Config;
use crate::queue::Queue;
use crate::store::{Age, Store};
use crate::transcribe::Transcriber;
use crate::transcript::Output;
use crate::whisper::Curl;

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Settings; $XDG_CONFIG_HOME/meeting-recorder/config.json by default.
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Start a recording, or stop the one in progress.
    Toggle,
    Start,
    Stop,
    /// Change the keep flag of the recording in progress, else of the latest
    /// one waiting.
    Keep {
        #[arg(value_enum, default_value = "toggle")]
        mode: KeepMode,
        /// A recording other than the default one.
        #[arg(long)]
        id: Option<String>,
    },
    /// Print the queue's metadata as a JSON array.
    Status,
    /// Run as a waybar custom module.
    Waybar,
    /// Transcribe queued recordings until stopped; run by the systemd unit.
    Transcribe,
    /// Capture a recording until stopped; run by the systemd unit.
    #[command(hide = true)]
    Capture {
        id: String,
    },
}

/// A desktop notification, for errors of commands run from a key or a
/// click, where nobody sees stderr.
pub fn notify(summary: &str, body: &str) {
    let _ = Command::new("notify-send")
        .args(["--app-name", "meeting-recorder", summary, body])
        .status();
}

fn current_project() -> Option<String> {
    match ask_daemon(
        &DaemonRequest::Project { watch: false },
        Duration::from_secs(1),
    ) {
        Ok(reply) if reply.project.is_some() => reply.project,
        Ok(reply) => {
            log::warn!("niri-desk gave no project: {:?}", reply.error);
            None
        }
        Err(e) => {
            log::warn!("asking niri-desk for the project: {e:#}");
            None
        }
    }
}

/// Prints a line whenever the module changes. It wakes just after each
/// whole second, so the timers tick evenly.
fn run_waybar(ctx: &Ctx) -> Result<()> {
    let grace = ctx.config.transcriber.grace();
    let mut last = String::new();
    let mut stdout = std::io::stdout();
    loop {
        let metas = ctx.queue.list().unwrap_or_else(|e| {
            log::warn!("{e:#}");
            Vec::new()
        });
        let now = now();
        let line = waybar::render(&metas, now, grace).to_string();
        if line != last {
            writeln!(stdout, "{line}")?;
            stdout.flush()?;
            last = line;
        }
        let into_second = u64::from(now.timestamp_subsec_millis().min(999));
        std::thread::sleep(Duration::from_millis(1010 - into_second));
    }
}

fn run_transcriber(ctx: Ctx) -> Result<()> {
    let settings = &ctx.config.transcriber;
    let whisper = Box::new(Curl {
        url: settings.url.clone(),
        model: settings.model.clone(),
    });
    let output = Output {
        dir: transcribe::output_dir(settings.transcript_dir.as_ref())?,
    };
    Transcriber::new(
        ctx,
        whisper,
        Box::new(Ffmpeg),
        output,
        Box::new(notify),
        Box::new(now),
    )
    .run()
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let level = match cli.command {
        Cmd::Capture { .. } | Cmd::Transcribe => LevelFilter::Info,
        _ => LevelFilter::Warn,
    };
    pretty_env_logger::formatted_timed_builder()
        .filter_level(level)
        .parse_default_env()
        .init();
    let config = Config::load(cli.config.as_deref())?;
    let store_dir = match &config.store_dir {
        Some(dir) => dir.clone(),
        None => Store::default_dir()?,
    };
    let sealer = Box::new(Age {
        recipients: config.recipients.clone(),
    });
    let ctx = Ctx {
        queue: Queue::new(Queue::default_root()?),
        store: Store { dir: store_dir },
        config,
        units: Box::new(Systemd),
        sealer,
    };
    let interactive = !matches!(cli.command, Cmd::Status | Cmd::Waybar);
    let result = match cli.command {
        Cmd::Toggle => ctx.toggle(current_project),
        Cmd::Start => ctx.start(current_project(), now()).map(drop),
        Cmd::Stop => match ctx.active_id()? {
            Some(id) => ctx.stop(&id),
            None => Err(anyhow!("not recording")),
        },
        Cmd::Keep { mode, id } => ctx.keep(mode, id).map(drop),
        Cmd::Status => {
            println!("{}", serde_json::to_string_pretty(&ctx.queue.list()?)?);
            Ok(())
        }
        Cmd::Waybar => run_waybar(&ctx),
        Cmd::Capture { id } => capture::capture(&ctx, &id),
        Cmd::Transcribe => run_transcriber(ctx),
    };
    if let Err(e) = &result
        && interactive
    {
        notify("Meeting recorder", &format!("{e:#}"));
    }
    result
}
