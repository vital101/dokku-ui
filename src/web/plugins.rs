use std::collections::HashMap;

use actix_session::Session;
use actix_web::{HttpRequest, HttpResponse, web};
use askama::Template;
use serde::Deserialize;

use crate::domain::command::DokkuCommand;
use crate::domain::git::{is_valid_git_ref, mask_url_credentials, remote_secret_fragments};
use crate::domain::job::JobSpec;
use crate::domain::parse_plugin_list;
use crate::domain::plugin::{
    LatestPluginVersion, PLUGIN_CATALOG, PluginInfo, catalog_entry, derived_plugin_name,
    is_newer_version, is_valid_plugin_name, is_valid_plugin_url, upstream_plugin_repo,
};
use crate::error::AppError;
use crate::storage::runs::TargetKind;
use crate::web::csrf_form::{CsrfForm, ensure_csrf};
use crate::web::flash::{FlashLevel, FlashMessage, set_flash, take_flash};
use crate::web::fragments::{
    RunCompletion, RunRefresh, RunRequest, current_user, enqueue_action_run, error_fragment,
    is_htmx, modal_error, start_action_run,
};
use crate::web::render::{render, see_other};
use crate::web::state::AppState;

const LIST_PARTIAL_URL: &str = "/plugins/partials/list";

#[derive(Template)]
#[template(path = "plugins/list.html")]
struct PluginsPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    /// Initial partial load URL, carrying `?show_core=on` when the page was
    /// reached with the filter set (e.g. the non-htmx redirect); bare =
    /// core hidden, the default.
    partial_url: &'a str,
}

struct PluginRowView {
    name: String,
    version: String,
    description: String,
    enabled: bool,
    is_core: bool,
    can_update: bool,
    /// Latest upstream version when a lookup resolved one (empty renders as
    /// an em dash; `has_latest` gates the cell).
    latest_version: String,
    changelog_url: String,
    has_latest: bool,
    update_available: bool,
}

fn plugin_row(info: &PluginInfo, latest: Option<&LatestPluginVersion>) -> PluginRowView {
    PluginRowView {
        name: info.name.clone(),
        version: info.version.clone(),
        description: info.description.clone(),
        enabled: info.enabled,
        is_core: info.is_core(),
        can_update: info.can_update(),
        latest_version: latest
            .map(|latest| latest.version.clone())
            .unwrap_or_default(),
        changelog_url: latest
            .map(|latest| latest.changelog_url.clone())
            .unwrap_or_default(),
        has_latest: latest.is_some(),
        update_available: latest
            .is_some_and(|latest| is_newer_version(&info.version, &latest.version)),
    }
}

struct CatalogView {
    name: &'static str,
    description: &'static str,
    installed: bool,
    /// "installed" or "installed (disabled)" when installed; empty otherwise.
    state_label: &'static str,
}

#[derive(Template)]
#[template(path = "plugins/partials/list.html")]
struct PluginsPartial<'a> {
    csrf_token: &'a str,
    plugins: Vec<PluginRowView>,
    catalog: Vec<CatalogView>,
    can_manage: bool,
    show_core: bool,
    hidden_core_count: usize,
    inventory_empty: bool,
}

#[derive(Template)]
#[template(path = "plugins/partials/confirm.html")]
struct ConfirmPartial {
    v: ConfirmView,
}

#[derive(Template)]
#[template(path = "plugins/confirm.html")]
struct ConfirmPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    v: ConfirmView,
}

struct HiddenField {
    name: &'static str,
    value: String,
}

struct ConfirmView {
    csrf_token: String,
    title: String,
    /// Masked argv preview (credentials never rendered).
    argv_preview: String,
    warnings: Vec<String>,
    action: &'static str,
    fields: Vec<HiddenField>,
    submit_label: String,
}

