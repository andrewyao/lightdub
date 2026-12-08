use anyhow::{Context, Result, bail};
use std::path::PathBuf;

use crate::edl::{self, EditKind, Segments};
use crate::fit::{self, Fit, MAX_SHORTEN_RETRIES};
use crate::media::{self, read_wav, secs_to_samples, write_wav};
use crate::project::{EditMode, Item, Narration, Project, Status, fnv1a};
use crate::render::{self, Replacement};
use crate::services::{ReviewInput, Rewriter, Transcriber, Voice};
use crate::speech::SpeechMap;
use crate::transcript::{Sentence, Word, baseline_wps, content_deletions, diff_tokens, split_sentences, word_budget};

pub type Progress<'a> = &'a dyn Fn(&str);

const SAMPLE_TARGET_SECS: f64 = 150.0;
const SAMPLE_MIN_SECS: f64 = 30.0;

/// The fast path: no rewrite service and no voice cloning required.
pub fn analyze_initial(project: &mut Project, words: Option<Vec<Word>>, stt: &dyn Transcriber, denoise: bool, progress: Progress) -> Result<()> {
    extract(project, denoise, progress)?;
    let words = match words { Some(words) => words, None => { progress("Transcribing"); stt.transcribe(&project.original_wav())? } };
    if words.is_empty() { bail!("no speech found in the recording"); }
    let sentences = split_sentences(&words);
    project.baseline_wps = baseline_wps(&sentences);
    project.items = sentences.into_iter().map(Item::new).collect();
    project.duration = crate::player::probe(&project.video())?.duration;
    progress("Finding filler sounds");
    let speech = SpeechMap::from_wav(&project.original_wav())?;
    project.mutes = edl::filler_mutes(&project.items, &speech, project.duration);
    project.source_peaks = media::wav_peaks(&project.original_wav(), 4000)?;
    progress("Measuring screen movement");
    project.motion = crate::motion::analyze(&project.video())?;
    project.mode = EditMode::Light;
    project.save()
}

/// Steps 2-5: extract audio, transcribe, split into sentences, ask Claude which need fixing.
pub fn analyze(project: &mut Project, stt: &dyn Transcriber, voice: &(dyn Voice + Sync), rewriter: &dyn Rewriter, denoise: bool, progress: Progress) -> Result<()> {
    extract(project, denoise, progress)?;
    progress("Transcribing");
    let words = stt.transcribe(&project.original_wav())?;
    review_words(project, words, voice, rewriter, progress)
}

/// Like `analyze`, for a recording that was already transcribed while it was being made.
/// `words` must be timed against the video.
pub fn analyze_transcribed(project: &mut Project, words: Vec<Word>, voice: &(dyn Voice + Sync), rewriter: &dyn Rewriter, denoise: bool, progress: Progress) -> Result<()> {
    extract(project, denoise, progress)?;
    review_words(project, words, voice, rewriter, progress)
}

fn extract(project: &Project, denoise: bool, progress: Progress) -> Result<()> {
    progress(if denoise { "Cleaning up the audio" } else { "Extracting audio" });
    let filter = denoise.then(|| media::noise_filter(media::noise_model().as_deref()));
    media::extract_audio(&project.video(), &project.original_wav(), filter.as_deref())
}

