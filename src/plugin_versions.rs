//! Latest-upstream-version lookup for the Plugins page.
//!
//! `PluginVersionStore` serves a shared SQLite cache and refreshes it from a
//! swappable [`PluginVersionSource`]. The real source is the GitHub API; the
//! trait lets tests inject a fake, mirroring the Docker Hub tag store in
//! `src/images.rs`. Lookups are informational only (the Latest column and
//! changelog links) and must never block plugin management: every failure
//! mode degrades to "unknown".

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::join_all;
use serde::Deserialize;

use crate::domain::{
    LatestPluginVersion, PluginRepo, compare_dotted_version, normalize_version_tag,
    parse_dotted_version,
};
use crate::storage::plugin_versions::{CachedPluginVersion, SqlitePluginVersionCache};

const GITHUB_API_BASE: &str = "https://api.github.com";
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// After a failed refresh, wait this long before hitting GitHub again.
/// Stale versions (when present) keep serving during the window.
const FAILURE_BACKOFF_SECS: i64 = 60;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PluginVersionError {
    #[error("github request failed: {0}")]
    Http(String),
    #[error("github returned status {0}")]
    Status(u16),
    #[error("github response was malformed: {0}")]
    Parse(String),
}

/// Fetches a repo's latest upstream version. `Ok(None)` is a definitive
/// "no release and no version tag" answer (negative-cached by the store);
/// `Err` is transient and leaves any stale cache entry in place.
#[async_trait]
pub trait PluginVersionSource: Send + Sync {
    async fn fetch(
        &self,
        repo: &PluginRepo,
    ) -> Result<Option<LatestPluginVersion>, PluginVersionError>;
}

/// Fetches `https://api.github.com/repos/{owner}/{repo}/releases/latest`,
/// falling back to the highest dotted-numeric git tag when the repo has
/// published no release.
pub struct GithubPluginVersionSource {
    client: reqwest::Client,
}

impl GithubPluginVersionSource {
    pub fn new() -> Result<Self, PluginVersionError> {
        let client = reqwest::Client::builder()
            .timeout(FETCH_TIMEOUT)
            .user_agent(concat!("dokku-ui/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| PluginVersionError::Http(err.to_string()))?;
        Ok(Self { client })
    }

    /// GETs `url` as text: `Ok(None)` on a 404, `Err(Status)` on any other
    /// non-success status.
    async fn get_text(&self, url: &str) -> Result<Option<String>, PluginVersionError> {
        let response = self
            .client
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|err| PluginVersionError::Http(err.to_string()))?;
        let status = response.status();
        if status.as_u16() == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(PluginVersionError::Status(status.as_u16()));
        }
        Ok(Some(response.text().await.map_err(|err| {
            PluginVersionError::Http(err.to_string())
        })?))
    }
}

#[async_trait]
impl PluginVersionSource for GithubPluginVersionSource {
    async fn fetch(
        &self,
        repo: &PluginRepo,
    ) -> Result<Option<LatestPluginVersion>, PluginVersionError> {
        let release_url = format!(
            "{GITHUB_API_BASE}/repos/{}/{}/releases/latest",
            repo.owner, repo.repo
        );
        if let Some(body) = self.get_text(&release_url).await? {
            return parse_latest_release(&body, repo).map(Some);
        }
        // No published release: the highest dotted-numeric tag is the best
        // available "latest", with the releases index as its changelog.
        let tags_url = format!(
            "{GITHUB_API_BASE}/repos/{}/{}/tags?per_page=100",
            repo.owner, repo.repo
        );
        let Some(body) = self.get_text(&tags_url).await? else {
            return Ok(None);
        };
        let names = parse_tag_names(&body)?;
        Ok(select_latest_tag(&names).map(|tag| LatestPluginVersion {
            version: normalize_version_tag(&tag),
            changelog_url: format!("https://github.com/{}/{}/releases", repo.owner, repo.repo),
        }))
    }
}

/// Parses a GitHub `releases/latest` response body for `repo`. The
/// `html_url` is trusted only when it points inside this repo's own
/// `github.com` path; otherwise the release URL is synthesized from the tag.
pub fn parse_latest_release(
    body: &str,
    repo: &PluginRepo,
) -> Result<LatestPluginVersion, PluginVersionError> {
    #[derive(Deserialize)]
    struct ReleaseResponse {
        tag_name: String,
        html_url: String,
    }
    let parsed: ReleaseResponse =
        serde_json::from_str(body).map_err(|err| PluginVersionError::Parse(err.to_string()))?;
    let tag = parsed.tag_name.trim();
    if tag.is_empty() {
        return Err(PluginVersionError::Parse("empty tag_name".to_owned()));
    }
    let own_prefix = format!("https://github.com/{}/{}/", repo.owner, repo.repo);
    let changelog_url = if parsed.html_url.starts_with(&own_prefix) {
        parsed.html_url
    } else if is_url_safe_tag(tag) {
        format!("{own_prefix}releases/tag/{tag}")
    } else {
        format!("{own_prefix}releases")
    };
    Ok(LatestPluginVersion {
        version: normalize_version_tag(tag),
        changelog_url,
    })
}

