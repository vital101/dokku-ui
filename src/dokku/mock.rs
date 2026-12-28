use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::domain::command::DokkuCommand;
use crate::domain::terminal::TerminalSize;

use super::client::{DokkuClient, DokkuError, DokkuOutput, TerminalCommand, TerminalEvent};

#[derive(Debug, Clone, Default)]
struct MockTerminalConfig {
    output: Vec<Vec<u8>>,
    echo: bool,
    finish: Option<(bool, String)>,
    open_error: Option<DokkuError>,
}

#[derive(Debug)]
pub struct MockClient {
    responses: Mutex<HashMap<DokkuCommand, Result<DokkuOutput, DokkuError>>>,
    default: Result<DokkuOutput, DokkuError>,
    calls: Mutex<Vec<DokkuCommand>>,
    stdin_calls: Mutex<Vec<(DokkuCommand, String)>>,
    terminal_config: Mutex<MockTerminalConfig>,
    terminal_calls: Mutex<Vec<(DokkuCommand, TerminalSize)>>,
    terminal_commands: Mutex<Vec<TerminalCommand>>,
}

impl Default for MockClient {
    fn default() -> Self {
        Self::new()
    }
}

impl MockClient {
    pub fn new() -> Self {
        Self {
            responses: Mutex::new(HashMap::new()),
            default: Ok(DokkuOutput::ok("")),
            calls: Mutex::new(Vec::new()),
            stdin_calls: Mutex::new(Vec::new()),
            terminal_config: Mutex::new(MockTerminalConfig::default()),
            terminal_calls: Mutex::new(Vec::new()),
            terminal_commands: Mutex::new(Vec::new()),
        }
    }

    pub fn with_default(default: Result<DokkuOutput, DokkuError>) -> Self {
        Self {
            default,
            ..Self::new()
        }
    }

    /// Overrides the scripted terminal session's initial output chunks.
    pub fn with_terminal_output(self, chunks: Vec<Vec<u8>>) -> Self {
        self.terminal_config.lock().expect("terminal lock").output = chunks;
        self
    }

    /// Makes the scripted terminal echo every input chunk back as output.
    pub fn with_terminal_echo(self, echo: bool) -> Self {
        self.terminal_config.lock().expect("terminal lock").echo = echo;
        self
    }

    /// Ends the scripted terminal after its initial output instead of waiting
    /// for a close command (simulates the remote shell exiting).
    pub fn with_terminal_finish(self, ok: bool, message: impl Into<String>) -> Self {
        self.terminal_config.lock().expect("terminal lock").finish = Some((ok, message.into()));
        self
    }

    /// Fails `open_terminal` before any session is established.
    pub fn with_terminal_error(self, err: DokkuError) -> Self {
        self.terminal_config
            .lock()
            .expect("terminal lock")
            .open_error = Some(err);
        self
    }

    pub fn terminal_calls(&self) -> Vec<(DokkuCommand, TerminalSize)> {
        self.terminal_calls
            .lock()
            .expect("terminal calls lock")
            .clone()
    }

    pub fn terminal_commands(&self) -> Vec<TerminalCommand> {
        self.terminal_commands
            .lock()
            .expect("terminal commands lock")
            .clone()
    }

    pub fn stub(self, command: DokkuCommand, output: Result<DokkuOutput, DokkuError>) -> Self {
        self.responses
            .lock()
            .expect("responses lock")
            .insert(command, output);
        self
    }

    pub fn calls(&self) -> Vec<DokkuCommand> {
        self.calls.lock().expect("calls lock").clone()
    }

    /// Commands executed with stdin, in call order (command + payload).
    pub fn stdin_calls(&self) -> Vec<(DokkuCommand, String)> {
        self.stdin_calls.lock().expect("stdin calls lock").clone()
    }
}

#[async_trait]
impl DokkuClient for MockClient {
    async fn exec(&self, command: &DokkuCommand) -> Result<DokkuOutput, DokkuError> {
        self.calls.lock().expect("calls lock").push(command.clone());
        let response = self
            .responses
            .lock()
            .expect("responses lock")
            .get(command)
            .cloned()
            .unwrap_or_else(|| self.default.clone());
        match response {
            Ok(output) if output.exit_code != 0 => Err(DokkuError::Exit {
                code: output.exit_code,
                stderr: output.stderr,
            }),
            other => other,
        }
    }

    async fn exec_with_stdin(
        &self,
        command: &DokkuCommand,
        stdin: &str,
    ) -> Result<DokkuOutput, DokkuError> {
        self.stdin_calls
            .lock()
            .expect("stdin calls lock")
            .push((command.clone(), stdin.to_owned()));
        self.exec(command).await
    }

