//! Per-frame screen movement scores, and narration placement that puts silence where little moves.
use anyhow::{Context, Result, bail};
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

use crate::{media, render};

/// Scores per second of video. Index `i` describes the change into the frame at `i / FPS` seconds.
pub const FPS: f64 = 10.0;
const WIDTH: usize = 320;
const HEIGHT: usize = 180;
/// Luma steps this small are codec noise, not movement.
const NOISE_LEVEL: u8 = 12;
/// Share of changed pixels that already counts as maximum movement (a scroll or window switch).
const SATURATION: f64 = 0.05;
/// Silence shorter than this inside speech is a breath, not a place to insert padding.
const MIN_PAUSE_SECS: f64 = 0.25;

/// 0 for identical frames, up to 100 for heavy change. Any real change scores at least 1.
pub fn score(previous: &[u8], current: &[u8]) -> u8 {
    let changed = previous
        .iter()
        .zip(current)
        .filter(|(a, b)| a.abs_diff(**b) > NOISE_LEVEL)
        .count();
    if changed == 0 {
        return 0;
    }
    (changed as f64 / current.len() as f64 / SATURATION * 100.0).ceil().min(100.0) as u8
}

/// Movement score for every sampled frame of `video`. Frames that repeat (including the gaps of a
/// variable-frame-rate screen recording) score 0.
pub fn analyze(video: &Path) -> Result<Vec<u8>> {
    let filter = format!("fps={FPS},scale={WIDTH}:{HEIGHT}:flags=area,format=gray");
    let mut child = Command::new(media::ffmpeg_path())
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(video)
        .args(["-an", "-vf", &filter, "-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to start ffmpeg (is it installed?)")?;
    let mut stdout = child.stdout.take().context("ffmpeg stdout")?;
    let mut scores = Vec::new();
    let mut previous: Option<Vec<u8>> = None;
    loop {
        let mut frame = vec![0u8; WIDTH * HEIGHT];
        if stdout.read_exact(&mut frame).is_err() {
            break;
        }
        scores.push(previous.as_deref().map_or(0, |p| score(p, &frame)));
        previous = Some(frame);
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        bail!("ffmpeg failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(scores)
}

/// The scores for `[start, end)` seconds of the recording.
pub fn window(motion: &[u8], start: f64, end: f64) -> &[u8] {
    let lo = ((start * FPS).floor() as usize).min(motion.len());
    let hi = ((end * FPS).ceil() as usize).clamp(lo, motion.len());
    &motion[lo..hi]
}

/// Start offset (seconds into the slot) of each speech piece. Pieces keep their order and length;
/// the slot's spare time becomes silence before, between and after them, placed so the pieces
/// cover as much movement as possible. Where movement is equal, speech starts as early as it can.
pub fn place(durations: &[f64], slot: f64, motion: &[u8]) -> Vec<f64> {
    let mut prefix = Vec::with_capacity(durations.len());
    let mut spoken = 0.0;
    for d in durations {
        prefix.push(spoken);
        spoken += d;
    }
    let spare = ((slot - spoken) * FPS).floor();
    if durations.is_empty() || spare < 1.0 {
        return prefix;
    }
    let spare = spare as usize;

    let mut cumulative = vec![0u64];
    cumulative.extend(motion.iter().scan(0u64, |sum, &m| {
        *sum += m as u64;
        Some(*sum)
    }));
    let covered = |from: f64, to: f64| {
        let lo = ((from * FPS).floor() as usize).min(motion.len());
        let hi = ((to * FPS).ceil() as usize).clamp(lo, motion.len());
        cumulative[hi] - cumulative[lo]
    };

    // best[p]: most movement covered by the pieces so far, the latest starting `p` cells late.
    // Padding never shrinks from one piece to the next, so pieces cannot overlap.
    let mut best = vec![0u64; spare + 1];
    let mut came_from: Vec<Vec<usize>> = Vec::with_capacity(durations.len());
    for (i, &d) in durations.iter().enumerate() {
        let mut next = vec![0u64; spare + 1];
        let mut from = vec![0usize; spare + 1];
        let (mut top, mut top_at) = (0u64, 0usize);
        for p in 0..=spare {
            if best[p] > top {
                (top, top_at) = (best[p], p);
            }
            let start = prefix[i] + p as f64 / FPS;
            next[p] = top + covered(start, start + d);
            from[p] = top_at;
        }
        best = next;
        came_from.push(from);
    }

    let mut at = (0..=spare).fold(0, |acc, p| if best[p] > best[acc] { p } else { acc });
    let mut starts = vec![0.0; durations.len()];
    for i in (0..durations.len()).rev() {
        starts[i] = prefix[i] + at as f64 / FPS;
        at = came_from[i][at];
    }
    starts
}

/// Lays `samples` into a `slot_secs` slot, splitting at pauses in the speech and moving the pieces
/// so the added silence falls on the quietest stretches of `motion` (scores for exactly this slot).
pub fn pad_to_slot(samples: &[f32], slot_secs: f64, motion: &[u8]) -> Vec<f32> {
    let rate = media::SAMPLE_RATE;
    let mut bounds = vec![0];
    bounds.extend(render::pause_midpoints(samples, rate, MIN_PAUSE_SECS));
    bounds.push(samples.len());
    let pieces: Vec<&[f32]> = bounds.windows(2).map(|w| &samples[w[0]..w[1]]).collect();
    let durations: Vec<f64> = pieces.iter().map(|p| p.len() as f64 / rate as f64).collect();
    let starts = place(&durations, slot_secs, motion);

    let mut out = vec![0.0; media::secs_to_samples(slot_secs, rate)];
    for (piece, start) in pieces.iter().zip(starts) {
        let at = media::secs_to_samples(start, rate).min(out.len());
        let n = piece.len().min(out.len() - at);
        out[at..at + n].copy_from_slice(&piece[..n]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_frames_score_zero_and_noise_is_ignored() {
        let still = vec![100u8; 1000];
        assert_eq!(score(&still, &still), 0);
        let noisy: Vec<u8> = still.iter().enumerate().map(|(i, v)| v + (i % 5) as u8).collect();
        assert_eq!(score(&still, &noisy), 0);
    }

    #[test]
    fn heavy_change_scores_100_and_any_real_change_is_visible() {
        let a = vec![0u8; 1000];
        assert_eq!(score(&a, &vec![255u8; 1000]), 100);
        let mut one_pixel = a.clone();
        one_pixel[0] = 255;
        assert!((1..5).contains(&score(&a, &one_pixel)));
        let mut quarter = a.clone();
        quarter[..250].fill(255);
        assert_eq!(score(&a, &quarter), 100);
    }

    #[test]
    fn window_clamps_to_the_recording() {
        let m: Vec<u8> = (0..50).collect();
        assert_eq!(window(&m, 1.0, 1.5), &m[10..15]);
        assert_eq!(window(&m, 4.0, 9.0), &m[40..]);
        assert!(window(&m, 7.0, 9.0).is_empty());
    }

    #[test]
    fn without_movement_data_speech_starts_immediately() {
        assert_eq!(place(&[1.0, 1.0], 5.0, &[]), vec![0.0, 1.0]);
        assert_eq!(place(&[1.0, 1.0], 5.0, &[7; 50]), vec![0.0, 1.0]);
    }

    #[test]
    fn silence_moves_onto_the_still_stretch() {
        // 1s busy, 2s still, 1s busy; two 1s pieces in a 4s slot leave 2s of padding.
        let mut motion = vec![90u8; 10];
        motion.extend([0u8; 20]);
        motion.extend([90u8; 10]);
        let starts = place(&[1.0, 1.0], 4.0, &motion);
        assert_eq!(starts, vec![0.0, 3.0]);
    }

    #[test]
    fn pieces_keep_order_and_never_overlap() {
        let motion: Vec<u8> = (0..100).map(|i| ((i * 37) % 101) as u8).collect();
        let durations = [0.85, 1.3, 0.4, 2.05];
        let starts = place(&durations, 9.0, &motion);
        for i in 1..starts.len() {
            assert!(starts[i] + 1e-9 >= starts[i - 1] + durations[i - 1], "{starts:?}");
        }
        assert!(starts[3] + durations[3] <= 9.0 + 1e-9);
    }

    #[test]
    fn a_full_slot_has_no_room_to_move() {
        assert_eq!(place(&[1.5, 1.5], 3.0, &[100; 30]), vec![0.0, 1.5]);
    }

    #[test]
    fn padding_splits_speech_at_the_pause_and_fills_the_slot() {
        let rate = media::SAMPLE_RATE as usize;
        let mut speech = vec![0.3f32; rate];
        speech.extend(vec![0.0; rate / 2]);
        speech.extend(vec![0.3f32; rate]);
        // Busy for the first and last second of a 4s slot; the middle 2s is still.
        let mut motion = vec![80u8; 10];
        motion.extend([0u8; 20]);
        motion.extend([80u8; 10]);
        let out = pad_to_slot(&speech, 4.0, &motion);
        assert_eq!(out.len(), 4 * rate);
        let at = |t: f64| out[(t * rate as f64) as usize];
        assert_eq!(at(0.5), 0.3);
        assert_eq!(at(3.5), 0.3, "second sentence waits for movement");
        assert!((13..27).all(|i| at(i as f64 / 10.0) == 0.0), "still stretch is silent");
    }
}
