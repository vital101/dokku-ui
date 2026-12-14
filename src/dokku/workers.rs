use std::sync::Arc;
use std::time::Duration;

use crate::auth::csrf::generate_token;
use crate::domain::AppName;
use crate::domain::command::DokkuCommand;
use crate::domain::job::{CompletionRefresh, JobPayload, JobSpec};
use crate::domain::parse::{parse_app_links, parse_ps_report};
use crate::domain::plugin::{effective_plugin_name, github_repo_from_url};
use crate::domain::service_name::ServiceName;
use crate::domain::service_plugin::ServicePlugin;
use crate::storage::runs::{RunOutcome, SqliteRunsRepo};
use crate::web::AppState;

use super::client::DokkuError;

/// Lease duration for a claimed job. The executor heartbeats every
/// [`JOB_HEARTBEAT`], so a silent-but-alive build is never reclaimed; a dead
/// process stops heartbeating and its job is reclaimed after this window.
pub const JOB_LEASE_SECS: i64 = 600;
/// How often the executor refreshes the lease while its command is in flight.
pub const JOB_HEARTBEAT: Duration = Duration::from_secs(60);
/// Retry budget for jobs that are not destructive.
pub const DEFAULT_MAX_ATTEMPTS: usize = 3;
/// Base of the exponential retry backoff (`base * 2^(attempts-1)` seconds).
pub const RETRY_BACKOFF_BASE_SECS: i64 = 5;
/// Cap on the retry backoff.
pub const RETRY_BACKOFF_MAX_SECS: i64 = 300;
/// Poll cadence of the background reclaim worker.
pub const WORKER_POLL: Duration = Duration::from_secs(5);

fn retry_backoff(attempts: usize) -> i64 {
    let exponent = (attempts.max(1) - 1) as u32;
    let multiplier = (1i64 << exponent).min(RETRY_BACKOFF_MAX_SECS / RETRY_BACKOFF_BASE_SECS);
    (multiplier * RETRY_BACKOFF_BASE_SECS).max(1)
}

/// Executes `job_id` to completion (or retry/failure). Safe to call from any
/// process: the SQLite claim ensures only one executor runs the job. The
/// enqueuing process calls this immediately (low latency); the background
/// worker calls it for reclaimed jobs.
/// Executes `job_id` with `owner` as the claim token. The immediate executor
/// passes the job id; the background worker passes its worker id.
pub fn spawn_job_executor(
    state: AppState,
    job_id: String,
    owner: String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(execute_job(state, job_id, owner))
}

