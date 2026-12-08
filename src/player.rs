use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};

use crate::media::ffmpeg_path;
use crate::project::Item;

pub const PREVIEW_FPS: f64 = 15.0;
pub const MAX_PREVIEW_WIDTH: u32 = 960;
/// Frames buffered ahead of the UI; the decoder blocks when this fills up.
const FRAME_BUFFER: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub fps: f64,
}

/// "30000/1001" -> 29.97. Screen captures and imports report this as a fraction.
fn parse_fps(rate: &str) -> Option<f64> {
    let (num, den) = rate.split_once('/')?;
    let fps = num.parse::<f64>().ok()? / den.parse::<f64>().ok().filter(|d| *d > 0.0)?;
    (1.0..=240.0).contains(&fps).then_some(fps)
}

impl VideoInfo {
    /// Even-sized preview dimensions no wider than `MAX_PREVIEW_WIDTH`.
    pub fn preview_size(&self) -> (u32, u32) {
        let w = (self.width.min(MAX_PREVIEW_WIDTH) & !1).max(2);
        let h = ((self.height as u64 * w as u64 / self.width.max(1) as u64) as u32 & !1).max(2);
        (w, h)
    }
}

pub fn ffprobe_path() -> PathBuf {
    let ffmpeg = ffmpeg_path();
    let sibling = ffmpeg.with_file_name("ffprobe");
    if sibling.exists() { sibling } else { PathBuf::from("ffprobe") }
}

pub fn parse_probe(json: &Value) -> Result<VideoInfo> {
    let stream = json["streams"].get(0).context("no video stream found")?;
    let duration = json["format"]["duration"]
        .as_str()
        .and_then(|d| d.parse::<f64>().ok())
        .or_else(|| json["format"]["duration"].as_f64())
        .context("video has no duration")?;
    Ok(VideoInfo {
        width: stream["width"].as_u64().context("no width")? as u32,
        height: stream["height"].as_u64().context("no height")? as u32,
        duration,
        fps: ["avg_frame_rate", "r_frame_rate"]
            .iter()
            .find_map(|k| stream[*k].as_str().and_then(parse_fps))
            .unwrap_or(30.0),
    })
}

pub fn probe(video: &Path) -> Result<VideoInfo> {
    let output = Command::new(ffprobe_path())
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height,avg_frame_rate,r_frame_rate:format=duration", "-of", "json"])
        .arg(video)
        .stdin(Stdio::null())
        .output()
        .context("failed to run ffprobe (is ffmpeg installed?)")?;
    if !output.status.success() {
        bail!("ffprobe failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    parse_probe(&serde_json::from_slice(&output.stdout)?)
}

fn video_filter(size: (u32, u32), fps: Option<f64>) -> String {
    match fps {
        Some(fps) => format!("fps={fps},scale={}:{}", size.0, size.1),
        None => format!("scale={}:{}", size.0, size.1),
    }
}

/// One RGBA frame at `at` seconds.
pub fn grab_frame(video: &Path, at: f64, size: (u32, u32)) -> Result<Vec<u8>> {
    let output = Command::new(ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{:.3}", at.max(0.0)), "-i"])
        .arg(video)
        .args(["-frames:v", "1", "-vf", &video_filter(size, None), "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("failed to run ffmpeg")?;
    let expected = size.0 as usize * size.1 as usize * 4;
    if output.stdout.len() != expected {
        bail!("could not read a video frame at {at:.1}s");
    }
    Ok(output.stdout)
}

pub struct Frame {
    pub idx: u64,
    pub rgba: Vec<u8>,
}

/// Decodes frames from `from` onward. Frame `n` belongs to time `from + n / PREVIEW_FPS`.
pub struct FrameStream {
    pub rx: Receiver<Frame>,
    child: Child,
}

impl Drop for FrameStream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn stream_frames(video: &Path, from: f64, size: (u32, u32)) -> Result<FrameStream> {
    let mut child = Command::new(ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{:.3}", from.max(0.0)), "-i"])
        .arg(video)
        .args(["-vf", &video_filter(size, Some(PREVIEW_FPS)), "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to start ffmpeg")?;
    let mut stdout = child.stdout.take().context("ffmpeg stdout")?;
    let frame_len = size.0 as usize * size.1 as usize * 4;
    let (tx, rx) = mpsc::sync_channel(FRAME_BUFFER);
    std::thread::spawn(move || {
        let mut idx = 0u64;
        loop {
            let mut rgba = vec![0u8; frame_len];
            if stdout.read_exact(&mut rgba).is_err() || tx.send(Frame { idx, rgba }).is_err() {
                break;
            }
            idx += 1;
        }
    });
    Ok(FrameStream { rx, child })
}

/// The sentence being spoken at `pos`: the last one that has started. Stays on it through pauses.
pub fn current_sentence(items: &[Item], pos: f64) -> Option<usize> {
    items.partition_point(|i| i.sentence.start <= pos + 0.05).checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Item;
    use crate::transcript::Sentence;
    use serde_json::json;

    fn item(id: usize, start: f64, end: f64) -> Item {
        Item::new(Sentence { id, text: String::new(), start, end, word_count: 1, heuristic_flags: vec![], words: vec![] })
    }

    #[test]
    fn parses_ffprobe_json() {
        let json = json!({"streams": [{"width": 1920, "height": 1080, "avg_frame_rate": "30000/1001"}], "format": {"duration": "12.5"}});
        let info = parse_probe(&json).unwrap();
        assert_eq!((info.width, info.height, info.duration), (1920, 1080, 12.5));
        assert!((info.fps - 29.97).abs() < 0.01);
        let no_rate = json!({"streams": [{"width": 10, "height": 10, "avg_frame_rate": "0/0"}], "format": {"duration": "1"}});
        assert_eq!(parse_probe(&no_rate).unwrap().fps, 30.0, "falls back when the rate is unusable");
        assert!(parse_probe(&json!({"streams": [], "format": {}})).is_err());
    }

    #[test]
    fn preview_size_is_capped_even_and_keeps_aspect() {
        assert_eq!(VideoInfo { width: 1920, height: 1080, duration: 1.0, fps: 30.0 }.preview_size(), (960, 540));
        assert_eq!(VideoInfo { width: 3024, height: 1964, duration: 1.0, fps: 30.0 }.preview_size(), (960, 623 & !1));
        assert_eq!(VideoInfo { width: 321, height: 241, duration: 1.0, fps: 30.0 }.preview_size(), (320, 240));
    }

    #[test]
    fn current_sentence_follows_playback_and_holds_through_gaps() {
        let items = [item(0, 0.5, 2.0), item(1, 3.0, 5.0), item(2, 6.0, 7.0)];
        assert_eq!(current_sentence(&items, 0.0), None);
        assert_eq!(current_sentence(&items, 0.5), Some(0));
        assert_eq!(current_sentence(&items, 2.5), Some(0), "gap keeps the previous sentence");
        assert_eq!(current_sentence(&items, 3.0), Some(1));
        assert_eq!(current_sentence(&items, 99.0), Some(2));
        assert_eq!(current_sentence(&[], 1.0), None);
    }
}
