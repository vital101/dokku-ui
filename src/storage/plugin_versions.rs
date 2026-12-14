use std::collections::HashMap;

use sqlx::SqlitePool;

use crate::domain::PluginRepo;

/// A cache row for one upstream repo: the latest version found (both fields
/// `None` for a definitive "no release/tag" answer), when it was fetched,
/// and when the last refresh failed (0 when the last attempt succeeded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedPluginVersion {
    pub version: Option<String>,
    pub changelog_url: Option<String>,
    pub fetched_at: i64,
    pub failed_at: i64,
}

/// Shared, durable cache of latest upstream plugin versions, keyed by
/// lowercase `owner/repo`. All containers read and write the same table, so
/// results survive restarts and refresh only when stale; simultaneous cold
/// loads across containers may each probe GitHub once (there is no
/// claim/lease deduping refreshes, mirroring `ImageTagStore`).
#[derive(Debug, Clone)]
pub struct SqlitePluginVersionCache {
    pool: SqlitePool,
}

impl SqlitePluginVersionCache {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Returns the cached row, if any.
    pub async fn get(&self, repo: &str) -> Result<Option<CachedPluginVersion>, sqlx::Error> {
        let row: Option<(Option<String>, Option<String>, i64, i64)> = sqlx::query_as(
            "SELECT version, changelog_url, fetched_at, failed_at \
             FROM plugin_version_cache WHERE repo = ?",
        )
        .bind(repo)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(version, changelog_url, fetched_at, failed_at)| CachedPluginVersion {
                version,
                changelog_url,
                fetched_at,
                failed_at,
            },
        ))
    }

    /// Records a successful lookup. `version`/`changelog_url` are `None`
    /// for a definitive no-upstream answer (negative cache entry).
    pub async fn put(
        &self,
        repo: &str,
        version: Option<&str>,
        changelog_url: Option<&str>,
        fetched_at: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO plugin_version_cache (repo, version, changelog_url, fetched_at, failed_at) \
             VALUES (?, ?, ?, ?, 0) \
             ON CONFLICT(repo) DO UPDATE SET version = excluded.version, \
             changelog_url = excluded.changelog_url, fetched_at = excluded.fetched_at, failed_at = 0",
        )
        .bind(repo)
        .bind(version)
        .bind(changelog_url)
        .bind(fetched_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records a failed refresh without discarding the last good version.
    pub async fn mark_failure(&self, repo: &str, failed_at: i64) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO plugin_version_cache (repo, version, changelog_url, fetched_at, failed_at) \
             VALUES (?, NULL, NULL, 0, ?) \
             ON CONFLICT(repo) DO UPDATE SET failed_at = excluded.failed_at",
        )
        .bind(repo)
        .bind(failed_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[cfg(test)]
    pub async fn failed_at(&self, repo: &str) -> i64 {
        self.get(repo)
            .await
            .expect("get")
            .map(|cached| cached.failed_at)
            .unwrap_or_default()
    }
}

/// Where each UI-installed plugin came from, keyed by plugin name. Stores
/// only the sanitised `owner/repo` key — source URL credentials never
/// persist here.
#[derive(Debug, Clone)]
pub struct SqlitePluginSources {
    pool: SqlitePool,
}

