//! Real Whisper + Chatterbox + `claude` CLI, end to end. Slow and needs setup:
//!   python/setup.sh && cargo test --test live_local -- --ignored --nocapture
use lightdub::claude_cli::ClaudeCli;
use lightdub::local::Local;
use lightdub::edl::{self, EditKind};
use lightdub::media::{self, read_wav, secs_to_samples};
use lightdub::player;
use lightdub::pipeline;
use lightdub::project::{Project, Status};
use std::process::Command;

const SCRIPT: &str = "Welcome to this short demo of the dashboard. \
So, um, this is the, the dashboard, uh, where we track every metric. \
You can filter the data by date and by team. \
And then we, we open the settings, uh, to change it.";

#[test]
#[ignore = "needs python/setup.sh, the claude CLI, and macOS `say`; downloads and runs real models"]
fn real_models_replace_the_stuttery_sentences() {
    // LIGHTDUB_KEEP=1 keeps the project folder so it can be opened in the app: `lightdub <folder>`.
    let dir = tempfile::tempdir().unwrap();
    let keep = std::env::var_os("LIGHTDUB_KEEP").is_some();
    let aiff = dir.path().join("speech.aiff");
    assert!(Command::new("say").args(["-v", "Samantha", "-o"]).arg(&aiff).arg(SCRIPT).status().unwrap().success());
    let wav = dir.path().join("speech.wav");
    media::decode_to_wav(&aiff, &wav, 1.0).unwrap();

    let (samples, rate) = read_wav(&wav).unwrap();
    let speech_secs = format!("{:.3}", samples.len() as f64 / rate as f64);
    let ffmpeg = media::ffmpeg_path();
    let ok = Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=duration=30:size=320x240:rate=10", "-i"])
        .arg(&wav)
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-t", &speech_secs])
        .arg(dir.path().join("recording.mp4"))
        .status()
        .unwrap()
        .success();
    assert!(ok);

    let local = Local::new();
    let claude = ClaudeCli::new().expect("claude CLI installed");
    let mut project = Project::new(dir.path());
    let log = |m: &str| eprintln!("[progress] {m}");

    pipeline::analyze(&mut project, &local, &local, &claude, false, &log).unwrap();
    for item in &project.items {
        eprintln!(
            "#{} {:.1}-{:.1}s fix={} | {} | -> {}",
            item.sentence.id, item.sentence.start, item.sentence.end, item.needs_fix, item.sentence.text, item.rewrite
        );
    }
    assert!(project.items.len() >= 3);
    assert!(project.items.iter().any(|i| i.needs_fix), "Claude should flag the um/uh/stutter sentences");

    pipeline::generate(&mut project, &local, &claude, &log).unwrap();
    let kinds: Vec<_> = project.items.iter().map(edl::edit_kind).collect();
    for (item, kind) in project.items.iter().zip(&kinds) {
        eprintln!("#{} {:?} {:?}", item.sentence.id, kind, item.status);
        if *kind == EditKind::Respeak {
            assert!(!matches!(item.status, Status::Pending), "re-spoken sentences get a status");
        }
    }
    let cuts = kinds.iter().filter(|k| **k == EditKind::Cut).count();
    let respoken = project
        .items
        .iter()
        .zip(&kinds)
        .filter(|(i, k)| **k == EditKind::Respeak && matches!(i.status, Status::Generated { .. }))
        .count();
    assert!(cuts + respoken > 0, "at least one fix should have been applied (cut or re-spoken)");

    let out = pipeline::render(&project).unwrap();
    eprintln!("final video: {}", out.display());
    let (original, rate) = read_wav(&project.original_wav()).unwrap();
    let (edited, _) = read_wav(&project.dir.join("dubbed.wav")).unwrap();
    let video_secs = player::probe(&out).unwrap().duration;
    eprintln!("original {:.2}s -> edited {:.2}s (video {:.2}s)", original.len() as f64 / rate as f64, edited.len() as f64 / rate as f64, video_secs);
    if cuts > 0 {
        assert!(edited.len() < original.len(), "cuts shorten the audio");
    }
    assert!((video_secs - edited.len() as f64 / rate as f64).abs() < 0.3, "picture and sound stay the same length");
    if cuts == 0 {
        // Only re-spoken sentences: positions don't shift, so check the untouched parts.
        assert_eq!(edited.len(), original.len());
        let first = project.items.iter().zip(&kinds).find(|(_, k)| **k == EditKind::Respeak).map(|(i, _)| i).unwrap();
        let s = secs_to_samples(first.sentence.start, rate);
        assert_eq!(&edited[..s], &original[..s], "audio before the first replacement is untouched");
    }
    if keep {
        eprintln!("kept project: {}", dir.keep().display());
    }
}
