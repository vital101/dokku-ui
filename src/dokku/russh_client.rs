use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use russh::client;
use russh::keys::known_hosts::{check_known_hosts_path, learn_known_hosts_path};
use russh::keys::{PublicKeyOrCertificate, decode_secret_key, key::PrivateKeyWithHashAlg};
use russh::{ChannelMsg, Disconnect};

use crate::domain::command::{CommandTimeout, DokkuCommand};
use crate::domain::terminal::TerminalSize;
use crate::settings::Settings;

use super::client::{DokkuClient, DokkuError, DokkuOutput, TerminalCommand, TerminalEvent};

const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a streaming channel checks whether its viewer dropped.
const CHANNEL_POLL: Duration = Duration::from_millis(100);

type Session = Arc<client::Handle<HostKeyHandler>>;

pub struct RusshClient {
    config: Arc<client::Config>,
    host: String,
    port: u16,
    user: String,
    key_path: PathBuf,
    known_hosts_path: Option<PathBuf>,
    /// Second SSH identity for commands dokku only runs as root
    /// (`DokkuCommand::requires_root`). `None` unless `DOKKU_ROOT_SSH_USER`
    /// is configured (and distinct from the main user).
    root_user: Option<String>,
    root_key_path: PathBuf,
    timeout: Duration,
    /// Hard cap for viewer-driven live-log tails; `None` disables it.
    log_stream_max: Option<Duration>,
    /// Hard cap for interactive terminal sessions; `None` disables it.
    terminal_max: Option<Duration>,
    /// Idle timeout for interactive terminal sessions; `None` disables it.
    terminal_idle: Option<Duration>,
    session: tokio::sync::Mutex<Option<Session>>,
    root_session: tokio::sync::Mutex<Option<Session>>,
}

impl RusshClient {
    pub fn new(settings: &Settings) -> Self {
        let mut config = client::Config::default();
        config.nodelay = true;
        config.keepalive_interval = Some(Duration::from_secs(30));
        Self {
            config: Arc::new(config),
            host: settings.dokku_host.clone(),
            port: settings.dokku_ssh_port,
            user: settings.dokku_ssh_user.clone(),
            key_path: settings.dokku_ssh_key_path.clone(),
            known_hosts_path: settings.dokku_ssh_known_hosts_path.clone(),
            root_user: settings
                .dokku_root_ssh_user
                .clone()
                .filter(|root| root != &settings.dokku_ssh_user),
            root_key_path: settings
                .dokku_root_ssh_key_path
                .clone()
                .unwrap_or_else(|| settings.dokku_ssh_key_path.clone()),
            timeout: Duration::from_secs(settings.command_timeout_secs),
            log_stream_max: (settings.log_stream_max_secs > 0)
                .then(|| Duration::from_secs(settings.log_stream_max_secs)),
            terminal_max: (settings.terminal_max_secs > 0)
                .then(|| Duration::from_secs(settings.terminal_max_secs)),
            terminal_idle: (settings.terminal_idle_secs > 0)
                .then(|| Duration::from_secs(settings.terminal_idle_secs)),
            session: tokio::sync::Mutex::new(None),
            root_session: tokio::sync::Mutex::new(None),
        }
    }

    /// Whether `command` goes over the root session: dokku refuses
    /// root-gated commands on the main (`dokku` user) connection, so they
    /// need the dedicated identity when one is configured.
    fn use_root_session(&self, command: &DokkuCommand) -> bool {
        command.requires_root() && self.root_user.is_some()
    }

    fn session_slot(&self, root: bool) -> &tokio::sync::Mutex<Option<Session>> {
        if root {
            &self.root_session
        } else {
            &self.session
        }
    }

    async fn session_handle(&self, root: bool) -> Result<Session, DokkuError> {
        let slot = self.session_slot(root);
        let mut guard = slot.lock().await;
        if let Some(session) = guard.as_ref() {
            if !session.is_closed() {
                return Ok(session.clone());
            }
            Self::close_session(guard.take().expect("checked above")).await;
        }
        let (user, key_path): (&str, &Path) = if root {
            (
                self.root_user.as_deref().expect("root routing checked"),
                &self.root_key_path,
            )
        } else {
            (&self.user, &self.key_path)
        };
        let session = Arc::new(self.connect(user, key_path).await?);
        *guard = Some(session.clone());
        Ok(session)
    }

