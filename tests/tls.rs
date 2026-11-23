mod common;

use std::sync::Arc;

use actix_web::http::StatusCode;
use actix_web::test;

use common::{
    complete_setup, extract_csrf, form_request, get_body, location, run_url,
    test_state_with_shared_client,
};

use dokku_ui::auth::password::hash_password;
use dokku_ui::auth::rbac::Role;
use dokku_ui::dokku::{DokkuOutput, MockClient};
use dokku_ui::domain::command::DokkuCommand;
use dokku_ui::domain::{AppName, Password};
use dokku_ui::storage::users::{SqliteUsersRepo, UsersRepo};
use dokku_ui::web::{AppState, build_app};

const LETSENCRYPT_LIST: &str = include_str!("fixtures/letsencrypt_list.txt");
const LETSENCRYPT_ACTIVE_TRUE: &str = include_str!("fixtures/letsencrypt_active_true.txt");
const CERTS_REPORT_APP: &str = include_str!("fixtures/certs_report_app.txt");
const PLUGIN_LIST: &str = include_str!("fixtures/plugin_list.txt");

fn app_name(name: &str) -> AppName {
    AppName::try_from(name).expect("valid app name")
}

fn seeded_app_client() -> MockClient {
    MockClient::new()
        .stub(
            DokkuCommand::AppsList,
            Ok(DokkuOutput::ok("=====> My Apps\nalpha")),
        )
        .stub(
            DokkuCommand::AppsReport {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok(
                r#"{"app-created-at": "1791023796", "app-locked": "false"}"#,
            )),
        )
        .stub(
            DokkuCommand::PsReport {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok(
                r#"{"deployed": "true", "running": "true", "processes": "1"}"#,
            )),
        )
        .stub(
            DokkuCommand::CertsReport {
                app: Some(app_name("alpha")),
            },
            Ok(DokkuOutput::ok(CERTS_REPORT_APP)),
        )
        .stub(
            DokkuCommand::LetsencryptActive {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok(LETSENCRYPT_ACTIVE_TRUE)),
        )
        .stub(
            DokkuCommand::LetsencryptList,
            Ok(DokkuOutput::ok(LETSENCRYPT_LIST)),
        )
}

fn with_capabilities(client: MockClient) -> MockClient {
    client
        .stub(
            DokkuCommand::DokkuVersion,
            Ok(DokkuOutput::ok("dokku version 0.38.4\n")),
        )
        .stub(DokkuCommand::PluginList, Ok(DokkuOutput::ok(PLUGIN_LIST)))
}

async fn harness(client: MockClient) -> (AppState, Arc<MockClient>, tempfile::TempDir) {
    test_state_with_shared_client(client).await
}

fn hx_form_request(path: &str, body: String) -> actix_web::test::TestRequest {
    form_request(path, body).insert_header(("HX-Request", "true"))
}

