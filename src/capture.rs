use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crate::media::ffmpeg_path;

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub index: usize,
    pub name: String,
}

#[derive(Default, Clone, Debug)]
pub struct Devices {
    pub screens: Vec<Device>,
    pub mics: Vec<Device>,
}

pub fn parse_devices(stderr: &str) -> Devices {
    #[derive(PartialEq)]
    enum Section { None, Video, Audio }
    let mut section = Section::None;
    let mut devices = Devices::default();

    for line in stderr.lines() {
        if line.contains("AVFoundation video devices") {
            section = Section::Video;
        } else if line.contains("AVFoundation audio devices") {
            section = Section::Audio;
        } else if let Some(rest) = line.rsplit_once("] [").map(|(_, r)| r) {
            // "...] [0] Name"  ->  rest = "0] Name"
            let Some((idx, name)) = rest.split_once("] ") else { continue };
            let Ok(index) = idx.parse::<usize>() else { continue };
            let device = Device { index, name: name.trim().to_string() };
            match section {
                Section::Video if device.name.starts_with("Capture screen") => devices.screens.push(device),
                Section::Audio => devices.mics.push(device),
                _ => {}
            }
        }
    }
    devices
}

/// The microphone to pre-select: a real one, not a virtual device that would record silence.
pub fn default_mic(mics: &[Device]) -> usize {
    const VIRTUAL: [&str; 7] = ["zoom", "teams", "blackhole", "loopback", "aggregate", "virtual", "soundflower"];
    let is_virtual = |d: &Device| VIRTUAL.iter().any(|v| d.name.to_lowercase().contains(v));
    mics.iter()
        .position(|d| !is_virtual(d) && d.name.to_lowercase().contains("microphone"))
        .or_else(|| mics.iter().position(|d| !is_virtual(d)))
        .unwrap_or(0)
}

pub fn list_devices() -> Result<Devices> {
    let output = Command::new(ffmpeg_path())
        .args(["-hide_banner", "-f", "avfoundation", "-list_devices", "true", "-i", ""])
        .stdin(Stdio::null())
        .output()
        .context("failed to start ffmpeg (is it installed?)")?;
    // ffmpeg exits non-zero here by design; the device list is on stderr.
    Ok(parse_devices(&String::from_utf8_lossy(&output.stderr)))
}

/// Fit the capture inside what the hardware H.264 encoder accepts (large or odd-sized external
/// displays make it fail to open) and convert to a pixel format the encoder takes.
const VIDEO_FILTER: &str = "scale=w='min(iw,4096)':h='min(ih,2304)':force_original_aspect_ratio=decrease:force_divisible_by=2,format=yuv420p";

/// How the microphone is captured.
enum Mode {
    /// ffmpeg records screen and microphone together. ffmpeg's macOS audio capture drops 10-17% of
    /// the samples, so this is only a fallback.
    Together { ffmpeg: Child },
    /// ffmpeg records the screen alone and a PortAudio helper records the microphone; they are
    /// lined up afterwards using the wall-clock time each began.
    Separate { video: Child, audio: Child, video_file: PathBuf, audio_file: PathBuf },
}

/// What is left once a recording has stopped.
pub struct Captured {
    /// Seconds to add to a time in the raw microphone file to get the same moment in the video.
    pub audio_offset: f64,
    /// The raw microphone recording, kept for whoever was reading it live; the caller deletes it.
    pub mic_wav: Option<PathBuf>,
}

pub struct Recorder {
    mode: Mode,
    out: PathBuf,
}

fn helper_python() -> PathBuf {
    crate::local::default_python_dir().join(".venv/bin/python")
}

fn helper_script() -> PathBuf {
    crate::local::default_python_dir().join("record_audio.py")
}

