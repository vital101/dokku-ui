//! Dev-only mock server for visual/UX review and manual poking.
//!
//! Runs the full actix app on `0.0.0.0:8080` against a fixture-backed
//! [`DokkuClient`] — **no SSH connection is ever attempted**, so this can
//! never touch a real Dokku host. Never referenced by the prod `Dockerfile`;
//! run it with:
//!
//! ```sh
//! docker compose run --rm -T -p 8080:8080 web sh -c \
//!   'tailwindcss -i assets/input.css -o static/css/app.css --minify && \
//!    cargo run --example mock_server'
//! ```
//!
//! State lives in `dev-data/mock-ui.db` (gitignored). Start with an empty DB
//! and drive the `/setup` first-run flow in a browser, or wipe the file to
//! reset. Fixture outputs come from `tests/fixtures/` (golden captures from a
//! real dokku 0.38.4 host, DSNs redacted).

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;

use dokku_ui::dokku::client::{TerminalCommand, TerminalEvent};
use dokku_ui::dokku::{
    CapabilitiesStore, DokkuClient, DokkuError, DokkuOutput, FakeResolver, MetricsStore,
    SnapshotStore,
};
use dokku_ui::domain::capabilities::CapabilityFamily;
use dokku_ui::domain::command::DokkuCommand;
use dokku_ui::domain::terminal::TerminalSize;
use dokku_ui::images::{ImageTagError, ImageTagSource, ImageTagStore};
use dokku_ui::plugin_versions::PluginVersionStore;
use dokku_ui::settings::Settings;
use dokku_ui::storage;
use dokku_ui::storage::deploy_sources::SqliteDeploySources;
use dokku_ui::storage::image_tags::SqliteImageTagCache;
use dokku_ui::storage::jobs::SqliteJobsRepo;
use dokku_ui::storage::plugin_versions::{SqlitePluginSources, SqlitePluginVersionCache};
use dokku_ui::storage::runs::SqliteRunsRepo;
use dokku_ui::storage::service_image_config::SqliteServiceImageConfig;
use dokku_ui::storage::webhooks::SqliteWebhooksRepo;
use dokku_ui::web::{AppState, build_app};

// --- fixtures ---------------------------------------------------------------