/// Clones the voice from the sentences with no filler, stutter or fragment, while Claude reviews
/// the transcript. A failed clone is not an error here: `generate` retries it and reports why.
fn review_words(project: &mut Project, words: Vec<Word>, voice: &(dyn Voice + Sync), rewriter: &dyn Rewriter, progress: Progress) -> Result<()> {
    if words.is_empty() {
        bail!("no speech found in the recording");
    }
    let sentences = split_sentences(&words);
    project.baseline_wps = baseline_wps(&sentences);

    let inputs: Vec<ReviewInput> = sentences.iter().map(|s| review_input(s, project.baseline_wps)).collect();
    let cloning = project.voice_id.is_none();
    progress(if cloning { "Finding sentences to fix and cloning your voice" } else { "Finding sentences to fix" });
    std::fs::create_dir_all(project.cache_dir())?;
    let (wav, cache) = (project.original_wav(), project.cache_dir());
    let (results, voice_id) = std::thread::scope(|scope| {
        let clone = cloning.then(|| {
            scope.spawn(|| -> Result<String> {
                let clean = sentences.iter().filter(|s| s.heuristic_flags.is_empty());
                let sample = build_voice_sample(&wav, &cache, clean)?;
                voice.clone_voice("lightdub", &sample)
            })
        });
        let results = rewriter.review(&inputs);
        (results, clone.and_then(|c| c.join().ok()?.ok()))
    });
    let results = results?;
    project.voice_id = project.voice_id.take().or(voice_id);

    project.items = sentences
        .into_iter()
        .map(|sentence| {
            let verdict = results.iter().find(|r| r.id == sentence.id);
            let rewrite = verdict.map(|r| r.rewrite.trim().to_string()).unwrap_or_default();
            let needs_fix = verdict.is_some_and(|r| r.needs_fix) && !rewrite.is_empty();
            let mut reason = verdict.map(|r| r.reason.clone()).unwrap_or_default();

            // Removing fillers, stutters and fragments is safe to apply unseen. Anything that drops
            // real words is only suggested, so a heavy-handed rewrite never changes what was said.
            let words = sentence.display_words();
            let dropped = if needs_fix { content_deletions(&words, &diff_tokens(&words, &rewrite)) } else { 0 };
            if dropped > 0 {
                reason = format!("{reason} (needs your OK: drops {dropped} real word{})", if dropped == 1 { "" } else { "s" }).trim().to_string();
            }
            Item { reason, approved: needs_fix && dropped == 0, needs_fix, rewrite, ..Item::new(sentence) }
        })
        .collect();
    project.mode = EditMode::Light;
    project.save()
}

fn review_input(sentence: &Sentence, baseline_wps: f64) -> ReviewInput {
    ReviewInput {
        id: sentence.id,
        text: sentence.text.clone(),
        duration_secs: (sentence.duration() * 100.0).round() / 100.0,
        max_words: word_budget(sentence.duration(), baseline_wps),
        heuristic_flags: sentence.heuristic_flags.clone(),
    }
}

/// The recording's sentences as one text, for Claude to rewrite as a whole.
fn full_transcript(project: &Project) -> String {
    project.items.iter().map(|i| i.sentence.text.trim()).collect::<Vec<_>>().join(" ")
}

/// Full-rewrite mode: Claude rewrites the whole transcript as one cohesive narration that is then
/// spoken by the cloned voice over the untouched video. It aims for the video's length, so it
/// needs no sentence-by-sentence match with the recording.
pub fn rewrite_full(project: &mut Project, rewriter: &dyn Rewriter, progress: Progress) -> Result<()> {
    if project.has_full() {
        return Ok(());
    }
    progress("Rewriting the transcript");
    let duration = crate::player::probe(&project.video())?.duration;
    let text = rewriter.narrate(&full_transcript(project), word_budget(duration, project.baseline_wps))?;
    if text.trim().is_empty() {
        bail!("Claude returned an empty narration");
    }
    project.narration = Some(Narration { text: text.trim().to_string(), status: Status::Pending });
    project.mode = EditMode::Full;
    project.save()
}

/// Clean speech only: concatenates sentences nobody flagged so the clone doesn't learn the ums.
fn build_voice_sample<'a>(original_wav: &std::path::Path, cache: &std::path::Path, clean: impl Iterator<Item = &'a Sentence>) -> Result<PathBuf> {
    let (audio, rate) = read_wav(original_wav)?;
    let mut sample: Vec<f32> = Vec::new();
    let gap = vec![0.0f32; (rate as f64 * 0.2) as usize];
    for sentence in clean.filter(|s| s.word_count >= 4) {
        if sample.len() as f64 / rate as f64 >= SAMPLE_TARGET_SECS {
            break;
        }
        let start = secs_to_samples(sentence.start, rate).min(audio.len());
        let end = secs_to_samples(sentence.end, rate).min(audio.len());
        sample.extend_from_slice(&audio[start..end]);
        sample.extend_from_slice(&gap);
    }
    if (sample.len() as f64 / rate as f64) < SAMPLE_MIN_SECS {
        let n = audio.len().min((SAMPLE_TARGET_SECS * rate as f64) as usize);
        sample = audio[..n].to_vec();
    }
    let wav = cache.join("voice_sample.wav");
    write_wav(&wav, &sample, rate)?;
    Ok(wav)
}

