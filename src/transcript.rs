use serde::{Deserialize, Serialize};

pub const PAUSE_SPLIT_SECS: f64 = 0.8;
pub const SOFT_SPLIT_SECS: f64 = 4.0;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
    /// A time known to fall inside the spoken word, from forced alignment. Whisper's own
    /// start/end are unreliable for short sounds like "um"; this is not.
    #[serde(default)]
    pub anchor: Option<f64>,
}

impl Word {
    /// Where the word is, as precisely as we know.
    pub fn point(&self) -> f64 {
        self.anchor.unwrap_or((self.start + self.end) / 2.0)
    }

    pub fn shifted(&self, by: f64) -> Word {
        Word { text: self.text.clone(), start: self.start + by, end: self.end + by, anchor: self.anchor.map(|a| a + by) }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Sentence {
    pub id: usize,
    pub text: String,
    pub start: f64,
    pub end: f64,
    pub word_count: usize,
    pub heuristic_flags: Vec<String>,
    /// Per-word timing. Empty in projects saved before this field existed.
    #[serde(default)]
    pub words: Vec<Word>,
}

impl Sentence {
    pub fn duration(&self) -> f64 {
        self.end - self.start
    }

    /// The sentence's words with timing, spreading them evenly if none were saved.
    pub fn display_words(&self) -> Vec<Word> {
        if !self.words.is_empty() {
            return self.words.clone();
        }
        let parts: Vec<&str> = self.text.split_whitespace().collect();
        let step = self.duration() / parts.len().max(1) as f64;
        parts
            .iter()
            .enumerate()
            .map(|(i, t)| Word { text: t.to_string(), start: self.start + i as f64 * step, end: self.start + (i + 1) as f64 * step, anchor: None })
            .collect()
    }

    pub fn words_per_sec(&self) -> f64 {
        if self.duration() <= 0.0 {
            0.0
        } else {
            self.word_count as f64 / self.duration()
        }
    }
}

const FILLERS: &[&str] = &["um", "umm", "uh", "uhh", "uhm", "ah", "er", "erm", "hmm", "mm", "mmm", "eh"];

fn normalize(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-')
        .to_lowercase()
}

/// A standalone filler sound (um, uh, hmm...), ignoring case and punctuation.
pub fn is_filler(word: &str) -> bool {
    FILLERS.contains(&normalize(word).as_str())
}

pub fn heuristic_flags(text: &str) -> Vec<String> {
    let mut flags = Vec::new();
    let tokens: Vec<String> = text.split_whitespace().map(normalize).collect();

    if tokens.iter().any(|t| FILLERS.contains(&t.as_str())) {
        flags.push("filler word".to_string());
    }
    if tokens
        .windows(2)
        .any(|w| !w[0].is_empty() && w[0] == w[1] && w[0].len() > 1)
    {
        flags.push("repeated word".to_string());
    }
    let has_fragment = text
        .split_whitespace()
        .any(|w| w.len() > 1 && (w.ends_with('-') || w.ends_with('\u{2014}')) && w.chars().next().is_some_and(|c| c.is_alphabetic()));
    if has_fragment {
        flags.push("cut-off fragment".to_string());
    }
    flags
}

fn ends_sentence(word: &str) -> bool {
    let trimmed = word.trim_end_matches(['"', '\'', ')', ']']);
    trimmed.ends_with(['.', '?', '!'])
}

/// Speech-to-text often comma-splices long runs of speech. Past `SOFT_SPLIT_SECS`, break at a
/// clause boundary, but never inside a stutter ("the, the") or right before a filler.
fn soft_split(current: &[&Word], word: &Word, next: Option<&Word>) -> bool {
    let Some(next) = next else { return false };
    let long_enough = word.end - current[0].start >= SOFT_SPLIT_SECS;
    let clause_end = word.text.ends_with([',', ';', ':']);
    let (this, following) = (normalize(&word.text), normalize(&next.text));
    long_enough && clause_end && this != following && !FILLERS.contains(&following.as_str())
}

pub fn split_sentences(words: &[Word]) -> Vec<Sentence> {
    let mut sentences = Vec::new();
    let mut current: Vec<&Word> = Vec::new();

    let flush = |current: &mut Vec<&Word>, sentences: &mut Vec<Sentence>| {
        if current.is_empty() {
            return;
        }
        let text = current
            .iter()
            .map(|w| w.text.trim())
            .collect::<Vec<_>>()
            .join(" ");
        let flags = heuristic_flags(&text);
        sentences.push(Sentence {
            id: sentences.len(),
            start: current[0].start,
            end: current[current.len() - 1].end,
            word_count: current.len(),
            words: current.iter().map(|w| (*w).clone()).collect(),
            text,
            heuristic_flags: flags,
        });
        current.clear();
    };

    for (i, word) in words.iter().enumerate() {
        current.push(word);
        let next = words.get(i + 1);
        let gap_after = next.map(|n| n.start - word.end).unwrap_or(f64::INFINITY);
        if ends_sentence(&word.text) || gap_after > PAUSE_SPLIT_SECS || soft_split(&current, word, next) {
            flush(&mut current, &mut sentences);
        }
    }
    flush(&mut current, &mut sentences);
    sentences
}

#[derive(Debug, PartialEq, Clone)]
pub enum Tok {
    /// Original word `i`, unchanged.
    Keep(usize),
    /// Original word `i`, removed by the rewrite.
    Del(usize),
    /// A word that only exists in the rewrite.
    Ins(String),
}

fn comparable(word: &str) -> String {
    word.chars().filter(|c| c.is_alphanumeric() || *c == '\'').flat_map(char::to_lowercase).collect()
}

/// Word-level diff of a sentence against its rewrite, ignoring case and punctuation.
pub fn diff_tokens(original: &[Word], rewrite: &str) -> Vec<Tok> {
    let new: Vec<&str> = rewrite.split_whitespace().collect();
    let a: Vec<String> = original.iter().map(|w| comparable(&w.text)).collect();
    let b: Vec<String> = new.iter().map(|w| comparable(w)).collect();
    let same = |i: usize, j: usize| !a[i].is_empty() && a[i] == b[j];
    let (n, m) = (a.len(), b.len());

    let mut table = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i][j] = if same(i, j) { table[i + 1][j + 1] + 1 } else { table[i + 1][j].max(table[i][j + 1]) };
        }
    }

    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < n && j < m {
        if same(i, j) {
            out.push(Tok::Keep(i));
            i += 1;
            j += 1;
        } else if table[i + 1][j] >= table[i][j + 1] {
            out.push(Tok::Del(i));
            i += 1;
        } else {
            out.push(Tok::Ins(new[j].to_string()));
            j += 1;
        }
    }
    out.extend((i..n).map(Tok::Del));
    out.extend(new[j..].iter().map(|w| Tok::Ins(w.to_string())));
    out
}

