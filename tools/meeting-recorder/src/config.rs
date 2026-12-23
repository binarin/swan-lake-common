//! Settings shared by every invocation (hotkey, waybar, the capture unit),
//! from one JSON file so they need not be repeated on each command line.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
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
}
