use std::collections::HashMap;

use actix_session::Session;
use actix_web::{HttpRequest, HttpResponse, web};
use askama::Template;
use serde::Deserialize;

use crate::dokku::{DokkuError, plugin_services, service_linked_apps, service_logs, service_stats};
use crate::domain::AppName;
use crate::domain::Support;
use crate::domain::command::DokkuCommand;
use crate::domain::git::is_valid_image_ref;
use crate::domain::image_tag::{docker_hub_repo, select_tags, split_image_ref};
use crate::domain::job::{JobSpec, ServiceAction as JobServiceAction};
use crate::domain::metrics::{MetricRange, MetricsView, build_metrics_view};
use crate::domain::parse::{LOG_LINES_MAX, LOG_LINES_MIN, clamp_log_lines, parse_service_list};
use crate::domain::redact_line;
use crate::domain::service_create::ServiceCreateOptions;
use crate::domain::service_name::ServiceName;
use crate::domain::service_plugin::ServicePlugin;
use crate::domain::service_upgrade::{
    ServiceUpgradeOptions, crosses_major_version, definition_for_major, definition_major, tag_major,
};
use crate::domain::types::ServiceInfo;
use crate::error::AppError;
use crate::storage::metrics::SqliteMetrics;
use crate::storage::runs::{NewRun, RunOutcome, TargetKind};
use crate::storage::snapshots::now_ms;
use crate::web::csrf_form::{CsrfForm, ensure_csrf};
use crate::web::flash::{FlashLevel, FlashMessage, set_flash, take_flash};
use crate::web::fragments::{
    RunCompletion, RunRefresh, RunRequest, current_user, enqueue_action_run, error_fragment,
    is_htmx, modal_error, reauth_valid_here, run_synchronously, start_action_run,
};
use crate::web::render::{render, see_other};
use crate::web::state::AppState;

#[derive(Template)]
#[template(path = "services/list.html")]
struct ListPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    plugin: ServicePlugin,
    can_manage: bool,
}

#[derive(Template)]
#[template(path = "services/partials/list.html")]
struct ListPartial {
    plugin: ServicePlugin,
    services: Vec<ServiceInfo>,
    can_manage: bool,
}

#[derive(Template)]
#[template(path = "partials/service_nav.html")]
struct ServiceNavPartial {
    plugins: Vec<ServicePlugin>,
}

#[derive(Template)]
#[template(path = "services/new.html")]
struct NewFormPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    plugin: ServicePlugin,
}

#[derive(Template)]
#[template(path = "services/show.html")]
struct ShowPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    plugin: ServicePlugin,
    service: &'a str,
    active_tab: &'static str,
    can_manage: bool,
}

#[derive(Template)]
#[template(path = "services/links.html")]
struct LinksPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    plugin: ServicePlugin,
    service: &'a str,
    active_tab: &'static str,
}

#[derive(Template)]
#[template(path = "services/logs.html")]
struct LogsPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    plugin: ServicePlugin,
    service: &'a str,
    active_tab: &'static str,
    line_count: u32,
    min_lines: u32,
    max_lines: u32,
}

#[derive(Template)]
#[template(path = "services/partials/overview.html")]
struct OverviewPartial<'a> {
    plugin: ServicePlugin,
    service: &'a str,
    csrf_token: &'a str,
    info: ServiceInfo,
    can_manage: bool,
    supports_upgrade: bool,
    /// Whether the upgrade card may offer `--restart-apps`: false on the 1.x
    /// bash generation, whose implementation calls the long-gone `ps_stop`
    /// helper (the flag aborts the upgrade whenever a linked app exists).
    supports_restart_apps: bool,
    /// Whether omitting `--custom-env`/`--config-options` keeps the current
    /// values (2.x) instead of clearing them (1.x); drives the card's copy.
    preserves_settings: bool,
    upgrade_image: String,
    upgrade_tag: String,
    /// A UI-recorded row exists (distinguishes UI-managed from CLI-created).
    stored_env_present: bool,
    /// The stored env is non-empty, so the card masks it behind re-auth.
    has_stored_env: bool,
    /// Number of `;`-separated assignments in the stored env, so the masked
    /// field can say how much is stored without leaking any of it.
    stored_env_count: usize,
}

#[derive(Template)]
#[template(path = "services/partials/upgrade_tags.html")]
struct UpgradeTagsPartial {
    current: String,
    tags: Vec<String>,
    tags_available: bool,
}

#[derive(Template)]
#[template(path = "services/partials/upgrade_env.html")]
struct UpgradeEnvPartial {
    custom_env: String,
}

struct UpgradeHiddenField {
    name: &'static str,
    value: String,
}

/// Everything the cross-major upgrade confirm step shows. Shared by the htmx
/// modal fragment and the no-JS full page (which includes the same partial).
struct UpgradeConfirmView {
    csrf_token: String,
    plugin: ServicePlugin,
    service: String,
    title: String,
    current_definition: String,
    target_definition: String,
    current_version: String,
    target_version: String,
    /// The exact argv the job will run, credentials redacted.
    preview: Vec<String>,
    warnings: Vec<String>,
    fields: Vec<UpgradeHiddenField>,
}

#[derive(Template)]
#[template(path = "services/partials/upgrade_confirm.html")]
struct UpgradeConfirmPartial {
    v: UpgradeConfirmView,
}

#[derive(Template)]
#[template(path = "services/upgrade_confirm.html")]
struct UpgradeConfirmPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    plugin: ServicePlugin,
    service: &'a str,
    active_tab: &'static str,
    v: UpgradeConfirmView,
}

#[derive(Template)]
#[template(path = "services/partials/dsn_revealed.html")]
struct DsnRevealedPartial {
    dsn: String,
}

#[derive(Template)]
#[template(path = "services/partials/links.html")]
struct LinksPartial<'a> {
    plugin: ServicePlugin,
    service: &'a str,
    csrf_token: &'a str,
    links: Vec<String>,
    available_apps: Vec<String>,
    can_manage: bool,
}

#[derive(Template)]
#[template(path = "services/partials/logs.html")]
struct LogsPartial {
    lines: Vec<String>,
}

#[derive(Template)]
#[template(path = "services/partials/stats.html")]
struct StatsPartial {
    not_running: bool,
    memory_used_label: String,
    memory_detail_label: String,
    memory_percent: Option<u32>,
    cpu_percent_label: String,
    cpu_total_label: String,
    data_label: String,
    fs_used_label: String,
    fs_total_label: String,
    fs_avail_label: String,
    fs_percent: Option<u32>,
}

impl StatsPartial {
    /// Placeholder values for the not-running state; the template only reads
    /// `not_running` in that branch.
    fn unavailable() -> Self {
        Self {
            not_running: true,
            memory_used_label: "—".into(),
            memory_detail_label: "—".into(),
            memory_percent: None,
            cpu_percent_label: "—".into(),
            cpu_total_label: "—".into(),
            data_label: "—".into(),
            fs_used_label: "—".into(),
            fs_total_label: "—".into(),
            fs_avail_label: "—".into(),
            fs_percent: None,
        }
    }
}

#[derive(Template)]
#[template(path = "services/metrics.html")]
struct MetricsPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    plugin: ServicePlugin,
    service: &'a str,
    active_tab: &'static str,
    range: MetricRange,
    ranges: &'static [MetricRange],
}

#[derive(Template)]
#[template(path = "services/partials/metrics.html")]
struct MetricsPartial<'a> {
    plugin: ServicePlugin,
    service: &'a str,
    range: MetricRange,
    ranges: &'static [MetricRange],
    charts: Vec<crate::domain::metrics::ChartView>,
    empty: bool,
}

#[derive(Deserialize)]
pub(super) struct MetricsQuery {
    range: Option<String>,
}

#[derive(Template)]
#[template(path = "services/delete_confirm.html")]
struct DeleteConfirmPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    plugin: ServicePlugin,
    service: &'a str,
}

