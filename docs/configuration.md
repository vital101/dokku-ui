# Configuration reference

All runtime configuration is environment variables, parsed by
`Settings::from_map` in `src/settings.rs` (a pure function of an env map, so
every default below is unit-tested). Invalid values fail startup with a
typed error naming the variable — the app never silently ignores a typo.

> **Development defaults are for local development only.** In particular the
> compiled-in `SECRET_KEY` default is public knowledge (it is in the source
> tree). Production deployments **must** set their own (see matrix below).

## Core

| Variable | Dev default | Production guidance | Purpose |
|---|---|---|---|
| `PORT` | `8080` | set by Dokku | HTTP listen port |
| `DATABASE_URL` | `sqlite://dev-data/dokku-ui.db?mode=rwc` | `sqlite:///app/data/dokku-ui.db` | SQLite database (sessions, runs, jobs, snapshot — everything) |
| `SECRET_KEY` | ⚠️ committed dev value | **required**: fresh random, ≥32 bytes (`openssl rand -hex 32` ideal) | actix-session cookie signing |
| `COOKIE_SECURE` | `false` | `true` behind TLS | `Secure` flag on the session cookie |
| `SESSION_TTL_SECS` | `604800` (7d) | — | rolling session lifetime |
| `RUST_LOG` | `dokku_ui=info,actix_web=info` | `info` | `tracing-subscriber` env filter (not part of `Settings`) |

## Dokku SSH connection

| Variable | Dev default | Production guidance | Purpose |
|---|---|---|---|
| `DOKKU_HOST` | `host.docker.internal` | the host (same host: its reachable name/IP) | SSH target |
| `DOKKU_SSH_PORT` | `22` | `22` unless customized | SSH port |
| `DOKKU_SSH_USER` | `dokku` | `dokku` | SSH user |
| `DOKKU_SSH_KEY_PATH` | `dev-data/ssh/id_ed25519` | `/app/data/ssh/id_ed25519` | ed25519 private key; authorize the matching `.pub` on the host (`ssh-keys:add` or `authorized_keys`) |
| `DOKKU_SSH_HOST_KEYS_PATH` | unset | `/app/data/ssh/known_hosts` | first-use host-key store; unset = accept-on-first-use in memory |
| `DOKKU_ROOT_SSH_USER` | unset | `root` to enable root-gated screens | second SSH identity for `plugin:install`/`plugin:update` and `ssh-keys:add`/`remove`, which Dokku 0.38.4 refuses for non-root users. Unset ⇒ those run over the main connection and dokku's refusal is annotated with a hint naming this variable |
| `DOKKU_ROOT_SSH_KEY_PATH` | main key | plain-`authorized_keys` key for that user | key for the root login. **Must not** be an sshcommand-forced entry: the root session sends an explicit `dokku ` prefix |

The client keeps **one persistent SSH connection** (keepalive 30s, one
channel per command). A fresh connection per command trips the host's SSH
rate limiting, which is why the dashboard's fan-out uses this single session.

## Command execution & retention

| Variable | Default | Purpose |
|---|---|---|
| `COMMAND_TIMEOUT_SECS` | `30` | timeout for *read* commands. Mutating actions intentionally have no timeout so long builds stream to completion |
| `SNAPSHOT_REFRESH_SECS` | `1800` (30m) | background dashboard-snapshot refresh cadence (must be > 0) |
| `ACTIVITY_TTL_SECS` | `7776000` (90d) | audit-run retention (admins can override in `/settings`) |
| `RUN_LOG_TTL_SECS` | `604800` (7d) | run-line retention; run metadata outlives it (admins can override in `/settings`) |
| `REAUTH_TTL_SECS` | `300` (5m) | how long a re-authentication unlocks reveals/edits (config values, DSNs, webhook secrets) |

## Live logs

| Variable | Default | Purpose |
|---|---|---|
| `LOG_STREAM_MAX_SECS` | `3600` (1h) | hard lifetime cap for a live-log tail. The SSE generator emits `event: end` (browser reconnects) while the SSH task independently closes the channel at the same deadline, so a lost viewer can never leave `docker logs --follow` running. `0` disables the cap (keepalives still run) |

