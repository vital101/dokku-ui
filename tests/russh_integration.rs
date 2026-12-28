use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dokku_ui::dokku::client::{TerminalCommand, TerminalEvent};
use dokku_ui::dokku::{DokkuClient, DokkuError, RusshClient};
use dokku_ui::domain::AppName;
use dokku_ui::domain::command::DokkuCommand;
use dokku_ui::domain::parse::{parse_apps_list, parse_ps_report};
use dokku_ui::domain::terminal::{TerminalSize, TerminalTarget};
use dokku_ui::settings::Settings;
use russh::keys::PrivateKey;
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, Pty};
use tempfile::TempDir;

const CLIENT_KEY: &str = r#"-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACCzbwX3NbbLK7Cmu4Rl1J5aFqA6IirMVPGJzX9fode/AwAAAJh08OIgdPDi
IAAAAAtzc2gtZWQyNTUxOQAAACCzbwX3NbbLK7Cmu4Rl1J5aFqA6IirMVPGJzX9fode/Aw
AAAEB/V2EkWZzqbAgJMMyfyhphcUw5vB+Jnxzw+rydkdJ/TLNvBfc1tssrsKa7hGXUnloW
oDoiKsxU8YnNf1+h178DAAAAFWphY2tATWFjLmh5cGVyaW9uLmxhbg==
-----END OPENSSH PRIVATE KEY-----"#;

const HOST_KEY: &str = r#"-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACCdgaKCWS6H4SjXphW9axTQGC5Zm9H+1y72KPGCwI+DQwAAAJiecnf8nnJ3
/AAAAAtzc2gtZWQyNTUxOQAAACCdgaKCWS6H4SjXphW9axTQGC5Zm9H+1y72KPGCwI+DQw
AAAEB7P5LeMSaA4no7ja1k70GczXC0xwVyIJVS8rCzu3W9vJ2BooJZLofhKNemFb1rFNAY
Llmb0f7XLvYo8YLAj4NDAAAAFWphY2tATWFjLmh5cGVyaW9uLmxhbg==
-----END OPENSSH PRIVATE KEY-----"#;

#[derive(Default)]
struct FakeTerminalState {
    events: Vec<String>,
    pty: Option<(String, u32, u32)>,
    resizes: Vec<(u32, u32)>,
    inputs: Vec<Vec<u8>>,
    closed: bool,
}

struct FakeDokku {
    stdin: Arc<std::sync::Mutex<Vec<String>>>,
    /// A command waiting for the client's EOF before it answers, like a
    /// remote prompt that would otherwise block a timeout-less mutation.
    eof_waiter: Option<ChannelId>,
    terminal: Arc<std::sync::Mutex<FakeTerminalState>>,
    terminal_channels: Vec<ChannelId>,
}

