//! Client for the persistent Python ASR sidecar (m1_spike/siang_stream/sidecar.py).
//! Spawned once at startup so the model loads once and stays warm -- per-press
//! process spawn would re-pay M1's measured 7-50s model load on every hotkey press.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde::Deserialize;

#[derive(Deserialize)]
struct FinalMsg {
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

pub struct Sidecar {
    _child: Child, // keeps the process alive; killed on drop
    stdin: ChildStdin,
    responses: Receiver<String>,
}

impl Sidecar {
    /// Spawns `python -m siang_stream.sidecar` in `python_cwd` and blocks until it
    /// reports READY (model loaded + warmed up). stderr is inherited so the
    /// sidecar's own progress/timing logs show up in this terminal.
    pub fn spawn(python_cwd: &str, tier: &str, source: &str) -> std::io::Result<Self> {
        let mut child = Command::new("python")
            .args(["-m", "siang_stream.sidecar", "--tier", tier, "--source", source])
            .current_dir(python_cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;

        let stdin = child.stdin.take().expect("child stdin was piped");
        let stdout = child.stdout.take().expect("child stdout was piped");

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(l) => {
                        let trimmed = l.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
                            if let Some(kind) = v.get("type").and_then(|k| k.as_str()) {
                                if kind == "rms" {
                                    if let Some(rms) = v.get("rms").and_then(|r| r.as_f64()) {
                                        crate::hook::emit("siang-rms", rms);
                                    }
                                    continue;
                                } else if kind == "chunk" {
                                    if let Some(text) = v.get("text").and_then(|t| t.as_str()) {
                                        crate::hook::emit("siang-chunk", text);
                                    }
                                    continue;
                                }
                            }
                        }
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        eprintln!("[sidecar] waiting for model load (can take several seconds on a cold cache)...");
        let ready = rx
            .recv_timeout(Duration::from_secs(180))
            .map_err(|_| std::io::Error::other("sidecar died or timed out before READY"))?;
        if ready != "READY" {
            eprintln!("[sidecar] unexpected first line (expected READY): {ready:?}");
        } else {
            eprintln!("[sidecar] ready");
        }

        Ok(Sidecar { _child: child, stdin, responses: rx })
    }

    pub fn start(&mut self) {
        if let Err(e) = writeln!(self.stdin, "START").and_then(|_| self.stdin.flush()) {
            eprintln!("[sidecar] failed to send START: {e}");
        }
    }

    /// Sends STOP and blocks for the final transcription. Returns None on any
    /// failure (sidecar died, timeout, bad JSON) so the caller can decide how to
    /// degrade rather than silently injecting nothing -- PRD §10.3's "no injection
    /// failure is silent" applies to the sidecar link too.
    pub fn stop_and_get_text(&mut self) -> Option<String> {
        if let Err(e) = writeln!(self.stdin, "STOP").and_then(|_| self.stdin.flush()) {
            eprintln!("[sidecar] failed to send STOP: {e}");
            return None;
        }
        let line = match self.responses.recv_timeout(Duration::from_secs(30)) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[sidecar] no response to STOP within timeout: {e}");
                return None;
            }
        };
        match serde_json::from_str::<FinalMsg>(&line) {
            Ok(msg) if msg.kind == "final" => Some(msg.text),
            Ok(msg) => {
                eprintln!("[sidecar] unexpected message type: {:?}", msg.kind);
                None
            }
            Err(e) => {
                eprintln!("[sidecar] failed to parse response {line:?}: {e}");
                None
            }
        }
    }
}