## Interactive app terminals

The Processes tab can open a large modal terminal on a running container
(`dokku enter`) over an SSH PTY and a WebSocket, rendered with vendored
xterm.js. Opening one requires a `ManageApps` role and a fresh
re-authentication window; the modal hosts the reauth form and reopens after
verification. Tickets are single-use, 30-second, CSRF-minted rows in shared
SQLite, so any web container can redeem a ticket minted by another. Session
input/output is never persisted (only `app.enter` lifecycle lines in the
audit trail), and each session's SSH channel is closed on viewer disconnect,
idle timeout, or the hard lifetime cap without tearing down the shared SSH
connection. Reverse proxies must forward WebSocket `Upgrade`/`Connection`
headers (Dokku's nginx vhost does). Only the `docker-local` scheduler's
`enter` trigger is assumed.

| Variable | Default | Purpose |
|---|---|---|
| `TERMINAL_ENABLED` | `true` | global kill switch; `false` hides terminal controls and rejects modal/ticket/WS routes |
| `TERMINAL_MAX_SECS` | `3600` (1h) | hard lifetime cap for one terminal session (enforced in the SSH task, independent of the browser); `0` disables |
| `TERMINAL_IDLE_SECS` | `1800` (30m) | end a session after this long with no terminal input or output; `0` disables |

## Metrics sampling (service/volume stats)

| Variable | Default | Purpose |
|---|---|---|
| `METRICS_REFRESH_SECS` | `60` | cheap service-stat sampling interval; `0` disables metrics collection |
| `METRICS_DU_EVERY_SECS` | `900` | expensive data-dir size (`du`) sampling interval; `0` disables data-size samples only |
| `METRICS_TTL_SECS` | `7776000` (90d) | metric-row retention; `0` disables pruning |

## Remote lookup caches (shared SQLite)

Both caches fetch from the public internet and back off on failure
(stale-on-failure, negative-cached 404s). `0` disables fetching entirely
(the dependent UI degrades to "—" / empty).

| Variable | Default | Purpose |
|---|---|---|
| `IMAGE_TAGS_TTL_SECS` | `21600` (6h) | Docker Hub tag lists for the service image-upgrade selector |
| `PLUGIN_VERSIONS_TTL_SECS` | `86400` (24h) | latest upstream plugin versions (GitHub releases/tags) on the Plugins page |

## Post-deploy health check

After a successful deploy-from run the executor polls `ps:report` and the
Deploy tab shows an unhealthy banner (with rollback) if the app never comes
up healthy.

| Variable | Default | Purpose |
|---|---|---|
| `DEPLOY_HEALTH_SETTLE_SECS` | `10` | delay before polling starts |
| `DEPLOY_HEALTH_INTERVAL_SECS` | `5` | interval between polls |
| `DEPLOY_HEALTH_ATTEMPTS` | `6` | number of polls; `0` disables the check |

## Reverse-proxy authentication (env-only, off by default)

When your edge proxy (e.g. oauth2-proxy, Authelia, Traefik forwardAuth)
already authenticates users, Dokku UI can trust its identity header — but
**only** from direct peers inside the trusted CIDRs.

| Variable | Default | Purpose |
|---|---|---|
| `TRUSTED_PROXY_CIDRS` | empty ⇒ off | comma-separated CIDRs/IPs allowed to assert identity headers |
| `PROXY_AUTH_HEADER` | `x-forwarded-user` | header carrying the user's email (lowercased) |
| `PROXY_AUTH_DEFAULT_ROLE` | `viewer` | role granted to auto-registered users (`admin`/`operator`/`viewer`) |

Auto-registered users get an unusable `!proxy-auth` password hash (they
cannot password-login), the session is renewed before the user is bound,
and an admin can promote them from `/users`. Never expose the app port
directly while proxy auth is enabled — the CIDR check trusts whoever can
reach the socket.

## Instance settings (admin UI, not env)

`/settings` (admins only) persists in SQLite and overrides env policy where
noted: public URL (used to build password-reset links), login banner,
dashboard app-filter globs, and activity/run-log TTL overrides applied at
run-prune time with the env values above as fallback.