/// The PortAudio helper needs the local Python environment, with `sounddevice` installed.
fn audio_helper_available() -> bool {
    if std::env::var_os("LIGHTDUB_FFMPEG_AUDIO").is_some() || !helper_script().exists() {
        return false;
    }
    Command::new(helper_python())
        .args(["-c", "import sounddevice"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// When the audio began relative to the first video frame: positive means it started later.
pub fn audio_offset(audio_start: f64, video_start: f64) -> f64 {
    audio_start - video_start
}

/// Filter that puts the audio on the video's clock: delay it if it began late, trim it if early.
pub fn sync_filter(offset: f64) -> String {
    if offset >= 0.0 {
        format!("adelay={}:all=1", (offset * 1000.0).round() as i64)
    } else {
        format!("atrim=start={:.4},asetpts=PTS-STARTPTS", -offset)
    }
}

/// Wall-clock time of the first video packet (the video was recorded with wall-clock timestamps).
fn first_video_time(video: &Path) -> Result<f64> {
    let output = Command::new(crate::player::ffprobe_path())
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts_time", "-read_intervals", "%+#1", "-of", "csv=p=0"])
        .arg(video)
        .stdin(Stdio::null())
        .output()
        .context("failed to run ffprobe")?;
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .and_then(|t| t.parse().ok())
        .context("the recorded video has no frames")
}

/// Join separately recorded video and microphone audio into one mp4, in sync.
pub fn join_capture(video: &Path, audio: &Path, audio_start: f64, out: &Path) -> Result<()> {
    let offset = audio_offset(audio_start, first_video_time(video)?);
    // Pad the audio, then stop at the video's end: both streams end together.
    let graph = format!("[1:a]{},apad[a]", sync_filter(offset));
    let output = Command::new(ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(video)
        .arg("-i")
        .arg(audio)
        .args(["-filter_complex", &graph, "-map", "0:v:0", "-map", "[a]", "-shortest", "-c:v", "copy", "-c:a", "aac", "-b:a", "160k"])
        .arg(out)
        .stdin(Stdio::null())
        .output()
        .context("failed to run ffmpeg")?;
    if !output.status.success() {
        bail!("could not join the recording: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

fn finish(mut child: Child, quit: &[u8]) -> Result<std::process::Output> {
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(quit);
    }
    Ok(child.wait_with_output()?)
}

impl Recorder {
    pub fn start(screen: &Device, mic: &Device, out: &Path) -> Result<Self> {
        if !audio_helper_available() {
            let input = format!("{}:{}", screen.index, mic.index);
            let ffmpeg = Command::new(ffmpeg_path())
                .args(["-hide_banner", "-loglevel", "error", "-y"])
                .args(["-f", "avfoundation", "-framerate", "30", "-capture_cursor", "1", "-i", &input])
                .args(["-vf", VIDEO_FILTER, "-c:v", "h264_videotoolbox", "-allow_sw", "1", "-b:v", "8M"])
                .args(["-c:a", "aac", "-b:a", "160k"])
                .arg(out)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .context("failed to start ffmpeg (is it installed?)")?;
            return Ok(Self { mode: Mode::Together { ffmpeg }, out: out.to_path_buf() });
        }

        let dir = out.parent().unwrap_or(Path::new("."));
        let (video_file, audio_file) = (dir.join("capture_video.mkv"), dir.join("capture_audio.wav"));
        let _ = std::fs::remove_file(audio_file.with_extension("wav.start"));

        let mut audio = Command::new(helper_python())
            .arg(helper_script())
            .arg(&audio_file)
            .arg(&mic.name)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("failed to start the microphone recorder")?;
        let video = Command::new(ffmpeg_path())
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            // Wall-clock timestamps, kept, so the video's start can be compared with the audio's.
            .args(["-use_wallclock_as_timestamps", "1", "-f", "avfoundation", "-framerate", "30", "-capture_cursor", "1", "-i"])
            .arg(screen.index.to_string())
            .args(["-copyts", "-vf", VIDEO_FILTER, "-c:v", "h264_videotoolbox", "-allow_sw", "1", "-b:v", "8M"])
            .arg(&video_file)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                let _ = audio.kill();
                anyhow::Error::from(e).context("failed to start ffmpeg (is it installed?)")
            })?;
        Ok(Self { mode: Mode::Separate { video, audio, video_file, audio_file }, out: out.to_path_buf() })
    }

    /// The microphone recording while it is still being written. Only split recordings have one;
    /// when ffmpeg records everything together nothing can be read until it finishes.
    pub fn live_mic_file(&self) -> Option<&Path> {
        match &self.mode {
            Mode::Together { .. } => None,
            Mode::Separate { audio_file, .. } => Some(audio_file),
        }
    }

    /// Finish cleanly (so the mp4 gets its moov atom), and for split recordings, join the parts.
    pub fn stop(self) -> Result<Captured> {
        match self.mode {
            Mode::Together { ffmpeg } => {
                let output = finish(ffmpeg, b"q")?;
                if !output.status.success() {
                    bail!("recording failed: {}", String::from_utf8_lossy(&output.stderr).trim());
                }
                Ok(Captured { audio_offset: 0.0, mic_wav: None })
            }
            Mode::Separate { video, audio, video_file, audio_file } => {
                let (video_out, audio_out) = (finish(video, b"q")?, finish(audio, b"q\n")?);
                if !audio_out.status.success() {
                    bail!("microphone recording failed: {}", String::from_utf8_lossy(&audio_out.stderr).trim());
                }
                if !video_out.status.success() {
                    bail!("screen recording failed: {}", String::from_utf8_lossy(&video_out.stderr).trim());
                }
                let start_file = audio_file.with_extension("wav.start");
                let audio_start: f64 = std::fs::read_to_string(&start_file)
                    .context("the microphone never produced any audio (is microphone access allowed?)")?
                    .trim()
                    .parse()
                    .context("unreadable microphone start time")?;
                let audio_offset = audio_offset(audio_start, first_video_time(&video_file)?);
                join_capture(&video_file, &audio_file, audio_start, &self.out)?;
                for f in [&video_file, &start_file] {
                    let _ = std::fs::remove_file(f);
                }
                Ok(Captured { audio_offset, mic_wav: Some(audio_file) })
            }
        }
    }

    /// True if any part of the recording has stopped on its own (a failure, usually).
    pub fn has_exited(&mut self) -> bool {
        let gone = |c: &mut Child| matches!(c.try_wait(), Ok(Some(_)));
        match &mut self.mode {
            Mode::Together { ffmpeg } => gone(ffmpeg),
            Mode::Separate { video, audio, .. } => gone(video) || gone(audio),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
[AVFoundation indev @ 0x1] AVFoundation video devices:
[AVFoundation indev @ 0x1] [0] FaceTime HD Camera
[AVFoundation indev @ 0x1] [1] Capture screen 0
[AVFoundation indev @ 0x1] [2] Capture screen 1
[AVFoundation indev @ 0x1] AVFoundation audio devices:
[AVFoundation indev @ 0x1] [0] MacBook Pro Microphone
[AVFoundation indev @ 0x1] [1] Zoom Audio Device
";

    #[test]
    fn sync_filter_delays_late_audio_and_trims_early_audio() {
        assert_eq!(sync_filter(0.5), "adelay=500:all=1");
        assert_eq!(sync_filter(0.0), "adelay=0:all=1");
        assert_eq!(sync_filter(-0.2), "atrim=start=0.2000,asetpts=PTS-STARTPTS");
        assert!((audio_offset(1000.5, 1000.0) - 0.5).abs() < 1e-9);
        assert!(audio_offset(999.0, 1000.0) < 0.0, "audio that began first has a negative offset");
    }

    #[test]
    fn default_mic_skips_virtual_devices() {
        let d = parse_devices(SAMPLE);
        assert_eq!(d.mics[default_mic(&d.mics)].name, "MacBook Pro Microphone");

        let mics = |names: &[&str]| -> Vec<Device> { names.iter().enumerate().map(|(i, n)| Device { index: i, name: n.to_string() }).collect() };
        assert_eq!(default_mic(&mics(&["ZoomAudioDevice", "Studio Mic"])), 1, "first real device when none says microphone");
        assert_eq!(default_mic(&mics(&["ZoomAudioDevice"])), 0, "falls back rather than failing");
        assert_eq!(default_mic(&[]), 0);
    }

    #[test]
    fn parses_screens_and_mics() {
        let d = parse_devices(SAMPLE);
        assert_eq!(d.screens, vec![
            Device { index: 1, name: "Capture screen 0".into() },
            Device { index: 2, name: "Capture screen 1".into() },
        ]);
        assert_eq!(d.mics.len(), 2);
        assert_eq!(d.mics[0].name, "MacBook Pro Microphone");
    }
}
