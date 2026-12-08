//! Noise reduction on real speech with real noise added. Needs macOS `say`; skips quietly without it.
use lightdub::media::{self, read_wav};
use std::path::Path;
use std::process::Command;

/// Loudness (dB) of the quietest 10% and loudest 20% of 50ms windows: roughly noise floor and speech.
fn floor_and_speech(path: &Path) -> (f32, f32) {
    let (samples, rate) = read_wav(path).unwrap();
    let win = (rate / 20) as usize;
    let mut levels: Vec<f32> = samples.chunks_exact(win).map(|w| (w.iter().map(|s| s * s).sum::<f32>() / win as f32).sqrt()).collect();
    levels.sort_by(f32::total_cmp);
    let db = |v: f32| 20.0 * v.max(1e-6).log10();
    let mean = |s: &[f32]| s.iter().sum::<f32>() / s.len() as f32;
    let (lo, hi) = (levels.len() / 10, levels.len() / 5);
    (db(mean(&levels[..lo.max(1)])), db(mean(&levels[levels.len() - hi.max(1)..])))
}

#[test]
fn background_noise_drops_while_speech_level_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let aiff = dir.path().join("speech.aiff");
    let said = Command::new("say")
        .args(["-v", "Samantha", "-o"])
        .arg(&aiff)
        .arg("So this is the dashboard. We track every metric here. You can filter the data by date and by team. Then we open the settings and change it.")
        .status();
    if !said.is_ok_and(|s| s.success()) {
        eprintln!("skipping: macOS `say` is not available");
        return;
    }
    // `say` can exit successfully while writing an empty AIFF when its voice service
    // is unavailable (for example in a headless session). That is not a noise-filter failure.
    let probe = Command::new(lightdub::player::ffprobe_path())
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "json"])
        .arg(&aiff).output().unwrap();
    let duration = serde_json::from_slice::<serde_json::Value>(&probe.stdout).ok()
        .and_then(|v| v["format"]["duration"].as_str().and_then(|s| s.parse::<f64>().ok()));
    if !duration.is_some_and(|d| d > 1.0) {
        eprintln!("skipping real-speech denoise check: macOS `say` produced no usable speech");
        return;
    }

    // Speech with steady pink noise and a mains hum on top.
    let noisy = dir.path().join("noisy.mp4");
    let ok = Command::new(media::ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "color=c=black:s=64x64:r=10:d=30", "-i"])
        .arg(&aiff)
        .args(["-f", "lavfi", "-i", "anoisesrc=color=pink:amplitude=0.04:sample_rate=44100", "-f", "lavfi", "-i", "sine=frequency=60:sample_rate=44100"])
        .args(["-filter_complex", "[2:a]volume=0.5[n];[3:a]volume=0.05[h];[1:a]aresample=44100[s];[s][n][h]amix=inputs=3:duration=first:normalize=0[a]"])
        .args(["-map", "0:v", "-map", "[a]", "-shortest", "-c:v", "libx264", "-c:a", "aac"])
        .arg(&noisy)
        .status()
        .unwrap()
        .success();
    assert!(ok);

    let plain = dir.path().join("plain.wav");
    let cleaned = dir.path().join("cleaned.wav");
    media::extract_audio(&noisy, &plain, None).unwrap();
    let model = media::noise_model();
    if model.is_none() {
        eprintln!("note: RNNoise model not installed (run python/setup.sh); testing the built-in denoiser only");
    }
    media::extract_audio(&noisy, &cleaned, Some(&media::noise_filter(model.as_deref()))).unwrap();

    let ((floor_before, speech_before), (floor_after, speech_after)) = (floor_and_speech(&plain), floor_and_speech(&cleaned));
    eprintln!("noise floor {floor_before:.1} -> {floor_after:.1} dB, speech {speech_before:.1} -> {speech_after:.1} dB");
    let needed = if model.is_some() { 10.0 } else { 5.0 };
    assert!(floor_before - floor_after >= needed, "noise floor should drop by at least {needed} dB");
    assert!((speech_before - speech_after).abs() < 1.5, "speech level should be preserved");
}

#[test]
fn filter_chain_uses_the_neural_model_only_when_given_one() {
    assert_eq!(media::noise_filter(None), "highpass=f=80,afftdn=nr=12:nf=-45:tn=1");
    let with = media::noise_filter(Some(Path::new("/a b/models/bd.rnnn")));
    assert!(with.contains("arnndn=m=/a b/models/bd.rnnn"));
    assert!(media::noise_filter(Some(Path::new("/tmp/we:ird/m.rnnn"))).contains("we\\:ird"), "colons are escaped");
}
