use std::time::{Duration, Instant};

use actix_session::Session;
use actix_web::http::StatusCode;
use actix_web::{HttpRequest, HttpResponse, web};
use askama::Template;
use futures_util::StreamExt;
use serde::Deserialize;
use tokio::sync::mpsc;

use crate::dokku::client::{TerminalCommand, TerminalEvent};
use crate::dokku::{DokkuClient, app_containers};
use crate::domain::AppName;
use crate::domain::terminal::{TerminalSize, TerminalTarget, is_valid_terminal_ticket};
use crate::domain::types::ContainerDetails;
use crate::error::AppError;
use crate::storage::instance_settings::{InstanceSettingsRepo, SqliteInstanceSettingsRepo};
use crate::storage::runs::{Actor, NewRun, RunOutcome, SqliteRunsRepo, TargetKind};
use crate::storage::terminal_tickets::SqliteTerminalTickets;
use crate::web::csrf_form::{CsrfForm, ensure_csrf};
use crate::web::fragments::{current_user, modal_error, reauth_valid_here};
use crate::web::render::render;
use crate::web::state::AppState;

/// How often an idle WebSocket pings the browser (browsers answer Pong
/// automatically, keeping reverse proxies from timing out the upgrade).
const WS_PING_INTERVAL: Duration = Duration::from_secs(30);
/// A browser that stops answering pings is treated as gone and its SSH
/// channel is closed.
const WS_CLIENT_TIMEOUT: Duration = Duration::from_secs(90);
/// Keeps a running terminal's audit row from being swept as an orphan.
const RUN_HEARTBEAT: Duration = Duration::from_secs(60);
/// Largest accepted binary input frame from the browser.
const MAX_INPUT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTerminal {
    pub target: TerminalTarget,
    /// The concrete container name shown in the modal header (e.g.
    /// `alpha.web.1`), resolved from live `ps:inspect` output.
    pub label: String,
}

#[derive(Deserialize)]
pub struct TerminalQuery {
    #[serde(default)]
    pub container: Option<String>,
    #[serde(default)]
    pub process: Option<String>,
}

impl TerminalQuery {
    fn target(&self) -> Result<TerminalTarget, String> {
        match (self.container.as_deref(), self.process.as_deref()) {
            (Some(container), None) => {
                TerminalTarget::container(container).map_err(|err| err.to_string())
            }
            (None, Some(process)) => {
                TerminalTarget::process(process).map_err(|err| err.to_string())
            }
            _ => Err("Choose a running container.".to_owned()),
        }
    }
}

#[derive(Template)]
#[template(path = "apps/partials/terminal_modal.html")]
struct TerminalModalPartial<'a> {
    name: &'a str,
    csrf_token: &'a str,
    target_kind: &'a str,
    target_value: &'a str,
    container_name: &'a str,
}

#[derive(Deserialize)]
pub struct TerminalTicketForm {
    pub target_kind: String,
    pub target: String,
}

#[derive(Deserialize)]
pub struct TerminalWsQuery {
    #[serde(default)]
    pub ticket: String,
    #[serde(default)]
    pub cols: Option<String>,
    #[serde(default)]
    pub rows: Option<String>,
}

/// Live `ps:inspect` resolution shared by the modal and ticket endpoints.
/// Re-checking at ticket issue closes the race where a container stops after
/// the modal was rendered.
pub fn resolve_target(
    app: &AppName,
    containers: &[ContainerDetails],
    target: TerminalTarget,
) -> Result<ResolvedTerminal, String> {
    match &target {
        TerminalTarget::Container(id) => {
            let Some(container) = containers.iter().find(|container| {
                // `ps:inspect` is truncated to the 12-char short id; accept
                // both that form and longer ids sharing the same prefix.
                !container.id_short.is_empty()
                    && id.as_str().starts_with(container.id_short.as_str())
            }) else {
                return Err("That container is no longer part of this app.".to_owned());
            };
            if container.state != "running" {
                return Err(format!("Container `{}` is not running.", container.name));
            }
            Ok(ResolvedTerminal {
                label: container.name.clone(),
                target,
            })
        }
        TerminalTarget::Process(process) => {
            let container = containers.iter().find(|container| {
                container.state == "running"
                    && container_matches_process(app.as_str(), process, &container.name)
            });
            match container {
                Some(container) => Ok(ResolvedTerminal {
                    label: container.name.clone(),
                    target,
                }),
                None => Err(format!(
                    "No running containers for process type `{process}`."
                )),
            }
        }
    }
}

