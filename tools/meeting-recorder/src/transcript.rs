//! Transcripts and their queue on disk (README.md, "Transcripts"): a
//! directory per recording with `transcript.json` for programs and
//! `transcript.txt` for reading.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

use crate::audio::Levels;
use crate::whisper;

pub const FORMAT_VERSION: u32 = 1;
pub const JSON_FILE: &str = "transcript.json";
pub const TEXT_FILE: &str = "transcript.txt";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Speaker {
    Me,
    Them,
}

impl Speaker {
    /// Whoever's channel is louder over the segment; the remote side on a
    /// tie. With echo cancellation off, the remote side is in the mic too,
    /// but quieter than in the sink's monitor.
    pub fn by_level(me_db: f64, them_db: f64) -> Self {
        if me_db > them_db {
            Self::Me
        } else {
            Self::Them
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Me => "me",
            Self::Them => "them",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub me: f64,
    pub them: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    /// Seconds from the start of the recording.
    pub start: f64,
    pub end: f64,
    pub speaker: Speaker,
    /// Each channel's RMS level over the segment, dBFS.
    pub level_db: Level,
    /// As whisper gave it: a leading space starts a word, so the texts
    /// joined as they are give the running text.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    pub version: u32,
    pub id: String,
    pub project: Option<String>,
    pub started_at: DateTime<FixedOffset>,
    pub ended_at: Option<DateTime<FixedOffset>>,
    pub languages: Vec<String>,
    pub model: String,
    pub transcribed_at: DateTime<FixedOffset>,
    pub segments: Vec<Segment>,
}

fn round(x: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (x * f).round() / f
}

/// Labels whisper's segments of a chunk starting `offset` seconds into
/// the recording; empty ones are dropped.
pub fn label(segments: &[whisper::Segment], offset: f64, levels: &Levels) -> Vec<Segment> {
    segments
        .iter()
        .filter(|s| !s.text.trim().is_empty())
        .map(|s| {
            let (start, end) = (offset + s.start, offset + s.end);
            let (me, them) = levels.db(start, end);
            Segment {
                start: round(start, 3),
                end: round(end, 3),
                speaker: Speaker::by_level(me, them),
                level_db: Level {
                    me: round(me, 1),
                    them: round(them, 1),
                },
                text: s.text.clone(),
            }
        })
        .collect()
}

fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// The readable form: a header, then a line per turn, consecutive segments
/// of one speaker joined.
pub fn render_text(t: &Transcript) -> String {
    let mut out = format!(
        "Meeting {}, project {}\n{}",
        t.id,
        t.project.as_deref().unwrap_or("none"),
        t.started_at.format("%Y-%m-%d %H:%M")
    );
    if let Some(end) = t.ended_at {
        let _ = write!(out, " to {}", end.format("%H:%M"));
    }
    out.push_str("\n\n");
    let mut turn: Option<(Speaker, f64, String)> = None;
    let flush = |out: &mut String, turn: Option<(Speaker, f64, String)>| {
        if let Some((speaker, start, text)) = turn {
            let _ = writeln!(
                out,
                "[{}] {}: {}",
                clock(start),
                speaker.name(),
                text.trim()
            );
        }
    };
    for s in &t.segments {
        match &mut turn {
            Some((speaker, _, text)) if *speaker == s.speaker => text.push_str(&s.text),
            _ => {
                flush(&mut out, turn.take());
                turn = Some((s.speaker, s.start, s.text.clone()));
            }
        }
    }
    flush(&mut out, turn);
    out
}

/// The transcript queue.
#[derive(Debug, Clone)]
pub struct Output {
    pub dir: PathBuf,
}

impl Output {
    pub fn default_dir() -> Result<PathBuf> {
        let data = match std::env::var_os("XDG_DATA_HOME") {
            Some(d) if !d.is_empty() => PathBuf::from(d),
            _ => PathBuf::from(
                std::env::var_os("HOME").context("neither XDG_DATA_HOME nor HOME is set")?,
            )
            .join(".local/share"),
        };
        Ok(data.join("meeting-transcripts"))
    }

    /// Writes a transcript's directory, named by its id (`-2`, `-3`... if
    /// taken), complete by rename; returns it.
    pub fn write(&self, t: &Transcript) -> Result<PathBuf> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .with_context(|| format!("creating {}", self.dir.display()))?;
        let tmp = self.dir.join(format!(".{}.tmp", t.id));
        let _ = fs::remove_dir_all(&tmp);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        let mut json = serde_json::to_string_pretty(t)?;
        json.push('\n');
        write_file(&tmp.join(JSON_FILE), &json)?;
        write_file(&tmp.join(TEXT_FILE), &render_text(t))?;
        let dest = (1..)
            .map(|n| match n {
                1 => self.dir.join(&t.id),
                n => self.dir.join(format!("{}-{n}", t.id)),
            })
            .find(|p| !p.exists())
            .expect("an unused name");
        fs::rename(&tmp, &dest).with_context(|| format!("renaming to {}", dest.display()))?;
        Ok(dest)
    }
}

fn write_file(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Chunker;
    use crate::audio::tests::stereo;
    use crate::queue::tests::{TempDir, at};

    fn ws(start: f64, end: f64, text: &str) -> whisper::Segment {
        whisper::Segment {
            start,
            end,
            text: text.into(),
        }
    }

    fn transcript(segments: Vec<Segment>) -> Transcript {
        Transcript {
            version: FORMAT_VERSION,
            id: "20261222-140512".into(),
            project: Some("work".into()),
            started_at: at("2026-12-22T14:05:12+01:00"),
            ended_at: Some(at("2026-12-22T14:52:40+01:00")),
            languages: vec!["en".into()],
            model: "whisper-large-v3-turbo".into(),
            transcribed_at: at("2026-12-22T14:53:30+01:00"),
            segments,
        }
    }

    #[test]
    fn segments_go_to_the_louder_channel() {
        let mut c = Chunker::new(600);
        // 0-2 s me, 2-4 s them with my mic catching their echo, 4-6 s
        // silence.
        c.push(&stereo(2.0, 8000, 0));
        c.push(&stereo(2.0, 500, 6000));
        c.push(&stereo(2.0, 0, 0));
        let (_, levels) = c.finish();
        // A second chunk starting at 3 s.
        let labelled = label(
            &[
                ws(0.0, 1.9, " Hi."),
                ws(1.0, 1.0, "  "),
                ws(2.1, 3.9, " Yes"),
            ],
            0.0,
            &levels,
        );
        let tail = label(&[ws(-1.0, 0.5, " no,"), ws(1.5, 2.5, " bye")], 3.0, &levels);
        let speakers: Vec<Speaker> = labelled.iter().chain(&tail).map(|s| s.speaker).collect();
        assert_eq!(
            speakers,
            [Speaker::Me, Speaker::Them, Speaker::Them, Speaker::Them]
        );
        assert_eq!(tail[0].start, 2.0);
        assert_eq!(tail[1].end, 5.5);
        assert_eq!(labelled[0].level_db.them, crate::audio::FLOOR_DB);
        assert_eq!(Speaker::by_level(-50.0, -50.0), Speaker::Them);
    }

    #[test]
    fn the_text_form_joins_turns() {
        let seg = |start, speaker, text: &str| Segment {
            start,
            end: start + 1.0,
            speaker,
            level_db: Level {
                me: -20.0,
                them: -60.0,
            },
            text: text.into(),
        };
        let t = transcript(vec![
            seg(0.4, Speaker::Me, " Hello, the trans"),
            seg(3.05, Speaker::Me, "criber."),
            seg(6.9, Speaker::Them, " Answer."),
            seg(3725.0, Speaker::Me, " Bye."),
        ]);
        assert_eq!(
            render_text(&t),
            "Meeting 20261222-140512, project work\n\
             2026-12-22 14:05 to 14:52\n\
             \n\
             [0:00:00] me: Hello, the transcriber.\n\
             [0:00:06] them: Answer.\n\
             [1:02:05] me: Bye.\n"
        );
    }

    #[test]
    fn json_is_the_documented_format() {
        let t = transcript(vec![Segment {
            start: 0.0,
            end: 3.05,
            speaker: Speaker::Me,
            level_db: Level {
                me: -23.4,
                them: -120.0,
            },
            text: " Hello.".into(),
        }]);
        assert_eq!(
            serde_json::to_value(&t).unwrap(),
            serde_json::json!({
                "version": 1,
                "id": "20261222-140512",
                "project": "work",
                "started_at": "2026-12-22T14:05:12+01:00",
                "ended_at": "2026-12-22T14:52:40+01:00",
                "languages": ["en"],
                "model": "whisper-large-v3-turbo",
                "transcribed_at": "2026-12-22T14:53:30+01:00",
                "segments": [{
                    "start": 0.0,
                    "end": 3.05,
                    "speaker": "me",
                    "level_db": {"me": -23.4, "them": -120.0},
                    "text": " Hello.",
                }],
            })
        );
    }

    #[test]
    fn output_writes_a_directory_per_transcript() {
        let tmp = TempDir::new();
        let out = Output {
            dir: tmp.0.join("transcripts"),
        };
        let t = transcript(vec![]);
        let first = out.write(&t).unwrap();
        assert_eq!(first, out.dir.join("20261222-140512"));
        let back: Transcript =
            serde_json::from_str(&fs::read_to_string(first.join(JSON_FILE)).unwrap()).unwrap();
        assert_eq!(back, t);
        assert!(first.join(TEXT_FILE).exists());
        assert_eq!(out.write(&t).unwrap(), out.dir.join("20261222-140512-2"));
        let names: Vec<_> = fs::read_dir(&out.dir).unwrap().collect();
        assert_eq!(names.len(), 2, "no temporary left behind");
    }
}
