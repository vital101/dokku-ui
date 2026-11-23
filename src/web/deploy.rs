use actix_session::Session;
use actix_web::{HttpRequest, HttpResponse, web};
use askama::Template;
use serde::Deserialize;

use crate::dokku::format_age;
use crate::domain::AppName;
use crate::domain::command::DokkuCommand;
use crate::domain::git::{
    GitBuildMode, has_url_credentials, image_ref_is_mutable, is_valid_archive_url,
    is_valid_git_ref, is_valid_git_remote, is_valid_image_ref, mask_url_credentials,
    remote_secret_fragments,
};
use crate::domain::job::JobSpec;
use crate::domain::parse::{parse_git_public_key, parse_git_report, parse_logs_failed};
use crate::domain::types::GitReport;
use crate::error::AppError;
use crate::settings::Settings;
use crate::storage::deploy_sources::{DeploySource, KIND_ARCHIVE, KIND_IMAGE, KIND_REPO};
use crate::storage::runs::TargetKind;
use crate::storage::snapshots::now_ms;
use crate::web::csrf_form::{CsrfForm, ensure_csrf};
use crate::web::flash::{FlashLevel, FlashMessage, set_flash, take_flash};
use crate::web::fragments::{
    RunCompletion, RunRefresh, RunRequest, current_user, enqueue_action_run, error_fragment,
    is_htmx, modal_error, start_action_run,
};
use crate::web::render::{render, see_other};
use crate::web::state::AppState;

#[derive(Template)]
#[template(path = "apps/deploy.html")]
struct DeployPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    name: &'a str,
    active_tab: &'static str,
}

/// One entry of a "deploy from *" source dropdown. `token` is what the form
/// submits: the raw value when it carries no credentials, or a `stored:`
/// sentinel (`webhook`, `known:<i>`) that the server resolves against the
/// database, so URL credentials never round-trip through the browser.
/// `label` is always the credential-masked display form.
#[derive(Debug, Clone)]
pub struct SourceOption {
    pub token: String,
    pub label: String,
    pub selected: bool,
}

#[derive(Template)]
#[template(path = "apps/partials/deploy.html")]
struct DeployPartial<'a> {
    name: &'a str,
    csrf_token: &'a str,
    push_url: String,
    public_key: Option<String>,
    git: GitReport,
    webhook: Option<super::webhooks::WebhookView>,
    webhook_url: String,
    updated: String,
    can_manage: bool,
    history: Vec<crate::storage::runs::RunSummary>,
    repo_options: Vec<SourceOption>,
    default_ref: String,
    default_build_mode: String,
    image_options: Vec<SourceOption>,
    archive_options: Vec<SourceOption>,
    /// `Some("checked …")` when the last post-deploy health check found the
    /// app not running.
    unhealthy: Option<String>,
    /// Masked label of the previous known-good source, offered as a rollback
    /// target when the last deploy was unhealthy.
    rollback: Option<String>,
}

/// Operations recorded as "deploys" on the app's Deploy tab.
const DEPLOY_OPERATIONS: [&str; 4] = [
    "git.sync",
    "git.from-image",
    "git.from-archive",
    "git.rollback",
];

/// Form select value meaning "use the free-text field instead".
const SOURCE_OTHER: &str = "other";
/// Form select value resolving to the app's configured webhook repository.
const SOURCE_WEBHOOK: &str = "webhook";

fn partial_url(name: &str) -> String {
    format!("/apps/{name}/partials/deploy")
}

/// The git remote for pushing to this app. A non-standard SSH port needs the
/// `ssh://` URL form; scp-style syntax cannot carry a port.
fn push_url(name: &str, settings: &Settings) -> String {
    if settings.dokku_ssh_port == 22 {
        format!(
            "{}@{}:{}",
            settings.dokku_ssh_user, settings.dokku_host, name
        )
    } else {
        format!(
            "ssh://{}@{}:{}/{}",
            settings.dokku_ssh_user, settings.dokku_host, settings.dokku_ssh_port, name
        )
    }
}

