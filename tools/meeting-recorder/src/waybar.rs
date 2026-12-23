//! The waybar custom module: hidden when there is nothing to show, else the
//! recording in progress, or the latest stopped one still in the queue, with
//! its keep flag.

use chrono::{DateTime, FixedOffset, TimeDelta};
use serde_json::{Value, json};

use crate::queue::{Meta, State};

const KEEP: &str = "💾";
// U+FE0F asks for the emoji glyph of the symbols below: their default text
// glyph is narrower, and the module would change width with the state.
const DISCARD: &str = "\u{1F5D1}\u{FE0F}";
const RECORDING: &str = "\u{23FA}\u{FE0F}";
const GRACE: &str = "\u{23F8}\u{FE0F}";
const PROCESSING: &str = "\u{270D}\u{FE0F}";

fn project(meta: &Meta) -> &str {
    meta.project.as_deref().unwrap_or("no project")
}

fn clock(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn elapsed(from: DateTime<FixedOffset>, now: DateTime<FixedOffset>) -> String {
    clock((now - from).num_seconds().max(0))
}

/// Rounded up, so that it reaches 00:00 when the wait is over.
fn remaining(until: DateTime<FixedOffset>, now: DateTime<FixedOffset>) -> String {
    let millis = (until - now).num_milliseconds().max(0);
    clock((millis + 999) / 1000)
}

fn keep_line(meta: &Meta) -> String {
    match (meta.keep, &meta.kept) {
        (true, Some(_)) => "Audio: kept, encrypted".into(),
        (true, None) => "Audio: to be kept, encrypted".into(),
        (false, _) => "Audio: deleted once transcribed".into(),
    }
}

/// Where a stopped recording is.
struct Stage {
    mark: &'static str,
    /// The countdown of the grace period.
    left: Option<String>,
    class: &'static str,
    line: String,
}

fn stage(meta: &Meta, now: DateTime<FixedOffset>, grace: TimeDelta) -> Stage {
    let at = meta.started_at.format("%H:%M");
    let project = project(meta);
    match meta.state {
        State::Queued => match meta.transcribe_after(grace).filter(|t| now < *t) {
            Some(until) => {
                let left = remaining(until, now);
                Stage {
                    mark: GRACE,
                    line: format!("Stopped: {project}, {at}; transcription starts in {left}"),
                    left: Some(left),
                    class: "grace",
                }
            }
            None => Stage {
                mark: "⏳",
                left: None,
                class: "queued",
                line: format!("Waiting for transcription: {project}, {at}"),
            },
        },
        State::Processing => Stage {
            mark: PROCESSING,
            left: None,
            class: "processing",
            line: format!("Being transcribed: {project}, {at}"),
        },
        State::Transcribed => Stage {
            mark: "🔒",
            left: None,
            class: "transcribed",
            line: format!("Transcribed, storing the audio: {project}, {at}"),
        },
        State::Recording => unreachable!("not a stopped recording"),
    }
}

pub fn render(metas: &[Meta], now: DateTime<FixedOffset>, grace: TimeDelta) -> Value {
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
            tooltip.push(format!("{} more stopped, not done yet", pending.len()));
        }
        tooltip.push("Click: keep or discard the audio".into());
        return json!({
            "text": format!("{RECORDING} {} {} {}", project(active), elapsed(active.started_at, now), icon(active)),
            "tooltip": tooltip.join("\n"),
            "class": ["recording", keep_class(active)],
        });
    }
    let Some(latest) = pending.last() else {
        return json!({ "text": "", "tooltip": "", "class": [] });
    };
    let stage = stage(latest, now, grace);
    let left = stage.left.map(|l| format!(" {l}")).unwrap_or_default();
    let more = match pending.len() {
        1 => String::new(),
        n => format!(" +{}", n - 1),
    };
    let mut tooltip = vec![stage.line, keep_line(latest)];
    if pending.len() > 1 {
        tooltip.push(format!("{} older ones not done yet", pending.len() - 1));
    }
    tooltip.push("Click: keep or discard the latest one's audio".into());
    json!({
        "text": format!(
            "{} {}{more}{left} {}",
            stage.mark,
            project(latest),
            icon(latest)
        ),
        "tooltip": tooltip.join("\n"),
        "class": [stage.class, keep_class(latest)],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::tests::at;
    use crate::queue::{AUDIO_FILE, FORMAT_VERSION, Source};

    const GRACE_PERIOD: TimeDelta = TimeDelta::minutes(5);

    fn meta(id: &str, start: &str, state: State, keep: bool) -> Meta {
        Meta {
            version: FORMAT_VERSION,
            id: id.into(),
            project: Some("work".into()),
            started_at: at(start),
            ended_at: (state != State::Recording).then(|| at(start) + TimeDelta::hours(1)),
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
        assert_eq!(
            render(&[], at("2026-12-22T14:00:00Z"), GRACE_PERIOD)["text"],
            ""
        );
    }

    #[test]
    fn a_recording_shows_project_time_and_flag() {
        let mut m = meta("a", "2026-12-22T14:00:00Z", State::Recording, true);
        m.mic = Some(Source {
            node: "aec".into(),
            echo_cancel: true,
        });
        let out = render(&[m.clone()], at("2026-12-22T14:05:09Z"), GRACE_PERIOD);
        assert_eq!(out["text"], "\u{23FA}\u{FE0F} work 05:09 💾");
        assert_eq!(out["class"], json!(["recording", "keep"]));
        assert!(out["tooltip"].as_str().unwrap().contains("echo-cancelled"));

        m.keep = false;
        m.project = None;
        let out = render(&[m], at("2026-12-22T15:00:01Z"), GRACE_PERIOD);
        assert_eq!(
            out["text"],
            format!("\u{23FA}\u{FE0F} no project 1:00:01 {DISCARD}")
        );
        assert_eq!(out["class"], json!(["recording", "discard"]));
    }

    #[test]
    fn waiting_recordings_show_the_latest() {
        let metas = [
            meta("a", "2026-12-22T09:00:00Z", State::Queued, false),
            meta("b", "2026-12-22T10:00:00Z", State::Queued, true),
        ];
        let out = render(&metas, at("2026-12-22T14:00:00Z"), GRACE_PERIOD);
        assert_eq!(out["text"], "⏳ work +1 💾");
        assert_eq!(out["class"], json!(["queued", "keep"]));
    }

    #[test]
    fn a_just_stopped_recording_counts_down_the_grace_period() {
        // Ended at 11:00.
        let m = meta("a", "2026-12-22T10:00:00Z", State::Queued, false);
        let out = render(
            std::slice::from_ref(&m),
            at("2026-12-22T11:00:00Z"),
            GRACE_PERIOD,
        );
        assert_eq!(
            out["text"],
            format!("\u{23F8}\u{FE0F} work 05:00 {DISCARD}")
        );
        assert_eq!(out["class"], json!(["grace", "discard"]));
        let tooltip = out["tooltip"].as_str().unwrap();
        assert!(tooltip.contains("starts in 05:00"), "{tooltip}");
        assert!(tooltip.contains("Click: keep"), "{tooltip}");

        let out = render(
            std::slice::from_ref(&m),
            at("2026-12-22T11:04:59.2Z"),
            GRACE_PERIOD,
        );
        assert_eq!(
            out["text"],
            format!("\u{23F8}\u{FE0F} work 00:01 {DISCARD}")
        );
        let out = render(&[m], at("2026-12-22T11:05:00Z"), GRACE_PERIOD);
        assert_eq!(out["class"], json!(["queued", "discard"]));
    }

    #[test]
    fn processing_and_transcribed_have_their_own_states() {
        let now = at("2026-12-22T14:00:00Z");
        let m = meta("a", "2026-12-22T10:00:00Z", State::Processing, false);
        let out = render(&[m], now, GRACE_PERIOD);
        assert_eq!(out["text"], format!("\u{270D}\u{FE0F} work {DISCARD}"));
        assert_eq!(out["class"], json!(["processing", "discard"]));

        let m = meta("a", "2026-12-22T10:00:00Z", State::Transcribed, true);
        let out = render(&[m], now, GRACE_PERIOD);
        assert_eq!(out["text"], "🔒 work 💾");
        assert_eq!(out["class"], json!(["transcribed", "keep"]));
        let tooltip = out["tooltip"].as_str().unwrap();
        assert!(tooltip.starts_with("Transcribed"), "{tooltip}");
        assert!(!tooltip.contains("Waiting"), "{tooltip}");
    }
}
