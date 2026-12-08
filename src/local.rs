use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;

use crate::services::{Transcriber, Voice};
use crate::transcript::Word;

struct Proc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Proc {
    /// How the worker ended, e.g. "killed by signal 9" for an out-of-memory kill.
    fn exit_description(mut self) -> String {
        for _ in 0..20 {
            if let Ok(Some(status)) = self.child.try_wait() {
                return match (status.code(), status.signal()) {
                    (Some(code), _) => format!("exit code {code}"),
                    (_, Some(sig)) => format!("killed by signal {sig}"),
                    _ => status.to_string(),
                };
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        "still running".into()
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Local Whisper + Chatterbox, served by one long-lived Python process so models load once.
pub struct Local {
    python: PathBuf,
    script: PathBuf,
    log: PathBuf,
    proc: Mutex<Option<Proc>>,
}

pub fn default_python_dir() -> PathBuf {
    std::env::var_os("LIGHTDUB_PYTHON_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("python"))
}

impl Local {
    pub fn new() -> Self {
        let dir = default_python_dir();
        Self::with_command(dir.join(".venv/bin/python"), dir.join("worker.py"))
    }

    pub fn with_command(python: PathBuf, script: PathBuf) -> Self {
        Self { python, script, log: std::env::temp_dir().join("lightdub-worker.log"), proc: Mutex::new(None) }
    }

    /// Cheap check that setup has been run; does not start the worker.
    pub fn check_installed(&self) -> Result<()> {
        if !self.python.exists() || !self.script.exists() {
            bail!("local models are not installed. Run: {}/setup.sh", self.script.parent().unwrap_or(Path::new(".")).display());
        }
        Ok(())
    }

    fn log_tail(&self) -> String {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let lines: Vec<&str> = text.lines().rev().take(6).collect();
        lines.into_iter().rev().collect::<Vec<_>>().join("\n")
    }

    fn spawn(&self) -> Result<Proc> {
        self.check_installed()?;
        let log = std::fs::File::create(&self.log).context("create worker log")?;
        let mut child = Command::new(&self.python)
            .arg(&self.script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log))
            .spawn()
            .context("failed to start the local worker")?;
        let stdin = child.stdin.take().context("worker stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("worker stdout")?);
        Ok(Proc { child, stdin, stdout })
    }

    fn request(&self, req: Value) -> Result<Value> {
        let mut guard = self.proc.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(self.spawn()?);
        }
        let proc = guard.as_mut().expect("just spawned");

        let io = (|| -> std::io::Result<String> {
            writeln!(proc.stdin, "{req}")?;
            proc.stdin.flush()?;
            let mut line = String::new();
            proc.stdout.read_line(&mut line)?;
            Ok(line)
        })();
        let line = match io {
            Ok(line) if !line.trim().is_empty() => line,
            _ => {
                let exit = guard.take().map(|p| p.exit_description()).unwrap_or_default(); // next request starts a fresh worker
                bail!("local worker stopped unexpectedly ({exit}):\n{}", self.log_tail());
            }
        };
        let reply: Value = serde_json::from_str(&line).context("malformed worker reply")?;
        if reply["ok"] != true {
            bail!("local worker error: {}", reply["error"].as_str().unwrap_or("unknown"));
        }
        Ok(reply)
    }
}

impl Default for Local {
    fn default() -> Self {
        Self::new()
    }
}

pub fn parse_words(reply: &Value) -> Result<Vec<Word>> {
    serde_json::from_value(reply["words"].clone()).context("worker returned no words")
}

fn path_str(p: &Path) -> Result<&str> {
    p.to_str().context("non-UTF-8 path")
}

impl Transcriber for Local {
    fn transcribe(&self, audio: &Path) -> Result<Vec<Word>> {
        parse_words(&self.request(json!({"cmd": "transcribe", "audio": path_str(audio)?}))?)
    }
}

impl Voice for Local {
    fn warm(&self) -> Result<()> {
        self.request(json!({"cmd": "warm"}))?;
        Ok(())
    }
    fn cache_identity(&self) -> String { "chatterbox-v1-exaggeration0.5-cfg0.5".into() }
    /// Chatterbox is zero-shot: the "voice" is simply the reference clip's path.
    fn clone_voice(&self, _name: &str, sample: &Path) -> Result<String> {
        Ok(path_str(sample)?.to_string())
    }

    fn speak(&self, voice_id: &str, text: &str, _prev: Option<&str>, _next: Option<&str>, out: &Path) -> Result<()> {
        self.request(json!({"cmd": "speak", "text": text, "ref": voice_id, "out": path_str(out)?}))?;
        Ok(())
    }

    fn delete_voice(&self, _voice_id: &str) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE_WORKER: &str = r#"
import json, sys
for line in sys.stdin:
    req = json.loads(line)
    if req["cmd"] == "transcribe":
        print(json.dumps({"ok": True, "words": [{"text": "Hi.", "start": 0.0, "end": 0.4}]}), flush=True)
    elif req["cmd"] == "speak":
        open(req["out"], "w").write(req["text"])
        print(json.dumps({"ok": True}), flush=True)
    elif req["cmd"] == "die":
        sys.exit(1)
    else:
        print(json.dumps({"ok": False, "error": "nope"}), flush=True)
"#;

    fn fake(dir: &Path) -> Local {
        let script = dir.join("worker.py");
        std::fs::write(&script, FAKE_WORKER).unwrap();
        let out = Command::new("python3").args(["-c", "import sys; print(sys.executable)"]).output().unwrap();
        let python = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
        Local::with_command(python, script)
    }

    #[test]
    fn round_trips_transcribe_and_speak_over_one_process() {
        let dir = tempfile::tempdir().unwrap();
        let local = fake(dir.path());
        let words = local.transcribe(Path::new("x.wav")).unwrap();
        assert_eq!(words, vec![Word { text: "Hi.".into(), start: 0.0, end: 0.4, anchor: None }]);

        let out = dir.path().join("out.audio");
        local.speak("ref.wav", "hello there", None, None, &out).unwrap();
        assert_eq!(std::fs::read_to_string(out).unwrap(), "hello there");
    }

    #[test]
    fn worker_errors_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let local = fake(dir.path());
        let err = local.request(json!({"cmd": "bogus"})).unwrap_err();
        assert!(err.to_string().contains("nope"));
    }

    #[test]
    fn dead_worker_is_reported_then_restarted() {
        let dir = tempfile::tempdir().unwrap();
        let local = fake(dir.path());
        let err = local.request(json!({"cmd": "die"})).unwrap_err();
        assert!(err.to_string().contains("exit code 1"), "{err}");
        assert!(local.transcribe(Path::new("x.wav")).is_ok(), "next call starts a fresh worker");
    }

    #[test]
    fn missing_install_gives_a_helpful_error() {
        let local = Local::with_command(PathBuf::from("/nonexistent/python"), PathBuf::from("/nonexistent/worker.py"));
        assert!(local.check_installed().unwrap_err().to_string().contains("setup.sh"));
    }
}
