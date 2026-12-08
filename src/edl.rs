//! Edit decisions: which parts of the recording get cut, and how original time maps to edited time.

use crate::project::{Item, Status};
use crate::speech::SpeechMap;
use crate::transcript::{Tok, Word, diff_tokens, is_filler};

/// Cut a hair past a removed word's end so its tail isn't left behind (Whisper ends run early).
const CUT_TAIL_PAD: f64 = 0.03;
/// ...but never into the next kept word,
const NEXT_WORD_GUARD: f64 = 0.03;
/// ...or back into the end of the previous one (word end times are approximate).
const PREV_WORD_GUARD: f64 = 0.02;
/// A filler's anchor may land in a dip just beside its sound; look this far for it.
const ISLAND_REACH: f64 = 0.12;
/// Longer than this and the "filler" is more likely running speech merged into it.
const MAX_FILLER_ISLAND: f64 = 1.2;
/// Extra room around a filler's sound where it borders silence.
const ISLAND_PAD: f64 = 0.015;
/// Fade at each join so a cut never clicks. Fades don't overlap, so durations stay exact.
const JOIN_FADE_SECS: f64 = 0.005;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cut {
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    /// Not approved, or the rewrite changes nothing.
    Keep,
    /// The rewrite only removes words: cut them out, keep the speaker's real voice.
    Cut,
    /// The rewrite adds or changes words: it must be re-spoken by the voice clone.
    Respeak,
}

pub fn edit_kind(item: &Item) -> EditKind {
    if !item.approved || item.rewrite.trim().is_empty() {
        return EditKind::Keep;
    }
    let toks = diff_tokens(&item.sentence.display_words(), &item.rewrite);
    if toks.iter().any(|t| matches!(t, Tok::Ins(_))) {
        EditKind::Respeak
    } else if toks.iter().any(|t| matches!(t, Tok::Del(_))) {
        EditKind::Cut
    } else {
        EditKind::Keep
    }
}

/// This sentence's audio has been re-spoken, so its original words no longer play at all.
fn is_respoken(item: &Item) -> bool {
    edit_kind(item) == EditKind::Respeak
        && matches!(&item.status, Status::Generated { text, .. } if text == item.rewrite.trim())
}

/// The sentence's words as they will appear in the edit: kept, removed, or (for re-spoken
/// sentences) newly inserted. Filler words are removed from sentences that are not re-spoken.
pub fn word_tokens(item: &Item, remove_fillers: bool) -> Vec<Tok> {
    let words = item.sentence.display_words();
    let kind = edit_kind(item);
    let mut toks = if item.approved && !item.rewrite.trim().is_empty() {
        diff_tokens(&words, &item.rewrite)
    } else {
        (0..words.len()).map(Tok::Keep).collect()
    };
    if remove_fillers && kind != EditKind::Respeak {
        for tok in &mut toks {
            if let Tok::Keep(i) = *tok
                && is_filler(&words[i].text)
            {
                *tok = Tok::Del(i);
            }
        }
    }
    toks
}

/// Which of the sentence's words are cut out of the recording.
fn cut_flags(item: &Item, remove_fillers: bool) -> Vec<bool> {
    let words = item.sentence.display_words();
    let mut flags = vec![false; words.len()];
    if edit_kind(item) == EditKind::Cut {
        for tok in diff_tokens(&words, &item.rewrite) {
            if let Tok::Del(i) = tok {
                flags[i] = true;
            }
        }
    }
    if remove_fillers && !is_respoken(item) {
        for (i, word) in words.iter().enumerate() {
            flags[i] |= is_filler(&word.text);
        }
    }
    flags
}

/// What the audio itself says about where sounds are, to correct the transcript's word times.
pub struct CutContext<'a> {
    speech: &'a SpeechMap,
    /// Where the words that stay are, so a cut never reaches into one.
    kept: Vec<f64>,
    /// Whisper's time range for each word that stays.
    kept_spans: Vec<(f64, f64)>,
}

/// How far an anchor may sit from Whisper's range for the word before we stop believing it.
const ANCHOR_DISAGREEMENT: f64 = 0.6;