/// How many deleted words are real content: not a filler sound, an accidental repeat ("the the"),
/// or a cut-off fragment ("th-"). Those are the only deletions that are safe to apply unseen.
pub fn content_deletions(original: &[Word], toks: &[Tok]) -> usize {
    let same = |a: usize, b: usize| {
        let (x, y) = (comparable(&original[a].text), comparable(&original[b].text));
        !x.is_empty() && x == y
    };
    toks.iter()
        .filter_map(|t| if let Tok::Del(i) = t { Some(*i) } else { None })
        .filter(|&i| {
            let word = &original[i].text;
            let fragment = word.len() > 1 && word.ends_with(['-', '\u{2014}']);
            let repeat = (i > 0 && same(i - 1, i)) || (i + 1 < original.len() && same(i, i + 1));
            !(is_filler(word) || fragment || repeat)
        })
        .count()
}

/// Typical speaking rate (words/sec) over clean, reasonably long sentences.
pub fn baseline_wps(sentences: &[Sentence]) -> f64 {
    let mut rates: Vec<f64> = sentences
        .iter()
        .filter(|s| s.word_count >= 4 && s.heuristic_flags.is_empty())
        .map(|s| s.words_per_sec())
        .filter(|r| *r > 0.0)
        .collect();
    if rates.is_empty() {
        return 2.6;
    }
    rates.sort_by(|a, b| a.total_cmp(b));
    rates[rates.len() / 2].clamp(2.0, 3.5)
}

