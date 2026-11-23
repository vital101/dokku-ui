mod common;

use std::sync::Arc;

use actix_web::http::StatusCode;
use actix_web::test;

use common::{
    complete_setup, extract_csrf, form_request, get_body, location, run_url,
    test_state_with_shared_client,
};

use dokku_ui::dokku::{DokkuError, DokkuOutput, MockClient};
use dokku_ui::domain::AppName;
use dokku_ui::domain::command::DokkuCommand;
use dokku_ui::domain::git::GitBuildMode;
use dokku_ui::web::{AppState, build_app};

const GIT_REPORT: &str = include_str!("fixtures/git_report.txt");
const GIT_PUBLIC_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILnLJJXqj2pzpcitocD+onmzABt0V33gxiRh1K0IS01D dokku@host\n";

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
            DokkuCommand::GitReport {
                app: app_name("alpha"),
            },
            Ok(DokkuOutput::ok(GIT_REPORT)),
        )
        .stub(
            DokkuCommand::GitPublicKey,
            Ok(DokkuOutput::ok(GIT_PUBLIC_KEY)),
        )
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

async fn wait_for_call(client: &Arc<MockClient>, command: &DokkuCommand) {
    for _ in 0..200 {
        if client.calls().contains(command) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("command never called: {command:?}");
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
            .uri("/apps/alpha/deploy")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    extract_csrf(&get_body(resp).await)
}

#[tokio::test]
async fn deploy_routes_require_login() {
    let (state, _client, _dir) = test_state_with_shared_client(seeded_app_client()).await;
    common::seed_user(&state, "admin@example.com", "correct-horse-battery").await;
    let app = test::init_service(build_app(state)).await;

    for path in ["/apps/alpha/deploy", "/apps/alpha/partials/deploy"] {
        let resp = test::call_service(&app, test::TestRequest::get().uri(path).to_request()).await;
        assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT, "{path}");
        assert_eq!(location(&resp), "/login", "{path}");
    }
}