pub async fn index(
    state: web::Data<AppState>,
    session: Session,
    query: web::Query<ListQuery>,
) -> Result<HttpResponse, AppError> {
    let user = current_user(&state, &session).await?;
    let csrf_token = ensure_csrf(&session).await?;
    let flash = take_flash(&session);
    let partial_url = list_refresh_url(truthy_flag(&query.show_core));

    render(&PluginsPage {
        email: &user.email,
        csrf_token: &csrf_token,
        flash: flash.as_ref(),
        partial_url: &partial_url,
    })
}

#[derive(Deserialize)]
pub struct ListQuery {
    /// Core plugins are hidden unless this is a truthy flag value; a fresh
    /// visit (no query) therefore always defaults to hidden.
    #[serde(default)]
    show_core: Option<String>,
}

pub async fn list_partial(
    state: web::Data<AppState>,
    session: Session,
    query: web::Query<ListQuery>,
) -> Result<HttpResponse, AppError> {
    let user = current_user(&state, &session).await?;

    let plugins = match installed_plugins(&state).await {
        Ok(plugins) => plugins,
        Err(err) => return error_fragment(LIST_PARTIAL_URL, &err.to_string()),
    };
    let show_core = truthy_flag(&query.show_core);
    let hidden_core_count = plugins.iter().filter(|plugin| plugin.is_core()).count();
    let inventory_empty = plugins.is_empty();
    let catalog = PLUGIN_CATALOG
        .iter()
        .map(|entry| {
            let existing = plugins.iter().find(|plugin| plugin.name == entry.name);
            CatalogView {
                name: entry.name,
                description: entry.description,
                installed: existing.is_some(),
                state_label: match existing {
                    None => "",
                    Some(plugin) if plugin.enabled => "installed",
                    Some(_) => "installed (disabled)",
                },
            }
        })
        .collect();

    // Latest-version lookups resolve per displayed row: core rows share the
    // dokku/dokku lookup, recorded UI-install sources beat the catalog, and
    // anything else falls back to the dokku-org naming convention. A failed
    // source read only loses the recorded entries (the fallbacks still
    // apply); the version store itself never errors.
    let recorded = match state.plugin_sources.all().await {
        Ok(sources) => sources,
        Err(err) => {
            tracing::warn!(error = %err, "failed to load recorded plugin sources");
            HashMap::new()
        }
    };
    let displayed: Vec<_> = plugins
        .iter()
        .filter(|plugin| show_core || !plugin.is_core())
        .map(|plugin| {
            (
                plugin,
                upstream_plugin_repo(
                    &plugin.name,
                    plugin.is_core(),
                    recorded.get(&plugin.name),
                    catalog_entry(&plugin.name),
                ),
            )
        })
        .collect();
    let repos: Vec<_> = displayed
        .iter()
        .filter_map(|(_, repo)| repo.clone())
        .collect();
    let latest = if repos.is_empty() {
        HashMap::new()
    } else {
        state.plugin_versions.latest_versions(&repos).await
    };
    let rows = displayed
        .iter()
        .map(|(info, repo)| {
            let latest = repo
                .as_ref()
                .and_then(|repo| latest.get(&repo.key()))
                .and_then(|found| found.as_ref());
            plugin_row(info, latest)
        })
        .collect();

    let csrf_token = ensure_csrf(&session).await?;
    render(&PluginsPartial {
        csrf_token: &csrf_token,
        plugins: rows,
        catalog,
        // The middleware already restricts /plugins* to admins; the flag
        // keeps the template honest if that ever changes.
        can_manage: user.role.is_admin(),
        show_core,
        hidden_core_count,
        inventory_empty,
    })
}

async fn installed_plugins(state: &AppState) -> Result<Vec<PluginInfo>, crate::dokku::DokkuError> {
    let output = state.dokku.exec(&DokkuCommand::PluginList).await?;
    Ok(parse_plugin_list(&output.stdout))
}

#[derive(Deserialize)]
pub struct InstallForm {
    /// Catalog plugin name, or empty for the "Other…" custom URL.
    #[serde(default)]
    catalog: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    committish: String,
    /// Absent on the step-1 form submission (only the confirm card sends
    /// `confirmed=on`); without the default the extractor 400s before the
    /// handler can render the confirm card. Mirrors the deploy forms.
    #[serde(default)]
    confirmed: String,
    /// Preserves the list's core-visibility filter across the run refresh.
    #[serde(default)]
    show_core: String,
}