/// Keyed tag for a `known:` source sentinel: HMAC-SHA256 over kind + value
/// with the instance secret. Stable regardless of list ordering, and leaks
/// nothing about the value (credentials included).
fn source_sentinel(settings: &Settings, kind: &str, value: &str) -> String {
    use ring::hmac;
    let key = hmac::Key::new(hmac::HMAC_SHA256, settings.secret_key.as_bytes());
    let tag = hmac::sign(&key, format!("{kind}\n{value}").as_bytes());
    tag.as_ref()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The option token for a stored value: a `known:<tag>` sentinel when it
/// carries URL credentials, otherwise the raw value itself.
fn source_token(settings: &Settings, kind: &str, value: &str) -> String {
    if has_url_credentials(value) {
        format!("known:{}", source_sentinel(settings, kind, value))
    } else {
        value.to_owned()
    }
}

/// The dropdown label for a stored value: credentials masked, plus the outcome
/// of the last attempt when known.
fn source_label(value: &str, last_ok: Option<bool>) -> String {
    let masked = mask_url_credentials(value);
    match last_ok {
        Some(true) => format!("{masked} (last deploy ok)"),
        Some(false) => format!("{masked} (last attempt failed)"),
        None => masked,
    }
}

/// Builds a dropdown's options: the `primary` entry (webhook repo, currently
/// deployed image) first and pre-selected, then the known sources from
/// `app_deploy_sources`, skipping labels that duplicate the primary.
fn build_options(
    settings: &Settings,
    kind: &str,
    primary: Option<(String, String)>,
    known: &[DeploySource],
) -> Vec<SourceOption> {
    let mut options = Vec::new();
    if let Some((token, label)) = primary {
        options.push(SourceOption {
            token,
            label,
            selected: true,
        });
    }
    for source in known {
        let label = source_label(&source.value, Some(source.last_ok));
        if options.iter().any(|option| {
            option.label.split(" (").next() == Some(mask_url_credentials(&source.value).as_str())
        }) {
            continue;
        }
        options.push(SourceOption {
            token: source_token(settings, kind, &source.value),
            label,
            selected: options.is_empty(),
        });
    }
    options
}

/// Resolves a source-select token to the actual value. Empty or `other` means
/// the free-text field; `webhook` resolves to the app's configured webhook
/// repo; `known:<i>` indexes the app's stored sources (same ordering the
/// partial rendered); anything else is the raw value itself. Resolved values
/// are still validated by the caller, and the job payload stores the resolved
/// value — never the sentinel.
async fn resolve_source(
    state: &AppState,
    app: &str,
    kind: &str,
    source: &str,
    raw: &str,
) -> Result<String, String> {
    if source.is_empty() || source == SOURCE_OTHER {
        return Ok(raw.trim().to_owned());
    }
    if source == SOURCE_WEBHOOK {
        if kind != KIND_REPO {
            return Err("The webhook source is only valid for repositories.".to_owned());
        }
        let webhook = state
            .webhooks
            .get(app)
            .await
            .map_err(|err| err.to_string())?;
        return webhook
            .map(|webhook| webhook.repo)
            .filter(|repo| !repo.is_empty())
            .ok_or_else(|| "No webhook repository is configured for this app.".to_owned());
    }
    if let Some(tag) = source.strip_prefix("known:") {
        let known = state
            .deploy_sources
            .list(app, kind)
            .await
            .map_err(|err| err.to_string())?;
        return known
            .iter()
            .find(|stored| source_sentinel(&state.settings, kind, &stored.value) == tag)
            .map(|stored| stored.value.clone())
            .ok_or_else(|| "That saved source is no longer available.".to_owned());
    }
    Ok(source.to_owned())
}

/// Records a deploy source as attempted (the executor flips `last_ok` when the
/// run finishes). Best-effort: bookkeeping never blocks the deploy.
async fn record_source(state: &AppState, app: &str, kind: &str, value: &str) {
    if let Err(err) = state.deploy_sources.record(app, kind, value, false).await {
        tracing::warn!(error = %err, "failed to record deploy source");
    }
}

pub async fn page(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<String>,
) -> Result<HttpResponse, AppError> {
    let name = path.into_inner();
    let user = current_user(&state, &session).await?;
    state.snapshot.resolve_app(&name).await?;

    let csrf_token = ensure_csrf(&session).await?;
    let flash = take_flash(&session);
    let page = DeployPage {
        email: &user.email,
        csrf_token: &csrf_token,
        flash: flash.as_ref(),
        name: &name,
        active_tab: "deploy",
    };
    render(&page)
}

pub async fn partial(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<String>,
) -> Result<HttpResponse, AppError> {
    render_partial(&state, &session, &req, path.into_inner()).await
}

/// The deploy panel: git summary, push URL/key, source dropdowns pre-filled
/// from known-good state, webhook config, deploy health banner, and the lazy
/// failed-logs placeholder. All reads are per-request; nothing is snapshotted.
async fn render_partial(
    state: &AppState,
    session: &Session,
    req: &HttpRequest,
    name: String,
) -> Result<HttpResponse, AppError> {
    let user = current_user(state, session).await?;

    let retry_url = partial_url(&name);
    let (snapshot, app) = match state.snapshot.resolve_app(&name).await {
        Ok(resolved) => resolved,
        Err(err) => {
            let message = if err.is_not_found() {
                format!("App '{name}' was not found — it may have been deleted.")
            } else {
                err.to_string()
            };
            return error_fragment(&retry_url, &message);
        }
    };
    let report_output = match state.dokku.exec(&DokkuCommand::GitReport { app }).await {
        Ok(output) => output,
        Err(err) => return error_fragment(&retry_url, &err.to_string()),
    };
    // A host without a generated deploy key exits 1 here; that is a normal
    // state the card explains, not a panel failure.
    let public_key = state
        .dokku
        .exec(&DokkuCommand::GitPublicKey)
        .await
        .ok()
        .and_then(|output| parse_git_public_key(&output.stdout));
    let webhook = match state.webhooks.get(&name).await {
        Ok(webhook) => webhook,
        Err(err) => {
            tracing::warn!(error = %err, "failed to load webhook config");
            None
        }
    };
    let csrf_token = ensure_csrf(session).await?;
    // Recent deploy runs for this app, filtered in SQL so unrelated activity
    // can never crowd older deploys out of the card; a store failure degrades
    // to an empty history card rather than taking the panel down.
    let history = state
        .action_runs
        .list_for_target_operations(
            crate::storage::runs::TargetKind::App,
            &name,
            &DEPLOY_OPERATIONS,
            8,
        )
        .await
        .unwrap_or_default();
    let git = parse_git_report(&report_output.stdout);

    // Known-good sources for the dropdowns: the webhook repo and the
    // currently deployed image are the safest defaults; the stored sources
    // follow. All labels are credential-masked.
    let webhook_repo = webhook.as_ref().map(|webhook| webhook.repo.clone());
    let known_repos = state
        .deploy_sources
        .list(&name, KIND_REPO)
        .await
        .unwrap_or_default();
    let repo_primary = webhook_repo
        .as_ref()
        .filter(|repo| !repo.is_empty())
        .map(|repo| {
            let token = if has_url_credentials(repo) {
                SOURCE_WEBHOOK.to_owned()
            } else {
                repo.clone()
            };
            (token, mask_url_credentials(repo))
        });
    let repo_options = build_options(&state.settings, KIND_REPO, repo_primary, &known_repos);

    let known_images = state
        .deploy_sources
        .list(&name, KIND_IMAGE)
        .await
        .unwrap_or_default();
    let image_primary = (!git.source_image.is_empty()).then(|| {
        (
            git.source_image.clone(),
            format!("{} (currently deployed)", git.source_image),
        )
    });
    let image_options = build_options(&state.settings, KIND_IMAGE, image_primary, &known_images);

    let known_archives = state
        .deploy_sources
        .list(&name, KIND_ARCHIVE)
        .await
        .unwrap_or_default();
    let archive_options = build_options(&state.settings, KIND_ARCHIVE, None, &known_archives);

    let default_ref = webhook
        .as_ref()
        .filter(|webhook| !webhook.branch.is_empty())
        .map(|webhook| webhook.branch.clone())
        .unwrap_or_else(|| git.computed_deploy_branch.clone());
    let default_build_mode = webhook
        .as_ref()
        .and_then(|webhook| GitBuildMode::parse(&webhook.build_mode))
        .unwrap_or(GitBuildMode::BuildIfChanges)
        .as_str()
        .to_owned();

    // Post-deploy health verdict: an unhealthy banner offers a rollback to the
    // previous known-good source.
    let health = state.deploy_sources.health(&name).await.unwrap_or(None);
    let unhealthy = health
        .as_ref()
        .filter(|health| !health.healthy)
        .map(|health| {
            let age_ms = (now_ms() - health.checked_at).max(0) as u64;
            format!(
                "checked {}",
                format_age(std::time::Duration::from_millis(age_ms))
            )
        });
    let rollback = match (&unhealthy, state.deploy_sources.latest_any(&name).await) {
        (Some(_), Ok(Some(latest))) => state
            .deploy_sources
            .previous_ok(&name, &latest.kind, &latest.value)
            .await
            .ok()
            .flatten()
            .map(|value| mask_url_credentials(&value)),
        _ => None,
    };

    let connection = req.connection_info();
    render(&DeployPartial {
        name: &name,
        csrf_token: &csrf_token,
        push_url: push_url(&name, &state.settings),
        public_key,
        webhook: webhook
            .as_ref()
            .map(crate::web::webhooks::WebhookView::from),
        webhook_url: format!(
            "{}://{}/webhooks/github/{}",
            connection.scheme(),
            connection.host(),
            name
        ),
        updated: format_age(snapshot.age()),
        can_manage: user.role.can_manage_apps(),
        history,
        repo_options,
        default_ref,
        default_build_mode,
        image_options,
        archive_options,
        unhealthy,
        rollback,
        git,
    })
}

#[derive(Deserialize)]
pub struct DeployBranchForm {
    #[serde(default)]
    deploy_branch: String,
}

#[derive(Template)]
#[template(path = "apps/partials/failed_logs.html")]
struct FailedLogsPartial<'a> {
    name: &'a str,
    lines: Vec<String>,
}

