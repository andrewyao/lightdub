use anyhow::{Context, Result, bail};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::time::Duration;

use crate::services::{ReviewInput, ReviewResult, Rewriter};

const URL: &str = "https://api.anthropic.com/v1/messages";

pub const REVIEW_SYSTEM: &str = "You clean up transcripts of a person narrating a screen recording. \
The recording itself will be edited to match your rewrite, so every word you delete is cut from the \
video. Be conservative: the speaker's words are theirs.\n\
You may remove ONLY these things:\n\
1. filler sounds: um, uh, er, ah, hmm;\n\
2. an accidental repeat (a stutter), e.g. 'the the' or 'we, we': remove one copy;\n\
3. a cut-off word fragment such as 'th-'.\n\
Never remove or change anything else. Keep every real word, including casual ones: 'so', 'okay', \
'like', 'you know', 'I mean', 'actually', 'let's see', 'oh gosh', 'sorry', asides and jokes. Do not \
shorten, summarise, reorder, fix grammar, or reword. A rewrite must be the original sentence with \
only those things removed, every remaining word exactly as spoken and in the same order. Never leave \
a sentence incomplete or dangling.\n\
If a sentence is fine, or would need anything beyond the three removals above to improve, set \
needs_fix=false and leave rewrite empty. When in doubt, leave it alone. Reason is a few words.";

pub const NARRATE_SYSTEM: &str = "You rewrite the transcript of a person narrating a screen recording into one \
cohesive, polished narration. It will be spoken aloud in the speaker's cloned voice over the same video, \
and nothing has to line up word for word, so you are free to restructure.\n\
Remove filler sounds, stutters, false starts, restarts and rambling. Merge, split, reorder and tighten \
sentences so the whole reads as one clear script with a beginning, middle and end and natural transitions; \
fix grammar and awkward phrasing. Keep the meaning, every technical term, first person and a casual, \
friendly tone. Do not add information the speaker did not say. Never exceed max_words. \
Reply with only the narration as plain paragraphs separated by blank lines: no headings, bullets or commentary.";

pub struct Claude {
    key: String,
    model: String,
    http: Client,
}

impl Claude {
    pub fn new(key: &str, model: &str) -> Result<Self> {
        let http = Client::builder().timeout(Duration::from_secs(300)).build()?;
        Ok(Self { key: key.trim().to_string(), model: model.to_string(), http })
    }

    fn post(&self, body: Value) -> Result<Value> {
        let resp = self
            .http
            .post(URL)
            .header("x-api-key", &self.key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .context("Anthropic request")?;
        let status = resp.status();
        let json: Value = resp.json().unwrap_or(Value::Null);
        if !status.is_success() {
            bail!("Anthropic API failed ({status}): {}", json["error"]["message"].as_str().unwrap_or("unknown error"));
        }
        Ok(json)
    }
}

pub const SHORTEN_SYSTEM: &str = "You shorten text from a spoken screen-recording narration: one sentence, or a whole script. Keep the meaning, tone, any technical terms and, for a script, its paragraph breaks. Reply with only the shortened text.";

pub fn review_prompt(items: &[ReviewInput]) -> Result<String> {
    Ok(format!("Sentences in order:\n{}", serde_json::to_string_pretty(items)?))
}

pub fn shorten_prompt(original: &str, current: &str, max_words: usize) -> String {
    format!(
        "Original (as spoken): {original}\nMy rewrite was too long when spoken aloud: {current}\nWrite a version of at most {max_words} words."
    )
}

pub fn narrate_prompt(transcript: &str, max_words: usize) -> String {
    format!("max_words: {max_words}\n\nTranscript:\n{transcript}")
}

pub fn review_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "results": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "integer"},
                        "needs_fix": {"type": "boolean"},
                        "reason": {"type": "string"},
                        "rewrite": {"type": "string"}
                    },
                    "required": ["id", "needs_fix", "reason", "rewrite"]
                }
            }
        },
        "required": ["results"]
    })
}

