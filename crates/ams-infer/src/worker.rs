//! A helper program in a process of its own, spoken to in JSON lines: one
//! request per line on its standard input, one message per line back on its
//! standard output. What it writes to standard error goes to a log file, so
//! a failure can be explained with its own words.
//!
//! Used for models that run on runtimes this program does not link (the
//! song-writing model runs in PyTorch). A crash there cannot take the app
//! down, and ending the process gives back all the memory it held,
//! including GPU memory.

use ams_core::{Error, Result};
use serde_json::Value;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

/// What came back from the worker.
#[derive(Debug)]
pub enum Incoming {
    /// One line of output. A line that is not JSON arrives as
    /// `{"text": "<the line>"}`.
    Message(Value),
    /// The worker closed its output: it has ended or is about to.
    Closed,
}

pub struct Worker {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Value>,
    closed: bool,
    log: PathBuf,
}

impl Worker {
    /// Start `program` with `args`. `notify` is called from a background
    /// thread whenever something arrives (to wake a window up).
    pub fn spawn<I, S>(program: &Path, args: I, log: &Path, notify: impl Fn() + Send + 'static) -> Result<Worker>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        if let Some(dir) = log.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let log_file = File::create(log)?;
        let mut command = Command::new(program);
        if !ams_core::channel::is_dev() {
            for (name, _) in std::env::vars_os() {
                if name.to_string_lossy().to_ascii_uppercase().starts_with("AMS_FLASH_") {
                    command.env_remove(name);
                }
            }
            command.env_remove("SONATINA_NO_GRAPH");
        }
        command.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::from(log_file));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // No console window flashing up behind the app.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|e| Error::Invalid(format!("cannot start {}: {e}", program.display())))?;
        let stdout = child.stdout.take().ok_or_else(|| Error::Invalid("worker output not captured".into()))?;
        let stdin = child.stdin.take();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let message = serde_json::from_str::<Value>(line).unwrap_or_else(|_| serde_json::json!({ "text": line }));
                if tx.send(message).is_err() {
                    return;
                }
                notify();
            }
            drop(tx);
            notify();
        });
        Ok(Worker { child, stdin, rx, closed: false, log: log.to_path_buf() })
    }

    pub fn send(&mut self, message: &Value) -> Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| Error::Invalid("the worker has been stopped".into()))?;
        let mut line = serde_json::to_string(message)?;
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|e| Error::Invalid(format!("the worker no longer accepts requests: {e}")))
    }

    /// The next message, if one is waiting. After `Closed` this returns
    /// `None` for good.
    pub fn try_recv(&mut self) -> Option<Incoming> {
        if self.closed {
            return None;
        }
        match self.rx.try_recv() {
            Ok(message) => Some(Incoming::Message(message)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.closed = true;
                Some(Incoming::Closed)
            }
        }
    }

    /// Wait up to `timeout` for the next message.
    pub fn recv_timeout(&mut self, timeout: Duration) -> Option<Incoming> {
        if self.closed {
            return None;
        }
        match self.rx.recv_timeout(timeout) {
            Ok(message) => Some(Incoming::Message(message)),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                self.closed = true;
                Some(Incoming::Closed)
            }
        }
    }

    pub fn log_path(&self) -> &Path {
        &self.log
    }

    /// The process id (to check from outside that it has gone).
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The last `lines` lines of the worker's log.
    pub fn log_tail(&self, lines: usize) -> String {
        log_tail(&self.log, lines)
    }

    /// How the process ended, if it has.
    pub fn exit_status(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// Ask the worker to quit, give it `grace` to do so, then end it.
    pub fn stop(&mut self, grace: Duration) {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(b"{\"op\":\"quit\"}\n");
            let _ = stdin.flush();
            // Dropping it closes the pipe, which also tells the worker to go.
        }
        let until = Instant::now() + grace;
        loop {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            if Instant::now() >= until {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop(Duration::from_millis(400));
    }
}

/// The last `lines` lines of a text file (reads at most its last 16 KB).
pub fn log_tail(path: &Path, lines: usize) -> String {
    let Ok(mut file) = File::open(path) else { return String::new() };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = file.seek(SeekFrom::Start(len.saturating_sub(16 * 1024)));
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes);
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}