/// Lazily loaded by the Deploy tab: the last failed deploy's log, fetched on
/// its own so the main panel never waits on it.
pub async fn failed_logs_partial(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<String>,
) -> Result<HttpResponse, AppError> {
    let name = path.into_inner();
    current_user(&state, &session).await?;
    let retry_url = format!("/apps/{name}/partials/failed-logs");
    let (_snapshot, app) = match state.snapshot.resolve_app(&name).await {
        Ok(resolved) => resolved,
        Err(err) => {
            let message = if err.is_not_found() {
                format!("App '{name}' was not found — it may have been deleted.")
            } else {
                err.to_string()
            };
            return error_fragment(&retry_url, &message);
        }
    };
    let output = match state.dokku.exec(&DokkuCommand::LogsFailed { app }).await {
        Ok(output) => output,
        Err(err) => return error_fragment(&retry_url, &err.to_string()),
    };
    render(&FailedLogsPartial {
        name: &name,
        lines: parse_logs_failed(&output.stdout).as_slice().to_vec(),
    })
}

#[derive(Deserialize)]
pub struct SyncForm {
    #[serde(default)]
    repo_source: String,
    #[serde(default)]
    repo: String,
    #[serde(default)]
    git_ref: String,
    #[serde(default)]
    build_mode: String,
    #[serde(default)]
    confirmed: String,
}

