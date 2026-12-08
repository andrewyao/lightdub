use anyhow::{Result, bail};
use lightdub::{
    media, pipeline, player,
    project::{EditMode, Item, Project, Section, SectionStatus},
    sections::{self, Event, Outline},
    services::{ReviewInput, ReviewResult, Rewriter, Transcriber, Voice},
    timeline::Plan,
    transcript::{Sentence, Word},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

fn section(id: usize, start: f64, end: f64, text: &str) -> Section {
    Section {
        id,
        first_sentence: id,
        last_sentence: id,
        start,
        end,
        title: format!("Topic {}", id + 1),
        text: text.into(),
        revision: 0,
        previous_text: vec![],
        status: SectionStatus::Pending,
    }
}
fn sentence(id: usize, start: f64, end: f64) -> Item {
    Item::new(Sentence {
        id,
        text: format!("Original sentence number {id}."),
        start,
        end,
        word_count: 4,
        heuristic_flags: vec![],
        words: vec![],
    })
}
fn project(dir: &Path) -> Project {
    let mut p = Project::new_workflow(dir);
    p.duration = 6.0;
    p.items = vec![sentence(0, 0.0, 2.8), sentence(1, 3.2, 6.0)];
    p.sections = vec![
        section(0, 0.0, 3.0, "Welcome to the dashboard."),
        section(1, 3.0, 6.0, "Here are the settings."),
    ];
    p.voice_id = Some("test-voice".into());
    std::fs::create_dir_all(p.cache_dir()).unwrap();
    let samples: Vec<_> = (0..media::SAMPLE_RATE as usize * 6)
        .map(|i| (i as f32 * 0.06).sin() * 0.2)
        .collect();
    media::write_wav(&p.original_wav(), &samples, media::SAMPLE_RATE).unwrap();
    p.source_peaks = media::wav_peaks(&p.original_wav(), 4000).unwrap();
    p
}
struct Writer;
impl Rewriter for Writer {
    fn review(&self, _: &[ReviewInput]) -> Result<Vec<ReviewResult>> {
        panic!("initial path must not review")
    }
    fn narrate(&self, _: &str, _: usize) -> Result<String> {
        panic!("whole-narration path is not used")
    }
    fn shorten(&self, _: &str, _: &str, _: usize) -> Result<String> {
        Ok("Short version.".into())
    }
    fn structured(&self, prompt: &str, _: &Value) -> Result<Value> {
        if prompt.starts_with("Create") {
            Ok(
                json!({"sections":[{"title":"Introduction","first_sentence":0,"last_sentence":0},{"title":"Settings","first_sentence":1,"last_sentence":1}]}),
            )
        } else {
            Ok(
                json!({"sections":[{"id":0,"text":"Welcome to the dashboard."},{"id":1,"text":"Here are the settings."}]}),
            )
        }
    }
}
struct Tone {
    calls: AtomicUsize,
}
impl Voice for Tone {
    fn clone_voice(&self, _: &str, _: &Path) -> Result<String> {
        Ok("test-voice".into())
    }
    fn speak(
        &self,
        _: &str,
        text: &str,
        _: Option<&str>,
        _: Option<&str>,
        out: &Path,
    ) -> Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let count =
            (text.split_whitespace().count() as f64 * 0.25 * media::SAMPLE_RATE as f64) as usize;
        media::write_wav(
            out,
            &(0..count)
                .map(|i| (i as f32 * 0.1).sin() * 0.2)
                .collect::<Vec<_>>(),
            media::SAMPLE_RATE,
        )
    }
    fn delete_voice(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

#[test]
fn outline_must_cover_the_source_once_in_order_and_uses_fixed_midpoints() {
    let d = tempfile::tempdir().unwrap();
    let p = project(d.path());
    let outline = || {
        vec![
            Outline {
                title: "One".into(),
                first_sentence: 0,
                last_sentence: 0,
            },
            Outline {
                title: "Two".into(),
                first_sentence: 1,
                last_sentence: 1,
            },
        ]
    };
    let mapped = sections::map_outline(&p, outline()).unwrap();
    assert_eq!(
        (
            mapped[0].start,
            mapped[0].end,
            mapped[1].start,
            mapped[1].end
        ),
        (0.0, 3.0, 3.0, 6.0)
    );
    let mut bad = outline();
    bad.reverse();
    assert!(sections::map_outline(&p, bad).is_err());
    let mut bad = outline();
    bad[1].first_sentence = 0;
    assert!(sections::map_outline(&p, bad).is_err());
    assert!(sections::map_outline(&p, vec![outline()[0].clone()]).is_err());
    let script = sections::rewrite(&p, &Writer, &AtomicBool::new(false)).unwrap();
    assert_eq!(script.len(), 2);
    assert!(!script[0].text.is_empty());
}

#[test]
fn expanded_syllables_are_corrected_before_transcript_review() {
    struct ExpandingWriter {
        corrections: AtomicUsize,
        refuse: bool,
    }
    impl Rewriter for ExpandingWriter {
        fn review(&self, _: &[ReviewInput]) -> Result<Vec<ReviewResult>> { unreachable!() }
        fn narrate(&self, _: &str, _: usize) -> Result<String> { unreachable!() }
        fn shorten(&self, _: &str, _: &str, _: usize) -> Result<String> { unreachable!() }
        fn structured(&self, prompt: &str, schema: &Value) -> Result<Value> {
            if prompt.starts_with("Create") { return Writer.structured(prompt, schema); }
            // Same word count as the source, but substantially more syllables.
            let expanded = "Organizational interoperability institutionalization internationalization.";
            if prompt.starts_with("Shorten") {
                self.corrections.fetch_add(1, Ordering::SeqCst);
                let input: Vec<Value> = serde_json::from_str(prompt.split_once(". Sections: ").unwrap().1)?;
                return Ok(json!({"sections":[{"id":input[0]["id"],"text":if self.refuse { expanded } else { "Here are the settings." }}]}));
            }
            let input: Vec<Value> = serde_json::from_str(prompt.split_once(". Sections: ").unwrap().1)?;
            assert!(input.iter().all(|s| s["max_estimated_syllables"].as_u64().unwrap() > 0 && s["duration_seconds"].as_f64().unwrap() > 0.0));
            Ok(json!({"sections":[{"id":0,"text":expanded},{"id":1,"text":"Here are the settings."}]}))
        }
    }
    let d = tempfile::tempdir().unwrap();
    let p = project(d.path());
    let writer = ExpandingWriter { corrections: AtomicUsize::new(0), refuse: false };
    let script = sections::rewrite(&p, &writer, &AtomicBool::new(false)).unwrap();
    assert_eq!(writer.corrections.load(Ordering::SeqCst), 1);
    assert_eq!(script[0].text, "Here are the settings.");
    assert!(script.iter().all(|s| s.status == SectionStatus::Pending));
    let refusing = ExpandingWriter { corrections: AtomicUsize::new(0), refuse: true };
    assert!(sections::rewrite(&p, &refusing, &AtomicBool::new(false)).unwrap_err().to_string().contains("syllable budget"));
    assert_eq!(refusing.corrections.load(Ordering::SeqCst), 2);
}

#[test]
fn a_ready_section_is_published_while_the_next_voice_request_is_still_running() {
    struct Gate {
        release: Mutex<mpsc::Receiver<()>>,
        calls: AtomicUsize,
        peak: AtomicUsize,
        active: AtomicUsize,
    }
    impl Voice for Gate {
        fn concurrency(&self) -> usize {
            2
        }
        fn clone_voice(&self, _: &str, _: &Path) -> Result<String> {
            unreachable!()
        }
        fn delete_voice(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn speak(
            &self,
            _: &str,
            text: &str,
            _: Option<&str>,
            _: Option<&str>,
            out: &Path,
        ) -> Result<()> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let n = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(n, Ordering::SeqCst);
            if text.starts_with("Here") {
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))?;
            } else {
                let start = std::time::Instant::now();
                while self.peak.load(Ordering::SeqCst) < 2 {
                    anyhow::ensure!(
                        start.elapsed() < Duration::from_secs(3),
                        "requests did not overlap"
                    );
                    std::thread::yield_now();
                }
            }
            let tone = Tone {
                calls: AtomicUsize::new(0),
            };
            tone.speak("", text, None, None, out)?;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        }
    }
    let d = tempfile::tempdir().unwrap();
    let p = project(d.path());
    let (tx, rx) = mpsc::channel();
    let voice = Gate {
        release: Mutex::new(rx),
        calls: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
        active: AtomicUsize::new(0),
    };
    let shown = Mutex::new(p.clone());
    sections::run(
        &p,
        None,
        &voice,
        &Writer,
        &AtomicBool::new(false),
        &|event| {
            let first = matches!(&event,Event::Completed(s) if s.id==0 && s.ready());
            event.apply(&mut shown.lock().unwrap());
            if first {
                let shown = shown.lock().unwrap();
                assert_eq!(shown.word_progress(), (4, 8));
                assert_eq!(voice.active.load(Ordering::SeqCst), 1);
                tx.send(()).unwrap();
            }
        },
    )
    .unwrap();
    assert!(shown.lock().unwrap().regenerated_ready());
    assert_eq!(voice.peak.load(Ordering::SeqCst), 2);
}