/// Decode `audio` to wav, trim dead air at both ends, and return its duration in seconds.
fn prepare_tts_wav(audio: &std::path::Path, wav: &std::path::Path) -> Result<f64> {
    media::decode_to_wav(audio, wav, 1.0)?;
    let (samples, rate) = read_wav(wav)?;
    let trimmed = render::trim_silence(&samples, rate);
    let secs = trimmed.len() as f64 / rate as f64;
    if secs < 0.2 {
        bail!("text-to-speech produced no audible speech");
    }
    write_wav(wav, trimmed, rate)?;
    Ok(secs)
}

/// Fit spoken audio (already trimmed, in `raw`) to its slot, speeding it up a little if needed.
/// None if it is too long even then.
fn fit_to_slot(cache: &std::path::Path, key: &str, raw: &std::path::Path, text: &str, tts_secs: f64, slot: f64) -> Result<Option<Status>> {
    let Fit::Fits { speed } = fit::plan(tts_secs, slot) else { return Ok(None) };
    let wav = if speed > 1.0 {
        let fast = cache.join(format!("{key}_x{speed:.3}.wav"));
        media::decode_to_wav(raw, &fast, speed)?;
        fast
    } else {
        raw.to_path_buf()
    };
    Ok(Some(Status::Generated { text: text.to_string(), wav, tts_secs, speed }))
}

/// Speak one item, shortening the rewrite if needed. Returns the final status.
fn generate_item(
    project: &mut Project,
    index: usize,
    voice_id: &str,
    voice: &dyn Voice,
    rewriter: &dyn Rewriter,
) -> Result<Status> {
    let cache = project.cache_dir();
    let slot = project.items[index].sentence.duration();
    let prev = index.checked_sub(1).map(|i| project.items[i].effective_text().to_string());
    let next = project.items.get(index + 1).map(|i| i.effective_text().to_string());

    for attempt in 0..=MAX_SHORTEN_RETRIES {
        let text = project.items[index].rewrite.trim().to_string();
        let key = format!("{:016x}", fnv1a(&[voice_id, &text]));
        let audio = cache.join(format!("{key}.audio"));
        if !audio.exists() {
            voice.speak(voice_id, &text, prev.as_deref(), next.as_deref(), &audio)?;
        }
        let raw = cache.join(format!("{key}.wav"));
        let tts_secs = prepare_tts_wav(&audio, &raw)?;

        if let Some(status) = fit_to_slot(&cache, &key, &raw, &text, tts_secs, slot)? {
            return Ok(status);
        }
        if attempt == MAX_SHORTEN_RETRIES {
            return Ok(Status::KeptOriginal { reason: format!("replacement ({tts_secs:.1}s) would not fit the {slot:.1}s slot") });
        }
        let words = text.split_whitespace().count();
        let max_words = ((words as f64 * slot / tts_secs * 0.95).floor() as usize).max(1);
        let original = project.items[index].sentence.text.clone();
        project.items[index].rewrite = rewriter.shorten(&original, &text, max_words)?;
    }
    unreachable!("loop returns on every final attempt")
}

/// Sentences whose rewrite must be spoken and has not been yet (or has changed since).
fn needs_voice(project: &Project) -> Vec<usize> {
    (0..project.items.len())
        .filter(|&i| {
            let item = &project.items[i];
            edl::edit_kind(item) == EditKind::Respeak
                && !matches!(&item.status, Status::Generated { text, .. } if text == item.rewrite.trim())
        })
        .collect()
}

/// The cloned voice's id, cloning it from the recording the first time.
fn ensure_voice(project: &mut Project, voice: &dyn Voice, progress: Progress) -> Result<String> {
    if let Some(id) = &project.voice_id {
        return Ok(id.clone());
    }
    progress("Cloning your voice");
    std::fs::create_dir_all(project.cache_dir())?;
    let clean = project.items.iter().filter(|i| !i.needs_fix).map(|i| &i.sentence);
    let sample = build_voice_sample(&project.original_wav(), &project.cache_dir(), clean)?;
    let id = voice.clone_voice("lightdub", &sample).context("cloning voice")?;
    project.voice_id = Some(id.clone());
    Ok(id)
}

