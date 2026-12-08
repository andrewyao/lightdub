use anyhow::Result;
use lightdub::edl::{self, EditKind};
use lightdub::media::{self, read_wav, secs_to_samples, write_wav};
use lightdub::player;
use lightdub::pipeline;
use lightdub::project::{EditMode, Project, Status};
use lightdub::services::{ReviewInput, ReviewResult, Rewriter, Transcriber, Voice};
use lightdub::transcript::Word;
use std::cell::Cell;
use std::path::Path;
use std::process::Command;

fn w(text: &str, start: f64, end: f64) -> Word {
    Word { text: text.into(), start, end, anchor: None }
}

struct FakeStt;
impl Transcriber for FakeStt {
    fn transcribe(&self, _: &Path) -> Result<Vec<Word>> {
        let mut words = Vec::new();
        let mut push = |text: &str, start: f64, end: f64| words.push(w(text, start, end));
        // S0 clean 0.5-3.5, S1 stuttery 4.0-7.0 (3s slot), S2 clean 8.0-10.0
        for (i, t) in ["Welcome", "to", "the", "demo", "of", "this", "app."].iter().enumerate() {
            push(t, 0.5 + i as f64 * 0.4, 0.5 + i as f64 * 0.4 + 0.35);
        }
        for (i, t) in ["So", "um", "this", "is", "the", "the", "dashboard", "thing."].iter().enumerate() {
            push(t, 4.0 + i as f64 * 0.375, 4.0 + i as f64 * 0.375 + 0.3);
        }
        for (i, t) in ["And", "that's", "it", "for", "today."].iter().enumerate() {
            push(t, 8.0 + i as f64 * 0.4, 8.0 + i as f64 * 0.4 + 0.35);
        }
        Ok(words)
    }
}

struct FakeRewriter {
    first: &'static str,
    shortened: &'static str,
    shorten_calls: Cell<usize>,
    narrate_calls: Cell<usize>,
}
impl Rewriter for FakeRewriter {
    fn review(&self, items: &[ReviewInput]) -> Result<Vec<ReviewResult>> {
        Ok(items
            .iter()
            .map(|i| {
                let bad = i.text.contains("um");
                ReviewResult {
                    id: i.id,
                    needs_fix: bad,
                    reason: if bad { "filler".into() } else { String::new() },
                    rewrite: if bad { self.first.into() } else { String::new() },
                }
            })
            .collect())
    }
    fn narrate(&self, transcript: &str, max_words: usize) -> Result<String> {
        self.narrate_calls.set(self.narrate_calls.get() + 1);
        assert!(transcript.contains("Welcome to the demo of this app. So um this is the the dashboard thing."), "the whole transcript is sent: {transcript}");
        assert!(max_words > 10, "budget for a 12s video: {max_words}");
        Ok(self.first.into())
    }
    fn shorten(&self, _: &str, _: &str, _: usize) -> Result<String> {
        self.shorten_calls.set(self.shorten_calls.get() + 1);
        Ok(self.shortened.into())
    }
}

struct Count(std::sync::atomic::AtomicUsize);
impl Count {
    fn new(n: usize) -> Self {
        Self(n.into())
    }
    fn get(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn set(&self, n: usize) {
        self.0.store(n, std::sync::atomic::Ordering::SeqCst)
    }
}

/// Speaks 0.4s per word as a sine tone (wav bytes; ffmpeg sniffs content, not the extension).
struct FakeVoice {
    clones: Count,
    speaks: Count,
}
impl Voice for FakeVoice {
    fn clone_voice(&self, _: &str, sample: &Path) -> Result<String> {
        assert!(sample.exists());
        self.clones.set(self.clones.get() + 1);
        Ok("voice-1".into())
    }
    fn speak(&self, _: &str, text: &str, _: Option<&str>, _: Option<&str>, out: &Path) -> Result<()> {
        self.speaks.set(self.speaks.get() + 1);
        let secs = text.split_whitespace().count() as f64 * 0.4;
        let n = (secs * 44_100.0) as usize;
        let tone: Vec<f32> = (0..n).map(|i| (i as f32 * 0.07).sin() * 0.3).collect();
        write_wav(out, &tone, 44_100)
    }
    fn delete_voice(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

/// What a user does in the editor: tick the fixes Claude only suggested.
fn approve_suggestions(project: &mut Project) {
    for item in project.items.iter_mut().filter(|i| i.needs_fix) {
        item.approved = true;
    }
}

fn make_project(dir: &Path) -> Project {
    let status = Command::new(media::ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "testsrc=duration=12:size=320x240:rate=10"])
        .args(["-f", "lavfi", "-i", "sine=frequency=330:duration=12"])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"])
        .arg(dir.join("recording.mp4"))
        .status()
        .expect("ffmpeg must be installed to run these tests");
    assert!(status.success());
    Project::new(dir)
}

#[test]
fn stuttery_sentence_is_replaced_and_everything_else_is_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = make_project(dir.path());
    let rewriter = FakeRewriter {
        first: "This is the dashboard overview and its many useful features today.", // 10 words = 4.0s > 3.0s slot
        shortened: "This is the main dashboard.", // 5 words = 2.0s; "main" is new, so it is re-spoken rather than cut
        shorten_calls: Cell::new(0), narrate_calls: Cell::new(0),
    };
    let voice = FakeVoice { clones: Count::new(0), speaks: Count::new(0) };

