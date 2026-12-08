//! Transcribe the microphone while it is still recording, so that little is left to do at the end.
//!
//! Audio is cut into chunks at pauses in the speech. Every chunk but the last is transcribed during
//! the recording; on `finish` only what came after the last cut remains.

use anyhow::{Result, bail};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::media::{self, secs_to_samples, write_wav};
use crate::services::Transcriber;
use crate::transcript::Word;

const WAV_HEADER_BYTES: u64 = 44;
/// Less audio than this at the end is not worth a transcription.
const MIN_FINAL_SECS: f64 = 0.1;

#[derive(Clone, Debug)]
pub struct Tuning {
    pub poll: Duration,
    /// Uncommitted audio needed before a chunk is worth transcribing.
    pub window: f64,
    /// A chunk ends in the middle of a pause at least this long.
    pub min_gap: f64,
    /// The pause must lie this far before the chunk's end: a word cut off by the end is misheard.
    pub tail_guard: f64,
    /// Once this much audio is waiting, shorter pauses will do.
    pub max_window: f64,
}

impl Default for Tuning {
    fn default() -> Self {
        Self { poll: Duration::from_secs(1), window: 15.0, min_gap: 0.5, tail_guard: 3.0, max_window: 45.0 }
    }
}

/// Spoken extent of a word. Whisper's own times are unreliable for short sounds, so the forced
/// alignment anchor, when there is one, widens the span.
fn span(w: &Word) -> (f64, f64) {
    (w.start.min(w.point()), w.end.max(w.point()))
}

struct Commit {
    /// How many leading words are final.
    keep: usize,
    /// Where the next chunk begins, in seconds from the start of this one.
    at: f64,
}

/// Where to end a chunk of `chunk_secs`: the middle of the latest pause of at least `min_gap`
/// that sits well clear of the chunk's end. `words` are timed from the chunk's start.
fn commit_point(words: &[Word], chunk_secs: f64, min_gap: f64, tail_guard: f64) -> Option<Commit> {
    words.windows(2).enumerate().rev().find_map(|(i, pair)| {
        let (before, after) = (span(&pair[0]).1, span(&pair[1]).0);
        (after - before >= min_gap && span(&pair[1]).1 <= chunk_secs - tail_guard).then(|| Commit { keep: i + 1, at: (before + after) / 2.0 })
    })
}

/// Samples of a WAV that is still being written, from sample `from` on. Nothing is read from the
/// header but the rate: its sizes are only final once the writer closes the file.
fn read_tail(path: &Path, from: usize) -> Result<Option<(Vec<f32>, u32)>> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut header = [0u8; WAV_HEADER_BYTES as usize];
    if file.read_exact(&mut header).is_err() {
        return Ok(None);
    }
    if &header[0..4] != b"RIFF" || &header[36..40] != b"data" {
        bail!("the microphone file is not a plain 16-bit WAV");
    }
    let rate = u32::from_le_bytes([header[24], header[25], header[26], header[27]]);
    file.seek(SeekFrom::Start(WAV_HEADER_BYTES + from as u64 * 2))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let samples = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();
    Ok(Some((samples, rate)))
}

struct Job {
    audio: PathBuf,
    scratch: PathBuf,
    denoise: bool,
    tuning: Tuning,
}

fn transcribe_chunk(stt: &dyn Transcriber, job: &Job, samples: &[f32], rate: u32) -> Result<Vec<Word>> {
    let raw = job.scratch.join("live_raw.wav");
    write_wav(&raw, samples, rate)?;
    if !job.denoise {
        return stt.transcribe(&raw);
    }
    let clean = job.scratch.join("live_clean.wav");
    let filter = media::noise_filter(media::noise_model().as_deref());
    media::extract_audio(&raw, &clean, Some(&filter))?;
    stt.transcribe(&clean)
}

fn run(job: &Job, stt: &dyn Transcriber, stop: Receiver<()>) -> Result<Vec<Word>> {
    let t = &job.tuning;
    let mut done: Vec<Word> = Vec::new();
    let mut cut = 0usize;
    let mut finishing = false;

    while !finishing {
        match stop.recv_timeout(t.poll) {
            Ok(()) => finishing = true,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => bail!("the recording was abandoned"),
        }
        let Some((samples, rate)) = read_tail(&job.audio, cut)? else { continue };
        let waiting = samples.len() as f64 / rate as f64;
        if waiting < if finishing { MIN_FINAL_SECS } else { t.window } {
            continue;
        }

        let words = transcribe_chunk(stt, job, &samples, rate)?;
        let base = cut as f64 / rate as f64;
        if finishing {
            done.extend(words.iter().map(|w| w.shifted(base)));
            continue;
        }
        let min_gap = if waiting >= t.max_window { t.min_gap / 3.0 } else { t.min_gap };
        match commit_point(&words, waiting, min_gap, t.tail_guard) {
            Some(commit) => {
                done.extend(words[..commit.keep].iter().map(|w| w.shifted(base)));
                cut += secs_to_samples(commit.at, rate);
            }
            // Silence: nothing to keep, and nothing in it that could be a word cut in half.
            None if words.is_empty() => cut += secs_to_samples(waiting - t.tail_guard, rate),
            None => {}
        }
    }
    Ok(done)
}