/// Steps 7-8: clone the voice (once), speak every approved rewrite, fit it to its slot.
pub fn generate(project: &mut Project, voice: &dyn Voice, rewriter: &dyn Rewriter, progress: Progress) -> Result<()> {
    std::fs::create_dir_all(project.cache_dir())?;

    let todo = needs_voice(project);
    // Deletion-only edits are cut from the recording and keep the real voice: nothing to speak.
    if todo.is_empty() {
        return Ok(());
    }

    let had_voice = project.voice_id.is_some();
    let voice_id = ensure_voice(project, voice, progress)?;
    if !had_voice {
        project.save()?;
    }

    for (n, &i) in todo.iter().enumerate() {
        progress(&format!("Speaking sentence {} of {}", n + 1, todo.len()));
        project.items[i].status = match generate_item(project, i, &voice_id, voice, rewriter) {
            Ok(status) => status,
            Err(e) => Status::KeptOriginal { reason: format!("{e:#}") },
        };
        project.save()?;
    }
    Ok(())
}

/// A change made while generating, so a screen showing the project can follow along.
#[derive(Debug, Clone)]
pub enum Update {
    Voice(String),
    /// `from` is the narration text when generation began; the update is dropped if it was edited since.
    Narration { from: String, text: String, status: Status },
}

impl Update {
    /// Applies the update to `project`. False if it no longer applies.
    pub fn apply(self, project: &mut Project) -> bool {
        match self {
            Update::Voice(id) => {
                project.voice_id = Some(id);
                true
            }
            Update::Narration { from, text, status } => match &mut project.narration {
                Some(narration) if narration.text == from => {
                    narration.text = text;
                    narration.status = status;
                    true
                }
                _ => false,
            },
        }
    }
}

/// The sentences of a narration, each ending at . ! ? or an ellipsis.
fn narration_sentences(text: &str) -> Vec<String> {
    let mut sentences: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
        if word.ends_with(['.', '!', '?', '\u{2026}']) {
            sentences.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        sentences.push(current);
    }
    sentences
}

/// Splits a narration into pieces of at most `limit` characters, breaking only between sentences
/// (a single longer sentence is kept whole).
pub fn split_for_voice(text: &str, limit: usize) -> Vec<String> {
    let mut chunks: Vec<String> = Vec::new();
    for sentence in narration_sentences(text) {
        match chunks.last_mut() {
            Some(last) if last.len() + 1 + sentence.len() <= limit => {
                last.push(' ');
                last.push_str(&sentence);
            }
            _ => chunks.push(sentence),
        }
    }
    chunks
}

/// Nominal pause between spoken sentences when measuring how long the narration is. The real pauses
/// are set later, once the video's length is known.
const PIECE_GAP_SECS: f64 = 0.3;
/// A silence shorter than this inside a spoken piece is not taken for the end of a sentence.
const MIN_SENTENCE_PAUSE_SECS: f64 = 0.12;

/// Cuts one spoken piece into its `sentences` at the longest pauses, dropping the silence there.
fn split_at_pauses(samples: &[f32], rate: u32, sentences: usize) -> Vec<Vec<f32>> {
    if sentences <= 1 {
        return vec![samples.to_vec()];
    }
    let mut gaps: Vec<(f64, f64)> = SpeechMap::new(samples, rate).gaps().into_iter().filter(|(a, b)| b - a >= MIN_SENTENCE_PAUSE_SECS).collect();
    gaps.sort_by(|x, y| (y.1 - y.0).total_cmp(&(x.1 - x.0)));
    gaps.truncate(sentences - 1);
    gaps.sort_by(|x, y| x.0.total_cmp(&y.0));
    let at = |t: f64| secs_to_samples(t, rate).min(samples.len());
    let mut parts = Vec::new();
    let mut from = 0;
    for (a, b) in gaps {
        // Keep a sliver of the pause on each side so quiet word edges are not clipped.
        let keep = (b - a).min(0.03) / 2.0;
        parts.push(samples[from..at(a + keep)].to_vec());
        from = at(b - keep);
    }
    parts.push(samples[from..].to_vec());
    parts
}

/// The spoken narration: every sentence joined with nominal pauses, and where each one sits (in seconds).
struct Narrated {
    wav: PathBuf,
    key: String,
    secs: f64,
    spans: Vec<(f64, f64)>,
}