    async fn open_terminal(
        &self,
        command: &DokkuCommand,
        initial_size: TerminalSize,
        mut commands: tokio::sync::mpsc::Receiver<TerminalCommand>,
        events: tokio::sync::mpsc::Sender<TerminalEvent>,
    ) -> Result<(), DokkuError> {
        self.terminal_calls
            .lock()
            .expect("terminal calls lock")
            .push((command.clone(), initial_size));
        let config = self.terminal_config.lock().expect("terminal lock").clone();
        if let Some(err) = config.open_error {
            return Err(err);
        }
        for chunk in config.output {
            if events.send(TerminalEvent::Output(chunk)).await.is_err() {
                return Err(DokkuError::StreamClosed);
            }
        }
        if let Some((ok, message)) = config.finish {
            let _ = events.send(TerminalEvent::Closed { ok, message }).await;
            return Ok(());
        }
        while let Some(cmd) = commands.recv().await {
            self.terminal_commands
                .lock()
                .expect("terminal commands lock")
                .push(cmd.clone());
            match cmd {
                TerminalCommand::Data(data) => {
                    if config.echo && events.send(TerminalEvent::Output(data)).await.is_err() {
                        return Err(DokkuError::StreamClosed);
                    }
                }
                TerminalCommand::Resize(_) => {}
                TerminalCommand::Close => {
                    let _ = events
                        .send(TerminalEvent::Closed {
                            ok: true,
                            message: "Terminal session ended.".to_owned(),
                        })
                        .await;
                    return Ok(());
                }
            }
        }
        Err(DokkuError::StreamClosed)
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::AppName;

    use super::*;

    fn app(name: &str) -> AppName {
        AppName::try_from(name).expect("valid app name")
    }

    fn exit_error(code: i32, stderr: &str) -> DokkuError {
        DokkuError::Exit {
            code,
            stderr: stderr.to_owned(),
        }
    }

    #[tokio::test]
    async fn returns_stubbed_output_and_records_call() {
        let command = DokkuCommand::AppsList;
        let client = MockClient::new().stub(command.clone(), Ok(DokkuOutput::ok("[\"a\"]")));

        let output = client.exec(&command).await.expect("stubbed output");
        assert_eq!(output.stdout, "[\"a\"]");
        assert_eq!(client.calls(), vec![command]);
    }

    #[tokio::test]
    async fn falls_back_to_default_for_unstubbed_commands() {
        let client = MockClient::new();
        let output = client.exec(&DokkuCommand::AppsList).await.expect("default");
        assert_eq!(output, DokkuOutput::ok(""));
    }

    #[tokio::test]
    async fn returns_default_error_when_set() {
        let client = MockClient::with_default(Err(exit_error(1, "boom")));
        let err = client
            .exec(&DokkuCommand::AppsList)
            .await
            .expect_err("error");
        assert_eq!(err, exit_error(1, "boom"));
    }

    #[tokio::test]
    async fn converts_non_zero_exit_to_error() {
        let command = DokkuCommand::PsStart { app: app("myapp") };
        let client = MockClient::new().stub(
            command.clone(),
            Ok(DokkuOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: "app not found".into(),
            }),
        );

        let err = client.exec(&command).await.expect_err("exit error");
        assert_eq!(err, exit_error(1, "app not found"));
    }

    #[tokio::test]
    async fn records_calls_in_order() {
        let client = MockClient::new();
        let list = DokkuCommand::AppsList;
        let report = DokkuCommand::PsReport { app: app("myapp") };
        let _ = client.exec(&list).await;
        let _ = client.exec(&report).await;
        assert_eq!(client.calls(), vec![list, report]);
    }

    #[tokio::test]
    async fn works_behind_the_trait() {
        let client: Box<dyn DokkuClient> = Box::new(MockClient::new());
        let output = client.exec(&DokkuCommand::AppsList).await.expect("default");
        assert_eq!(output.exit_code, 0);
    }

    #[tokio::test]
    async fn default_exec_streaming_emits_stdout_in_one_chunk() {
        let client = MockClient::new().stub(DokkuCommand::AppsList, Ok(DokkuOutput::ok("hello\n")));
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);

        let output = client
            .exec_streaming(&DokkuCommand::AppsList, tx)
            .await
            .expect("streamed");

        assert_eq!(output.stdout, "hello\n");
        assert_eq!(rx.recv().await.as_deref(), Some("hello\n"));
        assert!(rx.recv().await.is_none(), "channel closed after exec");
    }

    #[tokio::test]
    async fn default_exec_streaming_propagates_errors_without_emitting() {
        let client = MockClient::new().stub(DokkuCommand::AppsList, Err(exit_error(1, "boom")));
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);

        assert!(
            client
                .exec_streaming(&DokkuCommand::AppsList, tx)
                .await
                .is_err()
        );
        assert!(rx.recv().await.is_none());
    }
}