fn container_matches_process(app: &str, process: &str, container_name: &str) -> bool {
    container_name
        .strip_prefix(app)
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_prefix(process))
        .and_then(|rest| rest.strip_prefix('.'))
        .is_some_and(|instance| {
            !instance.is_empty() && instance.chars().all(|c| c.is_ascii_digit())
        })
}

/// The htmx modal fragment. With a valid re-auth window it resolves the
/// target from live `ps:inspect` and renders the terminal; otherwise it swaps
/// the reauth form into the modal and remembers the target in `next` so the
/// Processes page reopens the terminal automatically after verification.
pub async fn modal(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<String>,
    query: web::Query<TerminalQuery>,
) -> Result<HttpResponse, AppError> {
    let name = path.into_inner();
    current_user(&state, &session).await?;
    AppName::try_from(name.as_str()).map_err(|_| AppError::NotFound)?;

    if !state.settings.terminal_enabled {
        return modal_error("Interactive terminals are disabled.");
    }

    let target = match query.target() {
        Ok(target) => target,
        Err(message) => return modal_error(message),
    };
    let csrf_token = ensure_csrf(&session).await?;

    if !reauth_valid_here(&session) {
        let next = modal_reauth_next(&name, &target);
        return crate::web::reauth::reauth_partial_response(&csrf_token, &next, None);
    }

    let (_snapshot, app) = state.snapshot.resolve_app(&name).await?;
    let containers = match app_containers(&*state.dokku, app.clone()).await {
        Ok(containers) => containers,
        Err(err) => return modal_error(format!("Failed to inspect containers: {err}")),
    };
    let resolved = match resolve_target(&app, &containers, target) {
        Ok(resolved) => resolved,
        Err(message) => return modal_error(message),
    };
    let mut response = render(&TerminalModalPartial {
        name: &name,
        csrf_token: &csrf_token,
        target_kind: resolved.target.kind(),
        target_value: resolved.target.value(),
        container_name: &resolved.label,
    })?;
    no_store(&mut response);
    Ok(response)
}

/// The `next` target for the reauth round trip: the Processes page carrying
/// the validated target, which auto-opens the terminal modal after reload.
fn modal_reauth_next(name: &str, target: &TerminalTarget) -> String {
    let query = serde_urlencoded::to_string([("open_terminal", target.tagged())])
        .unwrap_or_else(|_| format!("open_terminal={}", target.tagged()));
    format!("/apps/{name}/processes?{query}")
}

