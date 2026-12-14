#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;

use actix_web::body::MessageBody;
use actix_web::cookie::Cookie;
use actix_web::dev::{Service, ServiceResponse};
use actix_web::http::StatusCode;
use actix_web::http::header::{CONTENT_TYPE, LOCATION};
use actix_web::test;

use dokku_ui::auth::password::hash_password;
use dokku_ui::auth::rbac::Role;
use dokku_ui::dokku::{CapabilitiesStore, DokkuClient, FakeResolver, MockClient, SnapshotStore};
use dokku_ui::domain::{LatestPluginVersion, Password, PluginRepo};
use dokku_ui::images::{ImageTagError, ImageTagSource, ImageTagStore};
use dokku_ui::plugin_versions::{PluginVersionError, PluginVersionSource, PluginVersionStore};
use dokku_ui::settings::Settings;
use dokku_ui::storage;
use dokku_ui::storage::deploy_sources::SqliteDeploySources;
use dokku_ui::storage::image_tags::SqliteImageTagCache;
use dokku_ui::storage::jobs::SqliteJobsRepo;
use dokku_ui::storage::plugin_versions::{SqlitePluginSources, SqlitePluginVersionCache};
use dokku_ui::storage::runs::SqliteRunsRepo;
use dokku_ui::storage::service_image_config::SqliteServiceImageConfig;
use dokku_ui::storage::users::{SqliteUsersRepo, UsersRepo};
use dokku_ui::storage::webhooks::SqliteWebhooksRepo;
use dokku_ui::web::AppState;

/// A fixed tag list for tests that exercise the upgrade selector.
pub struct StaticImageTags(pub Vec<String>);

#[async_trait::async_trait]
impl ImageTagSource for StaticImageTags {
    async fn fetch(&self, _repo: &str) -> Result<Vec<String>, ImageTagError> {
        Ok(self.0.clone())
    }
}

/// A source that always fails, for the lazy selector's fallback path.
pub struct FailingImageTags(pub ImageTagError);

#[async_trait::async_trait]
impl ImageTagSource for FailingImageTags {
    async fn fetch(&self, _repo: &str) -> Result<Vec<String>, ImageTagError> {
        Err(self.0.clone())
    }
}

fn disabled_image_tags(pool: &sqlx::SqlitePool) -> Arc<ImageTagStore> {
    Arc::new(ImageTagStore::disabled(SqliteImageTagCache::new(
        pool.clone(),
    )))
}

fn disabled_plugin_versions(pool: &sqlx::SqlitePool) -> Arc<PluginVersionStore> {
    Arc::new(PluginVersionStore::disabled(SqlitePluginVersionCache::new(
        pool.clone(),
    )))
}

/// A source returning canned latest versions keyed by lowercase `owner/repo`;
/// repos absent from the map resolve to a definitive "unknown".
pub struct StaticPluginVersions(pub HashMap<String, LatestPluginVersion>);

#[async_trait::async_trait]
impl PluginVersionSource for StaticPluginVersions {
    async fn fetch(
        &self,
        repo: &PluginRepo,
    ) -> Result<Option<LatestPluginVersion>, PluginVersionError> {
        Ok(self.0.get(&repo.key()).cloned())
    }
}

/// Replaces a test state's plugin-version store with one returning
/// `versions` (keyed by lowercase `owner/repo`).
pub fn set_plugin_versions(state: &mut AppState, versions: HashMap<String, LatestPluginVersion>) {
    state.plugin_versions = Arc::new(PluginVersionStore::new(
        Arc::new(StaticPluginVersions(versions)),
        SqlitePluginVersionCache::new(state.db.clone()),
        3600,
    ));
}

/// Convenience constructor for a canned latest version in tests.
pub fn latest_version(version: &str, changelog_url: &str) -> LatestPluginVersion {
    LatestPluginVersion {
        version: version.to_owned(),
        changelog_url: changelog_url.to_owned(),
    }
}

/// Replaces a test state's image-tag store with one returning `tags`.
pub fn set_image_tags(state: &mut AppState, tags: Vec<String>) {
    state.image_tags = Arc::new(ImageTagStore::new(
        Arc::new(StaticImageTags(tags)),
        SqliteImageTagCache::new(state.db.clone()),
        3600,
    ));
}

/// Replaces a test state's image-tag store with one that always fails.
pub fn set_image_tags_failing(state: &mut AppState) {
    state.image_tags = Arc::new(ImageTagStore::new(
        Arc::new(FailingImageTags(ImageTagError::Status(503))),
        SqliteImageTagCache::new(state.db.clone()),
        3600,
    ));
}