pub async fn install(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    form: CsrfForm<InstallForm>,
) -> Result<HttpResponse, AppError> {
    let form = form.0;
    let catalog_name = form.catalog.trim().to_owned();
    let raw_url = form.url.trim().to_owned();
    let raw_name = form.name.trim().to_owned();
    let show_core = show_core_requested(&form.show_core);
    let committish = match parse_committish(&form.committish) {
        Ok(committish) => committish,
        Err(message) => return form_error(&session, &req, message),
    };

    let (url, name_override, subject): (String, Option<String>, String) =
        if !catalog_name.is_empty() {
            let Some(entry) = catalog_entry(&catalog_name) else {
                return form_error(&session, &req, "Unknown catalog plugin.".to_owned());
            };
            (entry.url.to_owned(), None, entry.name.to_owned())
        } else {
            if !is_valid_plugin_url(&raw_url) {
                return form_error(
                    &session,
                    &req,
                    "Enter a valid plugin URL (https://, ssh://, git://, or git@host:path; \
                     file: URLs and host paths are terminal-only)."
                        .to_owned(),
                );
            }
            let name_override = if raw_name.is_empty() {
                None
            } else if is_valid_plugin_name(&raw_name) {
                Some(raw_name.clone())
            } else {
                return form_error(
                    &session,
                    &req,
                    "Plugin names may contain letters, digits, '_' and '-'.".to_owned(),
                );
            };
            let subject = name_override
                .clone()
                .or_else(|| derived_plugin_name(&raw_url))
                .unwrap_or_else(|| "plugin".to_owned());
            (raw_url.clone(), name_override, subject)
        };

    // Fail closed on the current inventory, like update: installing over an
    // existing plugin directory can only fail at clone time.
    let effective_name = name_override.clone().or_else(|| derived_plugin_name(&url));
    if let Some(effective_name) = effective_name {
        match installed_plugins(&state).await {
            Ok(installed) => {
                if let Some(existing) = installed.iter().find(|p| p.name == effective_name) {
                    let note = if existing.enabled {
                        "use its Update action instead"
                    } else {
                        "it is disabled — enable it in a terminal (plugin:enable)"
                    };
                    return form_error(
                        &session,
                        &req,
                        format!("Plugin '{effective_name}' is already installed — {note}."),
                    );
                }
            }
            Err(err) => {
                return form_error(
                    &session,
                    &req,
                    format!("Could not verify installed plugins: {err}"),
                );
            }
        }
    }

    let plan = vec![JobSpec::PluginInstall {
        url: url.clone(),
        name: name_override.clone(),
        committish: committish.clone(),
    }];
    let redactions = remote_secret_fragments(&url);

    if !is_confirmed(&form.confirmed) {
        let mut warnings = vec![format!(
            "This clones {0} and runs the plugin's install trigger as root on the host. \
             Only install plugins you trust.",
            mask_url_credentials(&url)
        )];
        if committish.is_none() {
            warnings.push(
                "No committish pinned — the repository's default branch will be installed."
                    .to_owned(),
            );
        }
        return confirm_response(
            &state,
            &session,
            &req,
            ConfirmView {
                csrf_token: String::new(),
                title: format!("Install plugin '{subject}'"),
                argv_preview: masked_preview(&plan),
                warnings,
                action: "/plugins/install",
                fields: vec![
                    HiddenField {
                        name: "catalog",
                        value: catalog_name.clone(),
                    },
                    HiddenField {
                        name: "url",
                        value: raw_url.clone(),
                    },
                    HiddenField {
                        name: "name",
                        value: raw_name.clone(),
                    },
                    HiddenField {
                        name: "committish",
                        value: form.committish.trim().to_owned(),
                    },
                    HiddenField {
                        name: "show_core",
                        value: form.show_core.trim().to_owned(),
                    },
                ],
                submit_label: "Install plugin".to_owned(),
            },
        )
        .await;
    }

    let completion = RunCompletion {
        success_message: format!("Installed plugin '{subject}'."),
        redirect: None,
        refresh: RunRefresh::None,
    };
    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: subject.clone(),
                operation: "plugin.install".to_owned(),
                target_kind: TargetKind::Plugin,
                title: format!("Installing plugin '{subject}'…"),
                plan,
                completion,
                redactions,
                refresh_url: Some(list_refresh_url(show_core)),
            },
        )
        .await;
    }
    enqueue_action_run(
        &state,
        &session,
        &subject,
        "plugin.install",
        TargetKind::Plugin,
        &plan,
        &completion,
        &redactions,
    )
    .await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Queued: install plugin '{subject}'."),
    );
    Ok(see_other(&plugins_index_url(show_core)))
}

