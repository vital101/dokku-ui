mod common;

use std::sync::Arc;

use actix_web::http::StatusCode;
use actix_web::test;

use common::{
    complete_setup, extract_csrf, form_request, get_body, location, response_cookie, run_url,
    test_state_with_shared_client,
};

use dokku_ui::dokku::{DokkuError, DokkuOutput, MockClient};
use dokku_ui::domain::command::DokkuCommand;
use dokku_ui::domain::metrics::{DataSizeSample, MetricSample};
use dokku_ui::domain::{ServiceCreateOptions, ServiceName, ServicePlugin};
use dokku_ui::storage::metrics::SqliteMetrics;
use dokku_ui::web::{AppState, build_app};

const REDIS_LIST: &str = include_str!("fixtures/redis_list.txt");
const REDIS_INFO: &str = include_str!("fixtures/redis_info.txt");
const SERVICE_LIST_EMPTY: &str = include_str!("fixtures/service_list_empty.txt");

fn redis() -> ServicePlugin {
    ServicePlugin::try_from("redis").expect("plugin")
}

fn candid() -> ServiceName {
    ServiceName::try_from("candid").expect("service name")
}

/// Polls the mock client until the executor task has run `command` (jobs
/// execute asynchronously now), failing after a short budget.
async fn wait_for_call(client: &Arc<MockClient>, command: &DokkuCommand) {
    for _ in 0..200 {
        if client.calls().contains(command) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("command never called: {command:?}");
}

fn service_list_stub() -> MockClient {
    MockClient::new().stub(
        DokkuCommand::ServiceList { plugin: redis() },
        Ok(DokkuOutput::ok(REDIS_LIST)),
    )
}

fn exit_error(code: i32, stderr: &str) -> DokkuError {
    DokkuError::Exit {
        code,
        stderr: stderr.to_owned(),
    }
}

fn hx_form_request(path: &str, body: String) -> actix_web::test::TestRequest {
    form_request(path, body).insert_header(("HX-Request", "true"))
}

async fn service_shell_csrf<B, E>(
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
    service_shell_csrf_for(app, cookie, "redis", "candid").await
}

async fn service_shell_csrf_for<B, E>(
    app: &impl actix_web::dev::Service<
        actix_http::Request,
        Response = actix_web::dev::ServiceResponse<B>,
        Error = E,
    >,
    cookie: &actix_web::cookie::Cookie<'static>,
    plugin: &str,
    service: &str,
) -> String
where
    B: actix_web::body::MessageBody,
    E: std::fmt::Debug,
{
    let resp = test::call_service(
        app,
        test::TestRequest::get()
            .uri(&format!("/services/{plugin}/{service}"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    extract_csrf(&get_body(resp).await)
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

#[tokio::test]
async fn service_list_shell_renders_panel_and_new_button() {
    let (state, _client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("<!doctype html>"), "full page");
    assert!(body.contains("Redis services"));
    assert!(body.contains(r#"hx-get="/services/redis/partials/list""#));
    assert!(body.contains(r#"href="/services/redis/new""#));
    assert!(
        body.contains(r#"hx-get="/partials/service-nav""#),
        "sidebar nav is capability-loaded"
    );
    assert!(body.contains(r#"href="/volumes""#), "sidebar nav");
}

#[tokio::test]
async fn service_list_partial_renders_rows_without_the_dsn() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceInfo {
            plugin: "redis".into(),
            service: "candid".into(),
            generation: dokku_ui::domain::ServicePluginGeneration::Bash,
        },
        Ok(DokkuOutput::ok(REDIS_INFO)),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/partials/list")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(
        !body.contains("<!doctype html>"),
        "fragment, not a full page"
    );
    assert!(body.contains(r#"href="/services/redis/candid""#));
    assert!(body.contains("running"));
    assert!(body.contains("redis:7.2.4"));
    assert!(!body.contains("redis://"), "dsn never rendered: {body}");
}

#[tokio::test]
async fn service_list_partial_degrades_info_failure_to_unknown() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceInfo {
            plugin: "redis".into(),
            service: "candid".into(),
            generation: dokku_ui::domain::ServicePluginGeneration::Bash,
        },
        Err(exit_error(1, "boom")),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/partials/list")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;

    assert!(body.contains("candid"));
    assert!(body.contains("unknown"), "{body}");
}

#[tokio::test]
async fn service_list_partial_renders_empty_state() {
    let client = MockClient::new().stub(
        DokkuCommand::ServiceList { plugin: redis() },
        Ok(DokkuOutput::ok(SERVICE_LIST_EMPTY)),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/partials/list")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;

    assert!(body.contains("No Redis services yet."));
    assert!(body.contains(r#"href="/services/redis/new""#));
}

#[tokio::test]
async fn service_list_partial_returns_retry_card_when_list_fails() {
    let client = MockClient::new().stub(
        DokkuCommand::ServiceList { plugin: redis() },
        Err(exit_error(1, "plugin not installed")),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/partials/list")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "200 so htmx swaps it in");
    let body = get_body(resp).await;

    assert!(body.contains("Could not load this section."));
    assert!(body.contains(r#"hx-get="/services/redis/partials/list""#));
    assert!(body.contains("plugin not installed"));
}

#[tokio::test]
async fn service_shell_renders_tabs_and_actions() {
    let (state, _client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;

    assert!(body.contains(r#"href="/services/redis/candid/links""#));
    assert!(body.contains(r#"href="/services/redis/candid/logs""#));
    assert!(body.contains(r#"hx-get="/services/redis/candid/partials/overview""#));
    assert!(body.contains(r#"hx-post="/services/redis/candid/start""#));
    assert!(body.contains(r#"hx-post="/services/redis/candid/stop""#));
    assert!(body.contains(r#"hx-post="/services/redis/candid/restart""#));
    assert!(body.contains(r#"hx-get="/services/redis/candid/partials/delete-confirm""#));
}

#[tokio::test]
async fn service_shell_404s_unknown_service_and_plugin() {
    let (state, _client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    for path in ["/services/redis/ghost", "/services/wordpress/candid"] {
        let resp = test::call_service(
            &app,
            test::TestRequest::get()
                .uri(path)
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn service_overview_partial_renders_details_and_expose_form() {
    let client = MockClient::new().stub(
        DokkuCommand::ServiceInfo {
            plugin: "redis".into(),
            service: "candid".into(),
            generation: dokku_ui::domain::ServicePluginGeneration::Bash,
        },
        Ok(DokkuOutput::ok(REDIS_INFO)),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;

    assert!(body.contains("running"));
    assert!(body.contains("redis:7.2.4"));
    assert!(body.contains("candid"), "linked apps");
    assert!(body.contains(r#"hx-post="/services/redis/candid/expose""#));
    assert!(body.contains("Expose"));
    assert!(
        body.contains(r#"hx-get="/services/redis/candid/partials/stats""#),
        "stats card loads lazily: {body}"
    );
    assert!(
        body.contains("redis://••••••••@dokku-redis-candid:6379"),
        "the DSN renders masked: {body}"
    );
    assert!(
        !body.contains("XXXXXX"),
        "the stored password never renders: {body}"
    );
    assert!(
        body.contains(r#"hx-post="/services/redis/candid/upgrade""#),
        "upgrade card renders: {body}"
    );
    assert!(
        body.contains(r#"hx-post="/services/redis/candid/clone""#),
        "clone card renders: {body}"
    );
}

#[tokio::test]
async fn service_overview_partial_unknown_service_returns_retry_card() {
    let client = MockClient::new().stub(
        DokkuCommand::ServiceInfo {
            plugin: "redis".into(),
            service: "candid".into(),
            generation: dokku_ui::domain::ServicePluginGeneration::Bash,
        },
        Ok(DokkuOutput::ok("nonsense")),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("was not found — it may have been destroyed."));
    assert!(body.contains(r#"hx-get="/services/redis/candid/partials/overview""#));
}

#[tokio::test]
async fn service_links_partial_lists_links_and_available_apps() {
    let client = MockClient::new()
        .stub(
            DokkuCommand::ServiceLinks {
                plugin: redis(),
                service: candid(),
            },
            Ok(DokkuOutput::ok("alpha\n")),
        )
        .stub(
            DokkuCommand::AppsList,
            Ok(DokkuOutput::ok("=====> My Apps\nalpha\nbeta")),
        );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/links")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;

    assert!(
        !body.contains("<!doctype html>"),
        "fragment, not a full page"
    );
    assert!(body.contains(r#"href="/apps/alpha""#));
    assert!(body.contains(r#"hx-post="/services/redis/candid/unlink""#));
    assert!(body.contains(r#"hx-post="/services/redis/candid/promote""#));
    assert!(body.contains(r#"<option value="beta">beta</option>"#));
    assert!(
        !body.contains(r#"<option value="alpha">alpha</option>"#),
        "linked app is not offered again: {body}"
    );
}

#[tokio::test]
async fn service_links_partial_renders_empty_state() {
    let client = MockClient::new().stub(
        DokkuCommand::ServiceLinks {
            plugin: redis(),
            service: candid(),
        },
        Ok(DokkuOutput::ok("")),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/links")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;

    assert!(body.contains("No apps are linked to this service."));
    assert!(body.contains("No unlinked apps available."));
}

#[tokio::test]
async fn service_logs_partial_renders_lines() {
    let client = MockClient::new().stub(
        DokkuCommand::ServiceLogs {
            plugin: redis(),
            service: candid(),
            num_lines: 200,
            follow: false,
            generation: dokku_ui::domain::ServicePluginGeneration::Bash,
        },
        Ok(DokkuOutput::ok(include_str!("fixtures/redis_logs.txt"))),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/logs?lines=200")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;

    assert!(body.contains("Ready to accept connections"));
    assert!(
        body.contains("whitespace-pre-wrap break-all"),
        "long log lines wrap inside the viewer: {body}"
    );
    assert!(
        !body.contains("<!doctype html>"),
        "fragment, not a full page"
    );
}

#[tokio::test]
async fn hx_service_start_returns_run_fragment_and_streams_output() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceStart {
            plugin: redis(),
            service: candid(),
        },
        Ok(DokkuOutput::ok("-----> starting\n")),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request("/services/redis/candid/start", format!("csrf_token={csrf}"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains(r#"data-run-url="/actions/runs/"#), "{body}");
    assert!(body.contains(r#"data-refresh="/services/redis/candid/partials/overview""#));
    assert!(body.contains("Starting candid"));
    assert!(body.contains("data-run-log"));

    let (status, events) = sse_events(&app, &run_url(&body), &cookie).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        events.contains("event: line\ndata: -----> starting"),
        "{events}"
    );
    assert!(events.contains("event: done"), "{events}");
    assert!(events.contains(r#""ok":true"#), "{events}");
}

#[tokio::test]
async fn service_actions_are_queued_flash_and_redirect_to_detail() {
    for (path, command, verb) in [
        (
            "/services/redis/candid/start",
            DokkuCommand::ServiceStart {
                plugin: redis(),
                service: candid(),
            },
            "start",
        ),
        (
            "/services/redis/candid/stop",
            DokkuCommand::ServiceStop {
                plugin: redis(),
                service: candid(),
            },
            "stop",
        ),
        (
            "/services/redis/candid/restart",
            DokkuCommand::ServiceRestart {
                plugin: redis(),
                service: candid(),
            },
            "restart",
        ),
    ] {
        let client = service_list_stub().stub(command.clone(), Ok(DokkuOutput::ok("")));
        let (state, client, _dir) = test_state_with_shared_client(client).await;
        let app = test::init_service(build_app(state)).await;
        let cookie = complete_setup(&app).await;
        let csrf = service_shell_csrf(&app, &cookie).await;

        let resp = test::call_service(
            &app,
            form_request(path, format!("csrf_token={csrf}"))
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER, "{path}");
        assert_eq!(location(&resp), "/services/redis/candid", "{path}");
        let cookie = response_cookie(&resp).unwrap_or(cookie);

        wait_for_call(&client, &command).await;

        let resp = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/services/redis/candid")
                .cookie(cookie)
                .to_request(),
        )
        .await;
        let body = get_body(resp).await;
        assert!(
            body.contains(&format!("Queued: {verb} candid.")),
            "{path} queued flash: {body}"
        );
    }
}

#[tokio::test]
async fn service_action_error_is_queued_and_fails_in_the_audit_trail() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceStart {
            plugin: redis(),
            service: candid(),
        },
        Err(exit_error(1, "service is missing")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        form_request("/services/redis/candid/start", format!("csrf_token={csrf}"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let cookie = response_cookie(&resp).unwrap_or(cookie);

    wait_for_call(
        &client,
        &DokkuCommand::ServiceStart {
            plugin: redis(),
            service: candid(),
        },
    )
    .await;

    // The executor finishes the run asynchronously after the command call;
    // poll until the outcome lands rather than racing a single read.
    let mut body = String::new();
    for _ in 0..200 {
        let resp = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/services/redis/candid/activity")
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        body = get_body(resp).await;
        if body.contains("failed") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    assert!(body.contains("service.start"), "{body}");
    assert!(
        body.contains("failed"),
        "the failed run is in the audit trail: {body}"
    );
}

#[tokio::test]
async fn hx_service_destroy_requires_typed_name() {
    let (state, client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/destroy",
            format!("csrf_token={csrf}&name=wrong"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "200 so htmx swaps it in");
    let body = get_body(resp).await;

    assert!(body.contains("data-modal-error"), "{body}");
    assert!(
        body.contains("Type `candid` to confirm destruction."),
        "{body}"
    );
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::ServiceDestroy { .. })),
        "no destroy command for mismatched confirmation"
    );
}

#[tokio::test]
async fn hx_service_destroy_streams_and_redirects_to_list() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceDestroy {
            plugin: redis(),
            service: candid(),
            force: true,
        },
        Ok(DokkuOutput::ok("-----> destroying\n")),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/destroy",
            format!("csrf_token={csrf}&name=candid"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Destroying candid"));
    assert!(!body.contains("data-refresh"), "destroy redirects instead");

    let (_, events) = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(
        events.contains(r#""redirect":"/services/redis""#),
        "{events}"
    );
}

#[tokio::test]
async fn hx_service_expose_validates_ports_without_calling_dokku() {
    let (state, client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    for ports in ["", "not a port", "5432;rm"] {
        let resp = test::call_service(
            &app,
            hx_form_request(
                "/services/redis/candid/expose",
                format!("csrf_token={csrf}&ports={}", ports.replace(' ', "+")),
            )
            .cookie(cookie.clone())
            .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "{ports}");
        let body = get_body(resp).await;
        assert!(body.contains("data-modal-error"), "{ports}: {body}");
    }
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::ServiceExpose { .. })),
        "no expose command for invalid ports"
    );
}

#[tokio::test]
async fn hx_service_expose_and_unexpose_stream() {
    let client = service_list_stub()
        .stub(
            DokkuCommand::ServiceExpose {
                plugin: redis(),
                service: candid(),
                ports: "6379".into(),
            },
            Ok(DokkuOutput::ok("-----> exposed\n")),
        )
        .stub(
            DokkuCommand::ServiceUnexpose {
                plugin: redis(),
                service: candid(),
            },
            Ok(DokkuOutput::ok("-----> unexposed\n")),
        );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/expose",
            format!("csrf_token={csrf}&ports=6379"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Exposing candid"));
    let (_, events) = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");

    let csrf = service_shell_csrf(&app, &cookie).await;
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/unexpose",
            format!("csrf_token={csrf}"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Unexposing candid"));
    let (_, events) = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");

    assert!(client.calls().contains(&DokkuCommand::ServiceExpose {
        plugin: redis(),
        service: candid(),
        ports: "6379".into(),
    }));
    assert!(client.calls().contains(&DokkuCommand::ServiceUnexpose {
        plugin: redis(),
        service: candid(),
    }));
}

#[tokio::test]
async fn hx_service_link_validates_app_and_streams() {
    let client = service_list_stub()
        .stub(
            DokkuCommand::ServiceLink {
                plugin: redis(),
                service: candid(),
                app: dokku_ui::domain::AppName::try_from("alpha").expect("app"),
            },
            Ok(DokkuOutput::ok("-----> linked\n")),
        )
        .stub(
            DokkuCommand::ServiceUnlink {
                plugin: redis(),
                service: candid(),
                app: dokku_ui::domain::AppName::try_from("alpha").expect("app"),
            },
            Ok(DokkuOutput::ok("-----> unlinked\n")),
        );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/link",
            format!("csrf_token={csrf}&app=Bad_App"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-error"), "{body}");

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/link",
            format!("csrf_token={csrf}&app=alpha"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Linking candid to alpha"));
    let (_, events) = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");

    let csrf = service_shell_csrf(&app, &cookie).await;
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/unlink",
            format!("csrf_token={csrf}&app=alpha"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Unlinking candid from alpha"));
    let (_, events) = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");

    assert!(client.calls().contains(&DokkuCommand::ServiceLink {
        plugin: redis(),
        service: candid(),
        app: dokku_ui::domain::AppName::try_from("alpha").expect("app"),
    }));
    assert!(client.calls().contains(&DokkuCommand::ServiceUnlink {
        plugin: redis(),
        service: candid(),
        app: dokku_ui::domain::AppName::try_from("alpha").expect("app"),
    }));
}

#[tokio::test]
async fn hx_service_promote_validates_app_and_streams() {
    let client = service_list_stub().stub(
        DokkuCommand::ServicePromote {
            plugin: redis(),
            service: candid(),
            app: dokku_ui::domain::AppName::try_from("alpha").expect("app"),
        },
        Ok(DokkuOutput::ok("-----> promoted\n")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/promote",
            format!("csrf_token={csrf}&app=Bad_App"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-error"), "{body}");

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/promote",
            format!("csrf_token={csrf}&app=alpha"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Promoting candid for alpha"), "{body}");
    let (_, events) = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");

    assert!(client.calls().contains(&DokkuCommand::ServicePromote {
        plugin: redis(),
        service: candid(),
        app: dokku_ui::domain::AppName::try_from("alpha").expect("app"),
    }));
}

#[tokio::test]
async fn hx_service_clone_validates_name_and_streams() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceClone {
            plugin: redis(),
            service: candid(),
            new_service: ServiceName::try_from("candid-copy").expect("name"),
            options: ServiceCreateOptions::default(),
        },
        Ok(DokkuOutput::ok("-----> cloned\n")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    for name in ["Bad Name", "candid"] {
        let resp = test::call_service(
            &app,
            hx_form_request(
                "/services/redis/candid/clone",
                format!("csrf_token={csrf}&name={}", name.replace(' ', "+")),
            )
            .cookie(cookie.clone())
            .to_request(),
        )
        .await;
        let body = get_body(resp).await;
        assert!(body.contains("data-modal-error"), "{name}: {body}");
    }

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/clone",
            format!("csrf_token={csrf}&name=candid-copy"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Cloning candid to candid-copy"), "{body}");
    let (_, events) = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");
    assert!(
        events.contains(r#""redirect":"/services/redis/candid-copy""#),
        "{events}"
    );

    assert!(client.calls().contains(&DokkuCommand::ServiceClone {
        plugin: redis(),
        service: candid(),
        new_service: ServiceName::try_from("candid-copy").expect("name"),
        options: ServiceCreateOptions::default(),
    }));
}

#[tokio::test]
async fn service_new_form_renders_create_form() {
    let (state, _client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/new")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains(r#"action="/services/redis""#));
    assert!(body.contains(r#"hx-post="/services/redis""#));
    assert!(body.contains(r#"name="name""#));
    assert!(body.contains(r#"name="image""#));
    assert!(body.contains(r#"name="custom_env""#));
    assert!(body.contains(r#"name="config_options""#));
}

#[tokio::test]
async fn service_nav_lists_only_installed_plugins() {
    let client = service_list_stub()
        .stub(
            DokkuCommand::DokkuVersion,
            Ok(DokkuOutput::ok("dokku version 0.38.4\n")),
        )
        .stub(
            DokkuCommand::PluginList,
            Ok(DokkuOutput::ok(
                "postgres 1.36.4 enabled dokku postgres service plugin\nredis 1.42.1 enabled dokku redis service plugin\n",
            )),
        );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/partials/service-nav")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("/services/postgres"), "{body}");
    assert!(body.contains("/services/redis"), "{body}");
    assert!(!body.contains("/services/mysql"), "{body}");
    assert!(!body.contains("/services/clickhouse"), "{body}");
}

#[tokio::test]
async fn hx_create_service_streams_and_redirects_to_detail() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceCreate {
            plugin: redis(),
            service: ServiceName::try_from("cache").expect("service"),
            options: ServiceCreateOptions::default(),
        },
        Ok(DokkuOutput::ok("-----> pulling image\n-----> created\n")),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = common::extract_csrf(
        &get_body(
            test::call_service(
                &app,
                test::TestRequest::get()
                    .uri("/services/redis/new")
                    .cookie(cookie.clone())
                    .to_request(),
            )
            .await,
        )
        .await,
    );

    let resp = test::call_service(
        &app,
        hx_form_request("/services/redis", format!("csrf_token={csrf}&name=cache"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("Creating cache"));
    assert!(!body.contains("data-refresh"), "create redirects instead");

    let (_, events) = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(
        events.contains("event: line\ndata: -----> pulling image"),
        "{events}"
    );
    assert!(
        events.contains(r#""redirect":"/services/redis/cache""#),
        "{events}"
    );
}

#[tokio::test]
async fn create_service_non_htmx_flashes_and_redirects() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceCreate {
            plugin: redis(),
            service: ServiceName::try_from("cache").expect("service"),
            options: ServiceCreateOptions::default(),
        },
        Ok(DokkuOutput::ok("")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = common::extract_csrf(
        &get_body(
            test::call_service(
                &app,
                test::TestRequest::get()
                    .uri("/services/redis/new")
                    .cookie(cookie.clone())
                    .to_request(),
            )
            .await,
        )
        .await,
    );

    let resp = test::call_service(
        &app,
        form_request("/services/redis", format!("csrf_token={csrf}&name=cache"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/services/redis/cache");
    let cookie = response_cookie(&resp).unwrap_or(cookie);
    assert!(client.calls().contains(&DokkuCommand::ServiceCreate {
        plugin: redis(),
        service: ServiceName::try_from("cache").expect("service"),
        options: ServiceCreateOptions::default(),
    }));

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Service &#39;cache&#39; created."), "{body}");
}

#[tokio::test]
async fn clone_service_non_htmx_flashes_and_redirects() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceClone {
            plugin: redis(),
            service: candid(),
            new_service: ServiceName::try_from("candid-copy").expect("service"),
            options: ServiceCreateOptions::default(),
        },
        Ok(DokkuOutput::ok("")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    // A same-name target flashes and redirects back without calling dokku.
    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis/candid/clone",
            format!("csrf_token={csrf}&name=candid"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/services/redis/candid");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::ServiceClone { .. })),
        "no clone command for a same-name target"
    );

    // A valid clone runs synchronously and redirects to the new service.
    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis/candid/clone",
            format!("csrf_token={csrf}&name=candid-copy"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/services/redis/candid-copy");
    assert!(client.calls().contains(&DokkuCommand::ServiceClone {
        plugin: redis(),
        service: candid(),
        new_service: ServiceName::try_from("candid-copy").expect("service"),
        options: ServiceCreateOptions::default(),
    }));
    assert_eq!(
        state
            .service_image_config
            .get("redis", "candid-copy")
            .await
            .expect("get")
            .as_deref(),
        Some(""),
        "the clone is recorded as UI-managed without a stale env"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(
        body.contains("Service &#39;candid&#39; cloned to &#39;candid-copy&#39;."),
        "{body}"
    );
}

#[tokio::test]
async fn create_service_rejects_invalid_name_without_calling_dokku() {
    let (state, client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = common::extract_csrf(
        &get_body(
            test::call_service(
                &app,
                test::TestRequest::get()
                    .uri("/services/redis/new")
                    .cookie(cookie.clone())
                    .to_request(),
            )
            .await,
        )
        .await,
    );

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis",
            format!("csrf_token={csrf}&name=Bad.Name"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-error"), "{body}");

    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis",
            format!("csrf_token={csrf}&name=Bad.Name"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/services/redis/new");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::ServiceCreate { .. })),
        "no create command for invalid name"
    );
}

#[tokio::test]
async fn hx_create_service_passes_advanced_options_and_redacts_env_values() {
    let options = ServiceCreateOptions::parse(
        Some("redis"),
        Some("7.2"),
        Some("USER=alpha-secret"),
        Some("--appendonly yes"),
    )
    .expect("valid options");
    let client = service_list_stub().stub(
        DokkuCommand::ServiceCreate {
            plugin: redis(),
            service: ServiceName::try_from("cache").expect("service"),
            options: options.clone(),
        },
        Ok(DokkuOutput::ok("creating with USER=alpha-secret\n")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = common::extract_csrf(
        &get_body(
            test::call_service(
                &app,
                test::TestRequest::get()
                    .uri("/services/redis/new")
                    .cookie(cookie.clone())
                    .to_request(),
            )
            .await,
        )
        .await,
    );

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis",
            format!(
                "csrf_token={csrf}&name=cache&image=redis&image_version=7.2&custom_env=USER%3Dalpha-secret&config_options=--appendonly+yes"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    let (_, events) = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains("••••••••"), "value is masked: {events}");
    assert!(!events.contains("alpha-secret"), "secret leaked: {events}");
    assert!(
        client.calls().contains(&DokkuCommand::ServiceCreate {
            plugin: redis(),
            service: ServiceName::try_from("cache").expect("service"),
            options,
        }),
        "advanced options reach dokku"
    );
}

#[tokio::test]
async fn create_service_rejects_invalid_advanced_options_without_calling_dokku() {
    let (state, client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = common::extract_csrf(
        &get_body(
            test::call_service(
                &app,
                test::TestRequest::get()
                    .uri("/services/redis/new")
                    .cookie(cookie.clone())
                    .to_request(),
            )
            .await,
        )
        .await,
    );

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis",
            format!("csrf_token={csrf}&name=cache&custom_env=USER%3Dhas%27quote"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-error"), "{body}");

    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis",
            format!("csrf_token={csrf}&name=cache&image=-flag"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/services/redis/new");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::ServiceCreate { .. })),
        "no create command for invalid options"
    );
}

#[tokio::test]
async fn service_links_and_logs_shells_render_tab_panels() {
    let (state, _client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/links")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains(r#"hx-get="/services/redis/candid/partials/links""#));
    assert!(
        body.contains("border-emerald-500"),
        "links tab active: {body}"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/logs?lines=50")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains(r#"hx-get="/services/redis/candid/partials/logs?lines=50""#));
    assert!(body.contains(r#"value="50""#));
}

#[tokio::test]
async fn service_partials_return_retry_cards_on_dokku_errors() {
    let client = MockClient::new()
        .stub(
            DokkuCommand::ServiceInfo {
                plugin: "redis".into(),
                service: "candid".into(),
                generation: dokku_ui::domain::ServicePluginGeneration::Bash,
            },
            Err(exit_error(1, "info boom")),
        )
        .stub(
            DokkuCommand::ServiceLinks {
                plugin: redis(),
                service: candid(),
            },
            Err(exit_error(1, "links boom")),
        )
        .stub(
            DokkuCommand::ServiceLogs {
                plugin: redis(),
                service: candid(),
                num_lines: 200,
                follow: false,
                generation: dokku_ui::domain::ServicePluginGeneration::Bash,
            },
            Err(exit_error(1, "logs boom")),
        );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    for (path, message) in [
        ("/services/redis/candid/partials/overview", "info boom"),
        ("/services/redis/candid/partials/links", "links boom"),
        ("/services/redis/candid/partials/logs", "logs boom"),
    ] {
        let resp = test::call_service(
            &app,
            test::TestRequest::get()
                .uri(path)
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "{path} 200 so htmx swaps it in"
        );
        let body = get_body(resp).await;
        assert!(body.contains("Could not load this section."), "{path}");
        assert!(body.contains(message), "{path}: {body}");
    }
}

#[tokio::test]
async fn delete_confirm_modal_renders_typed_name_form() {
    let (state, _client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/delete-confirm")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains(r#"hx-post="/services/redis/candid/destroy""#));
    assert!(body.contains(r#"name="name""#));
    assert!(body.contains("container and its data will be deleted"));
}

#[tokio::test]
async fn delete_confirm_page_renders_typed_name_form() {
    let (state, _client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/delete")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(
        body.contains("<!doctype html>"),
        "full page, no-JS fallback"
    );
    assert!(body.contains(r#"action="/services/redis/candid/destroy""#));
    assert!(body.contains(r#"name="name""#));
    assert!(body.contains("container and its data will be deleted"));
    assert!(
        body.contains(r#"href="/services/redis/candid""#),
        "cancel link back to detail"
    );
}

#[tokio::test]
async fn destroy_service_non_htmx_requires_typed_name() {
    let (state, client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis/candid/destroy",
            format!("csrf_token={csrf}&name=wrong"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/services/redis/candid/delete");
    let cookie = response_cookie(&resp).unwrap_or(cookie);

    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::ServiceDestroy { .. })),
        "no destroy command for mismatched confirmation"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/delete")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(
        body.contains("Type `candid` to confirm destruction."),
        "{body}"
    );
}

#[tokio::test]
async fn destroy_service_non_htmx_queues_and_redirects_to_list() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceDestroy {
            plugin: redis(),
            service: candid(),
            force: true,
        },
        Ok(DokkuOutput::ok("")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis/candid/destroy",
            format!("csrf_token={csrf}&name=candid"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/services/redis");
    let cookie = response_cookie(&resp).unwrap_or(cookie);

    wait_for_call(
        &client,
        &DokkuCommand::ServiceDestroy {
            plugin: redis(),
            service: candid(),
            force: true,
        },
    )
    .await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Queued: destroy candid."), "{body}");
}

#[tokio::test]
async fn destroy_is_blocked_while_the_service_has_linked_apps() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceLinks {
            plugin: redis(),
            service: candid(),
        },
        Ok(DokkuOutput::ok("web\nworker\n")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/destroy",
            format!("csrf_token={csrf}&name=candid"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-error"), "{body}");
    assert!(body.contains("web, worker"), "{body}");

    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis/candid/destroy",
            format!("csrf_token={csrf}&name=candid"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/services/redis/candid");
    let cookie = response_cookie(&resp).unwrap_or(cookie);

    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::ServiceDestroy { .. })),
        "a linked service is never destroyed"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Unlink these apps first"), "{body}");
}

#[tokio::test]
async fn destroy_fails_closed_when_the_link_check_fails() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceLinks {
            plugin: redis(),
            service: candid(),
        },
        Err(exit_error(1, "links boom")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/destroy",
            format!("csrf_token={csrf}&name=candid"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("Could not verify service links"), "{body}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::ServiceDestroy { .. })),
        "destroy must not run when links cannot be verified"
    );
}

#[tokio::test]
async fn service_stats_partial_renders_resource_labels() {
    let client = MockClient::new().stub(
        DokkuCommand::ServiceStats {
            plugin: redis(),
            service: candid(),
        },
        Ok(DokkuOutput::ok(include_str!("fixtures/redis_stats.txt"))),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    seed_metric_samples(&state).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/stats")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(
        !body.contains("<!doctype html>"),
        "fragment, not a full page"
    );
    assert!(body.contains("Resources"), "{body}");
    assert!(body.contains("6.7 MiB"), "{body}");
    assert!(
        body.contains("of 7.8 GiB host (3.7 GiB available)"),
        "{body}"
    );
    assert!(body.contains("0.1%"), "{body}");
    assert!(body.contains("6h 39m total"), "{body}");
    assert!(body.contains("12 KiB"), "{body}");
    assert!(body.contains("126.0 GiB used of 154.9 GiB"), "{body}");
    assert!(body.contains("(28.8 GiB free)"), "{body}");
    assert!(body.contains("<progress"), "{body}");
}

#[tokio::test]
async fn service_stats_partial_not_running_is_a_state() {
    let client = MockClient::new().stub(
        DokkuCommand::ServiceStats {
            plugin: redis(),
            service: candid(),
        },
        Err(exit_error(1, "Service container is not running")),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/stats")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("Service is not running"), "{body}");
    assert!(!body.contains("Could not load"), "{body}");
}

#[tokio::test]
async fn service_stats_partial_failure_returns_retry_card() {
    let client = MockClient::new().stub(
        DokkuCommand::ServiceStats {
            plugin: redis(),
            service: candid(),
        },
        Err(DokkuError::Connect("refused".into())),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/stats")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("Could not load this section."), "{body}");
    assert!(
        body.contains(r#"hx-get="/services/redis/candid/partials/stats""#),
        "{body}"
    );
}

#[tokio::test]
async fn service_stats_partial_unrecognised_output_returns_retry_card() {
    let client = MockClient::new().stub(
        DokkuCommand::ServiceStats {
            plugin: redis(),
            service: candid(),
        },
        Ok(DokkuOutput::ok("-----> nothing useful here\n")),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/stats")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("No stats were reported"), "{body}");
}

#[tokio::test]
async fn service_metrics_page_renders_range_controls_and_htmx_target() {
    let (state, _client, _dir) = test_state_with_shared_client(service_list_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/metrics")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(
        body.contains(r#"href="/services/redis/candid/metrics""#),
        "{body}"
    );
    assert!(
        body.contains(r#"hx-get="/services/redis/candid/partials/metrics?range=24h""#),
        "{body}"
    );
    assert!(body.contains(r#"value="1h""#), "{body}");
    assert!(body.contains(r#"value="30d""#), "{body}");
    assert!(body.contains(r#"hx-trigger="every 60s""#), "{body}");
}

#[tokio::test]
async fn service_metrics_partial_renders_svg_charts() {
    let (state, _client, _dir) = test_state_with_shared_client(MockClient::new()).await;
    seed_metric_samples(&state).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/metrics?range=1h")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(
        !body.contains("<!doctype html>"),
        "fragment, not a full page"
    );
    assert!(body.contains("CPU"), "{body}");
    assert!(body.contains("Memory"), "{body}");
    assert!(body.contains("Disk"), "{body}");
    assert!(body.contains("Data"), "{body}");
    assert!(body.contains("<svg"), "{body}");
    assert!(body.contains("metric-cpu"), "{body}");
    assert!(body.contains("metric-memory"), "{body}");
    assert!(body.contains("metric-disk"), "{body}");
    assert!(body.contains("metric-data"), "{body}");
    assert!(body.contains("metrics-fill-cpu"), "{body}");
    assert!(body.contains("metric-chart-point"), "{body}");
    assert!(body.contains("10.0%"), "{body}");
    assert!(body.contains("50.0%"), "{body}");
    assert!(body.contains("25.0%"), "{body}");
    assert!(body.contains("12 KiB"), "{body}");
    assert!(body.contains("20.0%"), "{body}");
    assert!(body.contains("20 KiB"), "{body}");
    assert!(body.contains("peak 10.0%"), "{body}");
    assert!(body.contains("avg 10.0%"), "{body}");
    assert!(body.contains("updated just now"), "{body}");
    assert!(body.contains("-1h"), "{body}");
    assert!(body.contains("-30m"), "{body}");
    assert!(body.contains("Auto-scaled"), "{body}");
    assert!(body.contains(r#"hx-trigger="every 60s""#), "{body}");
    assert!(body.contains("range=1h"), "{body}");
    assert_eq!(body.matches(r#"hx-swap-oob="true""#).count(), 2);
    assert_eq!(body.matches("bg-emerald-700").count(), 1);
}

#[tokio::test]
async fn service_metrics_partial_empty_range_is_a_state() {
    let (state, _client, _dir) = test_state_with_shared_client(MockClient::new()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/metrics?range=1h")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("No metrics samples yet"), "{body}");
}

async fn seed_metric_samples(state: &AppState) {
    let ts = dokku_ui::storage::snapshots::now_ms();
    let metrics = SqliteMetrics::new(state.db.clone());
    metrics
        .record_sample(&MetricSample {
            plugin: "redis".to_owned(),
            service: "candid".to_owned(),
            ts_ms: ts,
            bucket_ms: ts - ts.rem_euclid(60_000),
            cpu_percent: Some(10.0),
            cpu_total_usec: Some(1_000_000),
            cpus: Some(2),
            mem_used_bytes: Some(2_048),
            mem_limit_bytes: Some(4_096),
            host_mem_total_kb: Some(1_048_576),
            fs_total_kb: Some(100),
            fs_used_kb: Some(25),
            fs_avail_kb: Some(75),
        })
        .await
        .expect("record sample");
    metrics
        .record_data_size(&DataSizeSample {
            plugin: "redis".to_owned(),
            service: "candid".to_owned(),
            ts_ms: ts,
            bucket_ms: ts - ts.rem_euclid(900_000),
            data_kb: 12,
        })
        .await
        .expect("record data size");
}

#[tokio::test]
async fn service_log_stream_follows_over_sse() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceLogs {
            plugin: redis(),
            service: candid(),
            num_lines: 200,
            follow: true,
            generation: dokku_ui::domain::ServicePluginGeneration::Bash,
        },
        Ok(DokkuOutput::ok(include_str!("fixtures/redis_logs.txt"))),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/logs/stream")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap_or("")),
        Some("text/event-stream")
    );
    let body = get_body(resp).await;
    assert!(
        body.contains(
            "event: line\ndata: 1:M 29 Sep 2026 10:00:00.102 * Ready to accept connections tcp"
        ),
        "{body}"
    );
    assert!(
        client.calls().contains(&DokkuCommand::ServiceLogs {
            plugin: redis(),
            service: candid(),
            num_lines: 200,
            follow: true,
            generation: dokku_ui::domain::ServicePluginGeneration::Bash,
        }),
        "the follow command ran"
    );
}

#[tokio::test]
async fn service_log_stream_gates_a_missing_plugin_with_an_explanatory_event() {
    let client = MockClient::new()
        .stub(
            DokkuCommand::DokkuVersion,
            Ok(DokkuOutput::ok(include_str!("fixtures/dokku_version.txt"))),
        )
        .stub(
            DokkuCommand::PluginList,
            Ok(DokkuOutput::ok(
                "=====> Plugins\n  postgres 1.36.4 enabled dokku postgres plugin\n",
            )),
        );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    state.capabilities.ensure_loaded().await.expect("probe");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/logs/stream")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "SSE errors stay 200");
    let body = get_body(resp).await;
    assert!(body.starts_with("event: error\ndata: "), "{body}");
    assert!(body.contains("redis"), "{body}");
}

#[tokio::test]
async fn dsn_reveal_requires_reauth_then_shows_the_connection_string_no_store() {
    let client = service_list_stub().stub(
        DokkuCommand::ServiceInfo {
            plugin: "redis".into(),
            service: "candid".into(),
            generation: dokku_ui::domain::ServicePluginGeneration::Bash,
        },
        Ok(DokkuOutput::ok(REDIS_INFO)),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    // Without a re-auth window the reveal bounces to /reauth.
    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis/candid/dsn/reveal",
            format!("csrf_token={csrf}"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/reauth?next=/services/redis/candid");

    // Re-auth, then the reveal returns the full DSN with no-store.
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/reauth?next=/services/redis/candid")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let reauth_csrf = extract_csrf(&get_body(resp).await);
    let resp = test::call_service(
        &app,
        form_request(
            "/reauth",
            format!(
                "csrf_token={reauth_csrf}&password=correct-horse-battery&next=%2Fservices%2Fredis%2Fcandid"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let cookie = response_cookie(&resp).unwrap_or(cookie);

    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis/candid/dsn/reveal",
            format!("csrf_token={csrf}"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("cache-control"),
        Some(&actix_web::http::header::HeaderValue::from_static(
            "no-store"
        )),
        "revealed credentials are never cached"
    );
    let body = get_body(resp).await;
    assert!(
        body.contains("redis://:XXXXXX@dokku-redis-candid:6379"),
        "{body}"
    );
    assert!(!body.contains("••••••••"), "unmasked on reveal: {body}");

    // The reveal is in the audit trail.
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/activity")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("service.dsn.reveal"), "{body}");
}

fn service_info_stub() -> MockClient {
    service_info_stub_with(REDIS_INFO)
}

fn service_info_stub_with(info_output: &str) -> MockClient {
    service_list_stub().stub(
        DokkuCommand::ServiceInfo {
            plugin: "redis".into(),
            service: "candid".into(),
            generation: dokku_ui::domain::ServicePluginGeneration::Bash,
        },
        Ok(DokkuOutput::ok(info_output)),
    )
}

/// A host on the 2.x `dokku-datastore` generation: the probe reports redis
/// 2.7.0 and `<plugin>:info` answers the JSON report the handler asks for.
fn datastore_service_info_stub() -> MockClient {
    MockClient::new()
        .stub(
            DokkuCommand::DokkuVersion,
            Ok(DokkuOutput::ok(include_str!("fixtures/dokku_version.txt"))),
        )
        .stub(
            DokkuCommand::PluginList,
            Ok(DokkuOutput::ok(
                "=====> Plugins\n  redis 2.7.0 enabled dokku redis service plugin\n",
            )),
        )
        .stub(
            DokkuCommand::ServiceList { plugin: redis() },
            Ok(DokkuOutput::ok(REDIS_LIST)),
        )
        .stub(
            DokkuCommand::ServiceInfo {
                plugin: "redis".into(),
                service: "candid".into(),
                generation: dokku_ui::domain::ServicePluginGeneration::Datastore,
            },
            Ok(DokkuOutput::ok(include_str!("fixtures/redis_info_2x.json"))),
        )
}

fn postgres() -> ServicePlugin {
    ServicePlugin::try_from("postgres").expect("plugin")
}

fn logs_db() -> ServiceName {
    ServiceName::try_from("openrouter-logs-db").expect("service name")
}

const POSTGRES_LIST_LOGS_DB: &str = "=====> Postgres services\nopenrouter-logs-db\n";

/// A 2.x postgres report: the service still runs the 16 definition.
const POSTGRES_INFO_2X: &str = r#"{"definition":"postgres-16","image":"postgres","image-version":"16.10","version":"postgres:16.10","status":"running","links":"openrouter","config-options":"","custom-env":"","exposed-ports":"","internal-ip":"172.17.0.2","id":"0123456789abcdef"}"#;

/// A host on the 2.x `dokku-datastore` generation with a PostgreSQL service.
/// `force_supported` controls whether `<plugin>:upgrade --help` advertises
/// `--force` (datastore v0.13.0+) or not (the older auto-exporting binary).
fn postgres_datastore_stub(force_supported: bool) -> MockClient {
    let client = MockClient::new()
        .stub(
            DokkuCommand::DokkuVersion,
            Ok(DokkuOutput::ok(include_str!("fixtures/dokku_version.txt"))),
        )
        .stub(
            DokkuCommand::PluginList,
            Ok(DokkuOutput::ok(
                "=====> Plugins\n  postgres 2.7.0 enabled dokku postgres service plugin\n",
            )),
        )
        .stub(
            DokkuCommand::ServiceList { plugin: postgres() },
            Ok(DokkuOutput::ok(POSTGRES_LIST_LOGS_DB)),
        )
        .stub(
            DokkuCommand::ServiceInfo {
                plugin: "postgres".into(),
                service: "openrouter-logs-db".into(),
                generation: dokku_ui::domain::ServicePluginGeneration::Datastore,
            },
            Ok(DokkuOutput::ok(POSTGRES_INFO_2X)),
        );
    if force_supported {
        client.stub(
            DokkuCommand::ServiceUpgradeHelp { plugin: postgres() },
            // The real datastore binary writes `--help` to stderr.
            Ok(DokkuOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: "Flags:\n  -f, --force   export and import the data without asking\n"
                    .to_owned(),
            }),
        )
    } else {
        client
    }
}

fn postgres_upgrade_options(force: bool) -> dokku_ui::domain::ServiceUpgradeOptions {
    dokku_ui::domain::ServiceUpgradeOptions::parse(
        Some("postgres"),
        Some("19.0"),
        None,
        None,
        true,
        force,
        None,
        None,
        None,
        None,
    )
    .expect("options")
}

fn cross_major_upgrade_body(csrf: &str, confirmed: bool) -> String {
    let mut body = format!(
        "csrf_token={csrf}&image=postgres&image_version=19.0&env_mode=replace&custom_env=&current_definition=postgres-16&current_image_version=16.10"
    );
    if confirmed {
        body.push_str("&confirmed=on");
    }
    body
}

/// Publishes a capabilities row that reports the 2.x generation for redis.
async fn seed_datastore_capabilities(state: &AppState) {
    state.capabilities.ensure_loaded().await.expect("probe");
}

fn service_upgrade_options(
    restart_apps: bool,
    force: bool,
) -> dokku_ui::domain::ServiceUpgradeOptions {
    dokku_ui::domain::ServiceUpgradeOptions::parse(
        Some("redis"),
        Some("7.4.11"),
        None,
        None,
        restart_apps,
        force,
        None,
        None,
        None,
        None,
    )
    .expect("options")
}

fn upgrade_options_from_calls(client: &MockClient) -> dokku_ui::domain::ServiceUpgradeOptions {
    client
        .calls()
        .iter()
        .find_map(|call| match call {
            DokkuCommand::ServiceUpgrade { options, .. } => Some(options.clone()),
            _ => None,
        })
        .expect("the upgrade ran")
}

/// Same shape as the golden `redis_info.txt`, but with every optional
/// upgrade-relevant line populated (config options, shm size, networks).
const REDIS_INFO_FULL: &str = "=====> candid redis service information\n       Config options:       --shm-size 1g --maxmemory 256mb\n       Shm size:             1g\n       Initial network:      internal\n       Post create network:  net-a,net-b\n       Post start network:   net-c\n       Dsn:                  redis://:XXXXXX@dokku-redis-candid:6379\n       Exposed ports:        -\n       Status:               running\n       Version:              redis:7.2.4\n";

async fn wait_for_service_upgrade(client: &Arc<MockClient>) {
    wait_for_upgrade(client, "redis", "candid").await;
}

async fn wait_for_upgrade(client: &Arc<MockClient>, plugin: &str, service: &str) {
    for _ in 0..200 {
        if client.calls().iter().any(|call| {
            matches!(call, DokkuCommand::ServiceUpgrade { plugin: called_plugin, service: called_service, .. }
                if called_plugin.as_str() == plugin && called_service.as_str() == service)
        }) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("service upgrade never ran: {plugin}:{service}");
}

async fn wait_for_stored_env(state: &AppState, expected: Option<&str>) {
    for _ in 0..200 {
        let actual = state
            .service_image_config
            .get("redis", "candid")
            .await
            .expect("get");
        if actual.as_deref() == expected {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("stored env never became {expected:?}");
}

#[tokio::test]
async fn upgrade_card_masks_stored_env_and_lazy_loads_tags() {
    let (mut state, _client, _dir) = test_state_with_shared_client(service_info_stub()).await;
    common::set_image_tags(
        &mut state,
        vec!["7.2.4".into(), "7.4.11".into(), "8.8.3".into()],
    );
    state
        .service_image_config
        .put("redis", "candid", "USER=alpha")
        .await
        .expect("store env");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("Change image"), "{body}");
    assert!(
        !body.contains(r#"value="USER=alpha""#),
        "the overview must not embed the stored secret: {body}"
    );
    assert!(
        body.contains(r#"placeholder="1 variable stored — hidden""#),
        "env is masked with its size: {body}"
    );
    assert!(
        body.contains("re-applies the stored value unchanged"),
        "the masked state says what a blind submit does: {body}"
    );
    assert!(
        body.contains(r#"name="env_mode" value="stored""#),
        "unrevealed submissions reuse the server value: {body}"
    );
    assert!(
        body.contains(r#"hx-post="/services/redis/candid/image-config/reveal""#),
        "reveal affordance is present: {body}"
    );
    assert!(
        body.contains(
            r#"hx-get="/services/redis/candid/partials/upgrade-tags?image=redis&current=7.2.4""#
        ),
        "tags are loaded lazily: {body}"
    );
    assert!(
        body.contains(r#"hx-post="/services/redis/candid/upgrade""#),
        "{body}"
    );
    assert!(
        body.contains(r##"hx-target="#upgrade-version-field""##),
        "the tag loader must target itself and never inherit the form's #modal-content: {body}"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/upgrade-tags?image=redis&current=7.2.4")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(
        body.contains(r#"value="7.2.4" selected"#),
        "current tag selected: {body}"
    );
    assert!(
        body.contains(r#"value="8.8.3""#),
        "available tags offered: {body}"
    );
}

#[tokio::test]
async fn upgrade_card_without_stored_env_shows_the_cli_caution() {
    let (state, _client, _dir) = test_state_with_shared_client(service_info_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Change image"), "{body}");
    assert!(
        body.contains("No custom env is recorded for this service"),
        "the unset env state is explicit: {body}"
    );
    assert!(
        body.contains("configured outside this UI"),
        "no row means CLI-created: {body}"
    );
    assert!(
        body.contains(r#"name="env_mode" value="replace""#),
        "{body}"
    );
}

#[tokio::test]
async fn upgrade_card_with_a_ui_empty_env_shows_no_caution() {
    let (state, _client, _dir) = test_state_with_shared_client(service_info_stub()).await;
    state
        .service_image_config
        .put("redis", "candid", "")
        .await
        .expect("store empty env");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(!body.contains("configured outside this UI"), "{body}");
    assert!(!body.contains("stored — hidden"), "{body}");
    assert!(
        body.contains("Recorded as empty by this UI"),
        "the UI-empty state is explicit: {body}"
    );
}

#[tokio::test]
async fn upgrade_card_with_unset_options_says_so_per_field() {
    let (state, _client, _dir) = test_state_with_shared_client(service_info_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(
        body.contains("None are currently set"),
        "config options state is explicit: {body}"
    );
    assert!(
        body.contains("Not reported by the plugin"),
        "shm size state is explicit: {body}"
    );
    assert_eq!(
        body.matches("Not set — blank keeps the current setting")
            .count(),
        3,
        "each network states its unset state: {body}"
    );
    assert!(
        body.contains(r#"name="shm_size" value="" placeholder="blank keeps""#),
        "the shm placeholder no longer implies a default: {body}"
    );
}

#[tokio::test]
async fn upgrade_card_prefills_reported_options_shm_and_networks() {
    let (state, _client, _dir) =
        test_state_with_shared_client(service_info_stub_with(REDIS_INFO_FULL)).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(
        body.contains(r#"name="config_options" value="--shm-size 1g --maxmemory 256mb""#),
        "config options are pre-filled: {body}"
    );
    assert!(
        body.contains(r#"name="shm_size" value="1g""#),
        "shm size is pre-filled when reported: {body}"
    );
    assert!(
        body.contains(r#"name="initial_network" value="internal""#),
        "{body}"
    );
    assert!(
        body.contains(r#"name="post_create_network" value="net-a,net-b""#),
        "{body}"
    );
    assert!(
        body.contains(r#"name="post_start_network" value="net-c""#),
        "{body}"
    );
    assert!(
        !body.contains("None are currently set")
            && !body.contains("Not reported by the plugin")
            && !body.contains("Not set — blank keeps the current setting"),
        "populated fields carry no unset hints: {body}"
    );
}

#[tokio::test]
async fn upgrade_tags_partial_offers_postgres_two_component_versions() {
    let (mut state, _client, _dir) = test_state_with_shared_client(service_info_stub()).await;
    common::set_image_tags(
        &mut state,
        vec![
            "16".into(),
            "16.2".into(),
            "16.2-bookworm".into(),
            "17.11".into(),
            "18.6".into(),
            "latest".into(),
        ],
    );
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/postgres/candid/partials/upgrade-tags?image=postgres&current=16.2")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains(r#"value="16.2" selected"#), "{body}");
    assert!(body.contains(r#"value="18.6""#), "{body}");
    assert!(body.contains(r#"value="17.11""#), "{body}");
    assert!(
        !body.contains(r#"value="16""#),
        "moving alias excluded: {body}"
    );
    assert!(!body.contains(r#"value="latest""#), "{body}");
}

#[tokio::test]
async fn upgrade_tags_partial_falls_back_to_a_text_input_without_tags() {
    let (mut state, _client, _dir) = test_state_with_shared_client(service_info_stub()).await;
    common::set_image_tags_failing(&mut state);
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/upgrade-tags?image=redis&current=7.2.4")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "htmx fragments stay 200");
    let body = get_body(resp).await;
    assert!(
        body.contains(r#"<input id="upgrade-version" type="text" name="image_version""#),
        "fallback is a text input: {body}"
    );
    assert!(body.contains("could not be loaded"), "{body}");
    assert!(body.contains(r#"value="7.2.4""#), "{body}");
}

#[tokio::test]
async fn upgrade_tags_partial_rejects_unsupported_plugins_and_viewers() {
    let (state, _client, _dir) = test_state_with_shared_client(service_info_stub()).await;
    let app = test::init_service(build_app(state.clone())).await;
    let admin = complete_setup(&app).await;
    common::seed_user_with_role(
        &state,
        "viewer@example.com",
        "correct-horse-battery",
        dokku_ui::auth::rbac::Role::Viewer,
    )
    .await;
    let viewer = common::login(&app, "viewer@example.com", "correct-horse-battery").await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/solr/candid/partials/upgrade-tags?image=solr&current=9.4.0")
            .cookie(admin.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/upgrade-tags?image=redis&current=7.2.4")
            .cookie(viewer)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn hx_upgrade_enqueues_and_records_env() {
    let client = service_info_stub().stub(
        DokkuCommand::ServiceUpgrade {
            plugin: redis(),
            service: candid(),
            options: dokku_ui::domain::ServiceUpgradeOptions::parse(
                Some("redis"),
                Some("7.4.11"),
                Some("USER=alpha"),
                None,
                false,
                false,
                None,
                None,
                None,
                None,
            )
            .expect("options"),
        },
        Ok(DokkuOutput::ok("-----> Upgrading candid to redis:7.4.11\n")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/upgrade",
            format!(
                "csrf_token={csrf}&image=redis&image_version=7.4.11&env_mode=replace&custom_env=USER%3Dalpha"
            ),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(run_url(&body).starts_with("/actions/runs/"), "{body}");
    wait_for_service_upgrade(&client).await;
    wait_for_stored_env(&state, Some("USER=alpha")).await;
}

#[tokio::test]
async fn upgrade_card_hides_restart_apps_on_the_bash_generation() {
    let client = service_info_stub();
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("Upgrade image"), "{body}");
    assert!(
        !body.contains("restart_apps"),
        "the 1.x generation's broken flag is never offered: {body}"
    );
    assert!(
        body.contains("clears any existing config options"),
        "the 1.x generation clears omitted settings, and the card says so: {body}"
    );
}

#[tokio::test]
async fn upgrade_card_offers_restart_apps_on_the_datastore_generation() {
    let client = datastore_service_info_stub();
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    seed_datastore_capabilities(&state).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("Upgrade image"), "{body}");
    assert!(
        body.contains("name=\"restart_apps\""),
        "the 2.x generation takes the boolean flag: {body}"
    );
    assert!(
        body.contains("blank keeps them."),
        "the 2.x generation preserves omitted settings: {body}"
    );
    assert!(
        !body.contains("clears any existing config options"),
        "the 1.x clearing caution must not appear on 2.x: {body}"
    );
}

#[tokio::test]
async fn datastore_overview_backfills_the_custom_env_from_the_report() {
    let client = datastore_service_info_stub();
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    seed_datastore_capabilities(&state).await;
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("redis:8.12.0"), "{body}");
    assert_eq!(
        state
            .service_image_config
            .get("redis", "candid")
            .await
            .expect("get"),
        Some("TZ=UTC;LANG=C.UTF-8".to_owned()),
        "a service configured outside the UI is adopted on first view"
    );
}

#[tokio::test]
async fn upgrade_ignores_restart_apps_on_the_bash_generation() {
    let client = service_info_stub().stub(
        DokkuCommand::ServiceUpgrade {
            plugin: redis(),
            service: candid(),
            options: service_upgrade_options(false, false),
        },
        Ok(DokkuOutput::ok("-----> Upgrading candid to redis:7.4.11\n")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/upgrade",
            format!(
                "csrf_token={csrf}&image=redis&image_version=7.4.11&env_mode=replace&custom_env=&restart_apps=true"
            ),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    wait_for_service_upgrade(&client).await;
    assert!(
        !upgrade_options_from_calls(&client).restart_apps,
        "the handler drops the flag the 1.x plugin cannot implement"
    );
}

#[tokio::test]
async fn upgrade_keeps_restart_apps_on_the_datastore_generation() {
    let client = datastore_service_info_stub().stub(
        DokkuCommand::ServiceUpgrade {
            plugin: redis(),
            service: candid(),
            options: service_upgrade_options(true, false),
        },
        Ok(DokkuOutput::ok("-----> Upgrading candid to redis:7.4.11\n")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    seed_datastore_capabilities(&state).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/upgrade",
            format!(
                "csrf_token={csrf}&image=redis&image_version=7.4.11&env_mode=replace&custom_env=&restart_apps=true"
            ),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    wait_for_service_upgrade(&client).await;
    assert!(
        upgrade_options_from_calls(&client).restart_apps,
        "the 2.x generation's boolean flag is kept"
    );
}

#[tokio::test]
async fn cross_major_upgrade_confirm_then_enqueues_restart_and_force() {
    let client = postgres_datastore_stub(true).stub(
        DokkuCommand::ServiceUpgrade {
            plugin: postgres(),
            service: logs_db(),
            options: postgres_upgrade_options(true),
        },
        Ok(DokkuOutput::ok(
            "-----> Upgrading openrouter-logs-db to postgres:19.0\n",
        )),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    seed_datastore_capabilities(&state).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf_for(&app, &cookie, "postgres", "openrouter-logs-db").await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/postgres/openrouter-logs-db/upgrade",
            cross_major_upgrade_body(&csrf, false),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "the confirm can echo a revealed custom env"
    );
    let body = get_body(resp).await;
    assert!(
        body.contains("Upgrade openrouter-logs-db across major versions?"),
        "{body}"
    );
    assert!(body.contains("postgres-16"), "{body}");
    assert!(body.contains("postgres-19"), "{body}");
    assert!(body.contains("--restart-apps"), "{body}");
    assert!(body.contains("--force"), "{body}");
    assert!(
        body.contains(r#"name="confirmed" value="on""#),
        "the confirm re-posts with confirmed=on: {body}"
    );
    assert!(
        !client
            .calls()
            .iter()
            .any(|call| matches!(call, DokkuCommand::ServiceUpgrade { .. })),
        "the first submit must not enqueue the upgrade"
    );

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/postgres/openrouter-logs-db/upgrade",
            cross_major_upgrade_body(&csrf, true),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(run_url(&body).starts_with("/actions/runs/"), "{body}");
    wait_for_upgrade(&client, "postgres", "openrouter-logs-db").await;
    let options = upgrade_options_from_calls(&client);
    assert!(options.restart_apps, "major migrations need the flag");
    assert!(options.force, "the v0.13.0 binary needs --force");
}

#[tokio::test]
async fn cross_major_upgrade_without_force_support_keeps_restart_apps_only() {
    let client = postgres_datastore_stub(false).stub(
        DokkuCommand::ServiceUpgrade {
            plugin: postgres(),
            service: logs_db(),
            options: postgres_upgrade_options(false),
        },
        Ok(DokkuOutput::ok(
            "-----> Upgrading openrouter-logs-db to postgres:19.0\n",
        )),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    seed_datastore_capabilities(&state).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf_for(&app, &cookie, "postgres", "openrouter-logs-db").await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/postgres/openrouter-logs-db/upgrade",
            cross_major_upgrade_body(&csrf, false),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(
        !body.contains("--force"),
        "the older 2.x binary must not receive an unknown flag: {body}"
    );

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/postgres/openrouter-logs-db/upgrade",
            cross_major_upgrade_body(&csrf, true),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    wait_for_upgrade(&client, "postgres", "openrouter-logs-db").await;
    let options = upgrade_options_from_calls(&client);
    assert!(options.restart_apps);
    assert!(!options.force);
}

#[tokio::test]
async fn same_major_postgres_upgrade_skips_the_confirm_and_force() {
    let client = postgres_datastore_stub(true).stub(
        DokkuCommand::ServiceUpgrade {
            plugin: postgres(),
            service: logs_db(),
            options: dokku_ui::domain::ServiceUpgradeOptions::parse(
                Some("postgres"),
                Some("16.11"),
                None,
                None,
                false,
                false,
                None,
                None,
                None,
                None,
            )
            .expect("options"),
        },
        Ok(DokkuOutput::ok(
            "-----> Upgrading openrouter-logs-db to postgres:16.11\n",
        )),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    seed_datastore_capabilities(&state).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf_for(&app, &cookie, "postgres", "openrouter-logs-db").await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/postgres/openrouter-logs-db/upgrade",
            format!(
                "csrf_token={csrf}&image=postgres&image_version=16.11&env_mode=replace&custom_env=&current_definition=postgres-16&current_image_version=16.10"
            ),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(run_url(&body).starts_with("/actions/runs/"), "{body}");
    wait_for_upgrade(&client, "postgres", "openrouter-logs-db").await;
    let options = upgrade_options_from_calls(&client);
    assert!(!options.restart_apps);
    assert!(!options.force);
}

#[tokio::test]
async fn cross_major_upgrade_on_the_bash_generation_is_refused() {
    let client = MockClient::new()
        .stub(
            DokkuCommand::DokkuVersion,
            Ok(DokkuOutput::ok(include_str!("fixtures/dokku_version.txt"))),
        )
        .stub(
            DokkuCommand::PluginList,
            Ok(DokkuOutput::ok(
                "=====> Plugins\n  postgres 1.36.4 enabled dokku postgres service plugin\n",
            )),
        )
        .stub(
            DokkuCommand::ServiceList { plugin: postgres() },
            Ok(DokkuOutput::ok(POSTGRES_LIST_LOGS_DB)),
        );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    state.capabilities.ensure_loaded().await.expect("probe");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf_for(&app, &cookie, "postgres", "openrouter-logs-db").await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/postgres/openrouter-logs-db/upgrade",
            format!(
                "csrf_token={csrf}&image=postgres&image_version=19.0&env_mode=replace&custom_env=&current_definition=&current_image_version=16.10"
            ),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(
        body.contains("cannot migrate data between major versions"),
        "{body}"
    );
    assert!(
        !client
            .calls()
            .iter()
            .any(|call| matches!(call, DokkuCommand::ServiceUpgrade { .. })),
        "the 1.x generation must not be enqueued"
    );
}

#[tokio::test]
async fn cross_major_upgrade_confirm_renders_a_full_page_without_htmx() {
    let client = postgres_datastore_stub(true);
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    seed_datastore_capabilities(&state).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf_for(&app, &cookie, "postgres", "openrouter-logs-db").await;

    let resp = test::call_service(
        &app,
        form_request(
            "/services/postgres/openrouter-logs-db/upgrade",
            cross_major_upgrade_body(&csrf, false),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("<!doctype html>"), "{body}");
    assert!(
        body.contains("Upgrade openrouter-logs-db across major versions?"),
        "{body}"
    );
    assert!(body.contains("--restart-apps"), "{body}");
    assert!(body.contains("--force"), "{body}");
}

#[tokio::test]
async fn upgrade_uses_the_stored_env_when_the_card_is_masked() {
    let client = service_info_stub().stub(
        DokkuCommand::ServiceUpgrade {
            plugin: redis(),
            service: candid(),
            options: dokku_ui::domain::ServiceUpgradeOptions::parse(
                Some("redis"),
                Some("7.4.11"),
                Some("USER=alpha"),
                None,
                false,
                false,
                None,
                None,
                None,
                None,
            )
            .expect("options"),
        },
        Ok(DokkuOutput::ok("-----> Upgrading candid to redis:7.4.11\n")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    state
        .service_image_config
        .put("redis", "candid", "USER=alpha")
        .await
        .expect("store env");
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/upgrade",
            format!(
                "csrf_token={csrf}&image=redis&image_version=7.4.11&env_mode=stored&custom_env="
            ),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    wait_for_service_upgrade(&client).await;
    wait_for_stored_env(&state, Some("USER=alpha")).await;
}

#[tokio::test]
async fn failed_upgrade_keeps_the_previous_stored_env() {
    let client = service_info_stub().stub(
        DokkuCommand::ServiceUpgrade {
            plugin: redis(),
            service: candid(),
            options: dokku_ui::domain::ServiceUpgradeOptions::parse(
                Some("redis"),
                Some("7.4.11"),
                Some("USER=beta"),
                None,
                false,
                false,
                None,
                None,
                None,
                None,
            )
            .expect("options"),
        },
        Err(exit_error(1, "image not found")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    state
        .service_image_config
        .put("redis", "candid", "USER=alpha")
        .await
        .expect("store env");
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/upgrade",
            format!(
                "csrf_token={csrf}&image=redis&image_version=7.4.11&env_mode=replace&custom_env=USER%3Dbeta"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    wait_for_service_upgrade(&client).await;

    for _ in 0..200 {
        let resp = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/services/redis/candid/activity")
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        if get_body(resp).await.contains("failed") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        state
            .service_image_config
            .get("redis", "candid")
            .await
            .expect("get")
            .as_deref(),
        Some("USER=alpha"),
        "a failed upgrade must not overwrite the applied env"
    );
}

#[tokio::test]
async fn upgrade_rejects_bad_input_without_a_command() {
    let (state, _client, _dir) = test_state_with_shared_client(service_info_stub()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/upgrade",
            format!("csrf_token={csrf}&image=redis&image_version=7.4.11&shm_size=1+h"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "htmx errors stay 200");
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-error"), "{body}");
}

#[tokio::test]
async fn upgrade_hidden_for_viewers() {
    let (state, _client, _dir) = test_state_with_shared_client(service_info_stub()).await;
    common::seed_user_with_role(
        &state,
        "viewer@example.com",
        "correct-horse-battery",
        dokku_ui::auth::rbac::Role::Viewer,
    )
    .await;
    let app = test::init_service(build_app(state)).await;
    let viewer = common::login(&app, "viewer@example.com", "correct-horse-battery").await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/partials/overview")
            .cookie(viewer)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(!body.contains("Change image"), "{body}");
}

#[tokio::test]
async fn image_env_reveal_requires_reauth_then_returns_no_store() {
    let (state, _client, _dir) = test_state_with_shared_client(service_info_stub()).await;
    state
        .service_image_config
        .put("redis", "candid", "USER=alpha")
        .await
        .expect("store env");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = service_shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis/candid/image-config/reveal",
            format!("csrf_token={csrf}"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/reauth?next=/services/redis/candid");

    // The card's reveal button is an htmx request: send a full-page redirect
    // instead of swapping the reauth page into the env field.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/services/redis/candid/image-config/reveal",
            format!("csrf_token={csrf}"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("hx-redirect")
            .and_then(|value| value.to_str().ok()),
        Some("/reauth?next=/services/redis/candid"),
        "htmx reveal bounces to the reauth page"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/reauth?next=/services/redis/candid")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let reauth_csrf = extract_csrf(&get_body(resp).await);
    let resp = test::call_service(
        &app,
        form_request(
            "/reauth",
            format!(
                "csrf_token={reauth_csrf}&password=correct-horse-battery&next=%2Fservices%2Fredis%2Fcandid"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let cookie = response_cookie(&resp).unwrap_or(cookie);

    let resp = test::call_service(
        &app,
        form_request(
            "/services/redis/candid/image-config/reveal",
            format!("csrf_token={csrf}"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("cache-control"),
        Some(&actix_web::http::header::HeaderValue::from_static(
            "no-store"
        )),
        "revealed env is never cached"
    );
    let body = get_body(resp).await;
    assert!(body.contains(r#"value="USER=alpha""#), "{body}");
    assert!(
        body.contains(r#"name="env_mode" value="replace""#),
        "the revealed form submits the edited value: {body}"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/services/redis/candid/activity")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("service.image-env.reveal"), "{body}");
}