#[derive(Template)]
#[template(path = "services/partials/delete_confirm_modal.html")]
struct DeleteConfirmModalPartial<'a> {
    plugin: ServicePlugin,
    service: &'a str,
    csrf_token: &'a str,
}

/// Rejects `{plugin}` URL segments that are not supported service plugins.
fn plugin_from_slug(raw: &str) -> Result<ServicePlugin, AppError> {
    ServicePlugin::try_from(raw).map_err(|_| AppError::NotFound)
}

/// Rejects `{service}` URL segments that cannot be service names.
fn service_from_slug(raw: &str) -> Result<ServiceName, AppError> {
    ServiceName::try_from(raw).map_err(|_| AppError::NotFound)
}

fn detail_url(plugin: ServicePlugin, service: &ServiceName) -> String {
    format!("/services/{plugin}/{service}")
}

/// 404s a service the plugin does not list, so full detail pages mirror the
/// unknown-app behavior.
async fn ensure_service_exists(
    state: &AppState,
    plugin: ServicePlugin,
    service: &ServiceName,
) -> Result<(), AppError> {
    let output = state
        .dokku
        .exec(&DokkuCommand::ServiceList { plugin })
        .await?;
    if parse_service_list(&output.stdout)
        .iter()
        .any(|name| name == service.as_str())
    {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

/// Everything the service detail shells need: validated plugin/service, the
/// session user, and a CSRF token.
pub(super) struct DetailContext {
    pub(super) plugin: ServicePlugin,
    pub(super) service: ServiceName,
    pub(super) email: String,
    pub(super) csrf_token: String,
    pub(super) flash: Option<FlashMessage>,
    pub(super) can_manage: bool,
}

pub(super) async fn detail_context(
    state: &AppState,
    session: &Session,
    raw_plugin: &str,
    raw_service: &str,
) -> Result<DetailContext, AppError> {
    let plugin = plugin_from_slug(raw_plugin)?;
    let service = service_from_slug(raw_service)?;
    let user = current_user(state, session).await?;
    ensure_service_exists(state, plugin, &service).await?;
    let csrf_token = ensure_csrf(session).await?;
    let flash = take_flash(session);
    Ok(DetailContext {
        plugin,
        service,
        email: user.email,
        csrf_token,
        flash,
        can_manage: user.role.can_manage_apps(),
    })
}

pub async fn index(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<String>,
) -> Result<HttpResponse, AppError> {
    let plugin = plugin_from_slug(&path.into_inner())?;
    let user = current_user(&state, &session).await?;
    let csrf_token = ensure_csrf(&session).await?;
    let flash = take_flash(&session);

    render(&ListPage {
        email: &user.email,
        csrf_token: &csrf_token,
        flash: flash.as_ref(),
        plugin,
        can_manage: user.role.can_manage_apps(),
    })
}

pub async fn list_partial(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<String>,
) -> Result<HttpResponse, AppError> {
    let plugin = plugin_from_slug(&path.into_inner())?;
    let user = current_user(&state, &session).await?;

    let retry_url = format!("/services/{plugin}/partials/list");
    let generation = state.capabilities.plugin_generation(plugin.as_str()).await;
    match plugin_services(&*state.dokku, plugin, generation).await {
        Ok(services) => render(&ListPartial {
            plugin,
            services,
            can_manage: user.role.can_manage_apps(),
        }),
        Err(err) => error_fragment(&retry_url, &err.to_string()),
    }
}

/// Sidebar fragment: renders links only for service plugins the host actually
/// has installed. A failed probe degrades to the full catalog rather than
/// hiding services.
pub async fn service_nav(
    state: web::Data<AppState>,
    session: Session,
) -> Result<HttpResponse, AppError> {
    current_user(&state, &session).await?;

    let plugins: Vec<ServicePlugin> = match state.capabilities.ensure_loaded().await {
        Ok(capabilities) => ServicePlugin::all()
            .filter(|plugin| {
                !matches!(
                    capabilities.supports_plugin(plugin.as_str()),
                    Support::PluginMissing { .. }
                )
            })
            .collect(),
        Err(err) => {
            tracing::warn!(error = %err, "capability probe failed; showing every service plugin");
            ServicePlugin::all().collect()
        }
    };
    render(&ServiceNavPartial { plugins })
}

pub async fn new_form(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<String>,
) -> Result<HttpResponse, AppError> {
    let plugin = plugin_from_slug(&path.into_inner())?;
    let user = current_user(&state, &session).await?;
    if !user.role.can_manage_apps() {
        set_flash(
            &session,
            FlashLevel::Error,
            "Your role does not allow creating services.",
        );
        return Ok(see_other(&format!("/services/{plugin}")));
    }
    let csrf_token = ensure_csrf(&session).await?;
    let flash = take_flash(&session);

    render(&NewFormPage {
        email: &user.email,
        csrf_token: &csrf_token,
        flash: flash.as_ref(),
        plugin,
    })
}

#[derive(Deserialize)]
pub struct CreateForm {
    name: String,
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    image_version: Option<String>,
    #[serde(default)]
    custom_env: Option<String>,
    #[serde(default)]
    config_options: Option<String>,
}

pub async fn create(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<String>,
    form: CsrfForm<CreateForm>,
) -> Result<HttpResponse, AppError> {
    let plugin = plugin_from_slug(&path.into_inner())?;
    let form = form.0;
    let name = form.name.trim().to_owned();

    let fail = |message: String| {
        if is_htmx(&req) {
            modal_error(message)
        } else {
            set_flash(&session, FlashLevel::Error, message);
            Ok(see_other(&format!("/services/{plugin}/new")))
        }
    };

    let service = match ServiceName::try_from(name.as_str()) {
        Ok(service) => service,
        Err(err) => return fail(format!("Invalid service name: {err}")),
    };

    let options = match ServiceCreateOptions::parse(
        form.image.as_deref(),
        form.image_version.as_deref(),
        form.custom_env.as_deref(),
        form.config_options.as_deref(),
    ) {
        Ok(options) => options,
        Err(err) => return fail(err.to_string()),
    };
    let redactions = options.redaction_fragments();
    let redirect_to = detail_url(plugin, &service);
    // The worker records this after a successful job. The synchronous no-JS
    // path bypasses the worker, so capture what it must record on success.
    let applied_env = options.custom_env.clone().unwrap_or_default();
    let service_key = service.as_str().to_owned();

    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: service.as_str().to_owned(),
                operation: "service.create".to_owned(),
                target_kind: TargetKind::Service,
                title: format!("Creating {service}…"),
                plan: vec![JobSpec::ServiceCreate {
                    plugin: plugin.as_str().to_owned(),
                    service: service.as_str().to_owned(),
                    options,
                }],
                completion: RunCompletion {
                    success_message: format!("Service '{name}' created."),
                    redirect: Some(redirect_to),
                    refresh: RunRefresh::None,
                },
                redactions,
                refresh_url: None,
            },
        )
        .await;
    }

    match run_synchronously(
        &state,
        &session,
        &name,
        "service.create",
        TargetKind::Service,
        DokkuCommand::ServiceCreate {
            plugin,
            service,
            options,
        },
        &format!("Service '{name}' created."),
        &redactions,
    )
    .await
    {
        Ok(_) => {
            if let Err(err) = state
                .service_image_config
                .put(plugin.as_str(), &service_key, &applied_env)
                .await
            {
                tracing::warn!(error = %err, "failed to record service custom env");
            }
            set_flash(
                &session,
                FlashLevel::Success,
                format!("Service '{name}' created."),
            );
            Ok(see_other(&redirect_to))
        }
        Err(err) => {
            set_flash(
                &session,
                FlashLevel::Error,
                format!("Failed to create service: {err}"),
            );
            Ok(see_other(&format!("/services/{plugin}/new")))
        }
    }
}

