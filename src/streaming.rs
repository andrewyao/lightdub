//! Native PortAudio playback via the same installed sounddevice runtime used for capture.
use crate::timeline::Plan;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    cell::{Cell, RefCell},
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
};

#[derive(Deserialize)]
struct Clock {
    pos: f64,
    done: bool,
    error: Option<String>,
}

pub struct Audio {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Clock>,
    pos: Cell<f64>,
    done: Cell<bool>,
    error: RefCell<Option<String>>,
}

impl Audio {
    pub fn start(plan: &Plan, from: f64) -> Result<Self> {
        let dir = crate::local::default_python_dir();
        let mut child = Command::new(dir.join(".venv/bin/python"))
            .arg(dir.join("play_audio.py"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("start audio playback; run python/setup.sh to install the audio runtime")?;
        let mut stdin = child.stdin.take().context("playback input")?;
        writeln!(stdin, "{}", serde_json::json!({"plan":plan,"from":from}))?;
        stdin.flush()?;
        let stdout = child.stdout.take().context("playback clock")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(clock) = serde_json::from_str(&line)
                    && tx.send(clock).is_err()
                {
                    return;
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            rx,
            pos: Cell::new(from),
            done: Cell::new(false),
            error: RefCell::new(None),
        })
    }

    fn poll(&self) {
        loop {
            match self.rx.try_recv() {
                Ok(clock) => {
                    self.pos.set(clock.pos);
                    self.done.set(clock.done);
                    if clock.error.is_some() {
                        *self.error.borrow_mut() = clock.error;
                        self.done.set(true);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if !self.done.get() {
                        *self.error.borrow_mut() =
                            Some("audio playback stopped unexpectedly".into());
                        self.done.set(true);
                    }
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
    }
    pub fn position(&self) -> f64 {
        self.poll();
        self.pos.get()
    }
    pub fn finished(&self) -> bool {
        self.poll();
        self.done.get()
    }
    pub fn error(&self) -> Option<String> {
        self.poll();
        self.error.borrow_mut().take()
    }
    pub fn update(&mut self, plan: &Plan) -> Result<()> {
        writeln!(self.stdin, "{}", serde_json::json!({"plan":plan}))?;
        self.stdin.flush()?;
        Ok(())
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