    async fn connect(
        &self,
        user: &str,
        key_path: &Path,
    ) -> Result<client::Handle<HostKeyHandler>, DokkuError> {
        let handler = HostKeyHandler {
            host: self.host.clone(),
            port: self.port,
            known_hosts_path: self.known_hosts_path.clone(),
        };
        let mut session = client::connect(
            self.config.clone(),
            (self.host.as_str(), self.port),
            handler,
        )
        .await
        .map_err(|err| DokkuError::Connect(err.to_string()))?;

        let key = Self::load_key(key_path)?;
        let auth = session
            .authenticate_publickey(user.to_owned(), key)
            .await
            .map_err(|err| DokkuError::Connect(err.to_string()))?;
        if !auth.success() {
            return Err(DokkuError::AuthFailed);
        }
        Ok(session)
    }

    async fn invalidate_if_current(&self, root: bool, session: &Session) {
        let taken = {
            let mut guard = self.session_slot(root).lock().await;
            match guard.as_ref() {
                Some(current) if Arc::ptr_eq(current, session) => guard.take(),
                _ => None,
            }
        };
        if let Some(stale) = taken {
            Self::close_session(stale).await;
        }
    }

    async fn run_command(
        &self,
        command: &str,
        sink: Option<tokio::sync::mpsc::Sender<String>>,
        stdin: Option<&str>,
        max_stream: Option<Duration>,
        use_root: bool,
    ) -> Result<DokkuOutput, DokkuError> {
        let session = self.session_handle(use_root).await?;
        let channel = match session.channel_open_session().await {
            Ok(channel) => channel,
            Err(_) => {
                self.invalidate_if_current(use_root, &session).await;
                let session = self.session_handle(use_root).await?;
                session
                    .channel_open_session()
                    .await
                    .map_err(|err| DokkuError::Connect(err.to_string()))?
            }
        };

        let output = match Self::exec_on_channel(channel, command, sink, stdin, max_stream).await {
            Ok(output) => output,
            Err(err) => {
                // A viewer disconnect or a stream-lifetime cap is expected and
                // specific to the channel; everything else suggests the
                // session went stale.
                if !matches!(err, DokkuError::StreamClosed | DokkuError::StreamExpired) {
                    self.invalidate_if_current(use_root, &session).await;
                }
                return Err(err);
            }
        };
        finalize(output)
    }