pub async fn show(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let ctx = detail_context(&state, &session, &raw_plugin, &raw_service).await?;

    render(&ShowPage {
        email: &ctx.email,
        csrf_token: &ctx.csrf_token,
        flash: ctx.flash.as_ref(),
        plugin: ctx.plugin,
        service: ctx.service.as_str(),
        active_tab: "overview",
        can_manage: ctx.can_manage,
    })
}

pub async fn links_page(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let ctx = detail_context(&state, &session, &raw_plugin, &raw_service).await?;

    render(&LinksPage {
        email: &ctx.email,
        csrf_token: &ctx.csrf_token,
        flash: ctx.flash.as_ref(),
        plugin: ctx.plugin,
        service: ctx.service.as_str(),
        active_tab: "links",
    })
}

pub async fn logs_page(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
    query: web::Query<HashMap<String, String>>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let ctx = detail_context(&state, &session, &raw_plugin, &raw_service).await?;
    let line_count = clamp_log_lines(query.get("lines").map(String::as_str));

    render(&LogsPage {
        email: &ctx.email,
        csrf_token: &ctx.csrf_token,
        flash: ctx.flash.as_ref(),
        plugin: ctx.plugin,
        service: ctx.service.as_str(),
        active_tab: "logs",
        line_count,
        min_lines: LOG_LINES_MIN,
        max_lines: LOG_LINES_MAX,
    })
}

pub async fn overview_partial(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    let user = current_user(&state, &session).await?;

    let retry_url = format!("/services/{plugin}/{service}/partials/overview");
    let generation = state.capabilities.plugin_generation(plugin.as_str()).await;
    match crate::dokku::service_info(&*state.dokku, plugin.as_str(), service.as_str(), generation)
        .await
    {
        Ok(Some(info)) => {
            let (upgrade_image, upgrade_tag) = split_image_ref(&info.version);
            let upgrade_tag = upgrade_tag.unwrap_or_default();
            let stored_env = state
                .service_image_config
                .get(plugin.as_str(), service.as_str())
                .await
                .ok()
                .flatten();
            // The 2.x generation reports the custom env back, so a service
            // configured outside this UI is adopted on first view instead of
            // showing the "no custom env recorded" caution forever.
            let stored_env = match stored_env {
                Some(env) => Some(env),
                None => match info.custom_env.as_deref().filter(|env| !env.is_empty()) {
                    Some(env) => {
                        let _ = state
                            .service_image_config
                            .put(plugin.as_str(), service.as_str(), env)
                            .await;
                        Some(env.to_owned())
                    }
                    None => None,
                },
            };
            let stored_env_present = stored_env.is_some();
            let has_stored_env = stored_env.as_deref().is_some_and(|env| !env.is_empty());
            let stored_env_count = stored_env
                .as_deref()
                .map(|env| env.split(';').filter(|kv| !kv.trim().is_empty()).count())
                .unwrap_or(0);
            let csrf_token = ensure_csrf(&session).await?;
            render(&OverviewPartial {
                plugin,
                service: service.as_str(),
                csrf_token: &csrf_token,
                info,
                can_manage: user.role.can_manage_apps(),
                supports_upgrade: plugin.supports_upgrade(),
                supports_restart_apps: generation.supports_restart_apps(),
                preserves_settings: generation.preserves_unset_settings(),
                upgrade_image,
                upgrade_tag,
                stored_env_present,
                has_stored_env,
                stored_env_count,
            })
        }
        Ok(None) => error_fragment(
            &retry_url,
            &format!("Service '{service}' was not found — it may have been destroyed."),
        ),
        Err(err) => error_fragment(&retry_url, &err.to_string()),
    }
}

#[derive(Deserialize)]
pub struct UpgradeTagsQuery {
    #[serde(default)]
    image: String,
    #[serde(default)]
    current: String,
}

