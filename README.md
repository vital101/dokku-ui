# Dokku UI

[![CI](https://github.com/vital101/dokku-ui/actions/workflows/ci.yml/badge.svg)](https://github.com/vital101/dokku-ui/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-%E2%89%A51.95-orange)](https://www.rust-lang.org/)
[![Dokku](https://img.shields.io/badge/Dokku-verified%200.38.4-1f6f8b)](https://dokku.com/)
[![Container](https://img.shields.io/badge/GHCR-ghcr.io%2Fvital101%2Fdokku--ui-2b5dab)](https://github.com/vital101/dokku-ui/pkgs/container/dokku-ui)

A server-rendered management UI for [Dokku](https://dokku.com/) — apps,
services, storage, deploys, TLS, users, and plugins, driven entirely over SSH
with no `docker.sock`, no SPA, and no Node.

Dokku UI runs as an ordinary Dokku app on the host it manages. Every action
is a persisted, audited background job; every page is server-rendered
(actix-web + Askama templates + HTMX partials + Tailwind, all behind a strict
CSP with no inline JS and no inline CSS except the route-scoped style
allowance xterm.js needs on the Processes page).

![Dokku UI app overview](docs/images/app-overview.png)

*An app Overview tab: live status, process/deployed cards, app details, and
the lifecycle actions. Screenshot captured from the fixture-backed mock
server (`examples/mock_server.rs`) — no real host involved.*

<details>
<summary>Dashboard</summary>

![Dokku UI dashboard](docs/images/dashboard.png)

</details>

## Features

**Apps**

- Five-step creation wizard (name, build, services, volumes, review) that
  renders the exact command plan before anything executes.
- Lifecycle: create, destroy (typed-name confirmation), start/stop/restart/
  rebuild, scale per process type.
- Tabs for Overview, Processes (formation, `ps:inspect`, resource
  limits/reserves edit, and an interactive `dokku enter` terminal modal for
  running containers behind re-auth), Cron (run/suspend/resume, per-task and
  app-wide),
  Build (buildpacks order, builder, build dir, scheduler), Deploy, TLS,
  Services, Config (batched env editing), Domains (with DNS pre-check), Ports
  (+ proxy status), Logs (bounded viewer + live SSE tail), Activity, and
  Settings (rename, deploy lock, maintenance, HTTP basic auth).

**Deploys**

- SSH push URL and deploy-branch management on the Deploy tab, plus
  `git:sync`, `git:from-image`, and `git:from-archive` jobs.
- GitHub webhook receiver (`POST /webhooks/github/{app}`, HMAC-SHA256,
  host-aware repo/branch matching) that enqueues deploys as you push.
- Post-deploy health polling with an unhealthy banner and one-click rollback
  to the previous known-good source of the same kind.

**TLS**

- Let's Encrypt status/expiry, enable/disable/revoke/cleanup, email and
  staging configuration, and the server-wide auto-renew cron toggle — all
  capability-gated, so a host without the plugin gets an explanation instead
  of an error. Read-only `certs:report` card alongside.

**Datastores (12 plugins)**

- PostgreSQL, MySQL, Redis, MongoDB, MariaDB, Memcached, RabbitMQ,
  ClickHouse, CouchDB, Elasticsearch, NATS, and Solr — the full dokku-org
  datastore set, filtered by what's actually installed on the host.
- Create (with image/version/custom-env advanced options), link/unlink,
  expose/unexpose, clone, promote, and image upgrades. Both datastore
  generations are supported (1.x bash plugins and the 2.x
  `dokku-datastore` Go line) — the UI derives the generation from
  `plugin:list` and picks argv shapes and parsers together.
- Destroy is refused while any app is linked, checked at enqueue time *and*
  again by the job executor.

**Volumes**

- All-app mount overview (`storage:report`), mount/unmount, named storage
  entries, and per-entry disk usage.

**Multi-user, audited, multi-container**

- Roles (admin/operator/viewer) enforced server-side on every request;
  self-service password change; admin-generated one-time password-reset
  links; re-authenticated elevation for reveals (config values, service
  DSNs, webhook secrets).
- Every mutation is a persisted job with actor/operation/target attribution,
  streamed output redacted before it is stored, and per-user completion
  toasts. Nothing secret-bearing is ever echoed into a run log.
- Reverse-proxy header auth (trusted-CIDR gated, env-only) if your edge
  already authenticates users.
- All request-path state (sessions, runs, jobs, dashboard snapshot,
  capabilities) lives in shared SQLite, so `dokku ps:scale dokku-ui web=N`
  is safe on a single host — proven by `tests/horizontal.rs`.
- Light/dark theming and a `⌘K` command palette.

**Not (yet):** a JSON:API/JWT layer, teams/scoped grants, multi-server
switching, a git-over-HTTP push server, manual certificate upload, and a
live app CPU/memory graph (Dokku exposes no stats command). See
[`GAPS.md`](GAPS.md) for the full parity map against Dokku Pro and the
documented divergences.

## Requirements

- **Production:** a Dokku host (developed and verified against Dokku
  **0.38.4**; datastore plugins in either the 1.x bash or 2.x
  `dokku-datastore` generations).
- **Development:** Docker + Make. The host needs **no Rust toolchain** —
  everything (compiler, Tailwind standalone binary, coverage tooling) runs
  inside the dev container via the `Makefile`.

## Quickstart (development)

```sh
make up        # dev server on http://localhost:8080 + Tailwind watch
```

Open <http://localhost:8080> and complete the first-run setup wizard to
create the first admin account. Dev state (SQLite database, SSH key,
`known_hosts`) lives in the gitignored `dev-data/` directory.

Useful targets:

| Target | What it does |
|---|---|
| `make up` | dev server (bacon run when attached to a TTY) + CSS watch |
| `make test` | Tailwind build, then `cargo test` in the container |
| `make lint` | `cargo fmt --check` + `cargo clippy --all-targets -- -D warnings` |
| `make coverage-gate` | line coverage ≥ 90% (ignoring `src/main.rs`, `src/dokku/russh_client.rs`) |
| `make fmt` / `make css` | format Rust / rebuild CSS |
| `make bash` | shell in the dev container (`bacon test` for the TDD watch loop) |
| `make prod-build` | build the production image |

Two quirks worth knowing before your first `cargo test`:

- `static/css/app.css` is a generated, gitignored artifact and several tests
  request it — that is why `make test` builds the CSS first. On a fresh
  checkout, bare `cargo test` fails until the CSS exists.
- `tests/dokku_smoke.rs` is `#[ignore]`d: it talks to a *live* Dokku host
  via `DOKKU_HOST`/`DOKKU_SSH_KEY_PATH`/`DOKKU_SSH_USER`. Run it deliberately
  with `cargo test -- --ignored` only, never in CI.

To poke the UI without any host at all, run the fixture-backed mock server
(complete the `/setup` flow in the browser first):

```sh
docker compose run --rm -p 8080:8080 web sh -c \
  'tailwindcss -i assets/input.css -o static/css/app.css --minify && \
   cargo run --example mock_server'
```

## Deploying to Dokku

The full runbook (config table, key generation, root-gated commands,
scaling, backups) is in [`docs/deployment.md`](docs/deployment.md). The
short version:

```sh
dokku apps:create dokku-ui
dokku storage:mount dokku-ui /var/lib/dokku/data/services/dokku-ui:/app/data
dokku config:set dokku-ui \
  SECRET_KEY=$(openssl rand -hex 32) \
  DATABASE_URL=sqlite:///app/data/dokku-ui.db \
  DOKKU_SSH_KEY_PATH=/app/data/ssh/id_ed25519 \
  DOKKU_SSH_HOST_KEYS_PATH=/app/data/ssh/known_hosts \
  COOKIE_SECURE=true
ssh-keygen -t ed25519 -f /var/lib/dokku/data/services/dokku-ui/ssh/id_ed25519 -N ''
dokku ssh-keys:add dokku-ui /var/lib/dokku/data/services/dokku-ui/ssh/id_ed25519.pub

# Option A — deploy from source (this repo):
git remote add dokku dokku@<your-host>:dokku-ui
git push dokku main

# Option B — deploy the published image instead:
dokku git:from-image dokku-ui ghcr.io/vital101/dokku-ui:v0.1.0
```

> ⚠️ **`SECRET_KEY`***: a development default is compiled in so the app runs
> out of the box locally. It is public knowledge — **never deploy with it**.
> Always set a fresh ≥32-byte random value (hex from `openssl rand -hex 32`
> is ideal). See [`docs/configuration.md`](docs/configuration.md).

Plugin installs/updates and SSH-key management need root on Dokku 0.38.4.
Set `DOKKU_ROOT_SSH_USER=root` (plus `DOKKU_ROOT_SSH_KEY_PATH` if you use a
separate key, authorized as a *plain* `authorized_keys` entry) to enable
those screens; without it they fail closed with an explanatory hint in the
run log. Details in [`docs/deployment.md`](docs/deployment.md).

## Configuration

All configuration is environment variables, read by
`Settings::from_map` in `src/settings.rs` (hence unit-testable without a
process env). The essentials:

| Variable | Dev default | Production |
|---|---|---|
| `PORT` | `8080` | set by Dokku |
| `DATABASE_URL` | `sqlite://dev-data/dokku-ui.db?mode=rwc` | `sqlite:///app/data/dokku-ui.db` |
| `DOKKU_HOST` / `DOKKU_SSH_PORT` / `DOKKU_SSH_USER` | `host.docker.internal` / `22` / `dokku` | your host |
| `DOKKU_SSH_KEY_PATH` | `dev-data/ssh/id_ed25519` | `/app/data/ssh/id_ed25519` |
| `DOKKU_SSH_HOST_KEYS_PATH` | unset (accept-on-first-use) | `/app/data/ssh/known_hosts` |
| `DOKKU_ROOT_SSH_USER` / `DOKKU_ROOT_SSH_KEY_PATH` | unset | `root` / key path (optional, see above) |
| `SECRET_KEY` | ⚠️ committed dev value | **required**: fresh random ≥32 bytes |
| `COOKIE_SECURE` | `false` | `true` behind TLS |
| `TRUSTED_PROXY_CIDRS` | empty (proxy auth off) | CIDR list if your edge authenticates |
| `RUST_LOG` | `dokku_ui=info,actix_web=info` | `info` |

The complete table (timeouts, TTLs, metrics sampling, deploy-health polling,
cache TTLs) is in [`docs/configuration.md`](docs/configuration.md).

## Security

See [`SECURITY.md`](SECURITY.md) for reporting vulnerabilities and supported
versions. In short: CSRF tokens on every POST (enforced by the `CsrfForm`
extractor, not by convention), argon2id password hashing, server-side
sessions in SQLite, a strict CSP with no inline scripts (the Processes page
allows inline styles only for xterm.js's injected style nodes), masked
secrets by default with re-auth-gated reveals (`Cache-Control: no-store`),
and run-log redaction of config values, DSNs, basic-auth passwords, webhook
secrets, and URL credentials before anything is persisted.

## Architecture

```
browser ──HTTPS──▶ actix-web (this app) ──SSH (russh, one persistent
                     │                     connection, channel per command)
                     ├─▶ SQLite (users, sessions, jobs, runs, snapshot,
                     │           capabilities, deploy sources, caches)
                     └─▶ Dokku host (dokku / plugin commands over SSH)
                              ▲
              GitHub webhook ─┘  POST /webhooks/github/{app} (HMAC-checked)
```

- **Functional core, imperative shell.** `src/domain/` is pure (newtypes,
  exhaustive `DokkuCommand::argv()`, parsers, validators — no IO). IO lives
  behind the `DokkuClient` trait: a fixture-backed `MockClient` in tests,
  `RusshClient` (the only russh-dependent file) in production. SQLite access
  is in `src/storage/` (sqlx runtime queries, embedded migrations).
- **Every mutation is a persisted job** (`JobSpec` plans in
  `src/domain/job.rs`, executed by a worker pool that reclaims expired
  leases across containers). Handlers never shell out directly.
- **Capabilities gate the UI, never the command time.** One probe row
  (dokku version, `plugin:list`, `<family>:help`) in shared SQLite decides
  which tabs, forms, and plugin families render.
- **HTMX fragments always answer HTTP 200** (failures render a retry card),
  because htmx does not swap 4xx/5xx responses. The 403 from the auth
  middleware remains authoritative for authorization.
- **Server-rendered, no SPA.** Askama templates compile at build time;
  JavaScript is a few small external files (`static/js/`) and htmx is
  vendored (see [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)).

Deeper tour: [`docs/architecture.md`](docs/architecture.md). Design history:
[`PLAN.md`](PLAN.md) and [`GAPS.md`](GAPS.md).

## Project layout

```
src/domain/     pure logic: newtypes, DokkuCommand argv, parsers, validators, JobSpec
src/dokku/      DokkuClient trait, russh impl, snapshot/capabilities stores, workers
src/storage/    SQLite repositories + embedded migrations (migrations/)
src/auth/       password hashing, CSRF extractor, RBAC, re-auth, proxy auth
src/web/        handlers + route registration (src/web/mod.rs)
templates/      Askama templates
tests/          integration suites; golden Dokku output in tests/fixtures/
examples/       fixture-backed mock server for local poking
docs/           configuration, deployment, architecture, releasing
```

## Contributing

See [`CONTRIBUTING.md`](CONTRIBUTING.md) — Docker-only workflow, the
`make` commands, the invariants new code must keep, and the definition of
done (tests green, `make lint` clean, `make coverage-gate` ≥ 90%).

## License

MIT — see [`LICENSE`](LICENSE). Vendored and build-time third-party material
is listed in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

Dokku UI is an independent open-source project. It is not affiliated with
or endorsed by the Dokku project or Dokku Pro; "Dokku" is a trademark of
its respective owners. Feature parity with Dokku Pro (see
[`GAPS.md`](GAPS.md)) is an independent reimplementation.