    async fn exec_on_channel(
        mut channel: russh::Channel<russh::client::Msg>,
        command: &str,
        sink: Option<tokio::sync::mpsc::Sender<String>>,
        stdin: Option<&str>,
        max_stream: Option<Duration>,
    ) -> Result<DokkuOutput, DokkuError> {
        channel
            .exec(true, command)
            .await
            .map_err(|err| DokkuError::Connect(err.to_string()))?;
        // Commands that read stdin (ssh-keys:add) get their payload written
        // and an EOF so the remote `read` returns. Every other command also
        // gets EOF: a mutating action has no timeout, so a remote prompt
        // (`dokku-datastore` asking to export/import data) would otherwise
        // wait forever while the run heartbeat keeps the row "running".
        if let Some(stdin) = stdin {
            channel
                .data(stdin.as_bytes())
                .await
                .map_err(|err| DokkuError::Connect(err.to_string()))?;
        }
        channel
            .eof()
            .await
            .map_err(|err| DokkuError::Connect(err.to_string()))?;

        let mut stdout = String::new();
        let mut stderr = String::new();
        let mut exit_code = -1;
        if let Some(sink) = &sink {
            // Live streams (log tails): poll the channel for messages, but
            // bound each wait with `CHANNEL_POLL` so the mpsc channel's
            // closure is noticed — when the streaming viewer drops the
            // receiver, `is_closed()` flips and we abort this channel. The
            // shared session stays up for other commands.
            //
            // A viewer-driven tail also has a hard lifetime cap. This timer
            // lives in the SSH task, not the HTTP response, so it still fires
            // when the browser vanished without the server noticing (a
            // blackholed TCP connection that never lets the body be dropped).
            let started = std::time::Instant::now();
            loop {
                if let Some(max) = max_stream.filter(|max| started.elapsed() >= *max) {
                    tracing::info!(
                        max_secs = max.as_secs(),
                        "live log tail reached its maximum lifetime; closing channel"
                    );
                    let _ = channel.close().await;
                    return Err(DokkuError::StreamExpired);
                }
                match tokio::time::timeout(CHANNEL_POLL, channel.wait()).await {
                    Ok(Some(msg)) => {
                        // The viewer may have dropped while this message was
                        // in flight; abort before forwarding anything more.
                        if sink.is_closed() {
                            // Dropping a russh channel sends nothing to the
                            // remote — an explicit close is what ends the
                            // remote tail process.
                            let _ = channel.close().await;
                            return Err(DokkuError::StreamClosed);
                        }
                        match msg {
                            ChannelMsg::Data { data } => {
                                let text = String::from_utf8_lossy(&data).into_owned();
                                stdout.push_str(&text);
                                let _ = sink.send(text).await;
                            }
                            ChannelMsg::ExtendedData { data, .. } => {
                                let text = String::from_utf8_lossy(&data).into_owned();
                                stderr.push_str(&text);
                                let _ = sink.send(text).await;
                            }
                            ChannelMsg::ExitStatus { exit_status } => {
                                exit_code = exit_status as i32
                            }
                            _ => {}
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        if sink.is_closed() {
                            // Dropping a russh channel sends nothing to the
                            // remote — an explicit close is what ends the
                            // remote tail process.
                            let _ = channel.close().await;
                            return Err(DokkuError::StreamClosed);
                        }
                    }
                }
            }
        } else {
            while let Some(msg) = channel.wait().await {
                match msg {
                    ChannelMsg::Data { data } => {
                        stdout.push_str(&String::from_utf8_lossy(&data));
                    }
                    ChannelMsg::ExtendedData { data, .. } => {
                        stderr.push_str(&String::from_utf8_lossy(&data));
                    }
                    ChannelMsg::ExitStatus { exit_status } => exit_code = exit_status as i32,
                    _ => {}
                }
            }
        }

        Ok(DokkuOutput {
            exit_code,
            stdout,
            stderr,
        })
    }

    async fn close_session(session: Session) {
        let _ = tokio::time::timeout(
            DISCONNECT_TIMEOUT,
            session.disconnect(Disconnect::ByApplication, "", ""),
        )
        .await;
    }

    /// Opens an SSH PTY, runs the remote `dokku enter` command, and bridges
    /// browser commands/events until the shell exits, the viewer closes, or a
    /// lifetime cap fires. The shared SSH session is never torn down for a
    /// viewer disconnect; only the terminal channel is closed.
    async fn run_terminal(
        &self,
        command: &DokkuCommand,
        initial_size: TerminalSize,
        mut commands: tokio::sync::mpsc::Receiver<TerminalCommand>,
        events: tokio::sync::mpsc::Sender<TerminalEvent>,
    ) -> Result<(), DokkuError> {
        let use_root = self.use_root_session(command);
        let remote = remote_command(&command.argv(), use_root);
        // Unlike the long-lived shell, connect/channel/PTY setup must not
        // hang forever on an unreachable host: bound it like every read
        // command (`COMMAND_TIMEOUT_SECS`).
        let setup = async {
            let mut session = self.session_handle(use_root).await?;
            let channel = match session.channel_open_session().await {
                Ok(channel) => channel,
                Err(_) => {
                    self.invalidate_if_current(use_root, &session).await;
                    session = self.session_handle(use_root).await?;
                    session
                        .channel_open_session()
                        .await
                        .map_err(|err| DokkuError::Connect(err.to_string()))?
                }
            };

            if let Err(err) = channel
                .request_pty(
                    true,
                    "xterm-256color",
                    u32::from(initial_size.cols),
                    u32::from(initial_size.rows),
                    0,
                    0,
                    &[],
                )
                .await
            {
                self.invalidate_if_current(use_root, &session).await;
                return Err(DokkuError::Connect(err.to_string()));
            }
            if let Err(err) = channel.exec(true, remote).await {
                self.invalidate_if_current(use_root, &session).await;
                return Err(DokkuError::Connect(err.to_string()));
            }
            Ok((session, channel))
        };
        let (session, channel) = match tokio::time::timeout(self.timeout, setup).await {
            Ok(result) => result?,
            Err(_) => {
                self.invalidate_session(use_root).await;
                return Err(DokkuError::Timeout {
                    secs: self.timeout.as_secs(),
                });
            }
        };

        let (mut read, write) = channel.split();
        let started = tokio::time::Instant::now();
        let mut last_activity = started;
        let mut exit_code: Option<u32> = None;

        loop {
            let deadline = self.terminal_deadline(started, last_activity);
            tokio::select! {
                msg = read.wait() => match msg {
                    Some(ChannelMsg::Data { data }) => {
                        last_activity = tokio::time::Instant::now();
                        let deadline = self.terminal_deadline(started, last_activity);
                        match with_deadline(
                            deadline,
                            events.send(TerminalEvent::Output(data.to_vec())),
                        )
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => {
                                let _ = write.close().await;
                                return Err(DokkuError::StreamClosed);
                            }
                            Err(()) => {
                                return self
                                    .finish_terminal_for_cap(
                                        async { let _ = write.close().await; },
                                        &events,
                                        started,
                                    )
                                    .await;
                            }
                        }
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        last_activity = tokio::time::Instant::now();
                        let deadline = self.terminal_deadline(started, last_activity);
                        match with_deadline(
                            deadline,
                            events.send(TerminalEvent::Output(data.to_vec())),
                        )
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => {
                                let _ = write.close().await;
                                return Err(DokkuError::StreamClosed);
                            }
                            Err(()) => {
                                return self
                                    .finish_terminal_for_cap(
                                        async { let _ = write.close().await; },
                                        &events,
                                        started,
                                    )
                                    .await;
                            }
                        }
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = Some(exit_status);
                    }
                    Some(_) => {}
                    None => break,
                },
                cmd = commands.recv() => match cmd {
                    Some(TerminalCommand::Data(data)) => {
                        last_activity = tokio::time::Instant::now();
                        let deadline = self.terminal_deadline(started, last_activity);
                        match with_deadline(deadline, write.data_bytes(data)).await {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => {
                                let _ = write.close().await;
                                return Err(DokkuError::Connect(err.to_string()));
                            }
                            Err(()) => {
                                return self
                                    .finish_terminal_for_cap(
                                        async { let _ = write.close().await; },
                                        &events,
                                        started,
                                    )
                                    .await;
                            }
                        }
                    }
                    Some(TerminalCommand::Resize(size)) => {
                        last_activity = tokio::time::Instant::now();
                        let deadline = self.terminal_deadline(started, last_activity);
                        match with_deadline(
                            deadline,
                            write.window_change(
                                u32::from(size.cols),
                                u32::from(size.rows),
                                0,
                                0,
                            ),
                        )
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => {
                                let _ = write.close().await;
                                return Err(DokkuError::Connect(err.to_string()));
                            }
                            Err(()) => {
                                return self
                                    .finish_terminal_for_cap(
                                        async { let _ = write.close().await; },
                                        &events,
                                        started,
                                    )
                                    .await;
                            }
                        }
                    }
                    Some(TerminalCommand::Close) | None => {
                        let _ = write.close().await;
                        return Err(DokkuError::StreamClosed);
                    }
                },
                () = sleep_until_optional(deadline) => {
                    return self
                        .finish_terminal_for_cap(
                            async { let _ = write.close().await; },
                            &events,
                            started,
                        )
                        .await;
                }
            }
        }

        if session.is_closed() {
            self.invalidate_if_current(use_root, &session).await;
            return Err(DokkuError::Connect(
                "SSH session closed during the terminal session".to_owned(),
            ));
        }

        let (ok, message) = match exit_code {
            Some(0) | None => (true, "Terminal session ended.".to_owned()),
            Some(code) => (false, format!("Terminal session ended (exit code {code}).")),
        };
        // The remote side is already gone; never block indefinitely on a
        // stalled viewer when delivering the final event.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            events.send(TerminalEvent::Closed { ok, message }),
        )
        .await;
        Ok(())
    }

    fn terminal_deadline(
        &self,
        started: tokio::time::Instant,
        last_activity: tokio::time::Instant,
    ) -> Option<tokio::time::Instant> {
        let max_deadline = self.terminal_max.map(|max| started + max);
        let idle_deadline = self.terminal_idle.map(|idle| last_activity + idle);
        match (max_deadline, idle_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Closes the remote channel immediately on a cap, then makes a bounded
    /// best-effort attempt to deliver the terminal event. Called from paths
    /// where an awaited send/write itself timed out, so it must never block.
    async fn finish_terminal_for_cap<F>(
        &self,
        close: F,
        events: &tokio::sync::mpsc::Sender<TerminalEvent>,
        started: tokio::time::Instant,
    ) -> Result<(), DokkuError>
    where
        F: std::future::Future<Output = ()> + Send,
    {
        let message = if self
            .terminal_max
            .is_some_and(|max| started.elapsed() >= max)
        {
            tracing::info!("terminal session reached its maximum lifetime; closing channel");
            "Terminal session reached its maximum lifetime.".to_owned()
        } else {
            tracing::info!("terminal session idle timeout; closing channel");
            "Terminal session ended after being idle.".to_owned()
        };
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), close).await;
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            events.send(TerminalEvent::Closed { ok: true, message }),
        )
        .await;
        Ok(())
    }

    async fn invalidate_session(&self, root: bool) {
        if let Some(session) = self.session_slot(root).lock().await.take() {
            Self::close_session(session).await;
        }
    }

    fn command_timeout(&self, command: &DokkuCommand) -> Option<Duration> {
        match command.timeout() {
            CommandTimeout::Default => Some(self.timeout),
            CommandTimeout::Indefinite => None,
            CommandTimeout::Slow(timeout) => Some(timeout),
        }
    }

    /// Runs `command`, optionally streaming output chunks to `sink`. Action
    /// commands have no timeout, slow read probes use their own bound, and the
    /// rest are bounded by `COMMAND_TIMEOUT_SECS`.
    async fn execute(
        &self,
        command: &DokkuCommand,
        sink: Option<tokio::sync::mpsc::Sender<String>>,
        stdin: Option<&str>,
    ) -> Result<DokkuOutput, DokkuError> {
        let use_root = self.use_root_session(command);
        let remote_command = remote_command(&command.argv(), use_root);
        let timeout = self.command_timeout(command);
        let max_stream = if command.is_live_log_tail() {
            self.log_stream_max
        } else {
            None
        };
        let fut = self.run_command(&remote_command, sink, stdin, max_stream, use_root);
        let result = match timeout {
            Some(secs) => match tokio::time::timeout(secs, fut).await {
                Ok(result) => result,
                Err(_) => {
                    self.invalidate_session(use_root).await;
                    Err(DokkuError::Timeout {
                        secs: secs.as_secs(),
                    })
                }
            },
            None => fut.await,
        };
        with_root_hint(command, self.root_user.is_some(), result)
    }

    fn load_key(path: &Path) -> Result<PrivateKeyWithHashAlg, DokkuError> {
        let secret = std::fs::read_to_string(path).map_err(|err| DokkuError::KeyLoad {
            path: path.to_path_buf(),
            error: err.to_string(),
        })?;
        let key = decode_secret_key(&secret, None)
            .map_err(|err| DokkuError::KeyParse(err.to_string()))?;
        Ok(PrivateKeyWithHashAlg::new(Arc::new(key), None))
    }
}