fn is_safe_tag(value: &str) -> bool {
    value.len() <= 128
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn upgrade_tags_fallback(
    current: &str,
    tags: Vec<String>,
    available: bool,
) -> Result<HttpResponse, AppError> {
    render(&UpgradeTagsPartial {
        current: current.to_owned(),
        tags,
        tags_available: available,
    })
}

/// Lazily loads the Docker Hub tag list for the upgrade selector. The overview
/// renders the current tag as a text input first, so an unreachable Docker Hub
/// (or a slow refresh) never blocks the card or leaves the form without a
/// submittable value.
pub async fn upgrade_tags_partial(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
    query: web::Query<UpgradeTagsQuery>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let _service = service_from_slug(&raw_service)?;
    let user = current_user(&state, &session).await?;
    if !plugin.supports_upgrade() || !user.role.can_manage_apps() {
        return Ok(HttpResponse::Forbidden().finish());
    }
    // The GET parameters only shape the display; the upgrade form re-validates
    // everything it submits before enqueuing a job.
    let current = if is_safe_tag(&query.current) {
        query.current.as_str()
    } else {
        ""
    };
    if !is_valid_image_ref(&query.image) {
        return upgrade_tags_fallback(current, Vec::new(), false);
    }
    match state.image_tags.tags(&docker_hub_repo(&query.image)).await {
        Ok(raw) if !raw.is_empty() => {
            let tags = select_tags(&raw, Some(current), 150);
            let available = tags.iter().any(|tag| tag != current);
            upgrade_tags_fallback(current, tags, available)
        }
        _ => upgrade_tags_fallback(current, Vec::new(), false),
    }
}

/// Reveals the stored custom env under re-auth, mirroring the app-config
/// reveal. The overview never receives the value; this response is marked
/// `no-store` and records an audit entry.
pub async fn reveal_image_env(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    _form: CsrfForm<ActionForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    let user = current_user(&state, &session).await?;
    if !user.role.can_manage_apps() {
        return Ok(HttpResponse::Forbidden().finish());
    }
    if !reauth_valid_here(&session) {
        let next = detail_url(plugin, &service);
        if is_htmx(&req) {
            // A full-page redirect: swapping the reauth form into the env
            // field would leave the upgrade form unusable.
            return Ok(HttpResponse::Ok()
                .insert_header(("HX-Redirect", format!("/reauth?next={next}")))
                .finish());
        }
        return Ok(see_other(&format!("/reauth?next={next}")));
    }
    let custom_env = state
        .service_image_config
        .get(plugin.as_str(), service.as_str())
        .await?
        .unwrap_or_default();
    record_image_env_reveal(&state, &session, service.as_str()).await;
    let mut response = render(&UpgradeEnvPartial { custom_env })?;
    response.headers_mut().insert(
        actix_web::http::header::CACHE_CONTROL,
        actix_web::http::header::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

/// Records a `service.image-env.reveal` audit entry (best-effort, no lines).
async fn record_image_env_reveal(state: &AppState, session: &Session, service: &str) {
    let actor = current_user(state, session)
        .await
        .map(|user| crate::storage::runs::Actor {
            user_id: Some(user.id),
            email: Some(user.email),
        })
        .unwrap_or(crate::storage::runs::Actor {
            user_id: None,
            email: None,
        });
    if let Ok(run_id) = state
        .action_runs
        .insert_with(&NewRun {
            subject: service.to_owned(),
            operation: "service.image-env.reveal".to_owned(),
            target_kind: TargetKind::Service,
            actor,
            parent_run_id: None,
        })
        .await
    {
        let _ = state
            .action_runs
            .finish(
                &run_id,
                &RunOutcome {
                    ok: true,
                    message: "Stored custom env revealed.".to_owned(),
                    redirect: None,
                },
            )
            .await;
    }
}

#[derive(Deserialize)]
pub struct UpgradeForm {
    #[serde(default)]
    image: String,
    #[serde(default)]
    image_version: String,
    #[serde(default)]
    custom_env: String,
    /// `stored` reuses the server-side value (the overview masks it);
    /// `replace` uses the submitted field (revealed/edited).
    #[serde(default = "default_env_mode")]
    env_mode: String,
    #[serde(default)]
    config_options: String,
    /// Checkbox: present when checked.
    #[serde(default)]
    restart_apps: Option<String>,
    #[serde(default)]
    shm_size: String,
    #[serde(default)]
    initial_network: String,
    #[serde(default)]
    post_create_network: String,
    #[serde(default)]
    post_start_network: String,
    /// Current datastore definition from the 2.x info report (`postgres-16`);
    /// empty on the 1.x generation, which has no definition line.
    #[serde(default)]
    current_definition: String,
    /// Current image tag, used as the major fallback when `definition` is
    /// unavailable.
    #[serde(default)]
    current_image_version: String,
    /// Set by the cross-major confirm step. Without it the first submit only
    /// renders the confirm view and enqueues nothing.
    #[serde(default)]
    confirmed: String,
}

fn opt(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}

fn default_env_mode() -> String {
    "replace".to_owned()
}

fn is_confirmed(value: &str) -> bool {
    matches!(value, "on" | "true" | "1")
}

/// Labels for the confirm/refusal copy. The 2.x report names the exact
/// definition; the 1.x fallback derives one from the tag major.
fn upgrade_definition_labels(
    plugin: ServicePlugin,
    current_definition: &str,
    current_tag: &str,
    target_tag: &str,
) -> (String, String) {
    let target_major = tag_major(target_tag);
    let current = if current_definition.trim().is_empty() {
        definition_major(current_definition)
            .or_else(|| tag_major(current_tag))
            .map(|major| format!("{plugin}-{major}"))
            .unwrap_or_else(|| "the current definition".to_owned())
    } else {
        current_definition.trim().to_owned()
    };
    let target = target_major
        .map(|major| definition_for_major(current_definition, major))
        .map(|definition| {
            if definition.starts_with(plugin.as_str()) {
                definition
            } else {
                format!("{plugin}-{definition}")
            }
        })
        .unwrap_or_else(|| "the target definition".to_owned());
    (current, target)
}

/// Builds the confirm view. The options already carry the forced
/// `--restart-apps` and capability-gated `--force`.
fn upgrade_confirm_view(
    csrf_token: String,
    plugin: ServicePlugin,
    service: &ServiceName,
    form: &UpgradeForm,
    options: &ServiceUpgradeOptions,
) -> UpgradeConfirmView {
    let (current_definition, target_definition) = upgrade_definition_labels(
        plugin,
        &form.current_definition,
        &form.current_image_version,
        &form.image_version,
    );
    let argv = DokkuCommand::ServiceUpgrade {
        plugin,
        service: service.clone(),
        options: options.clone(),
    }
    .argv()
    .join(" ");
    let preview = vec![redact_line(&argv, &options.redaction_fragments())];
    let mut warnings = vec![format!(
        "Linked Dokku apps are stopped while the data is copied from {current_definition} to {target_definition}. Stop any other writer first: exposed clients, cron jobs, and apps outside Dokku are not stopped by `--restart-apps`."
    )];
    warnings.push(
        "If the data cannot be migrated in place, it is exported and imported. Reserve free disk for the dump and the new cluster on top of the old data — plan for roughly twice the database size."
            .to_owned(),
    );
    warnings.push(
        "Take a tested backup first. The kept-aside old data is a rollback aid, not a substitute for a backup."
            .to_owned(),
    );
    warnings.push(format!(
        "The old data is kept beside the service until `dokku {plugin}:upgrade-cleanup {service}` is run. Do not run cleanup until the new version is verified."
    ));
    warnings.push(
        "If the migration fails, the plugin tries to put the service back on its current version; the run log says whether the rollback succeeded."
            .to_owned(),
    );

    let mut fields = vec![
        UpgradeHiddenField {
            name: "image",
            value: form.image.clone(),
        },
        UpgradeHiddenField {
            name: "image_version",
            value: form.image_version.clone(),
        },
        UpgradeHiddenField {
            name: "custom_env",
            value: form.custom_env.clone(),
        },
        UpgradeHiddenField {
            name: "env_mode",
            value: form.env_mode.clone(),
        },
        UpgradeHiddenField {
            name: "config_options",
            value: form.config_options.clone(),
        },
        UpgradeHiddenField {
            name: "shm_size",
            value: form.shm_size.clone(),
        },
        UpgradeHiddenField {
            name: "initial_network",
            value: form.initial_network.clone(),
        },
        UpgradeHiddenField {
            name: "post_create_network",
            value: form.post_create_network.clone(),
        },
        UpgradeHiddenField {
            name: "post_start_network",
            value: form.post_start_network.clone(),
        },
        UpgradeHiddenField {
            name: "current_definition",
            value: form.current_definition.clone(),
        },
        UpgradeHiddenField {
            name: "current_image_version",
            value: form.current_image_version.clone(),
        },
    ];
    if form.restart_apps.is_some() {
        fields.push(UpgradeHiddenField {
            name: "restart_apps",
            value: "on".to_owned(),
        });
    }

    UpgradeConfirmView {
        csrf_token,
        plugin,
        service: service.as_str().to_owned(),
        title: format!("Upgrade {service} across major versions?"),
        current_definition,
        target_definition,
        current_version: form.current_image_version.clone(),
        target_version: form.image_version.clone(),
        preview,
        warnings,
        fields,
    }
}

/// Renders the cross-major confirm step: the htmx modal fragment or the no-JS
/// full page. The response can echo a revealed custom env, so it is no-store.
async fn upgrade_confirm_response(
    state: &AppState,
    session: &Session,
    req: &HttpRequest,
    plugin: ServicePlugin,
    service: &ServiceName,
    view: UpgradeConfirmView,
) -> Result<HttpResponse, AppError> {
    let mut response = if is_htmx(req) {
        render(&UpgradeConfirmPartial { v: view })?
    } else {
        let user = current_user(state, session).await?;
        let flash = take_flash(session);
        let page_csrf = view.csrf_token.clone();
        render(&UpgradeConfirmPage {
            email: &user.email,
            csrf_token: &page_csrf,
            flash: flash.as_ref(),
            plugin,
            service: service.as_str(),
            active_tab: "overview",
            v: view,
        })?
    };
    response.headers_mut().insert(
        actix_web::http::header::CACHE_CONTROL,
        actix_web::http::header::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

/// Upgrades a service's image/version and re-applies env + config options.
/// The installed plugin generation clears custom env and config options when
/// the matching flags are omitted, so the form always resubmits them.
pub async fn upgrade(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    form: CsrfForm<UpgradeForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    if !plugin.supports_upgrade() {
        let message = format!("{plugin}:upgrade is not available for this plugin generation.");
        if is_htmx(&req) {
            return modal_error(message);
        }
        set_flash(&session, FlashLevel::Error, message);
        return Ok(see_other(&detail_url(plugin, &service)));
    }
    let form = form.0;
    // The overview masks a stored env, so `stored` mode reuses it server-side
    // rather than round-tripping the secret through the browser.
    let custom_env = if form.env_mode == "stored" {
        state
            .service_image_config
            .get(plugin.as_str(), service.as_str())
            .await
            .ok()
            .flatten()
            .filter(|env| !env.is_empty())
    } else {
        opt(&form.custom_env).map(str::to_owned)
    };
    // `--restart-apps` is only offered on the 2.x dokku-datastore generation:
    // the 1.x bash implementation calls the `ps_stop` helper that the Go `ps`
    // core plugin no longer provides, aborting the upgrade whenever a linked
    // app exists. The checkbox is hidden there too; ignore it if it arrives.
    let generation = state.capabilities.plugin_generation(plugin.as_str()).await;
    // A move between major definitions (postgres-16 -> postgres-19) copies
    // data, which the 2.x CLI refuses without `--restart-apps`. The 1.x bash
    // plugin has no migration path at all, so refuse that before touching the
    // host rather than recreate the container against the wrong data dir.
    let crosses_major = plugin.splits_by_major()
        && crosses_major_version(
            &form.current_definition,
            &form.current_image_version,
            &form.image_version,
        );
    if crosses_major && !generation.supports_restart_apps() {
        let (current, target) = upgrade_definition_labels(
            plugin,
            &form.current_definition,
            &form.current_image_version,
            &form.image_version,
        );
        let message = format!(
            "This host runs the 1.x {plugin} plugin, which cannot migrate data between major versions. Moving {service} from {current} to {target} would recreate the container on the new major against the old data directory and fail to start. Upgrade the plugin to the 2.x dokku-datastore generation first."
        );
        if is_htmx(&req) {
            return modal_error(message);
        }
        set_flash(&session, FlashLevel::Error, message);
        return Ok(see_other(&detail_url(plugin, &service)));
    }
    let restart_apps =
        generation.supports_restart_apps() && (form.restart_apps.is_some() || crosses_major);
    // `--force` lets the non-interactive SSH run export/import data that has
    // no in-place migration (postgres-19 today). Only send it when the host's
    // upgrade help advertises it; the older 2.x binary auto-exports instead.
    let force = crosses_major
        && generation.supports_restart_apps()
        && state
            .capabilities
            .supports_upgrade_force(plugin.as_str())
            .await;
    let options = match ServiceUpgradeOptions::parse(
        opt(&form.image),
        opt(&form.image_version),
        custom_env.as_deref(),
        opt(&form.config_options),
        restart_apps,
        force,
        opt(&form.shm_size),
        opt(&form.initial_network),
        opt(&form.post_create_network),
        opt(&form.post_start_network),
    ) {
        Ok(options) => options,
        Err(err) => {
            let message = err.to_string();
            if is_htmx(&req) {
                return modal_error(message);
            }
            set_flash(&session, FlashLevel::Error, message);
            return Ok(see_other(&detail_url(plugin, &service)));
        }
    };
    // Cross-major upgrades get a two-step confirm: the first submit shows the
    // exact argv and the downtime/data-copy warnings, and only a re-post with
    // `confirmed=on` enqueues the job.
    if crosses_major && !is_confirmed(&form.confirmed) {
        let csrf_token = ensure_csrf(&session).await?;
        let view = upgrade_confirm_view(csrf_token, plugin, &service, &form, &options);
        return upgrade_confirm_response(&state, &session, &req, plugin, &service, view).await;
    }
    let redactions = options.redaction_fragments();
    let refresh_url = format!("/services/{plugin}/{service}/partials/overview");
    let completion = RunCompletion {
        success_message: format!("Image upgraded for '{service}'."),
        redirect: None,
        refresh: RunRefresh::None,
    };
    let plan = vec![JobSpec::ServiceUpgrade {
        plugin: plugin.as_str().to_owned(),
        service: service.as_str().to_owned(),
        options,
    }];
    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: service.as_str().to_owned(),
                operation: "service.upgrade".to_owned(),
                target_kind: TargetKind::Service,
                title: format!("Upgrading {service}…"),
                plan,
                completion,
                redactions,
                refresh_url: Some(refresh_url),
            },
        )
        .await;
    }
    let _ = enqueue_action_run(
        &state,
        &session,
        service.as_str(),
        "service.upgrade",
        TargetKind::Service,
        &plan,
        &completion,
        &redactions,
    )
    .await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Queued: upgrade image for {service}."),
    );
    Ok(see_other(&detail_url(plugin, &service)))
}

/// Reveals the service's connection string under re-auth, marked `no-store`,
/// and records a `service.dsn.reveal` audit entry. Without a valid re-auth
/// window the user is sent through `/reauth` first.
pub async fn dsn_reveal(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
    _form: CsrfForm<super::apps::ActionForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    current_user(&state, &session).await?;
    let retry_url = format!("/services/{plugin}/{service}/partials/overview");
    if !reauth_valid_here(&session) {
        return Ok(see_other(&format!(
            "/reauth?next=/services/{plugin}/{service}"
        )));
    }
    let info = {
        let generation = state.capabilities.plugin_generation(plugin.as_str()).await;
        match crate::dokku::service_info(
            &*state.dokku,
            plugin.as_str(),
            service.as_str(),
            generation,
        )
        .await
        {
            Ok(Some(info)) => info,
            Ok(None) => {
                return error_fragment(&retry_url, "The service was not found.");
            }
            Err(err) => return error_fragment(&retry_url, &err.to_string()),
        }
    };
    let Some(dsn) = info.dsn else {
        return error_fragment(
            &retry_url,
            "No connection string was reported for this service.",
        );
    };
    record_dsn_reveal(&state, &session, service.as_str()).await;
    let mut response = render(&DsnRevealedPartial { dsn })?;
    response.headers_mut().insert(
        actix_web::http::header::CACHE_CONTROL,
        actix_web::http::header::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

/// Best-effort `service.dsn.reveal` audit entry (no lines; the DSN itself
/// never reaches the audit trail).
async fn record_dsn_reveal(state: &AppState, session: &Session, service: &str) {
    let actor = crate::web::fragments::current_actor(state, session).await;
    if let Ok(run_id) = state
        .action_runs
        .insert_with(&crate::storage::runs::NewRun {
            subject: service.to_owned(),
            operation: "service.dsn.reveal".to_owned(),
            target_kind: crate::storage::runs::TargetKind::Service,
            actor,
            parent_run_id: None,
        })
        .await
    {
        let _ = state
            .action_runs
            .finish(
                &run_id,
                &crate::storage::runs::RunOutcome {
                    ok: true,
                    message: "Connection string revealed.".to_owned(),
                    redirect: None,
                },
            )
            .await;
    }
}

pub async fn links_partial(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    let user = current_user(&state, &session).await?;

    let retry_url = format!("/services/{plugin}/{service}/partials/links");
    let links = match service_linked_apps(&*state.dokku, plugin, &service).await {
        Ok(links) => links,
        Err(err) => return error_fragment(&retry_url, &err.to_string()),
    };

    // The link form picks from the app snapshot; a snapshot failure degrades
    // to "no apps available" rather than taking the whole panel down.
    let mut available_apps = state
        .snapshot
        .ensure_loaded()
        .await
        .map(|snapshot| snapshot.apps.clone())
        .unwrap_or_default();
    available_apps.retain(|app| !links.iter().any(|linked| linked == app));

    let csrf_token = ensure_csrf(&session).await?;
    render(&LinksPartial {
        plugin,
        service: service.as_str(),
        csrf_token: &csrf_token,
        links,
        available_apps,
        can_manage: user.role.can_manage_apps(),
    })
}

pub async fn logs_partial(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
    query: web::Query<HashMap<String, String>>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    current_user(&state, &session).await?;

    let num_lines = clamp_log_lines(query.get("lines").map(String::as_str));
    let retry_url = format!("/services/{plugin}/{service}/partials/logs?lines={num_lines}");
    let generation = state.capabilities.plugin_generation(plugin.as_str()).await;
    match service_logs(&*state.dokku, plugin, &service, num_lines, generation).await {
        Ok(logs) => render(&LogsPartial {
            lines: logs.as_slice().to_vec(),
        }),
        Err(err) => error_fragment(&retry_url, &err.to_string()),
    }
}

/// Streams a service's logs live over SSE (`<plugin>:logs <svc> --tail 200`).
/// Each viewer owns one SSH channel; dropping the stream aborts the channel
/// without harming the shared session, exactly like the app log stream.
pub async fn log_stream(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    current_user(&state, &session).await?;

    // A plugin the capability probe says is absent gets an explanatory SSE
    // error instead of a failed SSH attempt.
    if let Some(caps) = state.capabilities.current().await {
        let support = caps.supports_plugin(plugin.as_str());
        if matches!(support, Support::PluginMissing { .. }) {
            let message = support.label();
            let event = actix_web::web::Bytes::from(format!("event: error\ndata: {message}\n\n"));
            let chunk: Result<actix_web::web::Bytes, std::io::Error> = Ok(event);
            return Ok(HttpResponse::Ok()
                .content_type("text/event-stream")
                .insert_header(("Cache-Control", "no-store"))
                .insert_header(("X-Accel-Buffering", "no"))
                .streaming(futures_util::stream::iter(vec![chunk])));
        }
    }

    let generation = state.capabilities.plugin_generation(plugin.as_str()).await;
    let command = DokkuCommand::ServiceLogs {
        plugin,
        service,
        num_lines: 200,
        follow: true,
        generation,
    };
    let (tx, rx) = tokio::sync::mpsc::channel::<String>(64);
    let client = state.dokku.clone();
    let task = tokio::spawn(async move {
        let _ = client.exec_streaming(&command, tx).await;
    });
    let max_lifetime = crate::web::logs::stream_max_lifetime(&state);

    Ok(HttpResponse::Ok()
        .content_type("text/event-stream")
        .insert_header(("Cache-Control", "no-store"))
        .insert_header(("X-Accel-Buffering", "no"))
        .streaming(crate::web::logs::live_stream(rx, task, max_lifetime)))
}

/// Live resource usage, fetched on demand by the Overview tab's Resources
/// card. A stopped container is a state, not an error.
pub async fn stats_partial(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    current_user(&state, &session).await?;

    let retry_url = format!("/services/{plugin}/{service}/partials/stats");
    match service_stats(&*state.dokku, plugin, &service).await {
        Ok(Some(mut stats)) => {
            stats.data_kb = if plugin.supports_data_size() {
                SqliteMetrics::new(state.db.clone())
                    .latest_data_kb(plugin, &service)
                    .await
                    .unwrap_or_default()
            } else {
                None
            };
            render(&StatsPartial {
                not_running: false,
                memory_used_label: stats.memory_used_label(),
                memory_detail_label: stats.memory_detail_label(),
                memory_percent: stats.memory_percent_rounded(),
                cpu_percent_label: stats.cpu_percent_label(),
                cpu_total_label: stats.cpu_total_label(),
                data_label: stats.data_label(),
                fs_used_label: stats.fs_used_label(),
                fs_total_label: stats.fs_total_label(),
                fs_avail_label: stats.fs_avail_label(),
                fs_percent: stats.fs_percent_rounded(),
            })
        }
        Ok(None) => error_fragment(
            &retry_url,
            "No stats were reported by the service container.",
        ),
        Err(err) if service_not_running(&err) => render(&StatsPartial::unavailable()),
        Err(err) => error_fragment(&retry_url, &err.to_string()),
    }
}

/// The service plugins fail `enter` with these messages when the container is
/// stopped or was removed; the stats card renders that as a state.
fn service_not_running(err: &DokkuError) -> bool {
    matches!(
        err,
        DokkuError::Exit { stderr, .. }
            if stderr.contains("not running") || stderr.contains("does not exist")
    )
}

pub async fn metrics_page(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let ctx = detail_context(&state, &session, &raw_plugin, &raw_service).await?;

    render(&MetricsPage {
        email: &ctx.email,
        csrf_token: &ctx.csrf_token,
        flash: ctx.flash.as_ref(),
        plugin: ctx.plugin,
        service: ctx.service.as_str(),
        active_tab: "metrics",
        range: MetricRange::TwentyFourHours,
        ranges: &MetricRange::ALL,
    })
}

pub async fn metrics_partial(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
    query: web::Query<MetricsQuery>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    current_user(&state, &session).await?;

    let range = MetricRange::parse(query.range.as_deref());
    let metrics = SqliteMetrics::new(state.db.clone());
    let now_ms = now_ms();
    let aggregates = metrics
        .aggregates(plugin, &service, range.start_ms(now_ms), range.width_ms())
        .await?;
    let data = metrics
        .data_aggregates(plugin, &service, range.start_ms(now_ms), range.width_ms())
        .await?;
    let MetricsView { charts, empty } = build_metrics_view(&aggregates, &data, range, now_ms);

    render(&MetricsPartial {
        plugin,
        service: service.as_str(),
        range,
        ranges: &MetricRange::ALL,
        charts,
        empty,
    })
}

/// No-JS confirmation page, mirroring the app delete flow. The modal fragment
/// (`delete_confirm_modal`) serves the same purpose when htmx is available.
pub async fn delete_confirm(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    let user = current_user(&state, &session).await?;
    if !user.role.can_manage_apps() {
        set_flash(
            &session,
            FlashLevel::Error,
            "Your role does not allow destroying services.",
        );
        return Ok(see_other(&detail_url(plugin, &service)));
    }
    let csrf_token = ensure_csrf(&session).await?;
    let flash = take_flash(&session);

    render(&DeleteConfirmPage {
        email: &user.email,
        csrf_token: &csrf_token,
        flash: flash.as_ref(),
        plugin,
        service: service.as_str(),
    })
}

pub async fn delete_confirm_modal(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<(String, String)>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    let user = current_user(&state, &session).await?;
    if !user.role.can_manage_apps() {
        return error_fragment(
            &format!("/services/{plugin}/{service}/partials/overview"),
            "Your role does not allow destroying services.",
        );
    }
    let csrf_token = ensure_csrf(&session).await?;

    render(&DeleteConfirmModalPartial {
        plugin,
        service: service.as_str(),
        csrf_token: &csrf_token,
    })
}

#[derive(Deserialize)]
pub struct ActionForm {}

#[derive(Clone, Copy)]
enum ServiceAction {
    Start,
    Stop,
    Restart,
}

impl ServiceAction {
    fn verb(self) -> &'static str {
        match self {
            ServiceAction::Start => "start",
            ServiceAction::Stop => "stop",
            ServiceAction::Restart => "restart",
        }
    }

    fn past_tense(self) -> &'static str {
        match self {
            ServiceAction::Start => "started",
            ServiceAction::Stop => "stopped",
            ServiceAction::Restart => "restarted",
        }
    }

    fn present_participle(self) -> &'static str {
        match self {
            ServiceAction::Start => "Starting",
            ServiceAction::Stop => "Stopping",
            ServiceAction::Restart => "Restarting",
        }
    }

    /// The serializable job form of this action (used by the queued run path).
    fn job(self, plugin: &ServicePlugin, service: &ServiceName) -> JobSpec {
        let action = match self {
            ServiceAction::Start => JobServiceAction::Start,
            ServiceAction::Stop => JobServiceAction::Stop,
            ServiceAction::Restart => JobServiceAction::Restart,
        };
        JobSpec::ServiceAction {
            plugin: plugin.as_str().to_owned(),
            service: service.as_str().to_owned(),
            action,
        }
    }
}

