use std::io;
use std::sync::Arc;

pub mod auth;
pub mod dokku;
pub mod domain;
pub mod error;
pub mod images;
pub mod plugin_versions;
pub mod settings;
pub mod storage;
pub mod web;

/// Install rustls' process-wide provider before building reqwest clients.
///
/// reqwest 0.13 is built with `rustls-no-provider`, so it uses the same ring
/// backend as russh instead of pulling a second aws-lc-rs stack (which also
/// needs cmake). rustls deprecates this provider because ring lacks
/// post-quantum key exchange; outbound calls here only reach the Docker Hub and
/// GitHub APIs.
fn install_tls_provider() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub async fn run(settings: settings::Settings) -> io::Result<()> {
    install_tls_provider();
    storage::ensure_db_parent_dir(&settings.database_url)?;
    let pool = storage::connect(&settings.database_url)
        .await
        .map_err(io::Error::other)?;
    let client: Arc<dyn dokku::DokkuClient> = Arc::new(dokku::RusshClient::new(&settings));
    let snapshot = Arc::new(dokku::SnapshotStore::new(client.clone(), pool.clone()));
    let capabilities = Arc::new(dokku::CapabilitiesStore::new(client.clone(), pool.clone()));
    let _refresher = dokku::spawn_refresher(
        snapshot.clone(),
        std::time::Duration::from_secs(settings.snapshot_refresh_secs),
    );
    let _capabilities_refresher = dokku::spawn_capabilities_refresher(
        capabilities.clone(),
        std::time::Duration::from_secs(settings.snapshot_refresh_secs),
    );
    if settings.metrics_refresh_secs > 0 {
        let metrics = Arc::new(dokku::MetricsStore::new(
            client.clone(),
            capabilities.clone(),
            pool.clone(),
            settings.metrics_refresh_secs,
            settings.metrics_du_every_secs,
            settings.metrics_ttl_secs,
        ));
        let _metrics_refresher = dokku::spawn_metrics_refresher(
            metrics,
            std::time::Duration::from_secs(settings.metrics_refresh_secs),
        );
    }
    let image_source: Arc<dyn images::ImageTagSource> =
        Arc::new(images::DockerHubSource::new().map_err(io::Error::other)?);
    let image_tags = Arc::new(images::ImageTagStore::new(
        image_source,
        storage::image_tags::SqliteImageTagCache::new(pool.clone()),
        settings.image_tags_ttl_secs,
    ));
    let plugin_source: Arc<dyn plugin_versions::PluginVersionSource> =
        Arc::new(plugin_versions::GithubPluginVersionSource::new().map_err(io::Error::other)?);
    let plugin_versions = Arc::new(plugin_versions::PluginVersionStore::new(
        plugin_source,
        storage::plugin_versions::SqlitePluginVersionCache::new(pool.clone()),
        settings.plugin_versions_ttl_secs,
    ));
    let state = web::AppState {
        action_runs: Arc::new(storage::runs::SqliteRunsRepo::with_policy(
            pool.clone(),
            storage::runs::RunPolicy {
                activity_ttl_secs: settings.activity_ttl_secs as i64,
                log_ttl_secs: settings.run_log_ttl_secs as i64,
                orphan_after_secs: storage::runs::ORPHAN_AFTER_SECS,
            },
        )),
        jobs: Arc::new(storage::jobs::SqliteJobsRepo::new(pool.clone())),
        capabilities,
        db: pool.clone(),
        settings: settings.clone(),
        dokku: client,
        snapshot,
        webhooks: Arc::new(storage::webhooks::SqliteWebhooksRepo::new(pool.clone())),
        deploy_sources: Arc::new(storage::deploy_sources::SqliteDeploySources::new(
            pool.clone(),
        )),
        image_tags,
        plugin_versions,
        plugin_sources: Arc::new(storage::plugin_versions::SqlitePluginSources::new(
            pool.clone(),
        )),
        service_image_config: Arc::new(
            storage::service_image_config::SqliteServiceImageConfig::new(pool),
        ),
    };
    // The durable job workers: they reclaim expired leases and run any queued
    // jobs whose enqueuing process died. Prompt execution still happens in the
    // handler via the immediate executor; this pool is the safety net.
    let _worker = dokku::spawn_worker(state.clone(), "worker-0");
    let _worker = dokku::spawn_worker(state.clone(), "worker-1");
    actix_web::HttpServer::new(move || web::build_app(state.clone()))
        .bind(("0.0.0.0", settings.port))?
        .run()
        .await
}

#[cfg(test)]
mod tests {
    use super::install_tls_provider;

    #[test]
    fn ring_tls_provider_supports_reqwest_clients() {
        install_tls_provider();
        assert!(reqwest::Client::builder().build().is_ok());
    }
}
