# AGENTS.md

Server-rendered Rust (actix-web 4) management UI for Dokku. No SPA, no Node, no docker.sock — Dokku is driven over SSH via russh. Design rationale and deploy runbook: `PLAN.md`. Fixture provenance: `tests/fixtures/README.md`.

## Commands — everything runs in Docker, not on the host

The dev image (`Dockerfile.dev`) carries rustfmt/clippy/llvm-tools/cargo-llvm-cov/bacon and the Tailwind standalone binary; the host has none of these. Always go through the Makefile:

- `make up` — dev server on http://localhost:8080 + Tailwind watch
- `make test` — Tailwind build + `cargo test` (in the container)
- `make lint` — `cargo fmt --check` + `cargo clippy --all-targets -- -D warnings`; must be clean
- `make fmt`, `make css`, `make bash`, `make prod-build`, `make coverage`, `make coverage-gate`

Why not bare `cargo test`: `static/css/app.css` is a generated, gitignored artifact and several tests request `/static/css/app.css`. On a fresh checkout tests fail until the CSS is built — hence `make test` runs tailwindcss first. If you must run cargo directly: `docker compose run --rm web cargo test <name-filter>` after the CSS exists.

- Coverage runs must stay in the Linux container — `cargo llvm-cov` is known-flaky on macOS. Gate: ≥90% lines, ignoring `src/main.rs|src/dokku/russh_client.rs` (override with `IGNORE_FOR_COVERAGE`).
- `make bash` then `bacon test` gives the TDD watch loop.

## Testing quirks

- `tests/russh_integration.rs` is self-contained: it spins up an in-process fake SSH server, so it's part of normal `make test`; no live host needed.
- `tests/dokku_smoke.rs` is `#[ignore]`d — requires env pointing at the live Dokku host (`DOKKU_HOST`, `DOKKU_SSH_KEY_PATH`, `DOKKU_SSH_USER`). Only run with `cargo test -- --ignored`, deliberately against the host.
- Integration helpers live in `tests/common/mod.rs`: `test_state*()` (MockClient + temp SQLite), `login()`, `complete_setup()`, `extract_csrf()`. Run-fragment bodies carry a random-token SSE URL — extract it with `run_url()`; never hardcode `/actions/runs/1/events`.
- `tests/horizontal.rs` proves the multi-container topology: two independent `AppState`s (separate `MockClient`s, separate `SnapshotStore`s) sharing one SQLite file — built by `test_state_pair()` / `states_over_shared_db()` in `tests/common/mod.rs`. Any change to run or snapshot storage must keep these green.
- `tests/fixtures/` are golden outputs captured from the real host (dokku 0.38.4). Service DSNs are redacted (`XXXXXX`) in the fixtures; the parser now reads the `Dsn` line into `ServiceInfo`, but the UI masks it by default and only the re-auth-gated `/services/{plugin}/{svc}/dsn/reveal` endpoint (with `Cache-Control: no-store` + audit) emits it unmasked.

## Architecture essentials

