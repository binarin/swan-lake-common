//! The lander: `swl land`'s daemon, one per user and umbrella, started on
//! demand. `swl land X…` queues the changes on disk and returns; the
//! lander lands them with the follow engine ([`crate::follow`]), the
//! entries queued meanwhile joining its live plan ([`engine`]).
//!
//! On disk, in `<umbrella>/.swl-lander/` ([`paths`]): `queue.json`, the
//! queue and how each entry stands ([`queue`]), changed under the lock of
//! `queue.lock` by `swl land` and the lander alike; `daemon.lock`, locked
//! by the running lander, which names its pid; `log/`, a log per lander
//! lifetime ([`log`]); `start-failed`, why the last lander did not start
//! ([`start_failed`]).
//!
//! The socket, `$XDG_RUNTIME_DIR/swl-lander-<hash of the umbrella>.sock`,
//! carries one exchange per connection, a line of JSON each way: the
//! client's [`Hello`], naming its version ([`version`]), and the lander's
//! [`Reply`]. The same version wakes the lander, which takes up the queue
//! at once; another one makes it restart: it lets the run in flight end,
//! writes the queue and exits, and the client starts its own swl as the
//! next lander, which waits for the lock. `swl land` changes the queue
//! itself before it says hello, so that nothing it queued waits for the
//! lander to answer.
//!
//! A lander is started detached (its own session) by `swl land`, and by any
//! other swl command that finds work in the queue and no lander running
//! ([`client::ensure_running`]); it exits after
//! [`daemon::IDLE`] without work. [`client`] is `swl land`'s side,
//! [`daemon`] the lander's, [`follow_queue`] `swl land --follow`, [`all`]
//! the set of `swl land --all`.

pub(crate) mod all;
pub(crate) mod client;
pub(crate) mod daemon;
pub(crate) mod engine;
pub(crate) mod follow_queue;
pub(crate) mod log;
pub(crate) mod notify;
pub(crate) mod paths;
pub(crate) mod queue;
pub(crate) mod start_failed;
pub(crate) mod train;

use serde::{Deserialize, Serialize};

use crate::{config::Config, follow::display::table_lines};

/// What a client says on connecting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Hello {
    /// The client's [`version`].
    pub(crate) version: String,
}

/// What the lander answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "kebab-case")]
pub(crate) enum Reply {
    /// Woken: it takes up the queue now.
    Woken,
    /// It runs another version, `version`, and restarts: the client
    /// starts its own as the next lander.
    Restart { version: String },
}

/// What `swl ls` shows of the lander's queue: a heading, a row per entry,
/// the train's rows, the bump when one is due, and why the lander did not
/// start when none runs; nothing for an empty queue.
pub(crate) fn ls_lines(config: &Config, colour: bool) -> Vec<String> {
    let Ok(paths) = paths::Paths::of(config) else {
        return Vec::new();
    };
    let q = match queue::read(&paths) {
        Ok(q) => q,
        Err(e) => return vec![format!("the lander's queue: {e:#}")],
    };
    if q.entries.is_empty() && q.bump.is_none() {
        return Vec::new();
    }
    let mut out = vec!["the lander's queue:".to_string()];
    out.extend(table_lines(&q.rows(log::now_secs(), None), None, colour));
    if q.bump.is_some() {
        out.push("  then swl bump (--bump)".to_string());
    }
    if let Some(failed) = start_failed::StartFailed::read(&paths)
        && !paths.lander_runs()
    {
        out.push(format!("  {}", failed.text()));
    }
    out
}

/// What tells one swl from another: its `--version` line and the path of
/// its executable, so that a rebuilt swl of the same change counts as
/// another too.
pub(crate) fn version() -> String {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_or_else(|_| "?".to_string(), |p| p.display().to_string());
    format!("{} at {exe}", crate::version::line())
}
