# Changelog

All notable changes to Dokku UI are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Pre-1.0 semantics: minor (`0.x`) releases may contain breaking changes;
patch releases are fixes. See [`docs/releasing.md`](docs/releasing.md).

## [Unreleased]

### Added

- **Interactive app terminals** (Processes tab): an "Open terminal" button on
  running containers (and "Enter" on running process types) opens a large
  modal running xterm.js over a ticket-gated WebSocket. The server allocates
  an SSH PTY and runs `dokku enter <app> [<process-type> | --container-id
  <id>]` via the shared SSH connection, bridging raw bytes and resize
  controls (window-change) with server-side ping/pong, idle/max-lifetime
  caps, and channel-local teardown. Access requires `ManageApps` and a valid
  re-authentication window (the modal hosts the reauth form and reopens
  after verification); ticket minting is CSRF-protected with single-use
  30-second tickets in shared SQLite, and WS handshakes validate the ticket
  owner/app plus Origin. Sessions are audited as `app.enter` runs (input and
  output are never persisted). Controlled by `TERMINAL_ENABLED` (default
  on), `TERMINAL_MAX_SECS` (default 3600), and `TERMINAL_IDLE_SECS`
  (default 1800). xterm.js/addon-fit are vendored under
  `static/vendor/xterm/`; the Processes page gets a route-scoped CSP style
  allowance and explicit WebSocket origins.

### Changed

- Refreshed the toolchain and dependency set: Rust 1.101.0 in the build/dev
  images (MSRV 1.95), Debian trixie base images, actix-web/files/session,
  reqwest 0.13, russh 0.67, rand 0.10, sqlx 0.9.1, Tailwind 4.3.5, current
  GitHub Actions majors, and a fresh `Cargo.lock`. Session rows keep the
  legacy string-encoded shape so rolling deployments stay compatible, and
  three resolved cargo-deny advisory exceptions were removed.

## [0.1.0] - 2026-12-14

First public release. Backfilled from the pre-publication history
(71 commits, Sep–Dec 2026); everything below ships in this release.

### Added

- Server-rendered Dokku management UI (actix-web 4 + Askama + HTMX +
  Tailwind): no SPA, no Node, no `docker.sock`; Dokku driven over SSH via
  russh from one persistent connection.
- Authentication: first-run setup wizard, argon2id passwords, SQLite-backed
  sessions, CSRF on every POST, self-service password change, and
  admin-generated one-time password-reset links.
- App management: five-step creation wizard rendering the exact command
  plan, destroy (typed-name confirmation), start/stop/restart/rebuild,
  per-process scaling, and a 30-minute shared-SQLite dashboard snapshot
  (multi-container safe via `ps:scale web=N`).
- App tabs: Overview, Processes (incl. resource limits/reserves), Cron,
  Build (buildpacks/builder/scheduler), Deploy, TLS, Services, Config
  (batched env editing with re-auth-gated reveal), Domains (with DNS
  pre-check), Ports (+ proxy status), Logs (bounded + live SSE tail),
  Activity, Settings (rename, deploy lock, maintenance, HTTP basic auth).
- Deploy paths: SSH push URL + deploy-branch, `git:sync` /
  `git:from-image` / `git:from-archive` jobs, HMAC-SHA256 GitHub webhook
  receiver, post-deploy health polling with rollback, failed-deploy-log
  card, and deploy history.
- Let's Encrypt: status/expiry, enable/disable/revoke/cleanup,
  email/staging config, server-wide auto-renew cron toggle, and a
  `certs:report` card (plugin-capability gated).
- Datastores: the full 12-plugin dokku-org catalog (postgres, mysql, redis,
  mongo, mariadb, memcached, rabbitmq, clickhouse, couchdb, elasticsearch,
  nats, solr) with generation-aware argv/parsers for both the 1.x bash
  plugins and the 2.x `dokku-datastore` line; advanced create options,
  link/unlink, clone/promote, image upgrade with cached Docker Hub tags,
  re-auth-gated DSN/custom-env reveal, live logs, and resource stats.
  Service destroy is refused while linked (enqueue- and execution-time
  checks).
- Volumes: all-app mounts, mount/unmount, named entries, per-entry disk
  usage and host-disk summary.
- Platform: every mutation is a persisted, audited job (`JobSpec` plans)
  with redacted streamed output, retries for transient failures, and
  per-user completion toasts; capability detection probe shared via SQLite;
  RBAC (admin/operator/viewer) enforced in middleware; instance settings
  (public URL, login banner, app filter, TTL overrides); SSH-key and
  Plugins admin screens (curated catalog + custom URLs, latest-version
  lookup, two-step confirmed installs/updates, opt-in root SSH session);
  reverse-proxy header auth (trusted-CIDR gated); light/dark theme and
  `⌘K` command palette; `/healthz` healthcheck.
- Open-source launch: MIT `LICENSE`, third-party notices, `cargo-deny`
  policy, README/docs, contribution/security policies, GitHub issue/PR
  templates, CI with a hard ≥90% coverage gate, and a tagged-release
  pipeline publishing multi-arch GHCR images with provenance attestations.

### Changed

- `Cargo.lock` updated to the latest semver-compatible releases (first
  `cargo-deny` run found dozens of RustSec advisories in the stale lock).
- **MSRV raised from 1.85 to 1.94.** The old declaration was already
  untrue: `sqlx-sqlite 0.9.0` in the previous lock requires rustc 1.94
  (verified: `cargo +1.85 check` fails on the old lock, passes on
  `+1.94`). The aligned MSRV also unblocks the advisory fixes below.

### Security

- Development-default `SECRET_KEY` is compiled in for local development
  only; production must set a fresh random value (documented in README,
  `docs/configuration.md`, and `SECURITY.md`).
- `deny.toml` initial policy: licenses/bans/sources hard-deny (clean);
  advisories deny-by-default. The lockfile update + MSRV alignment fixed
  every advisory except five tied to pinned lines (`russh` 0.63 +
  `rsa` rc, `h2` 0.3 via actix-http 3, Windows-only `actix-files`,
  `cookie` 0.16 via actix-session), recorded as reviewed exceptions
  expiring 2027-06-30 with `unused-ignored-advisory = "deny"` so stale
  exceptions fail CI.

[Unreleased]: https://github.com/vital101/dokku-ui/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/vital101/dokku-ui/releases/tag/v0.1.0