/// Mints a single-use terminal ticket after CSRF, re-auth, and live target
/// validation. The browser redeems it immediately on the WebSocket handshake.
pub async fn ticket(
    state: web::Data<AppState>,
    session: Session,
    path: web::Path<String>,
    form: CsrfForm<TerminalTicketForm>,
) -> Result<HttpResponse, AppError> {
    let name = path.into_inner();
    let user = current_user(&state, &session).await?;
    let form = form.0;
    AppName::try_from(name.as_str()).map_err(|_| AppError::NotFound)?;

    if !state.settings.terminal_enabled {
        return Ok(json_error(
            StatusCode::NOT_FOUND,
            "Interactive terminals are disabled.",
        ));
    }
    if !user.role.can_manage_apps() {
        return Ok(json_error(
            StatusCode::FORBIDDEN,
            "Your role does not allow opening terminals.",
        ));
    }
    if !reauth_valid_here(&session) {
        return Ok(json_error(
            StatusCode::FORBIDDEN,
            "Verify your password again to open a terminal.",
        ));
    }
    let target = match TerminalTarget::parse_kind(&form.target_kind, &form.target) {
        Ok(target) => target,
        Err(err) => return Ok(json_error(StatusCode::BAD_REQUEST, err.to_string())),
    };

    let (_snapshot, app) = match state.snapshot.resolve_app(&name).await {
        Ok(resolved) => resolved,
        Err(err) => {
            let status = if err.is_not_found() {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_GATEWAY
            };
            return Ok(json_error(status, err.to_string()));
        }
    };
    let containers = match app_containers(&*state.dokku, app.clone()).await {
        Ok(containers) => containers,
        Err(err) => return Ok(json_error(StatusCode::BAD_GATEWAY, err.to_string())),
    };
    if let Err(message) = resolve_target(&app, &containers, target.clone()) {
        return Ok(json_error(StatusCode::CONFLICT, message));
    }

    let tickets = SqliteTerminalTickets::new(state.db.clone());
    let issued = tickets
        .issue(user.id, app.as_str(), target.kind(), target.value())
        .await?;
    let body = serde_json::json!({ "ticket": issued.token });
    Ok(json_response(StatusCode::OK, body))
}

/// The WebSocket endpoint: validates the single-use ticket and Origin, then
/// bridges raw browser bytes and resize controls to an SSH PTY session while
/// recording the session in the audit trail.
pub async fn ws(
    state: web::Data<AppState>,
    session: Session,
    req: HttpRequest,
    path: web::Path<String>,
    query: web::Query<TerminalWsQuery>,
    payload: web::Payload,
) -> Result<HttpResponse, AppError> {
    let name = path.into_inner();
    let user = current_user(&state, &session).await?;
    let app = AppName::try_from(name.as_str()).map_err(|_| AppError::NotFound)?;
    if !state.settings.terminal_enabled {
        return Err(AppError::NotFound);
    }
    if !is_valid_terminal_ticket(&query.ticket) {
        return Err(AppError::Forbidden);
    }

    let host = req
        .headers()
        .get(actix_web::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            req.uri()
                .authority()
                .map(|authority| authority.as_str().to_owned())
        })
        .ok_or_else(|| AppError::BadRequest("missing Host header".into()))?;
    let origin = req
        .headers()
        .get(actix_web::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .ok_or(AppError::Forbidden)?;
    let public_url = SqliteInstanceSettingsRepo::new(state.db.clone())
        .load()
        .await
        .ok()
        .and_then(|settings| settings.public_url);
    if !origin_allowed(origin, &host, public_url.as_deref()) {
        return Err(AppError::Forbidden);
    }

    let tickets = SqliteTerminalTickets::new(state.db.clone());
    let Some(ticket) = tickets.consume(&query.ticket).await? else {
        return Err(AppError::Forbidden);
    };
    if ticket.user_id != user.id || ticket.app != app.as_str() {
        return Err(AppError::Forbidden);
    }
    let target = TerminalTarget::parse_kind(&ticket.target_kind, &ticket.target_value)
        .map_err(|_| AppError::Forbidden)?;

    let actor = Actor {
        user_id: Some(user.id),
        email: Some(user.email.clone()),
    };
    let run_id = state
        .action_runs
        .insert_with(&NewRun {
            subject: app.as_str().to_owned(),
            operation: "app.enter".to_owned(),
            target_kind: TargetKind::App,
            actor,
            parent_run_id: None,
        })
        .await?;
    let start_line = format!(
        "Started terminal session for {} `{}`.",
        target.kind(),
        target.value()
    );
    let _ = state
        .action_runs
        .append_line(&run_id, 0, &start_line, &[])
        .await;

    let initial_size = TerminalSize::from_query(query.cols.as_deref(), query.rows.as_deref());
    let (response, ws_session, msg_stream) = match actix_ws::handle(&req, payload) {
        Ok(parts) => parts,
        Err(_) => {
            finish_terminal_run(
                &state.action_runs,
                &run_id,
                false,
                "Terminal WebSocket handshake failed.",
            )
            .await;
            return Err(AppError::BadRequest(
                "websocket handshake failed".to_owned(),
            ));
        }
    };

    let app_name = app.clone();
    let dokku = state.dokku.clone();
    let action_runs = state.action_runs.clone();
    actix_web::rt::spawn(async move {
        run_terminal_ws(
            TerminalWsArgs {
                app: app_name,
                target,
                initial_size,
                dokku,
                action_runs,
                run_id,
            },
            ws_session,
            msg_stream,
        )
        .await;
    });

    Ok(response)
}