pub const SESSION_COOKIE: &str = "dokku-ui-session";

pub async fn test_state() -> (AppState, tempfile::TempDir) {
    let client = MockClient::new().stub(
        dokku_ui::domain::command::DokkuCommand::AppsList,
        Ok(dokku_ui::dokku::DokkuOutput::ok("=====> My Apps")),
    );
    test_state_with_client(client).await
}

pub async fn test_state_with_client(client: MockClient) -> (AppState, tempfile::TempDir) {
    let (state, _client, dir) = test_state_with_shared_client(client).await;
    (state, dir)
}

pub async fn test_state_with_shared_client(
    client: MockClient,
) -> (AppState, Arc<MockClient>, tempfile::TempDir) {
    let settings = Settings::from_map(&HashMap::new()).expect("default settings");
    test_state_with_settings_and_shared_client(client, settings).await
}

/// Same as [`test_state_with_shared_client`] but with explicit settings, for
/// tests that exercise timing knobs (e.g. the post-deploy health check).
pub async fn test_state_with_settings_and_shared_client(
    client: MockClient,
    settings: Settings,
) -> (AppState, Arc<MockClient>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let database_url = format!("sqlite://{}/test.db", dir.path().display());
    let pool = storage::connect(&database_url).await.expect("connect db");
    let client_arc = Arc::new(client);
    let dokku: Arc<dyn DokkuClient> = client_arc.clone();
    let snapshot = Arc::new(SnapshotStore::with_resolver(
        dokku.clone(),
        Arc::new(FakeResolver::none()),
        pool.clone(),
    ));
    (
        AppState {
            action_runs: Arc::new(SqliteRunsRepo::new(pool.clone())),
            jobs: Arc::new(SqliteJobsRepo::new(pool.clone())),
            webhooks: Arc::new(SqliteWebhooksRepo::new(pool.clone())),
            deploy_sources: Arc::new(SqliteDeploySources::new(pool.clone())),
            capabilities: Arc::new(CapabilitiesStore::new(dokku.clone(), pool.clone())),
            image_tags: disabled_image_tags(&pool),
            plugin_versions: disabled_plugin_versions(&pool),
            plugin_sources: Arc::new(SqlitePluginSources::new(pool.clone())),
            service_image_config: Arc::new(SqliteServiceImageConfig::new(pool.clone())),
            db: pool,
            settings,
            dokku,
            snapshot,
        },
        client_arc,
        dir,
    )
}

/// Two fully independent `AppState`s sharing one SQLite database file and
/// separate `MockClient`s — the same topology as two dokku containers behind
/// the proxy. Used to prove horizontal-scalability invariants.
pub struct TestStatePair {
    pub a: AppState,
    pub b: AppState,
    pub client_a: Arc<MockClient>,
    pub client_b: Arc<MockClient>,
    pub _dir: tempfile::TempDir,
}

pub async fn test_state_pair(client_a: MockClient, client_b: MockClient) -> TestStatePair {
    let client_a = Arc::new(client_a);
    let client_b = Arc::new(client_b);
    let (a, b, dir) = states_over_shared_db(client_a.clone(), client_b.clone()).await;
    TestStatePair {
        a,
        b,
        client_a,
        client_b,
        _dir: dir,
    }
}

/// Two fully independent `AppState`s sharing one SQLite database file, built
/// from arbitrary `DokkuClient`s (mock or wrapper). Same topology as two dokku
/// containers behind the proxy.
pub async fn states_over_shared_db(
    client_a: Arc<dyn DokkuClient>,
    client_b: Arc<dyn DokkuClient>,
) -> (AppState, AppState, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let database_url = format!("sqlite://{}/pair.db", dir.path().display());
    let pool = storage::connect(&database_url).await.expect("connect db");
    let settings = Settings::from_map(&HashMap::new()).expect("default settings");

    let make_state = |client: Arc<dyn DokkuClient>| {
        let snapshot = Arc::new(SnapshotStore::with_resolver(
            client.clone(),
            Arc::new(FakeResolver::none()),
            pool.clone(),
        ));
        AppState {
            action_runs: Arc::new(SqliteRunsRepo::new(pool.clone())),
            jobs: Arc::new(SqliteJobsRepo::new(pool.clone())),
            webhooks: Arc::new(SqliteWebhooksRepo::new(pool.clone())),
            deploy_sources: Arc::new(SqliteDeploySources::new(pool.clone())),
            capabilities: Arc::new(CapabilitiesStore::new(client.clone(), pool.clone())),
            image_tags: disabled_image_tags(&pool),
            plugin_versions: disabled_plugin_versions(&pool),
            plugin_sources: Arc::new(SqlitePluginSources::new(pool.clone())),
            service_image_config: Arc::new(SqliteServiceImageConfig::new(pool.clone())),
            db: pool.clone(),
            settings: settings.clone(),
            dokku: client,
            snapshot,
        }
    };

    (make_state(client_a), make_state(client_b), dir)
}