impl SqlitePluginSources {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Records (or replaces) the upstream repo a plugin was installed from.
    pub async fn put(
        &self,
        name: &str,
        repo_key: &str,
        updated_at: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO plugin_sources (name, repo, updated_at) VALUES (?, ?, ?) \
             ON CONFLICT(name) DO UPDATE SET repo = excluded.repo, \
             updated_at = excluded.updated_at",
        )
        .bind(name)
        .bind(repo_key)
        .bind(updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Returns the recorded repo for one plugin, if any. A malformed stored
    /// key (only possible via out-of-band writes) reads as none.
    pub async fn get(&self, name: &str) -> Result<Option<PluginRepo>, sqlx::Error> {
        let key: Option<String> =
            sqlx::query_scalar("SELECT repo FROM plugin_sources WHERE name = ?")
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
        Ok(key.as_deref().and_then(PluginRepo::from_key))
    }

    /// Every recorded source, keyed by plugin name.
    pub async fn all(&self) -> Result<HashMap<String, PluginRepo>, sqlx::Error> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT name, repo FROM plugin_sources")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(name, key)| PluginRepo::from_key(&key).map(|repo| (name, repo)))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::storage;

    async fn pool() -> (SqlitePool, TempDir) {
        let dir = TempDir::new().expect("temp dir");
        let url = format!("sqlite://{}/plugin_versions.db", dir.path().display());
        let pool = storage::connect(&url).await.expect("connect");
        (pool, dir)
    }

    #[tokio::test]
    async fn missing_repo_is_none() {
        let (pool, _dir) = pool().await;
        let cache = SqlitePluginVersionCache::new(pool);
        assert_eq!(cache.get("dokku/dokku-redis").await.expect("get"), None);
    }

    #[tokio::test]
    async fn put_then_get_roundtrips_and_upserts() {
        let (pool, _dir) = pool().await;
        let cache = SqlitePluginVersionCache::new(pool);
        cache
            .put(
                "dokku/dokku-redis",
                Some("2.7.0"),
                Some("https://github.com/dokku/dokku-redis/releases/tag/2.7.0"),
                100,
            )
            .await
            .expect("put");
        assert_eq!(
            cache.get("dokku/dokku-redis").await.expect("get"),
            Some(CachedPluginVersion {
                version: Some("2.7.0".to_owned()),
                changelog_url: Some(
                    "https://github.com/dokku/dokku-redis/releases/tag/2.7.0".to_owned()
                ),
                fetched_at: 100,
                failed_at: 0,
            })
        );

        // A definitive no-upstream answer upserts to NULLs with a fresh stamp.
        cache
            .put("dokku/dokku-redis", None, None, 200)
            .await
            .expect("upsert");
        assert_eq!(
            cache.get("dokku/dokku-redis").await.expect("get"),
            Some(CachedPluginVersion {
                version: None,
                changelog_url: None,
                fetched_at: 200,
                failed_at: 0,
            })
        );
    }

    #[tokio::test]
    async fn mark_failure_keeps_the_last_good_version_and_clears_on_success() {
        let (pool, _dir) = pool().await;
        let cache = SqlitePluginVersionCache::new(pool);
        cache
            .put("dokku/dokku-redis", Some("2.7.0"), Some("https://x"), 100)
            .await
            .expect("put");
        cache
            .mark_failure("dokku/dokku-redis", 150)
            .await
            .expect("mark");
        assert_eq!(cache.failed_at("dokku/dokku-redis").await, 150);
        assert_eq!(
            cache
                .get("dokku/dokku-redis")
                .await
                .expect("get")
                .expect("row")
                .version,
            Some("2.7.0".to_owned())
        );

        cache
            .put("dokku/dokku-redis", Some("2.8.0"), Some("https://y"), 200)
            .await
            .expect("put again");
        assert_eq!(cache.failed_at("dokku/dokku-redis").await, 0);
    }

    #[tokio::test]
    async fn mark_failure_without_a_row_creates_an_empty_cache_entry() {
        let (pool, _dir) = pool().await;
        let cache = SqlitePluginVersionCache::new(pool);
        cache
            .mark_failure("dokku/dokku-solr", 150)
            .await
            .expect("mark");
        assert_eq!(
            cache.get("dokku/dokku-solr").await.expect("get"),
            Some(CachedPluginVersion {
                version: None,
                changelog_url: None,
                fetched_at: 0,
                failed_at: 150,
            })
        );
    }

    #[tokio::test]
    async fn sources_roundtrip_upsert_and_list() {
        let (pool, _dir) = pool().await;
        let sources = SqlitePluginSources::new(pool.clone());
        assert_eq!(sources.get("myplugin").await.expect("get"), None);

        sources
            .put("myplugin", "myorg/dokku-myplugin", 100)
            .await
            .expect("put");
        sources
            .put("redis", "dokku/dokku-redis", 100)
            .await
            .expect("put");
        // Reinstall from a fork replaces the recorded source.
        sources
            .put("myplugin", "otherorg/dokku-myplugin", 200)
            .await
            .expect("upsert");

        assert_eq!(
            sources.get("myplugin").await.expect("get"),
            PluginRepo::new("otherorg", "dokku-myplugin")
        );
        let all = sources.all().await.expect("all");
        assert_eq!(all.len(), 2);
        assert_eq!(
            all.get("redis"),
            PluginRepo::new("dokku", "dokku-redis").as_ref()
        );

        // A malformed stored key (out-of-band write) reads as none and is
        // skipped by `all`.
        sqlx::query(
            "INSERT INTO plugin_sources (name, repo, updated_at) VALUES ('bogus', 'noslash', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed bogus row");
        assert_eq!(sources.get("bogus").await.expect("get"), None);
        assert!(!sources.all().await.expect("all").contains_key("bogus"));
    }
}