#[derive(Deserialize)]
pub struct ImageForm {
    #[serde(default)]
    image_source: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    ack_mutable: String,
    #[serde(default)]
    confirmed: String,
}

#[derive(Deserialize)]
pub struct ArchiveForm {
    #[serde(default)]
    archive_source: String,
    #[serde(default)]
    archive_url: String,
    #[serde(default)]
    confirmed: String,
}

#[derive(Deserialize)]
pub struct RollbackForm {}

fn parse_build_mode(raw: &str) -> Option<GitBuildMode> {
    match raw {
        "build" => Some(GitBuildMode::Build),
        "build-if-changes" => Some(GitBuildMode::BuildIfChanges),
        "" | "no-build" => Some(GitBuildMode::NoBuild),
        _ => None,
    }
}

fn is_confirmed(value: &str) -> bool {
    matches!(value, "on" | "true" | "1")
}

/// One line of the confirm step: what the command does and the exact argv it
/// will run (credentials masked — the stored value keeps them, the preview
/// never shows them).
struct PreviewLine {
    label: &'static str,
    argv: String,
}

struct HiddenField {
    name: String,
    value: String,
}

impl HiddenField {
    fn new(name: &str, value: &str) -> Self {
        Self {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }
}

/// Renders `spec`'s commands the way the executor will run them. Re-runs
/// `to_commands()` so the preview can never show something the executor would
/// reject.
fn deploy_preview(plan: &[JobSpec]) -> Result<Vec<PreviewLine>, crate::domain::job::JobSpecError> {
    let mut lines = Vec::new();
    for spec in plan {
        let label = match spec {
            JobSpec::GitSync { .. } => "Sync from git and deploy",
            JobSpec::GitFromImage { .. } => "Deploy from image",
            JobSpec::GitFromArchive { .. } => "Deploy from archive",
            JobSpec::GitSet { .. } => "Set git property",
            _ => "Run",
        };
        for command in spec.to_commands()? {
            let argv = command
                .argv()
                .iter()
                .map(|arg| mask_url_credentials(arg))
                .collect::<Vec<_>>()
                .join(" ");
            lines.push(PreviewLine { label, argv });
        }
    }
    Ok(lines)
}

/// Everything the confirm step shows. Shared by the htmx modal fragment and
/// the no-JS full page (which `include`s the same partial).
struct ConfirmView {
    csrf_token: String,
    name: String,
    action: String,
    title: String,
    preview: Vec<PreviewLine>,
    warnings: Vec<String>,
    fields: Vec<HiddenField>,
    /// Show the mutable-tag acknowledgement checkbox.
    mutable: bool,
    /// Red run button for actions that replace code without a build.
    danger: bool,
}

#[derive(Template)]
#[template(path = "apps/partials/deploy_confirm.html")]
struct ConfirmPartial {
    v: ConfirmView,
}

#[derive(Template)]
#[template(path = "apps/deploy_confirm.html")]
struct ConfirmPage<'a> {
    email: &'a str,
    csrf_token: &'a str,
    flash: Option<&'a FlashMessage>,
    name: &'a str,
    active_tab: &'static str,
    v: ConfirmView,
}