#[derive(Deserialize)]
pub struct UpdateForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    committish: String,
    /// Absent on the step-1 form submission (only the confirm card sends
    /// `confirmed=on`); without the default the extractor 400s before the
    /// handler can render the confirm card. Mirrors the deploy forms.
    #[serde(default)]
    confirmed: String,
    /// Preserves the list's core-visibility filter across the run refresh.
    #[serde(default)]
    show_core: String,
}

pub async fn update(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    form: CsrfForm<UpdateForm>,
) -> Result<HttpResponse, AppError> {
    let form = form.0;
    let name = form.name.trim().to_owned();
    let show_core = show_core_requested(&form.show_core);
    if !is_valid_plugin_name(&name) {
        return form_error(&session, &req, "Invalid plugin name.".to_owned());
    }
    let committish = match parse_committish(&form.committish) {
        Ok(committish) => committish,
        Err(message) => return form_error(&session, &req, message),
    };

    // Fail closed on the current inventory: core and disabled plugins cannot
    // be updated, and an unknown name is a tampered form.
    let plugins = match installed_plugins(&state).await {
        Ok(plugins) => plugins,
        Err(err) => {
            return form_error(
                &session,
                &req,
                format!("Could not verify installed plugins: {err}"),
            );
        }
    };
    let Some(plugin) = plugins.iter().find(|plugin| plugin.name == name) else {
        return form_error(&session, &req, format!("Plugin '{name}' is not installed."));
    };
    if plugin.is_core() {
        return form_error(
            &session,
            &req,
            format!(
                "'{name}' looks like a core plugin — update dokku itself instead. \
                 (Forked replacement under the same name? Use the terminal: \
                 sudo dokku plugin:update {name}.)"
            ),
        );
    }
    if !plugin.enabled {
        return form_error(&session, &req, format!("Plugin '{name}' is disabled."));
    }

    let plan = vec![JobSpec::PluginUpdate {
        name: name.clone(),
        committish: committish.clone(),
    }];

    if !is_confirmed(&form.confirmed) {
        let mut warnings = vec![
            "plugin:update only works for plugins installed from a git repository; \
             tarball installs will fail in the run log."
                .to_owned(),
        ];
        if let Some(committish) = &committish {
            warnings.push(format!(
                "This pins '{name}' to committish {committish}; future updates keep \
                 following it until you update again."
            ));
        }
        return confirm_response(
            &state,
            &session,
            &req,
            ConfirmView {
                csrf_token: String::new(),
                title: format!("Update plugin '{name}'"),
                argv_preview: masked_preview(&plan),
                warnings,
                action: "/plugins/update",
                fields: vec![
                    HiddenField {
                        name: "name",
                        value: name.clone(),
                    },
                    HiddenField {
                        name: "committish",
                        value: form.committish.trim().to_owned(),
                    },
                    HiddenField {
                        name: "show_core",
                        value: form.show_core.trim().to_owned(),
                    },
                ],
                submit_label: "Update plugin".to_owned(),
            },
        )
        .await;
    }

    let completion = RunCompletion {
        success_message: format!("Updated plugin '{name}'."),
        redirect: None,
        refresh: RunRefresh::None,
    };
    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: name.clone(),
                operation: "plugin.update".to_owned(),
                target_kind: TargetKind::Plugin,
                title: format!("Updating plugin '{name}'…"),
                plan,
                completion,
                redactions: Vec::new(),
                refresh_url: Some(list_refresh_url(show_core)),
            },
        )
        .await;
    }
    enqueue_action_run(
        &state,
        &session,
        &name,
        "plugin.update",
        TargetKind::Plugin,
        &plan,
        &completion,
        &[],
    )
    .await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Queued: update plugin '{name}'."),
    );
    Ok(see_other(&plugins_index_url(show_core)))
}

