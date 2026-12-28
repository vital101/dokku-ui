mod common;

use std::sync::Arc;
use std::time::Duration;

use actix_web::cookie::Cookie;
use actix_web::http::StatusCode;
use actix_web::http::header::CACHE_CONTROL;
use actix_web::test;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use common::{
    complete_setup, extract_csrf, form_request, get_body, login, response_cookie,
    seed_user_with_role, test_state_with_settings_and_shared_client, test_state_with_shared_client,
};
use dokku_ui::auth::rbac::Role;
use dokku_ui::dokku::client::TerminalCommand;
use dokku_ui::dokku::{DokkuClient, DokkuOutput, MockClient};
use dokku_ui::domain::AppName;
use dokku_ui::domain::command::DokkuCommand;
use dokku_ui::domain::terminal::TerminalSize;
use dokku_ui::settings::Settings;
use dokku_ui::storage::runs::{SqliteRunsRepo, TargetKind};
use dokku_ui::web::{AppState, build_app};

const PS_INSPECT_FIXTURE: &str = include_str!("fixtures/ps_inspect.json");
const PS_SCALE_FIXTURE: &str = include_str!("fixtures/ps_scale.txt");
const RESOURCE_REPORT_FIXTURE: &str = include_str!("fixtures/resource_report.txt");

const CONTAINER_ID: &str = "b1a216b5b1d4";
const STOPPED_CONTAINER_ID: &str = "c9f8e7d6c5b4";

fn app_name(name: &str) -> AppName {
    AppName::try_from(name).expect("valid app name")
}