/// Word budget for a rewrite so that it is expected to take ~90% of the slot.
pub fn word_budget(duration: f64, wps: f64) -> usize {
    ((duration * wps * 0.9).floor() as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, start: f64, end: f64) -> Word {
        Word { text: text.into(), start, end, anchor: None }
    }

    #[test]
    fn splits_on_terminal_punctuation() {
        let words = [w("Hello", 0.0, 0.4), w("there.", 0.5, 0.9), w("Next", 1.0, 1.3), w("one.", 1.4, 1.8)];
        let s = split_sentences(&words);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].text, "Hello there.");
        assert_eq!((s[0].start, s[0].end), (0.0, 0.9));
        assert_eq!(s[1].id, 1);
    }

    #[test]
    fn splits_on_long_pause() {
        let words = [w("one", 0.0, 0.3), w("two", 0.35, 0.6), w("three", 2.0, 2.4)];
        let s = split_sentences(&words);
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].text, "three");
    }

    fn run(texts: &[&str], step: f64) -> Vec<Word> {
        texts.iter().enumerate().map(|(i, t)| w(t, i as f64 * step, i as f64 * step + step * 0.8)).collect()
    }

    #[test]
    fn long_comma_spliced_speech_is_split_at_a_clause_boundary() {
        // 0.5s per word: the comma after word 9 is the first clause end past 4s.
        let words = run(
            &["we", "open", "the", "main", "page,", "then", "we", "filter", "the", "data,", "and", "export", "it."],
            0.5,
        );
        let s = split_sentences(&words);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].text, "we open the main page, then we filter the data,");
        assert_eq!(s[1].text, "and export it.");
    }

    #[test]
    fn short_comma_clauses_are_not_split() {
        let words = run(&["yes,", "we", "can,", "and", "will."], 0.5);
        assert_eq!(split_sentences(&words).len(), 1);
    }

    #[test]
    fn soft_split_never_lands_inside_a_stutter_or_before_a_filler() {
        let stutter = run(&["a", "b", "c", "d", "e", "f", "g", "h", "the,", "the", "end."], 0.5);
        assert_eq!(split_sentences(&stutter).len(), 1, "no split between 'the,' and 'the'");
        let filler = run(&["a", "b", "c", "d", "e", "f", "g", "h", "page,", "um", "end."], 0.5);
        assert_eq!(split_sentences(&filler).len(), 1, "no split before a filler");
    }

    #[test]
    fn flags_fillers_repeats_and_fragments() {
        assert_eq!(heuristic_flags("So um we start here."), vec!["filler word"]);
        assert_eq!(heuristic_flags("We we start here."), vec!["repeated word"]);
        assert_eq!(heuristic_flags("Click th- the button."), vec!["cut-off fragment"]);
        assert!(heuristic_flags("Click the button.").is_empty());
    }

    fn words(text: &str) -> Vec<Word> {
        text.split_whitespace().enumerate().map(|(i, t)| w(t, i as f64, i as f64 + 0.5)).collect()
    }

    #[test]
    fn diff_marks_removed_fillers_and_stutters_without_inserting_anything() {
        let orig = words("So, um, this is the, the dashboard, uh, where we track every metric,");
        let toks = diff_tokens(&orig, "So this is the dashboard where we track every metric,");
        assert!(toks.iter().all(|t| !matches!(t, Tok::Ins(_))));
        let deleted: Vec<_> = toks.iter().filter_map(|t| if let Tok::Del(i) = t { Some(orig[*i].text.as_str()) } else { None }).collect();
        assert_eq!(deleted.len(), 3);
        assert!(deleted.contains(&"um,") && deleted.contains(&"uh,"));
        assert_eq!(toks.iter().filter(|t| matches!(t, Tok::Keep(_))).count(), orig.len() - 3);
    }

    #[test]
    fn diff_shows_replaced_words_as_delete_then_insert() {
        let orig = words("open the thing");
        assert_eq!(
            diff_tokens(&orig, "open the settings"),
            vec![Tok::Keep(0), Tok::Keep(1), Tok::Del(2), Tok::Ins("settings".into())]
        );
    }

    #[test]
    fn only_fillers_repeats_and_fragments_count_as_safe_deletions() {
        let orig = words("So, um, this is the, the dashboard, uh, where we track");
        let safe = diff_tokens(&orig, "So this is the dashboard where we track");
        assert_eq!(content_deletions(&orig, &safe), 0, "um, a repeated the, and uh");

        let orig = words("Let's see, oh gosh, there's still some, uh, successes");
        let risky = diff_tokens(&orig, "There's still some successes");
        assert_eq!(content_deletions(&orig, &risky), 4, "Let's see, oh gosh are real words");

        let orig = words("Click th- the button");
        assert_eq!(content_deletions(&orig, &diff_tokens(&orig, "Click the button")), 0, "a cut-off fragment");

        let orig = words("open the thing");
        assert_eq!(content_deletions(&orig, &diff_tokens(&orig, "open the settings")), 1, "a substitution drops a real word");
    }

    #[test]
    fn diff_ignores_case_and_punctuation() {
        let orig = words("Hello, World.");
        assert_eq!(diff_tokens(&orig, "hello world"), vec![Tok::Keep(0), Tok::Keep(1)]);
    }

    #[test]
    fn display_words_fall_back_to_even_spacing_for_old_projects() {
        let s = Sentence { id: 0, text: "a b c d".into(), start: 10.0, end: 12.0, word_count: 4, heuristic_flags: vec![], words: vec![] };
        let d = s.display_words();
        assert_eq!(d.len(), 4);
        assert_eq!((d[0].start, d[3].end), (10.0, 12.0));
    }

    #[test]
    fn is_filler_ignores_case_and_punctuation_but_not_real_words() {
        assert!(is_filler("Um,") && is_filler("uh.") && is_filler("HMM"));
        assert!(!is_filler("umbrella") && !is_filler("Uh-huh") && !is_filler("the"));
    }

    #[test]
    fn umbrella_is_not_a_filler() {
        assert!(heuristic_flags("Open the umbrella.").is_empty());
    }

    #[test]
    fn budget_is_ninety_percent_of_slot() {
        assert_eq!(word_budget(4.0, 2.5), 9);
        assert_eq!(word_budget(0.1, 2.5), 1);
    }
}
