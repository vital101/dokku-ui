mod common;

use actix_web::http::StatusCode;
use actix_web::test;

use common::{
    complete_setup, extract_csrf, form_request, get_body, response_cookie,
    test_state_with_shared_client,
};

use dokku_ui::dokku::{DokkuOutput, MockClient};
use dokku_ui::domain::ServicePlugin;
use dokku_ui::domain::command::DokkuCommand;
use dokku_ui::web::build_app;

const APP_SHOW: &str = include_str!("../templates/apps/show.html");
const APP_LOGS: &str = include_str!("../templates/apps/logs.html");
const PROCESSES_PARTIAL: &str = include_str!("../templates/apps/partials/processes.html");
const CONFIG_EDIT: &str = include_str!("../templates/apps/config_edit.html");
const DELETE_CONFIRM: &str = include_str!("../templates/apps/partials/delete_confirm_modal.html");
const DEPLOY_CONFIRM: &str = include_str!("../templates/apps/partials/deploy_confirm.html");
const DOMAINS_REMOVE_CONFIRM: &str =
    include_str!("../templates/apps/partials/domains_remove_confirm.html");
const DOMAINS_SET_CONFIRM: &str =
    include_str!("../templates/apps/partials/domains_set_confirm.html");
const TLS_CONFIRM: &str = include_str!("../templates/apps/partials/tls_confirm_modal.html");
const BASE_HTML: &str = include_str!("../templates/base.html");
const MODAL_HTML: &str = include_str!("../templates/partials/modal.html");
const WIZARD_REVIEW: &str = include_str!("../templates/apps/wizard/review.html");
const USERS_LIST: &str = include_str!("../templates/users/list.html");
const SERVICE_SHOW: &str = include_str!("../templates/services/show.html");
const SERVICE_LOGS: &str = include_str!("../templates/services/logs.html");
const SERVICE_METRICS: &str = include_str!("../templates/services/metrics.html");
const SERVICE_METRICS_PARTIAL: &str = include_str!("../templates/services/partials/metrics.html");
const SERVICE_DELETE_CONFIRM: &str =
    include_str!("../templates/services/partials/delete_confirm_modal.html");
const SERVICE_LINKS: &str = include_str!("../templates/services/partials/links.html");
const SERVICE_OVERVIEW: &str = include_str!("../templates/services/partials/overview.html");
const SERVICE_UPGRADE_CONFIRM: &str =
    include_str!("../templates/services/partials/upgrade_confirm.html");
const VOLUMES_LIST: &str = include_str!("../templates/volumes/partials/list.html");
const PLUGINS_LIST: &str = include_str!("../templates/plugins/partials/list.html");
const PLUGIN_CONFIRM: &str = include_str!("../templates/plugins/partials/confirm.html");

const REDIS_LIST: &str = include_str!("fixtures/redis_list.txt");
const PLUGIN_LIST: &str = include_str!("fixtures/plugin_list.txt");
const STORAGE_REPORT: &str = include_str!("fixtures/storage_report.txt");

fn app_shell_client() -> MockClient {
    MockClient::new().stub(
        DokkuCommand::AppsList,
        Ok(DokkuOutput::ok("=====> My Apps\nalpha")),
    )
}

fn redis() -> ServicePlugin {
    ServicePlugin::try_from("redis").expect("plugin")
}

fn service_shell_client() -> MockClient {
    MockClient::new().stub(
        DokkuCommand::ServiceList { plugin: redis() },
        Ok(DokkuOutput::ok(REDIS_LIST)),
    )
}

fn wizard_client() -> MockClient {
    MockClient::new().stub(
        DokkuCommand::AppsList,
        Ok(DokkuOutput::ok("=====> My Apps")),
    )
}

fn plugins_client() -> MockClient {
    MockClient::new().stub(DokkuCommand::PluginList, Ok(DokkuOutput::ok(PLUGIN_LIST)))
}

