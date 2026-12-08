use anyhow::Result;
use std::path::Path;
use std::sync::Arc;

use crate::claude::Claude;
use crate::claude_cli::ClaudeCli;
use crate::config::{Config, RewriterKind, SpeechKind};
use crate::elevenlabs::ElevenLabs;
use crate::local::Local;
use crate::services::{ReviewInput, ReviewResult, Rewriter, Transcriber, Voice};
use crate::transcript::Word;

pub struct Services {
    pub stt: Box<dyn Transcriber>,
    pub voice: Box<dyn Voice + Send + Sync>,
    pub rewriter: Box<dyn Rewriter + Send + Sync>,
}

pub fn transcriber(cfg: &Config, local: &Arc<Local>) -> Result<Box<dyn Transcriber>> {
    match cfg.speech {
        SpeechKind::Local => { local.check_installed()?; Ok(Box::new(local.clone())) }
        SpeechKind::ElevenLabs => Ok(Box::new(ElevenLabs::new(&cfg.elevenlabs_api_key)?)),
    }
}

/// `local` is shared across jobs so its models stay loaded between runs.
pub fn build(cfg: &Config, local: &Arc<Local>) -> Result<Services> {
    let (stt, voice): (Box<dyn Transcriber>, Box<dyn Voice + Send + Sync>) = match cfg.speech {
        SpeechKind::Local => {
            local.check_installed()?;
            (Box::new(local.clone()), Box::new(local.clone()))
        }
        SpeechKind::ElevenLabs => (
            Box::new(ElevenLabs::new(&cfg.elevenlabs_api_key)?),
            Box::new(ElevenLabs::new(&cfg.elevenlabs_api_key)?),
        ),
    };
    let rewriter: Box<dyn Rewriter + Send + Sync> = match cfg.rewriter {
        RewriterKind::ClaudeCli => Box::new(ClaudeCli::new()?),
        RewriterKind::AnthropicApi => Box::new(Claude::new(&cfg.anthropic_api_key, &cfg.claude_model)?),
    };
    Ok(Services { stt, voice, rewriter })
}

impl<T: Transcriber + ?Sized> Transcriber for Arc<T> {
    fn transcribe(&self, audio: &Path) -> Result<Vec<Word>> {
        (**self).transcribe(audio)
    }
}

impl<T: Voice + ?Sized> Voice for Arc<T> {
    fn warm(&self) -> Result<()> { (**self).warm() }
    fn cache_identity(&self) -> String { (**self).cache_identity() }
    fn concurrency(&self) -> usize {
        (**self).concurrency()
    }
    fn clone_voice(&self, name: &str, sample: &Path) -> Result<String> {
        (**self).clone_voice(name, sample)
    }
    fn speak(&self, voice_id: &str, text: &str, prev: Option<&str>, next: Option<&str>, out: &Path) -> Result<()> {
        (**self).speak(voice_id, text, prev, next, out)
    }
    fn delete_voice(&self, voice_id: &str) -> Result<()> {
        (**self).delete_voice(voice_id)
    }
    fn chunk_chars(&self) -> usize {
        (**self).chunk_chars()
    }
}

impl<T: Rewriter + ?Sized> Rewriter for Arc<T> {
    fn structured(&self, prompt: &str, schema: &serde_json::Value) -> Result<serde_json::Value> { (**self).structured(prompt, schema) }
    fn review(&self, items: &[ReviewInput]) -> Result<Vec<ReviewResult>> {
        (**self).review(items)
    }
    fn narrate(&self, transcript: &str, max_words: usize) -> Result<String> {
        (**self).narrate(transcript, max_words)
    }
    fn shorten(&self, original: &str, current: &str, max_words: usize) -> Result<String> {
        (**self).shorten(original, current, max_words)
    }
}