/// Speaks the whole narration, a few sentences per request with the neighbouring text as context so it
/// flows as one reading, and cuts the result back into sentences.
fn speak_narration(project: &Project, text: &str, voice_id: &str, voice: &(dyn Voice + Sync), progress: Progress) -> Result<Narrated> {
    let cache = project.cache_dir();
    let key = format!("{:016x}", fnv1a(&[voice_id, text]));
    let pieces = split_for_voice(text, voice.chunk_chars());
    let mut joined: Vec<f32> = Vec::new();
    let mut spans: Vec<(f64, f64)> = Vec::new();
    let mut joined_rate = 0;
    // Keep only a bounded lookahead in flight, and consume in script order even when
    // requests finish out of order. Refill before decoding so local TTS can overlap ffmpeg.
    let synthesize = |n: usize| -> Result<PathBuf> {
        let piece = &pieces[n];
        let prev = n.checked_sub(1).map(|p| pieces[p].as_str());
        let next = pieces.get(n + 1).map(String::as_str);
        // Include context and position: repeated sentences must not race on one cache file.
        let piece_key = format!("{:016x}", fnv1a(&["narration-v2", voice_id, &n.to_string(), piece, prev.unwrap_or(""), next.unwrap_or("")]));
        let audio = cache.join(format!("{piece_key}.audio"));
        if !audio.exists() {
            let pending = cache.join(format!("{piece_key}.pending"));
            voice.speak(voice_id, piece, prev, next, &pending)?;
            std::fs::rename(&pending, &audio)?;
        }
        Ok(audio)
    };
    std::thread::scope(|scope| -> Result<()> {
        let width = voice.concurrency().clamp(1, 4).min(pieces.len());
        let mut pending = std::collections::VecDeque::new();
        for n in 0..width {
            let synthesize = &synthesize;
            pending.push_back(scope.spawn(move || synthesize(n)));
        }
        for (n, piece) in pieces.iter().enumerate() {
            progress(&format!("Speaking part {} of {}", n + 1, pieces.len()));
            let audio = pending.pop_front().expect("one request per piece").join()
                .map_err(|_| anyhow::anyhow!("voice synthesis worker panicked"))??;
            if n + width < pieces.len() {
                let synthesize = &synthesize;
                pending.push_back(scope.spawn(move || synthesize(n + width)));
            }
            let raw = audio.with_extension("wav");
            prepare_tts_wav(&audio, &raw)?;
            let (samples, rate) = read_wav(&raw)?;
            for part in split_at_pauses(&samples, rate, narration_sentences(piece).len()) {
                if !joined.is_empty() {
                    joined.extend(std::iter::repeat_n(0.0f32, (rate as f64 * PIECE_GAP_SECS) as usize));
                }
                let start = joined.len();
                joined.extend_from_slice(&part);
                spans.push((start as f64 / rate as f64, joined.len() as f64 / rate as f64));
            }
            joined_rate = rate;
        }
        Ok(())
    })?;
    let wav = cache.join(format!("{key}_full.wav"));
    write_wav(&wav, &joined, joined_rate)?;
    Ok(Narrated { wav, key, secs: joined.len() as f64 / joined_rate as f64, spans })
}

/// Lays the `parts` of `samples` (spans in seconds) back to back over `slot` seconds, sharing the time
/// the speech leaves over equally between the sentences, so the result is exactly the video's length.
fn weave(samples: &[f32], rate: u32, parts: &[(f64, f64)], slot: f64) -> Vec<f32> {
    let at = |t: f64| secs_to_samples(t, rate).min(samples.len());
    let pieces: Vec<&[f32]> = parts.iter().map(|(a, b)| &samples[at(*a)..at(*b).max(at(*a))]).collect();
    let spoken: usize = pieces.iter().map(|p| p.len()).sum();
    let between = pieces.len().saturating_sub(1);
    let gap = secs_to_samples(slot, rate).saturating_sub(spoken).checked_div(between).unwrap_or(0);
    let mut out = Vec::with_capacity(secs_to_samples(slot, rate));
    for (n, piece) in pieces.iter().enumerate() {
        if n > 0 {
            out.extend(std::iter::repeat_n(0.0f32, gap));
        }
        out.extend_from_slice(piece);
    }
    out
}

