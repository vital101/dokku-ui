# Architecture

A public tour of how Dokku UI is put together. The historical design record
is [`../PLAN.md`](../PLAN.md); the Dokku-Pro parity map (and what is
deliberately divergent) is [`../GAPS.md`](../GAPS.md); contributor-facing
invariants are in [`../CONTRIBUTING.md`](../CONTRIBUTING.md).

## Shape

```
browser ──HTTPS──▶ actix-web process ──SSH──▶ Dokku host
                     │  (russh, 1 persistent     (dokku + plugins)
                     │   connection, channel
                     │   per command)
                     ├─▶ SQLite ─ users, sessions, action_jobs/runs,
                     │            snapshot row, capabilities row,
                     │            deploy sources/health, caches, metrics
                     └─▶ outbound HTTPS (cached): GitHub (plugin latest
                                          versions), Docker Hub (tags)

GitHub ──POST /webhooks/github/{app}──▶ (HMAC-SHA256, the one public route)
```

Server-rendered Rust (actix-web 4) + Askama compile-time templates + HTMX
partials + Tailwind v4 (standalone binary, no Node). No SPA, no
`docker.sock`. Dokku is driven over SSH via russh.

## Layers

| Layer | Where | Notes |
|---|---|---|
| Pure core | `src/domain/` | No IO. Newtypes (`AppName`, `Email`, `Password`), the exhaustive `DokkuCommand::argv()`, output parsers, pure validators, `JobSpec` plans. Highest test density; golden fixtures in `tests/fixtures/`. |
| IO seam | `src/dokku/` | `DokkuClient` trait. `RusshClient` in prod (the **only** russh-dependent file); fixture-backed `MockClient` in tests. Snapshot + capabilities stores, worker pool. |
| Storage | `src/storage/` | SQLite via sqlx (runtime queries, no macros; migrations embedded from `migrations/`). Repositories per aggregate. |
| Auth | `src/auth/` | argon2id hashing, `CsrfForm` extractor, session store, RBAC (`permission_for`), re-auth window, trusted-proxy header auth, password-reset tokens. |
| Web | `src/web/` | Handlers; routes registered in exactly one place (`src/web/mod.rs`). Middleware resolves the session user per request and enforces RBAC. |

## Key mechanisms

**Every mutation is a persisted job.** Handlers build a validated `JobSpec`
plan and enqueue it (`fragments::enqueue_action_run`). An executor claims
its own job *by id*, verifies ownership, runs the plan's commands over SSH,
and streams output into a persisted run (`action_runs`/`action_run_lines`,
random 64-hex ids). The SSE route polls the DB, so any container can stream
any run. Transient connect/timeout errors retry with backoff; exit-status
failures never retry; destructive/`AppCreate`-containing plans are
single-attempt. Payloads rehydrate through the newtype constructors, so a
tampered row fails without touching the host. Secrets (config values,
basic-auth passwords, webhook secrets, URL credentials) travel in
`JobPayload.redactions` and are masked from every persisted line.

**Capabilities gate the UI.** A single probe row in shared SQLite (dokku
version, `plugin:list` inventory, `<family>:help` checks) is refreshed like
the dashboard snapshot. Every `DokkuCommand` variant declares a
`requirement()`; handlers consult it to render a tab/form or an explanatory
"requires plugin X" state — never to fail at command time. Plugin
*generations* (1.x bash vs 2.x `dokku-datastore`) are derived from the
`plugin:list` version column and select argv shapes + parsers together.

**Shared snapshot, zero-SSH cold starts.** The dashboard snapshot is a
singleton SQLite row published by a background refresher (30-min cadence).
Per-app patches run under a short `BEGIN IMMEDIATE` read-modify-write; a
full refresh yields to a patch that landed mid-build (millisecond
`updated_at` marker). Every container serves the same row. This — plus
DB-backed sessions/runs/jobs — is why `ps:scale web=N` works on one host
(see `tests/horizontal.rs`).

**RBAC in middleware, not handlers.** `permission_for(method, path)` is a
pure function: `/users*` + `/settings*` are admin-only, GETs are viewable,
a small self-service set (logout, password, re-auth, toast acks) is open to
all roles, everything else needs manage-apps. Unknown roles fail closed to
viewer; sessions of deleted users are purged. UI hiding for viewers is a
nicety; the 403 is authoritative.

**HTMX fragments always return 200.** htmx does not swap 4xx/5xx responses,
so failures render an inline retry card. Full pages still 404/403 normally.

**Strict CSP, no inline JS/CSS.** Page JS is external
(`static/js/actions.js`, `logs.js`, `terminal.js`, `theme.js`,
`palette.js`); htmx and xterm.js are vendored; htmx's auto-injected style
tag is disabled via meta config. The Processes page is the one route with a
scoped CSP exception: `style-src 'self' 'unsafe-inline'` (xterm.js injects
`<style>` nodes and style attributes at runtime) and explicit `ws://`/`wss://`
origins for the terminal WebSocket; every other page keeps the strict
policy. A `CsrfForm<T>` extractor makes forgetting CSRF on a POST a
compile-time impossibility.

**Interactive terminals are channel-local SSH PTY sessions.** The Processes
tab opens a modal that mints a single-use, CSRF-protected ticket (SQLite,
30s TTL), then connects a WebSocket whose handshake validates the ticket
owner/app and Origin. The server runs `dokku enter` through
`DokkuClient::open_terminal` (PTY requested, no EOF sent), bridges raw bytes
and resize control frames, and enforces `TERMINAL_MAX_SECS`/idle caps in the
SSH task. Closing the modal closes only the channel; the shared SSH session
survives. Sessions require `ManageApps` plus a valid re-auth window and are
audited as `app.enter` runs.

## Dokku integration invariants (do not "fix")

These are Dokku 0.38.4 realities, locked in code + fixtures + tests:

- Dokku is reached as `dokku@host` over **one persistent SSH connection**;
  argv is always shell-quoted (the 1.x services' `<plugin>:logs` needs an
  explicit empty-string argv slot that must survive SSH).
- Every argv payload must be **single-line and single-quote-free**: dokku's
  SSH wrapper re-splits `$SSH_ORIGINAL_COMMAND` with `xargs -n 1`, which
  understands neither `'\''` escapes nor newlines.
- Parsers, argv (`src/domain/command.rs`), and `tests/fixtures/` move in
  lockstep; fixtures are golden captures from a real 0.38.4 host (DSNs
  redacted to `XXXXXX`), some source-verified against dokku/plugin sources
  until captured — provenance is documented in `tests/fixtures/README.md`.
- Service stats / volume usage run **fixed read-only scripts** (never
  user-interpolated) via `<plugin>:enter` / `storage:exec`.
- Mutating actions have **no timeout**; reads use `COMMAND_TIMEOUT_SECS`.
- The GitHub webhook receiver is the only unauthenticated non-auth route:
  256 KiB body cap, constant-time HMAC-SHA256, host-aware repo matching
  (a `full_name` is only trusted for `github.com` remotes), 404 for
  unknown/disabled apps.
- Live-log tails are hard-capped by an SSH-side timer independent of HTTP
  polling (`LOG_STREAM_MAX_SECS`), so a blackholed viewer cannot leave
  `docker logs --follow` running; disconnecting a viewer aborts only the
  channel, never the shared session.