/// Whisper gives short sounds like "um" near-zero length and often the wrong place, and the
/// aligner's anchor is sometimes wrong too. So cut the actual stretch of sound, found from
/// whichever estimate holds up, and never cut into a word that stays.
fn filler_cut(word: &Word, ctx: &CutContext) -> Option<Cut> {
    // 1. The aligner's anchor, unless it contradicts Whisper wildly. A neighbouring word glued to
    //    the same sound shares it: the cut stops halfway between the two anchors.
    //    An anchor outside the filler's own range that sits inside a word that stays belongs to
    //    that word: the aligner mixed them up, so fall through to Whisper's range.
    if let Some(anchor) = word.anchor
        && (anchor - anchor.clamp(word.start, word.end)).abs() <= ANCHOR_DISAGREEMENT
        && (anchor >= word.start && anchor <= word.end || !ctx.kept_spans.iter().any(|(a, b)| anchor > *a && anchor < *b))
        && let Some((from, to)) = ctx.speech.island_near(anchor, ISLAND_REACH)
        && to - from <= MAX_FILLER_ISLAND
    {
        let sharing = || ctx.kept.iter().copied().filter(move |k| *k >= from && *k <= to);
        let before = sharing().filter(|k| *k < anchor).fold(f64::MIN, f64::max);
        let after = sharing().filter(|k| *k > anchor).fold(f64::MAX, f64::min);
        return Some(Cut {
            start: if before > f64::MIN { (before + anchor) / 2.0 } else { from - ISLAND_PAD },
            end: if after < f64::MAX { (after + anchor) / 2.0 } else { to + ISLAND_PAD },
        });
    }
    // 2. Whisper's own range, but only sound that no other word claims.
    let (mid, half) = ((word.start + word.end) / 2.0, (word.end - word.start) / 2.0);
    let (from, to) = ctx.speech.island_near(mid, half + ISLAND_REACH)?;
    let claimed = ctx.kept.iter().any(|k| *k >= from && *k <= to);
    (to - from <= MAX_FILLER_ISLAND && !claimed).then_some(Cut { start: from - ISLAND_PAD, end: to + ISLAND_PAD })
}

/// Conservative audio-only mutes, without the cut path's leading-pause removal.
pub fn filler_mutes(items: &[Item], speech: &SpeechMap, duration: f64) -> Vec<crate::project::Mute> {
    let words: Vec<_> = items.iter().flat_map(|i| i.sentence.display_words()).collect();
    let kept: Vec<_> = words.iter().filter(|w| !is_filler(&w.text)).collect();
    let mut mutes = Vec::new();
    let mut global = 0;
    for item in items {
        for (index, word) in item.sentence.display_words().iter().enumerate() {
            let current = global;
            global += 1;
            if !is_filler(&word.text) { continue; }
            // Other fillers also protect their own sound, so restoring one occurrence
            // cannot leave it covered by the neighboring filler's mute.
            let others: Vec<_> = words.iter().enumerate().filter(|(i,_)| *i != current).map(|(_,w)| w).collect();
            let ctx = CutContext { speech, kept: others.iter().map(|w| w.point()).collect(), kept_spans: others.iter().map(|w| (w.start,w.end)).collect() };
            let Some(mut cut) = filler_cut(word, &ctx) else { continue };
            // Guard all neighboring real-word timestamps, including words in adjacent sentences.
            for other in &kept {
                if other.point() < word.point() { cut.start = cut.start.max(other.end); }
                else { cut.end = cut.end.min(other.start); }
            }
            cut.start = cut.start.clamp(0.0, duration);
            cut.end = cut.end.clamp(0.0, duration);
            if cut.end > cut.start { mutes.push(crate::project::Mute { sentence: item.sentence.id, word: index, start: cut.start, end: cut.end, restored: false }); }
        }
    }
    mutes
}

/// The time ranges removed from a sentence: each run of cut words, plus the pause just before it.
pub fn item_cuts(item: &Item, remove_fillers: bool) -> Vec<Cut> {
    item_cuts_in(item, remove_fillers, None)
}

fn item_cuts_in(item: &Item, remove_fillers: bool, ctx: Option<&CutContext>) -> Vec<Cut> {
    let words = item.sentence.display_words();
    let mut deleted = cut_flags(item, remove_fillers);

    let mut cuts = Vec::new();
    if let Some(ctx) = ctx {
        for (i, word) in words.iter().enumerate() {
            if deleted[i]
                && is_filler(&word.text)
                && let Some(cut) = filler_cut(word, ctx)
            {
                cuts.push(cut);
                deleted[i] = false; // handled from the audio, not from the transcript's times
            }
        }
    }

    let mut i = 0;
    while i < words.len() {
        if !deleted[i] {
            i += 1;
            continue;
        }
        let first = i;
        while i + 1 < words.len() && deleted[i + 1] {
            i += 1;
        }
        let last = i;
        i += 1;

        let start = match first.checked_sub(1) {
            Some(prev) => (words[prev].end + PREV_WORD_GUARD).min(words[first].start),
            None => words[first].start,
        };
        let mut end = words[last].end + CUT_TAIL_PAD;
        if let Some(next) = words.get(last + 1) {
            end = end.min(next.start - NEXT_WORD_GUARD).max(words[last].end);
        }
        cuts.push(Cut { start, end });
    }
    cuts
}

