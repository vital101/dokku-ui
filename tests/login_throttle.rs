mod common;

use std::collections::HashMap;
use std::fmt::Debug;
use std::net::SocketAddr;

use actix_web::body::MessageBody;
use actix_web::cookie::Cookie;
use actix_web::dev::{Service, ServiceResponse};
use actix_web::http::StatusCode;
use actix_web::test;

use common::{
    extract_csrf, form_request, get_body, response_cookie, seed_user, session_cookie, test_state,
    test_state_pair, test_state_with_settings_and_shared_client,
};

use dokku_ui::dokku::{DokkuOutput, MockClient};
use dokku_ui::domain::command::DokkuCommand;
use dokku_ui::settings::Settings;
use dokku_ui::web::{AppState, build_app};

async fn state_with_settings(vars: &[(&str, &str)]) -> (AppState, tempfile::TempDir) {
    let map: HashMap<String, String> = vars
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    let settings = Settings::from_map(&map).expect("settings");
    let client = MockClient::new().stub(
        DokkuCommand::AppsList,
        Ok(DokkuOutput::ok("=====> My Apps")),
    );
    let (state, _client, dir) = test_state_with_settings_and_shared_client(client, settings).await;
    (state, dir)
}

async fn login_session<S, B, E>(app: &S) -> (Cookie<'static>, String)
where
    S: Service<actix_http::Request, Response = ServiceResponse<B>, Error = E>,
    B: MessageBody,
    E: Debug,
{
    let resp = test::call_service(app, test::TestRequest::get().uri("/login").to_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie = response_cookie(&resp).expect("login session cookie");
    let body = get_body(resp).await;
    let csrf = extract_csrf(&body);
    (cookie, csrf)
}

async fn login_post<S, B, E>(
    app: &S,
    cookie: &Cookie<'static>,
    csrf: &str,
    email: &str,
    password: &str,
    peer: &str,
    forwarded_for: Option<&str>,
) -> (StatusCode, Option<i64>, String)
where
    S: Service<actix_http::Request, Response = ServiceResponse<B>, Error = E>,
    B: MessageBody,
    E: Debug,
{
    let peer_addr: SocketAddr = peer
        .parse()
        .or_else(|_| format!("{peer}:4444").parse())
        .expect("peer");
    let mut req = form_request(
        "/login",
        format!(
            "csrf_token={csrf}&email={}&password={password}",
            email.replace('@', "%40")
        ),
    )
    .cookie(cookie.clone())
    .peer_addr(peer_addr);
    if let Some(header) = forwarded_for {
        req = req.insert_header(("x-forwarded-for", header));
    }
    let resp = test::call_service(app, req.to_request()).await;
    let status = resp.status();
    let retry = resp
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok());
    let body = get_body(resp).await;
    (status, retry, body)
}

#[tokio::test]
async fn account_throttle_blocks_after_five_failures_with_429_and_retry_after() {
    let (state, _dir) = test_state().await;
    seed_user(&state, "admin@example.com", "correct-horse-battery").await;
    let app = test::init_service(build_app(state)).await;
    let (cookie, csrf) = login_session(&app).await;

    for index in 1..=5 {
        let peer = format!("203.0.113.{index}");
        let (status, retry, body) = login_post(
            &app,
            &cookie,
            &csrf,
            "admin@example.com",
            "wrong-password-123",
            &peer,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "attempt {index}: {body}");
        assert!(retry.is_none());
    }

    let (status, retry, body) = login_post(
        &app,
        &cookie,
        &csrf,
        "admin@example.com",
        "correct-horse-battery",
        "203.0.113.50",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let retry = retry.expect("Retry-After header");
    assert!((1..=30).contains(&retry), "retry after {retry}");
    assert!(body.contains("Too many failed login attempts"), "{body}");

    // Unknown emails are throttled identically, so the 429 cannot be used to
    // enumerate accounts.
    for index in 1..=5 {
        let peer = format!("198.51.100.{index}");
        let (status, retry, body) = login_post(
            &app,
            &cookie,
            &csrf,
            "nobody@example.com",
            "wrong-password-123",
            &peer,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "attempt {index}: {body}");
        assert!(retry.is_none());
    }
    let (status, retry, body) = login_post(
        &app,
        &cookie,
        &csrf,
        "nobody@example.com",
        "correct-horse-battery",
        "198.51.100.50",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(retry.expect("Retry-After header") > 0);
    assert!(body.contains("Too many failed login attempts"), "{body}");
}

#[tokio::test]
async fn ip_throttle_blocks_after_ten_failures_across_emails() {
    let (state, _dir) = test_state().await;
    seed_user(&state, "admin@example.com", "correct-horse-battery").await;
    let app = test::init_service(build_app(state)).await;
    let (cookie, csrf) = login_session(&app).await;

    for index in 1..=10 {
        let email = format!("probe{index}@example.com");
        let (status, _, body) = login_post(
            &app,
            &cookie,
            &csrf,
            &email,
            "wrong-password-123",
            "203.0.113.9",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "attempt {index}: {body}");
    }

    let (status, retry, body) = login_post(
        &app,
        &cookie,
        &csrf,
        "fresh@example.com",
        "wrong-password-123",
        "203.0.113.9",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(retry.expect("Retry-After header") > 0);
    assert!(body.contains("Too many failed login attempts"), "{body}");

    let (status, _, body) = login_post(
        &app,
        &cookie,
        &csrf,
        "fresh@example.com",
        "wrong-password-123",
        "203.0.113.10",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "another IP is unaffected: {body}");
}

#[tokio::test]
async fn successful_login_resets_the_account_bucket() {
    let (state, _dir) = test_state().await;
    seed_user(&state, "admin@example.com", "correct-horse-battery").await;
    let app = test::init_service(build_app(state)).await;
    let (cookie, csrf) = login_session(&app).await;

    for index in 1..=4 {
        let peer = format!("203.0.113.{index}");
        let (status, _, body) = login_post(
            &app,
            &cookie,
            &csrf,
            "admin@example.com",
            "wrong-password-123",
            &peer,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "attempt {index}: {body}");
    }

    let req = form_request(
        "/login",
        format!("csrf_token={csrf}&email=admin%40example.com&password=correct-horse-battery"),
    )
    .cookie(cookie)
    .peer_addr("203.0.113.20:4444".parse().expect("peer"));
    let resp = test::call_service(&app, req.to_request()).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);

    let (cookie, csrf) = login_session(&app).await;
    for index in 21..=25 {
        let peer = format!("203.0.113.{index}");
        let (status, _, body) = login_post(
            &app,
            &cookie,
            &csrf,
            "admin@example.com",
            "wrong-password-123",
            &peer,
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "fresh window after success, attempt {index}: {body}"
        );
    }
    let (status, _, _) = login_post(
        &app,
        &cookie,
        &csrf,
        "admin@example.com",
        "wrong-password-123",
        "203.0.113.26",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn trusted_proxy_uses_forwarded_for_as_the_client_ip_key() {
    let (state, _dir) = state_with_settings(&[("TRUSTED_CLIENT_IP_CIDRS", "10.0.0.0/8")]).await;
    seed_user(&state, "admin@example.com", "correct-horse-battery").await;
    let app = test::init_service(build_app(state)).await;
    let (cookie, csrf) = login_session(&app).await;

    for index in 1..=10 {
        let email = format!("probe{index}@example.com");
        let (status, _, body) = login_post(
            &app,
            &cookie,
            &csrf,
            &email,
            "wrong-password-123",
            "10.0.0.5:4321",
            Some("203.0.113.77"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "attempt {index}: {body}");
    }
    let (status, retry, _) = login_post(
        &app,
        &cookie,
        &csrf,
        "fresh@example.com",
        "wrong-password-123",
        "10.0.0.5:4321",
        Some("203.0.113.77"),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(retry.expect("Retry-After header") > 0);

    let (status, _, body) = login_post(
        &app,
        &cookie,
        &csrf,
        "fresh@example.com",
        "wrong-password-123",
        "10.0.0.5:4321",
        Some("203.0.113.78"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a different forwarded client IP is a separate bucket: {body}"
    );
}

#[tokio::test]
async fn horizontal_containers_share_throttle_state() {
    let pair = test_state_pair(MockClient::new(), MockClient::new()).await;
    seed_user(&pair.a, "admin@example.com", "correct-horse-battery").await;
    let app_a = test::init_service(build_app(pair.a.clone())).await;
    let app_b = test::init_service(build_app(pair.b.clone())).await;
    let (cookie, csrf) = login_session(&app_a).await;

    for index in 1..=3 {
        let peer = format!("203.0.113.{index}");
        let (status, _, body) = login_post(
            &app_a,
            &cookie,
            &csrf,
            "admin@example.com",
            "wrong-password-123",
            &peer,
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "container A attempt {index}: {body}"
        );
    }
    for index in 4..=5 {
        let peer = format!("203.0.113.{index}");
        let (status, _, body) = login_post(
            &app_b,
            &cookie,
            &csrf,
            "admin@example.com",
            "wrong-password-123",
            &peer,
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "container B attempt {index}: {body}"
        );
    }

    let (status, retry, body) = login_post(
        &app_a,
        &cookie,
        &csrf,
        "admin@example.com",
        "wrong-password-123",
        "203.0.113.50",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "both containers share the same account bucket: {body}"
    );
    assert!(retry.expect("Retry-After header") > 0);

    // A healthy login still works on the second container for another account.
    seed_user(&pair.b, "other@example.com", "correct-horse-battery").await;
    let (cookie, csrf) = login_session(&app_b).await;
    let resp = test::call_service(
        &app_b,
        form_request(
            "/login",
            format!("csrf_token={csrf}&email=other%40example.com&password=correct-horse-battery"),
        )
        .cookie(cookie)
        .peer_addr("203.0.113.60:4444".parse().expect("peer"))
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let _ = session_cookie(&resp);
}
