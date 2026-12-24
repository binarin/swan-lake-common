//! Settings shared by every invocation (hotkey, waybar, the capture unit),
//! from one JSON file so they need not be repeated on each command line.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::TimeDelta;
use serde::Deserialize;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EchoCancel {
    /// Unless the default output is a headset or headphones.
    #[default]
    Auto,
    On,
    Off,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The keep flag of a new recording.
    pub keep: bool,
    /// age recipients of kept audio; public keys only.
    pub recipients: Vec<String>,
    pub echo_cancel: EchoCancel,
    pub sample_rate: u32,
    /// The encrypted store; `$XDG_DATA_HOME/meeting-recorder` when unset.
    pub store_dir: Option<PathBuf>,
    /// Name of the systemd user template unit that captures, without `@`.
    pub unit: String,
    pub transcriber: Transcriber,
}

/// Settings of the `transcribe` daemon.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Transcriber {
    /// Base URL of an OpenAI-compatible server; the request goes to
    /// `/v1/audio/transcriptions` below it.
    pub url: String,
    pub model: String,
    /// The meeting languages of a project not in `project_languages`.
    pub languages: Vec<String>,
    pub project_languages: BTreeMap<String, Vec<String>>,
    /// The transcript queue; `$XDG_DATA_HOME/meeting-transcripts` when unset.
    pub transcript_dir: Option<PathBuf>,
    /// Audio is sent in pieces of about this length, cut at a quiet spot.
    pub chunk_secs: u32,
    /// A stopped recording is left alone this long, so that its keep flag
    /// can still be changed before it is transcribed and its audio deleted.
    pub grace_secs: u32,
}

impl Default for Transcriber {
    fn default() -> Self {
        Self {
            url: "https://llm-runner.lynx-lizard.ts.net".into(),
            model: "whisper-large-v3-turbo".into(),
            languages: vec!["en".into()],
            project_languages: BTreeMap::new(),
            transcript_dir: None,
            chunk_secs: 600,
            grace_secs: 300,
        }
    }
}

impl Transcriber {
    pub fn languages_of(&self, project: Option<&str>) -> &[String] {
        project
            .and_then(|p| self.project_languages.get(p))
            .unwrap_or(&self.languages)
    }

    pub fn grace(&self) -> TimeDelta {
        TimeDelta::seconds(self.grace_secs.into())
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            keep: true,
            recipients: Vec::new(),
            echo_cancel: EchoCancel::Auto,
            sample_rate: 48000,
            store_dir: None,
            unit: "meeting-recorder".into(),
            transcriber: Transcriber::default(),
        }
    }
}

impl Config {
    pub fn default_path() -> Option<PathBuf> {
        let base = match std::env::var_os("XDG_CONFIG_HOME") {
            Some(d) if !d.is_empty() => PathBuf::from(d),
            _ => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
        };
        Some(base.join("meeting-recorder/config.json"))
    }

    /// An explicit path must exist; a missing default file means defaults.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        let path = match (explicit, Self::default_path()) {
            (Some(p), _) => p.to_path_buf(),
            (None, Some(p)) if p.exists() => p,
            (None, _) => return Ok(Self::default()),
        };
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_files_take_defaults() {
        let config: Config =
            serde_json::from_str(r#"{"keep": false, "echo_cancel": "on"}"#).unwrap();
        assert_eq!(
            config,
            Config {
                keep: false,
                echo_cancel: EchoCancel::On,
                ..Config::default()
            }
        );
        assert!(Config::default().keep);
        assert!(serde_json::from_str::<Config>(r#"{"kepe": false}"#).is_err());
    }

    #[test]
    fn languages_come_from_the_project_else_the_default() {
        let config: Config = serde_json::from_str(
            r#"{"transcriber": {"project_languages": {"work": ["ru", "en"]}}}"#,
        )
        .unwrap();
        let t = &config.transcriber;
        assert_eq!(t.languages_of(Some("work")), ["ru", "en"]);
        assert_eq!(t.languages_of(Some("home")), ["en"]);
        assert_eq!(t.languages_of(None), ["en"]);
        assert_eq!(t.chunk_secs, 600);
        assert_eq!(t.grace(), TimeDelta::minutes(5));
    }
}