/// Extracts tag names from a GitHub `tags` response body.
pub fn parse_tag_names(body: &str) -> Result<Vec<String>, PluginVersionError> {
    #[derive(Deserialize)]
    struct TagItem {
        name: String,
    }
    let parsed: Vec<TagItem> =
        serde_json::from_str(body).map_err(|err| PluginVersionError::Parse(err.to_string()))?;
    Ok(parsed.into_iter().map(|item| item.name).collect())
}

/// Picks the highest dotted-numeric tag (e.g. `2.7.0` over `v2.6.1` and
/// `nightly-2026-01`). Returns the tag as written.
pub fn select_latest_tag(names: &[String]) -> Option<String> {
    let mut best: Option<(String, Vec<u64>)> = None;
    for name in names {
        let Some(version) = parse_dotted_version(name) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some((_, best_version)) => {
                compare_dotted_version(&version, best_version) == std::cmp::Ordering::Greater
            }
        };
        if replace {
            best = Some((name.clone(), version));
        }
    }
    best.map(|(name, _)| name)
}

fn is_url_safe_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag != "."
        && tag != ".."
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
}

/// Cache-backed latest-version lookup shared by every container. Fresh rows
/// (including definitive no-upstream rows) serve without network; stale rows
/// refresh concurrently; failures serve stale data and back off briefly.
pub struct PluginVersionStore {
    source: Arc<dyn PluginVersionSource>,
    cache: SqlitePluginVersionCache,
    ttl_secs: i64,
}

/// A source that never reaches the network (tests, and `ttl = 0`).
struct NoopPluginVersionSource;

#[async_trait]
impl PluginVersionSource for NoopPluginVersionSource {
    async fn fetch(
        &self,
        _repo: &PluginRepo,
    ) -> Result<Option<LatestPluginVersion>, PluginVersionError> {
        Ok(None)
    }
}

impl PluginVersionStore {
    pub fn new(
        source: Arc<dyn PluginVersionSource>,
        cache: SqlitePluginVersionCache,
        ttl_secs: u64,
    ) -> Self {
        Self {
            source,
            cache,
            ttl_secs: ttl_secs as i64,
        }
    }

    /// A store that never fetches versions (used when lookup is disabled).
    pub fn disabled(cache: SqlitePluginVersionCache) -> Self {
        Self::new(Arc::new(NoopPluginVersionSource), cache, 0)
    }

    /// `PLUGIN_VERSIONS_TTL_SECS=0` disables remote fetching entirely.
    pub fn enabled(&self) -> bool {
        self.ttl_secs > 0
    }

    /// Resolves the latest version for each repo, keyed by lowercase
    /// `owner/repo`. Repos are deduplicated (every core plugin shares the
    /// `dokku/dokku` lookup) and stale entries refresh concurrently, so a
    /// cold cache costs at most one fetch timeout of latency. Unknown and
    /// disabled lookups map to `None`; this never errors.
    pub async fn latest_versions(
        &self,
        repos: &[PluginRepo],
    ) -> HashMap<String, Option<LatestPluginVersion>> {
        let mut unique: Vec<PluginRepo> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for repo in repos {
            if seen.insert(repo.key()) {
                unique.push(repo.clone());
            }
        }
        if !self.enabled() {
            return unique.into_iter().map(|repo| (repo.key(), None)).collect();
        }

        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut results: HashMap<String, Option<LatestPluginVersion>> =
            HashMap::with_capacity(unique.len());
        let mut stale: Vec<(PluginRepo, Option<CachedPluginVersion>)> = Vec::new();
        for repo in &unique {
            let cached = self.cache.get(&repo.key()).await.ok().flatten();
            let fresh = cached.as_ref().is_some_and(|row| {
                row.fetched_at > 0 && now.saturating_sub(row.fetched_at) < self.ttl_secs
            });
            let backing_off = cached.as_ref().is_some_and(|row| {
                row.failed_at > 0 && now.saturating_sub(row.failed_at) < FAILURE_BACKOFF_SECS
            });
            if fresh || backing_off {
                results.insert(repo.key(), cached.as_ref().and_then(cached_to_latest));
            } else {
                stale.push((repo.clone(), cached));
            }
        }

        let fetched = join_all(stale.iter().map(|(repo, cached)| async move {
            (repo.key(), self.refresh(repo, cached.clone(), now).await)
        }))
        .await;
        results.extend(fetched);
        results
    }