- Single crate, lib/bin split: `src/main.rs` is a thin init; everything testable sits behind `dokku_ui::run()` in `src/lib.rs`.
- Functional core, imperative shell: `src/domain/` is pure (no IO) — newtypes (`AppName`, `Email`, `Password`), `DokkuCommand::argv()`, Dokku output parsers. IO lives behind traits: `DokkuClient` in `src/dokku/` with a fixture-backed `MockClient` for tests and `RusshClient` (the only russh-dependent file) in prod; SQLite via sqlx in `src/storage/` (runtime queries, no macros, migrations embedded from `migrations/`).
- Routes are registered in one place: `src/web/mod.rs`. Auth middleware allowlist: `src/web/auth_middleware.rs` (includes the public password-reset prefix `/reset/`). Every POST handler takes `CsrfForm<T>` — don't bypass the CSRF extractor.
- **RBAC is enforced in the auth middleware**, not in handlers: it resolves the session user each request and gates via pure `permission_for(method, path)` (`src/auth/rbac.rs`) — `/users*` and `/settings*` are `ManageUsers`, GETs are `View`, a small self-service set (`/logout`, `/password`, `/reauth`, toast acks) is open to all roles, everything else is `ManageApps`. Unknown roles fail closed to `viewer`; sessions for deleted users are purged. Admin screens: `/users` (create/role/delete/reset-link, last-admin guards in `rbac.rs`, atomic `*_guarded` statements in `storage/users.rs`) and `/settings` (instance settings: public URL, login banner, app-filter globs, activity/run-log TTL overrides applied at run-prune time with env fallback). `/password` is self-service; reset links are admin-generated, hashed, single-use, 24h (`migrations/0012`), and both a reset and a self-service change purge the user's other sessions (`SqliteSessionStore::delete_user_sessions`). Viewer UI hiding is partial (Users/Settings nav is an htmx partial); the 403 is authoritative.
- **App creation wizard**: `/apps/new` is a five-step session-draft wizard (name, build, services, volumes, review); the draft lives under the session key `app_wizard_draft`. Every wizard route must stay registered before `/apps/{name}` so the static segments win. Review renders the exact `JobSpec::to_commands()` argv; execution is one persisted job (`app.create`, `TargetKind::App`) ordered `AppCreate`, builder/buildpacks, service create/link, volume create/mount. `JobSpec::AppCreate` is what the wizard uses. Buildpacks require `herokuish`; Auto + URLs inserts `builder:set ... selected herokuish`. Volume creation uses 0.38.4 `storage:create` plus a named `storage:mount ... --container-dir`; arbitrary host paths still use the colon-form `MountSpec`. There is no rollback: a later failure leaves a partially configured app and the run log shows where it stopped. Service listing uses `<plugin>:list` only and is limited to installed plugins. Handlers live in `src/web/wizard.rs`; the review page is `templates/apps/wizard/review.html`.
- Service destroy is blocked while apps are linked (`<plugin>:links` check in `services::destroy`; fails closed if the check errors; enqueue-time, so a tiny TOCTOU window remains). `letsencrypt:set` email/staging is a validated, audited run on the TLS tab; the email must pass `is_valid_letsencrypt_email` (no `'` — SSH `xargs` re-split invariant).
- **Service plugin catalog is 12 entries** (`src/domain/service_plugin.rs`: postgres/mysql/redis/mongo + mariadb/memcached/rabbitmq/clickhouse + couchdb/elasticsearch/nats/solr — the full dokku-org datastore set); `/partials/service-nav` filters it through the capabilities `plugin:list` inventory so only installed plugins appear (unknown probe ⇒ full catalog). Advanced create flags (`--image`, `--image-version`, `--custom-env "K=V;K=V"`, `--config-options`) are source-verified against both datastore generations and re-validated at job rehydration; custom-env values are redacted. **Datastore plugin generation is derived from the `plugin:list` version column** (`2.0.0`+ ⇒ `ServicePluginGeneration::Datastore`, the `dokku-datastore` Go line; anything else/unknown ⇒ `Bash`, the 1.x line) and selects argv shapes + parsers: `info` gains `--format json` and `logs` uses `--tail=<n>` on 2.x; `--restart-apps` and capability-probed `--force` are only offered there (see the P4 promote/upgrade/clone bullet).
- **Theming is a CSS-variable flip**: `[data-theme="light"]` in `assets/input.css` overrides Tailwind's neutral ramp + status accents; `static/js/theme.js` sets the attribute from a cookie before paint. Templates stay dark-first and use literal `slate-*` utilities. No inline JS/CSS: palette (`/palette.json` + `static/js/palette.js`) and theme toggles are external scripts; palette markup lives in `base.html` so Tailwind's source scan sees its classes.
- Service (postgres/mysql/redis/mongo) and storage/volume pages reuse the app-tab pattern: instant shell + HTMX partials + the streamed run modal. Handlers: `src/web/services.rs`, `src/web/volumes.rs`; shared run/fragment plumbing: `src/web/fragments.rs`, `src/web/runs.rs`.
- Deploy (`src/web/deploy.rs`) and TLS (`src/web/tls.rs`) are app tabs too. Deploy covers the SSH push URL, `git:report` summary, deploy-branch `git:set`, the three deploy jobs (`git:sync`/`git:from-image`/`git:from-archive`), the GitHub webhook card + secret reveal, and a lazy `logs:failed` card. Pure git validators/redaction fragments live in `src/domain/git.rs`; the webhook HMAC/repo/branch predicates in `src/domain/webhook.rs`. The "deploy from *" cards are pit-of-success shaped: each is a dropdown of known-good sources (webhook repo, current `git:source-image`, then `app_deploy_sources` rows) pre-selected, with an "Other…" free-text escape hatch; credentialed values submit a keyed `known:`/`webhook` sentinel (HMAC-SHA256 over kind+value with `SECRET_KEY`) that resolves server-side, so URL credentials never round-trip through the browser. Every deploy-from POST is two-step: without `confirmed=on` the endpoint renders a confirm card (exact `to_commands()` argv, credentials masked, plus warnings) that re-posts with `confirmed=on`. Archive URLs are https-only; mutable image tags (untagged/`:latest`) require an `ack_mutable` checkbox. Migration `0016` adds `app_deploy_sources` (kind/value/last_ok/used_at, recorded at enqueue and flipped by the executor) and `app_deploy_health`; after a successful deploy-from run the executor polls `ps:report` (`DEPLOY_HEALTH_SETTLE_SECS`/`INTERVAL_SECS`/`ATTEMPTS`, `0` attempts disables) and the Deploy tab shows an unhealthy banner with a rollback button (`POST /apps/{name}/deploy/rollback`, operation `git.rollback`) that re-deploys the previous `last_ok` source of the same kind. Rows are cleaned up on app destroy. TLS renders `letsencrypt:list`/`active`, enable/disable/revoke/cleanup, the server-wide cron toggle with its probed state, and a `certs:report` card; every letsencrypt command is `Requirement::Plugin("letsencrypt")`-gated so the tab explains itself when the plugin is absent. Destructive/unadvised TLS actions (disable/revoke/cleanup, cron-job remove) open a confirmation modal first (`GET /apps/{name}/tls/partials/confirm/{action}`, no-JS fallback `/apps/{name}/tls/confirm/{action}`) and the POST endpoints are unchanged; action buttons carry pure-CSS `data-tooltip` hover help (`assets/input.css`).
- **The GitHub webhook receiver is the only unauthenticated non-auth route** (`POST /webhooks/github/{app}`, allowlisted via the `/webhooks/` prefix in `auth_middleware`). It must keep its raw-body 256 KiB cap, constant-time HMAC-SHA256 check (`ring` direct dep + `subtle`), host-aware repo matching, and 404 for unknown/disabled apps. Deliveries enqueue through `fragments::enqueue_action_run_as` with the `github-webhook` system actor (`user_id: None`), and the webhook secret plus any remote-URL credentials go into `JobPayload.redactions`.
- **Multi-container safe by design**: every piece of request-path state lives in SQLite, shared by all containers through the same host mount. Action runs persist to `action_runs`/`action_run_lines` (`src/storage/runs.rs`); run ids are random 64-hex tokens (`auth::csrf::generate_token`), and the SSE route (`src/web/runs.rs`) polls the DB with a 25→400ms backoff instead of a tokio watch, so any process can stream any run. The dashboard snapshot is published to a singleton `snapshots` row (`src/storage/snapshots.rs` + `src/dokku/snapshot.rs`); per-app patches run under a short `BEGIN IMMEDIATE` read-modify-write so concurrent patches from different processes never lose an update, a full refresh yields to a patch that lands while its SSH build is running (the row carries a millisecond `updated_at` marker), and a cold-starting container serves the row with zero SSH. Finished runs are pruned 300s after finishing; runs whose owner died are swept to a failed outcome after 600s without output or a heartbeat — the run task heartbeats every 60s, so a silent long build is never mistaken for dead (`RETAIN_FINISHED_SECS`/`ORPHAN_AFTER_SECS`). `ps:scale web=N` is supported — see `tests/horizontal.rs`. `SqliteSessionStore` keeps session rows in the legacy actix-session 0.11 string-encoded JSON shape, converting typed JSON values at the store boundary, so old and new containers can share sessions during a rolling deployment.
- Askama compile-time templates — template errors surface at compile time, not at request time.