/// Dokku refuses root-gated commands run over the main (`dokku` user)
/// connection with exit 1 and `This command must be run as root`. When no
/// root identity is configured that failure is operator configuration, not
/// a plugin problem, so the run log gets a hint naming the fix instead of
/// leaving the bare refusal to interpret. Configured root sessions and
/// every other outcome pass through untouched.
fn with_root_hint(
    command: &DokkuCommand,
    root_configured: bool,
    result: Result<DokkuOutput, DokkuError>,
) -> Result<DokkuOutput, DokkuError> {
    if root_configured || !command.requires_root() {
        return result;
    }
    match result {
        Err(DokkuError::Exit { code, stderr }) if stderr.contains("must be run as root") => {
            let separator = if stderr.is_empty() || stderr.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            Err(DokkuError::Exit {
                code,
                stderr: format!(
                    "{stderr}{separator}Hint: this command must run as root, but no root \
                     SSH session is configured. Set DOKKU_ROOT_SSH_USER=root on the \
                     dokku-ui app and add the app's public key as a plain \
                     authorized_keys entry for that user, then restart the app."
                ),
            })
        }
        other => other,
    }
}

fn finalize(output: DokkuOutput) -> Result<DokkuOutput, DokkuError> {
    match output.exit_code {
        0 => Ok(output),
        code => Err(DokkuError::Exit {
            code,
            stderr: output.stderr,
        }),
    }
}