    pipeline::analyze(&mut project, &FakeStt, &voice, &rewriter, false, &|_| {}).unwrap();
    assert_eq!(project.items.len(), 3);
    // The rewrite drops real words ("So", "thing."), so it is only suggested until the user agrees.
    assert_eq!(
        project.items.iter().map(|i| (i.needs_fix, i.approved)).collect::<Vec<_>>(),
        vec![(false, false), (true, false), (false, false)]
    );
    assert!(project.items[1].reason.contains("needs your OK"), "reason explains why: {}", project.items[1].reason);
    approve_suggestions(&mut project);

    pipeline::generate(&mut project, &voice, &rewriter, &|_| {}).unwrap();
    assert_eq!(voice.clones.get(), 1);
    assert_eq!(rewriter.shorten_calls.get(), 1, "too-long rewrite is shortened once");
    assert_eq!(project.items[1].rewrite, "This is the main dashboard.");
    let Status::Generated { tts_secs, speed, .. } = &project.items[1].status else {
        panic!("expected Generated, got {:?}", project.items[1].status);
    };
    assert!((*tts_secs - 2.0).abs() < 0.05);
    assert_eq!(*speed, 1.0);

    // Generating again must not clone again or re-speak unchanged text.
    pipeline::generate(&mut project, &voice, &rewriter, &|_| {}).unwrap();
    assert_eq!(voice.clones.get(), 1);
    assert_eq!(rewriter.shorten_calls.get(), 1);

    let out = pipeline::render(&project).unwrap();
    assert!(out.metadata().unwrap().len() > 0);

    let (original, rate) = read_wav(&project.original_wav()).unwrap();
    let (edited, _) = read_wav(&project.dir.join("dubbed.wav")).unwrap();

    // The slot is 4.0-6.925s. The re-spoken sentence takes 2.0s, so the rest of the slot is skipped,
    // snapped to the 10fps grid: 6.1-6.9 (0.8s) is removed rather than padded with silence.
    let source_len = secs_to_samples(player::probe(&project.video()).unwrap().duration, rate);
    assert!(edited.len().abs_diff(source_len - secs_to_samples(0.8, rate)) <= 1, "unused slot time is cut");

    let start = secs_to_samples(4.0, rate);
    assert_eq!(&edited[..start], &original[..start], "audio before the slot is untouched");
    assert_ne!(&edited[start..secs_to_samples(6.0, rate)], &original[start..secs_to_samples(6.0, rate)], "slot was replaced");
    let n = secs_to_samples(0.5, rate);
    // Compare from 50ms past the cut, clear of the slot's closing crossfade.
    let (e, o) = (secs_to_samples(6.15, rate), secs_to_samples(6.95, rate));
    assert_eq!(&edited[e..e + n], &original[o..o + n], "after the slot, audio is the original shifted earlier");

    // The video skipped the same stretch.
    let info = player::probe(&out).unwrap();
    assert!((info.duration - 11.2).abs() < 0.25, "video is {:.2}s, expected ~11.2s", info.duration);
    let check = dir.path().join("check.wav");
    media::extract_audio(&out, &check, None).unwrap();
    let (muxed, _) = read_wav(&check).unwrap();
    assert!((muxed.len() as f64 / rate as f64 - 11.2).abs() < 0.25);
}

#[test]
fn rewrite_that_never_fits_keeps_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = make_project(dir.path());
    let long = "This is the dashboard overview and its many useful features today.";
    let rewriter = FakeRewriter { first: long, shortened: long, shorten_calls: Cell::new(0), narrate_calls: Cell::new(0) };
    let voice = FakeVoice { clones: Count::new(0), speaks: Count::new(0) };