#[tokio::test]
async fn deploy_partial_renders_push_url_key_and_git_summary() {
    let (state, _client, _dir) = harness(seeded_app_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/deploy")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(
        body.contains("dokku@host.docker.internal:alpha"),
        "scp-style push URL: {body}"
    );
    assert!(body.contains("ssh-ed25519"), "deploy key rendered: {body}");
    assert!(body.contains("main"), "deploy branch rendered: {body}");
    assert!(
        body.contains(r#"hx-post="/apps/alpha/deploy/branch""#),
        "{body}"
    );
}

#[tokio::test]
async fn deploy_partial_explains_a_missing_deploy_key() {
    let client = seeded_app_client().stub(
        DokkuCommand::GitPublicKey,
        Err(DokkuError::Exit {
            code: 1,
            stderr: String::new(),
        }),
    );
    let (state, _client, _dir) = harness(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/deploy")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(body.contains("No deploy key is configured"), "{body}");
    assert!(body.contains("git:generate-deploy-key"), "{body}");
}

#[tokio::test]
async fn hx_deploy_branch_set_streams_and_clears() {
    let client = seeded_app_client()
        .stub(
            DokkuCommand::GitSet {
                app: app_name("alpha"),
                property: "deploy-branch".into(),
                value: Some("develop".into()),
            },
            Ok(DokkuOutput::ok("=====> Setting deploy-branch to develop\n")),
        )
        .stub(
            DokkuCommand::GitSet {
                app: app_name("alpha"),
                property: "deploy-branch".into(),
                value: None,
            },
            Ok(DokkuOutput::ok("=====> Unsetting deploy-branch\n")),
        );
    let (state, client, _dir) = harness(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    for value in ["develop", ""] {
        let resp = test::call_service(
            &app,
            hx_form_request(
                "/apps/alpha/deploy/branch",
                format!("csrf_token={csrf}&deploy_branch={value}"),
            )
            .cookie(cookie.clone())
            .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let html = get_body(resp).await;
        assert!(html.contains("Updating deploy branch"), "{html}");
        assert!(
            html.contains(r#"data-refresh="/apps/alpha/partials/deploy""#),
            "{html}"
        );
        let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
        assert!(events.contains(r#""ok":true"#), "{value:?}: {events}");
    }

    assert!(
        client.calls().contains(&DokkuCommand::GitSet {
            app: app_name("alpha"),
            property: "deploy-branch".into(),
            value: Some("develop".into()),
        }),
        "set ran"
    );
    assert!(
        client.calls().contains(&DokkuCommand::GitSet {
            app: app_name("alpha"),
            property: "deploy-branch".into(),
            value: None,
        }),
        "clear ran"
    );
}

#[tokio::test]
async fn deploy_branch_rejects_invalid_input_without_dokku() {
    let (state, client, _dir) = harness(seeded_app_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/deploy/branch",
            format!("csrf_token={csrf}&deploy_branch=it%27s"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("letters, digits"), "{body}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::GitSet { .. })),
        "no git:set for rejected input"
    );
}

#[tokio::test]
async fn hx_sync_streams_with_flag_ref_and_audit() {
    let client = seeded_app_client().stub(
        DokkuCommand::GitSync {
            app: app_name("alpha"),
            repo: "https://github.com/org/repo.git".into(),
            git_ref: Some("main".into()),
            build_mode: GitBuildMode::Build,
        },
        Ok(DokkuOutput::ok("-----> Cloning alpha\n")),
    );
    let (state, client, _dir) = harness(client).await;
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/deploy/sync",
            format!(
                "csrf_token={csrf}&repo=https%3A%2F%2Fgithub.com%2Forg%2Frepo.git&git_ref=main&build_mode=build&confirmed=on"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = get_body(resp).await;
    assert!(html.contains("Syncing from git for alpha"), "{html}");
    assert!(
        html.contains(r#"data-refresh="/apps/alpha/partials/deploy""#),
        "{html}"
    );
    let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");
    assert!(
        client.calls().contains(&DokkuCommand::GitSync {
            app: app_name("alpha"),
            repo: "https://github.com/org/repo.git".into(),
            git_ref: Some("main".into()),
            build_mode: GitBuildMode::Build,
        }),
        "sync ran with the build flag"
    );
    // The successful deploy is recorded as a known-good source.
    let sources = state
        .deploy_sources
        .list("alpha", dokku_ui::storage::deploy_sources::KIND_REPO)
        .await
        .expect("list");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].value, "https://github.com/org/repo.git");
    assert!(sources[0].last_ok, "the executor marked the source ok");
}

#[tokio::test]
async fn hx_deploy_from_forms_require_a_confirm_step_first() {
    let client = seeded_app_client().stub(
        DokkuCommand::GitSync {
            app: app_name("alpha"),
            repo: "https://github.com/org/repo.git".into(),
            git_ref: None,
            build_mode: GitBuildMode::BuildIfChanges,
        },
        Ok(DokkuOutput::ok("-----> Cloning alpha\n")),
    );
    let (state, client, _dir) = harness(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    // Step 1: without confirmed=on the endpoint renders the confirm modal with
    // the exact argv and does not enqueue anything.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/deploy/sync",
            format!(
                "csrf_token={csrf}&repo=https%3A%2F%2Fgithub.com%2Forg%2Frepo.git&build_mode=build-if-changes"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = get_body(resp).await;
    assert!(html.contains("Confirm deploy from git"), "{html}");
    assert!(
        html.contains("dokku git:sync --build-if-changes alpha https://github.com/org/repo.git"),
        "exact argv preview: {html}"
    );
    assert!(html.contains(r#"name="confirmed" value="on""#), "{html}");
    assert!(html.contains("replaces the current deployment"), "{html}");
    assert!(!html.contains("data-run-url"), "no run started yet: {html}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::GitSync { .. })),
        "nothing ran before confirmation"
    );

    // Step 2: re-posting with confirmed=on enqueues the run.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/deploy/sync",
            format!(
                "csrf_token={csrf}&repo=https%3A%2F%2Fgithub.com%2Forg%2Frepo.git&build_mode=build-if-changes&confirmed=on"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let html = get_body(resp).await;
    assert!(html.contains("Syncing from git for alpha"), "{html}");
    let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");
    wait_for_call(
        &client,
        &DokkuCommand::GitSync {
            app: app_name("alpha"),
            repo: "https://github.com/org/repo.git".into(),
            git_ref: None,
            build_mode: GitBuildMode::BuildIfChanges,
        },
    )
    .await;
}

#[tokio::test]
async fn hx_image_and_archive_deploys_stream() {
    let client = seeded_app_client()
        .stub(
            DokkuCommand::GitFromImage {
                app: app_name("alpha"),
                image: "ghcr.io/org/app:v1".into(),
            },
            Ok(DokkuOutput::ok("")),
        )
        .stub(
            DokkuCommand::GitFromArchive {
                app: app_name("alpha"),
                archive_url: "https://example.com/app.tar.gz".into(),
            },
            Ok(DokkuOutput::ok("")),
        );
    let (state, client, _dir) = harness(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    for (path, body) in [
        (
            "/apps/alpha/deploy/from-image",
            format!("csrf_token={csrf}&image=ghcr.io%2Forg%2Fapp%3Av1&confirmed=on"),
        ),
        (
            "/apps/alpha/deploy/from-archive",
            format!(
                "csrf_token={csrf}&archive_url=https%3A%2F%2Fexample.com%2Fapp.tar.gz&confirmed=on"
            ),
        ),
    ] {
        let resp = test::call_service(
            &app,
            hx_form_request(path, body)
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let html = get_body(resp).await;
        let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
        assert!(events.contains(r#""ok":true"#), "{path}: {events}");
    }

    assert!(
        client.calls().contains(&DokkuCommand::GitFromImage {
            app: app_name("alpha"),
            image: "ghcr.io/org/app:v1".into(),
        }),
        "image deploy ran"
    );
    assert!(
        client.calls().contains(&DokkuCommand::GitFromArchive {
            app: app_name("alpha"),
            archive_url: "https://example.com/app.tar.gz".into(),
        }),
        "archive deploy ran"
    );
}

#[tokio::test]
async fn deploy_actions_reject_invalid_input_without_dokku() {
    let (state, client, _dir) = harness(seeded_app_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    for (path, body, expected) in [
        (
            "/apps/alpha/deploy/sync",
            format!("csrf_token={csrf}&repo=github.com%2Forg%2Frepo&build_mode=build"),
            "https://",
        ),
        (
            "/apps/alpha/deploy/sync",
            format!(
                "csrf_token={csrf}&repo=https%3A%2F%2Fgithub.com%2Forg%2Frepo.git&git_ref=it%27s&build_mode=build"
            ),
            "Git ref",
        ),
        (
            "/apps/alpha/deploy/from-image",
            format!("csrf_token={csrf}&image=it%27s"),
            "registry reference",
        ),
        (
            "/apps/alpha/deploy/from-archive",
            format!("csrf_token={csrf}&archive_url=ftp%3A%2F%2Fexample.com%2Fapp.tar.gz"),
            "https:// URL",
        ),
        (
            "/apps/alpha/deploy/from-archive",
            format!("csrf_token={csrf}&archive_url=http%3A%2F%2Fexample.com%2Fapp.tar.gz"),
            "https:// URL",
        ),
    ] {
        let resp = test::call_service(
            &app,
            hx_form_request(path, body)
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let html = get_body(resp).await;
        assert!(html.contains(expected), "{path}: {html}");
    }
    assert!(
        client.calls().iter().all(|call| !matches!(
            call,
            DokkuCommand::GitSync { .. }
                | DokkuCommand::GitFromImage { .. }
                | DokkuCommand::GitFromArchive { .. }
        )),
        "no deploy commands for rejected input"
    );
}

#[tokio::test]
async fn failed_logs_partial_renders_empty_and_populated_states() {
    let client = seeded_app_client().stub(
        DokkuCommand::LogsFailed {
            app: app_name("alpha"),
        },
        Ok(DokkuOutput::ok(include_str!("fixtures/logs_failed.txt"))),
    );
    let (state, _client, _dir) = harness(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/failed-logs")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("No failed deploy logs."), "{body}");

    let client = seeded_app_client().stub(
        DokkuCommand::LogsFailed {
            app: app_name("alpha"),
        },
        Ok(DokkuOutput::ok(include_str!(
            "fixtures/logs_failed_populated.txt"
        ))),
    );
    let (state, _client, _dir) = harness(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/failed-logs")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("pre-receive hook declined"), "{body}");
    assert!(
        body.contains("whitespace-pre-wrap break-all"),
        "long log lines wrap inside the viewer: {body}"
    );
    assert!(
        !body.contains("failed deploy logs"),
        "the dokku banner is not rendered: {body}"
    );
}

#[tokio::test]
async fn webhook_config_card_lives_on_the_deploy_tab() {
    let (state, _client, _dir) = harness(seeded_app_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/deploy")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("GitHub webhook"), "{body}");
    assert!(body.contains("/webhooks/github/"), "{body}");
    assert!(body.contains(r#"hx-post="/apps/alpha/webhooks""#), "{body}");
    assert!(
        body.contains(r#"hx-get="/apps/alpha/partials/failed-logs""#),
        "{body}"
    );
}

#[tokio::test]
async fn non_htmx_sync_queues_flash_and_is_audited() {
    let client = seeded_app_client().stub(
        DokkuCommand::GitSync {
            app: app_name("alpha"),
            repo: "https://github.com/org/repo.git".into(),
            git_ref: None,
            build_mode: GitBuildMode::NoBuild,
        },
        Ok(DokkuOutput::ok("")),
    );
    let (state, _client, _dir) = harness(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    // No-JS step 1: the POST renders a full confirm page (200) with the argv.
    let resp = test::call_service(
        &app,
        form_request(
            "/apps/alpha/deploy/sync",
            format!(
                "csrf_token={csrf}&repo=https%3A%2F%2Fgithub.com%2Forg%2Frepo.git&build_mode=no-build"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let page = get_body(resp).await;
    assert!(page.contains("Confirm deploy from git"), "{page}");
    assert!(
        page.contains("No build runs") || page.contains("not built"),
        "no-build warning: {page}"
    );
    assert!(
        page.contains("dokku git:sync alpha https://github.com/org/repo.git"),
        "{page}"
    );
    let confirm_csrf = extract_csrf(&page);

    // No-JS step 2: confirming enqueues and redirects with a flash.
    let resp = test::call_service(
        &app,
        form_request(
            "/apps/alpha/deploy/sync",
            format!(
                "csrf_token={confirm_csrf}&repo=https%3A%2F%2Fgithub.com%2Forg%2Frepo.git&build_mode=no-build&confirmed=on"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/apps/alpha/deploy");
    let cookie = common::response_cookie(&resp).unwrap_or(cookie);

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/deploy")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Queued: sync from git for alpha."), "{body}");

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/activity")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("git.sync"), "{body}");
}

#[tokio::test]
async fn non_htmx_deploy_branch_queues_flashes_and_is_audited() {
    let client = seeded_app_client().stub(
        DokkuCommand::GitSet {
            app: app_name("alpha"),
            property: "deploy-branch".into(),
            value: Some("main".into()),
        },
        Ok(DokkuOutput::ok("")),
    );
    let (state, client, _dir) = harness(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        form_request(
            "/apps/alpha/deploy/branch",
            format!("csrf_token={csrf}&deploy_branch=main"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/apps/alpha/deploy");
    let cookie = common::response_cookie(&resp).unwrap_or(cookie);
    wait_for_call(
        &client,
        &DokkuCommand::GitSet {
            app: app_name("alpha"),
            property: "deploy-branch".into(),
            value: Some("main".into()),
        },
    )
    .await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/deploy")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(
        body.contains("Queued: update deploy branch for alpha."),
        "{body}"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/activity")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("git.set"), "{body}");
}

#[tokio::test]
async fn deploy_history_lists_deploy_runs_and_skips_other_operations() {
    use dokku_ui::storage::runs::{Actor, NewRun, TargetKind};

    let (state, _client, _dir) = harness(seeded_app_client()).await;
    common::seed_user(&state, "admin@example.com", "correct-horse-battery").await;
    state
        .action_runs
        .insert_with(&NewRun {
            subject: "alpha".to_owned(),
            operation: "git.sync".to_owned(),
            target_kind: TargetKind::App,
            actor: Actor {
                user_id: None,
                email: Some("github-webhook".to_owned()),
            },
            parent_run_id: None,
        })
        .await
        .expect("seed deploy run");
    state
        .action_runs
        .insert_with(&NewRun {
            subject: "alpha".to_owned(),
            operation: "app.restart".to_owned(),
            target_kind: TargetKind::App,
            actor: Actor {
                user_id: None,
                email: None,
            },
            parent_run_id: None,
        })
        .await
        .expect("seed non-deploy run");

    let app = test::init_service(build_app(state)).await;
    let cookie = common::login(&app, "admin@example.com", "correct-horse-battery").await;
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/deploy")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("Deploy history"), "{body}");
    assert!(body.contains("git.sync"), "{body}");
    assert!(body.contains("github-webhook"), "{body}");
    assert!(!body.contains("app.restart"), "non-deploy runs are hidden");
}

const GIT_REPORT_WITH_IMAGE: &str = "=====> alpha git information
       Git computed deploy branch:    main
       Git deploy branch:
       Git sha:                           42f259682f0be9ad814b5f7b02b7766b2b0c3f4
       Git source image:                  ghcr.io/org/app:v2
       Git last updated at:               1791235123
";

async fn seed_webhook(state: &AppState, repo: &str) {
    use dokku_ui::storage::webhooks::Webhook;
    state
        .webhooks
        .upsert(&Webhook {
            app: "alpha".to_owned(),
            repo: repo.to_owned(),
            branch: "release".to_owned(),
            build_mode: "build".to_owned(),
            secret: "whsec".to_owned(),
            enabled: true,
        })
        .await
        .expect("webhook");
}

#[tokio::test]
async fn partial_prefills_known_sources_and_masks_credentials() {
    use dokku_ui::storage::deploy_sources::{KIND_ARCHIVE, KIND_IMAGE, KIND_REPO};

    let client = seeded_app_client().stub(
        DokkuCommand::GitReport {
            app: app_name("alpha"),
        },
        Ok(DokkuOutput::ok(GIT_REPORT_WITH_IMAGE)),
    );
    let (state, _client, _dir) = harness(client).await;
    seed_webhook(&state, "https://github.com/org/repo.git").await;
    state
        .deploy_sources
        .record(
            "alpha",
            KIND_REPO,
            "https://deploy:tok3n@github.com/org/private.git",
            true,
        )
        .await
        .expect("record repo");
    state
        .deploy_sources
        .record("alpha", KIND_IMAGE, "ghcr.io/org/app:v1", true)
        .await
        .expect("record image");
    state
        .deploy_sources
        .record(
            "alpha",
            KIND_ARCHIVE,
            "https://example.com/app.tar.gz",
            false,
        )
        .await
        .expect("record archive");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/deploy")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;

    assert!(
        body.contains("data-source-select"),
        "source dropdowns: {body}"
    );
    // The webhook repo is the pre-selected repository option.
    assert!(
        body.contains(r#"value="https://github.com/org/repo.git" selected"#),
        "{body}"
    );
    // A credentialed known repo gets a keyed sentinel token and a masked label.
    assert!(body.contains(r#"value="known:"#), "sentinel token: {body}");
    assert!(
        body.contains("https://***@github.com/org/private.git (last deploy ok)"),
        "masked label: {body}"
    );
    assert!(
        !body.contains("tok3n"),
        "credentials never reach the HTML: {body}"
    );
    // The ref and build mode pre-fill from the webhook config.
    assert!(
        body.contains(r#"id="sync-ref" type="text" name="git_ref" value="release""#),
        "{body}"
    );
    assert!(body.contains(r#"value="build" selected"#), "{body}");
    // The currently deployed image heads the image dropdown; known sources follow.
    assert!(
        body.contains(r#"value="ghcr.io/org/app:v2" selected"#),
        "current image option: {body}"
    );
    assert!(
        body.contains("ghcr.io/org/app:v2 (currently deployed)"),
        "{body}"
    );
    assert!(
        body.contains("ghcr.io/org/app:v1 (last deploy ok)"),
        "{body}"
    );
    assert!(
        body.contains("https://example.com/app.tar.gz (last attempt failed)"),
        "{body}"
    );
}

#[tokio::test]
async fn webhook_sentinel_resolves_the_stored_repo_server_side() {
    let credentialed = "https://deploy:tok3n@github.com/org/repo.git";
    let client = seeded_app_client().stub(
        DokkuCommand::GitSync {
            app: app_name("alpha"),
            repo: credentialed.into(),
            git_ref: None,
            build_mode: GitBuildMode::BuildIfChanges,
        },
        Ok(DokkuOutput::ok("")),
    );
    let (state, client, _dir) = harness(client).await;
    seed_webhook(&state, credentialed).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    // The webhook sentinel resolves to the stored repo, credentials included.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/deploy/sync",
            format!(
                "csrf_token={csrf}&repo_source=webhook&build_mode=build-if-changes&confirmed=on"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = get_body(resp).await;
    let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");
    assert!(
        client.calls().contains(&DokkuCommand::GitSync {
            app: app_name("alpha"),
            repo: credentialed.into(),
            git_ref: None,
            build_mode: GitBuildMode::BuildIfChanges,
        }),
        "the stored credentialed repo ran"
    );
}

#[tokio::test]
async fn known_sentinel_resolves_against_the_stored_sources() {
    use dokku_ui::storage::deploy_sources::KIND_REPO;

    let credentialed = "https://deploy:tok3n@github.com/org/private.git";
    let client = seeded_app_client().stub(
        DokkuCommand::GitSync {
            app: app_name("alpha"),
            repo: credentialed.into(),
            git_ref: None,
            build_mode: GitBuildMode::BuildIfChanges,
        },
        Ok(DokkuOutput::ok("")),
    );
    let (state, client, _dir) = harness(client).await;
    state
        .deploy_sources
        .record("alpha", KIND_REPO, credentialed, true)
        .await
        .expect("record known repo");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    // The dropdown carries the keyed sentinel, never the credentialed value.
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/deploy")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let partial = get_body(resp).await;
    assert!(!partial.contains("tok3n"), "credentials masked: {partial}");
    let marker = r#"value="known:"#;
    let start = partial.find(marker).expect("sentinel option") + marker.len();
    let token = format!(
        "known:{}",
        &partial[start..partial[start..].find('"').expect("quote") + start]
    );

    // Posting the sentinel resolves to the stored value server-side.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/deploy/sync",
            format!(
                "csrf_token={csrf}&repo_source={token}&build_mode=build-if-changes&confirmed=on"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let html = get_body(resp).await;
    let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");
    assert!(
        client.calls().contains(&DokkuCommand::GitSync {
            app: app_name("alpha"),
            repo: credentialed.into(),
            git_ref: None,
            build_mode: GitBuildMode::BuildIfChanges,
        }),
        "the known sentinel resolved to the stored credentialed repo"
    );

    // A bogus sentinel is rejected without touching dokku.
    let before = client.calls().len();
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/deploy/sync",
            format!(
                "csrf_token={csrf}&repo_source=known:deadbeefdeadbeef&build_mode=build&confirmed=on"
            ),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    let html = get_body(resp).await;
    assert!(html.contains("no longer available"), "{html}");
    assert_eq!(
        client.calls().len(),
        before,
        "no dokku call for a bogus sentinel"
    );
}

#[tokio::test]
async fn mutable_image_tag_requires_explicit_acknowledgement() {
    let client = seeded_app_client().stub(
        DokkuCommand::GitFromImage {
            app: app_name("alpha"),
            image: "ghcr.io/org/app:latest".into(),
        },
        Ok(DokkuOutput::ok("")),
    );
    let (state, client, _dir) = harness(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    // The confirm step for a mutable tag shows the acknowledgement checkbox.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/deploy/from-image",
            format!("csrf_token={csrf}&image=ghcr.io%2Forg%2Fapp%3Alatest"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let html = get_body(resp).await;
    assert!(html.contains("mutable"), "{html}");
    assert!(html.contains(r#"name="ack_mutable""#), "{html}");

    // Confirmed but not acknowledged: rejected, nothing runs.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/deploy/from-image",
            format!("csrf_token={csrf}&image=ghcr.io%2Forg%2Fapp%3Alatest&confirmed=on"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let html = get_body(resp).await;
    assert!(html.contains("mutable"), "{html}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::GitFromImage { .. })),
        "no deploy without the acknowledgement"
    );

    // Acknowledged: the deploy runs.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/deploy/from-image",
            format!(
                "csrf_token={csrf}&image=ghcr.io%2Forg%2Fapp%3Alatest&confirmed=on&ack_mutable=on"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    let html = get_body(resp).await;
    let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");
    assert!(
        client.calls().contains(&DokkuCommand::GitFromImage {
            app: app_name("alpha"),
            image: "ghcr.io/org/app:latest".into(),
        }),
        "acknowledged mutable deploy ran"
    );
}

#[tokio::test]
async fn rollback_enqueues_the_previous_known_good_source() {
    use dokku_ui::storage::deploy_sources::KIND_IMAGE;
    use dokku_ui::storage::runs::TargetKind;

    let client = seeded_app_client().stub(
        DokkuCommand::GitFromImage {
            app: app_name("alpha"),
            image: "ghcr.io/org/app:v1".into(),
        },
        Ok(DokkuOutput::ok("")),
    );
    let (state, client, _dir) = harness(client).await;
    // v1 was deployed successfully before; v2 is the latest (failed) attempt.
    state
        .deploy_sources
        .record("alpha", KIND_IMAGE, "ghcr.io/org/app:v1", true)
        .await
        .expect("record v1");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    state
        .deploy_sources
        .record("alpha", KIND_IMAGE, "ghcr.io/org/app:v2", false)
        .await
        .expect("record v2");
    let app = test::init_service(build_app(state.clone())).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request("/apps/alpha/deploy/rollback", format!("csrf_token={csrf}"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = get_body(resp).await;
    assert!(html.contains("Rolling back alpha"), "{html}");
    let (_, events) = sse_events(&app, &run_url(&html), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");
    assert!(
        client.calls().contains(&DokkuCommand::GitFromImage {
            app: app_name("alpha"),
            image: "ghcr.io/org/app:v1".into(),
        }),
        "rollback redeployed the previous known-good image"
    );

    // The rollback is audited as a deploy.
    let runs = state
        .action_runs
        .list_for_target(TargetKind::App, "alpha", 10)
        .await
        .expect("runs");
    assert!(
        runs.iter().any(|run| run.operation == "git.rollback"),
        "{runs:?}"
    );
}

#[tokio::test]
async fn rollback_without_a_previous_source_is_rejected() {
    use dokku_ui::storage::deploy_sources::KIND_IMAGE;

    let (state, client, _dir) = harness(seeded_app_client()).await;
    state
        .deploy_sources
        .record("alpha", KIND_IMAGE, "ghcr.io/org/app:v1", true)
        .await
        .expect("record v1");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = shell_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request("/apps/alpha/deploy/rollback", format!("csrf_token={csrf}"))
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let html = get_body(resp).await;
    assert!(html.contains("No previous known-good source"), "{html}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::GitFromImage { .. })),
        "nothing ran"
    );
}

#[tokio::test]
async fn unhealthy_banner_offers_rollback_to_the_previous_source() {
    use dokku_ui::storage::deploy_sources::KIND_IMAGE;

    let (state, _client, _dir) = harness(seeded_app_client()).await;
    state
        .deploy_sources
        .record("alpha", KIND_IMAGE, "ghcr.io/org/app:v1", true)
        .await
        .expect("record v1");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    state
        .deploy_sources
        .record("alpha", KIND_IMAGE, "ghcr.io/org/app:v2", false)
        .await
        .expect("record v2");
    state
        .deploy_sources
        .set_health("alpha", false)
        .await
        .expect("health");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/deploy")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("did not come up healthy"), "{body}");
    assert!(
        body.contains(r#"hx-post="/apps/alpha/deploy/rollback""#),
        "{body}"
    );
    assert!(body.contains("Roll back to ghcr.io/org/app:v1"), "{body}");

    // A healthy verdict shows no banner.
    let (state, _client, _dir) = harness(seeded_app_client()).await;
    state
        .deploy_sources
        .set_health("alpha", true)
        .await
        .expect("health");
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/apps/alpha/partials/deploy")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(!body.contains("did not come up healthy"), "{body}");
}