fn volumes_client() -> MockClient {
    MockClient::new()
        .stub(
            DokkuCommand::StorageReport,
            Ok(DokkuOutput::ok(STORAGE_REPORT)),
        )
        .stub(
            DokkuCommand::AppsList,
            Ok(DokkuOutput::ok("=====> My Apps\nalpha\ndokku-ui\nstarwars")),
        )
}

fn hx_form_request(path: &str, body: String) -> actix_web::test::TestRequest {
    form_request(path, body).insert_header(("HX-Request", "true"))
}

async fn get_ok_body<B, E>(
    app: &impl actix_web::dev::Service<
        actix_http::Request,
        Response = actix_web::dev::ServiceResponse<B>,
        Error = E,
    >,
    path: &str,
    cookie: &actix_web::cookie::Cookie<'static>,
) -> String
where
    B: actix_web::body::MessageBody,
    E: std::fmt::Debug,
{
    let resp = test::call_service(
        app,
        test::TestRequest::get()
            .uri(path)
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "GET {path}");
    get_body(resp).await
}

fn count_needles(hay: &str, needle: &str) -> usize {
    hay.matches(needle).count()
}

/// Every `data-action-form` in `template` carries `data-busy-group="{group}"` on
/// its opening tag, so the whole logical group locks together.
fn assert_group_on_every_action_form(template: &str, group: &str) {
    let needle = "data-action-form";
    let mut search_from = 0;
    let mut seen = 0;
    while let Some(off) = template[search_from..].find(needle) {
        let idx = search_from + off;
        let start = template[..idx]
            .rfind("<form")
            .unwrap_or_else(|| panic!("no <form tag before data-action-form in {template}"));
        let end = template[idx..]
            .find('>')
            .unwrap_or_else(|| panic!("unterminated form tag in {template}"))
            + idx;
        let tag = &template[start..=end];
        assert!(
            tag.contains(&format!("data-busy-group=\"{group}\"")),
            "form opening tag missing group {group}: {tag}"
        );
        seen += 1;
        search_from = idx + needle.len();
    }
    assert!(seen > 0, "template has no data-action-form at all");
}

// ---- template scans -------------------------------------------------------

#[tokio::test]
async fn every_app_action_button_wraps_its_label() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let mut files = Vec::new();
    collect_html(&root, &mut files);
    files.sort();
    assert!(
        files.len() > 40,
        "template scan must see the whole tree: {} files",
        files.len()
    );

    let mut app_action_buttons = 0;
    for file in &files {
        let text = std::fs::read_to_string(file).expect("read template");
        let mut search_from = 0;
        while let Some(off) = text[search_from..].find("<button") {
            let start = search_from + off;
            let tag_end = text[start..]
                .find('>')
                .unwrap_or_else(|| panic!("unterminated button tag in {}", file.display()));
            let tag = &text[start..start + tag_end];
            search_from = start + tag_end + 1;
            if !has_class_token(tag, "app-action") {
                continue;
            }
            app_action_buttons += 1;
            let close = text[search_from..]
                .find("</button>")
                .unwrap_or_else(|| panic!("unterminated button in {}", file.display()));
            let inner = &text[search_from..search_from + close];
            assert!(
                inner.contains("app-action-label"),
                "app-action button in {} has no label span: {inner}",
                file.display()
            );
        }
    }
    assert!(
        app_action_buttons >= 72,
        "label scan saw {app_action_buttons} app-action buttons, expected the audited 72+"
    );
}

fn has_class_token(tag: &str, token: &str) -> bool {
    let rest = tag.split("class=\"").nth(1).unwrap_or_default();
    let class = rest.split('"').next().unwrap_or_default();
    class.split_whitespace().any(|c| c == token)
}

fn collect_html(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("templates directory") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_html(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "html") {
            files.push(path);
        }
    }
}