    pipeline::analyze(&mut project, &FakeStt, &voice, &rewriter, false, &|_| {}).unwrap();
    approve_suggestions(&mut project);
    pipeline::generate(&mut project, &voice, &rewriter, &|_| {}).unwrap();

    assert_eq!(rewriter.shorten_calls.get(), 2, "retries are capped");
    assert!(matches!(project.items[1].status, Status::KeptOriginal { .. }));

    // With filler removal off, nothing at all changes: the original sentence plays as spoken.
    project.remove_fillers = false;
    pipeline::render(&project).unwrap();
    let (original, rate) = read_wav(&project.original_wav()).unwrap();
    let (dubbed, _) = read_wav(&project.dir.join("dubbed.wav")).unwrap();
    assert_eq!(dubbed, original, "nothing replaced when nothing fits");

    // With it on, the sentence still keeps its own voice, minus the "um".
    project.remove_fillers = true;
    pipeline::render(&project).unwrap();
    let (edited, _) = read_wav(&project.dir.join("dubbed.wav")).unwrap();
    let source_len = secs_to_samples(player::probe(&project.video()).unwrap().duration, rate);
    assert!(edited.len().abs_diff(source_len - secs_to_samples(0.4, rate)) <= 1, "only the filler (4.3-4.7s) is removed");
}

#[test]
fn slightly_long_rewrite_is_sped_up_not_shortened() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = make_project(dir.path());
    // 8 words = 3.2s vs 3.0s slot -> needs ~1.07x, within the 1.10 limit.
    let rewriter = FakeRewriter {
        first: "This is the dashboard where we track metrics.",
        shortened: "unused",
        shorten_calls: Cell::new(0), narrate_calls: Cell::new(0),
    };
    let voice = FakeVoice { clones: Count::new(0), speaks: Count::new(0) };

    pipeline::analyze(&mut project, &FakeStt, &voice, &rewriter, false, &|_| {}).unwrap();
    approve_suggestions(&mut project);
    pipeline::generate(&mut project, &voice, &rewriter, &|_| {}).unwrap();

    assert_eq!(rewriter.shorten_calls.get(), 0);
    let Status::Generated { wav, speed, .. } = &project.items[1].status else {
        panic!("expected Generated, got {:?}", project.items[1].status);
    };
    assert!(*speed > 1.0 && *speed <= 1.10);
    let (samples, rate) = read_wav(wav).unwrap();
    assert!(samples.len() as f64 / rate as f64 <= 3.0, "sped-up audio fits the slot");
}

#[test]
fn deletion_only_rewrite_is_cut_from_audio_and_video_without_speaking() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = make_project(dir.path());
    // Removes "um" and one "the": a pure deletion, so the speaker's real voice is kept.
    let rewriter = FakeRewriter { first: "So this is the dashboard thing.", shortened: "unused", shorten_calls: Cell::new(0), narrate_calls: Cell::new(0) };
    let voice = FakeVoice { clones: Count::new(0), speaks: Count::new(0) };

    pipeline::analyze(&mut project, &FakeStt, &voice, &rewriter, false, &|_| {}).unwrap();
    assert_eq!(edl::edit_kind(&project.items[1]), EditKind::Cut);

    pipeline::generate(&mut project, &voice, &rewriter, &|_| {}).unwrap();
    assert_eq!(voice.speaks.get(), 0, "cutting speaks nothing");

    let out = pipeline::render(&project).unwrap();

    // Cuts snap to the 10fps grid: 4.3-4.7 ("um") and 5.8-6.2 (second "the") = 0.8s removed.
    let (original, rate) = read_wav(&project.original_wav()).unwrap();
    let (edited, _) = read_wav(&project.dir.join("dubbed.wav")).unwrap();
    let removed = secs_to_samples(0.8, rate);
    // The export is trimmed to the video's length (the AAC source audio runs a few ms longer).
    let source_len = secs_to_samples(player::probe(&project.video()).unwrap().duration, rate);
    assert!(edited.len().abs_diff(source_len - removed) <= 1, "exactly the cut ranges are gone");

    // Audio on either side of the cuts is the speaker's untouched recording.
    let a = secs_to_samples(3.0, rate);
    assert_eq!(&edited[..a], &original[..a]);
    let (o, e) = (secs_to_samples(8.0, rate), secs_to_samples(7.2, rate));
    let n = secs_to_samples(0.5, rate);
    assert_eq!(&edited[e..e + n], &original[o..o + n], "after both cuts, audio is shifted but identical");

    // The video was cut by the same amount, so picture and sound stay together.
    let info = player::probe(&out).unwrap();
    assert!((info.duration - 11.2).abs() < 0.25, "video is {:.2}s, expected ~11.2s", info.duration);
    let check = dir.path().join("check.wav");
    media::extract_audio(&out, &check, None).unwrap();
    let (muxed, _) = read_wav(&check).unwrap();
    assert!((muxed.len() as f64 / rate as f64 - 11.2).abs() < 0.25);
}