pub async fn start(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    _form: CsrfForm<ActionForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    process_action(
        &state,
        &session,
        &req,
        &raw_plugin,
        &raw_service,
        ServiceAction::Start,
    )
    .await
}

pub async fn stop(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    _form: CsrfForm<ActionForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    process_action(
        &state,
        &session,
        &req,
        &raw_plugin,
        &raw_service,
        ServiceAction::Stop,
    )
    .await
}

pub async fn restart(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    _form: CsrfForm<ActionForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    process_action(
        &state,
        &session,
        &req,
        &raw_plugin,
        &raw_service,
        ServiceAction::Restart,
    )
    .await
}

async fn process_action(
    state: &AppState,
    session: &Session,
    req: &HttpRequest,
    raw_plugin: &str,
    raw_service: &str,
    action: ServiceAction,
) -> Result<HttpResponse, AppError> {
    let plugin = plugin_from_slug(raw_plugin)?;
    let service = service_from_slug(raw_service)?;
    let redirect_to = detail_url(plugin, &service);

    if is_htmx(req) {
        return start_action_run(
            state,
            session,
            &RunRequest {
                subject: service.as_str().to_owned(),
                operation: format!("service.{}", action.verb()),
                target_kind: TargetKind::Service,
                title: format!("{} {service}…", action.present_participle()),
                plan: vec![action.job(&plugin, &service)],
                completion: RunCompletion {
                    success_message: format!("Service '{service}' {}.", action.past_tense()),
                    redirect: None,
                    refresh: RunRefresh::None,
                },
                redactions: Vec::new(),
                refresh_url: Some(format!("/services/{plugin}/{service}/partials/overview")),
            },
        )
        .await;
    }

    let _ = enqueue_action_run(
        state,
        session,
        service.as_str(),
        &format!("service.{}", action.verb()),
        TargetKind::Service,
        &[action.job(&plugin, &service)],
        &RunCompletion {
            success_message: format!("Service '{service}' {}.", action.past_tense()),
            redirect: None,
            refresh: RunRefresh::None,
        },
        &[],
    )
    .await?;
    set_flash(
        session,
        FlashLevel::Success,
        format!("Queued: {} {service}.", action.verb()),
    );
    Ok(see_other(&redirect_to))
}

