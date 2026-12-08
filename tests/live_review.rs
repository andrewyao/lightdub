//! Re-run Claude's review on the sentences of a saved project and show what it would change.
//!   LIGHTDUB_PROJECT=~/Movies/lightdub/rec-123 cargo test --test live_review -- --ignored --nocapture
use lightdub::claude_cli::ClaudeCli;
use lightdub::project::Project;
use lightdub::services::{ReviewInput, Rewriter};
use lightdub::transcript::{content_deletions, diff_tokens, word_budget};
use std::path::PathBuf;

#[test]
#[ignore = "calls the claude CLI on a saved project"]
fn show_what_claude_would_change() {
    let Some(dir) = std::env::var_os("LIGHTDUB_PROJECT").map(PathBuf::from) else {
        eprintln!("set LIGHTDUB_PROJECT to a project folder");
        return;
    };
    let project = Project::load(&dir).unwrap();
    let inputs: Vec<ReviewInput> = project
        .items
        .iter()
        .map(|i| ReviewInput {
            id: i.sentence.id,
            text: i.sentence.text.clone(),
            duration_secs: (i.sentence.duration() * 100.0).round() / 100.0,
            max_words: word_budget(i.sentence.duration(), project.baseline_wps),
            heuristic_flags: i.sentence.heuristic_flags.clone(),
        })
        .collect();
    let results = ClaudeCli::new().unwrap().review(&inputs).unwrap();
    for (item, r) in project.items.iter().zip(&results) {
        let words = item.sentence.display_words();
        let dropped = if r.needs_fix { content_deletions(&words, &diff_tokens(&words, &r.rewrite)) } else { 0 };
        let verdict = match (r.needs_fix, dropped) {
            (false, _) => "leave as is".to_string(),
            (true, 0) => "AUTO-APPLY".to_string(),
            (true, n) => format!("NEEDS OK (drops {n} real words)"),
        };
        eprintln!("#{} [{verdict}]\n   was: {}\n   now: {}", item.sentence.id, item.sentence.text, if r.needs_fix { &r.rewrite } else { "(unchanged)" });
    }
}