struct TerminalWsArgs {
    app: AppName,
    target: TerminalTarget,
    initial_size: TerminalSize,
    dokku: std::sync::Arc<dyn DokkuClient>,
    action_runs: std::sync::Arc<SqliteRunsRepo>,
    run_id: String,
}

async fn run_terminal_ws(
    args: TerminalWsArgs,
    mut session: actix_ws::Session,
    msg_stream: actix_ws::MessageStream,
) {
    let TerminalWsArgs {
        app,
        target,
        initial_size,
        dokku,
        action_runs,
        run_id,
    } = args;
    let mut msg_stream = msg_stream
        .max_frame_size(MAX_INPUT_BYTES)
        .aggregate_continuations()
        .max_continuation_size(MAX_INPUT_BYTES);
    let (cmd_tx, cmd_rx) = mpsc::channel::<TerminalCommand>(64);
    let (evt_tx, mut evt_rx) = mpsc::channel::<TerminalEvent>(64);
    let command = crate::domain::command::DokkuCommand::Enter {
        app: app.clone(),
        target: target.clone(),
    };
    let ssh_events = evt_tx.clone();
    tokio::spawn(async move {
        let result = dokku
            .open_terminal(&command, initial_size, cmd_rx, ssh_events.clone())
            .await;
        if let Err(err) = result
            && !matches!(err, crate::dokku::DokkuError::StreamClosed)
        {
            let _ = ssh_events
                .send(TerminalEvent::Closed {
                    ok: false,
                    message: format!("Terminal session failed: {err}"),
                })
                .await;
        }
    });

    let mut audit_finished = false;
    let mut final_outcome: Option<(bool, String)> = None;
    let mut next_ping = tokio::time::Instant::now() + WS_PING_INTERVAL;
    let mut last_client_activity = Instant::now();
    let mut heartbeat =
        tokio::time::interval_at(tokio::time::Instant::now() + RUN_HEARTBEAT, RUN_HEARTBEAT);

    loop {
        tokio::select! {
            msg = msg_stream.next() => match msg {
                Some(Ok(actix_ws::AggregatedMessage::Binary(bytes))) => {
                    last_client_activity = Instant::now();
                    if bytes.len() > MAX_INPUT_BYTES {
                        let message = "Terminal input frame too large.".to_owned();
                        let _ = session.text(ended_control(false, &message)).await;
                        final_outcome = Some((false, message));
                        break;
                    }
                    if cmd_tx.send(TerminalCommand::Data(bytes.to_vec())).await.is_err() {
                        final_outcome = Some((true, "Terminal session ended.".to_owned()));
                        break;
                    }
                }
                Some(Ok(actix_ws::AggregatedMessage::Text(text))) => {
                    last_client_activity = Instant::now();
                    if let Some(command) = parse_client_control(text.as_ref())
                        && cmd_tx.send(command).await.is_err()
                    {
                        final_outcome = Some((true, "Terminal session ended.".to_owned()));
                        break;
                    }
                }
                Some(Ok(actix_ws::AggregatedMessage::Ping(bytes))) => {
                    last_client_activity = Instant::now();
                    let _ = session.pong(&bytes).await;
                }
                Some(Ok(actix_ws::AggregatedMessage::Pong(_))) => {
                    last_client_activity = Instant::now();
                }
                Some(Ok(actix_ws::AggregatedMessage::Close(_))) => {
                    final_outcome = Some((true, "Terminal session closed.".to_owned()));
                    break;
                }
                Some(Err(_)) => {
                    final_outcome = Some((false, "Terminal connection lost.".to_owned()));
                    break;
                }
                None => {
                    final_outcome = Some((true, "Terminal session closed.".to_owned()));
                    break;
                }
            },
            evt = evt_rx.recv() => match evt {
                Some(TerminalEvent::Output(data)) => {
                    // A browser that stops draining TCP can block this sink
                    // send; bound it so the WS loop still notices dead viewers
                    // and can close the session.
                    match tokio::time::timeout(WS_CLIENT_TIMEOUT, session.binary(data)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => {
                            final_outcome = Some((true, "Terminal session closed.".to_owned()));
                            break;
                        }
                        Err(_) => {
                            final_outcome = Some((false, "Terminal connection timed out.".to_owned()));
                            break;
                        }
                    }
                }
                Some(TerminalEvent::Closed { ok, message }) => {
                    let control = ended_control(ok, &message);
                    let _ = session.text(control).await;
                    finish_terminal_run(&action_runs, &run_id, ok, &message).await;
                    audit_finished = true;
                    let _ = session.clone().close(None).await;
                    break;
                }
                None => {
                    if !audit_finished {
                        let message = "Terminal session ended unexpectedly.".to_owned();
                        let control = ended_control(false, &message);
                        let _ = session.text(control).await;
                        finish_terminal_run(&action_runs, &run_id, false, &message).await;
                        audit_finished = true;
                        let _ = session.clone().close(None).await;
                    }
                    break;
                }
            },
            _ = tokio::time::sleep_until(next_ping) => {
                if last_client_activity.elapsed() >= WS_CLIENT_TIMEOUT {
                    let message = "Terminal connection timed out.".to_owned();
                    let control = ended_control(false, &message);
                    let _ = session.text(control).await;
                    finish_terminal_run(&action_runs, &run_id, false, &message).await;
                    audit_finished = true;
                    let _ = session.clone().close(None).await;
                    break;
                }
                if session.ping(b"").await.is_err() {
                    final_outcome = Some((true, "Terminal session closed.".to_owned()));
                    break;
                }
                next_ping = tokio::time::Instant::now() + WS_PING_INTERVAL;
            }
            _ = heartbeat.tick() => {
                let _ = action_runs.touch(&run_id).await;
            }
        }
    }

    let _ = cmd_tx.try_send(TerminalCommand::Close);
    if !audit_finished {
        let (ok, message) = final_outcome.unwrap_or((true, "Terminal session closed.".to_owned()));
        finish_terminal_run(&action_runs, &run_id, ok, &message).await;
        let _ = session.close(None).await;
    }
}

