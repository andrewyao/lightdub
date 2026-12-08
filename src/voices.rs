//! Voices kept between projects. A voice is its reference clip, plus a provider voice id where the provider issues one.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct SavedVoice {
    pub name: String,
    /// Remote voice ids keyed by `Voice::cache_identity`. Local Chatterbox needs none; the clip is the voice.
    #[serde(default)]
    pub ids: BTreeMap<String, String>,
}

pub struct Library {
    root: PathBuf,
}

pub fn is_local(provider: &str) -> bool {
    provider.starts_with("chatterbox")
}

/// The directory name for a voice, so a user-typed name can never leave the library.
fn slug(name: &str) -> String {
    let slug: String = name
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    slug.split('-').filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-")
}

impl Library {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn default_location() -> Self {
        Self::at(dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("lightdub").join("voices"))
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.root.join(slug(name))
    }

    pub fn reference(&self, name: &str) -> PathBuf {
        self.dir(name).join("reference.wav")
    }

    pub fn get(&self, name: &str) -> Option<SavedVoice> {
        let json = std::fs::read_to_string(self.dir(name).join("voice.json")).ok()?;
        serde_json::from_str(&json).ok().filter(|_| self.reference(name).exists())
    }

    pub fn list(&self) -> Vec<SavedVoice> {
        let mut voices: Vec<SavedVoice> = std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| self.get(&entry.file_name().to_string_lossy()))
            .collect();
        voices.sort_by_key(|v| v.name.to_lowercase());
        voices
    }

    /// Saving under an existing name replaces that voice. Ids from an older clip are dropped, as they describe a different voice.
    pub fn save(&self, name: &str, reference: &Path, provider: &str, remote_id: Option<&str>) -> Result<SavedVoice> {
        let name = name.trim();
        if slug(name).is_empty() {
            bail!("give the voice a name using letters or numbers");
        }
        let target = self.reference(name);
        let new_clip = std::fs::read(reference).with_context(|| format!("read {}", reference.display()))?;
        let mut voice = self.get(name).filter(|_| std::fs::read(&target).is_ok_and(|old| old == new_clip)).unwrap_or_default();
        voice.name = name.to_string();
        if let Some(id) = remote_id.filter(|_| !is_local(provider)) {
            voice.ids.insert(provider.to_string(), id.to_string());
        }
        std::fs::create_dir_all(self.dir(name))?;
        std::fs::write(&target, new_clip)?;
        std::fs::write(self.dir(name).join("voice.json"), serde_json::to_string_pretty(&voice)?)?;
        Ok(voice)
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        let dir = self.dir(name);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).with_context(|| format!("delete {}", dir.display()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(dir: &Path, bytes: &[u8]) -> PathBuf {
        let path = dir.join("clip.wav");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn a_saved_voice_comes_back_with_its_clip_and_remote_id() {
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::at(tmp.path().join("voices"));
        let saved = library.save("Narrator", &clip(tmp.path(), b"audio"), "elevenlabs-v3", Some("abc")).unwrap();
        assert_eq!(library.get("Narrator"), Some(saved));
        assert_eq!(library.get("Narrator").unwrap().ids["elevenlabs-v3"], "abc");
        assert_eq!(std::fs::read(library.reference("Narrator")).unwrap(), b"audio");
        assert_eq!(library.list().len(), 1);
    }

    #[test]
    fn local_voices_keep_no_id_because_the_clip_is_the_voice() {
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::at(tmp.path().join("voices"));
        let saved = library.save("Me", &clip(tmp.path(), b"audio"), "chatterbox-v1", Some("/some/project/path.wav")).unwrap();
        assert!(saved.ids.is_empty());
    }

    #[test]
    fn saving_the_same_clip_again_keeps_other_providers_ids_but_a_new_clip_drops_them() {
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::at(tmp.path().join("voices"));
        library.save("Me", &clip(tmp.path(), b"one"), "elevenlabs-v3", Some("abc")).unwrap();
        let same = library.save("Me", &clip(tmp.path(), b"one"), "chatterbox-v1", None).unwrap();
        assert_eq!(same.ids.len(), 1, "same clip, the ElevenLabs voice is still valid");
        let changed = library.save("Me", &clip(tmp.path(), b"two"), "chatterbox-v1", None).unwrap();
        assert!(changed.ids.is_empty(), "a different clip is a different voice");
    }

    #[test]
    fn names_cannot_escape_the_library() {
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::at(tmp.path().join("voices"));
        let c = clip(tmp.path(), b"audio");
        assert!(library.save("../../etc", &c, "chatterbox-v1", None).is_ok());
        assert!(library.reference("../../etc").starts_with(tmp.path().join("voices")));
        assert!(library.save("  /// ", &c, "chatterbox-v1", None).is_err(), "nothing left of the name");
    }

    #[test]
    fn deleted_voices_are_gone_and_missing_ones_are_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::at(tmp.path().join("voices"));
        library.save("Me", &clip(tmp.path(), b"audio"), "chatterbox-v1", None).unwrap();
        library.delete("Me").unwrap();
        assert!(library.list().is_empty());
        library.delete("Me").unwrap();
    }
}