/// Same recording, but the last sentence has an "uh" and Claude flags nothing.
struct FillerStt;
impl Transcriber for FillerStt {
    fn transcribe(&self, audio: &Path) -> Result<Vec<Word>> {
        let mut words: Vec<Word> = FakeStt.transcribe(audio)?.into_iter().filter(|w| w.start < 7.5).collect();
        for (i, t) in ["And", "uh", "that's", "it", "for", "today."].iter().enumerate() {
            words.push(w(t, 8.0 + i as f64 * 0.4, 8.0 + i as f64 * 0.4 + 0.35));
        }
        Ok(words)
    }
}

#[test]
fn filler_words_are_cut_from_sentences_nobody_flagged() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = make_project(dir.path());
    let rewriter = FakeRewriter { first: "", shortened: "unused", shorten_calls: Cell::new(0), narrate_calls: Cell::new(0) }; // flags nothing
    let voice = FakeVoice { clones: Count::new(0), speaks: Count::new(0) };

    pipeline::analyze(&mut project, &FillerStt, &voice, &rewriter, false, &|_| {}).unwrap();
    assert!(project.items.iter().all(|i| !i.approved), "no sentence was rewritten");
    assert!(project.remove_fillers, "filler removal is on by default");
    pipeline::generate(&mut project, &voice, &rewriter, &|_| {}).unwrap();
    assert_eq!(voice.speaks.get(), 0);

    // "um" (4.3-4.7) in the second sentence and "uh" (8.4-8.8) in the third: 0.8s in total.
    let out = pipeline::render(&project).unwrap();
    let (original, rate) = read_wav(&project.original_wav()).unwrap();
    let (edited, _) = read_wav(&project.dir.join("dubbed.wav")).unwrap();
    let source_len = secs_to_samples(player::probe(&project.video()).unwrap().duration, rate);
    assert!(edited.len().abs_diff(source_len - secs_to_samples(0.8, rate)) <= 1, "both fillers were cut from the audio");
    let a = secs_to_samples(4.0, rate);
    assert_eq!(&edited[..a], &original[..a]);
    let (e, o, n) = (secs_to_samples(8.2, rate), secs_to_samples(9.0, rate), secs_to_samples(0.5, rate));
    assert_eq!(&edited[e..e + n], &original[o..o + n], "speech after both cuts is the original, shifted earlier");
    let info = player::probe(&out).unwrap();
    assert!((info.duration - 11.2).abs() < 0.25, "and from the video: {:.2}s", info.duration);

    // Turning the option off leaves the recording untouched.
    project.remove_fillers = false;
    pipeline::render(&project).unwrap();
    let (untouched, _) = read_wav(&project.dir.join("dubbed.wav")).unwrap();
    assert_eq!(untouched, original);
}