/// Full-rewrite mode: speak the narration, speeding it up a little or having Claude shorten it until
/// it fits the video's length. Reports the result through `on_update`; nothing is saved here, so
/// whoever owns the project does that.
pub fn generate_full(project: &mut Project, voice: &(dyn Voice + Sync), rewriter: &dyn Rewriter, progress: Progress, on_update: &dyn Fn(Update)) -> Result<()> {
    let Some(narration) = &project.narration else { return Ok(()) };
    if narration.is_spoken() {
        return Ok(());
    }
    if narration.text.trim().is_empty() {
        bail!("the narration is empty");
    }
    let from = narration.text.clone();
    std::fs::create_dir_all(project.cache_dir())?;

    let had_voice = project.voice_id.is_some();
    let voice_id = ensure_voice(project, voice, progress)?;
    if !had_voice {
        on_update(Update::Voice(voice_id.clone()));
    }

    let slot = crate::player::probe(&project.video())?.duration;
    let said = full_transcript(project);
    for attempt in 0..=MAX_SHORTEN_RETRIES {
        let text = project.narration.as_ref().map(|n| n.text.trim().to_string()).unwrap_or_default();
        let narrated = speak_narration(project, &text, &voice_id, voice, progress)?;
        let (key, tts_secs) = (narrated.key.as_str(), narrated.secs);
        let fitted = fit_to_slot(&project.cache_dir(), key, &narrated.wav, &text, tts_secs, slot)?;
        let status = match fitted {
            Some(Status::Generated { text, wav, tts_secs, speed }) => {
                let (samples, rate) = read_wav(&wav)?;
                let spans: Vec<(f64, f64)> = narrated.spans.iter().map(|(a, b)| (a / speed, b / speed)).collect();
                let woven = project.cache_dir().join(format!("{key}_woven.wav"));
                write_wav(&woven, &weave(&samples, rate, &spans, slot), rate)?;
                Status::Generated { text, wav: woven, tts_secs, speed }
            }
            Some(status) => status,
            None if attempt == MAX_SHORTEN_RETRIES => Status::KeptOriginal { reason: format!("narration ({tts_secs:.1}s) would not fit the video's {slot:.1}s") },
            None => {
                let max_words = ((text.split_whitespace().count() as f64 * slot / tts_secs * 0.95).floor() as usize).max(1);
                progress("Shortening the narration to fit");
                if let Some(narration) = &mut project.narration {
                    narration.text = rewriter.shorten(&said, &text, max_words)?;
                }
                continue;
            }
        };
        let Some(narration) = &mut project.narration else { return Ok(()) };
        narration.status = status.clone();
        on_update(Update::Narration { from, text: narration.text.clone(), status });
        return Ok(());
    }
    unreachable!("loop returns on every final attempt")
}

/// The original audio with every approved, generated sentence swapped in. Used for both
/// the in-app "with fixes" preview and the final export.
pub fn build_dubbed(project: &Project, original: &[f32], rate: u32, speech: &SpeechMap) -> Result<Vec<f32>> {
    if project.mode == EditMode::Full {
        return narration_audio(project, original, rate);
    }
    let mut replacements = Vec::new();
    let slots = edl::slots(&project.items, Some(speech));

    for (item, slot) in project.items.iter().zip(&slots).filter(|(i, _)| edl::edit_kind(i) == EditKind::Respeak) {
        let start = secs_to_samples(slot.0, rate);
        let (mut samples, r) = match &item.status {
            Status::Generated { wav, .. } => read_wav(wav)?,
            _ => continue,
        };
        if r != rate {
            bail!("sample rate mismatch ({r} vs {rate})");
        }
        let len = secs_to_samples(slot.1, rate).saturating_sub(start);
        let end = (start + len).min(original.len());
        if start < end {
            render::match_gain(&mut samples, render::rms(&original[start..end]));
        }
        replacements.push(Replacement { start, len, samples });
    }

    Ok(render::splice(original, &replacements, rate))
}

/// The fully regenerated audio: the spoken narration, which already spans the whole video. Until it
/// is spoken (or if it could not be fitted) the original recording is what is heard.
fn narration_audio(project: &Project, original: &[f32], rate: u32) -> Result<Vec<f32>> {
    let Some(Status::Generated { wav, .. }) = project.narration.as_ref().filter(|n| n.is_spoken()).map(|n| &n.status) else {
        return Ok(original.to_vec());
    };
    let (mut samples, r) = read_wav(wav)?;
    if r != rate {
        bail!("sample rate mismatch ({r} vs {rate})");
    }
    render::match_gain(&mut samples, render::rms(original));
    Ok(render::splice(original, &[Replacement { start: 0, len: original.len(), samples }], rate))
}