fn parse_committish(raw: &str) -> Result<Option<String>, String> {
    let value = raw.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if is_valid_git_ref(value) {
        Ok(Some(value.to_owned()))
    } else {
        Err("Committish may only contain letters, digits, '.', '_', '/', and '-'.".to_owned())
    }
}

fn is_confirmed(value: &str) -> bool {
    value.trim() == "on"
}

fn truthy_flag(value: &Option<String>) -> bool {
    matches!(value.as_deref(), Some("on" | "1" | "true"))
}

fn show_core_requested(raw: &str) -> bool {
    matches!(raw.trim(), "on" | "1" | "true")
}

/// The list partial URL after a run completes, keeping the operator's
/// core-visibility choice instead of snapping back to the hidden default.
fn list_refresh_url(show_core: bool) -> String {
    if show_core {
        format!("{LIST_PARTIAL_URL}?show_core=on")
    } else {
        LIST_PARTIAL_URL.to_owned()
    }
}

fn plugins_index_url(show_core: bool) -> String {
    if show_core {
        "/plugins?show_core=on".to_owned()
    } else {
        "/plugins".to_owned()
    }
}

/// Renders the plan's argv for the confirm card, with URL credentials masked
/// (the stored job keeps the real URL; only display copies are masked).
fn masked_preview(plan: &[JobSpec]) -> String {
    let commands = plan
        .iter()
        .filter_map(|spec| spec.to_commands().ok())
        .flatten()
        .map(|command| match &command {
            DokkuCommand::PluginInstall {
                url,
                name,
                committish,
            } => DokkuCommand::PluginInstall {
                url: mask_url_credentials(url),
                name: name.clone(),
                committish: committish.clone(),
            },
            other => other.clone(),
        })
        .collect::<Vec<_>>();
    commands
        .iter()
        .map(|command| format!("dokku {}", command.argv().join(" ")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The two-step confirm: without `confirmed=on` the endpoints render this
/// (exact masked argv + warnings + a form that re-posts with
/// `confirmed=on`) instead of enqueueing. htmx gets the modal fragment;
/// no-JS gets a full page.
async fn confirm_response(
    state: &AppState,
    session: &Session,
    req: &HttpRequest,
    mut view: ConfirmView,
) -> Result<HttpResponse, AppError> {
    view.csrf_token = ensure_csrf(session).await?;
    // The confirm form carries the typed URL back in a hidden field, which
    // may hold credentials — never let this response linger in a cache
    // (mirrors the DSN/config reveal responses).
    let mut response = if is_htmx(req) {
        render(&ConfirmPartial { v: view })?
    } else {
        let user = current_user(state, session).await?;
        let csrf_token = view.csrf_token.clone();
        let flash = take_flash(session);
        render(&ConfirmPage {
            email: &user.email,
            csrf_token: &csrf_token,
            flash: flash.as_ref(),
            v: view,
        })?
    };
    response.headers_mut().insert(
        actix_web::http::header::CACHE_CONTROL,
        actix_web::http::header::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

/// Validation errors surface in the modal for htmx requests, as a flash for
/// plain form posts. No dokku command runs for either.
fn form_error(
    session: &Session,
    req: &HttpRequest,
    message: String,
) -> Result<HttpResponse, AppError> {
    if is_htmx(req) {
        return modal_error(message);
    }
    set_flash(session, FlashLevel::Error, message);
    Ok(see_other("/plugins"))
}