fn review_tool() -> Value {
    json!({
        "name": "report",
        "description": "Report the review result for every sentence.",
        "input_schema": review_schema()
    })
}

pub fn parse_review(response: &Value) -> Result<Vec<ReviewResult>> {
    let block = response["content"]
        .as_array()
        .and_then(|blocks| blocks.iter().find(|b| b["type"] == "tool_use"))
        .context("Claude did not return a tool result")?;
    serde_json::from_value(block["input"]["results"].clone()).context("malformed review results")
}

pub fn parse_text(response: &Value) -> Result<String> {
    response["content"]
        .as_array()
        .and_then(|blocks| blocks.iter().find(|b| b["type"] == "text"))
        .and_then(|b| b["text"].as_str())
        .map(|t| t.trim().trim_matches('"').trim().to_string())
        .context("Claude returned no text")
}

impl Claude {
    fn report(&self, system: &str, items: &[ReviewInput]) -> Result<Vec<ReviewResult>> {
        let body = json!({
            "model": self.model,
            "max_tokens": 8192,
            "system": system,
            "tools": [review_tool()],
            "tool_choice": {"type": "tool", "name": "report"},
            "messages": [{
                "role": "user",
                "content": review_prompt(items)?
            }]
        });
        parse_review(&self.post(body)?)
    }
}

impl Rewriter for Claude {
    fn structured(&self, prompt: &str, schema: &Value) -> Result<Value> {
        let reply = self.post(json!({
            "model": self.model, "max_tokens": 8192,
            "system": crate::sections::REWRITE_SYSTEM,
            "tools": [{"name": "report", "description": "Return the requested sections", "input_schema": schema}],
            "tool_choice": {"type": "tool", "name": "report"},
            "messages": [{"role": "user", "content": prompt}]
        }))?;
        if reply["stop_reason"] == "max_tokens" { bail!("section response was truncated; retry regeneration"); }
        reply["content"].as_array().and_then(|a| a.iter().find(|b| b["type"] == "tool_use" && b["name"] == "report"))
            .map(|b| b["input"].clone()).context("missing structured section response")
    }
    fn review(&self, items: &[ReviewInput]) -> Result<Vec<ReviewResult>> {
        self.report(REVIEW_SYSTEM, items)
    }

    fn narrate(&self, transcript: &str, max_words: usize) -> Result<String> {
        let body = json!({
            "model": self.model,
            "max_tokens": 8192,
            "system": NARRATE_SYSTEM,
            "messages": [{"role": "user", "content": narrate_prompt(transcript, max_words)}]
        });
        parse_text(&self.post(body)?)
    }

    fn shorten(&self, original: &str, current: &str, max_words: usize) -> Result<String> {
        let body = json!({
            "model": self.model,
            "max_tokens": 8192,
            "system": SHORTEN_SYSTEM,
            "messages": [{
                "role": "user",
                "content": shorten_prompt(original, current, max_words)
            }]
        });
        parse_text(&self.post(body)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tool_use_results() {
        let resp = json!({"content": [
            {"type": "text", "text": "ok"},
            {"type": "tool_use", "name": "report", "input": {"results": [
                {"id": 0, "needs_fix": false, "reason": "", "rewrite": ""},
                {"id": 1, "needs_fix": true, "reason": "filler", "rewrite": "Click the button."}
            ]}}
        ]});
        let r = parse_review(&resp).unwrap();
        assert_eq!(r.len(), 2);
        assert!(r[1].needs_fix);
        assert_eq!(r[1].rewrite, "Click the button.");
    }

    #[test]
    fn missing_tool_use_is_an_error() {
        assert!(parse_review(&json!({"content": [{"type": "text", "text": "hi"}]})).is_err());
    }

    #[test]
    fn text_reply_is_trimmed_and_unquoted() {
        let resp = json!({"content": [{"type": "text", "text": "  \"Click it.\"\n"}]});
        assert_eq!(parse_text(&resp).unwrap(), "Click it.");
    }
}
