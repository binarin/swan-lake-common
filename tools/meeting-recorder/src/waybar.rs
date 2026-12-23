//! The waybar custom module: hidden when there is nothing to show, else the
//! recording in progress, or the latest recording waiting for the
//! transcriber, with its keep flag.

use chrono::{DateTime, FixedOffset};
use serde_json::{Value, json};

use crate::queue::{Meta, State};

const KEEP: &str = "💾";
// U+FE0F asks for the emoji glyph: without it the wastebasket falls back to
// a narrower text glyph and the module changes width on every click.
const DISCARD: &str = "\u{1F5D1}\u{FE0F}";

fn project(meta: &Meta) -> &str {
    meta.project.as_deref().unwrap_or("no project")
}

fn elapsed(from: DateTime<FixedOffset>, now: DateTime<FixedOffset>) -> String {
    let secs = (now - from).num_seconds().max(0);
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn keep_line(meta: &Meta) -> String {
    match (meta.keep, &meta.kept) {
        (true, Some(_)) => "Audio: kept, encrypted".into(),
        (true, None) => "Audio: to be kept, encrypted".into(),
        (false, _) => "Audio: deleted once transcribed".into(),
    }
}

pub fn render(metas: &[Meta], now: DateTime<FixedOffset>) -> Value {
    let icon = |m: &Meta| if m.keep { KEEP } else { DISCARD };
    let keep_class = |m: &Meta| if m.keep { "keep" } else { "discard" };
    let pending: Vec<&Meta> = metas.iter().filter(|m| m.is_pending()).collect();
    if let Some(active) = metas.iter().rfind(|m| m.state == State::Recording) {
        let mut tooltip = vec![
            format!(
                "Recording {} since {}",
                project(active),
                active.started_at.format("%H:%M")
            ),
            keep_line(active),
        ];
        if let Some(mic) = &active.mic {
            let aec = if mic.echo_cancel {
                ", echo-cancelled"
            } else {
                ""
            };
            tooltip.push(format!("Mic: {}{aec}", mic.node));
        }
        if !pending.is_empty() {
            tooltip.push(format!("{} more waiting for transcription", pending.len()));
        }
        tooltip.push("Click: keep or discard the audio".into());
        return json!({
            "text": format!("⏺ {} {} {}", project(active), elapsed(active.started_at, now), icon(active)),
            "tooltip": tooltip.join("\n"),
            "class": ["recording", keep_class(active)],
        });
    }
    let Some(latest) = pending.last() else {
        return json!({ "text": "", "tooltip": "", "class": [] });
    };
    let more = match pending.len() {
        1 => String::new(),
        n => format!(" +{}", n - 1),
    };
    let tooltip = [
        format!(
            "{} recording{} waiting for transcription",
            pending.len(),
            if pending.len() == 1 { "" } else { "s" }
        ),
        format!(
            "Latest: {}, {}",
            project(latest),
            latest.started_at.format("%H:%M")
        ),
        keep_line(latest),
        "Click: keep or discard the latest one's audio".into(),
    ];
    json!({
        "text": format!("⏳ {}{more} {}", project(latest), icon(latest)),
        "tooltip": tooltip.join("\n"),
        "class": ["queued", keep_class(latest)],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::tests::at;
    use crate::queue::{AUDIO_FILE, FORMAT_VERSION, Source};

    fn meta(id: &str, start: &str, state: State, keep: bool) -> Meta {
        Meta {
            version: FORMAT_VERSION,
            id: id.into(),
            project: Some("work".into()),
            started_at: at(start),
            ended_at: None,
            state,
            keep,
            audio: AUDIO_FILE.into(),
            sample_rate: 48000,
            channels: vec!["me".into(), "them".into()],
            mic: None,
            monitor: None,
            kept: None,
        }
    }

    #[test]
    fn nothing_to_show_hides_the_module() {
        assert_eq!(render(&[], at("2026-12-22T14:00:00Z"))["text"], "");
    }

    #[test]
    fn a_recording_shows_project_time_and_flag() {
        let mut m = meta("a", "2026-12-22T14:00:00Z", State::Recording, true);
        m.mic = Some(Source {
            node: "aec".into(),
            echo_cancel: true,
        });
        let out = render(&[m.clone()], at("2026-12-22T14:05:09Z"));
        assert_eq!(out["text"], "⏺ work 05:09 💾");
        assert_eq!(out["class"], json!(["recording", "keep"]));
        assert!(out["tooltip"].as_str().unwrap().contains("echo-cancelled"));

        m.keep = false;
        m.project = None;
        let out = render(&[m], at("2026-12-22T15:00:01Z"));
        assert_eq!(out["text"], format!("⏺ no project 1:00:01 {DISCARD}"));
        assert_eq!(out["class"], json!(["recording", "discard"]));
    }

    #[test]
    fn waiting_recordings_show_the_latest() {
        let metas = [
            meta("a", "2026-12-22T09:00:00Z", State::Queued, false),
            meta("b", "2026-12-22T10:00:00Z", State::Processing, true),
        ];
        let out = render(&metas, at("2026-12-22T14:00:00Z"));
        assert_eq!(out["text"], "⏳ work +1 💾");
        assert_eq!(out["class"], json!(["queued", "keep"]));
    }
}
