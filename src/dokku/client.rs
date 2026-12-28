use std::path::PathBuf;

use async_trait::async_trait;

use crate::domain::command::DokkuCommand;
use crate::domain::terminal::TerminalSize;

/// Browser-to-server terminal control frames. Input bytes are raw (keystrokes
/// and pastes); resize updates the remote PTY; close ends only the channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalCommand {
    Data(Vec<u8>),
    Resize(TerminalSize),
    Close,
}

/// Server-to-browser terminal events. Output chunks stay raw bytes so split
/// UTF-8/ANSI sequences arrive intact for xterm to decode. `Closed` is the
/// terminal channel's final word (remote shell exited, or a lifetime cap was
/// reached); the SSH task then returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    Output(Vec<u8>),
    Closed { ok: bool, message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DokkuOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl DokkuOutput {
    pub fn ok(stdout: impl Into<String>) -> Self {
        Self {
            exit_code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DokkuError {
    #[error("failed to connect to dokku host: {0}")]
    Connect(String),
    #[error("ssh authentication failed")]
    AuthFailed,
    #[error("failed to read ssh key at `{path}`: {error}")]
    KeyLoad { path: PathBuf, error: String },
    #[error("failed to parse ssh key: {0}")]
    KeyParse(String),
    #[error("command timed out after {secs}s")]
    Timeout { secs: u64 },
    #[error("dokku command failed (exit {code}): {stderr}")]
    Exit { code: i32, stderr: String },
    /// The streaming viewer went away (browser closed a live-log stream); the
    /// command's channel is aborted but the shared session is unharmed.
    #[error("stream closed by the viewer")]
    StreamClosed,
    /// A live-log tail hit its maximum lifetime and the channel was closed.
    /// The shared session is unharmed; the browser reconnects on a fresh tail.
    #[error("stream exceeded its maximum lifetime")]
    StreamExpired,
}

impl DokkuError {
    /// Infrastructure failures worth retrying: the command never ran (or its
    /// connection died). `Exit` means dokku ran it and rejected it — retrying
    /// would repeat side effects, so it is never auto-retried.
    pub fn is_transient(&self) -> bool {
        matches!(self, DokkuError::Connect(_)) || matches!(self, DokkuError::Timeout { .. })
    }

    /// The service container is stopped or the service is gone. `<plugin>:enter`
    /// and `<plugin>:logs` fail this way; the UI renders it as a state rather
    /// than an error, and the metrics poller skips such services silently.
    pub fn is_not_running(&self) -> bool {
        matches!(
            self,
            DokkuError::Exit { stderr, .. }
                if stderr.contains("not running") || stderr.contains("does not exist")
        )
    }
}

#[async_trait]
pub trait DokkuClient: Send + Sync {
    async fn exec(&self, command: &DokkuCommand) -> Result<DokkuOutput, DokkuError>;

    /// Executes `command` with `stdin` written to the command's standard input
    /// before its output is read (used by `ssh-keys:add`, which reads the key
    /// from stdin). The default implementation rejects the call; only clients
    /// that can carry stdin (the real SSH client and the mock) override it.
    async fn exec_with_stdin(
        &self,
        command: &DokkuCommand,
        stdin: &str,
    ) -> Result<DokkuOutput, DokkuError> {
        let _ = (command, stdin);
        Err(DokkuError::Exit {
            code: 2,
            stderr: "this client does not support stdin commands".to_owned(),
        })
    }

    /// Executes `command`, forwarding output chunks to `sink` as they arrive.
    ///
    /// The default implementation falls back to `exec` and emits the complete
    /// stdout as a single chunk, so mock and test clients inherit it unchanged.
    /// `RusshClient` overrides this with true chunk-by-chunk streaming.
    async fn exec_streaming(
        &self,
        command: &DokkuCommand,
        sink: tokio::sync::mpsc::Sender<String>,
    ) -> Result<DokkuOutput, DokkuError> {
        let output = self.exec(command).await?;
        if !output.stdout.is_empty() {
            let _ = sink.send(output.stdout.clone()).await;
        }
        Ok(output)
    }

    /// Runs an interactive terminal command (an allocated SSH PTY, no EOF on
    /// stdin). Browser input arrives on `commands`; output/end events go to
    /// `events`. The future resolves when the session ends or the viewer
    /// disconnects. The default rejects the call; `RusshClient` and the mock
    /// override it.
    async fn open_terminal(
        &self,
        command: &DokkuCommand,
        initial_size: TerminalSize,
        commands: tokio::sync::mpsc::Receiver<TerminalCommand>,
        events: tokio::sync::mpsc::Sender<TerminalEvent>,
    ) -> Result<(), DokkuError> {
        let _ = (command, initial_size, commands, events);
        Err(DokkuError::Exit {
            code: 2,
            stderr: "this client does not support interactive terminals".to_owned(),
        })
    }
}