async fn finish_terminal_run(action_runs: &SqliteRunsRepo, run_id: &str, ok: bool, message: &str) {
    let _ = action_runs.append_line(run_id, 1, message, &[]).await;
    let _ = action_runs
        .finish(
            run_id,
            &RunOutcome {
                ok,
                message: message.to_owned(),
                redirect: None,
            },
        )
        .await;
}

/// Parses a browser text control frame. Unknown/invalid messages are ignored
/// rather than killing an active shell; resize dimensions are clamped.
fn parse_client_control(text: &str) -> Option<TerminalCommand> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    if value.get("type")?.as_str()? != "resize" {
        return None;
    }
    let cols = u32::try_from(value.get("cols")?.as_u64()?).ok()?;
    let rows = u32::try_from(value.get("rows")?.as_u64()?).ok()?;
    Some(TerminalCommand::Resize(TerminalSize::clamped(cols, rows)))
}

fn ended_control(ok: bool, message: &str) -> String {
    serde_json::json!({
        "type": "ended",
        "ok": ok,
        "message": message,
    })
    .to_string()
}

/// Same-origin check for the WebSocket handshake. The browser must send an
/// Origin whose authority matches the request Host (or the configured public
/// URL authority when the UI sits behind a rewriting proxy).
fn origin_allowed(origin: &str, host: &str, public_url: Option<&str>) -> bool {
    let Some(origin_authority) = origin_authority(origin) else {
        return false;
    };
    if origin_authority.eq_ignore_ascii_case(host.trim()) {
        return true;
    }
    public_url
        .and_then(url_authority)
        .is_some_and(|allowed| origin_authority.eq_ignore_ascii_case(allowed))
}