impl server::Handler for FakeDokku {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    /// Records stdin written by the client and completes the `ssh-keys:add`
    /// command with it (the real plugin reads the key from stdin).
    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let mut state = self.terminal.lock().expect("terminal lock");
        state.pty = Some((term.to_owned(), col_width, row_height));
        state
            .events
            .push(format!("pty:{term}:{col_width}x{row_height}"));
        drop(state);
        session.channel_success(channel)?;
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let mut state = self.terminal.lock().expect("terminal lock");
        state.resizes.push((col_width, row_height));
        state
            .events
            .push(format!("resize:{col_width}x{row_height}"));
        drop(state);
        session.channel_success(channel)?;
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.terminal_channels.contains(&channel) {
            self.terminal.lock().expect("terminal lock").closed = true;
        }
        Ok(())
    }

    /// Records stdin written by the client and completes the `ssh-keys:add`
    /// command with it (the real plugin reads the key from stdin). On a
    /// terminal channel it echoes input back, like an interactive pty.
    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.terminal_channels.contains(&channel) {
            self.terminal
                .lock()
                .expect("terminal lock")
                .inputs
                .push(data.to_vec());
            session.data(channel, data.to_vec())?;
            return Ok(());
        }
        self.stdin
            .lock()
            .expect("stdin lock")
            .push(String::from_utf8_lossy(data).into_owned());
        session.data(channel, "-----> Importing SSH key...\n")?;
        session.exit_status_request(channel, 0)?;
        session.close(channel)?;
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.eof_waiter == Some(channel) {
            self.eof_waiter = None;
            session.data(channel, "saw eof\n")?;
            session.exit_status_request(channel, 0)?;
            session.close(channel)?;
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        if command.starts_with("enter ") {
            self.terminal_channels.push(channel);
            self.terminal
                .lock()
                .expect("terminal lock")
                .events
                .push(format!("exec:{command}"));
            session.channel_success(channel)?;
            match command.as_str() {
                "enter myapp web" | "enter myapp --container-id b1a216b5b1d4" => {
                    session.data(channel, "prompt$ \n")?;
                    return Ok(());
                }
                "enter exitapp web" => {
                    session.data(channel, "bye\n")?;
                    session.exit_status_request(channel, 0)?;
                    session.close(channel)?;
                    return Ok(());
                }
                "enter failapp web" => {
                    session.extended_data(channel, 1, "boom\n")?;
                    session.exit_status_request(channel, 3)?;
                    session.close(channel)?;
                    return Ok(());
                }
                // Keep other terminal channels open for lifetime tests.
                _ => return Ok(()),
            }
        }
        match command.as_str() {
            "apps:list" => {
                session.data(channel, "=====> My Apps\nmyapp\napi.internal\n")?;
                session.exit_status_request(channel, 0)?;
            }
            // The response arrives in `data()` once the key payload is
            // written, mirroring the real plugin's stdin read.
            "ssh-keys:add test-key" => {
                return Ok(());
            }
            "ps:report myapp --format json" => {
                session.data(
                    channel,
                    r#"{"deployed":"true","running":"true","processes":"1","status-web":"running (CID: 1234567890abc)"}"#,
                )?;
                session.exit_status_request(channel, 0)?;
            }
            // The empty string in the middle is the follow-flag placeholder;
            // quoting must preserve it so docker gets `--tail 200`.
            "redis:logs candid '' 200" => {
                session.data(channel, "1:M ready\n")?;
                session.exit_status_request(channel, 0)?;
            }
            // A follow-style command: writes, waits, writes again — the
            // viewer-drop window.
            "logs myapp --tail --num 200" => {
                session.data(channel, "line one\n")?;
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                session.data(channel, "line two\n")?;
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                session.exit_status_request(channel, 0)?;
            }
            // A tail that outlives the test's 1s stream-lifetime cap. After the
            // sleep, don't touch the channel: the client has already closed it.
            "logs slowapp --tail --num 200" => {
                session.data(channel, "line one\n")?;
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                return Ok(());
            }
            "ps:restart myapp" => {
                session.data(channel, "-----> restarting\n")?;
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                session.data(channel, "-----> done\n")?;
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                session.exit_status_request(channel, 0)?;
            }
            // Slow commands used by the timeout tests: both outlast a 1s
            // default timeout, but only the read command is expected to die.
            "ps:stop myapp" => {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                session.data(channel, "-----> stopped\n")?;
                session.exit_status_request(channel, 0)?;
            }
            "apps:report myapp --format json" => {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                session.exit_status_request(channel, 0)?;
            }
            // Wait for the client's EOF before answering, mirroring a remote
            // prompt that reads stdin.
            "ps:stop eof" => {
                self.eof_waiter = Some(channel);
                return Ok(());
            }
            _ => {
                session.extended_data(channel, 1, "unknown command\n")?;
                session.exit_status_request(channel, 1)?;
            }
        }
        session.close(channel)?;
        Ok(())
    }
}

async fn client(addr: std::net::SocketAddr, key_path: &std::path::Path) -> RusshClient {
    client_with_timeout(addr, key_path, 30).await
}

