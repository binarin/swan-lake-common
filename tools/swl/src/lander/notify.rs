//! Desktop notifications, through `notify-send`, on a thread of their own
//! so that the lander does not wait for them. One that is missing or fails
//! is a warning in the log, nothing else.

use std::process::{Command, Stdio};

use super::log::Log;

/// Notifies `summary` and `body`; a warning in `log` when that fails.
pub(crate) fn notify(log: &Log, summary: &str, body: &str) {
    let (log, summary, body) = (log.clone(), summary.to_string(), body.to_string());
    std::thread::spawn(move || {
        let ran = Command::new("notify-send")
            .args(["--app-name=swl", &summary, &body])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output();
        let warning = match ran {
            Ok(out) if out.status.success() => return,
            Ok(out) => format!(
                "notify-send failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            Err(e) => format!("notify-send did not run: {e}"),
        };
        log.line(
            None,
            &format!("warning: {warning}; not notified: {summary}: {body}"),
        );
    });
}
