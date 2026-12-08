//! Real Whisper + aligner on a saved project's audio: do filler cuts land on the sound, and
//! never touch a word that stays?
//!   LIGHTDUB_PROJECT=~/Movies/lightdub/rec-123 cargo test --test live_cuts -- --ignored --nocapture
use lightdub::edl::{self, Cut};
use lightdub::local::Local;
use lightdub::media::read_wav;
use lightdub::project::{Item, Project};
use lightdub::services::Transcriber;
use lightdub::speech::SpeechMap;
use lightdub::transcript::{is_filler, split_sentences};
use std::path::PathBuf;

#[test]
#[ignore = "runs Whisper and the aligner on a saved project's audio"]
fn filler_cuts_land_on_the_sound_and_spare_every_other_word() {
    let Some(dir) = std::env::var_os("LIGHTDUB_PROJECT").map(PathBuf::from) else {
        eprintln!("set LIGHTDUB_PROJECT to a project folder");
        return;
    };
    let project = Project::load(&dir).unwrap();
    let words = Local::new().transcribe(&project.original_wav()).unwrap();
    let anchored = words.iter().filter(|w| w.anchor.is_some()).count();
    eprintln!("{} words, {anchored} with an aligned anchor", words.len());
    assert!(anchored * 10 >= words.len() * 9, "the aligner should place nearly every word");

    let items: Vec<Item> = split_sentences(&words)
        .into_iter()
        .map(Item::new)
        .collect();
    let (audio, rate) = read_wav(&project.original_wav()).unwrap();
    let speech = SpeechMap::new(&audio, rate);
    let duration = audio.len() as f64 / rate as f64;
    let cuts: Vec<Cut> = edl::cuts_for(&items, 30.0, duration, true, Some(&speech));

    let mut fillers = 0;
    for w in words.iter().filter(|w| is_filler(&w.text)) {
        fillers += 1;
        let a = w.anchor.expect("fillers are aligned");
        // Cut if either estimate of where the filler is falls inside a cut.
        let cut = cuts.iter().find(|c| (a >= c.start && a <= c.end) || (w.end >= c.start && w.start <= c.end));
        eprintln!(
            "filler {:5} whisper {:6.2}-{:6.2}  anchor {a:6.2}  -> cut {}",
            w.text,
            w.start,
            w.end,
            cut.map_or("NONE".into(), |c| format!("{:6.2}-{:6.2} ({:.2}s)", c.start, c.end, c.end - c.start))
        );
        assert!(cut.is_some(), "the filler at {a:.2}s is cut");
    }
    assert!(fillers > 0, "this recording has fillers to check");

    for w in words.iter().filter(|w| !is_filler(&w.text)) {
        let p = w.point();
        assert!(!cuts.iter().any(|c| p > c.start && p < c.end), "the word {:?} at {p:.2}s is inside a cut", w.text);
    }
    let removed: f64 = cuts.iter().map(|c| c.end - c.start).sum();
    eprintln!("{fillers} fillers cut, {removed:.2}s removed in total, no other word touched");
}