async fn client_with_timeout(
    addr: std::net::SocketAddr,
    key_path: &std::path::Path,
    timeout_secs: u64,
) -> RusshClient {
    client_with_limits(addr, key_path, timeout_secs, 3_600).await
}

async fn client_with_limits(
    addr: std::net::SocketAddr,
    key_path: &std::path::Path,
    timeout_secs: u64,
    log_stream_max_secs: u64,
) -> RusshClient {
    client_with_caps(
        addr,
        key_path,
        timeout_secs,
        log_stream_max_secs,
        3_600,
        1_800,
    )
    .await
}

async fn client_with_terminal_limits(
    addr: std::net::SocketAddr,
    key_path: &std::path::Path,
    terminal_max_secs: u64,
    terminal_idle_secs: u64,
) -> RusshClient {
    client_with_caps(
        addr,
        key_path,
        30,
        3_600,
        terminal_max_secs,
        terminal_idle_secs,
    )
    .await
}

async fn client_with_caps(
    addr: std::net::SocketAddr,
    key_path: &std::path::Path,
    timeout_secs: u64,
    log_stream_max_secs: u64,
    terminal_max_secs: u64,
    terminal_idle_secs: u64,
) -> RusshClient {
    let mut vars = HashMap::new();
    vars.insert("DOKKU_HOST".to_owned(), addr.ip().to_string());
    vars.insert("DOKKU_SSH_PORT".to_owned(), addr.port().to_string());
    vars.insert("DOKKU_SSH_USER".to_owned(), "dokku".to_owned());
    vars.insert(
        "DOKKU_SSH_KEY_PATH".to_owned(),
        key_path.display().to_string(),
    );
    vars.insert("COMMAND_TIMEOUT_SECS".to_owned(), timeout_secs.to_string());
    vars.insert(
        "LOG_STREAM_MAX_SECS".to_owned(),
        log_stream_max_secs.to_string(),
    );
    vars.insert(
        "TERMINAL_MAX_SECS".to_owned(),
        terminal_max_secs.to_string(),
    );
    vars.insert(
        "TERMINAL_IDLE_SECS".to_owned(),
        terminal_idle_secs.to_string(),
    );
    let settings = Settings::from_map(&vars).expect("settings");
    RusshClient::new(&settings)
}

#[tokio::test]
async fn executes_command_and_reads_stdout() {
    let (addr, server, _connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;
    let output = client
        .exec(&DokkuCommand::AppsList)
        .await
        .expect("apps:list succeeds");
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, "=====> My Apps\nmyapp\napi.internal\n");
    assert_eq!(
        parse_apps_list(&output.stdout),
        vec!["myapp".to_owned(), "api.internal".to_owned()]
    );

    server.abort();
}

