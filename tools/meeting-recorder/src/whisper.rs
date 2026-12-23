//! The speech-to-text server: whisper.cpp's whisper-server behind
//! llama-swap, at the OpenAI path. `verbose_json` gives segments with their
//! times in seconds from the start of the uploaded file.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

const PATH: &str = "/v1/audio/transcriptions";
/// A chunk takes seconds on the GPU; this covers a model load or a queue.
const MAX_SECS: &str = "900";

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Deserialize)]
struct Response {
    segments: Vec<Segment>,
}

pub trait Whisper {
    /// Transcribes a WAV file in `language` (a code, or `auto`).
    fn transcribe(&self, wav: &Path, language: &str) -> Result<Vec<Segment>>;
}

/// The language parameter for a meeting's languages. whisper-server takes
/// one language, and without one it assumes English (translating anything
/// else), so several mean `auto`, detection per request.
pub fn language_param(languages: &[String]) -> &str {
    match languages {
        [one] => one,
        _ => "auto",
    }
}

pub fn parse(json: &str) -> Result<Vec<Segment>> {
    Ok(serde_json::from_str::<Response>(json)
        .with_context(|| format!("whisper answered: {}", head(json)))?
        .segments)
}

fn head(text: &str) -> &str {
    let text = text.trim();
    match text.char_indices().nth(300) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}

pub struct Curl {
    pub url: String,
    pub model: String,
}

impl Whisper for Curl {
    fn transcribe(&self, wav: &Path, language: &str) -> Result<Vec<Segment>> {
        let mut file = std::ffi::OsString::from("file=@");
        file.push(wav);
        file.push(";type=audio/wav");
        let url = format!("{}{PATH}", self.url.trim_end_matches('/'));
        let out = Command::new("curl")
            .args(["--silent", "--show-error", "--fail-with-body"])
            .args(["--max-time", MAX_SECS])
            .arg("--form")
            .arg(file)
            .arg("--form-string")
            .arg(format!("model={}", self.model))
            .args(["--form-string", "response_format=verbose_json"])
            .arg("--form-string")
            .arg(format!("language={language}"))
            .arg(&url)
            .output()
            .context("running curl")?;
        let body = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() {
            let why = format!("{} {body}", String::from_utf8_lossy(&out.stderr));
            bail!("whisper at {url}: {}", head(&why));
        }
        parse(&body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_language_is_passed_on_several_are_detected() {
        assert_eq!(language_param(&["en".into()]), "en");
        assert_eq!(language_param(&["ru".into(), "en".into()]), "auto");
        assert_eq!(language_param(&[]), "auto");
    }

    #[test]
    fn verbose_json_gives_the_segments() {
        // Trimmed from a whisper-server answer.
        let json = r#"{"task":"transcribe","language":"english","duration":11.4,
            "text":" Hello, this is a short synthetic test of the meeting trans\ncriber.\n",
            "segments":[
              {"id":0,"text":" Hello, this is a short synthetic test of the meeting trans",
               "start":0.0,"end":3.0500000000000003,"tokens":[2425,11],
               "words":[{"word":" Hello","start":0.05,"end":0.33,"t_dtw":-1,"probability":0.87}],
               "temperature":0.0,"avg_logprob":-0.04,"no_speech_prob":1.9e-10},
              {"id":1,"text":"criber.","start":3.0500000000000003,"end":3.54,"tokens":[1142],
               "temperature":0.0,"avg_logprob":-0.02,"no_speech_prob":0.0}]}"#;
        let segments = parse(json).unwrap();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[1].text, "criber.");
        assert_eq!(segments[0].end, 3.0500000000000003);
        assert!(parse(r#"{"text":"no segments"}"#).is_err());
    }
}
