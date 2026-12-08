use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::claude::{NARRATE_SYSTEM, REVIEW_SYSTEM, SHORTEN_SYSTEM, narrate_prompt, review_prompt, review_schema, shorten_prompt};
use crate::services::{ReviewInput, ReviewResult, Rewriter};

/// Rewrites via headless `claude -p`, using the user's existing Claude Code login (no API key).
pub struct ClaudeCli {
    bin: PathBuf,
}

/// GUI launches from Finder lack ~/.local/bin on PATH, so probe the usual spots.
pub fn find_claude() -> Option<PathBuf> {
    let home = dirs::home_dir();
    let candidates = [
        home.map(|h| h.join(".local/bin/claude")),
        Some(PathBuf::from("/opt/homebrew/bin/claude")),
        Some(PathBuf::from("/usr/local/bin/claude")),
    ];
    candidates.into_iter().flatten().find(|p| p.exists())
}

impl ClaudeCli {
    pub fn new() -> Result<Self> {
        let bin = find_claude().context("the `claude` CLI was not found (install Claude Code and run `claude` once to log in)")?;
        Ok(Self { bin })
    }

    fn run(&self, system: &str, prompt: &str, schema: Option<&Value>) -> Result<Value> {
        let mut cmd = Command::new(&self.bin);
        cmd.args(["-p", prompt, "--output-format", "json", "--no-session-persistence", "--system-prompt", system]);
        cmd.args(["--tools", ""]);
        if let Some(schema) = schema {
            cmd.args(["--json-schema", &schema.to_string()]);
        }
        // Neutral cwd so no project CLAUDE.md or settings are picked up.
        let output = cmd
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::null())
            .output()
            .context("failed to run the claude CLI")?;
        parse_cli_output(&String::from_utf8_lossy(&output.stdout), &String::from_utf8_lossy(&output.stderr))
    }
}

/// The CLI may print warnings before the JSON object, so parse from the first `{`.
pub fn parse_cli_output(stdout: &str, stderr: &str) -> Result<Value> {
    let start = stdout.find('{').with_context(|| format!("claude CLI produced no JSON. {}", stderr.trim()))?;
    let json: Value = serde_json::from_str(&stdout[start..]).context("claude CLI returned malformed JSON")?;
    if json["is_error"] == true {
        bail!("claude CLI error: {}", json["result"].as_str().unwrap_or("unknown error"));
    }
    Ok(json)
}

pub fn review_from_output(json: &Value) -> Result<Vec<ReviewResult>> {
    let results = match json.get("structured_output").filter(|v| !v.is_null()) {
        Some(v) => v["results"].clone(),
        // Fall back to a JSON reply in the text body if structured output was not populated.
        None => {
            let text = json["result"].as_str().context("claude CLI returned no result")?;
            let start = text.find('{').context("claude CLI reply had no JSON")?;
            let end = text.rfind('}').context("claude CLI reply had no JSON")?;
            serde_json::from_str::<Value>(&text[start..=end])?["results"].clone()
        }
    };
    serde_json::from_value(results).context("malformed review results")
}

impl Rewriter for ClaudeCli {
    fn structured(&self, prompt: &str, schema: &Value) -> Result<Value> {
        let reply = self.run(crate::sections::REWRITE_SYSTEM, prompt, Some(schema))?;
        if let Some(value) = reply.get("structured_output").filter(|v| !v.is_null()) { return Ok(value.clone()); }
        let text = reply["result"].as_str().context("no section response")?;
        let start = text.find('{').context("no section JSON")?;
        let end = text.rfind('}').context("incomplete section JSON")?;
        serde_json::from_str(&text[start..=end]).context("invalid section JSON")
    }
    fn review(&self, items: &[ReviewInput]) -> Result<Vec<ReviewResult>> {
        review_from_output(&self.run(REVIEW_SYSTEM, &review_prompt(items)?, Some(&review_schema()))?)
    }

    fn narrate(&self, transcript: &str, max_words: usize) -> Result<String> {
        let json = self.run(NARRATE_SYSTEM, &narrate_prompt(transcript, max_words), None)?;
        Ok(json["result"].as_str().context("claude CLI returned no text")?.trim().to_string())
    }

    fn shorten(&self, original: &str, current: &str, max_words: usize) -> Result<String> {
        let json = self.run(SHORTEN_SYSTEM, &shorten_prompt(original, current, max_words), None)?;
        let text = json["result"].as_str().context("claude CLI returned no text")?;
        Ok(text.trim().trim_matches('"').trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_warning_lines_before_json() {
        let out = "Warning: something blocked\n{\"is_error\":false,\"result\":\"ok\"}";
        assert_eq!(parse_cli_output(out, "").unwrap()["result"], "ok");
    }

    #[test]
    fn cli_errors_surface_the_message() {
        let out = r#"{"is_error":true,"result":"Not logged in"}"#;
        assert!(parse_cli_output(out, "").unwrap_err().to_string().contains("Not logged in"));
    }

    #[test]
    fn no_json_includes_stderr() {
        let err = parse_cli_output("", "boom").unwrap_err().to_string();
        assert!(err.contains("boom"));
    }

    #[test]
    fn reads_structured_output() {
        let json: Value = serde_json::from_str(
            r#"{"structured_output":{"results":[{"id":0,"needs_fix":true,"reason":"filler","rewrite":"Hi."}]}}"#,
        )
        .unwrap();
        let r = review_from_output(&json).unwrap();
        assert_eq!(r[0].rewrite, "Hi.");
    }

    #[test]
    fn falls_back_to_json_in_text_body() {
        let json: Value = serde_json::from_str(
            r#"{"structured_output":null,"result":"Here you go:\n{\"results\":[{\"id\":1,\"needs_fix\":false,\"reason\":\"\",\"rewrite\":\"\"}]}"}"#,
        )
        .unwrap();
        assert_eq!(review_from_output(&json).unwrap()[0].id, 1);
    }
}