const APPS_LIST: &str = include_str!("../tests/fixtures/apps_list.txt");
const DOKKU_VERSION: &str = include_str!("../tests/fixtures/dokku_version.txt");
const PLUGIN_LIST: &str = include_str!("../tests/fixtures/plugin_list.txt");
const LOGS_HELP: &str = include_str!("../tests/fixtures/logs_help.txt");
const NGINX_HELP: &str = include_str!("../tests/fixtures/nginx_help.txt");
const APPS_REPORT: &str = include_str!("../tests/fixtures/apps_report.json");
const APPS_REPORT_LOCKED: &str = include_str!("../tests/fixtures/apps_report_locked.json");
const PS_REPORT: &str = include_str!("../tests/fixtures/ps_report.json");
const PS_NOT_DEPLOYED: &str = include_str!("../tests/fixtures/ps_report_not_deployed.json");
const PS_MISSING: &str = include_str!("../tests/fixtures/ps_report_missing.json");
const PS_SCALE: &str = include_str!("../tests/fixtures/ps_scale.txt");
const PS_INSPECT: &str = include_str!("../tests/fixtures/ps_inspect.json");
const BUILDS: &str = include_str!("../tests/fixtures/builds_report.json");
const BUILDS_FAILED: &str = include_str!("../tests/fixtures/builds_report_failed.json");
const DOMAINS_REPORT: &str = include_str!("../tests/fixtures/domains_report.json");
const PORTS_REPORT: &str = include_str!("../tests/fixtures/ports_report.txt");
const PROXY_REPORT: &str = include_str!("../tests/fixtures/proxy_report.txt");
const SCHEDULER_REPORT: &str = include_str!("../tests/fixtures/scheduler_report.txt");
const RESOURCE_REPORT: &str = include_str!("../tests/fixtures/resource_report.txt");
const HTTP_AUTH_REPORT: &str = include_str!("../tests/fixtures/http_auth_report.txt");
const CONFIG_SHOW: &str = include_str!("../tests/fixtures/config_show.txt");
const CONFIG_SHOW_EMPTY: &str = include_str!("../tests/fixtures/config_show_empty.txt");
const LOGS: &str = include_str!("../tests/fixtures/logs.txt");
const LOGS_FAILED: &str = include_str!("../tests/fixtures/logs_failed_populated.txt");
const GIT_REPORT: &str = include_str!("../tests/fixtures/git_report.txt");
const GIT_PUBLIC_KEY_MISSING: &str = include_str!("../tests/fixtures/git_public_key_missing.txt");
const CERTS_REPORT: &str = include_str!("../tests/fixtures/certs_report.txt");
const CERTS_REPORT_APP: &str = include_str!("../tests/fixtures/certs_report_app.txt");
const LE_LIST: &str = include_str!("../tests/fixtures/letsencrypt_list.txt");
const LE_ACTIVE_TRUE: &str = include_str!("../tests/fixtures/letsencrypt_active_true.txt");
const CRON_EMPTY: &str = include_str!("../tests/fixtures/cron_list_empty.json");
const BUILDPACKS_EMPTY: &str = include_str!("../tests/fixtures/buildpacks_list_empty.txt");
const BUILDER_REPORT: &str = include_str!("../tests/fixtures/builder_report.txt");
const STORAGE_REPORT: &str = include_str!("../tests/fixtures/storage_report.txt");
const LIST_ENTRIES: &str = include_str!("../tests/fixtures/list_entries.json");
const VOLUME_USAGE: &str = include_str!("../tests/fixtures/volume_usage.txt");
const POSTGRES_LIST: &str = include_str!("../tests/fixtures/postgres_list.txt");
const MYSQL_LIST: &str = include_str!("../tests/fixtures/mysql_list.txt");
const REDIS_LIST: &str = include_str!("../tests/fixtures/redis_list.txt");
const MONGO_LIST: &str = include_str!("../tests/fixtures/mongo_list.txt");
const SERVICE_LIST_EMPTY: &str = include_str!("../tests/fixtures/service_list_empty.txt");
const POSTGRES_INFO: &str = include_str!("../tests/fixtures/postgres_info.txt");
const REDIS_INFO: &str = include_str!("../tests/fixtures/redis_info.txt");
const APP_LINKS: &str = include_str!("../tests/fixtures/app_links.txt");
const REDIS_LOGS: &str = include_str!("../tests/fixtures/redis_logs.txt");
const REDIS_STATS: &str = include_str!("../tests/fixtures/redis_stats.txt");
const REDIS_DU: &str = include_str!("../tests/fixtures/redis_du.txt");
const SSH_KEYS: &str = include_str!("../tests/fixtures/ssh_keys_list.txt");
const REDIS_TAGS: &str = include_str!("../tests/fixtures/dockerhub_redis_tags.json");
const POSTGRES_TAGS: &str = include_str!("../tests/fixtures/dockerhub_postgres_tags.json");

/// Replaces the fixture's embedded name with the requested one so per-app
/// reports line up with the app names in `apps_list.txt`.
fn sub(fixture: &str, from: &str, to: &str) -> String {
    fixture.replace(from, to)
}

fn ok(stdout: impl Into<String>) -> Result<DokkuOutput, DokkuError> {
    Ok(DokkuOutput::ok(stdout))
}

/// A `DokkuClient` that answers every command from the golden fixtures.
/// Mutations succeed with a banner so action runs stream to completion.
struct FixtureClient;