#[tokio::test]
async fn viewer_disconnect_aborts_the_channel_but_keeps_the_session() {
    let (addr, server, _connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;

    // The viewer is gone before the stream starts — exactly what happens when
    // a browser closes a live-log tab mid-tail. Dropping the receiver flips
    // the client's `is_closed()`; the next poll aborts the channel.
    let (tx, rx) = tokio::sync::mpsc::channel::<String>(8);
    drop(rx);
    let exec = tokio::spawn(async move {
        let err = client
            .exec_streaming(
                &DokkuCommand::Logs {
                    app: dokku_ui::domain::AppName::try_from("myapp").expect("app name"),
                    num_lines: 200,
                    follow: true,
                    process: None,
                },
                tx,
            )
            .await;
        // The shared session survives the abort: the next command still works.
        let session_ok = matches!(&err, Err(dokku_ui::dokku::DokkuError::StreamClosed))
            && client.exec(&DokkuCommand::AppsList).await.ok().is_some();
        (err, session_ok)
    });

    let (err, session_ok) = exec.await.expect("exec finished");
    assert!(
        matches!(&err, Err(dokku_ui::dokku::DokkuError::StreamClosed)),
        "{err:?}"
    );
    assert!(session_ok, "the shared session survives the channel abort");

    server.abort();
}

#[tokio::test]
async fn exec_sends_eof_so_a_remote_prompt_returns() {
    let (addr, server, _connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;
    let app = dokku_ui::domain::AppName::try_from("eof").expect("app name");
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.exec(&DokkuCommand::PsStop { app }),
    )
    .await
    .expect("EOF unblocks the remote prompt")
    .expect("ps:stop succeeds");
    assert_eq!(output.stdout, "saw eof\n");

    server.abort();
}

#[tokio::test]
async fn streams_stderr_and_exit_code_for_failures() {
    let (addr, server, _connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;
    let err = client
        .exec(&DokkuCommand::PsStart {
            app: dokku_ui::domain::AppName::try_from("myapp").expect("app name"),
        })
        .await
        .expect_err("unknown command fails");
    assert!(matches!(
        err,
        dokku_ui::dokku::DokkuError::Exit { code: 1, .. }
    ));

    server.abort();
}

#[tokio::test]
async fn output_parses_with_domain_parsers() {
    let (addr, server, _connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;
    let output = client
        .exec(&DokkuCommand::PsReport {
            app: dokku_ui::domain::AppName::try_from("myapp").expect("app name"),
        })
        .await
        .expect("ps:report succeeds");
    let report = parse_ps_report(&output.stdout).expect("parses");
    assert!(report.deployed);
    assert!(report.running);
    assert_eq!(report.process_count, 1);

    server.abort();
}

#[tokio::test]
async fn reuses_one_connection_across_many_commands() {
    let (addr, server, connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;
    let app = dokku_ui::domain::AppName::try_from("myapp").expect("app name");

    let outputs = [
        client.exec(&DokkuCommand::AppsList).await,
        client
            .exec(&DokkuCommand::PsReport { app: app.clone() })
            .await,
        client.exec(&DokkuCommand::AppsList).await,
        client.exec(&DokkuCommand::PsReport { app }).await,
    ];
    for output in &outputs {
        assert!(
            output.is_ok(),
            "every command succeeds on the reused session"
        );
    }
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "persistent session: one TCP connection for all commands"
    );

    server.abort();
}

#[tokio::test]
async fn failing_commands_do_not_tear_down_the_session() {
    let (addr, server, connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;
    let app = dokku_ui::domain::AppName::try_from("myapp").expect("app name");

    let err = client.exec(&DokkuCommand::PsStart { app }).await;
    assert!(
        matches!(err, Err(dokku_ui::dokku::DokkuError::Exit { code: 1, .. })),
        "unknown command exits nonzero"
    );

    let output = client.exec(&DokkuCommand::AppsList).await;
    assert!(output.is_ok(), "session survives a failed command");
    assert_eq!(connections.load(Ordering::SeqCst), 1);

    server.abort();
}

#[tokio::test]
async fn concurrent_commands_share_one_connection() {
    let (addr, server, connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;
    let app = || dokku_ui::domain::AppName::try_from("myapp").expect("app name");
    let list_command = DokkuCommand::AppsList;
    let ps_commands: Vec<_> = (0..3)
        .map(|_| DokkuCommand::PsReport { app: app() })
        .collect();

    let results = tokio::join!(
        client.exec(&list_command),
        client.exec(&ps_commands[0]),
        client.exec(&ps_commands[1]),
        client.exec(&ps_commands[2])
    );
    for (i, result) in [&results.0, &results.1, &results.2, &results.3]
        .into_iter()
        .enumerate()
    {
        assert!(result.is_ok(), "concurrent command {i} failed");
    }
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "all concurrent commands multiplex over one connection"
    );

    server.abort();
}

#[tokio::test]
async fn exec_streaming_forwards_output_through_sink() {
    let (addr, server, _connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;
    let app = dokku_ui::domain::AppName::try_from("myapp").expect("app name");
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);

    let output = client
        .exec_streaming(&DokkuCommand::PsRestart { app }, tx)
        .await
        .expect("restart succeeds");

    let mut chunks = Vec::new();
    while let Some(chunk) = rx.recv().await {
        chunks.push(chunk);
    }
    assert_eq!(chunks.concat(), "-----> restarting\n-----> done\n");
    assert_eq!(output.stdout, "-----> restarting\n-----> done\n");
    assert!(!chunks.is_empty());

    server.abort();
}

#[tokio::test]
async fn live_log_tails_stop_at_the_lifetime_cap_and_keep_the_session() {
    let (addr, server, connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    // A 1s lifetime cap on an open tail: the SSH-side timer must close the
    // channel even though the sink is still listening.
    let client = client_with_limits(addr, &key_path, 30, 1).await;
    let app = dokku_ui::domain::AppName::try_from("slowapp").expect("app name");
    let (tx, rx) = tokio::sync::mpsc::channel(8);

    let started = std::time::Instant::now();
    let err = client
        .exec_streaming(
            &DokkuCommand::Logs {
                app,
                num_lines: 200,
                follow: true,
                process: None,
            },
            tx,
        )
        .await
        .expect_err("the tail is capped");
    assert!(matches!(err, DokkuError::StreamExpired), "{err:?}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the cap fires promptly"
    );

    drop(rx);

    // The channel close is channel-local: the shared session still works.
    let output = client
        .exec(&DokkuCommand::AppsList)
        .await
        .expect("session survives the capped tail");
    assert_eq!(output.stdout, "=====> My Apps\nmyapp\napi.internal\n");
    assert_eq!(connections.load(Ordering::SeqCst), 1);

    server.abort();
}

#[tokio::test]
async fn mutating_actions_run_without_a_timeout() {
    let (addr, server, _connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client_with_timeout(addr, &key_path, 1).await;
    let app = dokku_ui::domain::AppName::try_from("myapp").expect("app name");

    // A read command slower than the 1s default still times out.
    let err = client
        .exec(&DokkuCommand::AppsReport { app: app.clone() })
        .await
        .expect_err("read commands keep the default timeout");
    assert!(matches!(
        err,
        dokku_ui::dokku::DokkuError::Timeout { secs: 1 }
    ));

    // An action command slower than the default runs to completion.
    let output = client
        .exec(&DokkuCommand::PsStop { app })
        .await
        .expect("actions are not timed out");
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, "-----> stopped\n");

    server.abort();
}

#[tokio::test]
async fn service_logs_preserves_the_empty_positional_flag() {
    let (addr, server, _connections) = spawn_fake_dokku().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;
    let output = client
        .exec(&DokkuCommand::ServiceLogs {
            plugin: dokku_ui::domain::ServicePlugin::try_from("redis").expect("plugin"),
            service: dokku_ui::domain::ServiceName::try_from("candid").expect("service"),
            num_lines: 200,
            follow: false,
            generation: dokku_ui::domain::ServicePluginGeneration::Bash,
        })
        .await
        .expect("service logs succeed");

    assert_eq!(output.stdout, "1:M ready\n");

    server.abort();
}

async fn spawn_fake_dokku() -> (
    std::net::SocketAddr,
    tokio::task::JoinHandle<()>,
    Arc<AtomicUsize>,
) {
    let (addr, server, connections, _stdin, _terminal) = spawn_fake_dokku_full().await;
    (addr, server, connections)
}

async fn spawn_fake_dokku_with_stdin() -> (
    std::net::SocketAddr,
    tokio::task::JoinHandle<()>,
    Arc<AtomicUsize>,
    Arc<std::sync::Mutex<Vec<String>>>,
) {
    let (addr, server, connections, stdin, _terminal) = spawn_fake_dokku_full().await;
    (addr, server, connections, stdin)
}

async fn spawn_fake_dokku_with_terminal() -> (
    std::net::SocketAddr,
    tokio::task::JoinHandle<()>,
    Arc<AtomicUsize>,
    Arc<std::sync::Mutex<FakeTerminalState>>,
) {
    let (addr, server, connections, _stdin, terminal) = spawn_fake_dokku_full().await;
    (addr, server, connections, terminal)
}

async fn spawn_fake_dokku_full() -> (
    std::net::SocketAddr,
    tokio::task::JoinHandle<()>,
    Arc<AtomicUsize>,
    Arc<std::sync::Mutex<Vec<String>>>,
    Arc<std::sync::Mutex<FakeTerminalState>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let connections = Arc::new(AtomicUsize::new(0));
    let stdin = Arc::new(std::sync::Mutex::new(Vec::new()));
    let terminal = Arc::new(std::sync::Mutex::new(FakeTerminalState::default()));

    let host_key = PrivateKey::from_openssh(HOST_KEY).expect("parse host key");
    let mut config = server::Config::default();
    config.keys = vec![host_key];
    let config = Arc::new(config);

    let connections_for_task = connections.clone();
    let stdin_for_task = stdin.clone();
    let terminal_for_task = terminal.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            connections_for_task.fetch_add(1, Ordering::SeqCst);
            let config = config.clone();
            let stdin = stdin_for_task.clone();
            let terminal = terminal_for_task.clone();
            tokio::spawn(async move {
                let _ = server::run_stream(
                    config,
                    stream,
                    FakeDokku {
                        stdin,
                        eof_waiter: None,
                        terminal,
                        terminal_channels: Vec::new(),
                    },
                )
                .await;
            });
        }
    });

    (addr, server, connections, stdin, terminal)
}

#[tokio::test]
async fn exec_with_stdin_delivers_the_payload_and_reads_the_result() {
    let (addr, server, _connections, stdin) = spawn_fake_dokku_with_stdin().await;

    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");

    let client = client(addr, &key_path).await;
    let payload = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc jack@laptop\n";
    let output = client
        .exec_with_stdin(
            &DokkuCommand::SshKeysAdd {
                name: "test-key".into(),
            },
            payload,
        )
        .await
        .expect("ssh-keys:add succeeds");
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, "-----> Importing SSH key...\n");
    assert_eq!(
        stdin.lock().expect("stdin lock").clone(),
        vec![payload.to_owned()],
        "the key reached the remote stdin"
    );

    server.abort();
}

async fn next_terminal_event(rx: &mut tokio::sync::mpsc::Receiver<TerminalEvent>) -> TerminalEvent {
    tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
        .await
        .expect("terminal event within timeout")
        .expect("terminal event channel open")
}

async fn write_test_key() -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().expect("temp dir");
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, CLIENT_KEY).expect("write key");
    (dir, key_path)
}