/// Extracts the `data-run-url` value from a run fragment response body.
pub fn run_url(html: &str) -> String {
    let marker = r#"data-run-url=""#;
    let start = html.find(marker).expect("run url in fragment") + marker.len();
    let rest = &html[start..];
    let end = rest.find('"').expect("closing quote");
    rest[..end].to_owned()
}

pub async fn seed_user(state: &AppState, email: &str, password: &str) {
    seed_user_with_role(state, email, password, Role::Admin).await;
}

pub async fn seed_user_with_role(state: &AppState, email: &str, password: &str, role: Role) {
    let repo = SqliteUsersRepo::new(state.db.clone());
    let hash = hash_password(&Password::new(password).expect("valid password")).expect("hash");
    repo.insert(email, &hash, role).await.expect("insert user");
}

pub fn extract_csrf(html: &str) -> String {
    let marker = r#"name="csrf_token" value=""#;
    let start = html.find(marker).expect("csrf field in form") + marker.len();
    let rest = &html[start..];
    let end = rest.find('"').expect("closing quote");
    rest[..end].to_owned()
}

pub fn response_cookie<B>(resp: &ServiceResponse<B>) -> Option<Cookie<'static>> {
    resp.response()
        .cookies()
        .find(|cookie| cookie.name() == SESSION_COOKIE)
        .map(|cookie| Cookie::build(cookie.name().to_owned(), cookie.value().to_owned()).finish())
}

pub fn session_cookie<B>(resp: &ServiceResponse<B>) -> Cookie<'static> {
    response_cookie(resp).expect("session cookie set")
}

pub fn location<B>(resp: &ServiceResponse<B>) -> String {
    resp.response()
        .headers()
        .get(LOCATION)
        .expect("location header")
        .to_str()
        .expect("utf-8 location")
        .to_owned()
}

pub fn form_request(path: &str, body: String) -> actix_web::test::TestRequest {
    test::TestRequest::post()
        .uri(path)
        .insert_header((CONTENT_TYPE, "application/x-www-form-urlencoded"))
        .set_payload(body)
}

pub async fn get_body<B>(resp: ServiceResponse<B>) -> String
where
    B: MessageBody,
{
    String::from_utf8(test::read_body(resp).await.to_vec()).expect("utf-8 body")
}

pub async fn complete_setup<S, B, E>(app: &S) -> Cookie<'static>
where
    S: Service<actix_http::Request, Response = ServiceResponse<B>, Error = E>,
    B: MessageBody,
    E: std::fmt::Debug,
{
    let resp = test::call_service(app, test::TestRequest::get().uri("/setup").to_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie = response_cookie(&resp).expect("setup session cookie");
    let body = get_body(resp).await;
    let csrf = extract_csrf(&body);

    let resp = test::call_service(
        app,
        form_request(
            "/setup",
            format!(
                "csrf_token={csrf}&email=admin%40example.com&password=correct-horse-battery&confirm=correct-horse-battery"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/");
    response_cookie(&resp).unwrap_or(cookie)
}

pub async fn login<S, B, E>(app: &S, email: &str, password: &str) -> Cookie<'static>
where
    S: Service<actix_http::Request, Response = ServiceResponse<B>, Error = E>,
    B: MessageBody,
    E: std::fmt::Debug,
{
    let resp = test::call_service(app, test::TestRequest::get().uri("/login").to_request()).await;
    let cookie = response_cookie(&resp).expect("login session cookie");
    let body = get_body(resp).await;
    let csrf = extract_csrf(&body);

    let resp = test::call_service(
        app,
        form_request(
            "/login",
            format!(
                "csrf_token={csrf}&email={}&password={}",
                urlencode(email),
                urlencode(password)
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/");
    session_cookie(&resp)
}

fn urlencode(input: &str) -> String {
    input
        .bytes()
        .flat_map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                vec![byte as char]
            }
            other => format!("%{other:02X}").chars().collect(),
        })
        .collect()
}
