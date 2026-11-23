use sqlx::SqlitePool;

use super::snapshots::now_ms;

/// Deploy-source kinds stored in `app_deploy_sources.kind`.
pub const KIND_REPO: &str = "repo";
pub const KIND_IMAGE: &str = "image";
pub const KIND_ARCHIVE: &str = "archive";

/// How many known sources per kind the Deploy tab offers in its dropdowns.
pub const MAX_SOURCES_PER_KIND: usize = 8;

/// One known deploy source for an app. `value` may contain URL credentials;
/// callers must mask it before rendering (see `domain::git::mask_url_credentials`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploySource {
    pub kind: String,
    pub value: String,
    pub last_ok: bool,
    pub used_at: i64,
}

/// The last post-deploy health verdict for an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployHealth {
    pub healthy: bool,
    pub checked_at: i64,
}

/// Row I/O for the shared `app_deploy_sources` / `app_deploy_health` tables, so
/// every container sees the same known-good sources and health verdicts.
#[derive(Debug, Clone)]
pub struct SqliteDeploySources {
    pool: SqlitePool,
}

impl SqliteDeploySources {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Records a deploy attempt (or, from the executor, its outcome). Upserts
    /// on (app, kind, value) and bumps `used_at`, so re-deploying the same
    /// source moves it to the top of the list.
    pub async fn record(
        &self,
        app: &str,
        kind: &str,
        value: &str,
        last_ok: bool,
    ) -> Result<(), sqlx::Error> {
        let now = now_ms();
        sqlx::query(
            "INSERT INTO app_deploy_sources (app, kind, value, last_ok, used_at) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT(app, kind, value) DO UPDATE SET \
               last_ok = excluded.last_ok, used_at = excluded.used_at",
        )
        .bind(app)
        .bind(kind)
        .bind(value)
        .bind(last_ok)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Known sources of one kind, most recently used first; known-good ones
    /// ahead of failed ones within the same recency.
    pub async fn list(&self, app: &str, kind: &str) -> Result<Vec<DeploySource>, sqlx::Error> {
        let rows = sqlx::query_as::<_, DeploySourceRow>(
            "SELECT kind, value, last_ok, used_at FROM app_deploy_sources \
             WHERE app = ? AND kind = ? \
             ORDER BY last_ok DESC, used_at DESC, value ASC LIMIT ?",
        )
        .bind(app)
        .bind(kind)
        .bind(MAX_SOURCES_PER_KIND as i64)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(DeploySource::from).collect())
    }