/// Origin serialization is `scheme://authority` with no path/query.
fn origin_authority(origin: &str) -> Option<&str> {
    let (scheme, rest) = origin.split_once("://")?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        || rest.is_empty()
        || rest.contains(['/', '?', '#'])
    {
        return None;
    }
    Some(rest)
}

fn url_authority(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    (!authority.is_empty()).then_some(authority)
}

fn json_response(status: StatusCode, body: serde_json::Value) -> HttpResponse {
    let mut response = HttpResponse::build(status)
        .content_type("application/json")
        .body(body.to_string());
    no_store(&mut response);
    response
}

fn json_error(status: StatusCode, message: impl AsRef<str>) -> HttpResponse {
    json_response(status, serde_json::json!({ "error": message.as_ref() }))
}

fn no_store(response: &mut HttpResponse) {
    response.headers_mut().insert(
        actix_web::http::header::CACHE_CONTROL,
        actix_web::http::header::HeaderValue::from_static("no-store"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> AppName {
        AppName::try_from(name).expect("valid app")
    }

    fn container(id: &str, name: &str, state: &str) -> ContainerDetails {
        ContainerDetails {
            id_short: id.to_owned(),
            name: name.to_owned(),
            image: "img".to_owned(),
            state: state.to_owned(),
            started_at: String::new(),
            restart_count: 0,
            oom_killed: false,
            exit_code: 0,
        }
    }

    #[test]
    fn resolve_container_requires_a_running_container_in_the_app() {
        let containers = vec![
            container("b1a216b5b1d4", "alpha.web.1", "running"),
            container("c9f8e7d6c5b4", "alpha.worker.1", "exited"),
        ];
        let resolved = resolve_target(
            &app("alpha"),
            &containers,
            TerminalTarget::container("b1a216b5b1d4").expect("target"),
        )
        .expect("running container");
        assert_eq!(resolved.label, "alpha.web.1");

        assert!(
            resolve_target(
                &app("alpha"),
                &containers,
                TerminalTarget::container("c9f8e7d6c5b4").expect("target"),
            )
            .is_err()
        );
        assert!(
            resolve_target(
                &app("alpha"),
                &containers,
                TerminalTarget::container("aaaaaaaaaaaa").expect("target"),
            )
            .is_err()
        );

        // A full 64-char Docker id shares the 12-char short-id prefix.
        let full_id = format!("b1a216b5b1d4{}", "a".repeat(52));
        let resolved = resolve_target(
            &app("alpha"),
            &containers,
            TerminalTarget::container(&full_id).expect("full id"),
        )
        .expect("full id resolves through its short prefix");
        assert_eq!(resolved.label, "alpha.web.1");
    }

    #[test]
    fn resolve_process_picks_the_first_running_instance() {
        let containers = vec![
            container("b1a216b5b1d4", "alpha.web.1", "exited"),
            container("c9f8e7d6c5b4", "alpha.web.2", "running"),
            container("d9f8e7d6c5b4", "alpha.worker.1", "running"),
        ];
        let resolved = resolve_target(
            &app("alpha"),
            &containers,
            TerminalTarget::process("web").expect("target"),
        )
        .expect("running web");
        assert_eq!(resolved.label, "alpha.web.2");

        assert!(
            resolve_target(
                &app("alpha"),
                &containers,
                TerminalTarget::process("cron").expect("target"),
            )
            .is_err()
        );
    }

    #[test]
    fn container_process_matching_respects_app_and_instance_boundaries() {
        assert!(container_matches_process("alpha", "web", "alpha.web.1"));
        assert!(container_matches_process("my.app", "web", "my.app.web.12"));
        assert!(!container_matches_process("alpha", "web", "alpha.web"));
        assert!(!container_matches_process(
            "alpha",
            "web",
            "alpha.web.1.extra"
        ));
        assert!(!container_matches_process("alpha", "web", "alpha.web.x"));
        assert!(!container_matches_process("alpha", "web", "alpha.worker.1"));
        assert!(!container_matches_process("alpha", "web", "beta.web.1"));
    }

    #[test]
    fn query_requires_exactly_one_target() {
        let container = TerminalQuery {
            container: Some("b1a216b5b1d4".into()),
            process: None,
        };
        assert_eq!(
            container.target().expect("container"),
            TerminalTarget::container("b1a216b5b1d4").expect("target")
        );
        let process = TerminalQuery {
            container: None,
            process: Some("web".into()),
        };
        assert_eq!(
            process.target().expect("process"),
            TerminalTarget::process("web").expect("target")
        );
        assert!(
            TerminalQuery {
                container: Some("b1a216b5b1d4".into()),
                process: Some("web".into()),
            }
            .target()
            .is_err()
        );
        assert!(
            TerminalQuery {
                container: None,
                process: None,
            }
            .target()
            .is_err()
        );
    }

    #[test]
    fn control_frames_parse_resize_and_ignore_garbage() {
        assert_eq!(
            parse_client_control(r#"{"type":"resize","cols":120,"rows":40}"#),
            Some(TerminalCommand::Resize(TerminalSize {
                cols: 120,
                rows: 40
            }))
        );
        assert_eq!(
            parse_client_control(r#"{"type":"resize","cols":99999,"rows":0}"#),
            Some(TerminalCommand::Resize(TerminalSize { cols: 500, rows: 1 }))
        );
        for bad in ["not json", r#"{"type":"other"}"#, r#"{"type":"resize"}"#] {
            assert_eq!(parse_client_control(bad), None, "{bad}");
        }
        let ended: serde_json::Value =
            serde_json::from_str(&ended_control(false, "bye")).expect("json");
        assert_eq!(ended["type"], "ended");
        assert_eq!(ended["ok"], false);
        assert_eq!(ended["message"], "bye");
    }

    #[test]
    fn origin_must_match_host_or_public_url() {
        assert!(origin_allowed(
            "http://localhost:8080",
            "localhost:8080",
            None
        ));
        assert!(origin_allowed(
            "https://ui.example.com",
            "ui.example.com",
            None
        ));
        assert!(origin_allowed(
            "https://ui.example.com",
            "dokku-ui-web-1:8080",
            Some("https://ui.example.com")
        ));
        assert!(!origin_allowed(
            "http://evil.example",
            "localhost:8080",
            None
        ));
        assert!(!origin_allowed("not-an-origin", "localhost:8080", None));
        assert!(!origin_allowed(
            "http://localhost:8080/extra",
            "localhost:8080",
            None
        ));
    }

    #[test]
    fn modal_reauth_next_keeps_the_target_on_the_processes_page() {
        let next = modal_reauth_next(
            "alpha",
            &TerminalTarget::container("b1a216b5b1d4").expect("target"),
        );
        assert_eq!(
            next,
            "/apps/alpha/processes?open_terminal=container%3Ab1a216b5b1d4"
        );
    }
}