#[derive(Deserialize)]
pub struct DestroyForm {
    name: String,
}

pub async fn destroy(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    form: CsrfForm<DestroyForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;

    if form.0.name.trim() != service.as_str() {
        let message = format!("Type `{service}` to confirm destruction.");
        if is_htmx(&req) {
            return modal_error(message);
        }
        set_flash(&session, FlashLevel::Error, message);
        return Ok(see_other(&format!("/services/{plugin}/{service}/delete")));
    }

    // Pro blocks destroying a linked service (unlinking unsets env vars and
    // restarts the app). Fail closed when the check itself cannot run.
    let linked = match service_linked_apps(&*state.dokku, plugin, &service).await {
        Ok(links) => links,
        Err(err) => {
            let message = format!("Could not verify service links: {err}");
            if is_htmx(&req) {
                return modal_error(message);
            }
            set_flash(&session, FlashLevel::Error, message);
            return Ok(see_other(&detail_url(plugin, &service)));
        }
    };
    if !linked.is_empty() {
        let message = format!(
            "Unlink {} first: {}. Destroying the service would break those apps.",
            if linked.len() == 1 {
                "this app"
            } else {
                "these apps"
            },
            linked.join(", ")
        );
        if is_htmx(&req) {
            return modal_error(message);
        }
        set_flash(&session, FlashLevel::Error, message);
        return Ok(see_other(&detail_url(plugin, &service)));
    }

    let list_url = format!("/services/{plugin}");
    // The job executor drops the stored custom env only after the destroy
    // succeeds, so a failed or link-blocked destroy keeps the prefill.
    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: service.as_str().to_owned(),
                operation: "service.destroy".to_owned(),
                target_kind: TargetKind::Service,
                title: format!("Destroying {service}…"),
                plan: vec![JobSpec::ServiceDestroy {
                    plugin: plugin.as_str().to_owned(),
                    service: service.as_str().to_owned(),
                }],
                completion: RunCompletion {
                    success_message: format!("Service '{service}' destroyed."),
                    redirect: Some(list_url.clone()),
                    refresh: RunRefresh::None,
                },
                redactions: Vec::new(),
                refresh_url: None,
            },
        )
        .await;
    }

    let _ = enqueue_action_run(
        &state,
        &session,
        service.as_str(),
        "service.destroy",
        TargetKind::Service,
        &[JobSpec::ServiceDestroy {
            plugin: plugin.as_str().to_owned(),
            service: service.as_str().to_owned(),
        }],
        &RunCompletion {
            success_message: format!("Service '{service}' destroyed."),
            redirect: Some(list_url.clone()),
            refresh: RunRefresh::None,
        },
        &[],
    )
    .await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Queued: destroy {service}."),
    );
    Ok(see_other(&list_url))
}

