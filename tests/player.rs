use lightdub::media::ffmpeg_path;
use lightdub::player::{self, PREVIEW_FPS};
use std::process::Command;

fn make_video(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("v.mp4");
    let ok = Command::new(ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=duration=3:size=320x240:rate=10"])
        .args(["-f", "lavfi", "-i", "sine=duration=3", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"])
        .arg(&path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    path
}

#[test]
fn probe_grab_and_stream_a_real_video() {
    let dir = tempfile::tempdir().unwrap();
    let video = make_video(dir.path());

    let info = player::probe(&video).unwrap();
    assert_eq!((info.width, info.height), (320, 240));
    assert!((info.duration - 3.0).abs() < 0.2);

    let size = info.preview_size();
    let still = player::grab_frame(&video, 1.5, size).unwrap();
    assert_eq!(still.len(), 320 * 240 * 4);
    assert!(still.iter().any(|&b| b != 0), "frame has picture content");

    // Streaming from 1.0s yields ~2s of frames at PREVIEW_FPS, in order.
    let stream = player::stream_frames(&video, 1.0, size).unwrap();
    let frames: Vec<_> = stream.rx.iter().collect();
    let expected = (2.0 * PREVIEW_FPS) as i64;
    assert!((frames.len() as i64 - expected).abs() <= 3, "got {} frames", frames.len());
    assert!(frames.iter().enumerate().all(|(i, f)| f.idx == i as u64 && f.rgba.len() == 320 * 240 * 4));
}

#[test]
fn dropping_the_stream_stops_decoding() {
    let dir = tempfile::tempdir().unwrap();
    let video = make_video(dir.path());
    let size = player::probe(&video).unwrap().preview_size();
    let stream = player::stream_frames(&video, 0.0, size).unwrap();
    let _first = stream.rx.recv().unwrap();
    drop(stream); // must kill ffmpeg and not hang
}