/// Runs a job to completion (or retry/failure). On the `Claimed` path the
/// executor verifies it owns the claim (`claimed_by == owner`) — proceeding
/// unconditionally would let a stale executor double-run a job another
/// worker holds. On the `Queued` path it claims the job *by id*: never "the
/// oldest", which in a same-second race could be another process's job and
/// strand both.
async fn execute_job(state: AppState, job_id: String, owner: String) {
    let Ok(Some(job)) = state.jobs.get(&job_id).await else {
        tracing::warn!("job {job_id} vanished; skipping");
        return;
    };
    if job.state != crate::storage::jobs::JobState::Queued
        && job.state != crate::storage::jobs::JobState::Claimed
    {
        return;
    }

    // Pre-claim attempt count (the claim increments it for the run about to
    // start), so the retry budget is identical on every execution path.
    let attempts_before = match job.state {
        crate::storage::jobs::JobState::Claimed => job.attempts.saturating_sub(1),
        _ => job.attempts,
    };
    if job.state == crate::storage::jobs::JobState::Queued {
        match state
            .jobs
            .claim_by_id(&job_id, &owner, JOB_LEASE_SECS)
            .await
        {
            Ok(Some(claimed)) if claimed.id == job_id => {}
            Ok(_) => {
                tracing::warn!("job {job_id} is no longer claimable; skipping");
                return;
            }
            Err(err) => {
                tracing::warn!(error = %err, "job claim failed; skipping");
                return;
            }
        }
    } else if job.claimed_by.as_deref() != Some(owner.as_str()) {
        tracing::warn!("job {job_id} is claimed by another worker; skipping");
        return;
    }

    // A run that was already swept (its owner died mid-flight and another
    // process failed it) must not be re-executed: retire the job quietly.
    if let Ok(Some(row)) = state.action_runs.get(&job.run_id).await {
        if row.outcome.is_some() {
            let _ = state.jobs.complete(&job_id).await;
            return;
        }
    }

    let result = run_plan(&state, &job_id, &job.run_id, &job.payload).await;
    match &result {
        Ok(_) => {
            let outcome = RunOutcome {
                ok: true,
                message: job.payload.completion.success_message,
                redirect: job.payload.completion.redirect,
            };
            record_service_image_config(&state, &job.payload.plan).await;
            record_plugin_source(&state, &job.payload.plan).await;
            record_deploy_outcomes(&state, &job.payload.plan, true).await;
            maybe_spawn_capabilities_refresh(&state, &job.payload.plan);
            maybe_spawn_health_check(&state, &job.payload.plan);
            refresh_after(&state, &job.run_id, job.payload.completion.refresh).await;
            let _ = state.jobs.complete(&job_id).await;
            let _ = state.action_runs.finish(&job.run_id, &outcome).await;
        }
        Err(err) if err.is_transient() && attempts_before + 1 < job.max_attempts => {
            let backoff = retry_backoff(attempts_before);
            let message = err.to_string();
            tracing::warn!(
                attempt = attempts_before,
                backoff = backoff,
                error = %err,
                "job failed transiently; retrying"
            );
            let _ = state.jobs.retry(&job_id, backoff, &message).await;
            let _ = state.action_runs.retry_run(&job.run_id).await;
            let note = format!(
                "-----> command failed ({err}); retrying in {backoff}s (attempt {}/{}).",
                attempts_before + 1,
                job.max_attempts
            );
            let _ = state
                .action_runs
                .append_retry_note(&job.run_id, &note)
                .await;
            // Drive the retry ourselves once the backoff elapses (the claim
            // still enforces single-flight); the background worker is the
            // safety net if this process dies first. Recurse within this task
            // rather than spawning: `execute_job`'s future is `Send` (it is
            // spawned directly elsewhere), but nested spawns here trip the
            // send-bound checker on this particular capture set.
            let retry_state = state.clone();
            let retry_owner = owner.clone();
            tokio::time::sleep(Duration::from_secs(backoff as u64)).await;
            Box::pin(execute_job(retry_state, job_id.clone(), retry_owner)).await;
        }
        Err(err) => {
            let outcome = RunOutcome {
                ok: false,
                message: err.to_string(),
                redirect: None,
            };
            let message = err.to_string();
            record_deploy_outcomes(&state, &job.payload.plan, false).await;
            let _ = state.jobs.fail(&job_id, &message).await;
            let _ = state.action_runs.finish(&job.run_id, &outcome).await;
        }
    }
}

/// Records deploy-source outcomes (`app_deploy_sources.last_ok`) for the
/// deploy-from specs in the plan, and clears per-app rows when an app is
/// destroyed. Best-effort: a bookkeeping failure never fails the job.
async fn record_deploy_outcomes(state: &AppState, plan: &[JobSpec], ok: bool) {
    for spec in plan {
        if let Some((kind, app, value)) = spec.deploy_source() {
            if let Err(err) = state.deploy_sources.record(app, kind, value, ok).await {
                tracing::warn!(error = %err, "failed to record deploy source outcome");
            }
        }
        if let JobSpec::AppDestroy { app } = spec {
            if let Err(err) = state.deploy_sources.delete_app(app).await {
                tracing::warn!(error = %err, "failed to clear deploy sources for destroyed app");
            }
        }
    }
}

/// After a successful deploy-from run, poll `ps:report` until the app comes up
/// running (or the attempts run out) and record the verdict; the Deploy tab
/// shows an unhealthy banner + rollback when the last check failed. Spawned so
/// the polling never delays job completion.
fn maybe_spawn_health_check(state: &AppState, plan: &[JobSpec]) {
    let Some((_, app, _)) = plan.iter().find_map(JobSpec::deploy_source) else {
        return;
    };
    if state.settings.deploy_health_attempts == 0 {
        return;
    }
    let state = state.clone();
    let app = app.to_owned();
    tokio::spawn(async move {
        verify_deploy_health(
            &state,
            app,
            Duration::from_secs(state.settings.deploy_health_settle_secs),
            Duration::from_secs(state.settings.deploy_health_interval_secs),
            state.settings.deploy_health_attempts,
        )
        .await;
    });
}

