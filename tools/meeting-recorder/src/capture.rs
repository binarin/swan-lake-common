//! The capture process of one recording, run by the systemd user unit
//! until it is stopped: one `pw-record` stream with two channels, linked
//! by hand to the mic (or an echo canceller in front of it) and to the
//! default sink's monitor, so both sides come from the same graph cycle and
//! stay aligned. Everything is torn down when the unit stops.

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use signal_hook::consts::{SIGINT, SIGTERM};

use crate::commands::Ctx;
use crate::config::EchoCancel;
use crate::notify;
use crate::pipewire::{Graph, Names, aec_config, has_port, pick_output_port};
use crate::queue::{Source, State};
use crate::store::seal_if_kept;

const PORT_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

fn output(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("running {program}"))?;
    if !out.status.success() {
        bail!("{program} {}: {}", args.join(" "), out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn ports(direction: &str) -> Result<String> {
    output("pw-link", &[direction])
}

/// Polls `f` until it gives a value or the timeout passes.
fn wait_for<T>(what: &str, mut f: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let deadline = Instant::now() + PORT_TIMEOUT;
    loop {
        if let Some(v) = f()? {
            return Ok(v);
        }
        if Instant::now() > deadline {
            bail!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_input(port: &str) -> Result<()> {
    wait_for(port, || Ok(has_port(&ports("-i")?, port).then_some(())))
}

fn wait_for_output(node: &str, monitor: bool) -> Result<String> {
    wait_for(&format!("the ports of {node}"), || {
        Ok(pick_output_port(&ports("-o")?, node, monitor))
    })
}

fn link(from: &str, to: &str) -> Result<()> {
    output("pw-link", &[from, to]).map(drop)
}

/// Child processes, stopped in reverse order of start.
#[derive(Default)]
struct Children(Vec<(&'static str, Child)>);

impl Children {
    fn stop_all(&mut self) {
        while let Some((name, mut child)) = self.0.pop() {
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
            let deadline = Instant::now() + STOP_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(50))
                    }
                    _ => {
                        log::warn!("{name} did not stop; killing it");
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
    }
}

impl Drop for Children {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn start_aec(ctx: &Ctx, names: &Names, mic: &str, sink: &str) -> Result<Child> {
    let config = ctx.queue.root().join(format!("{}.conf", names.aec_source));
    fs::write(&config, aec_config(names))?;
    let mut child = Command::new("pipewire")
        .arg("-c")
        .arg(&config)
        .spawn()
        .context("starting the echo canceller")?;
    let linked = (|| {
        let capture_in = format!("{}:input_MONO", names.aec_capture);
        let reference_in = format!("{}:input_MONO", names.aec_reference);
        wait_for_input(&capture_in)?;
        wait_for_input(&reference_in)?;
        wait_for_output(&names.aec_source, false)?;
        let outputs = ports("-o")?;
        let mic_port = pick_output_port(&outputs, mic, false)
            .ok_or_else(|| anyhow!("no capture port on {mic}"))?;
        let monitor_port = pick_output_port(&outputs, sink, true)
            .ok_or_else(|| anyhow!("no monitor port on {sink}"))?;
        link(&mic_port, &capture_in)?;
        link(&monitor_port, &reference_in)
    })();
    match linked {
        Ok(()) => Ok(child),
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(e)
        }
    }
}

fn set_sources(ctx: &Ctx, id: &str, mic: Source, monitor: Source) -> Result<()> {
    let lock = ctx.queue.lock()?;
    let mut meta = ctx.queue.read(id)?;
    meta.mic = Some(mic);
    meta.monitor = Some(monitor);
    ctx.queue.write(&lock, &meta)
}

/// Records until a stop signal.
fn record(ctx: &Ctx, id: &str, stop: &AtomicBool) -> Result<()> {
    let meta = ctx.queue.read(id)?;
    let graph = Graph::from_dump(&output("pw-dump", &[])?)?;
    let sink = graph.default_sink()?;
    let source = graph.default_source()?;
    let echo_cancel = match ctx.config.echo_cancel {
        EchoCancel::On => true,
        EchoCancel::Off => false,
        EchoCancel::Auto => !graph.is_headset(&sink),
    };
    let names = Names::new(id);
    let mut children = Children::default();
    let mut mic = Source {
        node: source.clone(),
        echo_cancel: false,
    };
    if echo_cancel {
        match start_aec(ctx, &names, &source, &sink) {
            Ok(child) => {
                children.0.push(("echo canceller", child));
                mic = Source {
                    node: names.aec_source.clone(),
                    echo_cancel: true,
                };
            }
            Err(e) => {
                log::warn!("echo cancellation failed, recording the plain mic: {e:#}");
                notify("Recording without echo cancellation", &format!("{e:#}"));
            }
        }
    }
    log::info!(
        "recording {id}: mic {}{}, remote side {sink}'s monitor",
        mic.node,
        if mic.echo_cancel {
            " (echo-cancelled)"
        } else {
            ""
        }
    );
    set_sources(
        ctx,
        id,
        mic.clone(),
        Source {
            node: sink.clone(),
            echo_cancel: false,
        },
    )?;

    let properties = format!(
        "{{ node.name = {} node.description = \"Meeting recorder\" }}",
        serde_json::to_string(&names.record)?
    );
    let rate = meta.sample_rate.to_string();
    let recorder = Command::new("pw-record")
        .args(["--target", "0", "--rate", &rate, "--channels", "2"])
        .args(["--channel-map", "FL,FR", "--format", "s16"])
        .args(["--properties", &properties])
        .arg(ctx.queue.audio_path(&meta))
        .spawn()
        .context("starting pw-record")?;
    children.0.push(("pw-record", recorder));

    let me = format!("{}:input_FL", names.record);
    let them = format!("{}:input_FR", names.record);
    wait_for_input(&me)?;
    wait_for_input(&them)?;
    let mic_port = wait_for_output(&mic.node, false)?;
    let monitor_port = wait_for_output(&sink, true)?;
    link(&mic_port, &me)?;
    link(&monitor_port, &them)?;

    while !stop.load(Ordering::Relaxed) {
        let (_, recorder) = children.0.last_mut().expect("pw-record is running");
        if let Some(status) = recorder.try_wait()? {
            bail!("pw-record exited: {status}");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    children.stop_all();
    Ok(())
}

fn has_audio(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.len() > 0)
}

pub fn capture(ctx: &Ctx, id: &str) -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGTERM, SIGINT] {
        signal_hook::flag::register(signal, Arc::clone(&stop))?;
    }
    let meta = ctx.queue.read(id)?;
    if meta.state != State::Recording {
        bail!("{id} is not recording");
    }
    let result = record(ctx, id, &stop);
    let _ = fs::remove_file(
        ctx.queue
            .root()
            .join(format!("{}.conf", Names::new(id).aec_source)),
    );

    let lock = ctx.queue.lock()?;
    if result.is_err() && !has_audio(&ctx.queue.audio_path(&meta)) {
        ctx.queue.remove(&lock, id)?;
        return result;
    }
    ctx.queue.finish(&lock, id, crate::commands::now())?;
    drop(lock);
    if let Err(e) = seal_if_kept(&ctx.queue, &ctx.store, ctx.sealer.as_ref(), id) {
        notify("Kept audio not stored", &format!("{e:#}"));
        log::error!("storing {id}: {e:#}");
    }
    result
}