## Dokku-integration invariants (don't "fix" these)

- Target host runs dokku 0.38.4, which does NOT support `--format json` for `ps:scale` — it is parsed from plain text. `<plugin>:info` depends on the datastore plugin generation: the 1.x bash line prints only a text table, while 2.x `dokku-datastore` (2.7.0+) answers `--format json` and the UI parses that instead. Generations are detected from the `plugin:list` version column; parsers accept both shapes. Parsers, argv (`src/domain/command.rs`), and fixtures must stay in lockstep.
- `git:report` prints `Git sha: HEAD` for unborn refs and empty values for unset fields; the parser only accepts hash-shaped commits. `git:sync`'s build flags (`--build`/`--build-if-changes`) precede the app name, and `git:set <app> deploy-branch` with no value clears. `git:public-key` exits 1 on a host with no generated deploy key — the UI treats that as a guidance state, not an error.
- `logs:failed <app>` prints just the `=====> <app> failed deploy logs` header when no deploy failed (no `!` warning on 0.38.4); the parser drops the header and `----->` banners but keeps `remote: !` lines. The app log process filter is `logs --ps <process>` and is valid only for the `logs` source.
- `letsencrypt:cron-job` on plugin 0.20.4 takes `--add`/`--remove` with no status query, but `letsencrypt:report <app> --letsencrypt-autorenew` prints `true`/`false` from the global `autorenew` marker file (`DokkuCommand::LetsencryptAutorenew`), so the auto-renew card shows the real Installed/Not installed/Unknown state instead of guessing.
- The installed service-plugin generation prints `<plugin>:list` as a `=====> <Name> services` banner plus bare service names (no status/version columns), and `<plugin>:logs` takes the follow flag as `$2` and the tail count as `$3` — `ServiceLogs` therefore carries an explicit empty-string argv element, and `russh_client::shell_command` must keep quoting argv (never revert to bare `join(" ")`) for that empty slot to survive SSH.
- `storage:report` with no app argument reports every app in one command; on 0.38.4 it exposes only build/deploy/run mount keys (the dotted `attachment.N.*` keys are newer), so the volumes page parses that plain text.
- There is no native stats command. Service stats run a **fixed read-only script** via `<plugin>:enter <svc> sh -c …` (the plugin prints a `-----> Filesystem changes…` banner that parsers must skip; requires a running container; cgroup v2 only — missing values degrade to `—`). Volume usage runs via `storage:exec <entry> -- sh -c …` (`docker run --rm -v <host_path>:/data alpine:3`; entry names map from `storage:list-entries --format json`; the first use pulls `alpine:3` once). Scripts live in `src/domain/command.rs` and must never interpolate user input. Because dokku's SSH wrapper re-splits `$SSH_ORIGINAL_COMMAND` with `xargs -n 1` + `readarray`, every argv payload must be single-line and single-quote-free — xargs doesn't understand shell-style `'\''` escapes, and multi-line arguments get split by the per-token `echo` (a real host error was exit 2 `xargs: unmatched single quote … sh: -c: option requires an argument`).
- One generic SSE route `/actions/runs/{id}/events` serves every action run (app, service, volume); it is login-gated, not scoped per subject. Ids are 64-hex tokens; unknown or malformed ids 404.
- `storage::connect` retries migrations at boot (5 attempts, 0.5s-doubling backoff between them) because every container runs them simultaneously against the shared file on a fresh deploy — exactly one wins the DDL race, the rest pick up its schema.
- Mutating actions (start/stop/restart/rebuild/scale/destroy) intentionally have NO timeout so long builds stream to completion; read commands use `COMMAND_TIMEOUT_SECS` (default 30s).
- One persistent SSH connection, one channel per command. A fresh connection per command trips the host's SSH rate limit; russh tests assert the connection count stays at 1.
- HTMX fragments always return HTTP 200 with a retry card on failure (see `error_fragment` in `src/web/apps.rs`) — htmx doesn't swap 4xx/5xx responses, so error statuses would leave skeletons spinning forever.
- Strict CSP, no inline JS/CSS: page JS is `static/js/actions.js`, htmx is vendored at `static/js/htmx.min.js`, and htmx's auto-injected `<style>` tag is disabled via a meta config. Don't add inline scripts or styles.