/// Polls `ps:report <app>` after a deploy: waits `settle`, then checks up to
/// `attempts` times every `interval`. Writes a health verdict only when at
/// least one report was readable — an SSH/parse failure leaves the previous
/// verdict alone instead of false-alarming.
pub async fn verify_deploy_health(
    state: &AppState,
    app: String,
    settle: Duration,
    interval: Duration,
    attempts: u64,
) {
    if attempts == 0 {
        return;
    }
    tokio::time::sleep(settle).await;
    let app_name = match AppName::try_from(app.clone()) {
        Ok(app_name) => app_name,
        Err(err) => {
            tracing::warn!(error = %err, "deploy health check: invalid app name `{app}`");
            return;
        }
    };
    let mut got_report = false;
    let mut running = false;
    for _ in 0..attempts {
        match state
            .dokku
            .exec(&DokkuCommand::PsReport {
                app: app_name.clone(),
            })
            .await
        {
            Ok(output) => match parse_ps_report(&output.stdout) {
                Ok(report) => {
                    got_report = true;
                    if report.running {
                        running = true;
                        break;
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "deploy health check: unparseable ps:report");
                }
            },
            Err(err) => {
                tracing::warn!(error = %err, "deploy health check: ps:report failed");
            }
        }
        tokio::time::sleep(interval).await;
    }
    if !got_report {
        return;
    }
    if let Err(err) = state.deploy_sources.set_health(&app, running).await {
        tracing::warn!(error = %err, "failed to record deploy health verdict");
    }
}

/// Applies the job's completion refresh policy. `Reports` needs the run's
/// subject (the app name); read from the run row itself.
async fn refresh_after(state: &AppState, run_id: &str, refresh: CompletionRefresh) {
    match refresh {
        CompletionRefresh::Reports => {
            let subject = match state.action_runs.get(run_id).await {
                Ok(Some(row)) => row.subject,
                _ => String::new(),
            };
            if let Err(err) = state.snapshot.refresh_app_reports(&subject).await {
                tracing::warn!(error = %err, "snapshot refresh after job failed");
            }
        }
        CompletionRefresh::All => {
            if let Err(err) = state.snapshot.refresh().await {
                tracing::warn!(error = %err, "snapshot refresh after job failed");
            }
        }
        CompletionRefresh::None => {}
    }
}

/// Records the custom env a successful create/upgrade/clone applied, and clears
/// it after a successful destroy. The installed plugin generation cannot report
/// custom env back, and `<plugin>:upgrade` clears it unless resubmitted, so
/// the bookkeeping must follow the command rather than precede it.
async fn record_service_image_config(state: &AppState, plan: &[JobSpec]) {
    for spec in plan {
        match spec {
            JobSpec::ServiceCreate {
                plugin,
                service,
                options,
            } => {
                put_service_env(
                    state,
                    plugin,
                    service,
                    options.custom_env.as_deref().unwrap_or(""),
                )
                .await;
            }
            JobSpec::ServiceUpgrade {
                plugin,
                service,
                options,
            } => {
                put_service_env(
                    state,
                    plugin,
                    service,
                    options.base.custom_env.as_deref().unwrap_or(""),
                )
                .await;
            }
            JobSpec::ServiceClone {
                plugin,
                new_service,
                options,
                ..
            } => {
                put_service_env(
                    state,
                    plugin,
                    new_service,
                    options.custom_env.as_deref().unwrap_or(""),
                )
                .await;
            }
            JobSpec::ServiceDestroy { plugin, service } => {
                let (Ok(plugin), Ok(service)) = (
                    ServicePlugin::try_from(plugin.as_str()),
                    ServiceName::try_from(service.as_str()),
                ) else {
                    continue;
                };
                if let Err(err) = state
                    .service_image_config
                    .delete(plugin.as_str(), service.as_str())
                    .await
                {
                    tracing::warn!(error = %err, "failed to clear stored service custom env");
                }
            }
            _ => {}
        }
    }
}

/// A successful plugin install/update changes the host's plugin inventory,
/// which the shared capabilities row drives (service-nav gating, datastore
/// generation). Re-probe now instead of leaving the new plugin invisible
/// until the next refresher tick; failures keep the last good row. Spawned
/// like the deploy health check so the probe (several SSH execs) never
/// delays the run's `done` event.
fn maybe_spawn_capabilities_refresh(state: &AppState, plan: &[JobSpec]) {
    if !plan.iter().any(|spec| {
        matches!(
            spec,
            JobSpec::PluginInstall { .. } | JobSpec::PluginUpdate { .. }
        )
    }) {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(err) = state.capabilities.refresh().await {
            tracing::warn!(error = %err, "capabilities refresh after plugin change failed");
        }
    });
}