/// Seconds removed from a sentence by cuts.
pub fn item_cut_secs(item: &Item, remove_fillers: bool) -> f64 {
    item_cuts(item, remove_fillers).iter().map(|c| c.end - c.start).sum()
}

/// Past the spoken audio, so the end of the last word is never clipped.
const SPOKEN_TAIL_PAD: f64 = 0.02;

/// How far past a sentence's edge to look for sound that its transcript times missed.
const SLOT_REACH: f64 = 0.2;

/// The stretch of recording each sentence's replacement covers. For a re-spoken sentence this is its
/// transcript time widened over the sound just outside it (Whisper's times run early, so word tails and
/// onsets would otherwise play next to the new voice), never reaching past halfway to a neighbour.
pub fn slots(items: &[Item], speech: Option<&SpeechMap>) -> Vec<(f64, f64)> {
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let (start, end) = (item.sentence.start, item.sentence.end);
            let respoken = edit_kind(item) == EditKind::Respeak && !matches!(item.status, Status::KeptOriginal { .. });
            let Some(speech) = speech.filter(|_| respoken) else { return (start, end) };
            let floor = i.checked_sub(1).map_or(0.0, |p| ((items[p].sentence.end + start) / 2.0).min(start));
            let ceil = items.get(i + 1).map_or(f64::MAX, |n| ((end + n.sentence.start) / 2.0).max(end));
            let lo = speech.island_near(start + 0.02, SLOT_REACH).map_or(start, |(a, _)| a.min(start)).max(floor);
            let hi = speech.island_near(end - 0.02, SLOT_REACH).map_or(end, |(_, b)| b.max(end)).min(ceil);
            (lo, hi)
        })
        .collect()
}

/// A re-spoken sentence is usually shorter than the one it replaces. The time left over in its
/// slot is removed rather than padded with silence.
fn unused_slot(item: &Item, slot: (f64, f64), fps: f64) -> Option<Cut> {
    if edit_kind(item) != EditKind::Respeak {
        return None;
    }
    let Status::Generated { text, tts_secs, speed, .. } = &item.status else { return None };
    if text != item.rewrite.trim() {
        return None;
    }
    let spoken_end = slot.0 + tts_secs / speed + SPOKEN_TAIL_PAD;
    // Round the start up to a frame so the speech is never cut short.
    Some(Cut { start: (spoken_end * fps).ceil() / fps, end: slot.1 })
}

/// Every cut for the project, snapped to the video's frame grid so audio and video stay in sync.
/// `speech` (the recording's own sound) lets filler cuts follow the real sound, not just the
/// transcript's word times.
pub fn cuts_for(items: &[Item], fps: f64, duration: f64, remove_fillers: bool, speech: Option<&SpeechMap>) -> Vec<Cut> {
    let ctx = speech.map(|speech| {
        let mut kept_words: Vec<Word> = items
            .iter()
            .flat_map(|item| {
                let flags = cut_flags(item, remove_fillers);
                item.sentence.display_words().into_iter().zip(flags).filter(|(_, cut)| !cut).map(|(w, _)| w).collect::<Vec<_>>()
            })
            .collect();
        kept_words.sort_by(|a, b| a.point().total_cmp(&b.point()));
        let kept = kept_words.iter().map(Word::point).collect();
        let kept_spans = kept_words.iter().map(|w| (w.start, w.end)).collect();
        CutContext { speech, kept, kept_spans }
    });
    let snap = |t: f64| ((t * fps).round() / fps).clamp(0.0, duration);
    let slots = slots(items, speech);
    let mut cuts: Vec<Cut> = items
        .iter()
        .zip(&slots)
        .flat_map(|(i, slot)| {
            item_cuts_in(i, remove_fillers, ctx.as_ref())
                .into_iter().map(|c| Cut { start: snap(c.start), end: snap(c.end) }).chain(unused_slot(i, *slot, fps).map(|c| Cut { start: c.start.clamp(0.0, duration), end: snap(c.end) }))
        })
        .filter(|c| c.end > c.start)
        .collect();
    cuts.sort_by(|a, b| a.start.total_cmp(&b.start));

    let mut merged: Vec<Cut> = Vec::new();
    for cut in cuts {
        match merged.last_mut() {
            Some(last) if cut.start <= last.end => last.end = last.end.max(cut.end),
            _ => merged.push(cut),
        }
    }
    merged
}

/// The parts of the recording that remain, in order, with a map between original and edited time.
#[derive(Clone, Debug, PartialEq)]
pub struct Segments {
    ranges: Vec<(f64, f64)>,
    offsets: Vec<f64>,
    total: f64,
}