/// Everything the run endpoints pass to the two-step confirm step.
struct ConfirmRequest<'a> {
    /// Run endpoint segment, e.g. `sync` (`/apps/{name}/deploy/sync`).
    endpoint: &'a str,
    title: &'a str,
    plan: &'a [JobSpec],
    warnings: Vec<String>,
    fields: Vec<HiddenField>,
    /// Show the mutable-tag acknowledgement checkbox.
    mutable: bool,
    /// Red run button for actions that replace code without a build.
    danger: bool,
}

/// The two-step confirm: without `confirmed=on` the run endpoints render this
/// (exact argv + warnings + a form that re-posts with `confirmed=on`) instead
/// of enqueueing. htmx gets the modal fragment; no-JS gets a full page.
async fn confirm_response(
    state: &AppState,
    session: &Session,
    req: &HttpRequest,
    name: &str,
    request: ConfirmRequest<'_>,
) -> Result<HttpResponse, AppError> {
    let preview = match deploy_preview(request.plan) {
        Ok(preview) => preview,
        Err(err) => return modal_error(err.to_string()),
    };
    let csrf_token = ensure_csrf(session).await?;
    let view = ConfirmView {
        csrf_token: csrf_token.clone(),
        name: name.to_owned(),
        action: format!("/apps/{name}/deploy/{}", request.endpoint),
        title: request.title.to_owned(),
        preview,
        warnings: request.warnings,
        fields: request.fields,
        mutable: request.mutable,
        danger: request.danger,
    };
    if is_htmx(req) {
        return render(&ConfirmPartial { v: view });
    }
    let user = current_user(state, session).await?;
    let flash = take_flash(session);
    render(&ConfirmPage {
        email: &user.email,
        csrf_token: &csrf_token,
        flash: flash.as_ref(),
        name,
        active_tab: "deploy",
        v: view,
    })
}

pub async fn sync(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<String>,
    form: CsrfForm<SyncForm>,
) -> Result<HttpResponse, AppError> {
    let name = path.into_inner();
    let form = form.0;
    let repo = match resolve_source(&state, &name, KIND_REPO, &form.repo_source, &form.repo).await {
        Ok(repo) if is_valid_git_remote(&repo) => repo,
        Ok(_) => {
            return reject(
                &session,
                &req,
                &name,
                "Repository must be an https://, ssh://, or git@host:path remote.",
            );
        }
        Err(message) => return reject(&session, &req, &name, &message),
    };
    let git_ref = form.git_ref.trim().to_owned();
    if !git_ref.is_empty() && !is_valid_git_ref(&git_ref) {
        return reject(
            &session,
            &req,
            &name,
            "Git ref may only contain letters, digits, '.', '_', '/', and '-'.",
        );
    }
    let Some(build_mode) = parse_build_mode(form.build_mode.trim()) else {
        return reject(&session, &req, &name, "Unknown build mode.");
    };
    if let Err(err) = AppName::try_from(name.clone()) {
        return reject(&session, &req, &name, &format!("Invalid app name: {err}"));
    }
    let plan = vec![JobSpec::GitSync {
        app: name.clone(),
        repo: repo.clone(),
        git_ref: (!git_ref.is_empty()).then_some(git_ref.clone()),
        build_mode,
    }];
    if !is_confirmed(&form.confirmed) {
        let mut warnings = vec![format!("This replaces the current deployment of '{name}'.")];
        if build_mode == GitBuildMode::NoBuild {
            warnings.push("Build is set to Never — the code is fetched but not built.".to_owned());
        }
        return confirm_response(
            &state,
            &session,
            &req,
            &name,
            ConfirmRequest {
                endpoint: "sync",
                title: "Confirm deploy from git",
                plan: &plan,
                warnings,
                fields: vec![
                    HiddenField::new("repo_source", &form.repo_source),
                    HiddenField::new("repo", &form.repo),
                    HiddenField::new("git_ref", &form.git_ref),
                    HiddenField::new("build_mode", &form.build_mode),
                ],
                mutable: false,
                danger: false,
            },
        )
        .await;
    }
    let redactions = remote_secret_fragments(&repo);
    record_source(&state, &name, KIND_REPO, &repo).await;
    run_deploy(
        &state,
        &session,
        &req,
        name.clone(),
        plan,
        "git.sync",
        "Syncing from git for",
        "Synced from git",
        "sync from git",
        redactions,
    )
    .await
}