#[derive(Deserialize)]
pub struct ExposeForm {
    ports: String,
}

pub async fn expose(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    form: CsrfForm<ExposeForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    let ports = form.0.ports.trim().to_owned();

    if ports.is_empty()
        || ports
            .chars()
            .any(|c| !(c.is_ascii_digit() || c == '.' || c == ':'))
    {
        let message = "Enter a port, or an address and port (e.g. `127.0.0.1:5432`).".to_owned();
        if is_htmx(&req) {
            return modal_error(message);
        }
        set_flash(&session, FlashLevel::Error, message);
        return Ok(see_other(&detail_url(plugin, &service)));
    }

    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: service.as_str().to_owned(),
                operation: "service.expose".to_owned(),
                target_kind: TargetKind::Service,
                title: format!("Exposing {service}…"),
                plan: vec![JobSpec::ServiceExpose {
                    plugin: plugin.as_str().to_owned(),
                    service: service.as_str().to_owned(),
                    ports: ports.clone(),
                }],
                completion: RunCompletion {
                    success_message: format!("Service '{service}' exposed on {ports}."),
                    redirect: None,
                    refresh: RunRefresh::None,
                },
                redactions: Vec::new(),
                refresh_url: Some(format!("/services/{plugin}/{service}/partials/overview")),
            },
        )
        .await;
    }

    let _ = enqueue_action_run(
        &state,
        &session,
        service.as_str(),
        "service.expose",
        TargetKind::Service,
        &[JobSpec::ServiceExpose {
            plugin: plugin.as_str().to_owned(),
            service: service.as_str().to_owned(),
            ports,
        }],
        &RunCompletion {
            success_message: format!("Service '{service}' exposed."),
            redirect: None,
            refresh: RunRefresh::None,
        },
        &[],
    )
    .await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Queued: expose {service}."),
    );
    Ok(see_other(&detail_url(plugin, &service)))
}

pub async fn unexpose(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    _form: CsrfForm<ActionForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    let redirect_to = detail_url(plugin, &service);

    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: service.as_str().to_owned(),
                operation: "service.unexpose".to_owned(),
                target_kind: TargetKind::Service,
                title: format!("Unexposing {service}…"),
                plan: vec![JobSpec::ServiceUnexpose {
                    plugin: plugin.as_str().to_owned(),
                    service: service.as_str().to_owned(),
                }],
                completion: RunCompletion {
                    success_message: format!("Service '{service}' unexposed."),
                    redirect: None,
                    refresh: RunRefresh::None,
                },
                redactions: Vec::new(),
                refresh_url: Some(format!("/services/{plugin}/{service}/partials/overview")),
            },
        )
        .await;
    }

    let _ = enqueue_action_run(
        &state,
        &session,
        service.as_str(),
        "service.unexpose",
        TargetKind::Service,
        &[JobSpec::ServiceUnexpose {
            plugin: plugin.as_str().to_owned(),
            service: service.as_str().to_owned(),
        }],
        &RunCompletion {
            success_message: format!("Service '{service}' unexposed."),
            redirect: None,
            refresh: RunRefresh::None,
        },
        &[],
    )
    .await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Queued: unexpose {service}."),
    );
    Ok(see_other(&redirect_to))
}

#[derive(Deserialize)]
pub struct LinkForm {
    app: String,
}

pub async fn link(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    form: CsrfForm<LinkForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;

    let app = match AppName::try_from(form.0.app.trim()) {
        Ok(app) => app,
        Err(err) => {
            let message = format!("Invalid app name: {err}");
            if is_htmx(&req) {
                return modal_error(message);
            }
            set_flash(&session, FlashLevel::Error, message);
            return Ok(see_other(&format!("/services/{plugin}/{service}/links")));
        }
    };
    let links_url = format!("/services/{plugin}/{service}/links");

    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: service.as_str().to_owned(),
                operation: "service.link".to_owned(),
                target_kind: TargetKind::Service,
                title: format!("Linking {service} to {app}…"),
                plan: vec![JobSpec::ServiceLink {
                    plugin: plugin.as_str().to_owned(),
                    service: service.as_str().to_owned(),
                    app: app.as_str().to_owned(),
                }],
                completion: RunCompletion {
                    success_message: format!("Linked '{service}' to '{app}'."),
                    redirect: None,
                    refresh: RunRefresh::None,
                },
                redactions: Vec::new(),
                refresh_url: Some(format!("/services/{plugin}/{service}/partials/links")),
            },
        )
        .await;
    }

    let _ = enqueue_action_run(
        &state,
        &session,
        service.as_str(),
        "service.link",
        TargetKind::Service,
        &[JobSpec::ServiceLink {
            plugin: plugin.as_str().to_owned(),
            service: service.as_str().to_owned(),
            app: app.as_str().to_owned(),
        }],
        &RunCompletion {
            success_message: format!("Linked '{service}' to '{app}'."),
            redirect: None,
            refresh: RunRefresh::None,
        },
        &[],
    )
    .await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Queued: link {service} to {app}."),
    );
    Ok(see_other(&links_url))
}

