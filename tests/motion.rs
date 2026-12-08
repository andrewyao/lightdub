use lightdub::{media, motion};
use std::process::Command;

#[test]
fn a_still_screen_scores_zero_and_a_changing_one_scores_high() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("v.mp4");
    let status = Command::new(media::ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "lavfi", "-i", "color=c=black:s=320x180:r=10:d=2"])
        .args(["-f", "lavfi", "-i", "testsrc=s=320x180:r=10:d=2"])
        .args(["-filter_complex", "[0][1]concat=n=2:v=1:a=0", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .arg(&video)
        .status()
        .unwrap();
    assert!(status.success());
    let scores = motion::analyze(&video).unwrap();
    assert!((38..=42).contains(&scores.len()), "{}", scores.len());
    assert!(scores[..19].iter().all(|s| *s == 0), "still frames: {:?}", &scores[..19]);
    assert!(scores[21..35].iter().all(|s| *s > 0), "moving frames: {:?}", &scores[21..35]);
    assert!(scores[20] >= 90, "a cut to a different picture is near the maximum: {}", scores[20]);
}