fn terminal_enter(app: &str, target: TerminalTarget) -> DokkuCommand {
    DokkuCommand::Enter {
        app: AppName::try_from(app).expect("app name"),
        target,
    }
}

#[tokio::test]
async fn interactive_terminal_allocates_a_pty_and_bridges_input_resize_and_teardown() {
    let (addr, server, connections, terminal) = spawn_fake_dokku_with_terminal().await;
    let (_dir, key_path) = write_test_key().await;
    let client = Arc::new(client(addr, &key_path).await);

    let (commands_tx, commands_rx) = tokio::sync::mpsc::channel(8);
    let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(16);
    let command = terminal_enter("myapp", TerminalTarget::process("web").expect("target"));
    let client_for_task = client.clone();
    let task = tokio::spawn(async move {
        client_for_task
            .open_terminal(
                &command,
                TerminalSize {
                    cols: 120,
                    rows: 40,
                },
                commands_rx,
                events_tx,
            )
            .await
    });

    // The fake server sends its banner once the PTY session is executing.
    assert_eq!(
        next_terminal_event(&mut events_rx).await,
        TerminalEvent::Output(b"prompt$ \n".to_vec())
    );
    {
        let state = terminal.lock().expect("terminal lock");
        assert_eq!(
            state.pty,
            Some(("xterm-256color".to_owned(), 120, 40)),
            "client must request an SSH pty before exec"
        );
        let pty_at = state
            .events
            .iter()
            .position(|event| event.starts_with("pty:"))
            .expect("pty event");
        let exec_at = state
            .events
            .iter()
            .position(|event| event == "exec:enter myapp web")
            .expect("exec event");
        assert!(
            pty_at < exec_at,
            "pty request precedes exec: {:?}",
            state.events
        );
    }

    // Raw input bytes reach the remote channel and its echo comes back.
    commands_tx
        .send(TerminalCommand::Data(b"ls\r".to_vec()))
        .await
        .expect("send input");
    assert_eq!(
        next_terminal_event(&mut events_rx).await,
        TerminalEvent::Output(b"ls\r".to_vec())
    );
    assert_eq!(
        terminal.lock().expect("terminal lock").inputs,
        vec![b"ls\r".to_vec()]
    );

    commands_tx
        .send(TerminalCommand::Resize(TerminalSize {
            cols: 100,
            rows: 30,
        }))
        .await
        .expect("send resize");
    let mut saw_resize = false;
    for _ in 0..100 {
        if terminal
            .lock()
            .expect("terminal lock")
            .resizes
            .contains(&(100, 30))
        {
            saw_resize = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(saw_resize, "window-change reached the remote pty");

    // Viewer close is channel-local: the future reports StreamClosed, the
    // channel is closed explicitly, and the shared SSH session survives.
    commands_tx
        .send(TerminalCommand::Close)
        .await
        .expect("send close");
    let err = task.await.expect("task join").expect_err("viewer closed");
    assert!(matches!(err, DokkuError::StreamClosed), "{err:?}");

    let mut closed = false;
    for _ in 0..100 {
        if terminal.lock().expect("terminal lock").closed {
            closed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(closed, "the SSH channel was closed explicitly");
    assert_eq!(
        client
            .exec(&DokkuCommand::AppsList)
            .await
            .expect("apps:list")
            .stdout,
        "=====> My Apps\nmyapp\napi.internal\n"
    );
    assert_eq!(connections.load(Ordering::SeqCst), 1);

    server.abort();
}

#[tokio::test]
async fn interactive_terminal_surfaces_remote_exit_code_and_stderr() {
    let (addr, server, connections, _terminal) = spawn_fake_dokku_with_terminal().await;
    let (_dir, key_path) = write_test_key().await;
    let client = client(addr, &key_path).await;

    let (commands_tx, commands_rx) = tokio::sync::mpsc::channel(8);
    let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(16);
    let command = terminal_enter("failapp", TerminalTarget::process("web").expect("target"));
    let result = client
        .open_terminal(&command, TerminalSize::default(), commands_rx, events_tx)
        .await;
    assert!(result.is_ok(), "remote exit is reported as a closed event");
    drop(commands_tx);
    let mut output = Vec::new();
    let mut closed = None;
    while let Some(event) = events_rx.recv().await {
        match event {
            TerminalEvent::Output(bytes) => output.extend(bytes),
            TerminalEvent::Closed { ok, message } => closed = Some((ok, message)),
        }
    }
    assert_eq!(output, b"boom\n");
    let (ok, message) = closed.expect("closed event");
    assert!(!ok);
    assert!(message.contains("exit code 3"), "{message}");

    // A zero exit is a clean end.
    let (_commands_tx2, commands_rx2) = tokio::sync::mpsc::channel(8);
    let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(16);
    let command = terminal_enter("exitapp", TerminalTarget::process("web").expect("target"));
    let result = client
        .open_terminal(&command, TerminalSize::default(), commands_rx2, events_tx)
        .await;
    assert!(result.is_ok());
    let mut closed = None;
    while let Some(event) = events_rx.recv().await {
        if let TerminalEvent::Closed { ok, message } = event {
            closed = Some((ok, message));
        }
    }
    assert_eq!(closed, Some((true, "Terminal session ended.".to_owned())));
    assert!(client.exec(&DokkuCommand::AppsList).await.is_ok());
    assert_eq!(connections.load(Ordering::SeqCst), 1);

    server.abort();
}

async fn assert_terminal_cap_closes_only_the_channel(max: u64, idle: u64, expected: &str) {
    let (addr, server, connections, _terminal) = spawn_fake_dokku_with_terminal().await;
    let (_dir, key_path) = write_test_key().await;
    let client = Arc::new(client_with_terminal_limits(addr, &key_path, max, idle).await);

    let (commands_tx, commands_rx) = tokio::sync::mpsc::channel(8);
    let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(16);
    let command = terminal_enter("slowapp", TerminalTarget::process("web").expect("target"));
    let client_for_task = client.clone();
    let started = std::time::Instant::now();
    let task = tokio::spawn(async move {
        client_for_task
            .open_terminal(&command, TerminalSize::default(), commands_rx, events_tx)
            .await
    });
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), events_rx.recv())
        .await
        .expect("cap fires promptly")
        .expect("event channel");
    match event {
        TerminalEvent::Closed { ok, message } => {
            assert!(ok, "policy cap is a clean end: {message}");
            assert!(message.contains(expected), "{message}");
        }
        other => panic!("expected Closed, got {other:?}"),
    }
    assert!(task.await.expect("task join").is_ok());
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    drop(commands_tx);

    assert!(client.exec(&DokkuCommand::AppsList).await.is_ok());
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "cap teardown is channel-local; the shared session survives"
    );
    server.abort();
}

#[tokio::test]
async fn interactive_terminal_max_lifetime_closes_only_the_channel() {
    assert_terminal_cap_closes_only_the_channel(1, 0, "maximum lifetime").await;
}

#[tokio::test]
async fn interactive_terminal_idle_timeout_closes_only_the_channel() {
    assert_terminal_cap_closes_only_the_channel(0, 1, "idle").await;
}

#[tokio::test]
async fn interactive_terminal_setup_respects_the_command_timeout() {
    let (addr, server, _connections, terminal) = spawn_fake_dokku_with_terminal().await;
    let (_dir, key_path) = write_test_key().await;
    let client = client_with_timeout(addr, &key_path, 0).await;

    let (commands_tx, commands_rx) = tokio::sync::mpsc::channel(8);
    let (events_tx, _events_rx) = tokio::sync::mpsc::channel(16);
    let command = terminal_enter("myapp", TerminalTarget::process("web").expect("target"));
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.open_terminal(&command, TerminalSize::default(), commands_rx, events_tx),
    )
    .await
    .expect("setup timeout returns promptly")
    .expect_err("zero command timeout expires setup");
    assert!(
        matches!(err, DokkuError::Timeout { secs: 0 }),
        "expected setup Timeout, got {err:?}"
    );
    let state = terminal.lock().expect("terminal lock");
    assert!(state.pty.is_none(), "no pty was requested after timeout");
    assert!(state.events.is_empty(), "{:?}", state.events);
    drop(commands_tx);
    drop(_events_rx);
    server.abort();
}

#[tokio::test]
async fn interactive_terminal_container_target_uses_dokku_container_id_flag() {
    let (addr, server, _connections, terminal) = spawn_fake_dokku_with_terminal().await;
    let (_dir, key_path) = write_test_key().await;
    let client = client(addr, &key_path).await;

    let (commands_tx, commands_rx) = tokio::sync::mpsc::channel(8);
    let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(16);
    let command = terminal_enter(
        "myapp",
        TerminalTarget::container("b1a216b5b1d4").expect("target"),
    );
    let task = tokio::spawn(async move {
        client
            .open_terminal(
                &command,
                TerminalSize { cols: 90, rows: 25 },
                commands_rx,
                events_tx,
            )
            .await
    });
    assert!(matches!(
        next_terminal_event(&mut events_rx).await,
        TerminalEvent::Output(_)
    ));
    let events = terminal.lock().expect("terminal lock").events.clone();
    assert!(
        events.contains(&"exec:enter myapp --container-id b1a216b5b1d4".to_owned()),
        "{events:?}"
    );
    commands_tx
        .send(TerminalCommand::Close)
        .await
        .expect("close");
    let _ = task.await;
    server.abort();
}
