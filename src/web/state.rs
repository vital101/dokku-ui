use std::sync::Arc;

use sqlx::SqlitePool;

use crate::dokku::{CapabilitiesStore, DokkuClient, SnapshotStore};
use crate::images::ImageTagStore;
use crate::plugin_versions::PluginVersionStore;
use crate::settings::Settings;
use crate::storage::deploy_sources::SqliteDeploySources;
use crate::storage::jobs::SqliteJobsRepo;
use crate::storage::plugin_versions::SqlitePluginSources;
use crate::storage::runs::SqliteRunsRepo;
use crate::storage::service_image_config::SqliteServiceImageConfig;
use crate::storage::webhooks::SqliteWebhooksRepo;

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub settings: Settings,
    pub dokku: Arc<dyn DokkuClient>,
    pub snapshot: Arc<SnapshotStore>,
    pub capabilities: Arc<CapabilitiesStore>,
    pub action_runs: Arc<SqliteRunsRepo>,
    pub jobs: Arc<SqliteJobsRepo>,
    pub webhooks: Arc<SqliteWebhooksRepo>,
    pub deploy_sources: Arc<SqliteDeploySources>,
    pub image_tags: Arc<ImageTagStore>,
    pub plugin_versions: Arc<PluginVersionStore>,
    pub plugin_sources: Arc<SqlitePluginSources>,
    pub service_image_config: Arc<SqliteServiceImageConfig>,
}