pub async fn from_image(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<String>,
    form: CsrfForm<ImageForm>,
) -> Result<HttpResponse, AppError> {
    let name = path.into_inner();
    let form = form.0;
    let image =
        match resolve_source(&state, &name, KIND_IMAGE, &form.image_source, &form.image).await {
            Ok(image) if is_valid_image_ref(&image) => image,
            Ok(_) => {
                return reject(
                    &session,
                    &req,
                    &name,
                    "Image must be a registry reference like ghcr.io/org/app:tag.",
                );
            }
            Err(message) => return reject(&session, &req, &name, &message),
        };
    if let Err(err) = AppName::try_from(name.clone()) {
        return reject(&session, &req, &name, &format!("Invalid app name: {err}"));
    }
    let mutable = image_ref_is_mutable(&image);
    let plan = vec![JobSpec::GitFromImage {
        app: name.clone(),
        image: image.clone(),
    }];
    if !is_confirmed(&form.confirmed) {
        let mut warnings = vec![
            format!("This replaces the current deployment of '{name}'."),
            "No build runs — the image is deployed as-is.".to_owned(),
        ];
        if mutable {
            warnings.push(
                "The tag is mutable (latest or untagged) and can change under you.".to_owned(),
            );
        }
        return confirm_response(
            &state,
            &session,
            &req,
            &name,
            ConfirmRequest {
                endpoint: "from-image",
                title: "Confirm deploy from image",
                plan: &plan,
                warnings,
                fields: vec![
                    HiddenField::new("image_source", &form.image_source),
                    HiddenField::new("image", &form.image),
                ],
                mutable,
                danger: true,
            },
        )
        .await;
    }
    if mutable && !is_confirmed(&form.ack_mutable) {
        return reject(
            &session,
            &req,
            &name,
            "This image tag is mutable (latest or untagged); confirm the acknowledgement to deploy it.",
        );
    }
    record_source(&state, &name, KIND_IMAGE, &image).await;
    run_deploy(
        &state,
        &session,
        &req,
        name.clone(),
        plan,
        "git.from-image",
        "Deploying from image for",
        "Deployed from image",
        "deploy from image",
        Vec::new(),
    )
    .await
}

pub async fn from_archive(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<String>,
    form: CsrfForm<ArchiveForm>,
) -> Result<HttpResponse, AppError> {
    let name = path.into_inner();
    let form = form.0;
    let archive_url = match resolve_source(
        &state,
        &name,
        KIND_ARCHIVE,
        &form.archive_source,
        &form.archive_url,
    )
    .await
    {
        Ok(url) if is_valid_archive_url(&url) => url,
        Ok(_) => {
            return reject(
                &session,
                &req,
                &name,
                "Archive URL must be an https:// URL to a tar, tar.gz, or zip file.",
            );
        }
        Err(message) => return reject(&session, &req, &name, &message),
    };
    if let Err(err) = AppName::try_from(name.clone()) {
        return reject(&session, &req, &name, &format!("Invalid app name: {err}"));
    }
    let plan = vec![JobSpec::GitFromArchive {
        app: name.clone(),
        archive_url: archive_url.clone(),
    }];
    if !is_confirmed(&form.confirmed) {
        return confirm_response(
            &state,
            &session,
            &req,
            &name,
            ConfirmRequest {
                endpoint: "from-archive",
                title: "Confirm deploy from archive",
                plan: &plan,
                warnings: vec![
                    format!("This replaces the current deployment of '{name}'."),
                    "No build runs — the archive is deployed as-is.".to_owned(),
                ],
                fields: vec![
                    HiddenField::new("archive_source", &form.archive_source),
                    HiddenField::new("archive_url", &form.archive_url),
                ],
                mutable: false,
                danger: true,
            },
        )
        .await;
    }
    let redactions = remote_secret_fragments(&archive_url);
    record_source(&state, &name, KIND_ARCHIVE, &archive_url).await;
    run_deploy(
        &state,
        &session,
        &req,
        name.clone(),
        plan,
        "git.from-archive",
        "Deploying from archive for",
        "Deployed from archive",
        "deploy from archive",
        redactions,
    )
    .await
}