#[async_trait]
impl DokkuClient for FixtureClient {
    async fn exec(&self, command: &DokkuCommand) -> Result<DokkuOutput, DokkuError> {
        match command {
            DokkuCommand::AppsList => ok(APPS_LIST),
            DokkuCommand::DokkuVersion => ok(DOKKU_VERSION),
            DokkuCommand::PluginList => ok(PLUGIN_LIST),
            DokkuCommand::PluginInstall { url, name, .. } => ok(format!(
                "-----> Plugin {} enabled\n",
                name.as_deref()
                    .map(str::to_owned)
                    .or_else(|| dokku_ui::domain::plugin::derived_plugin_name(url))
                    .unwrap_or_else(|| "custom".to_owned())
            )),
            DokkuCommand::PluginUpdate { name, .. } => ok(format!("Plugin ({name}) updated\n")),
            DokkuCommand::Help { family } => match family {
                CapabilityFamily::Logs => ok(LOGS_HELP),
                CapabilityFamily::NginxAccessLogs | CapabilityFamily::NginxErrorLogs => {
                    ok(NGINX_HELP)
                }
            },
            DokkuCommand::AppsReport { app } => {
                if app.as_str() == "my-app" {
                    ok(APPS_REPORT_LOCKED)
                } else {
                    ok(APPS_REPORT)
                }
            }
            DokkuCommand::PsReport { app } => match app.as_str() {
                "api.internal" => ok(PS_NOT_DEPLOYED),
                "1st-app" => ok(PS_MISSING),
                _ => ok(PS_REPORT),
            },
            DokkuCommand::PsScaleGet { app } => ok(sub(PS_SCALE, "roboswarm-server", app.as_str())),
            DokkuCommand::PsInspect { app } => ok(sub(PS_INSPECT, "alpha", app.as_str())),
            DokkuCommand::BuildsReport { app } => {
                if app.as_str() == "1st-app" {
                    ok(BUILDS_FAILED)
                } else {
                    ok(BUILDS)
                }
            }
            DokkuCommand::DomainsReport { .. } => ok(DOMAINS_REPORT),
            DokkuCommand::PortsReport { app } => ok(sub(PORTS_REPORT, "alpha", app.as_str())),
            DokkuCommand::ProxyReport { app } => ok(sub(PROXY_REPORT, "alpha", app.as_str())),
            DokkuCommand::SchedulerReport { app } => {
                ok(sub(SCHEDULER_REPORT, "alpha", app.as_str()))
            }
            DokkuCommand::ResourceReport { app } => ok(sub(RESOURCE_REPORT, "alpha", app.as_str())),
            DokkuCommand::HttpAuthReport { app } => {
                ok(sub(HTTP_AUTH_REPORT, "alpha", app.as_str()))
            }
            DokkuCommand::ConfigShow { app } => {
                if app.as_str() == "my-app" {
                    ok(CONFIG_SHOW_EMPTY)
                } else {
                    ok(sub(CONFIG_SHOW, "myapp", app.as_str()))
                }
            }
            DokkuCommand::Logs { .. } => ok(LOGS),
            DokkuCommand::LogsFailed { app } => ok(sub(LOGS_FAILED, "dokku-ui", app.as_str())),
            DokkuCommand::NginxAccessLogs { .. } | DokkuCommand::NginxErrorLogs { .. } => ok(LOGS),
            DokkuCommand::GitReport { app } => ok(sub(GIT_REPORT, "dokku-ui", app.as_str())),
            // A host with no generated deploy key exits 1; the UI treats that
            // as a guidance state, not an error.
            DokkuCommand::GitPublicKey => Err(DokkuError::Exit {
                code: 1,
                stderr: GIT_PUBLIC_KEY_MISSING.to_owned(),
            }),
            DokkuCommand::CertsReport { app } => match app {
                Some(app) => ok(sub(CERTS_REPORT_APP, "dokku-ui", app.as_str())),
                None => ok(CERTS_REPORT),
            },
            DokkuCommand::LetsencryptList => ok(LE_LIST),
            DokkuCommand::LetsencryptActive { .. } => ok(LE_ACTIVE_TRUE),
            DokkuCommand::CronList { .. } => ok(CRON_EMPTY),
            DokkuCommand::BuildpacksList { .. } => ok(BUILDPACKS_EMPTY),
            DokkuCommand::BuilderReport { app } => {
                ok(sub(BUILDER_REPORT, "p1-scratch2", app.as_str()))
            }
            DokkuCommand::StorageReport => ok(STORAGE_REPORT),
            DokkuCommand::StorageListEntries => ok(LIST_ENTRIES),
            DokkuCommand::StorageUsage { .. } => ok(VOLUME_USAGE),
            DokkuCommand::ServiceList { plugin } => match plugin.as_str() {
                "postgres" => ok(POSTGRES_LIST),
                "mysql" => ok(MYSQL_LIST),
                "redis" => ok(REDIS_LIST),
                "mongo" => ok(MONGO_LIST),
                _ => ok(SERVICE_LIST_EMPTY),
            },
            DokkuCommand::ServiceInfo {
                plugin, service, ..
            } => match plugin.as_str() {
                "postgres" => ok(sub(POSTGRES_INFO, "roboswarm-db", service)),
                _ => ok(sub(REDIS_INFO, "candid", service)),
            },
            DokkuCommand::ServiceLinks { .. } => ok("myapp\n"),
            DokkuCommand::AppLinks { .. } => ok(APP_LINKS),
            DokkuCommand::ServiceLogs { .. } => ok(REDIS_LOGS),
            DokkuCommand::ServiceStats { .. } => ok(REDIS_STATS),
            DokkuCommand::ServiceDataUsage { .. } => ok(REDIS_DU),
            DokkuCommand::SshKeysList => ok(SSH_KEYS),
            // Every mutation succeeds, so job runs stream to completion.
            other => ok(format!("-----> mock ok: {}", other.argv().join(" "))),
        }
    }