impl Segments {
    pub fn new(cuts: &[Cut], duration: f64) -> Self {
        let mut ranges = Vec::new();
        let mut at = 0.0;
        for cut in cuts {
            if cut.start > at {
                ranges.push((at, cut.start));
            }
            at = at.max(cut.end);
        }
        if at < duration {
            ranges.push((at, duration));
        }
        if ranges.is_empty() {
            ranges.push((0.0, duration));
        }
        let mut offsets = Vec::with_capacity(ranges.len());
        let mut total = 0.0;
        for (a, b) in &ranges {
            offsets.push(total);
            total += b - a;
        }
        Self { ranges, offsets, total }
    }

    pub fn ranges(&self) -> &[(f64, f64)] {
        &self.ranges
    }

    /// Where segment `i` sits on the edited timeline.
    pub fn edited_range(&self, i: usize) -> (f64, f64) {
        (self.offsets[i], self.offsets[i] + self.ranges[i].1 - self.ranges[i].0)
    }

    pub fn edited_duration(&self) -> f64 {
        self.total
    }

    pub fn is_identity(&self) -> bool {
        self.ranges.len() == 1 && self.ranges[0].0 == 0.0
    }

    pub fn to_edited(&self, original: f64) -> f64 {
        for (i, (a, b)) in self.ranges.iter().enumerate() {
            if original < *a {
                return self.offsets[i];
            }
            if original <= *b {
                return self.offsets[i] + original - a;
            }
        }
        self.total
    }

    pub fn segment_at_edited(&self, edited: f64) -> usize {
        self.offsets.partition_point(|o| *o <= edited).saturating_sub(1)
    }

    pub fn to_original(&self, edited: f64) -> f64 {
        let i = self.segment_at_edited(edited);
        let (a, b) = self.ranges[i];
        a + (edited - self.offsets[i]).clamp(0.0, b - a)
    }

    /// A time inside a cut belongs to the next kept moment: where playback would actually resume.
    pub fn snap_forward(&self, original: f64) -> f64 {
        match self.ranges.iter().find(|(_, b)| original <= *b) {
            Some((a, _)) if original < *a => *a,
            Some(_) => original,
            None => self.ranges.last().map_or(original, |r| r.1),
        }
    }

