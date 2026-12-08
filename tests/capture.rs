//! Joining separately recorded video and microphone audio keeps them in sync.
use lightdub::capture::join_capture;
use lightdub::media::{extract_audio, ffmpeg_path, read_wav, write_wav};
use std::path::Path;
use std::process::Command;

const RATE: u32 = 48_000;

/// A 3s video whose first frame is stamped `1000.0`, like a wall-clock recording.
fn wall_clock_video(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("video.mkv");
    let ok = Command::new(ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=duration=3:size=160x120:rate=10"])
        .args(["-output_ts_offset", "1000", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .arg(&path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    path
}

/// 4s of silence with a 0.2s 1kHz beep starting at 0.5s.
fn beep_audio(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("audio.wav");
    let samples: Vec<f32> = (0..RATE as usize * 4)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            if (0.5..0.7).contains(&t) { (t * 1000.0 * std::f32::consts::TAU).sin() * 0.5 } else { 0.0 }
        })
        .collect();
    write_wav(&path, &samples, RATE).unwrap();
    path
}

/// When the beep starts in the joined file, in seconds.
fn beep_onset(video: &Path, dir: &Path) -> f64 {
    let wav = dir.join("check.wav");
    extract_audio(video, &wav, None).unwrap();
    let (samples, rate) = read_wav(&wav).unwrap();
    let win = (rate / 100) as usize;
    let at = samples.chunks_exact(win).position(|w| (w.iter().map(|s| s * s).sum::<f32>() / win as f32).sqrt() > 0.05);
    at.expect("the beep is in the joined audio") as f64 * 0.01
}

#[test]
fn audio_that_started_after_the_first_frame_is_delayed_to_match() {
    let dir = tempfile::tempdir().unwrap();
    let (video, audio) = (wall_clock_video(dir.path()), beep_audio(dir.path()));
    let out = dir.path().join("joined.mp4");
    // The microphone's first sample is 0.5s after the first video frame.
    join_capture(&video, &audio, 1000.5, &out).unwrap();
    let onset = beep_onset(&out, dir.path());
    assert!((onset - 1.0).abs() < 0.06, "beep at 0.5s in the audio + 0.5s delay = 1.0s, got {onset:.2}");
}

#[test]
fn audio_that_started_before_the_first_frame_is_trimmed_to_match() {
    let dir = tempfile::tempdir().unwrap();
    let (video, audio) = (wall_clock_video(dir.path()), beep_audio(dir.path()));
    let out = dir.path().join("joined.mp4");
    // The microphone began 0.2s before the first frame, so its first 0.2s is dropped.
    join_capture(&video, &audio, 999.8, &out).unwrap();
    let onset = beep_onset(&out, dir.path());
    assert!((onset - 0.3).abs() < 0.06, "beep at 0.5s - 0.2s trimmed = 0.3s, got {onset:.2}");
}

#[test]
fn the_joined_file_has_the_video_untouched_and_both_streams() {
    let dir = tempfile::tempdir().unwrap();
    let (video, audio) = (wall_clock_video(dir.path()), beep_audio(dir.path()));
    let out = dir.path().join("joined.mp4");
    join_capture(&video, &audio, 1000.0, &out).unwrap();
    let info = lightdub::player::probe(&out).unwrap();
    assert_eq!((info.width, info.height), (160, 120));
    assert!((info.duration - 3.0).abs() < 0.5, "video keeps its length: {}", info.duration);
    let wav = dir.path().join("a.wav");
    extract_audio(&out, &wav, None).unwrap();
    assert!(read_wav(&wav).is_ok(), "the joined file has an audio track");
}