/// Joins argv into the string the remote login shell executes. Arguments made
/// of shell-safe characters are passed through bare; anything else — including
/// the empty string `<plugin>:logs` uses as its follow-flag placeholder — is
/// single-quoted so it reaches dokku verbatim.
fn shell_command(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The string sent over SSH for `argv`. The main connection logs in as the
/// `dokku` user, whose authorized keys are sshcommand-forced to the dokku
/// binary, so the bare subcommand (`plugin:install …`) is the invocation.
/// The root session is a plain login shell with no forced command, so it
/// needs the explicit binary: `dokku plugin:install …` — which is also the
/// form in which dokku's root gate passes.
fn remote_command(argv: &[String], via_root_session: bool) -> String {
    let command = shell_command(argv);
    if via_root_session {
        format!("dokku {command}")
    } else {
        command
    }
}

fn quote_arg(arg: &str) -> String {
    let bare = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:@=+,".contains(c));
    if bare {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

#[async_trait]
impl DokkuClient for RusshClient {
    async fn exec(&self, command: &DokkuCommand) -> Result<DokkuOutput, DokkuError> {
        self.execute(command, None, None).await
    }

    async fn exec_with_stdin(
        &self,
        command: &DokkuCommand,
        stdin: &str,
    ) -> Result<DokkuOutput, DokkuError> {
        self.execute(command, None, Some(stdin)).await
    }

    async fn exec_streaming(
        &self,
        command: &DokkuCommand,
        sink: tokio::sync::mpsc::Sender<String>,
    ) -> Result<DokkuOutput, DokkuError> {
        self.execute(command, Some(sink), None).await
    }

    async fn open_terminal(
        &self,
        command: &DokkuCommand,
        initial_size: TerminalSize,
        commands: tokio::sync::mpsc::Receiver<TerminalCommand>,
        events: tokio::sync::mpsc::Sender<TerminalEvent>,
    ) -> Result<(), DokkuError> {
        self.run_terminal(command, initial_size, commands, events)
            .await
    }
}

/// Waits until `deadline`, or forever when no cap is configured, so the same
/// `select!` arm serves both capped and uncapped sessions.
async fn sleep_until_optional(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending::<()>().await,
    }
}

/// Awaits `future`, bounded by a session deadline when one is configured, so
/// a stalled browser/backend cannot suspend the terminal's cap timers.
async fn with_deadline<F: std::future::Future>(
    deadline: Option<tokio::time::Instant>,
    future: F,
) -> Result<F::Output, ()> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, future)
            .await
            .map_err(|_| ()),
        None => Ok(future.await),
    }
}