pub struct LiveTranscriber {
    stop: Sender<()>,
    thread: JoinHandle<Result<Vec<Word>>>,
}

impl LiveTranscriber {
    /// Start following `audio`, a WAV that is being recorded. `make_stt` runs on the new thread,
    /// so a slow start (loading models) does not hold up the recording. Dropping this without
    /// calling `finish` abandons the work.
    pub fn start<F>(audio: &Path, scratch: &Path, denoise: bool, tuning: Tuning, make_stt: F) -> Self
    where
        F: FnOnce() -> Result<Box<dyn Transcriber>> + Send + 'static,
    {
        let (stop, rx) = mpsc::channel();
        let job = Job { audio: audio.to_path_buf(), scratch: scratch.to_path_buf(), denoise, tuning };
        let thread = std::thread::spawn(move || {
            let result = make_stt().and_then(|stt| run(&job, &*stt, rx));
            for f in ["live_raw.wav", "live_clean.wav"] {
                let _ = std::fs::remove_file(job.scratch.join(f));
            }
            result
        });
        Self { stop, thread }
    }

    /// Wait for the transcript of everything recorded, timed against the video: `audio_offset` is
    /// how much later the microphone file's time zero is than the video's. Call after the
    /// recording has stopped and the microphone file is complete.
    pub fn finish(self, audio_offset: f64) -> Result<Vec<Word>> {
        let _ = self.stop.send(());
        let words = self.thread.join().map_err(|_| anyhow::anyhow!("the live transcriber crashed"))??;
        Ok(words.iter().map(|w| w.shifted(audio_offset)).filter(|w| w.end > 0.0).map(|mut w| {
            w.start = w.start.max(0.0);
            w
        }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn w(start: f64, end: f64) -> Word {
        Word { text: "w".into(), start, end, anchor: None }
    }

    #[test]
    fn chunks_end_in_the_latest_pause_that_is_clear_of_the_end() {
        let words = [w(0.0, 1.0), w(1.2, 2.0), w(3.0, 4.0), w(4.1, 5.0), w(9.0, 10.0)];
        // Pauses: 1.0-1.2 and 4.0-4.1 are too short; 2.0-3.0 and 5.0-9.0 are long enough.
        let c = commit_point(&words, 12.0, 0.5, 3.0).unwrap();
        assert_eq!((c.keep, c.at), (2, 2.5), "the word after the 5.0-9.0 pause ends too near the end");
        let c = commit_point(&words, 13.0, 0.5, 3.0).unwrap();
        assert_eq!((c.keep, c.at), (4, 7.0), "latest pause once the word after it is clear of the end");
        assert!(commit_point(&words, 11.0, 5.0, 3.0).is_none(), "no pause long enough");
        assert!(commit_point(&[], 20.0, 0.5, 3.0).is_none());
    }

    #[test]
    fn an_anchor_outside_a_words_times_counts_as_part_of_the_word() {
        let um = Word { text: "um".into(), start: 2.0, end: 2.0, anchor: Some(2.6) };
        let words = [w(0.0, 2.0), um, w(3.0, 4.0)];
        // Without the anchor there would be a 1s pause here, cut through the "um".
        assert!(commit_point(&words, 20.0, 0.5, 3.0).is_none());
    }

    const RATE: u32 = 8000;

    fn header() -> Vec<u8> {
        let mut h = Vec::new();
        h.extend(b"RIFF");
        h.extend(0u32.to_le_bytes()); // sizes stay zero: the writer is not finished
        h.extend(b"WAVEfmt ");
        h.extend(16u32.to_le_bytes());
        h.extend(1u16.to_le_bytes());
        h.extend(1u16.to_le_bytes());
        h.extend(RATE.to_le_bytes());
        h.extend((RATE * 2).to_le_bytes());
        h.extend(2u16.to_le_bytes());
        h.extend(16u16.to_le_bytes());
        h.extend(b"data");
        h.extend(0u32.to_le_bytes());
        h
    }

    /// A tone while a word is being said, silence otherwise.
    fn speech(spans: &[(f64, f64)], from: f64, to: f64) -> Vec<u8> {
        (secs_to_samples(from, RATE)..secs_to_samples(to, RATE))
            .flat_map(|i| {
                let t = i as f64 / RATE as f64;
                let loud = spans.iter().any(|&(a, b)| t >= a && t < b);
                (if loud { 8000i16 } else { 0 }).to_le_bytes()
            })
            .collect()
    }

    /// Finds a word wherever the audio is loud, split by 0.15s of quiet.
    struct ToneStt(Arc<AtomicUsize>);
    impl Transcriber for ToneStt {
        fn transcribe(&self, audio: &Path) -> Result<Vec<Word>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            let (samples, rate) = media::read_wav(audio)?;
            let quiet = (rate as f64 * 0.15) as usize;
            let mut words = Vec::new();
            let (mut start, mut last, mut n) = (None, 0usize, 0);
            for (i, x) in samples.iter().enumerate().chain(std::iter::once((samples.len() + quiet, &0.0))) {
                if x.abs() > 0.05 {
                    start.get_or_insert(i);
                    last = i;
                } else if let Some(s) = start.filter(|_| i - last > quiet) {
                    n += 1;
                    words.push(Word { text: format!("w{n}"), start: s as f64 / rate as f64, end: (last + 1) as f64 / rate as f64, anchor: None });
                    start = None;
                }
            }
            Ok(words)
        }
    }

    const SPANS: [(f64, f64); 10] = [
        (0.2, 0.5), (0.7, 1.0), (1.2, 1.5),
        (3.0, 3.3), (3.5, 3.8),
        (5.5, 5.8), (6.0, 6.3), (6.5, 6.8),
        (8.5, 8.8), (9.0, 9.3),
    ];

    fn tuning() -> Tuning {
        Tuning { poll: Duration::from_millis(5), window: 3.0, min_gap: 0.5, tail_guard: 1.0, max_window: 100.0 }
    }

    #[test]
    fn a_recording_in_progress_is_transcribed_in_pieces_with_the_same_result_as_whole() {
        let dir = tempfile::tempdir().unwrap();
        let mic = dir.path().join("mic.wav");
        let mut file = File::create(&mic).unwrap();
        file.write_all(&header()).unwrap();
        file.write_all(&speech(&SPANS, 0.0, 7.0)).unwrap();
        file.flush().unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let stt = ToneStt(calls.clone());
        let live = LiveTranscriber::start(&mic, dir.path(), false, tuning(), move || Ok(Box::new(stt)));
        std::thread::sleep(Duration::from_millis(300));
        let during = calls.load(Ordering::SeqCst);
        file.write_all(&speech(&SPANS, 7.0, 10.0)).unwrap();
        file.flush().unwrap();

        let words = live.finish(0.0).unwrap();
        assert!(during >= 1, "audio was transcribed before the recording ended");
        assert!(calls.load(Ordering::SeqCst) > during, "the tail was transcribed at the end");
        assert_eq!(words.len(), SPANS.len(), "no word lost or repeated: {words:?}");
        for (word, &(a, b)) in words.iter().zip(&SPANS) {
            assert!((word.start - a).abs() < 0.01 && (word.end - b).abs() < 0.01, "{word:?} should span {a}-{b}");
        }
    }

    #[test]
    fn finishing_with_nothing_recorded_yet_gives_no_words() {
        let dir = tempfile::tempdir().unwrap();
        let live = LiveTranscriber::start(&dir.path().join("never.wav"), dir.path(), false, tuning(), || Ok(Box::new(ToneStt(Default::default()))));
        assert!(live.finish(0.0).unwrap().is_empty());
    }

    #[test]
    fn words_are_moved_onto_the_videos_clock() {
        let dir = tempfile::tempdir().unwrap();
        let mic = dir.path().join("mic.wav");
        let mut bytes = header();
        bytes.extend(speech(&SPANS, 0.0, 4.0));
        std::fs::write(&mic, bytes).unwrap();

        let start = |offset: f64| {
            LiveTranscriber::start(&mic, dir.path(), false, tuning(), || Ok(Box::new(ToneStt(Default::default())))).finish(offset).unwrap()
        };
        let late = start(0.5);
        assert!((late[0].start - 0.7).abs() < 0.01, "audio that began 0.5s after the video: {:?}", late[0]);
        let early = start(-0.6);
        assert_eq!(early.len(), 4, "the word at 0.2-0.5s fell before the video began");
        assert!((early[0].start - 0.1).abs() < 0.01);
    }

    #[test]
    fn a_failing_transcriber_is_an_error_not_silence() {
        let dir = tempfile::tempdir().unwrap();
        let live = LiveTranscriber::start(&dir.path().join("mic.wav"), dir.path(), false, tuning(), || bail!("no models"));
        assert!(live.finish(0.0).unwrap_err().to_string().contains("no models"));
    }
}
