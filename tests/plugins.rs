mod common;

use std::collections::HashMap;
use std::time::Duration;

use actix_web::cookie::Cookie;
use actix_web::http::StatusCode;
use actix_web::test;

use common::{
    complete_setup, extract_csrf, form_request, get_body, latest_version, login, run_url,
    seed_user_with_role, set_plugin_versions, test_state_with_shared_client,
};

use dokku_ui::auth::rbac::Role;
use dokku_ui::dokku::{DokkuError, DokkuOutput, MockClient};
use dokku_ui::domain::PluginRepo;
use dokku_ui::domain::command::DokkuCommand;
use dokku_ui::web::build_app;

const PLUGIN_LIST: &str = include_str!("fixtures/plugin_list.txt");

/// The fixture list plus one disabled third-party plugin.
fn plugin_list() -> String {
    format!("{PLUGIN_LIST}  oldplugin          0.1.0 disabled    some disabled plugin\n")
}

fn plugins_client() -> MockClient {
    MockClient::new().stub(DokkuCommand::PluginList, Ok(DokkuOutput::ok(plugin_list())))
}

fn hx_form_request(path: &str, body: String) -> actix_web::test::TestRequest {
    form_request(path, body).insert_header(("HX-Request", "true"))
}

async fn plugins_csrf<B, E>(
    app: &impl actix_web::dev::Service<
        actix_http::Request,
        Response = actix_web::dev::ServiceResponse<B>,
        Error = E,
    >,
    cookie: &Cookie<'static>,
) -> String
where
    B: actix_web::body::MessageBody,
    E: std::fmt::Debug,
{
    let resp = test::call_service(
        app,
        test::TestRequest::get()
            .uri("/plugins")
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
    cookie: &Cookie<'static>,
) -> String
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
    assert_eq!(resp.status(), StatusCode::OK);
    get_body(resp).await
}

fn install_call(url: &str, name: Option<&str>, committish: Option<&str>) -> DokkuCommand {
    DokkuCommand::PluginInstall {
        url: url.to_owned(),
        name: name.map(str::to_owned),
        committish: committish.map(str::to_owned),
    }
}