#[test]
fn rewrites_that_drop_real_words_are_never_applied_without_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = make_project(dir.path());
    // Drops "So", "this is the" and "thing.": real words, not fillers or stutters.
    let rewriter = FakeRewriter { first: "dashboard", shortened: "unused", shorten_calls: Cell::new(0), narrate_calls: Cell::new(0) };
    let voice = FakeVoice { clones: Count::new(0), speaks: Count::new(0) };

    pipeline::analyze(&mut project, &FakeStt, &voice, &rewriter, false, &|_| {}).unwrap();
    assert!(project.items[1].needs_fix && !project.items[1].approved);
    pipeline::generate(&mut project, &voice, &rewriter, &|_| {}).unwrap();
    pipeline::render(&project).unwrap();

    // The only thing removed is the standalone "um" (filler removal), never the suggested rewrite.
    let (original, rate) = read_wav(&project.original_wav()).unwrap();
    let (edited, _) = read_wav(&project.dir.join("dubbed.wav")).unwrap();
    let source_len = secs_to_samples(player::probe(&project.video()).unwrap().duration, rate);
    assert!(edited.len().abs_diff(source_len - secs_to_samples(0.4, rate)) <= 1);
    let a = secs_to_samples(5.0, rate);
    let (e, o) = (secs_to_samples(4.6, rate), secs_to_samples(5.0, rate));
    assert_eq!(&edited[e..e + a / 10], &original[o..o + a / 10], "the sentence's own words are all still there");
    assert_eq!(voice.speaks.get(), 0);
}

#[test]
fn full_rewrite_is_one_narration_over_the_untouched_video_and_switching_modes_is_lossless() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = make_project(dir.path());
    let narration = "Welcome to the demo of this app. This is the dashboard.\n\nThat is it for today.";
    let rewriter = FakeRewriter { first: narration, shortened: "unused", shorten_calls: Cell::new(0), narrate_calls: Cell::new(0) };
    let voice = FakeVoice { clones: Count::new(0), speaks: Count::new(0) };

    pipeline::analyze(&mut project, &FakeStt, &voice, &rewriter, false, &|_| {}).unwrap();
    let light: Vec<_> = project.items.iter().map(edl::edit_kind).collect();
    // This fixture returns the entire narration as its sentence suggestion. The content
    // deletion guard correctly leaves that suggestion unapproved.
    assert_eq!(light, vec![EditKind::Keep, EditKind::Keep, EditKind::Keep]);
    assert!(!project.has_full());

    pipeline::rewrite_full(&mut project, &rewriter, &|_| {}).unwrap();
    assert_eq!(rewriter.narrate_calls.get(), 1);
    assert_eq!(project.mode, EditMode::Full);
    assert_eq!(project.narration.as_ref().unwrap().text, narration);
    assert_eq!(project.items.iter().map(edl::edit_kind).collect::<Vec<_>>(), light, "the sentence edits are left alone");

    // Until the voice is generated the original is still what plays, and no part of the video is cut.
    let (original, rate) = read_wav(&project.original_wav()).unwrap();
    let speech = lightdub::speech::SpeechMap::new(&original, rate);
    let preview = pipeline::build_dubbed(&project, &original, rate, &speech).unwrap();
    assert_eq!(preview, original);
    assert!(pipeline::plan_cuts(&project, &speech).unwrap().0.is_identity(), "the video is kept whole");

    // The whole narration (16 words at 0.4s) is spoken as one piece and reported once.
    let updates = std::cell::RefCell::new(Vec::new());
    pipeline::generate_full(&mut project, &voice, &rewriter, &|_| {}, &|u| updates.borrow_mut().push(u)).unwrap();
    assert_eq!((voice.clones.get(), voice.speaks.get()), (1, 1), "cloned once, during analysis; one spoken piece");
    let Some(Status::Generated { tts_secs, speed, .. }) = project.narration.as_ref().map(|n| n.status.clone()) else { panic!("{:?}", project.narration) };
    assert!((tts_secs - 6.4).abs() < 0.2 && speed == 1.0, "{tts_secs} {speed}");
    let updates = updates.into_inner();
    assert_eq!(updates.len(), 1, "{updates:?}");
    // The same update brings a copy of the project (what an open editor holds) up to date.
    let mut shown = Project::new(dir.path());
    shown.narration = Some(lightdub::project::Narration { text: narration.into(), status: Status::Pending });
    assert!(updates.into_iter().all(|u| u.apply(&mut shown)));
    assert!(shown.narration.unwrap().is_spoken());

    let dubbed = pipeline::build_dubbed(&project, &original, rate, &speech).unwrap();
    let at = |t: f64| secs_to_samples(t, rate);
    assert_eq!(dubbed.len(), original.len());
    assert!(dubbed[at(0.5)..at(5.0)].iter().any(|s| *s != 0.0), "the new voice starts at the beginning");
    assert!(dubbed[at(7.0)..at(11.5)].iter().all(|s| *s == 0.0), "and the rest of the video waits in silence");
    pipeline::render(&project).unwrap();
    let duration = player::probe(&project.final_video()).unwrap().duration;
    assert!((duration - 12.0).abs() < 0.3, "the video keeps its length: {duration}");

    // Editing the text invalidates the voice; going back to light fixes needs nothing from Claude or the voice.
    project.narration.as_mut().unwrap().text.push_str(" Bye.");
    assert!(!project.narration.as_ref().unwrap().is_spoken());
    project.narration.as_mut().unwrap().text = narration.into();
    assert!(project.toggle_mode());
    assert_eq!(project.mode, EditMode::Light);
    assert_eq!(project.items.iter().map(edl::edit_kind).collect::<Vec<_>>(), light);
    pipeline::generate(&mut project, &voice, &rewriter, &|_| {}).unwrap();
    assert_eq!(voice.speaks.get(), 1, "light mode speaks nothing");

    assert!(project.toggle_mode());
    pipeline::generate_full(&mut project, &voice, &rewriter, &|_| {}, &|_| panic!("already spoken")).unwrap();
    assert_eq!((voice.speaks.get(), rewriter.narrate_calls.get()), (1, 1), "the full rewrite and its audio were kept");

    // The switch survives a save and reload.
    project.toggle_mode();
    project.save().unwrap();
    let reloaded = Project::load(dir.path()).unwrap();
    assert_eq!(reloaded.mode, EditMode::Light);
    assert!(reloaded.has_full() && reloaded.narration.unwrap().is_spoken());
}