/// Records where a successfully installed plugin came from, so the Plugins
/// page can resolve its latest upstream version. Only the sanitised
/// `owner/repo` key is stored — credentials in a custom URL never persist
/// here. Non-GitHub sources record nothing (their latest stays unknown).
/// Like the service custom-env bookkeeping, this follows the successful
/// command rather than preceding it, and failures only warn.
async fn record_plugin_source(state: &AppState, plan: &[JobSpec]) {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    for spec in plan {
        let JobSpec::PluginInstall { url, name, .. } = spec else {
            continue;
        };
        let Some(name) = effective_plugin_name(url, name.as_deref()) else {
            continue;
        };
        let Some(repo) = github_repo_from_url(url) else {
            continue;
        };
        if let Err(err) = state.plugin_sources.put(&name, &repo.key(), now).await {
            tracing::warn!(
                plugin = %name,
                repo = %repo.key(),
                error = %err,
                "failed to record plugin source"
            );
        }
    }
}

async fn put_service_env(state: &AppState, plugin: &str, service: &str, custom_env: &str) {
    let (Ok(plugin), Ok(service)) = (
        ServicePlugin::try_from(plugin),
        ServiceName::try_from(service),
    ) else {
        return;
    };
    if let Err(err) = state
        .service_image_config
        .put(plugin.as_str(), service.as_str(), custom_env)
        .await
    {
        tracing::warn!(error = %err, "failed to record service custom env");
    }
}

/// Execution-time preconditions that cannot be guaranteed at enqueue time.
/// A service destroy is re-checked for links here: an app can be linked in the
/// window between enqueue and claim, and destroying a linked service would
/// break it. The check fails closed — if links cannot be read, nothing runs.
async fn precondition(state: &AppState, spec: &JobSpec) -> Result<(), DokkuError> {
    let JobSpec::ServiceDestroy { plugin, service } = spec else {
        return Ok(());
    };
    let plugin = ServicePlugin::try_from(plugin.as_str()).map_err(|err| DokkuError::Exit {
        code: 2,
        stderr: format!("invalid service plugin in job payload: {err}"),
    })?;
    let service = ServiceName::try_from(service.as_str()).map_err(|err| DokkuError::Exit {
        code: 2,
        stderr: format!("invalid service name in job payload: {err}"),
    })?;
    let output = state
        .dokku
        .exec(&DokkuCommand::ServiceLinks {
            plugin,
            service: service.clone(),
        })
        .await?;
    let linked = parse_app_links(&output.stdout);
    if linked.is_empty() {
        Ok(())
    } else {
        Err(DokkuError::Exit {
            code: 1,
            stderr: format!(
                "refusing to destroy {plugin}:{service}: still linked to {}",
                linked.join(", ")
            ),
        })
    }
}

/// Clears the upgrade flags the host's current datastore binary does not
/// accept. Pure, so the rehydration gate is pinned by a test rather than only
/// by the async executor path.
fn gate_upgrade_options(
    options: &mut crate::domain::ServiceUpgradeOptions,
    restart_apps_supported: bool,
    force_supported: bool,
) {
    options.restart_apps &= restart_apps_supported;
    options.force &= force_supported;
}

/// Rewrites a rehydrated plan's commands against the host's current plugin
/// generation. A job persisted while `--restart-apps` was allowed (2.x) must
/// not emit the flag on a host that is back on the 1.x generation, whose
/// upgrade aborts with `ps_stop: command not found` whenever a linked app
/// exists. A job persisted while `--force` was advertised must not emit it on
/// an older 2.x binary that does not parse it. `to_commands()` stays pure;
/// this is the generation-aware gate.
async fn normalize_commands(
    state: &AppState,
    spec: &JobSpec,
    commands: Vec<DokkuCommand>,
) -> Vec<DokkuCommand> {
    let JobSpec::ServiceUpgrade { plugin, .. } = spec else {
        return commands;
    };
    let restart_apps_supported = state
        .capabilities
        .plugin_generation(plugin)
        .await
        .supports_restart_apps();
    let force_supported = state
        .capabilities
        .supports_upgrade_force(plugin.as_str())
        .await;
    if restart_apps_supported && force_supported {
        return commands;
    }
    commands
        .into_iter()
        .map(|command| match command {
            DokkuCommand::ServiceUpgrade {
                plugin,
                service,
                mut options,
            } => {
                gate_upgrade_options(&mut options, restart_apps_supported, force_supported);
                DokkuCommand::ServiceUpgrade {
                    plugin,
                    service,
                    options,
                }
            }
            other => other,
        })
        .collect()
}