struct HostKeyHandler {
    host: String,
    port: u16,
    known_hosts_path: Option<PathBuf>,
}

impl client::Handler for HostKeyHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let Some(path) = &self.known_hosts_path else {
            return Ok(true);
        };
        let key = server_public_key.public_key();
        match check_known_hosts_path(&self.host, self.port, &key, path) {
            Ok(true) => Ok(true),
            Ok(false) => match learn_known_hosts_path(&self.host, self.port, &key, path) {
                Ok(()) => Ok(true),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to record host key");
                    Ok(false)
                }
            },
            Err(err) => {
                tracing::warn!(error = %err, "host key verification failed");
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn with_deadline_bounds_pending_work() {
        let expired = Some(tokio::time::Instant::now() + Duration::from_millis(10));
        let result: Result<(), ()> = with_deadline(expired, std::future::pending::<()>()).await;
        assert_eq!(result, Err(()));

        let future_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(1));
        assert_eq!(with_deadline(future_deadline, async { 7 }).await, Ok(7));
        assert_eq!(with_deadline(None, async { 9 }).await, Ok(9));
    }

    #[test]
    fn handle_is_sync() {
        fn assert_sync<T: Sync>() {}
        assert_sync::<russh::client::Handle<super::HostKeyHandler>>();
    }

    #[test]
    fn shell_command_leaves_plain_arguments_bare() {
        let argv = vec![
            "ps:report".to_owned(),
            "myapp".to_owned(),
            "--format".to_owned(),
            "json".to_owned(),
        ];
        assert_eq!(shell_command(&argv), "ps:report myapp --format json");
    }

    #[test]
    fn shell_command_quotes_the_empty_follow_flag_slot() {
        let argv = vec![
            "redis:logs".to_owned(),
            "candid".to_owned(),
            String::new(),
            "200".to_owned(),
        ];
        assert_eq!(shell_command(&argv), "redis:logs candid '' 200");
    }

    #[test]
    fn shell_command_keeps_mount_specs_bare() {
        let argv = vec![
            "storage:mount".to_owned(),
            "myapp".to_owned(),
            "/var/lib/dokku/data/storage/myapp:/app/storage:ro,Z".to_owned(),
        ];
        assert_eq!(
            shell_command(&argv),
            "storage:mount myapp /var/lib/dokku/data/storage/myapp:/app/storage:ro,Z"
        );
    }

    #[test]
    fn shell_command_quotes_and_escapes_unsafe_arguments() {
        assert_eq!(quote_arg("two words"), "'two words'");
        assert_eq!(quote_arg("it's"), r#"'it'\''s'"#);
        assert_eq!(quote_arg("$HOME"), "'$HOME'");
    }

    #[test]
    fn remote_command_prefixes_dokku_only_for_the_root_session() {
        let argv = vec![
            "plugin:install".to_owned(),
            "https://github.com/dokku/dokku-redis.git".to_owned(),
        ];
        assert_eq!(
            remote_command(&argv, false),
            "plugin:install https://github.com/dokku/dokku-redis.git"
        );
        assert_eq!(
            remote_command(&argv, true),
            "dokku plugin:install https://github.com/dokku/dokku-redis.git"
        );
    }

    fn client_with(vars: &[(&str, &str)]) -> RusshClient {
        let map: std::collections::HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let settings = Settings::from_map(&map).expect("settings");
        RusshClient::new(&settings)
    }

    #[test]
    fn root_session_is_opt_in_and_only_for_root_gated_commands() {
        let install = DokkuCommand::PluginInstall {
            url: "https://github.com/dokku/dokku-redis.git".into(),
            name: None,
            committish: None,
        };
        // Default: no root identity configured, everything uses the main
        // connection (dokku will refuse root-gated commands itself).
        let plain = client_with(&[]);
        assert!(!plain.use_root_session(&install));
        assert!(!plain.use_root_session(&DokkuCommand::PluginList));

        let rooted = client_with(&[("DOKKU_ROOT_SSH_USER", "root")]);
        assert!(rooted.use_root_session(&install));
        assert!(rooted.use_root_session(&DokkuCommand::PluginUpdate {
            name: "redis".into(),
            committish: None,
        }));
        assert!(rooted.use_root_session(&DokkuCommand::SshKeysAdd { name: "ci".into() }));
        assert!(!rooted.use_root_session(&DokkuCommand::PluginList));
        assert!(!rooted.use_root_session(&DokkuCommand::AppsList));

        // A root identity identical to the main user collapses to the main
        // session (no sshcommand forced-command double prefix).
        let same = client_with(&[("DOKKU_SSH_USER", "root"), ("DOKKU_ROOT_SSH_USER", "root")]);
        assert!(!same.use_root_session(&install));
    }

    #[test]
    fn root_refusal_gets_config_hint_only_when_unconfigured() {
        let install = DokkuCommand::PluginInstall {
            url: "https://github.com/dokku/dokku-redis.git".into(),
            name: None,
            committish: None,
        };
        let refused = Err(DokkuError::Exit {
            code: 1,
            stderr: " !     This command must be run as root\n".to_owned(),
        });

        // Unconfigured: the refusal gains the DOKKU_ROOT_SSH_USER hint.
        let hinted = with_root_hint(&install, false, refused.clone());
        let Err(DokkuError::Exit { code, stderr }) = &hinted else {
            panic!("expected exit error, got {hinted:?}");
        };
        assert_eq!(*code, 1);
        assert!(stderr.contains("must be run as root"), "{stderr}");
        assert!(stderr.contains("DOKKU_ROOT_SSH_USER=root"), "{stderr}");
        assert!(stderr.contains("authorized_keys"), "{stderr}");

        // Configured root session: dokku's stderr passes through verbatim.
        assert_eq!(with_root_hint(&install, true, refused.clone()), refused);
        // Non-root-gated commands and unrelated failures are untouched.
        assert_eq!(
            with_root_hint(&DokkuCommand::PluginList, false, refused.clone()),
            refused
        );
        let other = Err(DokkuError::Exit {
            code: 1,
            stderr: "boom".to_owned(),
        });
        assert_eq!(with_root_hint(&install, false, other.clone()), other);
        // Successes pass through.
        let ok = Ok(DokkuOutput::ok("done"));
        assert_eq!(with_root_hint(&install, false, ok.clone()), ok);
    }
}