#[tokio::test]
async fn busy_and_action_scripts_load_exactly_once_from_base() {
    assert_eq!(count_needles(BASE_HTML, r#"src="/static/js/busy.js""#), 1);
    assert_eq!(
        count_needles(BASE_HTML, r#"src="/static/js/actions.js""#),
        1,
        "the busy controller is the single global include"
    );
    assert!(
        BASE_HTML.find(r#"src="/static/js/htmx.min.js""#)
            < BASE_HTML.find(r#"src="/static/js/busy.js""#),
        "busy.js must load after htmx in document order"
    );
    assert!(
        BASE_HTML.find(r#"src="/static/js/busy.js""#)
            < BASE_HTML.find(r#"src="/static/js/actions.js""#),
        "actions.js claims job locks from busy.js"
    );
    // The old duplicate include from the modal partial is gone.
    assert!(
        !MODAL_HTML.contains("/static/js/actions.js"),
        "modal.html must not re-include the action script: {MODAL_HTML}"
    );
    assert!(!MODAL_HTML.contains("<script"));
}

#[tokio::test]
async fn standalone_auth_pages_load_the_busy_controller() {
    for template in [SETUP, LOGIN, RESET] {
        assert_eq!(
            count_needles(template, r#"src="/static/js/busy.js""#),
            1,
            "the native submit lock must cover the standalone auth forms"
        );
        assert!(
            !template.contains("<script>"),
            "no inline script in {template}"
        );
    }
}

const SETUP: &str = include_str!("../templates/auth/setup.html");
const LOGIN: &str = include_str!("../templates/auth/login.html");
const RESET: &str = include_str!("../templates/auth/reset.html");

#[tokio::test]
async fn app_page_groups_every_action_form() {
    assert_group_on_every_action_form(APP_SHOW, "app-actions");
    // Toolbar group root renders before the Delete app anchor, so the anchor
    // inherits the group lock.
    assert!(
        group_root_contains_anchor(
            APP_SHOW,
            "app-actions",
            r#"hx-get="/apps/{{ name }}/partials/delete-confirm""#,
        ),
        "delete anchor is not inside the toolbar group root"
    );
    assert_eq!(
        count_needles(APP_SHOW, r#"data-busy-group="app-actions""#),
        5,
        "toolbar div plus four toolbar forms"
    );
}

#[tokio::test]
async fn app_confirm_forms_join_the_app_actions_group() {
    for template in [
        DELETE_CONFIRM,
        DEPLOY_CONFIRM,
        DOMAINS_REMOVE_CONFIRM,
        DOMAINS_SET_CONFIRM,
        TLS_CONFIRM,
    ] {
        assert_group_on_every_action_form(template, "app-actions");
    }
}

#[tokio::test]
async fn config_edit_is_an_htmx_action_form_in_the_app_group() {
    assert_group_on_every_action_form(CONFIG_EDIT, "app-actions");
    assert!(
        CONFIG_EDIT.contains(r#"hx-post="/apps/{{ name }}/config""#),
        "{CONFIG_EDIT}"
    );
    assert!(
        CONFIG_EDIT.contains(r##"hx-target="#modal-content""##),
        "{CONFIG_EDIT}"
    );
    assert!(
        CONFIG_EDIT.contains(r#"method="post" action="/apps/{{ name }}/config""#),
        "the no-JS POST fallback stays intact"
    );
}

#[tokio::test]
async fn tls_anchors_sit_inside_the_app_actions_group() {
    for anchor in [
        "tls/confirm/disable",
        "tls/confirm/revoke",
        "tls/confirm/cleanup",
        "tls/confirm/cron-remove",
    ] {
        assert!(
            group_root_contains_anchor(APP_TLS, "app-actions", anchor),
            "tls confirm anchor {anchor} is not inside an app-actions group root"
        );
    }
    assert_eq!(
        count_needles(APP_TLS, "Remove cron job"),
        2,
        "both conditional remove-cron anchors are in the group"
    );
    assert_eq!(
        count_needles(APP_TLS, r#"data-busy-group="app-actions""#),
        5,
        "TLS card toolbar, set-settings form, cron toolbar, enable form and add-cron form all carry the group"
    );
}

/// True when every occurrence of `needle` sits inside the container opened by the
/// nearest preceding `data-busy-group` tag: the text between them must not close
/// that container with `</div>`, so the group scan sees the anchor.
fn group_root_contains_anchor(template: &str, group: &str, needle: &str) -> bool {
    let root_needle = format!(r#"data-busy-group="{group}""#);
    let mut search_from = 0;
    let mut seen = 0;
    while let Some(off) = template[search_from..].find(needle) {
        seen += 1;
        let idx = search_from + off;
        let Some(root) = template[..idx].rfind(&root_needle) else {
            return false;
        };
        let between = &template[root + root_needle.len()..idx];
        if between.contains("</div>") {
            return false;
        }
        search_from = idx + needle.len();
    }
    // A misspelled/removed needle must fail, not pass vacuously.
    seen > 0
}

const APP_TLS: &str = include_str!("../templates/apps/partials/tls.html");

#[tokio::test]
async fn service_page_groups_every_action_form() {
    assert_group_on_every_action_form(SERVICE_SHOW, "service-actions");
    assert_group_on_every_action_form(SERVICE_DELETE_CONFIRM, "service-actions");
    assert_group_on_every_action_form(SERVICE_LINKS, "service-actions");
    assert_group_on_every_action_form(SERVICE_OVERVIEW, "service-actions");
    assert_group_on_every_action_form(SERVICE_UPGRADE_CONFIRM, "service-actions");

    assert!(
        group_root_contains_anchor(
            SERVICE_SHOW,
            "service-actions",
            r#"hx-get="/services/{{ plugin }}/{{ service }}/partials/delete-confirm""#,
        ),
        "destroy anchor is not inside the toolbar group root"
    );
}

#[tokio::test]
async fn reveal_to_edit_has_its_own_group() {
    // The button sits inside the Upgrade form, so the explicit group on the
    // trigger wins over the form group in busy.js's resolution order.
    assert!(
        SERVICE_OVERVIEW.contains(r#"data-busy-group="upgrade-env-reveal""#),
        "{SERVICE_OVERVIEW}"
    );
}

#[tokio::test]
async fn volume_and_plugin_forms_share_their_page_groups() {
    assert_group_on_every_action_form(VOLUMES_LIST, "volume-actions");
    assert_group_on_every_action_form(PLUGINS_LIST, "plugin-actions");
    assert_group_on_every_action_form(PLUGIN_CONFIRM, "plugin-actions");
}

#[tokio::test]
async fn wizard_review_locks_create_and_start_over_together() {
    assert_group_on_every_action_form(WIZARD_REVIEW, "wizard-actions");
    assert_eq!(
        count_needles(WIZARD_REVIEW, r#"data-busy-group="wizard-actions""#),
        2,
        "Create app form plus Start over form share the group"
    );
}

#[tokio::test]
async fn users_rows_logs_and_metrics_declare_their_groups() {
    assert!(
        USERS_LIST.contains(r#"data-busy-group="user-{{ user.id }}""#),
        "row group must be per user id: {USERS_LIST}"
    );
    assert!(
        APP_LOGS.contains(r#"data-busy-group="log-source""#),
        "{APP_LOGS}"
    );
    // The log-toggle group root is the Pause/Resume button itself, so Clear (a
    // sibling) can never be a member of it: a stream opening in the toggle
    // group never disables Clear.
    assert!(
        APP_LOGS.contains(r#"data-log-toggle data-busy-group="log-toggle""#),
        "the toggle button itself must be the log-toggle group root: {APP_LOGS}"
    );
    assert!(APP_LOGS.contains(r#"src="/static/js/logs.js""#));
    assert!(
        SERVICE_LOGS.contains(r#"data-log-toggle data-busy-group="log-toggle""#),
        "the toggle button itself must be the log-toggle group root: {SERVICE_LOGS}"
    );
    assert!(SERVICE_LOGS.contains(r#"src="/static/js/logs.js""#));
    // Clear is local and instantaneous: it keeps its own group so a stream
    // opening in the toggle group never disables it.
    assert!(
        APP_LOGS.contains(r#"data-log-clear data-busy-group="log-clear""#),
        "{APP_LOGS}"
    );
    assert!(
        SERVICE_LOGS.contains(r#"data-log-clear data-busy-group="log-clear""#),
        "{SERVICE_LOGS}"
    );
    assert!(
        SERVICE_METRICS.contains(r#"data-busy-group="metrics-range""#),
        "{SERVICE_METRICS}"
    );
    assert!(
        SERVICE_METRICS_PARTIAL.contains(r#"data-busy-group="metrics-range""#),
        "{SERVICE_METRICS_PARTIAL}"
    );
}

#[tokio::test]
async fn terminal_open_buttons_keep_the_scale_group_usable() {
    // The Enter buttons sit inside the scale form (group app-actions), so they
    // need their own group: opening the terminal modal must not lock the
    // scale inputs and Apply.
    assert!(
        PROCESSES_PARTIAL.contains(r#"data-busy-group="terminal-open""#),
        "{PROCESSES_PARTIAL}"
    );
}

#[tokio::test]
async fn no_inline_scripts_in_the_group_templates() {
    for template in [
        APP_SHOW,
        APP_LOGS,
        CONFIG_EDIT,
        SERVICE_SHOW,
        SERVICE_LOGS,
        WIZARD_REVIEW,
        USERS_LIST,
    ] {
        assert!(
            !template.contains("<script>"),
            "inline script in {template}"
        );
    }
}

// ---- rendered pages -------------------------------------------------------

#[tokio::test]
async fn app_shell_renders_groups_and_scripts() {
    let (state, _client, _dir) = test_state_with_shared_client(app_shell_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let body = get_ok_body(&app, "/apps/alpha", &cookie).await;
    assert!(
        body.contains(r#"class="flex gap-3" data-busy-group="app-actions""#),
        "toolbar group root: {body}"
    );
    assert!(
        count_needles(&body, r#"data-busy-group="app-actions""#) >= 5,
        "toolbar and forms share the group: {body}"
    );
    assert_eq!(count_needles(&body, r#"src="/static/js/busy.js""#), 1);
    assert_eq!(count_needles(&body, r#"src="/static/js/actions.js""#), 1);
}

#[tokio::test]
async fn modal_less_pages_still_load_the_busy_controller() {
    let (state, _client, _dir) = test_state_with_shared_client(app_shell_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    for path in ["/", "/users", "/keys", "/settings", "/apps/alpha/logs"] {
        let body = get_ok_body(&app, path, &cookie).await;
        assert_eq!(
            count_needles(&body, r#"src="/static/js/busy.js""#),
            1,
            "busy controller on {path}"
        );
        assert_eq!(
            count_needles(&body, r#"src="/static/js/actions.js""#),
            1,
            "action controller on {path}"
        );
    }
}

#[tokio::test]
async fn app_delete_confirm_form_carries_the_group() {
    let (state, _client, _dir) = test_state_with_shared_client(app_shell_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let body = get_ok_body(&app, "/apps/alpha/partials/delete-confirm", &cookie).await;
    assert!(
        body.contains(r#"data-action-form data-busy-group="app-actions""#),
        "{body}"
    );
    assert!(body.contains("app-action-label"), "{body}");
}

#[tokio::test]
async fn service_shell_carries_the_service_actions_group() {
    let (state, _client, _dir) = test_state_with_shared_client(service_shell_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let body = get_ok_body(&app, "/services/redis/candid", &cookie).await;
    assert!(
        body.contains(r#"class="flex flex-wrap gap-3" data-busy-group="service-actions""#),
        "toolbar group root: {body}"
    );
    assert!(
        count_needles(&body, r#"data-busy-group="service-actions""#) >= 4,
        "toolbar and forms share the group: {body}"
    );

    let body = get_ok_body(
        &app,
        "/services/redis/candid/partials/delete-confirm",
        &cookie,
    )
    .await;
    assert!(
        body.contains(r#"data-action-form data-busy-group="service-actions""#),
        "destroy confirm joins the group: {body}"
    );

    let body = get_ok_body(&app, "/services/redis/candid/metrics", &cookie).await;
    assert!(
        body.contains(r#"data-busy-group="metrics-range""#),
        "metrics range group: {body}"
    );

    let body = get_ok_body(&app, "/services/redis/candid/logs", &cookie).await;
    assert!(
        body.contains(r#"data-busy-group="log-toggle""#),
        "log toggle group: {body}"
    );
    assert!(
        body.contains(r#"src="/static/js/logs.js""#),
        "live log script: {body}"
    );
}

#[tokio::test]
async fn volume_forms_share_the_volume_actions_group() {
    let (state, _client, _dir) = test_state_with_shared_client(volumes_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let body = get_ok_body(&app, "/volumes/partials/list", &cookie).await;
    assert!(
        count_needles(&body, r#"data-busy-group="volume-actions""#) >= 2,
        "mount form and unmount forms share the group: {body}"
    );
}

#[tokio::test]
async fn plugin_install_confirm_joins_the_plugin_actions_group() {
    let (state, _client, _dir) = test_state_with_shared_client(plugins_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let list = get_ok_body(&app, "/plugins/partials/list", &cookie).await;
    assert!(
        list.contains(r#"data-action-form data-busy-group="plugin-actions""#),
        "install form: {list}"
    );

    let csrf = extract_csrf(&list);
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/plugins/install",
            format!(
                "csrf_token={csrf}&catalog=&url=https://github.com/dokku-org/dokku-mypluginrepo.git&name=&committish="
            ),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = get_body(resp).await;
    assert!(
        body.contains(r#"data-action-form data-busy-group="plugin-actions""#),
        "confirm card joins the group: {body}"
    );
}

#[tokio::test]
async fn wizard_review_groups_create_and_start_over() {
    let (state, _client, _dir) = test_state_with_shared_client(wizard_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let body = get_ok_body(&app, "/apps/new", &cookie).await;
    let csrf = extract_csrf(&body);
    let resp = test::call_service(
        &app,
        form_request("/apps/new", format!("csrf_token={csrf}&name=alpha"))
            .cookie(cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let cookie = response_cookie(&resp).unwrap_or(cookie);

    let body = get_ok_body(&app, "/apps/new/review", &cookie).await;
    assert_eq!(
        count_needles(&body, r#"data-busy-group="wizard-actions""#),
        2,
        "Create app and Start over share the group: {body}"
    );
    assert!(body.contains(r#"action="/apps/new/execute""#), "{body}");
}

#[tokio::test]
async fn users_rows_share_a_per_user_group() {
    let (state, _client, _dir) = test_state_with_shared_client(app_shell_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let body = get_ok_body(&app, "/users", &cookie).await;
    assert!(
        body.contains(r#"data-busy-group="user-1""#),
        "the seeded admin row carries its own row group: {body}"
    );
}

#[tokio::test]
async fn config_update_htmx_redirects_to_reauth_when_window_expired() {
    let (state, _client, _dir) = test_state_with_shared_client(app_shell_client()).await;
    let app = test::init_service(build_app(state)).await;
    let cookie = complete_setup(&app).await;

    let csrf = extract_csrf(&get_ok_body(&app, "/apps/alpha", &cookie).await);
    let resp = test::call_service(
        &app,
        hx_form_request(
            "/apps/alpha/config",
            format!("csrf_token={csrf}&env=FOO%3Dbar%0A"),
        )
        .cookie(cookie)
        .to_request(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "200 so htmx can swap/redirect"
    );
    let redirect = resp
        .headers()
        .get("HX-Redirect")
        .expect("HX-Redirect for the expired reauth window");
    assert_eq!(
        redirect.to_str().expect("utf8 header"),
        "/reauth?next=/apps/alpha/config/edit"
    );
}
