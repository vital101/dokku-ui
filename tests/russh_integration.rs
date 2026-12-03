use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dokku_ui::dokku::{DokkuClient, DokkuError, RusshClient};
use dokku_ui::domain::command::DokkuCommand;
use dokku_ui::domain::parse::{parse_apps_list, parse_ps_report};
use dokku_ui::settings::Settings;
use russh::keys::{PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId};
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

struct FakeDokku {
    stdin: Arc<std::sync::Mutex<Vec<String>>>,
    /// A command waiting for the client's EOF before it answers, like a
    /// remote prompt that would otherwise block a timeout-less mutation.
    eof_waiter: Option<ChannelId>,
}

impl server::Handler for FakeDokku {
    type Error = russh::Error;

    async fn auth_publickey(&mut self, _user: &str, _key: &PublicKey) -> Result<Auth, Self::Error> {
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
    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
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
async fn exec_streaming_forwards_output_as_it_arrives() {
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
    assert!(
        chunks.len() >= 2,
        "output forwarded in separate chunks: {chunks:?}"
    );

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
    let (addr, server, connections, _stdin) = spawn_fake_dokku_with_stdin().await;
    (addr, server, connections)
}

async fn spawn_fake_dokku_with_stdin() -> (
    std::net::SocketAddr,
    tokio::task::JoinHandle<()>,
    Arc<AtomicUsize>,
    Arc<std::sync::Mutex<Vec<String>>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let connections = Arc::new(AtomicUsize::new(0));
    let stdin = Arc::new(std::sync::Mutex::new(Vec::new()));

    let host_key = PrivateKey::from_openssh(HOST_KEY).expect("parse host key");
    let config = Arc::new(server::Config {
        keys: vec![host_key],
        ..server::Config::default()
    });

    let connections_for_task = connections.clone();
    let stdin_for_task = stdin.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            connections_for_task.fetch_add(1, Ordering::SeqCst);
            let config = config.clone();
            let stdin = stdin_for_task.clone();
            tokio::spawn(async move {
                let _ = server::run_stream(
                    config,
                    stream,
                    FakeDokku {
                        stdin,
                        eof_waiter: None,
                    },
                )
                .await;
            });
        }
    });

    (addr, server, connections, stdin)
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