    async fn exec_with_stdin(
        &self,
        command: &DokkuCommand,
        _stdin: &str,
    ) -> Result<DokkuOutput, DokkuError> {
        self.exec(command).await
    }

    /// Fixture terminal: a tiny line-echo shell so the xterm modal can be
    /// exercised in the mock server without a real Dokku host.
    async fn open_terminal(
        &self,
        _command: &DokkuCommand,
        _initial_size: TerminalSize,
        mut commands: tokio::sync::mpsc::Receiver<TerminalCommand>,
        events: tokio::sync::mpsc::Sender<TerminalEvent>,
    ) -> Result<(), DokkuError> {
        if events
            .send(TerminalEvent::Output(b"\x1b[32mmock\x1b[0m$ ".to_vec()))
            .await
            .is_err()
        {
            return Err(DokkuError::StreamClosed);
        }
        let mut line = Vec::new();
        while let Some(command) = commands.recv().await {
            match command {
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
                TerminalCommand::Data(data) => {
                    for byte in data {
                        match byte {
                            b'\r' | b'\n' => {
                                let input = String::from_utf8_lossy(&line).trim().to_owned();
                                line.clear();
                                let exiting = input == "exit";
                                let mut output = if exiting {
                                    b"\r\nlogout\r\n".to_vec()
                                } else {
                                    format!("\r\nmock: {input}\r\n").into_bytes()
                                };
                                output.extend(b"\x1b[32mmock\x1b[0m$ ");
                                if events.send(TerminalEvent::Output(output)).await.is_err() {
                                    return Err(DokkuError::StreamClosed);
                                }
                                if exiting {
                                    let _ = events
                                        .send(TerminalEvent::Closed {
                                            ok: true,
                                            message: "Terminal session ended.".to_owned(),
                                        })
                                        .await;
                                    return Ok(());
                                }
                            }
                            0x7f | 0x08 => {
                                if line.pop().is_some()
                                    && events
                                        .send(TerminalEvent::Output(b"\x08 \x08".to_vec()))
                                        .await
                                        .is_err()
                                {
                                    return Err(DokkuError::StreamClosed);
                                }
                            }
                            0x03 => {
                                line.clear();
                                if events
                                    .send(TerminalEvent::Output(
                                        b"^C\r\n\x1b[32mmock\x1b[0m$ ".to_vec(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    return Err(DokkuError::StreamClosed);
                                }
                            }
                            b if b >= 0x20 || b == b'\t' => {
                                line.push(b);
                                if events.send(TerminalEvent::Output(vec![b])).await.is_err() {
                                    return Err(DokkuError::StreamClosed);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        Err(DokkuError::StreamClosed)
    }
}

/// Serves the Docker Hub tag fixtures so the service-upgrade selector renders.
struct StaticTags;

#[async_trait]
impl ImageTagSource for StaticTags {
    async fn fetch(&self, repo: &str) -> Result<Vec<String>, ImageTagError> {
        let fixture = if repo.contains("postgres") {
            POSTGRES_TAGS
        } else {
            REDIS_TAGS
        };
        let parsed: serde_json::Value =
            serde_json::from_str(fixture).map_err(|e| ImageTagError::Parse(e.to_string()))?;
        Ok(parsed["results"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "dokku_ui=debug,actix_web=info".into()),
        )
        .init();

    let mut vars = HashMap::new();
    vars.insert("PORT".to_owned(), "8080".to_owned());
    // Container-local path by default: WAL-mode SQLite on the macOS bind mount
    // intermittently returns SQLITE_IOERR under Docker Desktop file sharing.
    // Override with MOCK_DATABASE_URL if a shared file is really needed.
    vars.insert(
        "DATABASE_URL".to_owned(),
        std::env::var("MOCK_DATABASE_URL")
            .unwrap_or_else(|_| "sqlite:///tmp/mock-ui.db?mode=rwc".to_owned()),
    );
    // Sample metrics quickly so the metrics tab has rows during a review.
    vars.insert("METRICS_REFRESH_SECS".to_owned(), "5".to_owned());
    vars.insert("METRICS_DU_EVERY_SECS".to_owned(), "30".to_owned());
    let settings = Settings::from_map(&vars).map_err(std::io::Error::other)?;

    storage::ensure_db_parent_dir(&settings.database_url)?;
    let pool = storage::connect(&settings.database_url)
        .await
        .map_err(std::io::Error::other)?;

    let client: Arc<dyn DokkuClient> = Arc::new(FixtureClient);
    let snapshot = Arc::new(SnapshotStore::with_resolver(
        client.clone(),
        Arc::new(FakeResolver::all()),
        pool.clone(),
    ));
    let capabilities = Arc::new(CapabilitiesStore::new(client.clone(), pool.clone()));
    let _refresher = dokku_ui::dokku::spawn_refresher(
        snapshot.clone(),
        std::time::Duration::from_secs(settings.snapshot_refresh_secs),
    );
    let _capabilities_refresher = dokku_ui::dokku::spawn_capabilities_refresher(
        capabilities.clone(),
        std::time::Duration::from_secs(settings.snapshot_refresh_secs),
    );

    let metrics = Arc::new(MetricsStore::new(
        client.clone(),
        capabilities.clone(),
        pool.clone(),
        settings.metrics_refresh_secs,
        settings.metrics_du_every_secs,
        settings.metrics_ttl_secs,
    ));
    let _metrics_refresher = dokku_ui::dokku::spawn_metrics_refresher(
        metrics,
        std::time::Duration::from_secs(settings.metrics_refresh_secs),
    );

    let image_tags = Arc::new(ImageTagStore::new(
        Arc::new(StaticTags),
        SqliteImageTagCache::new(pool.clone()),
        settings.image_tags_ttl_secs,
    ));

    let state = AppState {
        action_runs: Arc::new(SqliteRunsRepo::new(pool.clone())),
        jobs: Arc::new(SqliteJobsRepo::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhooksRepo::new(pool.clone())),
        deploy_sources: Arc::new(SqliteDeploySources::new(pool.clone())),
        capabilities,
        image_tags,
        // The mock server stays offline: latest-version lookups are disabled.
        plugin_versions: Arc::new(PluginVersionStore::disabled(SqlitePluginVersionCache::new(
            pool.clone(),
        ))),
        plugin_sources: Arc::new(SqlitePluginSources::new(pool.clone())),
        service_image_config: Arc::new(SqliteServiceImageConfig::new(pool.clone())),
        db: pool,
        settings: settings.clone(),
        dokku: client,
        snapshot,
    };

    let _worker = dokku_ui::dokku::spawn_worker(state.clone(), "worker-0");
    let _worker = dokku_ui::dokku::spawn_worker(state.clone(), "worker-1");

    tracing::info!(
        port = settings.port,
        "mock server listening (fixture-backed, no SSH)"
    );
    actix_web::HttpServer::new(move || build_app(state.clone()))
        .bind(("0.0.0.0", settings.port))?
        .run()
        .await
}