#[tokio::test]
async fn plugins_shell_renders_panel() {
    let (state, _client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("<!doctype html>"), "full page");
    assert!(body.contains(r#"hx-get="/plugins/partials/list""#));
    assert!(body.contains("Plugins"));
}

#[tokio::test]
async fn plugins_partial_lists_plugins_and_catalog() {
    let (state, _client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins/partials/list")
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
    // The add area starts collapsed and core plugins are hidden by default.
    assert!(body.contains("<details"), "add area is collapsible: {body}");
    assert!(
        !body.contains("<details open"),
        "add area starts collapsed: {body}"
    );
    assert!(body.contains("Show core plugins"), "{body}");
    assert!(
        body.contains("hidden"),
        "hidden core count labelled: {body}"
    );
    assert!(
        !body.contains("checked"),
        "core filter starts unticked: {body}"
    );
    assert!(
        !body.contains("00_dokku-standard"),
        "core rows hidden by default: {body}"
    );
    assert!(!body.contains("Core"), "no core badges by default: {body}");
    // Third-party enabled plugins get an update form.
    assert!(body.contains(r#"hx-post="/plugins/update""#), "{body}");
    assert!(body.contains(r#"value="letsencrypt""#));
    assert!(body.contains(r#"value="redis""#));
    // Disabled plugin row is listed as disabled with no update form.
    assert!(body.contains("oldplugin"));
    assert!(body.contains("Disabled"));
    assert!(!body.contains(r#"value="oldplugin""#));
    // Catalog: installed entries disabled + labelled, others selectable.
    assert!(body.contains("redis — installed"), "{body}");
    assert!(
        body.contains(r#"<option value="mariadb""#),
        "{body} disagrees"
    );
    assert!(!body.contains(r#"<option value="mariadb" disabled""#));
    // Latest column exists but stays unknown with lookups disabled (the
    // default test store), for every row.
    assert!(body.contains(">Latest<"), "{body}");
    assert!(body.contains(r#"title="Latest version unknown""#), "{body}");
    assert!(!body.contains("Update available"), "{body}");
    // Removal stays terminal-only.
    assert!(body.contains("plugin:uninstall"));
    assert!(body.contains(r#"hx-post="/plugins/install""#));
}

#[tokio::test]
async fn plugins_partial_returns_retry_card_when_list_fails() {
    let client = MockClient::new().stub(
        DokkuCommand::PluginList,
        Err(DokkuError::Exit {
            code: 1,
            stderr: "boom".into(),
        }),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins/partials/list")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "200 so htmx swaps it in");
    let body = get_body(resp).await;
    assert!(body.contains("Could not load this section."));
    assert!(body.contains(r#"hx-get="/plugins/partials/list""#));
    assert!(body.contains("boom"));
}

#[tokio::test]
async fn plugins_are_admin_only() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    seed_user_with_role(
        &state,
        "operator@example.com",
        "correct-horse-battery",
        Role::Operator,
    )
    .await;
    seed_user_with_role(
        &state,
        "viewer@example.com",
        "correct-horse-battery",
        Role::Viewer,
    )
    .await;
    let app = test::init_service(build_app(state)).await;

    for (email, _role) in [
        ("operator@example.com", Role::Operator),
        ("viewer@example.com", Role::Viewer),
    ] {
        let cookie = login(&app, email, "correct-horse-battery").await;
        for path in ["/plugins", "/plugins/partials/list"] {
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
                StatusCode::FORBIDDEN,
                "GET {path} as {email}"
            );
        }
        // A POST carrying a *valid* CSRF token (from the dashboard, which
        // these roles may load) still never reaches the handler.
        let resp = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/")
                .cookie(cookie.clone())
                .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let csrf = extract_csrf(&get_body(resp).await);

        let resp = test::call_service(
            &app,
            hx_form_request(
                "/plugins/install",
                format!("csrf_token={csrf}&catalog=mariadb&url=&name=&committish=&confirmed=on"),
            )
            .cookie(cookie)
            .to_request(),
        )
        .await;
        let body = get_body(resp).await;
        assert!(
            !body.contains("data-run-url"),
            "no run for non-admins: {body}"
        );
        assert!(body.contains("permission"), "403 surfaces in modal: {body}");
    }
    assert!(
        client.calls().iter().all(|call| !matches!(
            call,
            DokkuCommand::PluginInstall { .. } | DokkuCommand::PluginUpdate { .. }
        )),
        "no plugin mutation reached dokku for non-admins"
    );
}

#[tokio::test]
async fn admin_nav_and_palette_expose_plugins_to_admins_only() {
    let (state, _client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let admin = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/partials/admin-nav")
            .cookie(admin.clone())
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains(r#"href="/plugins""#), "{body}");

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/palette.json")
            .cookie(admin)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains(r#""href":"/plugins""#), "{body}");
}

#[tokio::test]
async fn hx_install_without_confirm_renders_masked_confirm_card() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/install",
            format!(
                "csrf_token={csrf}&catalog=&url=https%3A%2F%2Fuser%3Atok3n%40example.com%2Forg%2Fmypluginrepo.git&name=&committish="
            ),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    // The confirm response carries the typed URL in a hidden field: no-store.
    let cache_control = resp
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert_eq!(cache_control, "no-store");
    let body = get_body(resp).await;

    assert!(body.contains("data-modal-confirm"), "{body}");
    assert!(
        body.contains("dokku plugin:install https://***@example.com/org/mypluginrepo.git"),
        "masked argv preview: {body}"
    );
    // The hidden repost field carries the typed URL back to the admin who
    // submitted it; the rendered preview must never show the credential.
    assert!(
        !body.contains("dokku plugin:install https://user:tok3n"),
        "preview must mask credentials: {body}"
    );
    assert!(body.contains(r#"name="confirmed" value="on""#));
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginInstall { .. })),
        "nothing installs before confirmation"
    );
}

#[tokio::test]
async fn hx_install_from_catalog_streams_and_refreshes_capabilities() {
    let expected = install_call("https://github.com/dokku/dokku-mariadb.git", None, None);
    let client = plugins_client().stub(
        expected.clone(),
        Ok(DokkuOutput::ok("-----> Plugin mariadb enabled\n")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/install",
            format!("csrf_token={csrf}&catalog=mariadb&url=&name=&committish=&confirmed=on"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains(r#"data-run-url="/actions/runs/"#), "{body}");
    assert!(body.contains(r#"data-refresh="/plugins/partials/list""#));

    let events = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(
        events.contains("event: line\ndata: -----> Plugin mariadb enabled"),
        "{events}"
    );
    assert!(events.contains(r#""ok":true"#), "{events}");
    assert!(client.calls().contains(&expected));
    // The worker re-probes capabilities after a successful plugin change
    // (spawned, so it may land just after the run's done event); the
    // version probe is part of every capability refresh.
    let mut refreshed = false;
    for _ in 0..100 {
        if client.calls().contains(&DokkuCommand::DokkuVersion) {
            refreshed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        refreshed,
        "capabilities refreshed after install: {:?}",
        client.calls()
    );
}

#[tokio::test]
async fn hx_install_other_url_with_name_and_committish() {
    let expected = install_call(
        "https://user:tok3n@github.com/org/dokku-myplugin.git",
        Some("myplug"),
        Some("v1.2.3"),
    );
    // The host echoes the credentialed URL back; persisted lines must mask it.
    let client = plugins_client().stub(
        expected.clone(),
        Ok(DokkuOutput::ok(
            "-----> Cloning plugin repo https://user:tok3n@github.com/org/dokku-myplugin.git\n-----> enabled\n",
        )),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/install",
            format!(
                "csrf_token={csrf}&catalog=&url=https%3A%2F%2Fuser%3Atok3n%40github.com%2Forg%2Fdokku-myplugin.git&name=myplug&committish=v1.2.3&confirmed=on"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("data-run-url"), "{body}");

    let events = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");
    assert!(
        !events.contains("tok3n"),
        "credentials redacted from run lines: {events}"
    );
    assert!(
        events.contains("••••••••"),
        "the credentialed URL is replaced by the redaction mask: {events}"
    );
    assert!(
        client.calls().contains(&expected),
        "exact argv reached dokku: {:?}",
        client.calls()
    );
}

#[tokio::test]
async fn hx_install_rejects_file_urls_without_calling_dokku() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/install",
            format!(
                "csrf_token={csrf}&catalog=&url=file%3A%2F%2F%2Ftmp%2Fplugin&name=&committish=&confirmed=on"
            ),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-error"), "{body}");
    assert!(body.contains("valid plugin URL"), "{body}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginInstall { .. })),
        "no install command for a file: URL"
    );
}

#[tokio::test]
async fn hx_install_rejects_unknown_catalog_names() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/install",
            format!("csrf_token={csrf}&catalog=nope&url=&name=&committish=&confirmed=on"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Unknown catalog plugin"), "{body}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginInstall { .. }))
    );
}

#[tokio::test]
async fn hx_install_rejects_already_installed_plugin() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    // redis is enabled in the fixture list, so a catalog install of it is
    // refused before anything reaches dokku.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/install",
            format!("csrf_token={csrf}&catalog=redis&url=&name=&committish=&confirmed=on"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-error"), "{body}");
    assert!(body.contains("already installed"), "{body}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginInstall { .. })),
        "no install command for an installed plugin"
    );
}

#[tokio::test]
async fn catalog_labels_disabled_installed_plugins() {
    let list = format!(
        "{PLUGIN_LIST}  mariadb            1.0.0 disabled    dokku mariadb service plugin\n"
    );
    let client = MockClient::new().stub(DokkuCommand::PluginList, Ok(DokkuOutput::ok(list)));
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins/partials/list")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(
        body.contains("mariadb — installed (disabled)"),
        "disabled installed catalog entry is labelled as such: {body}"
    );
    assert!(body.contains(r#"<option value="mariadb" disabled"#));
}

#[tokio::test]
async fn hx_update_confirms_then_streams() {
    let expected = DokkuCommand::PluginUpdate {
        name: "redis".into(),
        committish: Some("2.0.0".into()),
    };
    let client = plugins_client().stub(
        expected.clone(),
        Ok(DokkuOutput::ok("Plugin (redis) updated\n")),
    );
    let (state, client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    // Step 1: confirm card with the exact argv.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/update",
            format!("csrf_token={csrf}&name=redis&committish=2.0.0"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-confirm"), "{body}");
    assert!(body.contains("dokku plugin:update redis 2.0.0"), "{body}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginUpdate { .. })),
        "nothing updates before confirmation"
    );

    // Step 2: confirmed repost streams the run.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/update",
            format!("csrf_token={csrf}&name=redis&committish=2.0.0&confirmed=on"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("data-run-url"), "{body}");

    let events = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains("Plugin (redis) updated"), "{events}");
    assert!(events.contains(r#""ok":true"#), "{events}");
    assert!(client.calls().contains(&expected));
}

#[tokio::test]
async fn hx_update_rejects_core_disabled_and_unknown_plugins() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    for (name, needle) in [
        ("apps", "core plugin"),
        ("oldplugin", "disabled"),
        ("nope", "not installed"),
    ] {
        let resp = test::call_service(
            &app,
            hx_form_request(
                "/plugins/update",
                format!("csrf_token={csrf}&name={name}&committish=&confirmed=on"),
            )
            .cookie(cookie.clone())
            .to_request(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = get_body(resp).await;
        assert!(body.contains("data-modal-error"), "{name}: {body}");
        assert!(
            body.contains(needle),
            "{name} should mention '{needle}': {body}"
        );
    }
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginUpdate { .. })),
        "no update command for ineligible plugins"
    );
}

#[tokio::test]
async fn install_non_htmx_without_confirm_renders_full_confirm_page() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        form_request(
            "/plugins/install",
            format!("csrf_token={csrf}&catalog=mariadb&url=&name=&committish="),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cache_control = resp
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    assert_eq!(cache_control, "no-store", "confirm page is never cached");
    let body = get_body(resp).await;
    assert!(
        body.contains("<!doctype html>"),
        "full page without htmx: {body}"
    );
    assert!(body.contains("data-modal-confirm"), "{body}");
    assert!(
        body.contains("dokku plugin:install https://github.com/dokku/dokku-mariadb.git"),
        "{body}"
    );
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginInstall { .. })),
        "nothing installs before confirmation"
    );
}

#[tokio::test]
async fn install_non_htmx_invalid_url_flashes_error() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        form_request(
            "/plugins/install",
            format!(
                "csrf_token={csrf}&catalog=&url=file%3A%2F%2F%2Ftmp%2Fplugin&name=&committish=&confirmed=on"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(common::location(&resp), "/plugins");
    let cookie = common::response_cookie(&resp).unwrap_or(cookie);

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("valid plugin URL"), "{body}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginInstall { .. }))
    );
}

#[tokio::test]
async fn update_non_htmx_queues_and_flashes() {
    let expected = DokkuCommand::PluginUpdate {
        name: "redis".into(),
        committish: None,
    };
    let client = plugins_client().stub(expected, Ok(DokkuOutput::ok("")));
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        form_request(
            "/plugins/update",
            format!("csrf_token={csrf}&name=redis&committish=&confirmed=on"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(common::location(&resp), "/plugins");
    let cookie = common::response_cookie(&resp).unwrap_or(cookie);

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Queued: update plugin"), "{body}");
}

#[tokio::test]
async fn install_non_htmx_queues_and_flashes() {
    let expected = install_call("https://github.com/dokku/dokku-mariadb.git", None, None);
    let client = plugins_client().stub(expected, Ok(DokkuOutput::ok("")));
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        form_request(
            "/plugins/install",
            format!("csrf_token={csrf}&catalog=mariadb&url=&name=&committish=&confirmed=on"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(common::location(&resp), "/plugins");
    let cookie = common::response_cookie(&resp).unwrap_or(cookie);

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    let body = get_body(resp).await;
    assert!(body.contains("Queued: install plugin"), "{body}");
}

#[tokio::test]
async fn show_core_request_reveals_core_plugins() {
    let (state, _client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    // Default: core rows hidden, filter unticked.
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins/partials/list")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(!body.contains("00_dokku-standard"), "{body}");
    assert!(!body.contains("checked"), "{body}");

    // ?show_core=on: core rows appear badged (still with no update form) and
    // the filter renders ticked; third-party update forms remain.
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins/partials/list?show_core=on")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("00_dokku-standard"), "{body}");
    assert!(body.contains("Core"), "{body}");
    assert!(body.contains("checked"), "filter stays ticked: {body}");
    assert!(
        !body.contains(r#"name="name" value="apps""#),
        "core plugins get no update form: {body}"
    );
    assert!(body.contains(r#"name="name" value="redis""#), "{body}");
}

#[tokio::test]
async fn only_core_plugins_message_when_core_hidden() {
    let list = "  apps                0.38.4 enabled    dokku core apps plugin\n  \
                cron                0.38.4 enabled    dokku core cron plugin\n"
        .to_owned();
    let client = MockClient::new().stub(DokkuCommand::PluginList, Ok(DokkuOutput::ok(list)));
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins/partials/list")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("Only core plugins are installed"), "{body}");

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins/partials/list?show_core=on")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains(">apps<"), "{body}");
    assert!(!body.contains("Only core plugins are installed"), "{body}");
}

#[tokio::test]
async fn latest_column_shows_latest_badge_and_changelog() {
    let (mut state, _client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let mut versions = HashMap::new();
    versions.insert(
        "dokku/dokku-redis".to_owned(),
        latest_version(
            "1.43.0",
            "https://github.com/dokku/dokku-redis/releases/tag/1.43.0",
        ),
    );
    versions.insert(
        "dokku/dokku-letsencrypt".to_owned(),
        latest_version(
            "0.20.4",
            "https://github.com/dokku/dokku-letsencrypt/releases/tag/0.20.4",
        ),
    );
    versions.insert(
        "dokku/dokku".to_owned(),
        latest_version(
            "0.38.34",
            "https://github.com/dokku/dokku/releases/tag/v0.38.34",
        ),
    );
    set_plugin_versions(&mut state, versions);
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins/partials/list")
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains(">Latest<"), "{body}");
    // Redis (1.42.1 installed) is behind the canned latest: badge + link.
    assert!(body.contains("1.43.0"), "redis latest: {body}");
    assert_eq!(
        body.matches("Update available").count(),
        1,
        "only redis is behind by default: {body}"
    );
    assert!(body.contains(r#"href="https://github.com/dokku/dokku-redis/releases/tag/1.43.0""#));
    // Letsencrypt is already at its latest: shown, linked, but no badge.
    assert!(body.contains("0.20.4"), "{body}");
    assert!(
        body.contains(r#"href="https://github.com/dokku/dokku-letsencrypt/releases/tag/0.20.4""#)
    );
    // Plugins with no canned upstream (mongo, mysql, redirect, ...) render
    // the unknown dash.
    assert!(body.contains(r#"title="Latest version unknown""#), "{body}");

    // Core rows share the single dokku/dokku lookup and its changelog link.
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins/partials/list?show_core=on")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("00_dokku-standard"), "{body}");
    assert!(body.contains("0.38.34"), "core latest: {body}");
    assert!(body.contains(r#"href="https://github.com/dokku/dokku/releases/tag/v0.38.34""#));
}

#[tokio::test]
async fn recorded_source_drives_latest_display() {
    let list = format!("{PLUGIN_LIST}  myplugin           1.0.0 enabled    my custom plugin\n");
    let client = MockClient::new().stub(DokkuCommand::PluginList, Ok(DokkuOutput::ok(list)));
    let (mut state, _client, _dir) = test_state_with_shared_client(client).await;
    // Installed earlier through this UI from a fork: the recorded repo wins
    // over the dokku-org convention guess (which has no canned version).
    state
        .plugin_sources
        .put("myplugin", "myorg/dokku-myplugin", 1)
        .await
        .expect("seed source");
    let mut versions = HashMap::new();
    versions.insert(
        "myorg/dokku-myplugin".to_owned(),
        latest_version(
            "2.0.0",
            "https://github.com/myorg/dokku-myplugin/releases/tag/2.0.0",
        ),
    );
    set_plugin_versions(&mut state, versions);
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins/partials/list")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("2.0.0"), "recorded-source latest: {body}");
    assert!(body.contains("Update available"), "{body}");
    assert!(body.contains(r#"href="https://github.com/myorg/dokku-myplugin/releases/tag/2.0.0""#));
}

#[tokio::test]
async fn install_records_sanitised_github_source() {
    let expected = install_call(
        "https://user:tok3n@github.com/myorg/dokku-myplugin.git",
        None,
        None,
    );
    let client = plugins_client().stub(
        expected,
        Ok(DokkuOutput::ok("-----> Plugin myplugin enabled\n")),
    );
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let sources = state.plugin_sources.clone();
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/install",
            format!(
                "csrf_token={csrf}&catalog=&url=https%3A%2F%2Fuser%3Atok3n%40github.com%2Fmyorg%2Fdokku-myplugin.git&name=&committish=&confirmed=on"
            ),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    let events = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");

    // The worker records the sanitised owner/repo on success (before the
    // run's done event); poll briefly in case of scheduling jitter. The
    // credentialed URL's secret never reaches the stored key.
    let mut found = None;
    for _ in 0..100 {
        found = sources.get("myplugin").await.expect("get source");
        if found.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        found,
        PluginRepo::new("myorg", "dokku-myplugin"),
        "recorded source is the credential-free owner/repo"
    );
}

#[tokio::test]
async fn update_refresh_preserves_show_core_filter() {
    let expected = DokkuCommand::PluginUpdate {
        name: "redis".into(),
        committish: None,
    };
    let client = plugins_client().stub(expected, Ok(DokkuOutput::ok("Plugin (redis) updated\n")));
    let (state, _client, _dir) = test_state_with_shared_client(client).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    // htmx: the run fragment's refresh URL keeps the filter.
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/update",
            format!("csrf_token={csrf}&name=redis&committish=&confirmed=on&show_core=on"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(body.contains("data-run-url"), "{body}");
    assert!(
        body.contains(r#"data-refresh="/plugins/partials/list?show_core=on""#),
        "refresh preserves the filter: {body}"
    );
    let events = sse_events(&app, &run_url(&body), &cookie).await;
    assert!(events.contains(r#""ok":true"#), "{events}");

    // No-JS: the redirect back to the page preserves it too — and the shell
    // must actually carry the filter into its initial partial load, not
    // just the redirect URL.
    let resp = test::call_service(
        &app,
        form_request(
            "/plugins/update",
            format!("csrf_token={csrf}&name=redis&committish=&confirmed=on&show_core=on"),
        )
        .cookie(cookie.clone())
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(common::location(&resp), "/plugins?show_core=on");

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/plugins?show_core=on")
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(
        body.contains(r#"hx-get="/plugins/partials/list?show_core=on""#),
        "shell initial load carries the filter: {body}"
    );
}

/// Regression: the step-1 browser forms send no `confirmed` parameter at
/// all (absence means "render the confirm card"). These bodies deliberately
/// omit it — and, for the htmx cases, every other optional field too — so
/// deserialization defaults are exercised exactly as in production. Before
/// the defaults existed, both endpoints 400'd with
/// `missing field \`confirmed\``.
#[tokio::test]
async fn hx_update_without_confirmed_field_renders_confirm_card() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request("/plugins/update", format!("csrf_token={csrf}&name=redis"))
            .cookie(cookie)
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "step 1 must not 400");
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-confirm"), "{body}");
    assert!(body.contains("dokku plugin:update redis"), "{body}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginUpdate { .. })),
        "nothing updates before confirmation"
    );
}

#[tokio::test]
async fn hx_install_without_confirmed_field_renders_confirm_card() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/install",
            format!("csrf_token={csrf}&catalog=mariadb"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "step 1 must not 400");
    let body = get_body(resp).await;
    assert!(body.contains("data-modal-confirm"), "{body}");
    assert!(
        body.contains("dokku plugin:install https://github.com/dokku/dokku-mariadb.git"),
        "{body}"
    );
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginInstall { .. })),
        "nothing installs before confirmation"
    );
}

#[tokio::test]
async fn non_htmx_update_without_confirmed_field_renders_confirm_page() {
    let (state, client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;
    let csrf = plugins_csrf(&app, &cookie).await;

    let resp = test::call_service(
        &app,
        form_request(
            "/plugins/update",
            format!("csrf_token={csrf}&name=redis&committish="),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "step 1 must not 400");
    let body = get_body(resp).await;
    assert!(body.contains("<!doctype html>"), "full page: {body}");
    assert!(body.contains("data-modal-confirm"), "{body}");
    assert!(
        client
            .calls()
            .iter()
            .all(|call| !matches!(call, DokkuCommand::PluginUpdate { .. })),
        "nothing updates before confirmation"
    );
}
