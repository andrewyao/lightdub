use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::transcript::Word;

#[derive(Serialize, Clone, Debug)]
pub struct ReviewInput {
    pub id: usize,
    pub text: String,
    pub duration_secs: f64,
    pub max_words: usize,
    pub heuristic_flags: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ReviewResult {
    pub id: usize,
    pub needs_fix: bool,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub rewrite: String,
}

pub trait Transcriber {
    fn transcribe(&self, audio: &Path) -> Result<Vec<Word>>;
}

pub trait Voice {
    fn warm(&self) -> Result<()> { Ok(()) }
    fn cache_identity(&self) -> String { std::any::type_name::<Self>().to_string() }
    /// Maximum in-flight synthesis requests. Local accelerators stay serialized.
    fn concurrency(&self) -> usize {
        1
    }
    fn clone_voice(&self, name: &str, sample: &Path) -> Result<String>;
    /// Writes mp3 audio for `text` to `out`.
    fn speak(&self, voice_id: &str, text: &str, prev: Option<&str>, next: Option<&str>, out: &Path) -> Result<()>;
    fn delete_voice(&self, voice_id: &str) -> Result<()>;
    /// How much text to speak in one request. A whole narration is spoken in pieces this size,
    /// each covering several sentences. Playback currently waits for final duration fitting.
    fn chunk_chars(&self) -> usize {
        400
    }
}

pub trait Rewriter {
    fn structured(&self, _prompt: &str, _schema: &serde_json::Value) -> Result<serde_json::Value> {
        anyhow::bail!("this rewriter does not support sectioned narration")
    }
    fn review(&self, items: &[ReviewInput]) -> Result<Vec<ReviewResult>>;
    /// Rewrites the whole transcript as one cohesive narration of at most `max_words` words.
    fn narrate(&self, transcript: &str, max_words: usize) -> Result<String>;
    /// Shortens a sentence, or a whole narration, to at most `max_words` words.
    fn shorten(&self, original: &str, current: &str, max_words: usize) -> Result<String>;
}
