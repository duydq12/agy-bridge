//! Minimal ACP (Agent Client Protocol) client over the stdio of `agy acp`: newline-delimited JSON-RPC 2.0.

use crate::json::Value;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

pub enum Recv {
    Msg(Value),
    Timeout,
    Eof,
}

pub struct AcpProc {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Option<Value>>,
    next_id: i64,
}

impl AcpProc {
    pub fn spawn(agy_bin: &str, extra_args: &[String], cwd: &Path, stderr_path: &Path) -> Result<AcpProc, String> {
        let stderr = OpenOptions::new().create(true).append(true).open(stderr_path).map_err(|e| format!("cannot open {}: {}", stderr_path.display(), e))?;
        let mut child = Command::new(agy_bin)
            .arg("acp")
            .args(extra_args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .spawn()
            .map_err(|e| format!("cannot start `{} acp`: {}", agy_bin, e))?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let stdin = child.stdin.take();
        let (tx, rx) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = Value::parse(line.trim()) {
                    if tx.send(Some(v)).is_err() {
                        return;
                    }
                }
            }
            let _ = tx.send(None);
        });
        Ok(AcpProc { child, stdin, rx, next_id: 0 })
    }

    fn write(&mut self, v: &Value) -> Result<(), String> {
        let stdin = self.stdin.as_mut().ok_or("agy stdin closed")?;
        let mut line = v.to_json();
        line.push('\n');
        stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).map_err(|e| format!("write to agy failed: {}", e))
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<i64, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&Value::obj().with("jsonrpc", "2.0").with("id", id).with("method", method).with("params", params))?;
        Ok(id)
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.write(&Value::obj().with("jsonrpc", "2.0").with("method", method).with("params", params))
    }

    pub fn respond(&mut self, id: Value, result: Value) -> Result<(), String> {
        self.write(&Value::obj().with("jsonrpc", "2.0").with("id", id).with("result", result))
    }

    pub fn recv(&mut self, timeout: Duration) -> Recv {
        match self.rx.recv_timeout(timeout) {
            Ok(Some(v)) => Recv::Msg(v),
            Ok(None) => Recv::Eof,
            Err(RecvTimeoutError::Timeout) => Recv::Timeout,
            Err(RecvTimeoutError::Disconnected) => Recv::Eof,
        }
    }

    /// Close stdin, give agy a moment to exit, then kill.
    pub fn close(&mut self) {
        self.stdin = None;
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(2) {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for AcpProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
