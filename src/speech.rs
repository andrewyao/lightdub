//! Where there is actually sound in a recording, independent of what the transcript claims.

/// 10ms frames.
const HOP_SECS: f64 = 0.01;
/// A dip shorter than this is still the same stretch of sound.
const BRIDGE_SECS: f64 = 0.05;

pub struct SpeechMap {
    /// Voiced stretches in seconds, in order.
    islands: Vec<(f64, f64)>,
}

impl SpeechMap {
    pub fn from_wav(path: &std::path::Path) -> anyhow::Result<Self> {
        let mut reader = hound::WavReader::open(path)?;
        let hop = (reader.spec().sample_rate as f64 * HOP_SECS) as usize;
        let mut levels = Vec::new();
        let (mut energy, mut count) = (0.0f32, 0);
        for sample in reader.samples::<i16>() {
            let x = sample? as f32 / 32768.0;
            energy += x * x;
            count += 1;
            if count == hop { levels.push(20.0 * (energy / count as f32).sqrt().max(1e-5).log10()); energy = 0.0; count = 0; }
        }
        if count > 0 { levels.push(20.0 * (energy / count as f32).sqrt().max(1e-5).log10()); }
        Ok(Self::from_levels(levels))
    }

    pub fn new(samples: &[f32], rate: u32) -> Self {
        let hop = ((rate as f64 * HOP_SECS) as usize).max(1);
        let levels: Vec<f32> = samples
            .chunks(hop)
            .map(|c| 20.0 * (c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32).sqrt().max(1e-5).log10())
            .collect();
        Self::from_levels(levels)
    }

    fn from_levels(levels: Vec<f32>) -> Self {
        if levels.is_empty() {
            return Self { islands: Vec::new() };
        }
        let mut sorted = levels.clone();
        sorted.sort_by(f32::total_cmp);
        let (floor, loud) = (sorted[sorted.len() / 10], sorted[sorted.len() * 9 / 10]);
        // Well below normal speech, and clear of the noise floor.
        let threshold = (loud - 22.0).max(floor + 12.0);
        let voiced: Vec<bool> = levels.iter().map(|l| *l > threshold).collect();
        Self::from_flags(&voiced)
    }

    /// Build from one flag per 10ms frame.
    pub fn from_flags(voiced: &[bool]) -> Self {
        let bridge = (BRIDGE_SECS / HOP_SECS) as usize;
        let mut islands: Vec<(usize, usize)> = Vec::new();
        for (i, &v) in voiced.iter().enumerate() {
            if !v {
                continue;
            }
            match islands.last_mut() {
                Some(last) if i - last.1 <= bridge + 1 => last.1 = i,
                _ => islands.push((i, i)),
            }
        }
        Self { islands: islands.into_iter().map(|(a, b)| (a as f64 * HOP_SECS, (b + 1) as f64 * HOP_SECS)).collect() }
    }

    /// The silences between consecutive stretches of sound.
    pub fn gaps(&self) -> Vec<(f64, f64)> {
        self.islands.windows(2).map(|w| (w[0].1, w[1].0)).collect()
    }

    /// The stretch of sound containing `t`, or failing that the closest one within `reach` seconds.
    pub fn island_near(&self, t: f64, reach: f64) -> Option<(f64, f64)> {
        let distance = |(a, b): &(f64, f64)| if t < *a { a - t } else if t > *b { t - b } else { 0.0 };
        self.islands
            .iter()
            .copied()
            .map(|i| (distance(&i), i))
            .filter(|(d, _)| *d <= reach)
            .min_by(|x, y| x.0.total_cmp(&y.0))
            .map(|(_, i)| i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(spans: &[(f64, f64)], total: f64) -> Vec<bool> {
        (0..(total / HOP_SECS) as usize)
            .map(|i| {
                let t = i as f64 * HOP_SECS;
                spans.iter().any(|(a, b)| t >= *a && t < *b)
            })
            .collect()
    }

    fn is_about(got: Option<(f64, f64)>, want: (f64, f64)) -> bool {
        got.is_some_and(|(a, b)| (a - want.0).abs() < 1e-6 && (b - want.1).abs() < 1e-6)
    }

    #[test]
    fn short_dips_are_bridged_and_long_pauses_split() {
        let map = SpeechMap::from_flags(&frames(&[(1.0, 1.4), (1.43, 1.8), (3.0, 3.3)], 5.0));
        assert!(is_about(map.island_near(1.5, 0.0), (1.0, 1.8)), "a 30ms dip is the same sound");
        assert!(is_about(map.island_near(3.1, 0.0), (3.0, 3.3)), "a long pause is not");
    }

    #[test]
    fn gaps_are_the_silences_between_sounds() {
        let map = SpeechMap::from_flags(&frames(&[(1.0, 1.4), (2.0, 2.5), (3.0, 3.3)], 5.0));
        let gaps = map.gaps();
        assert_eq!(gaps.len(), 2);
        for ((a, b), (wa, wb)) in gaps.into_iter().zip([(1.4, 2.0), (2.5, 3.0)]) {
            assert!((a - wa).abs() < 1e-6 && (b - wb).abs() < 1e-6, "{a} {b}");
        }
    }

    #[test]
    fn nearest_island_within_reach_is_found() {
        let map = SpeechMap::from_flags(&frames(&[(1.0, 1.8), (3.0, 3.3)], 5.0));
        assert!(is_about(map.island_near(2.0, 0.3), (1.0, 1.8)), "0.2s away, within reach");
        assert_eq!(map.island_near(2.4, 0.3), None, "too far from both");
        assert!(is_about(map.island_near(2.9, 0.3), (3.0, 3.3)));
    }

    #[test]
    fn real_samples_become_islands_and_noise_is_ignored() {
        let rate = 1000u32;
        let mut samples = vec![0.0005f32; 6000]; // faint noise
        for (a, b) in [(1000usize, 1500usize), (3000, 3400)] {
            for (i, s) in samples.iter_mut().enumerate().take(b).skip(a) {
                *s = (i as f32 * 0.3).sin() * 0.3;
            }
        }
        let map = SpeechMap::new(&samples, rate);
        let (a, b) = map.island_near(1.2, 0.0).expect("tone is found");
        assert!((a - 1.0).abs() < 0.03 && (b - 1.5).abs() < 0.03, "{a} {b}");
        assert!(map.island_near(2.2, 0.0).is_none(), "noise between the tones is not speech");
    }

    #[test]
    fn silence_has_no_islands() {
        assert!(SpeechMap::new(&vec![0.0; 5000], 1000).island_near(1.0, 10.0).is_none());
        assert!(SpeechMap::new(&[], 1000).island_near(1.0, 10.0).is_none());
    }
}
