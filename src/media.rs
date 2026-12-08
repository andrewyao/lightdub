use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const SAMPLE_RATE: u32 = 44_100;

/// GUI launches from Finder lack Homebrew on PATH, so probe the usual spots.
pub fn ffmpeg_path() -> PathBuf {
    for candidate in ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg", "/usr/bin/ffmpeg"] {
        if Path::new(candidate).exists() {
            return PathBuf::from(candidate);
        }
    }
    PathBuf::from("ffmpeg")
}

fn run_ffmpeg(args: &[&str]) -> Result<()> {
    let output = Command::new(ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("failed to start ffmpeg (is it installed?)")?;
    if !output.status.success() {
        bail!("ffmpeg failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap_or_default()
}

/// Where setup.sh puts the RNNoise model used by `arnndn`.
pub fn noise_model() -> Option<PathBuf> {
    let model = crate::local::default_python_dir().join("models").join("bd.rnnn");
    model.exists().then_some(model)
}

/// Escape a path for use inside an ffmpeg filter argument.
fn escape_filter_value(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\").replace(':', "\\:").replace('\'', "\\'")
}

/// Speech-focused cleanup: rumble filter, a neural noise suppressor when its model is installed,
/// then an FFT denoiser for whatever steady hiss is left.
pub fn noise_filter(model: Option<&Path>) -> String {
    let mut chain = vec!["highpass=f=80".to_string()];
    if let Some(model) = model {
        chain.push(format!("arnndn=m={}", escape_filter_value(model)));
    }
    chain.push("afftdn=nr=12:nf=-45:tn=1".to_string());
    chain.join(",")
}

/// Extract mono 44.1k audio, optionally cleaned with an ffmpeg audio filter chain.
///
/// The audio always follows the recording's own clock: where the container has gaps, silence is
/// inserted, so a word at 12.3s in the audio is at 12.3s in the video.
pub fn extract_audio(video: &Path, wav: &Path, filter: Option<&str>) -> Result<()> {
    let rate = SAMPLE_RATE.to_string();
    let chain = match filter {
        Some(f) => format!("aresample=async=1:first_pts=0,{f}"),
        None => "aresample=async=1:first_pts=0".to_string(),
    };
    run_ffmpeg(&["-i", s(video), "-vn", "-ac", "1", "-ar", &rate, "-af", &chain, "-c:a", "pcm_s16le", s(wav)])
}

/// Decode any audio file to mono 44.1k wav, optionally speeding it up by `tempo`.
pub fn decode_to_wav(input: &Path, wav: &Path, tempo: f64) -> Result<()> {
    let rate = SAMPLE_RATE.to_string();
    let filter = format!("atempo={tempo:.5}");
    let mut args = vec!["-i", s(input), "-ac", "1", "-ar", &rate];
    if (tempo - 1.0).abs() > 1e-6 {
        args.extend(["-filter:a", &filter]);
    }
    args.extend(["-c:a", "pcm_s16le", "-f", "wav", s(wav)]);
    run_ffmpeg(&args)
}

pub fn wav_to_mp3(wav: &Path, mp3: &Path) -> Result<()> {
    run_ffmpeg(&["-i", s(wav), "-c:a", "libmp3lame", "-b:a", "128k", s(mp3)])
}

/// Copy the video stream untouched and swap in the new audio track.
pub fn mux(video: &Path, wav: &Path, out: &Path) -> Result<()> {
    run_ffmpeg(&[
        "-i", s(video), "-i", s(wav),
        "-map", "0:v:0", "-map", "1:a:0",
        "-c:v", "copy", "-c:a", "aac", "-b:a", "192k",
        s(out),
    ])
}

/// Re-encode the video keeping only `ranges` (original seconds), joined back to back, with `wav`
/// as the audio. Cutting needs a re-encode because cuts rarely land on keyframes.
pub fn mux_cut(video: &Path, wav: &Path, ranges: &[(f64, f64)], script: &Path, out: &Path) -> Result<()> {
    let mut graph = String::new();
    for (i, (a, b)) in ranges.iter().enumerate() {
        graph.push_str(&format!("[0:v]trim=start={a:.4}:end={b:.4},setpts=PTS-STARTPTS[v{i}];\n"));
    }
    for i in 0..ranges.len() {
        graph.push_str(&format!("[v{i}]"));
    }
    graph.push_str(&format!("concat=n={}:v=1:a=0[v]\n", ranges.len()));
    // A script file avoids command-line length limits when there are hundreds of cuts.
    std::fs::write(script, graph)?;
    run_ffmpeg(&[
        "-i", s(video), "-i", s(wav),
        "-/filter_complex", s(script),
        "-map", "[v]", "-map", "1:a:0",
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "18", "-pix_fmt", "yuv420p",
        "-c:a", "aac", "-b:a", "192k",
        s(out),
    ])
}

pub fn read_wav(path: &Path) -> Result<(Vec<f32>, u32)> {
    let mut reader = hound::WavReader::open(path).with_context(|| format!("open {}", path.display()))?;
    let spec = reader.spec();
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader.samples::<i32>().map(|v| v.map(|v| v as f32 / max)).collect::<Result<_, _>>()?
        }
    };
    if spec.channels > 1 {
        let ch = spec.channels as usize;
        let mono = samples.chunks(ch).map(|c| c.iter().sum::<f32>() / ch as f32).collect();
        return Ok((mono, spec.sample_rate));
    }
    Ok((samples, spec.sample_rate))
}

/// Bounded reads for the section workflow's canonical mono PCM16 cache.
pub fn read_wav_range(path: &Path, start: f64, duration: f64) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    anyhow::ensure!(spec.channels == 1 && spec.bits_per_sample == 16 && spec.sample_format == hound::SampleFormat::Int, "expected mono PCM16 audio");
    let from = secs_to_samples(start, spec.sample_rate).min(reader.duration() as usize);
    reader.seek(from as u32)?;
    reader.samples::<i16>().take(secs_to_samples(duration, spec.sample_rate))
        .map(|s| s.map(|v| v as f32 / 32768.0).map_err(Into::into)).collect()
}

pub fn wav_peaks(path: &Path, buckets: usize) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path)?;
    let hop = (reader.duration() as usize).div_ceil(buckets.max(1)).max(1);
    let mut peaks = Vec::new();
    let mut peak = 0.0f32;
    for (i, sample) in reader.samples::<i16>().enumerate() {
        peak = peak.max((sample? as f32 / 32768.0).abs());
        if (i + 1) % hop == 0 { peaks.push(peak); peak = 0.0; }
    }
    if peaks.len() < buckets { peaks.push(peak); }
    Ok(peaks)
}

pub fn write_wav(path: &Path, samples: &[f32], sample_rate: u32) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for &x in samples {
        // Mirror read_wav's /32768 so an untouched read->write round trip is bit-exact.
        let v = (x * 32768.0).round().clamp(i16::MIN as f32, i16::MAX as f32);
        writer.write_sample(v as i16)?;
    }
    writer.finalize()?;
    Ok(())
}

pub fn secs_to_samples(secs: f64, sample_rate: u32) -> usize {
    (secs * sample_rate as f64).round().max(0.0) as usize
}

/// Play a wav with macOS `afplay`; kill the returned child to stop.
pub fn play(path: &Path) -> Result<std::process::Child> {
    Command::new("afplay").arg(path).spawn().context("failed to start afplay")
}