/// The cuts the project currently asks for, and the video's frame rate they were snapped to.
pub fn plan_cuts(project: &Project, speech: &SpeechMap) -> Result<(Segments, f64)> {
    let info = crate::player::probe(&project.video())?;
    // The regenerated narration replaces the whole track, so the video is left whole.
    let cuts = if project.mode == EditMode::Full {
        Vec::new()
    } else {
        edl::cuts_for(&project.items, info.fps, info.duration, project.remove_fillers, Some(speech))
    };
    Ok((Segments::new(&cuts, info.duration), info.fps))
}

/// Step 9: apply re-spoken sentences and cuts to the audio, and cuts to the video.
pub fn render(project: &Project) -> Result<PathBuf> {
    let (original, rate) = read_wav(&project.original_wav())?;
    let speech = SpeechMap::new(&original, rate);
    let dubbed = build_dubbed(project, &original, rate, &speech)?;
    let (segments, _) = plan_cuts(project, &speech)?;
    let out = project.final_video();

    if segments.is_identity() {
        let wav = project.dir.join("dubbed.wav");
        write_wav(&wav, &dubbed, rate)?;
        media::mux(&project.video(), &wav, &out)?;
    } else {
        let wav = project.dir.join("dubbed.wav");
        write_wav(&wav, &segments.apply_to_audio(&dubbed, rate), rate)?;
        media::mux_cut(&project.video(), &wav, segments.ranges(), &project.dir.join("cut.filter"), &out)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narration_synthesis_is_bounded_ordered_and_cached_with_repeated_text() {
        use std::sync::{Mutex, mpsc};
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct ConcurrentVoice {
            active: AtomicUsize,
            peak: AtomicUsize,
            paths: Mutex<Vec<PathBuf>>,
            ready: mpsc::Sender<()>,
            wait: Mutex<mpsc::Receiver<()>>,
        }
        impl Voice for ConcurrentVoice {
            fn concurrency(&self) -> usize { 2 }
            fn chunk_chars(&self) -> usize { 4 }
            fn clone_voice(&self, _: &str, _: &std::path::Path) -> Result<String> { unreachable!() }
            fn delete_voice(&self, _: &str) -> Result<()> { Ok(()) }
            fn speak(&self, _: &str, text: &str, prev: Option<&str>, _: Option<&str>, out: &std::path::Path) -> Result<()> {
                let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(active, Ordering::SeqCst);
                if prev.is_none() {
                    self.wait.lock().unwrap().recv_timeout(std::time::Duration::from_secs(3))?;
                } else if text == "Two." {
                    let start = std::time::Instant::now();
                    while self.peak.load(Ordering::SeqCst) < 2 {
                        anyhow::ensure!(start.elapsed().as_secs() < 3, "requests did not overlap");
                        std::thread::yield_now();
                    }
                }
                let level = if text == "Two." { 0.4 } else { 0.2 };
                write_wav(out, &vec![level; 22_050], 44_100)?;
                self.paths.lock().unwrap().push(out.to_path_buf());
                self.active.fetch_sub(1, Ordering::SeqCst);
                if text == "Two." { self.ready.send(())?; }
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let project = Project::new(dir.path());
        std::fs::create_dir_all(project.cache_dir()).unwrap();
        let (ready, wait) = mpsc::channel();
        let voice = ConcurrentVoice { active: AtomicUsize::new(0), peak: AtomicUsize::new(0), paths: Mutex::new(Vec::new()), ready, wait: Mutex::new(wait) };
        let narrated = speak_narration(&project, "One. Two. One.", "voice", &voice, &|_| {}).unwrap();
        assert_eq!(voice.peak.load(Ordering::SeqCst), 2);
        let paths = voice.paths.lock().unwrap().clone();
        assert_eq!(paths.len(), 3);
        assert_eq!(paths.iter().collect::<std::collections::HashSet<_>>().len(), 3);
        let (samples, rate) = read_wav(&narrated.wav).unwrap();
        assert_eq!(narrated.spans.len(), 3);
        for ((a, b), level) in narrated.spans.iter().zip([0.2, 0.4, 0.2]) {
            assert!((samples[secs_to_samples((a + b) / 2.0, rate)] - level).abs() < 0.01, "script order is preserved");
        }
        speak_narration(&project, "One. Two. One.", "voice", &voice, &|_| {}).unwrap();
        assert_eq!(voice.paths.lock().unwrap().len(), 3, "completed chunks are reused");
    }

    #[test]
    fn failed_synthesis_does_not_publish_partial_audio() {
        struct FailedVoice;
        impl Voice for FailedVoice {
            fn clone_voice(&self, _: &str, _: &std::path::Path) -> Result<String> { unreachable!() }
            fn delete_voice(&self, _: &str) -> Result<()> { Ok(()) }
            fn speak(&self, _: &str, _: &str, _: Option<&str>, _: Option<&str>, out: &std::path::Path) -> Result<()> {
                std::fs::write(out, b"partial")?;
                bail!("synthesis interrupted")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let project = Project::new(dir.path());
        std::fs::create_dir_all(project.cache_dir()).unwrap();
        assert!(speak_narration(&project, "Hello.", "voice", &FailedVoice, &|_| {}).is_err());
        assert!(std::fs::read_dir(project.cache_dir()).unwrap().all(|f| f.unwrap().path().extension().unwrap() != "audio"));
    }

    #[test]
    fn narration_is_split_between_sentences_within_the_limit() {
        let text = "One two. Three four! Five six? Seven eight";
        assert_eq!(split_for_voice(text, 100), vec![text.to_string()]);
        assert_eq!(split_for_voice(text, 21), vec!["One two. Three four!", "Five six? Seven eight"]);
        assert_eq!(split_for_voice("A very long single sentence here.", 5), vec!["A very long single sentence here."]);
        assert!(split_for_voice("  \n ", 10).is_empty());
    }

    #[test]
    fn weaving_shares_the_spare_time_equally_between_sentences() {
        let rate = 100;
        let samples: Vec<f32> = (0..300).map(|_| 1.0).collect();
        let out = weave(&samples, rate, &[(0.0, 1.0), (1.0, 2.0), (2.0, 3.0)], 10.0);
        assert_eq!(out.len(), 1000, "exactly the video's length, nothing left over at the end");
        let silent: Vec<usize> = (0..out.len()).filter(|&i| out[i] == 0.0).collect();
        assert_eq!(silent.len(), 700);
        assert_eq!((out[99], out[100], out[449], out[450]), (1.0, 0.0, 0.0, 1.0), "first gap is 3.5s");
        assert_eq!((out[549], out[550], out[899], out[900]), (1.0, 0.0, 0.0, 1.0), "second gap is 3.5s");
        assert_eq!(out[999], 1.0, "last sentence ends the video");
    }

    #[test]
    fn a_spoken_piece_is_cut_at_its_longest_pauses() {
        let rate = 1000u32;
        let tone = |n: usize| (0..n).map(|i| (i as f32 * 0.3).sin() * 0.3);
        let mut samples: Vec<f32> = tone(1000).collect();
        samples.extend(std::iter::repeat_n(0.0, 300));
        samples.extend(tone(1000));
        samples.extend(std::iter::repeat_n(0.0, 500));
        samples.extend(tone(1000));
        let parts = split_at_pauses(&samples, rate, 2);
        assert_eq!(parts.len(), 2, "one boundary for two sentences, at the longer pause");
        assert!(parts[0].len() > 2000 && parts[1].len() >= 1000 && parts[1].len() < 1100, "{} {}", parts[0].len(), parts[1].len());
        assert_eq!(split_at_pauses(&samples, rate, 1).len(), 1);
    }

    #[test]
    fn updates_are_dropped_if_the_narration_was_edited_meanwhile() {
        let mut project = Project::new(std::path::Path::new("."));
        project.narration = Some(Narration { text: "new text".into(), status: Status::Pending });
        let spoken = Status::KeptOriginal { reason: "x".into() };
        let stale = Update::Narration { from: "old text".into(), text: "old text".into(), status: spoken.clone() };
        assert!(!stale.apply(&mut project));
        assert_eq!(project.narration.as_ref().unwrap().status, Status::Pending);
        let current = Update::Narration { from: "new text".into(), text: "newer".into(), status: spoken.clone() };
        assert!(current.apply(&mut project));
        let narration = project.narration.unwrap();
        assert_eq!((narration.text.as_str(), &narration.status), ("newer", &spoken));
    }
}