    /// Remove the cut ranges from audio, fading each join.
    pub fn apply_to_audio(&self, samples: &[f32], rate: u32) -> Vec<f32> {
        let fade = ((rate as f64 * JOIN_FADE_SECS) as usize).max(1);
        let last = self.ranges.len() - 1;
        let mut out = Vec::new();
        for (i, (a, b)) in self.ranges.iter().enumerate() {
            let start = ((a * rate as f64).round() as usize).min(samples.len());
            let end = ((b * rate as f64).round() as usize).clamp(start, samples.len());
            let mut piece = samples[start..end].to_vec();
            let n = fade.min(piece.len() / 2);
            for k in 0..n {
                let g = k as f32 / n as f32;
                if i > 0 {
                    piece[k] *= g;
                }
                if i < last {
                    let idx = piece.len() - 1 - k;
                    piece[idx] *= g;
                }
            }
            out.extend(piece);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Status;
    use crate::transcript::{Sentence, Word};

    fn item(words: &[(&str, f64, f64)], rewrite: &str, approved: bool) -> Item {
        let words: Vec<Word> = words.iter().map(|(t, s, e)| Word { text: t.to_string(), start: *s, end: *e, anchor: None }).collect();
        Item {
            needs_fix: true,
            rewrite: rewrite.to_string(),
            approved,
            ..Item::new(Sentence {
                id: 0,
                text: words.iter().map(|w| w.text.clone()).collect::<Vec<_>>().join(" "),
                start: words[0].start,
                end: words[words.len() - 1].end,
                word_count: words.len(),
                heuristic_flags: vec![],
                words,
            })
        }
    }

    fn stutter(rewrite: &str, approved: bool) -> Item {
        item(
            &[("So", 4.0, 4.3), ("um", 4.375, 4.675), ("this", 4.75, 5.05), ("is", 5.125, 5.4), ("the", 5.5, 5.8), ("the", 5.875, 6.175), ("dashboard.", 6.25, 6.55)],
            rewrite,
            approved,
        )
    }

    #[test]
    fn edit_kind_depends_on_what_the_rewrite_does() {
        assert_eq!(edit_kind(&stutter("So this is the dashboard.", true)), EditKind::Cut);
        assert_eq!(edit_kind(&stutter("So this is the dashboard.", false)), EditKind::Keep, "not approved");
        assert_eq!(edit_kind(&stutter("", true)), EditKind::Keep);
        assert_eq!(edit_kind(&stutter("So um this is the the dashboard.", true)), EditKind::Keep, "unchanged");
        assert_eq!(edit_kind(&stutter("This is the main dashboard.", true)), EditKind::Respeak, "adds a word");
    }

    #[test]
    fn cuts_remove_each_deleted_run_with_the_pause_before_it() {
        let cuts = item_cuts(&stutter("So this is the dashboard.", true), false);
        assert_eq!(cuts.len(), 2);
        // "um": from the end of "So" to a hair past "um", stopping before "this".
        assert!((4.3..4.4).contains(&cuts[0].start), "starts just after \"So\" ends: {}", cuts[0].start);
        assert!(cuts[0].end >= 4.675 && cuts[0].end < 4.75);
        // second "the": from the end of the first "the".
        assert!((5.8..5.9).contains(&cuts[1].start), "starts just after the first \"the\" ends: {}", cuts[1].start);
        assert!(cuts[1].end >= 6.175 && cuts[1].end < 6.25);
    }

    #[test]
    fn consecutive_deleted_words_become_one_cut() {
        let it = item(&[("you", 0.0, 0.2), ("know", 0.3, 0.5), ("what", 0.6, 0.8), ("I", 0.9, 1.0), ("mean", 1.1, 1.4)], "I mean", true);
        let cuts = item_cuts(&it, false);
        assert_eq!(cuts.len(), 1);
        assert_eq!(cuts[0].start, 0.0, "no earlier word, so it starts at the first deleted word");
        assert!(cuts[0].end >= 0.8 && cuts[0].end < 0.9);
    }

    #[test]
    fn project_cuts_are_snapped_to_frames_and_merged() {
        let items = [stutter("So this is the dashboard.", true)];
        let cuts = cuts_for(&items, 10.0, 20.0, false, None);
        assert_eq!(cuts, vec![Cut { start: 4.3, end: 4.7 }, Cut { start: 5.8, end: 6.2 }]);
        let overlapping = [
            item(&[("a", 1.0, 1.1), ("uh", 1.2, 1.4), ("b", 1.5, 1.6)], "a b", true),
            item(&[("um", 1.35, 1.45), ("c", 1.5, 1.6)], "c", true),
        ];
        assert_eq!(cuts_for(&overlapping, 100.0, 5.0, false, None).len(), 1, "touching cuts merge");
        assert!(cuts_for(&[stutter("So this is the dashboard.", false)], 10.0, 20.0, false, None).is_empty());
    }

    #[test]
    fn a_shorter_respoken_sentence_gives_up_the_rest_of_its_slot() {
        let mut it = stutter("This is the main dashboard.", true); // adds "main": re-spoken
        assert_eq!(edit_kind(&it), EditKind::Respeak);
        assert!(cuts_for(&[it.clone()], 10.0, 20.0, false, None).is_empty(), "nothing to remove until it has been spoken");

        // Slot is 4.0-6.55. Speech takes 1.5s, so it ends at 5.5 (+pad): the rest is cut from the next frame.
        it.status = Status::Generated { text: "This is the main dashboard.".into(), wav: "x.wav".into(), tts_secs: 1.5, speed: 1.0 };
        assert_eq!(cuts_for(&[it.clone()], 10.0, 20.0, false, None), vec![Cut { start: 5.6, end: 6.6 }]);

        // Sped up: 1.65s of speech played at 1.1x occupies 1.5s.
        it.status = Status::Generated { text: "This is the main dashboard.".into(), wav: "x.wav".into(), tts_secs: 1.65, speed: 1.1 };
        assert_eq!(cuts_for(&[it.clone()], 10.0, 20.0, false, None), vec![Cut { start: 5.6, end: 6.6 }]);

        // Audio that is stale (the text was edited since) must not drive a cut.
        it.rewrite = "This is the main page.".into();
        assert!(cuts_for(&[it], 10.0, 20.0, false, None).is_empty());
    }

    #[test]
    fn a_respoken_sentence_that_fills_its_slot_cuts_nothing() {
        let mut it = stutter("This is the main dashboard.", true);
        it.status = Status::Generated { text: "This is the main dashboard.".into(), wav: "x.wav".into(), tts_secs: 2.54, speed: 1.0 };
        assert!(cuts_for(&[it], 10.0, 20.0, false, None).is_empty());
    }

    fn plain(words: &[(&str, f64, f64)]) -> Item {
        let mut it = item(words, "", false);
        it.needs_fix = false;
        it
    }

    #[test]
    fn filler_words_are_cut_from_sentences_that_were_not_flagged() {
        let it = plain(&[("And", 8.0, 8.35), ("uh", 8.4, 8.75), ("that's", 8.8, 9.15), ("it", 9.2, 9.5)]);
        assert_eq!(edit_kind(&it), EditKind::Keep);
        assert_eq!(cuts_for(std::slice::from_ref(&it), 10.0, 20.0, true, None), vec![Cut { start: 8.4, end: 8.8 }]);
        assert!(cuts_for(&[it], 10.0, 20.0, false, None).is_empty(), "the option can be turned off");
    }

    #[test]
    fn real_words_that_look_like_fillers_are_left_alone() {
        let it = plain(&[("Open", 1.0, 1.3), ("the", 1.4, 1.5), ("umbrella", 1.6, 2.0), ("Uh-huh", 2.1, 2.5)]);
        assert!(cuts_for(&[it], 10.0, 20.0, true, None).is_empty());
    }

    #[test]
    fn fillers_in_a_re_spoken_sentence_are_not_cut_separately() {
        let mut it = stutter("This is the main dashboard.", true);
        it.status = Status::Generated { text: "This is the main dashboard.".into(), wav: "x.wav".into(), tts_secs: 2.54, speed: 1.0 };
        assert!(cuts_for(&[it], 10.0, 20.0, true, None).is_empty(), "its original words never play");
    }

    #[test]
    fn fillers_are_cut_if_the_voice_could_not_be_generated() {
        let mut it = stutter("This is the main dashboard.", true); // would be re-spoken, but...
        it.status = Status::KeptOriginal { reason: "too long".into() };
        let cuts = cuts_for(&[it], 10.0, 20.0, true, None);
        assert_eq!(cuts, vec![Cut { start: 4.3, end: 4.7 }], "only the filler, not the words the rewrite would drop");
    }

    #[test]
    fn word_tokens_show_fillers_as_removed_unless_re_spoken() {
        let it = plain(&[("And", 8.0, 8.35), ("uh", 8.4, 8.75), ("that's", 8.8, 9.15)]);
        assert_eq!(word_tokens(&it, true), vec![Tok::Keep(0), Tok::Del(1), Tok::Keep(2)]);
        assert_eq!(word_tokens(&it, false), vec![Tok::Keep(0), Tok::Keep(1), Tok::Keep(2)]);
    }

    /// A sentence of unflagged words, each with an optional aligned anchor.
    fn anchored(words: &[(&str, f64, f64, Option<f64>)]) -> Item {
        let mut it = plain(&words.iter().map(|(t, s, e, _)| (*t, *s, *e)).collect::<Vec<_>>());
        for (w, (_, _, _, anchor)) in it.sentence.words.iter_mut().zip(words) {
            w.anchor = *anchor;
        }
        it
    }

    /// Voiced stretches as a speech map (10ms frames).
    fn sound(spans: &[(f64, f64)], total: f64) -> SpeechMap {
        SpeechMap::from_flags(&(0..(total * 100.0) as usize).map(|i| spans.iter().any(|(a, b)| (i as f64 / 100.0) >= *a && (i as f64 / 100.0) < *b)).collect::<Vec<_>>())
    }

    fn inside(cuts: &[Cut], t: f64) -> bool {
        cuts.iter().any(|c| t > c.start && t < c.end)
    }

    #[test]
    fn a_filler_is_cut_where_its_sound_really_is_even_when_whisper_timed_it_wrong() {
        // Whisper: "Uh," lasts 0.04s at 3.08. The real "uh" is the stretch of sound 2.75-3.14,
        // which the aligner placed its anchor in (3.00). "Claude" follows after a pause.
        let it = anchored(&[("Uh,", 3.08, 3.12, Some(3.0)), ("Claude", 3.58, 3.58, Some(3.6)), ("was", 3.58, 3.82, Some(3.7))]);
        let map = sound(&[(2.75, 3.15), (3.40, 4.2)], 6.0);
        let cuts = cuts_for(std::slice::from_ref(&it), 100.0, 6.0, true, Some(&map));
        assert_eq!(cuts.len(), 1);
        assert!((2.72..2.78).contains(&cuts[0].start) && (3.13..3.18).contains(&cuts[0].end), "{cuts:?}");
        assert!(!inside(&cuts, 3.6) && !inside(&cuts, 3.7), "the words that stay are untouched");

        // Without the audio, the transcript's own times only reach a sliver of it.
        let legacy = cuts_for(&[it], 100.0, 6.0, true, None);
        assert!(legacy[0].end - legacy[0].start < 0.1, "{legacy:?}");
    }

    #[test]
    fn a_filler_glued_to_the_next_word_is_split_from_it_at_the_midpoint() {
        // One continuous stretch of sound, 21.56-22.30: "um" (anchor 21.68) then "I'm" (21.84).
        let it = anchored(&[("of,", 20.68, 21.04, Some(20.86)), ("um,", 21.68, 21.72, Some(21.68)), ("I'm", 21.72, 21.96, Some(21.84))]);
        let map = sound(&[(20.4, 21.04), (21.56, 22.30)], 23.0);
        let cuts = cuts_for(&[it], 100.0, 23.0, true, Some(&map));
        assert_eq!(cuts.len(), 1);
        assert!((cuts[0].end - 21.76).abs() < 0.02, "ends between the two anchors: {cuts:?}");
        assert!(cuts[0].start > 21.5 && cuts[0].start < 21.6, "starts at the edge of the sound: {cuts:?}");
        assert!(!inside(&cuts, 21.84) && !inside(&cuts, 20.86), "neither neighbour is cut");
    }

    #[test]
    fn without_an_anchor_or_a_nearby_sound_the_transcripts_times_are_used() {
        let words = [("And", 8.0, 8.35, None), ("uh", 8.4, 8.75, None), ("that's", 8.8, 9.15, None)];
        let map = sound(&[(8.0, 9.2)], 10.0);
        let legacy = cuts_for(&[anchored(&words)], 100.0, 10.0, true, None);
        assert_eq!(cuts_for(&[anchored(&words)], 100.0, 10.0, true, Some(&map)), legacy, "no anchor, no change");

        // An anchor far from Whisper's range can't be trusted either: here the sound is one
        // stretch shared with "that's" and "And", so there is nothing safe to cut but the legacy range.
        let lost = [("And", 8.0, 8.35, Some(8.2)), ("uh", 8.4, 8.75, Some(5.0)), ("that's", 8.8, 9.15, Some(9.0))];
        assert_eq!(cuts_for(&[anchored(&lost)], 100.0, 10.0, true, Some(&map)), legacy);
    }

    #[test]
    fn when_the_anchor_is_wrong_whispers_range_is_used_if_the_sound_there_is_unclaimed() {
        // Measured on a real recording: Whisper had "um," right (23.34-23.78) and the aligner put
        // its anchor in the following pause (24.01).
        let it = anchored(&[("of,", 22.74, 23.30, Some(23.0)), ("um,", 23.34, 23.78, Some(24.01)), ("which", 24.44, 24.72, Some(24.55))]);
        let map = sound(&[(22.74, 23.30), (23.40, 23.66), (24.44, 24.8)], 26.0);
        let cuts = cuts_for(&[it], 100.0, 26.0, true, Some(&map));
        assert_eq!(cuts.len(), 1);
        assert!((cuts[0].start - 23.385).abs() < 0.02 && (cuts[0].end - 23.675).abs() < 0.02, "just the um: {cuts:?}");
        assert!(!inside(&cuts, 23.0) && !inside(&cuts, 24.55));
    }

    #[test]
    fn an_anchor_inside_a_word_that_stays_is_not_trusted() {
        // Measured on a real recording: "uh," is at 16.34-16.62, but the aligner anchored it at
        // 17.20, inside "everything" (17.10-17.46). Cutting there would clip the word and leave the uh.
        let it = anchored(&[("of,", 15.86, 16.28, Some(16.0)), ("uh,", 16.34, 16.62, Some(17.2)), ("everything", 17.10, 17.46, Some(17.4))]);
        let map = sound(&[(15.8, 16.62), (17.12, 18.07)], 20.0);
        let cuts = cuts_for(&[it], 100.0, 20.0, true, Some(&map));
        assert!(!inside(&cuts, 17.4) && !inside(&cuts, 17.2), "the word that stays is untouched: {cuts:?}");
        assert!(inside(&cuts, 16.5), "the uh itself is cut: {cuts:?}");
    }

    #[test]
    fn whispers_range_is_not_used_when_another_word_claims_that_sound() {
        // Whisper says "uh" is at 1.96, but that sound is the word "oh" (anchor 2.1): leave it.
        let it = anchored(&[("Uh", 1.96, 1.96, Some(5.0)), ("oh", 1.96, 2.64, Some(2.1))]);
        let map = sound(&[(1.8, 2.4)], 4.0);
        let cuts = cuts_for(&[it], 100.0, 4.0, true, Some(&map));
        assert!(!inside(&cuts, 2.1), "the real word is never cut: {cuts:?}");
    }

    #[test]
    fn a_long_stretch_of_sound_is_not_mistaken_for_one_filler() {
        let words = [("And", 8.0, 8.35, Some(8.2)), ("uh", 8.4, 8.75, Some(8.5)), ("that's", 8.8, 9.15, Some(9.0))];
        let long = sound(&[(2.0, 7.0)], 10.0); // the anchor is not even in it, and it is far too long anyway
        assert_eq!(cuts_for(&[anchored(&words)], 100.0, 10.0, true, Some(&long)), cuts_for(&[anchored(&words)], 100.0, 10.0, true, None));
        let huge = sound(&[(7.0, 10.0)], 10.0);
        assert_eq!(cuts_for(&[anchored(&words)], 100.0, 10.0, true, Some(&huge)), cuts_for(&[anchored(&words)], 100.0, 10.0, true, None));
    }

    #[test]
    fn neighbouring_sentences_are_protected_too() {
        // The filler is first in its sentence and its sound is glued to the last word of the one before.
        let before = anchored(&[("see", 9.0, 9.4, Some(9.2))]);
        let filler = anchored(&[("uh", 9.5, 9.5, Some(9.6)), ("so", 9.9, 10.2, Some(10.05))]);
        let map = sound(&[(9.0, 9.8)], 12.0);
        let cuts = cuts_for(&[before, filler], 100.0, 12.0, true, Some(&map));
        assert!(!inside(&cuts, 9.2), "the last word of the previous sentence stays: {cuts:?}");
        assert!(inside(&cuts, 9.7), "but the filler's share of the sound goes: {cuts:?}");
    }

    #[test]
    fn segments_map_between_original_and_edited_time() {
        let segs = Segments::new(&[Cut { start: 2.0, end: 3.0 }, Cut { start: 5.0, end: 6.0 }], 10.0);
        assert_eq!(segs.ranges(), &[(0.0, 2.0), (3.0, 5.0), (6.0, 10.0)]);
        assert_eq!(segs.edited_duration(), 8.0);
        assert_eq!(segs.to_edited(1.0), 1.0);
        assert_eq!(segs.to_edited(4.0), 3.0);
        assert_eq!(segs.to_edited(2.5), 2.0, "inside a cut collapses to the cut point");
        assert_eq!(segs.to_edited(10.0), 8.0);
        assert_eq!(segs.to_original(3.0), 4.0);
        assert_eq!(segs.to_original(2.0), 3.0, "a boundary resolves to the start of the next segment");
        assert_eq!(segs.to_original(99.0), 10.0);
        assert_eq!(segs.segment_at_edited(4.5), 2);
        assert_eq!(segs.snap_forward(2.5), 3.0);
        assert_eq!(segs.snap_forward(1.0), 1.0);
        assert_eq!(segs.snap_forward(99.0), 10.0);
    }

    #[test]
    fn no_cuts_is_the_identity() {
        let segs = Segments::new(&[], 7.0);
        assert!(segs.is_identity());
        assert_eq!(segs.to_edited(3.0), 3.0);
        assert_eq!(segs.to_original(3.0), 3.0);
    }

    #[test]
    fn audio_loses_exactly_the_cut_ranges_and_keeps_the_rest_bit_exact() {
        let rate = 1000;
        let samples: Vec<f32> = (0..10_000).map(|i| (i as f32 * 0.001).sin() * 0.5 + 0.6).collect();
        let segs = Segments::new(&[Cut { start: 2.0, end: 3.0 }], 10.0);
        let out = segs.apply_to_audio(&samples, rate);
        assert_eq!(out.len(), 9_000);
        assert_eq!(&out[..1_900], &samples[..1_900], "before the join is untouched");
        assert_eq!(&out[2_100..8_900], &samples[3_100..9_900], "after the join is untouched");
        assert!(out[1_999].abs() < samples[1_999].abs(), "fade-out at the join");
        assert_eq!(out[2_000], 0.0, "fade-in starts silent");
    }

    #[test]
    fn respoken_slot_widens_over_word_tails_but_stops_halfway_to_a_neighbour() {
        let a = item(&[("One", 1.0, 1.4), ("two.", 1.5, 1.9)], "One too.", true);
        let b = item(&[("Three", 2.2, 2.6), ("four.", 2.7, 3.0)], "Three for.", true);
        // Sound runs 0.1s past "two." and starts 0.08s before "Three".
        let map = sound(&[(0.95, 2.0), (2.12, 3.2)], 5.0);
        let got = slots(&[a.clone(), b.clone()], Some(&map));
        assert!((got[0].0 - 0.95).abs() < 0.011 && (got[0].1 - 2.0).abs() < 0.011, "{got:?}");
        assert!((got[1].0 - 2.12).abs() < 0.011 && (got[1].1 - 3.2).abs() < 0.011, "{got:?}");

        // Glued together, the boundary is halfway between the sentences, never inside the neighbour.
        let glued = sound(&[(0.95, 3.2)], 5.0);
        let got = slots(&[a.clone(), b.clone()], Some(&glued));
        assert!((got[0].1 - 2.05).abs() < 1e-9 && (got[1].0 - 2.05).abs() < 1e-9, "{got:?}");

        // Without the sound map, or when not re-spoken, the slot is just the sentence.
        assert_eq!(slots(std::slice::from_ref(&a), None), vec![(1.0, 1.9)]);
        let unchanged = item(&[("One", 1.0, 1.4), ("two.", 1.5, 1.9)], "One two.", true);
        assert_eq!(slots(&[unchanged], Some(&map)), vec![(1.0, 1.9)]);
    }
}
