pub const FADE_MS: f64 = 15.0;

pub struct Replacement {
    pub start: usize,
    /// Slot length in samples. The replacement never extends past it.
    pub len: usize,
    pub samples: Vec<f32>,
}

pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// Scale `samples` so its RMS matches `target_rms`, bounded to avoid wild jumps.
pub fn match_gain(samples: &mut [f32], target_rms: f32) {
    let current = rms(samples);
    if current < 1e-6 || target_rms < 1e-6 {
        return;
    }
    let gain = (target_rms / current).clamp(0.25, 4.0);
    for s in samples.iter_mut() {
        *s = (*s * gain).clamp(-1.0, 1.0);
    }
}

const TRIM_THRESHOLD: f32 = 0.005;
const TRIM_PAD_MS: f64 = 20.0;

/// Drop leading/trailing near-silence (keeping a small pad) so TTS dead air doesn't eat the slot.
/// Returns the input unchanged if it is entirely silent.
pub fn trim_silence(samples: &[f32], sample_rate: u32) -> &[f32] {
    let pad = (sample_rate as f64 * TRIM_PAD_MS / 1000.0) as usize;
    let Some(first) = samples.iter().position(|s| s.abs() > TRIM_THRESHOLD) else {
        return samples;
    };
    let last = samples.iter().rposition(|s| s.abs() > TRIM_THRESHOLD).unwrap_or(first);
    &samples[first.saturating_sub(pad)..(last + 1 + pad).min(samples.len())]
}

/// Cut points in the middle of every silent run of at least `min_pause` seconds, so the pieces
/// between them can be moved apart without touching any speech.
pub fn pause_midpoints(samples: &[f32], sample_rate: u32, min_pause: f64) -> Vec<usize> {
    let block = (sample_rate as usize / 100).max(1);
    let min_blocks = (min_pause * sample_rate as f64 / block as f64).ceil() as usize;
    let silent: Vec<bool> = samples.chunks(block).map(|c| c.iter().all(|s| s.abs() <= TRIM_THRESHOLD)).collect();
    let mut cuts = Vec::new();
    let mut i = 0;
    while i < silent.len() {
        if !silent[i] {
            i += 1;
            continue;
        }
        let run_start = i;
        while i < silent.len() && silent[i] {
            i += 1;
        }
        if run_start > 0 && i < silent.len() && i - run_start >= min_blocks {
            cuts.push((run_start + i) * block / 2);
        }
    }
    cuts
}

/// Replace each slot in `original` with its (silence-padded) replacement.
/// Output length always equals the input length; samples outside slots are untouched.
pub fn splice(original: &[f32], replacements: &[Replacement], sample_rate: u32) -> Vec<f32> {
    let mut out = original.to_vec();
    let fade = ((sample_rate as f64 * FADE_MS / 1000.0) as usize).max(1);

    for r in replacements {
        let start = r.start.min(out.len());
        let end = (r.start + r.len).min(out.len());
        let len = end - start;
        if len == 0 {
            continue;
        }

        let mut region = vec![0.0f32; len];
        let used = r.samples.len().min(len);
        region[..used].copy_from_slice(&r.samples[..used]);

        // Fade the replacement's own edges so it never starts or stops with a click.
        let own_fade = fade.min(used / 2);
        for i in 0..own_fade {
            let g = i as f32 / own_fade as f32;
            region[i] *= g;
            region[used - 1 - i] *= g;
        }

        // Crossfade the slot boundaries with the surrounding original audio.
        let edge = fade.min(len / 2);
        for i in 0..len {
            let g = if i < edge {
                i as f32 / edge as f32
            } else if i >= len - edge {
                (len - 1 - i) as f32 / edge as f32
            } else {
                1.0
            };
            out[start + i] = original[start + i] * (1.0 - g) + region[i] * g;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize) -> Vec<f32> {
        (0..n).map(|i| (i as f32 * 0.05).sin() * 0.5).collect()
    }

    #[test]
    fn length_is_preserved_and_outside_is_untouched() {
        let original = sine(48_000);
        let rep = Replacement { start: 10_000, len: 8_000, samples: vec![0.3; 4_000] };
        let out = splice(&original, &[rep], 16_000);
        assert_eq!(out.len(), original.len());
        assert_eq!(&out[..10_000], &original[..10_000]);
        assert_eq!(&out[18_000..], &original[18_000..]);
    }

    #[test]
    fn replacement_plays_then_silence_pads() {
        let original = sine(48_000);
        let rep = Replacement { start: 10_000, len: 8_000, samples: vec![0.3; 4_000] };
        let out = splice(&original, &[rep], 16_000);
        assert!((out[12_000] - 0.3).abs() < 1e-6, "middle of replacement");
        assert_eq!(out[16_000], 0.0, "padding after replacement is silent");
    }

    #[test]
    fn oversized_replacement_is_clipped_to_slot() {
        let original = sine(20_000);
        let rep = Replacement { start: 5_000, len: 2_000, samples: vec![0.3; 10_000] };
        let out = splice(&original, &[rep], 16_000);
        assert_eq!(out.len(), 20_000);
        assert_eq!(&out[7_000..], &original[7_000..]);
    }

    #[test]
    fn slot_past_end_is_clamped() {
        let original = sine(1_000);
        let rep = Replacement { start: 900, len: 500, samples: vec![0.3; 500] };
        assert_eq!(splice(&original, &[rep], 16_000).len(), 1_000);
    }

    #[test]
    fn trims_dead_air_but_keeps_a_small_pad() {
        let mut s = vec![0.0f32; 1_000];
        s.extend(vec![0.3f32; 2_000]);
        s.extend(vec![0.0f32; 1_000]);
        let trimmed = trim_silence(&s, 16_000);
        let pad = 320; // 20ms at 16k
        assert_eq!(trimmed.len(), 2_000 + 2 * pad);
        assert_eq!(trimmed[pad], 0.3);
    }

    #[test]
    fn all_silent_input_is_returned_unchanged() {
        let s = vec![0.0f32; 500];
        assert_eq!(trim_silence(&s, 16_000).len(), 500);
    }

    #[test]
    fn cuts_only_inside_long_pauses_between_speech() {
        let rate = 16_000;
        let mut s = vec![0.0f32; 1_000];
        s.extend(vec![0.3f32; 8_000]);
        s.extend(vec![0.0f32; 8_000]); // 0.5s pause
        s.extend(vec![0.3f32; 8_000]);
        s.extend(vec![0.0f32; 1_600]); // 0.1s breath
        s.extend(vec![0.3f32; 8_000]);
        s.extend(vec![0.0f32; 8_000]); // trailing silence
        let cuts = pause_midpoints(&s, rate, 0.25);
        assert_eq!(cuts.len(), 1);
        assert!((cuts[0] as i64 - 13_000).abs() <= 160, "{cuts:?}");
        assert!(pause_midpoints(&vec![0.0; 10_000], rate, 0.25).is_empty());
    }

    #[test]
    fn gain_matches_target_within_bounds() {
        let mut s = vec![0.1f32; 100];
        match_gain(&mut s, 0.2);
        assert!((rms(&s) - 0.2).abs() < 1e-4);
        let mut quiet = vec![0.01f32; 100];
        match_gain(&mut quiet, 1.0);
        assert!((rms(&quiet) - 0.04).abs() < 1e-4, "gain clamped to 4x");
    }
}
