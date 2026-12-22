//! The current project, followed through niri-desk's `project {watch}`
//! request: one reply line now and one after every switch.

use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use niri_desk::protocol::{DaemonReply, DaemonRequest, write_line};
use niri_desk::state::daemon_socket_path;

/// How often to try reaching a niri-desk that is not there.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub struct Current {
    pub project: String,
    pub key: Option<u8>,
}

pub fn parse_reply(line: &str) -> Result<Current> {
    match serde_json::from_str::<DaemonReply>(line).context("parsing niri-desk's reply")? {
        DaemonReply { error: Some(e), .. } => bail!("niri-desk: {e}"),
        DaemonReply {
            project: Some(project),
            project_key,
            ..
        } => Ok(Current {
            project,
            key: project_key,
        }),
        _ => Err(anyhow!("niri-desk sent no project: {line}")),
    }
}

/// Reads a watch stream until it ends, passing each change of project to
/// `switched`. `last` is the project last passed, across reconnections, so
/// a niri-desk restart in the same project records nothing.
pub fn read_stream(
    reader: impl BufRead,
    last: &mut Option<String>,
    mut switched: impl FnMut(&Current),
) -> Result<()> {
    for line in reader.lines() {
        let current = parse_reply(&line?)?;
        if last.as_deref() != Some(current.project.as_str()) {
            switched(&current);
            *last = Some(current.project);
        }
    }
    Ok(())
}

fn connect() -> Result<BufReader<UnixStream>> {
    let path = daemon_socket_path();
    let mut stream =
        UnixStream::connect(&path).with_context(|| format!("connecting to {}", path.display()))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    write_line(&mut stream, &DaemonRequest::Project { watch: true })?;
    Ok(BufReader::new(stream))
}

/// Follows niri-desk for good, reconnecting whenever it goes away.
pub fn follow(mut switched: impl FnMut(&Current)) -> ! {
    let mut last = None;
    let mut reported = false;
    loop {
        match connect() {
            Ok(reader) => {
                log::info!("following niri-desk's project");
                reported = false;
                match read_stream(reader, &mut last, &mut switched) {
                    Ok(()) => log::info!("niri-desk went away"),
                    Err(e) => log::warn!("following niri-desk: {e:#}"),
                }
            }
            Err(e) if !reported => {
                log::warn!("no niri-desk ({e:#}); retrying every {RECONNECT_INTERVAL:?}");
                reported = true;
            }
            Err(_) => {}
        }
        std::thread::sleep(RECONNECT_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn switches(stream: &str, last: &mut Option<String>) -> (Vec<Current>, Result<()>) {
        let mut seen = Vec::new();
        let result = read_stream(stream.as_bytes(), last, |c| seen.push(c.clone()));
        (seen, result)
    }

    #[test]
    fn replies_name_the_project_and_its_key() {
        assert_eq!(
            parse_reply(r#"{"project":"swan-lake","project_key":2}"#).unwrap(),
            Current {
                project: "swan-lake".into(),
                key: Some(2)
            }
        );
        assert!(parse_reply(r#"{"error":"boom"}"#).is_err());
        assert!(parse_reply(r#"{"pinned":[]}"#).is_err());
        assert!(parse_reply("not json").is_err());
    }

    #[test]
    fn only_changes_are_reported() {
        let mut last = None;
        let stream = concat!(
            r#"{"project":"home","project_key":1}"#,
            "\n",
            r#"{"project":"home","project_key":1}"#,
            "\n",
            r#"{"project":"work","project_key":2}"#,
            "\n",
        );
        let (seen, result) = switches(stream, &mut last);
        assert!(result.is_ok());
        let names: Vec<_> = seen.iter().map(|c| c.project.as_str()).collect();
        assert_eq!(names, ["home", "work"]);
        assert_eq!(last.as_deref(), Some("work"));

        // A reconnection starts with the current project: no switch if it
        // is the same one.
        let (seen, _) = switches(
            concat!(r#"{"project":"work","project_key":2}"#, "\n"),
            &mut last,
        );
        assert!(seen.is_empty());
    }

    #[test]
    fn a_bad_line_ends_the_stream() {
        let mut last = None;
        let stream = concat!(
            r#"{"project":"home"}"#,
            "\n",
            "garbage\n",
            r#"{"project":"x"}"#
        );
        let (seen, result) = switches(stream, &mut last);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].key, None);
        assert!(result.is_err());
    }
}
