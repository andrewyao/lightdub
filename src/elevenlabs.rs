use anyhow::{Context, Result, bail};
use reqwest::blocking::{Client, multipart};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

use crate::services::{Transcriber, Voice};
use crate::transcript::Word;

const BASE: &str = "https://api.elevenlabs.io/v1";
const TTS_MODEL: &str = "eleven_multilingual_v2";

pub struct ElevenLabs {
    key: String,
    http: Client,
}

impl ElevenLabs {
    pub fn new(key: &str) -> Result<Self> {
        let http = Client::builder().timeout(Duration::from_secs(600)).build()?;
        Ok(Self { key: key.trim().to_string(), http })
    }
}

fn check(resp: reqwest::blocking::Response, what: &str) -> Result<reqwest::blocking::Response> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status();
    let body = resp.text().unwrap_or_default();
    bail!("ElevenLabs {what} failed ({status}): {}", body.chars().take(400).collect::<String>());
}

pub fn parse_scribe(json: &Value) -> Result<Vec<Word>> {
    let words = json.get("words").and_then(Value::as_array).context("transcript response has no `words`")?;
    Ok(words
        .iter()
        .filter(|w| w.get("type").and_then(Value::as_str) == Some("word"))
        .filter_map(|w| {
            Some(Word {
                text: w.get("text")?.as_str()?.to_string(),
                start: w.get("start")?.as_f64()?,
                end: w.get("end")?.as_f64()?,
                anchor: None,
            })
        })
        .collect())
}

impl Transcriber for ElevenLabs {
    fn transcribe(&self, audio: &Path) -> Result<Vec<Word>> {
        let form = multipart::Form::new()
            .text("model_id", "scribe_v1")
            .text("timestamps_granularity", "word")
            .text("tag_audio_events", "false")
            .text("diarize", "false")
            .file("file", audio)?;
        let resp = self
            .http
            .post(format!("{BASE}/speech-to-text"))
            .header("xi-api-key", &self.key)
            .multipart(form)
            .send()
            .context("speech-to-text request")?;
        let json: Value = check(resp, "transcription")?.json()?;
        parse_scribe(&json)
    }
}

impl Voice for ElevenLabs {
    fn cache_identity(&self) -> String { format!("elevenlabs-{TTS_MODEL}-stability0.5-similarity0.85") }
    fn concurrency(&self) -> usize {
        // Keep the default conservative; shared accounts can opt down to one.
        std::env::var("LIGHTDUB_TTS_CONCURRENCY").ok()
            .and_then(|s| s.parse::<usize>().ok()).unwrap_or(2).clamp(1, 4)
    }
    fn clone_voice(&self, name: &str, sample: &Path) -> Result<String> {
        // Uploads are size-limited; a wav sample would be far too large.
        let mp3 = sample.with_extension("mp3");
        crate::media::wav_to_mp3(sample, &mp3)?;
        let form = multipart::Form::new()
            .text("name", name.to_string())
            .text("remove_background_noise", "false")
            .file("files", &mp3)?;
        let resp = self
            .http
            .post(format!("{BASE}/voices/add"))
            .header("xi-api-key", &self.key)
            .multipart(form)
            .send()
            .context("voice clone request")?;
        let json: Value = check(resp, "voice clone (instant cloning needs a paid plan)")?.json()?;
        json.get("voice_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .context("voice clone response had no voice_id")
    }

    fn speak(&self, voice_id: &str, text: &str, prev: Option<&str>, next: Option<&str>, out: &Path) -> Result<()> {
        let mut body = json!({
            "text": text,
            "model_id": TTS_MODEL,
            "voice_settings": {
                "stability": 0.5,
                "similarity_boost": 0.85,
                "style": 0.0,
                "use_speaker_boost": true
            }
        });
        if let Some(p) = prev {
            body["previous_text"] = json!(p);
        }
        if let Some(n) = next {
            body["next_text"] = json!(n);
        }
        let resp = self
            .http
            .post(format!("{BASE}/text-to-speech/{voice_id}?output_format=mp3_44100_128"))
            .header("xi-api-key", &self.key)
            .json(&body)
            .send()
            .context("text-to-speech request")?;
        let bytes = check(resp, "text-to-speech")?.bytes()?;
        std::fs::write(out, &bytes)?;
        Ok(())
    }

    fn chunk_chars(&self) -> usize {
        1200
    }

    fn delete_voice(&self, voice_id: &str) -> Result<()> {
        let resp = self
            .http
            .delete(format!("{BASE}/voices/{voice_id}"))
            .header("xi-api-key", &self.key)
            .send()?;
        check(resp, "voice delete")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_words_and_skips_spacing_and_events() {
        let json = json!({
            "language_code": "en",
            "words": [
                {"text": "Hello", "start": 0.1, "end": 0.5, "type": "word"},
                {"text": " ", "start": 0.5, "end": 0.6, "type": "spacing"},
                {"text": "(laughs)", "start": 0.6, "end": 1.0, "type": "audio_event"},
                {"text": "world.", "start": 1.0, "end": 1.4, "type": "word"}
            ]
        });
        let words = parse_scribe(&json).unwrap();
        assert_eq!(words.len(), 2);
        assert_eq!(words[1], Word { text: "world.".into(), start: 1.0, end: 1.4, anchor: None });
    }

    #[test]
    fn missing_words_is_an_error() {
        assert!(parse_scribe(&json!({"text": "hi"})).is_err());
    }
}