async fn sse_events<B, E>(
    app: &impl actix_web::dev::Service<
        actix_http::Request,
        Response = actix_web::dev::ServiceResponse<B>,
        Error = E,
    >,
    uri: &str,
    cookie: &actix_web::cookie::Cookie<'static>,
) -> (StatusCode, String)
where
    B: actix_web::body::MessageBody,
    E: std::fmt::Debug,
{
    let resp = test::call_service(
        app,
        test::TestRequest::get()
            .uri(uri)
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let status = resp.status();
    (status, get_body(resp).await)
}

async fn shell_csrf<B, E>(
    app: &impl actix_web::dev::Service<
        actix_http::Request,
        Response = actix_web::dev::ServiceResponse<B>,
        Error = E,
    >,
    cookie: &actix_web::cookie::Cookie<'static>,
) -> String
where
    B: actix_web::body::MessageBody,
    E: std::fmt::Debug,
{
    let resp = test::call_service(
        app,
        test::TestRequest::get()
            .uri("/apps/alpha/tls")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    extract_csrf(&get_body(resp).await)
}

#[tokio::test]
async fn tls_routes_require_login() {
    let (state, _client, _dir) = test_state_with_shared_client(seeded_app_client()).await;
    common::seed_user(&state, "admin@example.com", "correct-horse-battery").await;
    let app = test::init_service(build_app(state)).await;

    for path in ["/apps/alpha/tls", "/apps/alpha/partials/tls"] {
        let resp = test::call_service(&app, test::TestRequest::get().uri(path).to_request()).await;
        assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT, "{path}");
        assert_eq!(location(&resp), "/login", "{path}");
    }
}

#[tokio::test]
async fn tls_partial_renders_letsencrypt_and_cert_status() {
    let client = with_capabilities(seeded_app_client()).stub(
        DokkuCommand::LetsencryptList,
        Ok(DokkuOutput::ok(
            "-----> App name           Certificate Expiry        Time before expiry        Time before renewal      \n\
             alpha                    2027-01-01 11:30:37       87d, 1h, 8m, 10s           57d, 1h, 8m, 10s         \n",
        )),
    );
    let (state, _client, _dir) = harness(client).await;
    state
        .capabilities
        .ensure_loaded()
        .await
        .expect("capabilities");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/tls")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("Active"), "status badge: {body}");
    assert!(body.contains("2027-01-01 11:30:37"), "expiry row: {body}");
    assert!(body.contains("Renews in"), "{body}");
    assert!(
        body.contains(r#"hx-get="/apps/alpha/tls/partials/confirm/disable""#),
        "active app offers disable via confirm modal: {body}"
    );
    assert!(
        body.contains(r#"hx-get="/apps/alpha/tls/partials/confirm/revoke""#),
        "revoke goes through a confirm modal: {body}"
    );
    assert!(
        body.contains(r#"hx-get="/apps/alpha/tls/partials/confirm/cleanup""#),
        "cleanup goes through a confirm modal: {body}"
    );
    assert!(
        body.contains(r#"data-tooltip="Turn off Let's Encrypt"#),
        "disable explains itself on hover: {body}"
    );
    assert!(
        body.contains(r#"data-tooltip="Delete stale certificate copies"#),
        "cleanup explains itself on hover: {body}"
    );
    assert!(
        body.contains(r#"hx-post="/apps/alpha/tls/cron-job/add""#),
        "server-wide cron card offers add when not installed: {body}"
    );
    assert!(
        body.contains("Not installed"),
        "autorenew state comes from the probe (mock default is false): {body}"
    );
    assert!(
        !body.contains(r#"confirm/cron-remove"#),
        "remove is hidden while the cron job is not installed: {body}"
    );
    assert!(
        body.contains("dokku.re-cycledair.com"),
        "certificate hostnames: {body}"
    );
    assert!(body.contains("Let's Encrypt"), "issuer shown: {body}");
}

#[tokio::test]
async fn tls_partial_shows_installed_autorenew_state() {
    let client = with_capabilities(seeded_app_client()).stub(
        DokkuCommand::LetsencryptAutorenew {
            app: app_name("alpha"),
        },
        Ok(DokkuOutput::ok("true\n")),
    );
    let (state, client, _dir) = harness(client).await;
    state
        .capabilities
        .ensure_loaded()
        .await
        .expect("capabilities");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/tls")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("Installed"), "installed badge: {body}");
    assert!(body.contains("@daily"), "schedule shown: {body}");
    assert!(
        body.contains(r#"hx-get="/apps/alpha/tls/partials/confirm/cron-remove""#),
        "only the remove action is offered when installed: {body}"
    );
    assert!(
        !body.contains(r#"cron-job/add"#),
        "add is hidden when installed: {body}"
    );
    assert!(
        client
            .calls()
            .contains(&DokkuCommand::LetsencryptAutorenew {
                app: app_name("alpha"),
            }),
        "the probe ran against the host"
    );
}

#[tokio::test]
async fn tls_partial_marks_autorenew_unknown_when_probe_fails() {
    let client = with_capabilities(seeded_app_client()).stub(
        DokkuCommand::LetsencryptAutorenew {
            app: app_name("alpha"),
        },
        Err(dokku_ui::dokku::DokkuError::Timeout { secs: 30 }),
    );
    let (state, _client, _dir) = harness(client).await;
    state
        .capabilities
        .ensure_loaded()
        .await
        .expect("capabilities");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/tls")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("State unknown"), "unknown badge: {body}");
    assert!(
        body.contains(r#"hx-post="/apps/alpha/tls/cron-job/add""#)
            && body.contains(r#"partials/confirm/cron-remove"#),
        "both actions offered when the state is unknown: {body}"
    );
}

#[tokio::test]
async fn tls_confirm_screens_render_and_gate() {
    let client = with_capabilities(seeded_app_client());
    let (state, _client, _dir) = harness(client).await;
    state
        .capabilities
        .ensure_loaded()
        .await
        .expect("capabilities");
    // Kept so the viewer can be seeded after `build_app` consumes the state
    // (setup is closed once any user exists, so it must run first).
    let db = state.db.clone();
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    // htmx: the modal partial targets #modal-content and posts to the action.
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/tls/partials/confirm/disable")
            .insert_header(("HX-Request", "true"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("data-modal"), "modal root: {body}");
    assert!(
        body.contains("Disable Let&#39;s Encrypt for alpha?")
            || body.contains("Disable Let's Encrypt for alpha?"),
        "title: {body}"
    );
    assert!(
        body.contains(r#"hx-post="/apps/alpha/tls/disable""#),
        "modal posts to the real endpoint: {body}"
    );
    assert!(body.contains("Yes, disable"), "confirm button: {body}");

    // no-JS: the full page renders a plain form to the same endpoint.
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/tls/confirm/revoke")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(
        body.contains(r#"action="/apps/alpha/tls/revoke""#),
        "page form posts to revoke: {body}"
    );
    assert!(body.contains("Yes, revoke"), "{body}");

    // unknown action: htmx gets an error fragment, no-JS gets a redirect.
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/tls/partials/confirm/bogus")
            .insert_header(("HX-Request", "true"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(get_body(resp).await.contains("Unknown action"));

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/tls/confirm/bogus")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/apps/alpha/tls");

    // viewers cannot open the confirm screens nor run the actions.
    let hash = hash_password(&Password::new("correct-horse-battery").expect("valid password"))
        .expect("hash");
    SqliteUsersRepo::new(db)
        .insert("viewer@example.com", &hash, Role::Viewer)
        .await
        .expect("insert viewer");
    let viewer = common::login(&app, "viewer@example.com", "correct-horse-battery").await;
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/tls/partials/confirm/disable")
            .insert_header(("HX-Request", "true"))
            .cookie(viewer.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        get_body(resp).await.contains("does not allow"),
        "viewer is rejected at the confirm screen"
    );

    let csrf = shell_csrf(&app, &cookie).await;
    // htmx requests get a 200 error fragment (htmx never swaps 4xx/5xx)…
    let resp = test::call_service(
        &app,
        hx_form_request("/apps/alpha/tls/disable", format!("csrf_token={csrf}"))
            .cookie(viewer.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        get_body(resp).await.contains("do not have permission"),
        "htmx denial is a 200 fragment"
    );
    // …while a plain POST gets the authoritative 403.
    let resp = test::call_service(
        &app,
        form_request("/apps/alpha/tls/disable", format!("csrf_token={csrf}"))
            .cookie(viewer)
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "the middleware 403 remains authoritative"
    );
}

#[tokio::test]
async fn tls_partial_explains_a_missing_plugin() {
    let client = seeded_app_client().stub(
        DokkuCommand::PluginList,
        Ok(DokkuOutput::ok(
            "  git 0.38.4 enabled dokku core git plugin\n",
        )),
    );
    let client = client.stub(
        DokkuCommand::DokkuVersion,
        Ok(DokkuOutput::ok("dokku version 0.38.4\n")),
    );
    let (state, client, _dir) = harness(client).await;
    state
        .capabilities
        .ensure_loaded()
        .await
        .expect("capabilities");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/tls")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("requires the `letsencrypt` plugin"), "{body}");
    assert!(
        !body.contains(r#"hx-post="/apps/alpha/tls/enable""#),
        "no enable form when the plugin is missing: {body}"
    );
    assert!(
        client.calls().iter().all(|call| !matches!(
            call,
            DokkuCommand::LetsencryptActive { .. } | DokkuCommand::LetsencryptAutorenew { .. }
        )),
        "LE commands are not run when the plugin is missing"
    );
    assert!(
        body.contains("dokku.re-cycledair.com"),
        "core certificate status still renders: {body}"
    );
}

#[tokio::test]
async fn hx_letsencrypt_actions_stream_with_audit() {
    let client = with_capabilities(seeded_app_client())
        .stub(
            DokkuCommand::LetsencryptEnable {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok("-----> Enabling letsencrypt\n")),
        )
        .stub(
            DokkuCommand::LetsencryptDisable {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok("")),
        )
        .stub(
            DokkuCommand::LetsencryptRevoke {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok("")),
        )
        .stub(
            DokkuCommand::LetsencryptCleanup {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok("")),
        );
    let (state, _client, _dir) = harness(client).await;
    state
        .capabilities
        .ensure_loaded()
        .await
        .expect("capabilities");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    for path in [
        "/apps/alpha/tls/enable",
        "/apps/alpha/tls/disable",
        "/apps/alpha/tls/revoke",
        "/apps/alpha/tls/cleanup",
    ] {
        let resp = test::call_service(
            &app,
            hx_form_request(path, format!("csrf_token={csrf}"))
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let html = get_body(resp).await;
        assert!(
            html.contains(r#"data-refresh="/apps/alpha/partials/tls""#),
            "{path}: {html}"
        );
        let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
        assert!(events.contains(r#""ok":true"#), "{path}: {events}");
    }
}

#[tokio::test]
async fn hx_letsencrypt_set_streams_and_rejects_bad_input() {
    let client = with_capabilities(seeded_app_client())
        .stub(
            DokkuCommand::LetsencryptSet {
                app: app_name("alpha"),
                property: "email".into(),
                value: Some("ops@example.com".into()),
            },
            Ok(DokkuOutput::ok("")),
        )
        .stub(
            DokkuCommand::LetsencryptSet {
                app: app_name("alpha"),
                property: "staging".into(),
                value: Some("true".into()),
            },
            Ok(DokkuOutput::ok("")),
        );
    let (state, client, _dir) = harness(client).await;
    state
        .capabilities
        .ensure_loaded()
        .await
        .expect("capabilities");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    for (body, expected) in [
        (
            format!("csrf_token={csrf}&email=not-an-email"),
            "valid email",
        ),
        (
            format!("csrf_token={csrf}&email=o%27brien%40example.com"),
            "valid email",
        ),
        (
            format!("csrf_token={csrf}&email=&staging="),
            "Provide an email",
        ),
        (
            format!("csrf_token={csrf}&email=&staging=yes"),
            "valid staging",
        ),
    ] {
        let resp = test::call_service(
            &app,
            hx_form_request("/apps/alpha/tls/set", body)
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let html = get_body(resp).await;
        assert!(html.contains(expected), "{expected}: {html}");
    }
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::LetsencryptSet { .. })),
        "invalid input never reaches dokku"
    );

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/tls/set",
            format!("csrf_token={csrf}&email=ops%40example.com&staging=true"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = get_body(resp).await;
    assert!(
        html.contains(r#"data-refresh="/apps/alpha/partials/tls""#),
        "{html}"
    );
    let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");
    assert!(
        client.calls().contains(&DokkuCommand::LetsencryptSet {
            app: app_name("alpha"),
            property: "email".into(),
            value: Some("ops@example.com".into()),
        }) && client.calls().contains(&DokkuCommand::LetsencryptSet {
            app: app_name("alpha"),
            property: "staging".into(),
            value: Some("true".into()),
        }),
        "both properties reach dokku"
    );
}

#[tokio::test]
async fn hx_letsencrypt_set_rejects_invalid_app_name() {
    let client = with_capabilities(seeded_app_client());
    let (state, client, _dir) = harness(client).await;
    state
        .capabilities
        .ensure_loaded()
        .await
        .expect("capabilities");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/Bad_App/tls/set",
            format!("csrf_token={csrf}&staging=true"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("Invalid app name"), "{body}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::LetsencryptSet { .. })),
        "an invalid app name never reaches dokku"
    );
}

#[tokio::test]
async fn hx_cron_job_add_and_remove_stream() {
    let client = with_capabilities(seeded_app_client())
        .stub(
            DokkuCommand::LetsencryptCronJob { add: true },
            Ok(DokkuOutput::ok("")),
        )
        .stub(
            DokkuCommand::LetsencryptCronJob { add: false },
            Ok(DokkuOutput::ok("")),
        );
    let (state, _client, _dir) = harness(client).await;
    state
        .capabilities
        .ensure_loaded()
        .await
        .expect("capabilities");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    for path in [
        "/apps/alpha/tls/cron-job/add",
        "/apps/alpha/tls/cron-job/remove",
    ] {
        let resp = test::call_service(
            &app,
            hx_form_request(path, format!("csrf_token={csrf}"))
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let html = get_body(resp).await;
        let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
        assert!(events.contains(r#""ok":true"#), "{path}: {events}");
    }
}

#[tokio::test]
async fn tls_actions_reject_when_plugin_missing() {
    let client = seeded_app_client()
        .stub(
            DokkuCommand::DokkuVersion,
            Ok(DokkuOutput::ok("dokku version 0.38.4\n")),
        )
        .stub(
            DokkuCommand::PluginList,
            Ok(DokkuOutput::ok(
                "  git 0.38.4 enabled dokku core git plugin\n",
            )),
        );
    let (state, _client, _dir) = harness(client).await;
    state
        .capabilities
        .ensure_loaded()
        .await
        .expect("capabilities");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request("/apps/alpha/tls/enable", format!("csrf_token={csrf}"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("not available on this host"), "{body}");

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/tls/set",
            format!("csrf_token={csrf}&staging=true"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("not available on this host"), "{body}");
}