pub async fn unlink(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    form: CsrfForm<LinkForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;

    let app = match AppName::try_from(form.0.app.trim()) {
        Ok(app) => app,
        Err(err) => {
            let message = format!("Invalid app name: {err}");
            if is_htmx(&req) {
                return modal_error(message);
            }
            set_flash(&session, FlashLevel::Error, message);
            return Ok(see_other(&format!("/services/{plugin}/{service}/links")));
        }
    };
    let links_url = format!("/services/{plugin}/{service}/links");

    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: service.as_str().to_owned(),
                operation: "service.unlink".to_owned(),
                target_kind: TargetKind::Service,
                title: format!("Unlinking {service} from {app}…"),
                plan: vec![JobSpec::ServiceUnlink {
                    plugin: plugin.as_str().to_owned(),
                    service: service.as_str().to_owned(),
                    app: app.as_str().to_owned(),
                }],
                completion: RunCompletion {
                    success_message: format!("Unlinked '{service}' from '{app}'."),
                    redirect: None,
                    refresh: RunRefresh::None,
                },
                redactions: Vec::new(),
                refresh_url: Some(format!("/services/{plugin}/{service}/partials/links")),
            },
        )
        .await;
    }

    let _ = enqueue_action_run(
        &state,
        &session,
        service.as_str(),
        "service.unlink",
        TargetKind::Service,
        &[JobSpec::ServiceUnlink {
            plugin: plugin.as_str().to_owned(),
            service: service.as_str().to_owned(),
            app: app.as_str().to_owned(),
        }],
        &RunCompletion {
            success_message: format!("Unlinked '{service}' from '{app}'."),
            redirect: None,
            refresh: RunRefresh::None,
        },
        &[],
    )
    .await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Queued: unlink {service} from {app}."),
    );
    Ok(see_other(&links_url))
}

/// Promotes the service to the app's primary URL variable (`<plugin>:promote`),
/// restarting the app. Mirrors the link/unlink plumbing.
pub async fn promote(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    form: CsrfForm<LinkForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;

    let app = match AppName::try_from(form.0.app.trim()) {
        Ok(app) => app,
        Err(err) => {
            let message = format!("Invalid app name: {err}");
            if is_htmx(&req) {
                return modal_error(message);
            }
            set_flash(&session, FlashLevel::Error, message);
            return Ok(see_other(&format!("/services/{plugin}/{service}/links")));
        }
    };
    let links_url = format!("/services/{plugin}/{service}/links");
    let success_message = format!("Promoted '{service}' for '{app}'.");

    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: service.as_str().to_owned(),
                operation: "service.promote".to_owned(),
                target_kind: TargetKind::Service,
                title: format!("Promoting {service} for {app}…"),
                plan: vec![JobSpec::ServicePromote {
                    plugin: plugin.as_str().to_owned(),
                    service: service.as_str().to_owned(),
                    app: app.as_str().to_owned(),
                }],
                completion: RunCompletion {
                    success_message,
                    redirect: None,
                    refresh: RunRefresh::None,
                },
                redactions: Vec::new(),
                refresh_url: Some(format!("/services/{plugin}/{service}/partials/links")),
            },
        )
        .await;
    }

    let _ = enqueue_action_run(
        &state,
        &session,
        service.as_str(),
        "service.promote",
        TargetKind::Service,
        &[JobSpec::ServicePromote {
            plugin: plugin.as_str().to_owned(),
            service: service.as_str().to_owned(),
            app: app.as_str().to_owned(),
        }],
        &RunCompletion {
            success_message,
            redirect: None,
            refresh: RunRefresh::None,
        },
        &[],
    )
    .await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Queued: promote {service} for {app}."),
    );
    Ok(see_other(&links_url))
}

#[derive(Deserialize)]
pub struct CloneForm {
    name: String,
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    image_version: Option<String>,
    #[serde(default)]
    custom_env: Option<String>,
    #[serde(default)]
    config_options: Option<String>,
}

/// Clones the service into a new one (`<plugin>:clone`), copying its data.
/// Succeeds by redirecting to the new service's page.
pub async fn clone(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    form: CsrfForm<CloneForm>,
) -> Result<HttpResponse, AppError> {
    let (raw_plugin, raw_service) = path.into_inner();
    let plugin = plugin_from_slug(&raw_plugin)?;
    let service = service_from_slug(&raw_service)?;
    let form = form.0;
    let name = form.name.trim().to_owned();

    let fail = |message: String| {
        if is_htmx(&req) {
            modal_error(message)
        } else {
            set_flash(&session, FlashLevel::Error, message);
            Ok(see_other(&detail_url(plugin, &service)))
        }
    };

    let new_service = match ServiceName::try_from(name.as_str()) {
        Ok(new_service) => new_service,
        Err(err) => return fail(format!("Invalid service name: {err}")),
    };
    if new_service == service {
        return fail("Choose a name that differs from the source service.".to_owned());
    }

    let options = match ServiceCreateOptions::parse(
        form.image.as_deref(),
        form.image_version.as_deref(),
        form.custom_env.as_deref(),
        form.config_options.as_deref(),
    ) {
        Ok(options) => options,
        Err(err) => return fail(err.to_string()),
    };
    let redactions = options.redaction_fragments();
    let redirect_to = detail_url(plugin, &new_service);
    let success_message = format!("Service '{service}' cloned to '{new_service}'.");
    // The worker records this after a successful job; the synchronous no-JS
    // path bypasses the worker.
    let applied_env = options.custom_env.clone().unwrap_or_default();
    let new_service_key = new_service.as_str().to_owned();

    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: service.as_str().to_owned(),
                operation: "service.clone".to_owned(),
                target_kind: TargetKind::Service,
                title: format!("Cloning {service} to {new_service}…"),
                plan: vec![JobSpec::ServiceClone {
                    plugin: plugin.as_str().to_owned(),
                    service: service.as_str().to_owned(),
                    new_service: new_service.as_str().to_owned(),
                    options,
                }],
                completion: RunCompletion {
                    success_message,
                    redirect: Some(redirect_to.clone()),
                    refresh: RunRefresh::None,
                },
                redactions,
                refresh_url: None,
            },
        )
        .await;
    }

    let source_detail = detail_url(plugin, &service);
    // Attributed to the source service on both paths; the subject is copied
    // out before `service` moves into the command.
    let source_subject = service.as_str().to_owned();
    let command = DokkuCommand::ServiceClone {
        plugin,
        service,
        new_service,
        options,
    };
    match run_synchronously(
        &state,
        &session,
        &source_subject,
        "service.clone",
        TargetKind::Service,
        command,
        &success_message,
        &redactions,
    )
    .await
    {
        Ok(_) => {
            if let Err(err) = state
                .service_image_config
                .put(plugin.as_str(), &new_service_key, &applied_env)
                .await
            {
                tracing::warn!(error = %err, "failed to record cloned service custom env");
            }
            set_flash(&session, FlashLevel::Success, success_message);
            Ok(see_other(&redirect_to))
        }
        Err(err) => {
            set_flash(
                &session,
                FlashLevel::Error,
                format!("Failed to clone service: {err}"),
            );
            Ok(see_other(&source_detail))
        }
    }
}