    async fn refresh(
        &self,
        repo: &PluginRepo,
        cached: Option<CachedPluginVersion>,
        now: i64,
    ) -> Option<LatestPluginVersion> {
        let key = repo.key();
        match self.source.fetch(repo).await {
            Ok(Some(latest)) => {
                if let Err(err) = self
                    .cache
                    .put(
                        &key,
                        Some(&latest.version),
                        Some(&latest.changelog_url),
                        now,
                    )
                    .await
                {
                    tracing::warn!(repo = %key, error = %err, "failed to cache plugin version");
                }
                Some(latest)
            }
            Ok(None) => {
                if let Err(err) = self.cache.put(&key, None, None, now).await {
                    tracing::warn!(repo = %key, error = %err, "failed to cache plugin version");
                }
                None
            }
            Err(err) => {
                if let Err(cache_err) = self.cache.mark_failure(&key, now).await {
                    tracing::warn!(repo = %key, error = %cache_err, "failed to record plugin version failure");
                }
                tracing::warn!(repo = %key, error = %err, "plugin version refresh failed; serving stale");
                cached.as_ref().and_then(cached_to_latest)
            }
        }
    }
}

fn cached_to_latest(cached: &CachedPluginVersion) -> Option<LatestPluginVersion> {
    match (&cached.version, &cached.changelog_url) {
        (Some(version), Some(changelog_url)) => Some(LatestPluginVersion {
            version: version.clone(),
            changelog_url: changelog_url.clone(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tempfile::TempDir;

    use super::*;
    use crate::storage;

    const RELEASE_FIXTURE: &str = include_str!("../tests/fixtures/github_release.json");
    const TAGS_FIXTURE: &str = include_str!("../tests/fixtures/github_tags.json");

    struct FakeSource {
        calls: AtomicUsize,
        result: Result<Option<LatestPluginVersion>, PluginVersionError>,
    }

    impl FakeSource {
        fn ok(version: &str) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                result: Ok(Some(LatestPluginVersion {
                    version: version.to_owned(),
                    changelog_url: format!(
                        "https://github.com/dokku/dokku-redis/releases/tag/{version}"
                    ),
                })),
            })
        }

        fn none() -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                result: Ok(None),
            })
        }

        fn err(err: PluginVersionError) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                result: Err(err),
            })
        }
    }

    #[async_trait]
    impl PluginVersionSource for FakeSource {
        async fn fetch(
            &self,
            _repo: &PluginRepo,
        ) -> Result<Option<LatestPluginVersion>, PluginVersionError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result.clone()
        }
    }

    async fn pool() -> (sqlx::SqlitePool, TempDir) {
        let dir = TempDir::new().expect("temp dir");
        let url = format!("sqlite://{}/plugin_versions.db", dir.path().display());
        let pool = storage::connect(&url).await.expect("connect");
        (pool, dir)
    }

    fn redis() -> PluginRepo {
        PluginRepo::new("dokku", "dokku-redis").expect("repo")
    }

    #[test]
    fn parses_a_latest_release_response() {
        let latest = parse_latest_release(RELEASE_FIXTURE, &redis()).expect("parse");
        assert_eq!(latest.version, "2.7.0");
        assert_eq!(
            latest.changelog_url,
            "https://github.com/dokku/dokku-redis/releases/tag/2.7.0"
        );
        assert!(parse_latest_release("not json", &redis()).is_err());
        assert!(
            parse_latest_release(r#"{"tag_name":"","html_url":"https://x"}"#, &redis()).is_err()
        );
    }

    #[test]
    fn release_urls_outside_the_repo_are_synthesized_not_trusted() {
        let body = r#"{"tag_name":"v1.0.0","html_url":"https://evil.example/phish"}"#;
        let latest = parse_latest_release(body, &redis()).expect("parse");
        assert_eq!(latest.version, "1.0.0");
        assert_eq!(
            latest.changelog_url,
            "https://github.com/dokku/dokku-redis/releases/tag/v1.0.0"
        );
    }

    #[test]
    fn parses_tag_names_and_selects_the_highest_version() {
        let names = parse_tag_names(TAGS_FIXTURE).expect("parse");
        assert_eq!(select_latest_tag(&names).as_deref(), Some("2.7.0"));
        assert_eq!(select_latest_tag(&[]), None);
        assert_eq!(
            select_latest_tag(&["nightly".to_owned(), "main".to_owned()]),
            None
        );
        assert!(parse_tag_names("not json").is_err());
    }

    #[tokio::test]
    async fn fetches_and_caches_on_a_miss() {
        let (pool, _dir) = pool().await;
        let source = FakeSource::ok("2.7.0");
        let store =
            PluginVersionStore::new(source.clone(), SqlitePluginVersionCache::new(pool), 3600);

        let first = store.latest_versions(&[redis()]).await;
        assert_eq!(
            first
                .get("dokku/dokku-redis")
                .expect("key")
                .as_ref()
                .map(|l| l.version.as_str()),
            Some("2.7.0")
        );
        // The second call is served from the fresh cache.
        let second = store.latest_versions(&[redis()]).await;
        assert_eq!(second, first);
        assert_eq!(source.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn dedupes_repeated_repos_in_one_batch() {
        let (pool, _dir) = pool().await;
        let source = FakeSource::ok("2.7.0");
        let store =
            PluginVersionStore::new(source.clone(), SqlitePluginVersionCache::new(pool), 3600);

        let results = store
            .latest_versions(&[redis(), redis(), PluginRepo::dokku_core(), redis()])
            .await;
        assert_eq!(results.len(), 2);
        assert_eq!(source.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn negative_results_are_cached_for_the_ttl() {
        let (pool, _dir) = pool().await;
        let source = FakeSource::none();
        let store =
            PluginVersionStore::new(source.clone(), SqlitePluginVersionCache::new(pool), 3600);

        let first = store.latest_versions(&[redis()]).await;
        assert_eq!(first.get("dokku/dokku-redis"), Some(&None));
        let second = store.latest_versions(&[redis()]).await;
        assert_eq!(second, first);
        assert_eq!(source.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn serves_stale_versions_when_refresh_fails() {
        let (pool, _dir) = pool().await;
        let cache = SqlitePluginVersionCache::new(pool.clone());
        cache
            .put(
                "dokku/dokku-redis",
                Some("1.42.1"),
                Some("https://github.com/dokku/dokku-redis/releases/tag/1.42.1"),
                1,
            )
            .await
            .expect("prime");
        let store = PluginVersionStore::new(
            FakeSource::err(PluginVersionError::Status(503)),
            cache,
            3600,
        );

        let results = store.latest_versions(&[redis()]).await;
        assert_eq!(
            results
                .get("dokku/dokku-redis")
                .expect("key")
                .as_ref()
                .map(|l| l.version.as_str()),
            Some("1.42.1")
        );
    }

    #[tokio::test]
    async fn backs_off_after_a_failure_without_a_cache() {
        let (pool, _dir) = pool().await;
        let source = FakeSource::err(PluginVersionError::Status(503));
        let store =
            PluginVersionStore::new(source.clone(), SqlitePluginVersionCache::new(pool), 3600);

        let first = store.latest_versions(&[redis()]).await;
        assert_eq!(first.get("dokku/dokku-redis"), Some(&None));
        // Inside the negative-cache window the fetch is skipped.
        let second = store.latest_versions(&[redis()]).await;
        assert_eq!(second, first);
        assert_eq!(source.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retries_after_the_negative_cache_window() {
        let (pool, _dir) = pool().await;
        let cache = SqlitePluginVersionCache::new(pool.clone());
        let expired = time::OffsetDateTime::now_utc().unix_timestamp() - FAILURE_BACKOFF_SECS - 1;
        cache
            .mark_failure("dokku/dokku-redis", expired)
            .await
            .expect("mark");
        let source = FakeSource::ok("2.7.0");
        let store = PluginVersionStore::new(source.clone(), cache, 3600);

        let results = store.latest_versions(&[redis()]).await;
        assert_eq!(
            results
                .get("dokku/dokku-redis")
                .expect("key")
                .as_ref()
                .map(|l| l.version.as_str()),
            Some("2.7.0")
        );
        assert_eq!(source.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn ttl_zero_disables_fetching() {
        let (pool, _dir) = pool().await;
        let source = FakeSource::ok("2.7.0");
        let store = PluginVersionStore::new(source.clone(), SqlitePluginVersionCache::new(pool), 0);
        assert!(!store.enabled());

        let results = store.latest_versions(&[redis()]).await;
        assert_eq!(results.get("dokku/dokku-redis"), Some(&None));
        assert_eq!(source.calls.load(Ordering::SeqCst), 0);
    }
}