## Conventions

- Rust 2024 edition, MSRV 1.95 (raised from 1.85 at public launch because sqlx 0.9 required 1.94; the 2026-12 dependency refresh added lock_api/parking_lot 0.5, which require 1.95 — verified with `cargo +1.95 check --locked`). `thiserror` enums; `anyhow` never crosses the web boundary; no `unwrap`/`expect` outside `main` and tests.
- Tailwind v4 standalone CLI (no `tailwind.config.js`); `@source` directives in `assets/input.css` scan `templates/` and `src/`, so Tailwind classes built as Rust strings are picked up.
- TDD is the working style; definition of done = tests green, `make lint` clean, `make coverage-gate` ≥ 90%.
- Dev state lives in gitignored `dev-data/` (SQLite DB, SSH key, known_hosts); settings default to it (`src/settings.rs`). `SECRET_KEY` default is a committed dev value — never reuse it for prod.

## P0 foundations (landed — invariants to keep)

- **Every mutation is a persisted job** (`action_jobs`, migration `0006`):
  handlers build validated `JobSpec` plans (`src/domain/job.rs`) and enqueue via
  `fragments::enqueue_action_run`; an immediate executor claims **its own job
  by id** (`claim_by_id` — never "the oldest", which in a same-second race
  could be another process's and strand both) and verifies `claimed_by`
  ownership before running an already-claimed job; the worker pool
  (`dokku::spawn_worker` in `lib.rs`) reclaims expired leases cross-container.
  Retries: transient `Connect`/`Timeout` only, exponential backoff; `Exit`
  never; `max_attempts=1` for `JobSpec::is_non_idempotent()` plans (destructive
  specs, and any plan containing `AppCreate` — a retry from the top would hit
  "name already in use" after a mid-plan failure). Payloads rehydrate through the
  newtype constructors, so tampered rows fail without touching the host.
  `JobPayload.redactions` carries literal secrets (config values, basic-auth
  passwords) that are masked from every persisted run line.
- **P1 app configuration UI**: app tabs Domains, Cron, Build, and Settings
  (rename, deploy lock, maintenance, HTTP basic auth). New commands live in
  `DokkuCommand` with exhaustive `requirement()` gates — `maintenance` and
  `http-auth` are `Plugin`-gated and render an explanatory state when absent.
  Domain names, buildpack URLs, builder properties/values, cron ids, process
  types, and resource values all have pure validators (`domain/domain_name.rs`,
  `domain/build.rs`, `domain/resource.rs`, `domain/cron.rs`) re-checked at job
  rehydration. Plugin/cron/buildpacks `:help` output is fixture-locked; the
  nginx log families share the `nginx:help` probe.
- **Audit**: `action_runs` carries actor/operation/target_kind/parent_run_id
  (migration `0005`); run lines are redacted before persisting
  (`domain::redact`, literal secrets + `KEY:`/URL-credential masking).
  Retention: `ACTIVITY_TTL_SECS` (90d) / `RUN_LOG_TTL_SECS` (7d) settings.
  Activity pages: `/activity` (+`?user=`), per-app, per-service.
- **Toasts**: `GET /actions/toasts` polled from `base.html` every 5s; durable
  per-user acks via `POST /actions/runs/{id}/ack` (migration `0008`).
- **Capabilities** (`domain::capabilities`, migration `0007`): one shared
  probe row (`dokku --version`, `plugin:list`, `<family> --help`); handlers
  gate UI, never fail at command time. `DokkuCommand::requirement()` is
  exhaustive — new variants must declare their gate.
- **Config editing** (`domain::env_file`): `.env` parse/diff/validate. Values
  must be single-line and quote-free (dokku's SSH wrapper re-splits with
  `xargs -n 1`); reject anything else. Reveal/edit are gated by the re-auth
  window (`session["reauth_until"]`, `REAUTH_TTL_SECS`), and revealed
  responses carry `Cache-Control: no-store`.
- **Live logs** (`web::logs::log_stream`, `static/js/logs.js`): one SSE stream
  per viewer (`/apps/{name}/logs/stream?source=logs|nginx:access-logs|nginx:error-logs&tail=1`);
  sources are capability-gated. Idle streams emit an SSE keepalive every 10s,
  and tails are hard-capped at `LOG_STREAM_MAX_SECS` (default 1h, `0` disables):
  the SSE generator sends `event: end` (the browser reconnects) while the SSH
  task independently closes the channel (`DokkuError::StreamExpired`) at the
  same deadline — this timer must stay independent of HTTP-body polling so a
  blackholed viewer can never leave `docker logs --follow` running. When the
  browser disconnects, the stream drops the mpsc receiver and `RusshClient`'s
  `is_closed()` poll aborts the SSH channel (`DokkuError::StreamClosed`) —
  **never** tear down the shared session for a viewer disconnect (guarded in
  `run_command`).

## P4 increments (landed — invariants to keep)
- **Interactive app terminals** (`web::terminal`, `domain/terminal.rs`,
  `storage/terminal_tickets.rs`, migration `0019`, `static/js/terminal.js`,
  `static/vendor/xterm/`): Processes-tab large modal only (deliberately not
  a full-page route). Every `/apps/{name}/terminal…` path requires
  `ManageApps` in `permission_for` (even GET modal/ws), and a fresh re-auth
  window; a missing window renders the reauth partial inside the modal and
  its htmx success uses `HX-Redirect` to `/apps/{name}/processes?open_terminal=…`
  so the Processes page auto-opens the modal again. A CSRF-protected
  `POST /apps/{name}/terminal/ticket` mints a single-use 30s ticket in
  shared SQLite (`DELETE … RETURNING`, cross-container safe); the WS
  `/apps/{name}/terminal/ws` checks ticket owner/app + Origin (Host or
  instance `public_url`) before bridging raw binary terminal bytes and JSON
  text controls (`resize` in, `ended` out). `DokkuCommand::Enter` targets a
  validated process type or 12–64 lowercase-hex container id; `RusshClient`
  must use `DokkuClient::open_terminal` with `request_pty("xterm-256color")`
  and `exec` **without sending EOF** (the normal one-shot `exec` path sends
  EOF and exits the shell). Lifetime/idle timers live in the SSH task; a
  viewer disconnect, idle/max cap, or remote exit closes only the channel
  and never the shared session. Audit runs are `app.enter` (start/finish
  lines, 60s heartbeat); terminal input/output is never persisted. The
  Processes page is the only route with the scoped CSP
  `style-src 'self' 'unsafe-inline'` + explicit `ws://<host> wss://<host>`
  (xterm injects style nodes; `headers_for` stays strict everywhere else).
  `static/js/palette.js` ignores Ctrl/Cmd+K when focus is inside `.xterm`.
  Settings: `TERMINAL_ENABLED` (default true), `TERMINAL_MAX_SECS` (3600,
  0 disables), `TERMINAL_IDLE_SECS` (1800, 0 disables). Vendored
  `@xterm/xterm` 6.0.0 + `@xterm/addon-fit` 0.11.0 are listed in
  `THIRD_PARTY_NOTICES.md`.
- **Ports tab** (`src/web/ports.rs`): `ports:report/add/set/remove/clear` + read-only `proxy:report`, source-verified against dokku `v0.38.4` (`plugins/ports|proxy`). Mappings validate quote/whitespace-free (`src/domain/port.rs`) and re-validate at job rehydration. Fixtures are synthetic/source-verified until a host capture.
- **Scheduler selection** (Build tab): only `selected` (`scheduler:set <app> selected [value]`, blank clears) — 0.38.4 has no per-scheduler property namespaces. Offer `k3s`/`null` only when `plugin:list` reports `scheduler-k3s`/`scheduler-null` installed.
- **App-wide cron toggles** fan out one `CronSuspend`/`CronResume` per matching task (0.38.4 requires a task id; there is no app-wide command).
- **http-auth allowed-IP bypasses** (`add-allowed-ip`/`remove-allowed-ip`/`set-allowed-ips`, no addresses = clear); `is_valid_allowed_ip` shape-validates nginx-style addresses (CIDR, `all`, `unix:`) and rejects quotes/whitespace; the plugin re-validates at command time. The plugin is absent on the target host → capability-gated explanatory state.
- **Service live logs**: `GET /services/{plugin}/{svc}/logs/stream` SSE; the follow flag is `--tail` (`$2`) with the count as `$3`. Dropping the viewer aborts only the channel (same shared-session contract as app logs).
- **Viewer UI hiding**: every mutation-bearing page/partial receives `can_manage`; controls are omitted for viewers. The middleware 403 remains authoritative. `New app`/`New service`/`/apps/new` guard by redirect.
- **Destroy-while-linked** is re-checked in the job executor (`workers::precondition`) and fails closed; links unknown ⇒ nothing runs.
- **Login hardening**: `POST /login` always performs exactly one Argon2 verification — unknown emails, `!proxy-auth`/corrupt hashes, and out-of-policy password lengths verify against a dummy PHC hash (`auth/password.rs`) so timing cannot enumerate accounts. Throttle buckets live in SQLite (`login_throttle`, migration `0018`, `domain::login_throttle` + `storage::login_throttle`, `BEGIN IMMEDIATE` so all containers share state): 5 account / 10 IP attempts per 15m then 30s→15m exponential lockout, `429` + `Retry-After`, reset on successful login. Keys are SHA-256 hashes; client IP is the socket peer unless it is in `TRUSTED_CLIENT_IP_CIDRS`, which trusts rightmost untrusted `X-Forwarded-For` entries and is independent of proxy-auth `TRUSTED_PROXY_CIDRS`. `Settings` rejects the committed dev `SECRET_KEY` when `COOKIE_SECURE=true`; `/setup` first-admin insert is atomic. Tests: `tests/login_throttle.rs` (including shared-DB two-state horizontal case).
- **Deploy history** is read from `action_runs` filtered to `git.sync`/`git.from-image`/`git.from-archive`.
- **SSH keys** (`/keys`, admin-only via `permission_for`): `DokkuClient::exec_with_stdin` writes the public key to stdin (never argv) for `ssh-keys:add`; list parses the `sshcommand list` text format; add/remove audit as `ssh-key.*` runs with no lines.
- **Plugins** (`/plugins`, admin-only via `permission_for` like `/users`/`/keys`/`/settings`): lists `plugin:list` rows with **core plugins hidden by default** (core recognised by the `dokku core … plugin` description prefix — 0.38.4 has no `--format json`; "`Show core plugins`" checkbox → `?show_core=on`, preserved across run refreshes, never persisted); the install form sits in a collapsed-by-default `<details>`; installs from a curated catalog (`src/domain/plugin.rs`: letsencrypt + the 12 datastore plugins) or an "Other…" URL (`file:`/host paths stay terminal-only), updates per-plugin with an optional committish; **no uninstall UI** (terminal-only, hinted on the page). Each row's **Latest** column shows the newest upstream version (GitHub `releases/latest`, tags fallback) with an "Update available" badge and changelog link when installed < latest, resolved via `upstream_plugin_repo` (core → shared `dokku/dokku`; UI-installed → the credential-free `owner/repo` recorded in `plugin_sources` on install success; catalog → catalog URL; else the `dokku-org/dokku-<name>` convention guess, 404 ⇒ "—") and cached in `plugin_version_cache` (`src/plugin_versions.rs` `PluginVersionStore`, mirroring `ImageTagStore`: 24h TTL `PLUGIN_VERSIONS_TTL_SECS`, `0` disables, negative-cached 404s, stale-on-failure with backoff). Both actions are two-step confirms (exact masked argv) streaming as `plugin.install`/`plugin.update` runs (`TargetKind::Plugin`); installs are non-idempotent (`max_attempts=1`), and the worker re-probes capabilities on success so service-nav gating sees the new plugin immediately. **Dokku 0.38.4 refuses every `plugin:*` command except `list`/`help` unless run as root** (`requires_root()`), so `RusshClient` routes `PluginInstall`/`PluginUpdate`/`SshKeysAdd`/`SshKeysRemove` over a second, lazily-opened root SSH session when `DOKKU_ROOT_SSH_USER` is set (key defaults to the main key and must be a plain `authorized_keys` entry, not sshcommand-forced; the root login gets an explicit `dokku ` prefix since it has no sshcommand forced command) — unset, they run on the main `dokku` connection and the run log appends a `DOKKU_ROOT_SSH_USER` hint to dokku's "must be run as root" refusal (`with_root_hint` in `russh_client.rs`). `--core`/`--skip-install-trigger` are never sent.
- **Reverse-proxy auth** (env-only): `TRUSTED_PROXY_CIDRS` (empty ⇒ off), `PROXY_AUTH_HEADER` (default `x-forwarded-user`), `PROXY_AUTH_DEFAULT_ROLE` (default `viewer`). The header is honored only when `req.peer_addr()` ∈ CIDRs; auto-registered users get the unusable `!proxy-auth` password hash; the session is renewed before binding the user.
- **DSN reveal**: locked decision 4 reversed — `ServiceInfo.dsn` is parsed, masked by default, and revealed only under re-auth with `no-store` plus a `service.dsn.reveal` audit run.
- **Service promote/upgrade/clone**: `{plugin}:promote <svc> <app>` (Links tab per-app button) and `{plugin}:clone <svc> <new> [-i -I -c -C]` (Overview card; target must differ from the source) reuse `ServiceCreateOptions`, are `Requirement::Plugin`-gated, stream as `service.promote|clone` audit runs, and re-validate at job rehydration. `<plugin>:upgrade` lives on the Overview "Change image" card only for `ServicePlugin::supports_upgrade` (others hide the card, and rehydration re-checks it). The version selector is loaded lazily by its own HTMX partial from Docker Hub tags cached in shared SQLite (`ImageTagStore` + `image_tag_cache`; TTL `IMAGE_TAGS_TTL_SECS`, `0` disables; a failed refresh serves stale tags and backs off for 60s). The pure selector supports both three-component tags (redis/mysql/mongo) and postgres' two-component scheme, excluding moving aliases (`latest`, `8.8`, `16`). **On the 1.x bash generation `<plugin>:upgrade` clears the service `ENV`/`CONFIG_OPTIONS` files when `--custom-env`/`--config-options` are omitted**, so the card always resubmits them: config options come from `ServiceInfo.config_options` and custom env is tracked in `service_image_config` — the 1.x generation cannot report custom env back, so its CLI-created services show a caution. The 2.x `dokku-datastore` generation preserves settings unless a flag replaces them and reports `--custom-env` in `info`, so the Overview backfills `service_image_config` from that report on first view (the caution then only shows for services with no recorded env). The env row is written only after a successful create/upgrade and cleared after a successful destroy (worker success path; the no-JS create path writes in its Ok branch); the Overview masks it (only a presence flag reaches the template) and the re-auth-gated `POST /services/{p}/{s}/image-config/reveal` returns it with `Cache-Control: no-store` plus a `service.image-env.reveal` audit run. Unrevealed submissions use `env_mode=stored`, so the value never round-trips through the browser. **`--restart-apps` is never sent on 1.x**: the checkbox is hidden and the handler forces it off, because the 1.x implementation calls the `ps_stop` bash helper that the Go `ps` core plugin removed, aborting `redis:upgrade --restart-apps true` with `ps_stop: command not found` whenever a linked app exists. On 2.x it is a bare boolean (no value) and the handler honours the checkbox. **Cross-major upgrades (for example `postgres-16` → `postgres-19`) are detected from the 2.x `info` report's `definition` (with the current tag major as the 1.x fallback), force `--restart-apps`, and get a two-step confirm showing the exact argv and data-copy warnings.** The 2.x CLI's export/import path needs `--force` on `dokku-datastore` v0.13.0+; a `<plugin>:upgrade --help` capability probe records which plugins advertise it, and the handler only sends it there (older 2.x binaries auto-export without it). **The datastore help goes to stderr** (cli-skeleton), so the probe reads both streams. Every SSH exec also sends EOF after the command (with or without a stdin payload), so a remote prompt fails fast instead of leaving a timeout-less mutation `running` forever; the worker sweeps orphan runs before reclaiming jobs so a dead owner's run cannot be retried. The 1.x generation has no data-migration path, so a cross-major upgrade is refused. `--shm-size`/networks are supported on both and not cleared by omission. Flags are source-verified against dokku-postgres 1.36.4 / dokku-redis 1.42.1 and the 2.7.0 `dokku-datastore` generation. The dashboard/nav entry is labeled **Apps** (`/`); there is no separate `/apps/new` nav link (the dashboard button remains).

## Deploy

- Prod deploys via `git push dokku main` (the `dokku` git remote). The app must have `/app/data` storage-mounted (SQLite + SSH keys); healthcheck is `/healthz`; full runbook in `PLAN.md` §11.
- If `PLAN.md` and the `Makefile` disagree, the Makefile wins.