/// Re-deploys the previous known-good source (the `last_ok` entry of the same
/// kind as the most recent attempt, excluding that attempt). Shown as a button
/// on the unhealthy banner; the action itself is a deliberate click on a
/// known-good value, so it goes straight to the run modal.
pub async fn rollback(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<String>,
    _form: CsrfForm<RollbackForm>,
) -> Result<HttpResponse, AppError> {
    let name = path.into_inner();
    if let Err(err) = AppName::try_from(name.clone()) {
        return reject(&session, &req, &name, &format!("Invalid app name: {err}"));
    }
    let latest = match state.deploy_sources.latest_any(&name).await {
        Ok(Some(latest)) => latest,
        Ok(None) => {
            return reject(
                &session,
                &req,
                &name,
                "No deploy sources recorded for this app yet.",
            );
        }
        Err(err) => return reject(&session, &req, &name, &err.to_string()),
    };
    let previous = match state
        .deploy_sources
        .previous_ok(&name, &latest.kind, &latest.value)
        .await
    {
        Ok(Some(previous)) => previous,
        Ok(None) => {
            return reject(
                &session,
                &req,
                &name,
                "No previous known-good source to roll back to.",
            );
        }
        Err(err) => return reject(&session, &req, &name, &err.to_string()),
    };
    // Stored values were validated at enqueue time; re-validate fail-closed.
    let plan = match latest.kind.as_str() {
        KIND_REPO if is_valid_git_remote(&previous) => vec![JobSpec::GitSync {
            app: name.clone(),
            repo: previous.clone(),
            git_ref: None,
            build_mode: GitBuildMode::BuildIfChanges,
        }],
        KIND_IMAGE if is_valid_image_ref(&previous) => vec![JobSpec::GitFromImage {
            app: name.clone(),
            image: previous.clone(),
        }],
        KIND_ARCHIVE if is_valid_archive_url(&previous) => vec![JobSpec::GitFromArchive {
            app: name.clone(),
            archive_url: previous.clone(),
        }],
        _ => {
            return reject(
                &session,
                &req,
                &name,
                "The stored rollback source failed validation.",
            );
        }
    };
    let redactions = remote_secret_fragments(&previous);
    record_source(&state, &name, &latest.kind, &previous).await;
    run_deploy(
        &state,
        &session,
        &req,
        name.clone(),
        plan,
        "git.rollback",
        "Rolling back",
        "Rolled back",
        "rollback",
        redactions,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_deploy(
    state: &AppState,
    session: &Session,
    req: &HttpRequest,
    name: String,
    plan: Vec<JobSpec>,
    operation: &str,
    title: &str,
    success: &str,
    queued: &str,
    redactions: Vec<String>,
) -> Result<HttpResponse, AppError> {
    let title = format!("{title} {name}…");
    let success_message = format!("{success} ('{name}')");
    let completion = RunCompletion {
        success_message,
        redirect: None,
        refresh: RunRefresh::Reports,
    };
    if is_htmx(req) {
        return start_action_run(
            state,
            session,
            &RunRequest {
                subject: name.clone(),
                operation: operation.to_owned(),
                target_kind: TargetKind::App,
                title,
                plan,
                completion,
                redactions,
                refresh_url: Some(partial_url(&name)),
            },
        )
        .await;
    }
    enqueue_action_run(
        state,
        session,
        &name,
        operation,
        TargetKind::App,
        &plan,
        &completion,
        &redactions,
    )
    .await?;
    set_flash(
        session,
        FlashLevel::Success,
        format!("Queued: {queued} for {name}."),
    );
    Ok(see_other(&format!("/apps/{name}/deploy")))
}

pub async fn set_branch(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<String>,
    form: CsrfForm<DeployBranchForm>,
) -> Result<HttpResponse, AppError> {
    let name = path.into_inner();
    let value = form.0.deploy_branch.trim().to_owned();
    if !value.is_empty() && !is_valid_git_ref(&value) {
        return reject(
            &session,
            &req,
            &name,
            "Deploy branch may only contain letters, digits, '.', '_', '/', and '-'.",
        );
    }
    if let Err(err) = AppName::try_from(name.clone()) {
        return reject(&session, &req, &name, &format!("Invalid app name: {err}"));
    }
    let plan = vec![JobSpec::GitSet {
        app: name.clone(),
        property: crate::domain::git::DEPLOY_BRANCH_PROPERTY.to_owned(),
        value: (!value.is_empty()).then_some(value),
    }];
    let completion = RunCompletion {
        success_message: format!("Deploy branch updated for '{name}'."),
        redirect: None,
        refresh: RunRefresh::None,
    };
    if is_htmx(&req) {
        return start_action_run(
            &state,
            &session,
            &RunRequest {
                subject: name.clone(),
                operation: "git.set".to_owned(),
                target_kind: TargetKind::App,
                title: format!("Updating deploy branch for {name}…"),
                plan,
                completion,
                redactions: Vec::new(),
                refresh_url: Some(partial_url(&name)),
            },
        )
        .await;
    }
    enqueue_action_run(
        &state,
        &session,
        &name,
        "git.set",
        TargetKind::App,
        &plan,
        &completion,
        &[],
    )
    .await?;
    set_flash(
        &session,
        FlashLevel::Success,
        format!("Queued: update deploy branch for {name}."),
    );
    Ok(see_other(&format!("/apps/{name}/deploy")))
}

fn reject(
    session: &Session,
    req: &HttpRequest,
    name: &str,
    message: &str,
) -> Result<HttpResponse, AppError> {
    if is_htmx(req) {
        return modal_error(message);
    }
    set_flash(session, FlashLevel::Error, message.to_owned());
    Ok(see_other(&format!("/apps/{name}/deploy")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(port: u16) -> Settings {
        Settings::from_map(&std::collections::HashMap::from([(
            "DOKKU_SSH_PORT".to_owned(),
            port.to_string(),
        )]))
        .expect("settings")
    }

    #[test]
    fn push_url_uses_scp_style_on_the_default_port() {
        let settings = Settings::from_map(&std::collections::HashMap::from([
            ("DOKKU_HOST".to_owned(), "dokku.example.com".to_owned()),
            ("DOKKU_SSH_USER".to_owned(), "dokku".to_owned()),
        ]))
        .expect("settings");
        assert_eq!(
            push_url("alpha", &settings),
            "dokku@dokku.example.com:alpha"
        );
    }

    #[test]
    fn push_url_uses_ssh_scheme_on_a_custom_port() {
        let settings = settings(2222);
        assert_eq!(
            push_url("alpha", &settings),
            "ssh://dokku@host.docker.internal:2222/alpha"
        );
    }

    #[test]
    fn source_tokens_use_sentinels_only_for_credentialed_values() {
        let settings = Settings::from_map(&std::collections::HashMap::new()).expect("settings");
        assert_eq!(
            source_token(&settings, KIND_REPO, "https://github.com/org/repo.git"),
            "https://github.com/org/repo.git"
        );
        let sentinel = source_token(
            &settings,
            KIND_REPO,
            "https://user:tok3n@github.com/org/repo.git",
        );
        assert!(sentinel.starts_with("known:"), "{sentinel}");
        assert!(
            !sentinel.contains("tok3n"),
            "the sentinel leaks nothing: {sentinel}"
        );
        // Stable for the same kind+value, different across kinds.
        assert_eq!(
            sentinel,
            source_token(
                &settings,
                KIND_REPO,
                "https://user:tok3n@github.com/org/repo.git"
            )
        );
        assert_ne!(
            sentinel,
            source_token(
                &settings,
                KIND_ARCHIVE,
                "https://user:tok3n@github.com/org/repo.git"
            )
        );
    }

    #[test]
    fn build_options_puts_primary_first_and_dedupes_by_masked_label() {
        let settings = Settings::from_map(&std::collections::HashMap::new()).expect("settings");
        let known = vec![
            DeploySource {
                kind: KIND_REPO.to_owned(),
                value: "https://github.com/org/repo.git".to_owned(),
                last_ok: true,
                used_at: 2,
            },
            DeploySource {
                kind: KIND_REPO.to_owned(),
                value: "https://github.com/org/other.git".to_owned(),
                last_ok: false,
                used_at: 1,
            },
        ];
        let options = build_options(
            &settings,
            KIND_REPO,
            Some((
                "https://github.com/org/repo.git".to_owned(),
                "https://github.com/org/repo.git".to_owned(),
            )),
            &known,
        );
        assert_eq!(options.len(), 2, "the primary dedupes the same repo");
        assert!(options[0].selected);
        assert!(!options[1].selected);
        assert_eq!(options[1].token, "https://github.com/org/other.git");
        assert!(options[1].label.contains("last attempt failed"));

        let empty = build_options(&settings, KIND_REPO, None, &[]);
        assert!(empty.is_empty(), "no known sources: the form offers Other…");
    }

    #[test]
    fn preview_masks_url_credentials_in_argv() {
        let plan = vec![JobSpec::GitSync {
            app: "alpha".to_owned(),
            repo: "https://alice:tok3n@github.com/org/repo.git".to_owned(),
            git_ref: Some("main".to_owned()),
            build_mode: GitBuildMode::Build,
        }];
        let lines = deploy_preview(&plan).expect("preview");
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0].argv,
            "git:sync --build alpha https://***@github.com/org/repo.git main"
        );
        assert!(!lines[0].argv.contains("tok3n"));
    }
}