#[test]
fn edits_reject_stale_audio_and_progress_counts_only_current_ready_words() {
    let d = tempfile::tempdir().unwrap();
    let mut p = project(d.path());
    let voice = Tone {
        calls: AtomicUsize::new(0),
    };
    let old = sections::synthesize(
        &p,
        p.sections[0].clone(),
        "test-voice",
        &voice,
        &Writer,
        &AtomicBool::new(false),
    )
    .unwrap();
    p.sections[0].edit("A different sentence.".into());
    assert!(!Event::Completed(old).apply(&mut p));
    assert_eq!(p.word_progress(), (0, 7));
    assert!(matches!(p.sections[0].status, SectionStatus::Pending));
}

#[test]
fn fitting_preserves_reviewed_text_and_reopen_resumes_without_repeating_ready_audio() {
    let d = tempfile::tempdir().unwrap();
    let mut p = project(d.path());
    p.sections[0].text="one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen".into();
    let voice = Tone {
        calls: AtomicUsize::new(0),
    };
    let error = sections::synthesize(
        &p,
        p.sections[0].clone(),
        "test-voice",
        &voice,
        &Writer,
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(error.to_string().contains("shorten its text and retry"));
    assert_eq!(voice.calls.load(Ordering::SeqCst), 1);
    assert!(p.sections[0].text.starts_with("one two three"));
    assert!(p.sections[0].previous_text.is_empty());
    p.sections[0].edit("Short version.".into());
    let result = sections::synthesize(
        &p, p.sections[0].clone(), "test-voice", &voice, &Writer, &AtomicBool::new(false),
    ).unwrap();
    assert_eq!(result.text, "Short version.");
    assert_eq!((result.start, result.end), (0.0, 3.0));
    assert_eq!(p.sections[1].text, "Here are the settings.");
    Event::Completed(result).apply(&mut p);
    p.sections[1].status = SectionStatus::Generating;
    p.save().unwrap();
    let restored = Project::load(d.path()).unwrap();
    assert!(restored.sections[0].ready());
    assert_eq!(restored.sections[1].status, SectionStatus::Pending);
    let before = voice.calls.load(Ordering::SeqCst);
    sections::run(
        &restored,
        None,
        &voice,
        &Writer,
        &AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    assert_eq!(voice.calls.load(Ordering::SeqCst), before + 1);
}

#[test]
fn failed_section_does_not_stop_others_or_allow_partial_export() {
    struct Failure(Tone);
    impl Voice for Failure {
        fn clone_voice(&self, _: &str, _: &Path) -> Result<String> {
            unreachable!()
        }
        fn delete_voice(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn speak(
            &self,
            v: &str,
            t: &str,
            p: Option<&str>,
            n: Option<&str>,
            o: &Path,
        ) -> Result<()> {
            if t.starts_with("Welcome") {
                bail!("provider failed");
            }
            self.0.speak(v, t, p, n, o)
        }
    }
    let d = tempfile::tempdir().unwrap();
    let mut p = project(d.path());
    p.mode = EditMode::Full;
    let shown = Mutex::new(p.clone());
    sections::run(
        &p,
        None,
        &Failure(Tone {
            calls: AtomicUsize::new(0),
        }),
        &Writer,
        &AtomicBool::new(false),
        &|e| {
            e.apply(&mut shown.lock().unwrap());
        },
    )
    .unwrap();
    let p = shown.lock().unwrap();
    assert!(!p.sections[0].ready());
    assert!(p.sections[1].ready());
    assert!(!p.exportable());
    assert!(lightdub::timeline::export(&p).is_err());
    let plan = Plan::new(&p, false);
    assert_eq!(plan.ready_until(0.0), 0.0);
    assert_eq!(plan.ready_until(3.0), 6.0);
}

#[test]
fn cancel_preserves_completed_sections_and_does_not_schedule_more_work() {
    let d = tempfile::tempdir().unwrap();
    let p = project(d.path());
    let voice = Tone {
        calls: AtomicUsize::new(0),
    };
    let cancel = AtomicBool::new(false);
    let shown = Mutex::new(p.clone());
    sections::run(&p, None, &voice, &Writer, &cancel, &|e| {
        if matches!(&e,Event::Completed(s) if s.ready()) {
            cancel.store(true, Ordering::Relaxed);
        }
        e.apply(&mut shown.lock().unwrap());
    })
    .unwrap();
    assert_eq!(voice.calls.load(Ordering::SeqCst), 1);
    assert!(shown.lock().unwrap().sections[0].ready());
}

fn video(p: &Project) {
    assert!(
        std::process::Command::new(media::ffmpeg_path())
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=6:size=640x360:rate=10",
                "-i"
            ])
            .arg(p.original_wav())
            .args([
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest"
            ])
            .arg(p.video())
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn both_exports_keep_video_duration_and_initial_export_requires_no_synthesis() {
    let d = tempfile::tempdir().unwrap();
    let mut p = project(d.path());
    video(&p);
    p.mutes = vec![lightdub::project::Mute {
        sentence: 0,
        word: 0,
        start: 0.5,
        end: 0.8,
        restored: false,
    }];
    let initial = lightdub::timeline::export(&p).unwrap();
    assert!(initial.ends_with("initial.mp4"));
    assert!((player::probe(&initial).unwrap().duration - 6.0).abs() < 0.1);
    let preview = Plan::new(&p, false).read(0.0, 1.0).unwrap();
    let saved = media::read_wav_range(&p.cache_dir().join("initial-export.wav"), 0.0, 1.0).unwrap();
    assert!(
        preview
            .iter()
            .zip(saved)
            .all(|(a, b)| (a - b).abs() < 0.00004)
    );
    assert!(
        preview[media::secs_to_samples(0.51, media::SAMPLE_RATE)
            ..media::secs_to_samples(0.79, media::SAMPLE_RATE)]
            .iter()
            .all(|x| *x == 0.0)
    );
    let original = media::read_wav_range(&p.original_wav(), 0.0, 1.0).unwrap();
    assert_eq!(&preview[..1000], &original[..1000]);
    let voice = Tone {
        calls: AtomicUsize::new(0),
    };
    for i in 0..p.sections.len() {
        p.sections[i] = sections::synthesize(
            &p,
            p.sections[i].clone(),
            "test-voice",
            &voice,
            &Writer,
            &AtomicBool::new(false),
        )
        .unwrap();
    }
    p.mode = EditMode::Full;
    let regenerated = lightdub::timeline::export(&p).unwrap();
    assert!(regenerated.ends_with("regenerated.mp4"));
    assert!(initial.exists());
    assert!((player::probe(&regenerated).unwrap().duration - 6.0).abs() < 0.1);
    if std::env::var_os("LIGHTDUB_SECTION_FIXTURE").is_some() {
        p.sections[1].status = SectionStatus::Pending;
        p.save().unwrap();
        eprintln!("UI fixture: {}", d.keep().display());
    }
}

#[test]
fn initial_analysis_does_not_need_a_rewriter_or_voice_and_preserves_real_words() {
    struct Stt;
    impl Transcriber for Stt {
        fn transcribe(&self, _: &Path) -> Result<Vec<Word>> {
            Ok(vec![
                Word {
                    text: "Welcome".into(),
                    start: 0.1,
                    end: 0.4,
                    anchor: None,
                },
                Word {
                    text: "um".into(),
                    start: 0.6,
                    end: 0.9,
                    anchor: Some(0.75),
                },
                Word {
                    text: "team.".into(),
                    start: 1.1,
                    end: 1.5,
                    anchor: None,
                },
            ])
        }
    }
    let d = tempfile::tempdir().unwrap();
    let mut p = project(d.path());
    p.sections.clear();
    let mut samples = vec![0.0; media::SAMPLE_RATE as usize * 6];
    for (a, b) in [(0.1, 0.4), (0.6, 0.9), (1.1, 1.5)] {
        for (i, s) in samples
            .iter_mut()
            .enumerate()
            .take(media::secs_to_samples(b, media::SAMPLE_RATE))
            .skip(media::secs_to_samples(a, media::SAMPLE_RATE))
        {
            *s = (i as f32 * 0.06).sin() * 0.2;
        }
    }
    media::write_wav(&p.original_wav(), &samples, media::SAMPLE_RATE).unwrap();
    video(&p);
    pipeline::analyze_initial(&mut p, None, &Stt, false, &|_| {}).unwrap();
    assert_eq!(p.mutes.len(), 1);
    assert!(p.mutes[0].start >= 0.4 && p.mutes[0].end <= 1.1);
    assert!(p.items.iter().all(|i| !i.approved && i.rewrite.is_empty()));
    assert!(p.exportable());
    assert_eq!(p.duration, 6.0);
}

#[test]
fn ten_twenty_and_forty_minute_audio_is_read_in_bounded_windows() {
    use std::io::{Seek, SeekFrom, Write};
    let d = tempfile::tempdir().unwrap();
    for minutes in [10, 20, 40] {
        let mut p = Project::new_workflow(d.path());
        p.duration = minutes as f64 * 60.0;
        media::write_wav(&p.original_wav(), &[], media::SAMPLE_RATE).unwrap();
        let bytes = (p.duration * media::SAMPLE_RATE as f64 * 2.0) as u32;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(p.original_wav())
            .unwrap();
        f.set_len(bytes as u64 + 44).unwrap();
        f.seek(SeekFrom::Start(4)).unwrap();
        f.write_all(&(bytes + 36).to_le_bytes()).unwrap();
        f.seek(SeekFrom::Start(40)).unwrap();
        f.write_all(&bytes.to_le_bytes()).unwrap();
        drop(f);
        let window = Plan::new(&p, false).read(p.duration - 1.0, 1.0).unwrap();
        assert_eq!(window.len(), media::SAMPLE_RATE as usize);
    }
}

#[test]
fn long_rewrites_are_batched_and_reject_duplicate_results() {
    struct Batched {
        batches: Mutex<Vec<usize>>,
        duplicate: bool,
    }
    impl Rewriter for Batched {
        fn review(&self, _: &[ReviewInput]) -> Result<Vec<ReviewResult>> {
            unreachable!()
        }
        fn narrate(&self, _: &str, _: usize) -> Result<String> {
            unreachable!()
        }
        fn shorten(&self, _: &str, _: &str, _: usize) -> Result<String> {
            unreachable!()
        }
        fn structured(&self, prompt: &str, _: &Value) -> Result<Value> {
            if prompt.starts_with("Create") {
                return Ok(
                    json!({"sections":(0..40).map(|i|json!({"title":format!("Topic {i}"),"first_sentence":i*5,"last_sentence":i*5+4})).collect::<Vec<_>>()}),
                );
            }
            let input: Vec<Value> =
                serde_json::from_str(prompt.split_once(". Sections: ").unwrap().1)?;
            assert!(input.len() <= 4);
            assert!(
                input
                    .iter()
                    .map(|s| s["source"].as_str().unwrap().split_whitespace().count())
                    .sum::<usize>()
                    <= 1500
            );
            self.batches.lock().unwrap().push(input.len());
            let sections:Vec<_> = input.iter().map(|s|json!({"id":if self.duplicate {input[0]["id"].clone()} else {s["id"].clone()},"text":"A professional explanation."})).collect();
            Ok(json!({"sections":sections}))
        }
    }
    let mut p = Project::new_workflow(Path::new("."));
    p.duration = 2400.0;
    p.items = (0..200)
        .map(|id| {
            let mut item = sentence(id, id as f64 * 12.0, (id + 1) as f64 * 12.0);
            item.sentence.text = std::iter::repeat_n("word", 60)
                .collect::<Vec<_>>()
                .join(" ");
            item
        })
        .collect();
    let writer = Batched {
        batches: Mutex::new(Vec::new()),
        duplicate: false,
    };
    let script = sections::rewrite(&p, &writer, &AtomicBool::new(false)).unwrap();
    assert_eq!(script.len(), 40);
    assert_eq!(writer.batches.lock().unwrap().len(), 10);
    assert_eq!(script.last().unwrap().end, 2400.0);
    assert!(
        sections::rewrite(
            &p,
            &Batched {
                batches: Mutex::new(Vec::new()),
                duplicate: true
            },
            &AtomicBool::new(false)
        )
        .is_err()
    );
}

#[test]
fn completion_never_says_one_hundred_percent_with_an_empty_pending_section() {
    let d = tempfile::tempdir().unwrap();
    let mut p = project(d.path());
    p.sections[0].status = SectionStatus::Ready {
        wav: p.original_wav(),
        peaks: vec![],
        speed: 1.0,
    };
    p.sections[1].edit(String::new());
    assert_eq!(p.word_progress(), (4, 4));
    assert_eq!(p.completion_percent(), 99);
    assert!(!p.regenerated_ready());
}

#[test]
fn adjacent_fillers_have_independent_nonoverlapping_mutes() {
    let words = vec![
        Word {
            text: "um".into(),
            start: 1.0,
            end: 1.3,
            anchor: Some(1.15),
        },
        Word {
            text: "uh".into(),
            start: 1.3,
            end: 1.6,
            anchor: Some(1.45),
        },
    ];
    let item = Item::new(Sentence {
        id: 0,
        text: "um uh".into(),
        start: 1.0,
        end: 1.6,
        word_count: 2,
        heuristic_flags: vec![],
        words,
    });
    let flags: Vec<_> = (0..300).map(|i| (100..160).contains(&i)).collect();
    let speech = lightdub::speech::SpeechMap::from_flags(&flags);
    let mutes = lightdub::edl::filler_mutes(&[item], &speech, 3.0);
    assert_eq!(mutes.len(), 2);
    assert!(mutes[0].end <= mutes[1].start + 0.00001);
}

struct TwoSentences;
impl Voice for TwoSentences {
    fn clone_voice(&self, _: &str, _: &Path) -> Result<String> {
        Ok("test-voice".into())
    }
    fn speak(&self, _: &str, _: &str, _: Option<&str>, _: Option<&str>, out: &Path) -> Result<()> {
        let rate = media::SAMPLE_RATE as usize;
        let tone = |n: usize| (0..n).map(|i| (i as f32 * 0.1).sin() * 0.2 + 0.2);
        let mut samples: Vec<f32> = tone(rate * 4 / 5).collect();
        samples.extend(vec![0.0; rate / 2]);
        samples.extend(tone(rate * 4 / 5));
        media::write_wav(out, &samples, media::SAMPLE_RATE)
    }
    fn delete_voice(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

fn narrated(p: &lightdub::project::Project) -> Vec<f32> {
    let section = sections::synthesize(p, p.sections[0].clone(), "test-voice", &TwoSentences, &Writer, &AtomicBool::new(false)).unwrap();
    let SectionStatus::Ready { wav, .. } = &section.status else { panic!("not ready") };
    let samples = media::read_wav(wav).unwrap().0;
    assert_eq!(samples.len(), 3 * media::SAMPLE_RATE as usize);
    samples
}

fn is_silent(samples: &[f32], from: f64, to: f64) -> bool {
    let rate = media::SAMPLE_RATE as f64;
    samples[(from * rate) as usize..(to * rate) as usize].iter().all(|x| *x == 0.0)
}

#[test]
fn narration_pauses_move_onto_the_still_part_of_the_video() {
    let d = tempfile::tempdir().unwrap();
    let mut p = project(d.path());
    // The 3s slot is busy for its first second, still for 1.1s, then busy again.
    p.motion = [vec![90u8; 10], vec![0; 11], vec![90; 9]].concat();
    let samples = narrated(&p);
    assert!(!is_silent(&samples, 0.0, 0.5), "first sentence starts with the first movement");
    assert!(is_silent(&samples, 1.15, 1.85), "the still part of the video is silent");
    assert!(!is_silent(&samples, 2.8, 2.95), "second sentence lands on the later movement");
}

#[test]
fn narration_starts_immediately_when_nothing_tells_where_to_pause() {
    let d = tempfile::tempdir().unwrap();
    let mut p = project(d.path());
    let unmeasured = narrated(&p);
    assert!(!is_silent(&unmeasured, 0.0, 0.5));
    assert!(is_silent(&unmeasured, 2.3, 3.0));
    p.motion = vec![0; 60];
    assert_eq!(narrated(&p), unmeasured, "a perfectly still video changes nothing");
}

struct Provider {
    identity: &'static str,
    cloned_from: Mutex<Vec<Vec<u8>>>,
    spoken_with: Mutex<Vec<String>>,
}
impl Provider {
    fn new(identity: &'static str) -> Self {
        Self { identity, cloned_from: Mutex::new(vec![]), spoken_with: Mutex::new(vec![]) }
    }
}
impl Voice for Provider {
    fn cache_identity(&self) -> String {
        self.identity.into()
    }
    fn clone_voice(&self, _: &str, sample: &Path) -> Result<String> {
        self.cloned_from.lock().unwrap().push(std::fs::read(sample)?);
        Ok("fresh-clone".into())
    }
    fn speak(&self, id: &str, text: &str, prev: Option<&str>, next: Option<&str>, out: &Path) -> Result<()> {
        self.spoken_with.lock().unwrap().push(id.into());
        Tone { calls: AtomicUsize::new(0) }.speak(id, text, prev, next, out)
    }
    fn delete_voice(&self, _: &str) -> Result<()> {
        Ok(())
    }
}

fn saved(ids: &[(&str, &str)]) -> lightdub::voices::SavedVoice {
    lightdub::voices::SavedVoice {
        name: "Narrator".into(),
        ids: ids.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
    }
}

fn generate(p: &Project, voice: &Provider) -> Project {
    let shown = Mutex::new(p.clone());
    sections::run(p, None, voice, &Writer, &AtomicBool::new(false), &|e| {
        e.apply(&mut shown.lock().unwrap());
    })
    .unwrap();
    shown.into_inner().unwrap()
}

#[test]
fn a_saved_voice_with_an_id_for_this_provider_is_spoken_without_cloning_again() {
    let d = tempfile::tempdir().unwrap();
    let clip = d.path().join("saved.wav");
    std::fs::write(&clip, b"saved clip").unwrap();
    let mut p = project(d.path());
    p.choose_voice(Some((saved(&[("elevenlabs-test", "remote-123")]), &clip))).unwrap();
    let voice = Provider::new("elevenlabs-test");

    let done = generate(&p, &voice);

    assert!(voice.cloned_from.lock().unwrap().is_empty(), "no new remote voice is created");
    assert!(voice.spoken_with.lock().unwrap().iter().all(|id| id == "remote-123"));
    assert_eq!(done.voice_id.as_deref(), Some("remote-123"));
    assert!(done.regenerated_ready());
}

#[test]
fn a_saved_voice_without_an_id_is_cloned_from_its_own_clip_not_the_recording() {
    let d = tempfile::tempdir().unwrap();
    let clip = d.path().join("saved.wav");
    std::fs::write(&clip, b"saved clip").unwrap();
    let mut p = project(d.path());
    p.choose_voice(Some((saved(&[]), &clip))).unwrap();
    let voice = Provider::new("chatterbox-test");

    generate(&p, &voice);

    assert_eq!(*voice.cloned_from.lock().unwrap(), vec![b"saved clip".to_vec()]);
    assert_eq!(std::fs::read(p.voice_reference()).unwrap(), b"saved clip", "the recording does not overwrite it");
}

#[test]
fn going_back_to_the_recording_clones_from_the_recording_again() {
    let d = tempfile::tempdir().unwrap();
    let clip = d.path().join("saved.wav");
    std::fs::write(&clip, b"saved clip").unwrap();
    let mut p = project(d.path());
    p.choose_voice(Some((saved(&[]), &clip))).unwrap();
    p.choose_voice(None).unwrap();
    let voice = Provider::new("chatterbox-test");

    generate(&p, &voice);

    let cloned = voice.cloned_from.lock().unwrap();
    assert_eq!(cloned.len(), 1);
    assert_ne!(cloned[0], b"saved clip".to_vec());
    assert!(p.saved_voice.is_none());
}