fn apps_report() -> DokkuOutput {
    DokkuOutput::ok(r#"{"app-created-at": "1791023796", "app-locked": "false"}"#)
}

fn ps_report() -> DokkuOutput {
    DokkuOutput::ok(
        r#"{"deployed":"true","running":"true","processes":"2","status-web.1":"running","status-worker.1":"running"}"#,
    )
}

fn app_client() -> MockClient {
    MockClient::new()
        .stub(
            DokkuCommand::AppsList,
            Ok(DokkuOutput::ok("=====> My Apps\nalpha")),
        )
        .stub(
            DokkuCommand::AppsReport {
                app: app_name("alpha"),
            },
            Ok(apps_report()),
        )
        .stub(
            DokkuCommand::PsReport {
                app: app_name("alpha"),
            },
            Ok(ps_report()),
        )
        .stub(
            DokkuCommand::PsScaleGet {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok(PS_SCALE_FIXTURE)),
        )
        .stub(
            DokkuCommand::PsInspect {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok(PS_INSPECT_FIXTURE)),
        )
        .stub(
            DokkuCommand::ResourceReport {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok(RESOURCE_REPORT_FIXTURE)),
        )
}

fn terminal_client() -> MockClient {
    app_client()
        .with_terminal_output(vec![b"hello\r\n".to_vec()])
        .with_terminal_echo(true)
}

/// A ps:inspect response where the only container is stopped.
fn stopped_client() -> MockClient {
    app_client().stub(
        DokkuCommand::PsInspect {
            app: app_name("alpha"),
        },
        Ok(DokkuOutput::ok(
            r#"[{"Id":"c9f8e7d6c5b4a392817061524330291807162534435261708192031425364758","Name":"/alpha.worker.1","Config":{"Image":"dokku/alpha:latest"},"State":{"Status":"exited","Running":false,"StartedAt":"2026-10-03T16:02:00Z","RestartCount":2,"OOMKilled":false,"ExitCode":137}}]"#,
        )),
    )
}

fn header_value<B>(resp: &actix_web::dev::ServiceResponse<B>, name: &str) -> String {
    resp.response()
        .headers()
        .get(name)
        .unwrap_or_else(|| panic!("header {name} present"))
        .to_str()
        .expect("utf-8 header")
        .to_owned()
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

async fn reauth_with_htmx<S, B, E>(app: &S, cookie: Cookie<'static>, next: &str) -> Cookie<'static>
where
    S: actix_web::dev::Service<
            actix_http::Request,
            Response = actix_web::dev::ServiceResponse<B>,
            Error = E,
        >,
    B: actix_web::body::MessageBody,
    E: std::fmt::Debug,
{
    let resp = test::call_service(
        app,
        test::TestRequest::get()
            .uri(&format!("/reauth?next={}", urlencode(next)))
            .insert_header(("HX-Request", "true"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    let csrf = extract_csrf(&body);
    assert!(body.contains("hx-post=\"/reauth\""), "{body}");

    let resp = test::call_service(
        app,
        form_request(
            "/reauth",
            format!(
                "csrf_token={csrf}&password=correct-horse-battery&next={}",
                urlencode(next)
            ),
        )
        .insert_header(("HX-Request", "true"))
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(header_value(&resp, "HX-Redirect"), next);
    response_cookie(&resp).unwrap_or(cookie)
}

async fn csrf_from_processes<S, B, E>(app: &S, cookie: Cookie<'static>) -> String
where
    S: actix_web::dev::Service<
            actix_http::Request,
            Response = actix_web::dev::ServiceResponse<B>,
            Error = E,
        >,
    B: actix_web::body::MessageBody,
    E: std::fmt::Debug,
{
    let resp = test::call_service(
        app,
        test::TestRequest::get()
            .uri("/apps/alpha/processes")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    extract_csrf(&get_body(resp).await)
}

async fn mint_ticket<S, B, E>(
    app: &S,
    cookie: Cookie<'static>,
    csrf: &str,
    target_kind: &str,
    target: &str,
) -> String
where
    S: actix_web::dev::Service<
            actix_http::Request,
            Response = actix_web::dev::ServiceResponse<B>,
            Error = E,
        >,
    B: actix_web::body::MessageBody,
    E: std::fmt::Debug,
{
    let resp = test::call_service(
        app,
        form_request(
            "/apps/alpha/terminal/ticket",
            format!("csrf_token={csrf}&target_kind={target_kind}&target={target}"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(header_value(&resp, CACHE_CONTROL.as_str()), "no-store");
    let body = get_body(resp).await;
    let json: serde_json::Value = serde_json::from_str(&body).expect("ticket json");
    json["ticket"].as_str().expect("ticket token").to_owned()
}

async fn spawn_real_server(
    state: AppState,
) -> (
    std::net::SocketAddr,
    actix_web::dev::ServerHandle,
    tokio::task::JoinHandle<()>,
) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = actix_web::HttpServer::new(move || build_app(state.clone()))
        .workers(1)
        .listen(listener)
        .expect("listen")
        .run();
    let handle = server.handle();
    let task = tokio::spawn(async move {
        let _ = server.await;
    });
    (addr, handle, task)
}

fn ws_request(
    addr: std::net::SocketAddr,
    ticket: &str,
    cookie: &Cookie<'static>,
    origin: &str,
) -> tokio_tungstenite::tungstenite::http::Request<()> {
    ws_request_for_app(addr, "alpha", ticket, cookie, origin)
}

fn ws_request_for_app(
    addr: std::net::SocketAddr,
    app: &str,
    ticket: &str,
    cookie: &Cookie<'static>,
    origin: &str,
) -> tokio_tungstenite::tungstenite::http::Request<()> {
    let mut request =
        format!("ws://{addr}/apps/{app}/terminal/ws?ticket={ticket}&cols=100&rows=30")
            .into_client_request()
            .expect("ws request");
    request.headers_mut().insert(
        "Cookie",
        format!("{}={}", cookie.name(), cookie.value())
            .parse()
            .expect("cookie header"),
    );
    request
        .headers_mut()
        .insert("Origin", origin.parse().expect("origin header"));
    request
}

async fn next_ws_message(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> WsMessage {
    tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("ws message within timeout")
        .expect("ws stream open")
        .expect("ws message ok")
}

fn binary_message(msg: &WsMessage) -> Vec<u8> {
    match msg {
        WsMessage::Binary(bytes) => bytes.to_vec(),
        other => panic!("expected binary message, got {other:?}"),
    }
}

async fn wait_for_enter_run(repo: &SqliteRunsRepo) -> (String, bool, String) {
    for _ in 0..100 {
        let rows = repo.list_recent(10).await.expect("recent runs");
        if let Some(row) = rows.iter().find(|row| row.operation == "app.enter")
            && let Some(ok) = row.ok
        {
            let run = repo.get(&row.id).await.expect("get run").expect("run");
            let outcome = run.outcome.expect("finished outcome");
            return (row.id.clone(), ok, outcome.message);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("app.enter run did not finish");
}

#[tokio::test]
async fn processes_page_loads_terminal_assets_with_scoped_csp_and_rows_link_to_modal() {
    let (state, _client, _dir) = test_state_with_shared_client(app_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/processes")
            .insert_header(("Host", "ui.example.com"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("/static/vendor/xterm/xterm.js"), "{body}");
    assert!(body.contains("/static/vendor/xterm/addon-fit.js"), "{body}");
    assert!(body.contains("/static/vendor/xterm/xterm.css"), "{body}");
    assert!(body.contains("/static/js/terminal.js"), "{body}");

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/processes")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(
        body.contains(r#"hx-get="/apps/alpha/terminal/modal?container=b1a216b5b1d4""#),
        "{body}"
    );
    assert!(
        body.contains(r#"hx-get="/apps/alpha/terminal/modal?process=web""#),
        "{body}"
    );
}

#[tokio::test]
async fn terminal_csp_is_route_scoped_to_the_processes_page() {
    let (state, _client, _dir) = test_state_with_shared_client(app_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/processes")
            .insert_header(("Host", "ui.example.com"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let csp = header_value(&resp, "content-security-policy");
    assert!(csp.contains("style-src 'self' 'unsafe-inline'"), "{csp}");
    assert!(
        csp.contains("connect-src 'self' ws://ui.example.com wss://ui.example.com"),
        "{csp}"
    );
    assert!(
        !csp.contains("script-src"),
        "scripts stay covered by default-src"
    );

    // A different app page keeps the strict policy.
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/config")
            .insert_header(("Host", "ui.example.com"))
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(
        header_value(&resp, "content-security-policy"),
        "default-src 'self'; style-src 'self'; img-src 'self' data:; frame-ancestors 'none'"
    );
}

#[tokio::test]
async fn viewers_cannot_open_terminal_routes_and_do_not_see_terminal_controls() {
    let (state, _client, _dir) = test_state_with_shared_client(app_client()).await;
    seed_user_with_role(
        &state,
        "viewer@example.com",
        "correct-horse-battery",
        Role::Viewer,
    )
    .await;
    let app = test::init_service(build_app(state)).await;
    let cookie = login(&app, "viewer@example.com", "correct-horse-battery").await;

    for uri in [
        "/apps/alpha/terminal/modal?container=b1a216b5b1d4",
        "/apps/alpha/terminal/ws?ticket=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        let resp = test::call_service(
            &app,
            test::TestRequest::get()
                .uri(uri)
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri}");
    }
    let resp = test::call_service(
        &app,
        form_request(
            "/apps/alpha/terminal/ticket",
            "csrf_token=x&target_kind=container&target=b1a216b5b1d4".to_owned(),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/processes")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(!body.contains("terminal/modal"), "{body}");
}

#[tokio::test]
async fn terminal_modal_requires_reauth_and_reopens_from_the_processed_redirect() {
    let (state, _client, _dir) = test_state_with_shared_client(terminal_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/terminal/modal?container=b1a216b5b1d4")
            .insert_header(("HX-Request", "true"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("hx-post=\"/reauth\""), "{body}");
    assert!(
        body.contains(
            r#"name="next" value="/apps/alpha/processes?open_terminal=container%3Ab1a216b5b1d4""#
        ),
        "{body}"
    );
    assert!(!body.contains("data-terminal-panel"));

    let next = "/apps/alpha/processes?open_terminal=container%3Ab1a216b5b1d4";
    let cookie = reauth_with_htmx(&app, cookie, next).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(next)
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(
        body.contains(r#"hx-get="/apps/alpha/terminal/modal?container=b1a216b5b1d4""#),
        "{body}"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/terminal/modal?container=b1a216b5b1d4")
            .insert_header(("HX-Request", "true"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(header_value(&resp, CACHE_CONTROL.as_str()), "no-store");
    let body = get_body(resp).await;
    assert!(body.contains("data-terminal-panel"), "{body}");
    assert!(body.contains(r#"data-container="alpha.web.1""#), "{body}");
    assert!(
        body.contains("Interactive shell via"),
        "scope caption present: {body}"
    );
    assert!(body.contains("not a full terminal client"), "{body}");
    assert!(
        body.contains("data-ticket-url=\"/apps/alpha/terminal/ticket\""),
        "{body}"
    );
}

#[tokio::test]
async fn terminal_modal_shows_guidance_for_stopped_containers_and_unknown_processes() {
    let (state, _client, _dir) = test_state_with_shared_client(stopped_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let cookie = reauth_with_htmx(&app, cookie, "/apps/alpha/processes").await;

    for (query, expected) in [
        (
            format!("container={CONTAINER_ID}"),
            "no longer part of this app",
        ),
        (
            format!("container={STOPPED_CONTAINER_ID}"),
            "is not running",
        ),
        ("process=web".to_owned(), "No running containers"),
        (
            "process=web&container=b1a216b5b1d4".to_owned(),
            "Choose a running container",
        ),
    ] {
        let resp = test::call_service(
            &app,
            test::TestRequest::get()
                .uri(&format!("/apps/alpha/terminal/modal?{query}"))
                .insert_header(("HX-Request", "true"))
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "{query}");
        let body = get_body(resp).await;
        assert!(body.contains("Action failed"), "{query}: {body}");
        assert!(body.contains(expected), "{query}: {body}");
    }
}

#[tokio::test]
async fn terminal_ticket_requires_csrf_reauth_valid_target_and_is_single_use() {
    let (state, _client, _dir) = test_state_with_shared_client(terminal_client()).await;
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;
    let csrf = csrf_from_processes(&app, cookie.clone()).await;

    // Missing/bad CSRF.
    let resp = test::call_service(
        &app,
        form_request(
            "/apps/alpha/terminal/ticket",
            "csrf_token=wrong&target_kind=container&target=b1a216b5b1d4".to_owned(),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Reauth is required before minting a ticket.
    let resp = test::call_service(
        &app,
        form_request(
            "/apps/alpha/terminal/ticket",
            format!("csrf_token={csrf}&target_kind=container&target=b1a216b5b1d4"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(header_value(&resp, CACHE_CONTROL.as_str()), "no-store");
    let body = get_body(resp).await;
    assert!(body.contains("Verify your password"), "{body}");

    let cookie = reauth_with_htmx(&app, cookie, "/apps/alpha/processes").await;

    // Invalid target kind/value.
    for body in [
        format!("csrf_token={csrf}&target_kind=pod&target=web"),
        format!("csrf_token={csrf}&target_kind=container&target=nope"),
        format!("csrf_token={csrf}&target_kind=process&target=web.1"),
    ] {
        let resp = test::call_service(
            &app,
            form_request("/apps/alpha/terminal/ticket", body)
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    // Stopped container conflicts with live state.
    let stopped = stopped_client();
    let (stopped_state, _client, _dir) = test_state_with_shared_client(stopped).await;
    let stopped_app = test::init_service(build_app(stopped_state)).await;
    let stopped_cookie = complete_setup(&stopped_app).await;
    let stopped_csrf = csrf_from_processes(&stopped_app, stopped_cookie.clone()).await;
    let stopped_cookie =
        reauth_with_htmx(&stopped_app, stopped_cookie, "/apps/alpha/processes").await;
    let resp = test::call_service(
        &stopped_app,
        form_request(
            "/apps/alpha/terminal/ticket",
            format!(
                "csrf_token={stopped_csrf}&target_kind=container&target={STOPPED_CONTAINER_ID}"
            ),
        )
        .cookie(stopped_cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert!(get_body(resp).await.contains("is not running"));

    // Success stores a 64-hex ticket, and a second ticket is distinct.
    let ticket = mint_ticket(&app, cookie.clone(), &csrf, "container", CONTAINER_ID).await;
    assert!(dokku_ui::domain::is_valid_terminal_ticket(&ticket));
    let ticket2 = mint_ticket(&app, cookie, &csrf, "process", "web").await;
    assert_ne!(ticket, ticket2);

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM terminal_tickets")
        .fetch_one(&state.db)
        .await
        .expect("count tickets");
    assert_eq!(count, 2);
}

#[tokio::test]
async fn terminal_can_be_disabled_by_settings() {
    let mut vars = std::collections::HashMap::new();
    vars.insert("TERMINAL_ENABLED".to_owned(), "false".to_owned());
    let settings = Settings::from_map(&vars).expect("settings");
    let (state, _client, _dir) =
        test_state_with_settings_and_shared_client(terminal_client(), settings).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/terminal/modal?container=b1a216b5b1d4")
            .insert_header(("HX-Request", "true"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        get_body(resp)
            .await
            .contains("Interactive terminals are disabled.")
    );

    let csrf = csrf_from_processes(&app, cookie.clone()).await;
    let resp = test::call_service(
        &app,
        form_request(
            "/apps/alpha/terminal/ticket",
            format!("csrf_token={csrf}&target_kind=container&target=b1a216b5b1d4"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert!(get_body(resp).await.contains("disabled"));
}

#[tokio::test]
async fn terminal_websocket_bridges_bytes_resize_audits_and_rejects_replay() {
    let (state, client, _dir) = test_state_with_shared_client(terminal_client()).await;
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;
    let csrf = csrf_from_processes(&app, cookie.clone()).await;
    let cookie = reauth_with_htmx(&app, cookie, "/apps/alpha/processes").await;
    let ticket = mint_ticket(&app, cookie.clone(), &csrf, "container", CONTAINER_ID).await;

    let (addr, server_handle, server_task) = spawn_real_server(state.clone()).await;
    let origin = format!("http://{addr}");
    let request = ws_request(addr, &ticket, &cookie, &origin);
    let (mut ws, response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("websocket upgrade");
    assert_eq!(response.status(), 101);

    assert_eq!(
        binary_message(&next_ws_message(&mut ws).await),
        b"hello\r\n"
    );

    ws.send(WsMessage::Binary(b"ls\r".to_vec().into()))
        .await
        .expect("send input");
    assert_eq!(binary_message(&next_ws_message(&mut ws).await), b"ls\r");

    ws.send(WsMessage::Text(
        r#"{"type":"resize","cols":120,"rows":40}"#.into(),
    ))
    .await
    .expect("send resize");
    let mut saw_resize = false;
    for _ in 0..100 {
        if client
            .terminal_commands()
            .contains(&TerminalCommand::Resize(TerminalSize {
                cols: 120,
                rows: 40,
            }))
        {
            saw_resize = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(saw_resize);

    let calls = client.terminal_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].0,
        DokkuCommand::Enter {
            app: app_name("alpha"),
            target: dokku_ui::domain::terminal::TerminalTarget::container(CONTAINER_ID)
                .expect("target"),
        }
    );
    assert_eq!(
        calls[0].1,
        TerminalSize {
            cols: 100,
            rows: 30
        }
    );

    ws.close(None).await.expect("close ws");
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while ws.next().await.is_some() {}
    })
    .await;

    let repo = SqliteRunsRepo::new(state.db.clone());
    let toasts = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/actions/toasts")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let toast_body = get_body(toasts).await;
    assert!(
        !toast_body.contains("app.enter"),
        "terminal sessions are not queued toasts: {toast_body}"
    );
    let (run_id, ok, message) = wait_for_enter_run(&repo).await;
    assert!(ok, "{message}");
    let run = repo.get(&run_id).await.expect("get").expect("run");
    assert_eq!(run.subject, "alpha");
    let recent = repo.list_recent(10).await.expect("recent");
    let summary = recent.iter().find(|row| row.id == run_id).expect("summary");
    assert_eq!(summary.operation, "app.enter");
    assert_eq!(summary.target_kind, TargetKind::App);
    assert_eq!(summary.actor_email.as_deref(), Some("admin@example.com"));
    let lines: Vec<String> = repo
        .lines_after(&run_id, -1)
        .await
        .expect("lines")
        .into_iter()
        .map(|(_, line)| line)
        .collect();
    assert!(lines[0].contains("container"), "{lines:?}");
    assert!(lines[1].contains("closed"), "{lines:?}");

    // The same ticket cannot be redeemed a second time.
    let replay =
        tokio_tungstenite::connect_async(ws_request(addr, &ticket, &cookie, &origin)).await;
    assert!(replay.is_err(), "replayed ticket must be rejected");

    // Wrong origin is rejected too.
    let ticket2 = mint_ticket(&app, cookie.clone(), &csrf, "process", "web").await;
    let bad_origin = tokio_tungstenite::connect_async(ws_request(
        addr,
        &ticket2,
        &cookie,
        "http://evil.example",
    ))
    .await;
    assert!(bad_origin.is_err(), "cross-origin handshake must fail");

    // A ticket minted for alpha cannot be redeemed under another app's path.
    let wrong_app = tokio_tungstenite::connect_async(ws_request_for_app(
        addr, "beta", &ticket2, &cookie, &origin,
    ))
    .await;
    match wrong_app {
        Ok((mut ws, _)) => {
            let _ = ws.close(None).await;
            panic!("ticket for alpha must not open a beta terminal");
        }
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status().as_u16(), 403);
        }
        Err(other) => panic!("unexpected error: {other:?}"),
    }

    server_handle.stop(true).await;
    let _ = server_task.await;
}

#[tokio::test]
async fn terminal_websocket_reports_remote_exit_and_records_failure() {
    let client = app_client()
        .with_terminal_output(vec![b"bye\r\n".to_vec()])
        .with_terminal_finish(false, "Terminal session ended (exit code 3).");
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;
    let csrf = csrf_from_processes(&app, cookie.clone()).await;
    let cookie = reauth_with_htmx(&app, cookie, "/apps/alpha/processes").await;
    let ticket = mint_ticket(&app, cookie.clone(), &csrf, "process", "web").await;

    let (addr, server_handle, server_task) = spawn_real_server(state.clone()).await;
    let origin = format!("http://{addr}");
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_request(addr, &ticket, &cookie, &origin))
        .await
        .expect("websocket upgrade");
    assert_eq!(binary_message(&next_ws_message(&mut ws).await), b"bye\r\n");
    let control = next_ws_message(&mut ws).await;
    let text = match control {
        WsMessage::Text(text) => text.to_string(),
        other => panic!("expected ended control frame, got {other:?}"),
    };
    let json: serde_json::Value = serde_json::from_str(&text).expect("control json");
    assert_eq!(json["type"], "ended");
    assert_eq!(json["ok"], false);
    assert!(
        json["message"]
            .as_str()
            .expect("message")
            .contains("exit code 3")
    );
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while ws.next().await.is_some() {}
    })
    .await;

    let repo = SqliteRunsRepo::new(state.db.clone());
    let (_run_id, ok, message) = wait_for_enter_run(&repo).await;
    assert!(!ok);
    assert!(message.contains("exit code 3"), "{message}");

    server_handle.stop(true).await;
    let _ = server_task.await;
}

#[tokio::test]
async fn terminal_ticket_and_session_work_across_shared_state_containers() {
    // Two AppStates over one SQLite file, each with its own MockClient.
    let client_a = Arc::new(app_client());
    let client_b = Arc::new(app_client().with_terminal_output(vec![b"other\r\n".to_vec()]));
    let client_a_trait: Arc<dyn DokkuClient> = client_a.clone();
    let client_b_trait: Arc<dyn DokkuClient> = client_b.clone();
    let (state_a, state_b, _dir) =
        common::states_over_shared_db(client_a_trait, client_b_trait).await;

    let app = test::init_service(build_app(state_a.clone())).await;
    let cookie = complete_setup(&app).await;
    let csrf = csrf_from_processes(&app, cookie.clone()).await;
    let cookie = reauth_with_htmx(&app, cookie, "/apps/alpha/processes").await;
    let ticket = mint_ticket(&app, cookie.clone(), &csrf, "container", CONTAINER_ID).await;

    // The WebSocket lands on the other container (state_b), which consumes
    // the ticket minted by state_a and runs its own DokkuClient.
    let (addr, server_handle, server_task) = spawn_real_server(state_b.clone()).await;
    let origin = format!("http://{addr}");
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_request(addr, &ticket, &cookie, &origin))
        .await
        .expect("websocket upgrade on the second container");
    assert_eq!(
        binary_message(&next_ws_message(&mut ws).await),
        b"other\r\n"
    );
    assert_eq!(client_b.terminal_calls().len(), 1);
    assert!(client_a.terminal_calls().is_empty());
    ws.close(None).await.expect("close");

    let repo = SqliteRunsRepo::new(state_a.db.clone());
    for _ in 0..100 {
        let rows = repo.list_recent(10).await.expect("recent");
        if rows
            .iter()
            .any(|row| row.operation == "app.enter" && row.ok.is_some())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rows = repo.list_recent(10).await.expect("recent");
    assert!(
        rows.iter()
            .any(|row| row.operation == "app.enter" && row.ok.is_some()),
        "audit row from state_b visible to state_a: {rows:?}"
    );

    server_handle.stop(true).await;
    let _ = server_task.await;
}

#[tokio::test]
async fn terminal_websocket_rejects_missing_or_wrong_ticket_before_upgrade() {
    let (state, _client, _dir) = test_state_with_shared_client(terminal_client()).await;
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;

    let (addr, server_handle, server_task) = spawn_real_server(state).await;
    let origin = format!("http://{addr}");
    for ticket in ["", "not-a-ticket", &"a".repeat(64)] {
        let result =
            tokio_tungstenite::connect_async(ws_request(addr, ticket, &cookie, &origin)).await;
        match result {
            Ok((mut ws, _)) => {
                // No valid ticket should never upgrade; if it did, close and fail.
                let _ = ws.close(None).await;
                panic!("ticket {ticket:?} unexpectedly upgraded");
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                assert_eq!(response.status().as_u16(), 403, "{ticket:?}");
            }
            Err(other) => panic!("unexpected error for {ticket:?}: {other:?}"),
        }
    }
    server_handle.stop(true).await;
    let _ = server_task.await;
}