/// Executes each step in order, streaming all output into the run. Stops at
/// the first failure. The plan is rehydrated through the newtype constructors,
/// so a tampered payload fails here — without touching the host.
async fn run_plan(
    state: &AppState,
    job_id: &str,
    run_id: &str,
    payload: &JobPayload,
) -> Result<(), DokkuError> {
    let (tx, rx) = tokio::sync::mpsc::channel::<String>(64);
    let line_task = tokio::spawn(persist_lines(
        state.action_runs.clone(),
        run_id.to_owned(),
        rx,
        payload.redactions.clone(),
    ));

    let jobs = state.jobs.clone();
    let runs = state.action_runs.clone();
    let job_id = job_id.to_owned();
    let run_id = run_id.to_owned();
    let heartbeat = tokio::spawn(async move {
        loop {
            tokio::time::sleep(JOB_HEARTBEAT).await;
            let _ = jobs.heartbeat(&job_id, JOB_LEASE_SECS).await;
            let _ = runs.touch(&run_id).await;
        }
    });

    let mut result: Result<(), DokkuError> = Ok(());
    for spec in &payload.plan {
        if let Err(err) = precondition(state, spec).await {
            result = Err(err);
            break;
        }
        let commands = match spec.to_commands() {
            Ok(commands) => normalize_commands(state, spec, commands).await,
            Err(err) => {
                result = Err(DokkuError::Exit {
                    code: 2,
                    stderr: err.to_string(),
                });
                break;
            }
        };
        let mut failed = false;
        for command in commands {
            match state.dokku.exec_streaming(&command, tx.clone()).await {
                Ok(_) => {}
                Err(err) => {
                    result = Err(err);
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            break;
        }
    }

    heartbeat.abort();
    drop(tx);
    let _ = line_task.await;
    result
}

/// Drains the mpsc channel into the run's persisted lines (mirrors the old
/// spawn_run line task; redaction happens inside `append_line`).
fn persist_lines(
    repo: Arc<SqliteRunsRepo>,
    run_id: String,
    rx: tokio::sync::mpsc::Receiver<String>,
    redactions: Vec<String>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut rx = rx;
        let mut seq = 0i64;
        let mut partial = String::new();
        while let Some(chunk) = rx.recv().await {
            partial.push_str(&chunk);
            while let Some(pos) = partial.find('\n') {
                let line: String = partial.drain(..=pos).collect();
                let line = line.trim_end_matches(['\n', '\r']).to_owned();
                if let Err(err) = repo
                    .append_line(&run_id, seq as usize, &line, &redactions)
                    .await
                {
                    tracing::warn!(error = %err, "failed to persist run line");
                }
                seq += 1;
            }
        }
        let rest = partial.trim_end_matches(['\n', '\r']);
        if !rest.is_empty() {
            if let Err(err) = repo
                .append_line(&run_id, seq as usize, rest, &redactions)
                .await
            {
                tracing::warn!(error = %err, "failed to persist run line");
            }
        }
    })
}

/// One background worker per call: periodically reclaims expired leases and
/// executes any queued jobs (orphans from dead processes, retried jobs).
/// Every container runs a small pool; the SQLite claim serializes them.
pub fn spawn_worker(state: AppState, worker_id: &str) -> tokio::task::JoinHandle<()> {
    let worker_id = format!(
        "{worker_id}-{}",
        generate_token().chars().take(8).collect::<String>()
    );
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(WORKER_POLL).await;
            // Sweep before reclaiming: a dead owner's run and job leases both
            // expire on the same window, and retiring the run first makes the
            // executor discard the reclaimed job instead of re-running it.
            let _ = state.action_runs.sweep_orphans().await;
            let _ = state.jobs.reclaim_expired(JOB_LEASE_SECS).await;
            loop {
                let claimed = state.jobs.claim(&worker_id, JOB_LEASE_SECS).await.ok();
                let Some(Some(job)) = claimed else {
                    break;
                };
                execute_job(state.clone(), job.id.clone(), worker_id.clone()).await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_grows_exponentially_and_caps() {
        assert_eq!(retry_backoff(1), 5);
        assert_eq!(retry_backoff(2), 10);
        assert_eq!(retry_backoff(3), 20);
        assert_eq!(retry_backoff(7), 300);
        assert_eq!(retry_backoff(20), 300);
    }

    #[test]
    fn upgrade_flags_are_cleared_when_the_host_no_longer_supports_them() {
        let mut options = crate::domain::ServiceUpgradeOptions {
            restart_apps: true,
            force: true,
            ..Default::default()
        };
        gate_upgrade_options(&mut options, false, false);
        assert!(!options.restart_apps);
        assert!(!options.force);

        let mut options = crate::domain::ServiceUpgradeOptions {
            restart_apps: true,
            force: false,
            ..Default::default()
        };
        gate_upgrade_options(&mut options, true, false);
        assert!(options.restart_apps);
        assert!(!options.force);
    }
}
