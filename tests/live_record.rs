//! Records 6 seconds with the real recorder (screen + microphone) and checks that no audio was lost.
//! Needs screen and microphone permission and an awake display:
//!   cargo test --test live_record -- --ignored --nocapture
use lightdub::capture::{Recorder, list_devices};
use lightdub::media::ffmpeg_path;
use std::process::Command;
use std::time::Duration;

fn seconds(path: &std::path::Path, extra: &[&str]) -> f64 {
    let wav = path.with_extension("check.wav");
    let ok = Command::new(ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(path)
        .args(["-vn", "-ac", "1"])
        .args(extra)
        .arg(&wav)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let (samples, rate) = lightdub::media::read_wav(&wav).unwrap();
    samples.len() as f64 / rate as f64
}

#[test]
#[ignore = "records the screen and microphone for real"]
fn recording_keeps_every_audio_sample() {
    let devices = list_devices().unwrap();
    let (screen, mic) = (devices.screens.first().expect("a screen is listed (is the display awake?)"), devices.mics.get(lightdub::capture::default_mic(&devices.mics)).expect("a microphone"));
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("recording.mp4");

    let recorder = Recorder::start(screen, mic, &out).unwrap();
    std::thread::sleep(Duration::from_secs(6));
    recorder.stop().unwrap();

    let video = lightdub::player::probe(&out).unwrap().duration;
    // Plain decode, no gap filling: this is the number of samples that were actually recorded.
    let recorded = seconds(&out, &[]);
    eprintln!("video {video:.2}s, audio samples {recorded:.2}s ({:.0}%)", 100.0 * recorded / video);
    assert!(recorded / video > 0.97, "audio samples were dropped during recording");
}