#[test]
fn a_narration_longer_than_the_video_is_shortened_until_it_fits() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = make_project(dir.path());
    // 40 words = 16s against a 12s video; the shortened version is 20 words = 8s.
    let long = "word ".repeat(40);
    let short = "word ".repeat(20);
    let long: &'static str = Box::leak(long.trim().to_string().into_boxed_str());
    let short: &'static str = Box::leak(short.trim().to_string().into_boxed_str());
    let rewriter = FakeRewriter { first: long, shortened: short, shorten_calls: Cell::new(0), narrate_calls: Cell::new(0) };
    let voice = FakeVoice { clones: Count::new(0), speaks: Count::new(0) };

    pipeline::analyze(&mut project, &FakeStt, &voice, &rewriter, false, &|_| {}).unwrap();
    pipeline::rewrite_full(&mut project, &rewriter, &|_| {}).unwrap();
    pipeline::generate_full(&mut project, &voice, &rewriter, &|_| {}, &|_| {}).unwrap();

    let narration = project.narration.as_ref().unwrap();
    assert_eq!(rewriter.shorten_calls.get(), 1);
    assert_eq!(narration.text, short);
    let Status::Generated { tts_secs, .. } = narration.status else { panic!("{:?}", narration.status) };
    assert!(tts_secs <= 12.0, "{tts_secs}");
}

#[test]
fn recording_transcribed_while_it_was_made_is_analyzed_without_transcribing_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = make_project(dir.path());
    let words = FakeStt.transcribe(Path::new("unused")).unwrap();
    let rewriter = FakeRewriter { first: "", shortened: "", shorten_calls: Cell::new(0), narrate_calls: Cell::new(0) };

    pipeline::analyze_transcribed(&mut project, words, &FakeVoice { clones: Count::new(0), speaks: Count::new(0) }, &rewriter, false, &|_| {}).unwrap();
    assert_eq!(project.items.len(), 3);
    assert!(project.original_wav().exists(), "the audio is still extracted for editing");
}

#[test]
fn the_voice_is_cloned_during_analysis_so_generating_does_not_wait_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = make_project(dir.path());
    let rewriter = FakeRewriter { first: "", shortened: "", shorten_calls: Cell::new(0), narrate_calls: Cell::new(0) };
    let voice = FakeVoice { clones: Count::new(0), speaks: Count::new(0) };

    pipeline::analyze(&mut project, &FakeStt, &voice, &rewriter, false, &|_| {}).unwrap();
    assert_eq!((voice.clones.get(), project.voice_id.as_deref()), (1, Some("voice-1")));

    pipeline::analyze(&mut project, &FakeStt, &voice, &rewriter, false, &|_| {}).unwrap();
    assert_eq!(voice.clones.get(), 1, "an existing clone is kept");
}
