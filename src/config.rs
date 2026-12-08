use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_CLAUDE_MODEL: &str = "claude-sonnet-5";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RewriterKind {
    /// Headless `claude -p` using the user's Claude Code login.
    #[default]
    ClaudeCli,
    AnthropicApi,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpeechKind {
    /// Local Whisper (transcription) + Chatterbox (voice cloning).
    #[default]
    Local,
    ElevenLabs,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    #[serde(default)]
    pub rewriter: RewriterKind,
    #[serde(default)]
    pub speech: SpeechKind,
    #[serde(default)]
    pub elevenlabs_api_key: String,
    #[serde(default)]
    pub anthropic_api_key: String,
    #[serde(default)]
    pub claude_model: String,
    /// Clean background noise out of the audio when a recording is analysed.
    #[serde(default = "yes")]
    pub denoise: bool,
}

fn yes() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            rewriter: RewriterKind::default(),
            speech: SpeechKind::default(),
            elevenlabs_api_key: String::new(),
            anthropic_api_key: String::new(),
            claude_model: String::new(),
            denoise: true,
        }
    }
}

pub fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("lightdub")
        .join("config.json")
}

impl Config {
    /// Environment variables win over the saved file.
    pub fn load() -> Self {
        let mut cfg: Config = std::fs::read_to_string(config_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if let Ok(k) = std::env::var("ELEVENLABS_API_KEY") {
            cfg.elevenlabs_api_key = k;
        }
        if let Ok(k) = std::env::var("ANTHROPIC_API_KEY") {
            cfg.anthropic_api_key = k;
        }
        if cfg.claude_model.is_empty() {
            cfg.claude_model = DEFAULT_CLAUDE_MODEL.to_string();
        }
        cfg
    }

    pub fn save(&self) -> Result<()> {
        let path = config_path();
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, serde_json::to_string_pretty(self)?).context("write config")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    /// What is missing for the selected providers (empty = good to go).
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.rewriter == RewriterKind::AnthropicApi && self.anthropic_api_key.trim().is_empty() {
            problems.push("Anthropic API key is missing".to_string());
        }
        if self.speech == SpeechKind::ElevenLabs && self.elevenlabs_api_key.trim().is_empty() {
            problems.push("ElevenLabs API key is missing".to_string());
        }
        problems
    }

    pub fn ready(&self) -> bool {
        self.problems().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_free_and_keyless() {
        let cfg = Config::default();
        assert_eq!(cfg.rewriter, RewriterKind::ClaudeCli);
        assert_eq!(cfg.speech, SpeechKind::Local);
        assert!(cfg.ready());
    }

    #[test]
    fn paid_providers_need_keys() {
        let mut cfg = Config { rewriter: RewriterKind::AnthropicApi, speech: SpeechKind::ElevenLabs, ..Config::default() };
        assert_eq!(cfg.problems().len(), 2);
        cfg.anthropic_api_key = "a".into();
        cfg.elevenlabs_api_key = "b".into();
        assert!(cfg.ready());
    }

    #[test]
    fn old_config_files_without_provider_fields_still_load() {
        let cfg: Config = serde_json::from_str(r#"{"elevenlabs_api_key":"k"}"#).unwrap();
        assert_eq!(cfg.speech, SpeechKind::Local);
        assert_eq!(cfg.elevenlabs_api_key, "k");
        assert!(cfg.denoise, "noise reduction is on unless turned off");
    }
}