    /// The most recently used source of one kind (any outcome).
    pub async fn latest(&self, app: &str, kind: &str) -> Result<Option<DeploySource>, sqlx::Error> {
        let row = sqlx::query_as::<_, DeploySourceRow>(
            "SELECT kind, value, last_ok, used_at FROM app_deploy_sources \
             WHERE app = ? AND kind = ? ORDER BY used_at DESC, value ASC LIMIT 1",
        )
        .bind(app)
        .bind(kind)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(DeploySource::from))
    }

    /// The most recently used source of any kind — the one a rollback should
    /// move away from.
    pub async fn latest_any(&self, app: &str) -> Result<Option<DeploySource>, sqlx::Error> {
        let row = sqlx::query_as::<_, DeploySourceRow>(
            "SELECT kind, value, last_ok, used_at FROM app_deploy_sources \
             WHERE app = ? ORDER BY used_at DESC, kind ASC, value ASC LIMIT 1",
        )
        .bind(app)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(DeploySource::from))
    }

    /// The most recent known-good source of one kind, excluding `exclude`
    /// (the value that just failed) — the rollback target.
    pub async fn previous_ok(
        &self,
        app: &str,
        kind: &str,
        exclude: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT value FROM app_deploy_sources \
             WHERE app = ? AND kind = ? AND last_ok = 1 AND value != ? \
             ORDER BY used_at DESC, value ASC LIMIT 1",
        )
        .bind(app)
        .bind(kind)
        .bind(exclude)
        .fetch_optional(&self.pool)
        .await
    }

    /// Drops all rows for an app (app destroy).
    pub async fn delete_app(&self, app: &str) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM app_deploy_sources WHERE app = ?")
            .bind(app)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM app_deploy_health WHERE app = ?")
            .bind(app)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn health(&self, app: &str) -> Result<Option<DeployHealth>, sqlx::Error> {
        let row = sqlx::query_as::<_, HealthRow>(
            "SELECT healthy, checked_at FROM app_deploy_health WHERE app = ?",
        )
        .bind(app)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(DeployHealth::from))
    }

    pub async fn set_health(&self, app: &str, healthy: bool) -> Result<(), sqlx::Error> {
        let now = now_ms();
        sqlx::query(
            "INSERT INTO app_deploy_health (app, healthy, checked_at) VALUES (?, ?, ?) \
             ON CONFLICT(app) DO UPDATE SET healthy = excluded.healthy, \
               checked_at = excluded.checked_at",
        )
        .bind(app)
        .bind(healthy)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[derive(sqlx::FromRow)]
struct DeploySourceRow {
    kind: String,
    value: String,
    last_ok: bool,
    used_at: i64,
}

impl From<DeploySourceRow> for DeploySource {
    fn from(row: DeploySourceRow) -> Self {
        Self {
            kind: row.kind,
            value: row.value,
            last_ok: row.last_ok,
            used_at: row.used_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct HealthRow {
    healthy: bool,
    checked_at: i64,
}

impl From<HealthRow> for DeployHealth {
    fn from(row: HealthRow) -> Self {
        Self {
            healthy: row.healthy,
            checked_at: row.checked_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::storage;

    async fn repo() -> (SqliteDeploySources, TempDir) {
        let dir = TempDir::new().expect("temp dir");
        let url = format!("sqlite://{}/sources.db", dir.path().display());
        let pool = storage::connect(&url).await.expect("connect");
        (SqliteDeploySources::new(pool), dir)
    }

    #[tokio::test]
    async fn record_upserts_and_list_orders_ok_first_then_recency() {
        let (repo, _dir) = repo().await;
        repo.record("alpha", KIND_IMAGE, "ghcr.io/org/app:v1", false)
            .await
            .expect("record");
        repo.record("alpha", KIND_IMAGE, "ghcr.io/org/app:v2", false)
            .await
            .expect("record");
        repo.record("alpha", KIND_IMAGE, "ghcr.io/org/app:v1", true)
            .await
            .expect("re-record ok");

        let list = repo.list("alpha", KIND_IMAGE).await.expect("list");
        assert_eq!(
            list.iter().map(|s| s.value.as_str()).collect::<Vec<_>>(),
            vec!["ghcr.io/org/app:v1", "ghcr.io/org/app:v2"]
        );
        assert!(list[0].last_ok);
        assert!(!list[1].last_ok);

        assert_eq!(repo.list("alpha", KIND_REPO).await.expect("list"), vec![]);
        assert_eq!(repo.list("other", KIND_IMAGE).await.expect("list"), vec![]);
    }

    #[tokio::test]
    async fn latest_and_previous_ok_skip_the_failed_value() {
        let (repo, _dir) = repo().await;
        repo.record("alpha", KIND_ARCHIVE, "https://ex.com/a.tar.gz", true)
            .await
            .expect("record a");
        repo.record("alpha", KIND_ARCHIVE, "https://ex.com/b.tar.gz", false)
            .await
            .expect("record b");

        let latest = repo.latest("alpha", KIND_ARCHIVE).await.expect("latest");
        assert_eq!(latest.expect("latest").value, "https://ex.com/b.tar.gz");
        let latest_any = repo.latest_any("alpha").await.expect("latest_any");
        assert_eq!(
            latest_any.expect("latest_any").value,
            "https://ex.com/b.tar.gz"
        );

        let prev = repo
            .previous_ok("alpha", KIND_ARCHIVE, "https://ex.com/b.tar.gz")
            .await
            .expect("previous_ok");
        assert_eq!(prev.as_deref(), Some("https://ex.com/a.tar.gz"));

        // The only ok row is the excluded one: no rollback target.
        let none = repo
            .previous_ok("alpha", KIND_ARCHIVE, "https://ex.com/a.tar.gz")
            .await
            .expect("previous_ok");
        assert_eq!(none, None);
    }

    #[tokio::test]
    async fn health_roundtrip_and_delete_app_clears_both_tables() {
        let (repo, _dir) = repo().await;
        assert_eq!(repo.health("alpha").await.expect("health"), None);

        repo.set_health("alpha", false).await.expect("set");
        let health = repo.health("alpha").await.expect("health").expect("row");
        assert!(!health.healthy);
        repo.set_health("alpha", true).await.expect("set");
        assert!(
            repo.health("alpha")
                .await
                .expect("health")
                .expect("row")
                .healthy
        );

        repo.record("alpha", KIND_REPO, "https://github.com/org/repo.git", true)
            .await
            .expect("record");
        repo.delete_app("alpha").await.expect("delete");
        assert_eq!(repo.health("alpha").await.expect("health"), None);
        assert_eq!(repo.list("alpha", KIND_REPO).await.expect("list"), vec![]);
    }
}
