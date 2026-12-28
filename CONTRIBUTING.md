# Contributing to Dokku UI

Thanks for your interest! This document covers how to develop, test, and
land changes. The short version: **everything runs in Docker**, tests are
written first (TDD is the working style), and a change is done when tests
are green, lint is clean, and coverage stays ≥ 90%.

## Prerequisites

- Docker (with Compose v2) and Make.
- That's it. The host needs **no Rust toolchain**: the dev image
  (`Dockerfile.dev`) carries rustfmt, clippy, llvm-tools, cargo-llvm-cov,
  bacon, and the pinned Tailwind standalone binary (v4.3.5).

## Getting started

```sh
git clone https://github.com/vital101/dokku-ui.git
cd dokku-ui
make up          # dev server on http://localhost:8080 + Tailwind watch
make bash        # shell in the dev container; run `bacon test` for the TDD watch loop
```

Open <http://localhost:8080> and complete the first-run `/setup` wizard to
create an admin account. Dev state (SQLite DB, SSH key, `known_hosts`) lives
in the gitignored `dev-data/` directory.

To explore the UI without any Dokku host, run the fixture-backed mock
server (complete `/setup` in the browser first):

```sh
docker compose run --rm -p 8080:8080 web sh -c \
  'tailwindcss -i assets/input.css -o static/css/app.css --minify && \
   cargo run --example mock_server'
```

## Commands

| Command | What it does |
|---|---|
| `make up` | dev server + Tailwind watch (bacon binds when attached to a TTY) |
| `make test` | Tailwind build, then `cargo test` in the container |
| `make lint` | `cargo fmt --check` + `cargo clippy --all-targets -- -D warnings` (must be clean) |
| `make coverage` | HTML coverage report (`target/llvm-cov/html/`) |
| `make coverage-gate` | coverage gate: ≥ 90% lines, ignoring `src/main.rs` + `src/dokku/russh_client.rs` |
| `make fmt`, `make css` | format Rust / rebuild CSS |
| `make prod-build` | build the production image (`docker build -t dokku-ui .`) |

Why not bare `cargo test`? `static/css/app.css` is a generated, gitignored
artifact and several tests request it — hence `make test` builds the CSS
first. If you must run cargo directly, use
`docker compose run --rm web cargo test <name-filter>` after the CSS exists.

Coverage runs must stay in the Linux container (`cargo llvm-cov` is
known-flaky on macOS). CI enforces the same 90% gate as a required check.

## Definition of done

- [ ] `make test` green
- [ ] `make lint` clean (fmt + clippy `-D warnings`)
- [ ] `make coverage-gate` ≥ 90% lines
- [ ] `CHANGELOG.md` `[Unreleased]` section updated
- [ ] Docs updated (`README.md` / `docs/`) when behavior or config changes

CI runs the same gates on every PR (see `.github/workflows/ci.yml`).

## Testing notes

- `tests/russh_integration.rs` is self-contained (in-process fake SSH
  server) and part of normal `make test`.
- `tests/dokku_smoke.rs` is `#[ignore]`d — it needs env pointing at a live
  Dokku host (`DOKKU_HOST`, `DOKKU_SSH_KEY_PATH`, `DOKKU_SSH_USER`). Run
  deliberately with `cargo test -- --ignored`, only against a host you own.
- Integration helpers live in `tests/common/mod.rs` (`test_state*()`,
  `login()`, `complete_setup()`, `run_url()`). Run-fragment bodies carry a
  random-token SSE URL — extract it with `run_url()`; never hardcode
  `/actions/runs/1/events`.
- `tests/horizontal.rs` proves the multi-container topology (two
  independent states sharing one SQLite file). **Any change to run or
  snapshot storage must keep it green.**
- `tests/fixtures/` are golden Dokku outputs. When Dokku output formats
  change, recapture (or, if no host is available, source-verify against the
  dokku/plugin source at the exact version and say so in
  `tests/fixtures/README.md`). DSNs in fixtures must stay redacted (`XXXXXX`).

## Invariants new code must keep

These are load-bearing requirements, not style preferences:

- **Functional core, imperative shell.** `src/domain/` stays pure (no IO):
  newtypes (`AppName`, `Email`, `Password`), `DokkuCommand::argv()`,
  parsers, validators. IO lives behind traits (`DokkuClient` in
  `src/dokku/`, SQLite in `src/storage/`).
- **Every mutation is a persisted job.** Handlers build validated `JobSpec`
  plans (`src/domain/job.rs`) and enqueue via `enqueue_action_run`; never
  shell out from a handler. Secrets go in `JobPayload.redactions` so they
  are masked from persisted run lines. Destructive plans (and any plan
  containing `AppCreate`) must stay single-attempt (`is_non_idempotent()`).
- **Every POST handler takes `CsrfForm<T>`.** Do not bypass the CSRF
  extractor. RBAC is enforced in the auth middleware via pure
  `permission_for(method, path)` (`src/auth/rbac.rs`), not in handlers.
- **New `DokkuCommand` variants must declare their `requirement()` gate**
  (exhaustive match) and are validated again at job rehydration.
- **Dokku argv is single-line and single-quote-free.** Dokku's SSH wrapper
  re-splits the command with `xargs -n 1`; quotes/newlines do not survive.
  Fixed read-only scripts must never interpolate user input.
- **Parsers + argv + fixtures move in lockstep.** Target host is Dokku
  0.38.4 (no `--format json` on `ps:scale`; datastore `info` depends on
  plugin generation 1.x vs 2.x) — see `docs/architecture.md`.
- **HTMX fragments always return HTTP 200** with a retry card on failure
  (`error_fragment`); htmx does not swap error responses. The middleware
  403 remains authoritative for authorization.
- **No inline JS/CSS** (strict CSP). Page JS goes in `static/js/`, Tailwind
  classes in templates/`src/` (scanned via `@source` in `assets/input.css`).
- **Errors:** `thiserror` enums in the crate; `anyhow` never crosses the
  web boundary; no `unwrap`/`expect` outside `main` and tests.
- **Rust 2024 edition, MSRV 1.95** (enforced by the CI MSRV job against the
  committed `Cargo.lock`; raised from 1.85 at launch because sqlx 0.9
  required 1.94, then to 1.95 for lock_api/parking_lot 0.5 — see
  `CHANGELOG.md`).

## Pull requests

- Branch from `main`; keep PRs focused (one concern per PR).
- Commits: plain imperative subjects (the repo history is not
  Conventional-Commits — match it). Explain *why* in the body.
- Fill in the PR template checklist honestly, including whether Dokku
  output changed (fixtures) and whether migrations are involved.
- Never commit secrets, real DSNs, unmasked config, private keys, or
  screenshots containing personal data/hostnames you don't own. The
  committed dev `SECRET_KEY` default must never be reused outside dev.
- At least one approving review is required; CI (fmt, clippy, tests,
  coverage gate, Docker smoke) must be green.

## Reporting bugs / requesting features

Use the issue templates. Include your Dokku and plugin versions
(`dokku version`, `dokku plugin:list`) and **redacted** logs — never paste
DSNs, config values, webhook secrets, or keys into an issue. For
vulnerabilities, follow [`SECURITY.md`](SECURITY.md) instead of filing a
public issue.

## Code of conduct

This project follows the [Contributor Covenant](CODE_OF_CONDUCT.md).
Be kind; keep discussion about the code.

## License

By contributing, you agree your contributions are licensed under the MIT
License (see [`LICENSE`](LICENSE)).
