use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::transcript::Sentence;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Status {
    Pending,
    Generated {
        /// The text that was actually spoken, so edits invalidate the audio.
        text: String,
        wav: PathBuf,
        tts_secs: f64,
        speed: f64,
    },
    KeptOriginal {
        reason: String,
    },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EditMode {
    /// Remove fillers and bad bits one sentence at a time; most sentences stay in the real voice.
    #[default]
    Light,
    /// Claude rewrites the whole transcript as one narration, spoken in the cloned voice.
    Full,
}

/// The fully regenerated version: one script for the whole recording and its spoken audio.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Narration {
    pub text: String,
    /// `Generated` carries the text that was spoken, so edits invalidate the audio.
    pub status: Status,
}

impl Narration {
    pub fn is_spoken(&self) -> bool {
        matches!(&self.status, Status::Generated { text, .. } if text == self.text.trim())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Mute {
    pub sentence: usize,
    pub word: usize,
    pub start: f64,
    pub end: f64,
    pub restored: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum SectionStatus {
    Pending,
    Generating,
    Ready { wav: PathBuf, peaks: Vec<f32>, speed: f64 },
    Failed { reason: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Section {
    pub id: usize,
    pub first_sentence: usize,
    pub last_sentence: usize,
    pub start: f64,
    pub end: f64,
    pub title: String,
    pub text: String,
    pub revision: u64,
    pub previous_text: Vec<String>,
    pub status: SectionStatus,
}

impl Section {
    pub fn ready(&self) -> bool { matches!(self.status, SectionStatus::Ready { .. }) }
    pub fn words(&self) -> usize { self.text.split_whitespace().count() }
    pub fn edit(&mut self, text: String) {
        if self.text == text { return; }
        self.previous_text.push(std::mem::replace(&mut self.text, text));
        if self.previous_text.len() > 20 { self.previous_text.remove(1); }
        self.revision += 1;
        self.status = SectionStatus::Pending;
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Item {
    pub sentence: Sentence,
    pub needs_fix: bool,
    pub reason: String,
    pub rewrite: String,
    pub approved: bool,
    pub status: Status,
}

impl Item {
    pub fn new(sentence: Sentence) -> Self {
        Self {
            sentence,
            needs_fix: false,
            reason: String::new(),
            rewrite: String::new(),
            approved: false,
            status: Status::Pending,
        }
    }

    /// What the listener will hear in this slot's neighbourhood.
    pub fn effective_text(&self) -> &str {
        if self.approved && !self.rewrite.trim().is_empty() {
            &self.rewrite
        } else {
            &self.sentence.text
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Project {
    /// Missing means the legacy cut/sentence-replacement workflow.
    #[serde(default)]
    pub workflow: u32,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub mutes: Vec<Mute>,
    #[serde(default)]
    pub source_peaks: Vec<f32>,
    /// Screen movement per `motion::FPS` sample, 0 (nothing changed) to 100. Empty if not measured yet.
    #[serde(default)]
    pub motion: Vec<u8>,
    #[serde(default)]
    pub sections: Vec<Section>,
    pub dir: PathBuf,
    pub items: Vec<Item>,
    pub voice_id: Option<String>,
    #[serde(default)]
    pub voice_provider: Option<String>,
    /// A voice from the library chosen for this project, instead of one cloned from the recording.
    #[serde(default)]
    pub saved_voice: Option<crate::voices::SavedVoice>,
    pub baseline_wps: f64,
    /// Cut filler words (um, uh...) from every sentence that is not re-spoken.
    #[serde(default = "yes")]
    pub remove_fillers: bool,
    #[serde(default)]
    pub mode: EditMode,
    #[serde(default)]
    pub narration: Option<Narration>,
}

fn yes() -> bool {
    true
}

impl Project {
    pub fn new(dir: &Path) -> Self {
        Self { workflow: 0, duration: 0.0, mutes: Vec::new(), source_peaks: Vec::new(), motion: Vec::new(), sections: Vec::new(), dir: dir.to_path_buf(), items: Vec::new(), voice_id: None, voice_provider: None, saved_voice: None, baseline_wps: 2.6, remove_fillers: true, mode: EditMode::Light, narration: None }
    }

    pub fn new_workflow(dir: &Path) -> Self { Self { workflow: 1, ..Self::new(dir) } }

    pub fn word_progress(&self) -> (usize, usize) {
        self.sections.iter().fold((0, 0), |(ready, total), s| (ready + if s.ready() { s.words() } else { 0 }, total + s.words()))
    }

    pub fn regenerated_ready(&self) -> bool {
        !self.sections.is_empty() && self.sections.iter().all(Section::ready)
    }

    pub fn completion_percent(&self) -> usize {
        let (ready,total) = self.word_progress();
        if self.regenerated_ready() { 100 } else { ready.saturating_mul(100).checked_div(total).unwrap_or(0).min(99) }
    }

    pub fn exportable(&self) -> bool {
        self.mode == EditMode::Light || self.regenerated_ready()
    }

    /// Whether the full rewrite has been computed, so switching modes needs no Claude call.
    pub fn has_full(&self) -> bool {
        self.narration.is_some() || !self.sections.is_empty()
    }

    /// Switches between the light fixes and the full rewrite. Returns false if there is no rewrite yet.
    pub fn toggle_mode(&mut self) -> bool {
        if !self.has_full() {
            return false;
        }
        self.mode = if self.mode == EditMode::Light { EditMode::Full } else { EditMode::Light };
        true
    }

    pub fn video(&self) -> PathBuf {
        self.dir.join("recording.mp4")
    }
    pub fn original_wav(&self) -> PathBuf {
        self.dir.join("original.wav")
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.dir.join("cache")
    }
    /// The clip the project's voice is cloned from.
    pub fn voice_reference(&self) -> PathBuf {
        self.cache_dir().join("section_voice_reference.wav")
    }

    /// Switch to a library voice, or with `None` back to cloning from the recording. Takes effect on the next voice generation.
    pub fn choose_voice(&mut self, voice: Option<(crate::voices::SavedVoice, &Path)>) -> Result<()> {
        if let Some((_, reference)) = &voice {
            std::fs::create_dir_all(self.cache_dir())?;
            std::fs::copy(reference, self.voice_reference()).context("copy the saved voice into the project")?;
        }
        self.saved_voice = voice.map(|(saved, _)| saved);
        self.voice_id = None;
        self.voice_provider = None;
        Ok(())
    }
    pub fn final_video(&self) -> PathBuf {
        self.dir.join(if self.workflow == 0 { "final.mp4" } else if self.mode == EditMode::Light { "initial.mp4" } else { "regenerated.mp4" })
    }
    fn json_path(&self) -> PathBuf {
        self.dir.join("project.json")
    }

    pub fn save(&self) -> Result<()> {
        let pending = self.dir.join("project.json.pending");
        let file = std::fs::File::create(&pending)?;
        serde_json::to_writer_pretty(&file, self)?;
        file.sync_all()?;
        std::fs::rename(pending, self.json_path()).context("save project")
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(dir.join("project.json")).context("read project.json")?;
        let mut project: Project = serde_json::from_str(&text)?;
        anyhow::ensure!(project.workflow <= 1, "this project requires a newer version of Lightdub");
        project.dir = dir.to_path_buf();
        if project.workflow > 0 && project.voice_provider.as_deref().is_some_and(|p| p.starts_with("chatterbox")) {
            let reference = project.voice_reference();
            project.voice_id = reference.exists().then(|| reference.to_string_lossy().into_owned());
        }
        for section in &mut project.sections {
            if matches!(section.status, SectionStatus::Generating) {
                section.status = SectionStatus::Pending;
            }
            if let SectionStatus::Ready { wav, .. } = &mut section.status {
                if let Some(name) = wav.file_name() { *wav = dir.join("cache").join(name); }
                if !wav.exists() { section.status = SectionStatus::Pending; }
            }
        }
        if !project.has_full() {
            project.mode = EditMode::Light;
        }
        Ok(project)
    }
}

pub fn fnv1a(parts: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for part in parts {
        for byte in part.bytes().chain(std::iter::once(0)) {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str) -> Item {
        Item::new(Sentence { id: 0, text: text.into(), start: 0.0, end: 1.0, word_count: 1, heuristic_flags: vec![], words: vec![] })
    }

    #[test]
    fn toggling_needs_a_full_rewrite_first() {
        let mut project = Project::new(Path::new("."));
        project.items = vec![item("a"), item("b")];
        assert!(!project.toggle_mode());
        assert_eq!(project.mode, EditMode::Light);

        project.narration = Some(Narration { text: "all of it".into(), status: Status::Pending });
        assert!(project.toggle_mode());
        assert_eq!(project.mode, EditMode::Full);
        assert!(project.items.iter().all(|i| i.rewrite.is_empty()), "the sentences are left alone");
        assert!(project.toggle_mode());
        assert_eq!(project.mode, EditMode::Light);
        assert!(project.has_full());
    }

    #[test]
    fn narration_audio_is_only_current_for_the_text_it_spoke() {
        let spoken = Status::Generated { text: "hello".into(), wav: PathBuf::from("a.wav"), tts_secs: 1.0, speed: 1.0 };
        let mut n = Narration { text: " hello ".into(), status: spoken };
        assert!(n.is_spoken());
        n.text = "hello there".into();
        assert!(!n.is_spoken());
        n.status = Status::Pending;
        assert!(!n.is_spoken());
    }

    #[test]
    fn projects_saved_before_modes_existed_still_load() {
        let json = r#"{"dir":".","items":[{"sentence":{"id":0,"text":"hi","start":0.0,"end":1.0,"word_count":1,"heuristic_flags":[]},"needs_fix":false,"reason":"","rewrite":"","approved":false,"status":"Pending"}],"voice_id":null,"baseline_wps":2.6}"#;
        let project: Project = serde_json::from_str(json).unwrap();
        assert_eq!(project.mode, EditMode::Light);
        assert!(project.narration.is_none());
    }
}
