# Deployment runbook

Dokku UI deploys to Dokku **as a Dokku app on the host it manages**, over
SSH (`ssh dokku@<host>`, executed with russh — pure Rust, no `docker.sock`,
no host mounts beyond its own `/app/data` storage). Target host: Dokku
0.38.4 (datastore plugins in either the 1.x bash generation or the 2.x
`dokku-datastore` Go generation are both supported).

## Option A — deploy from source (git push)

```sh
dokku apps:create dokku-ui
dokku storage:mount dokku-ui /var/lib/dokku/data/services/dokku-ui:/app/data
dokku config:set dokku-ui \
  SECRET_KEY=$(openssl rand -hex 32) \
  DATABASE_URL=sqlite:///app/data/dokku-ui.db \
  DOKKU_SSH_KEY_PATH=/app/data/ssh/id_ed25519 \
  DOKKU_SSH_HOST_KEYS_PATH=/app/data/ssh/known_hosts \
  COOKIE_SECURE=true \
  DOKKU_HOST=<your-host>
# generate the app's keypair and authorize it on the host:
ssh-keygen -t ed25519 -f /var/lib/dokku/data/services/dokku-ui/ssh/id_ed25519 -N ''
dokku ssh-keys:add dokku-ui /var/lib/dokku/data/services/dokku-ui/ssh/id_ed25519.pub
git remote add dokku dokku@<your-host>:dokku-ui
git push dokku main
```

The health check is `GET /healthz` (`app.json`). First visit redirects to
the `/setup` wizard — create the first admin there.

## Option B — deploy the published container image

Releases publish `ghcr.io/vital101/dokku-ui` (multi-arch
`linux/amd64` + `linux/arm64`, with provenance attestations). Either let
Dokku pull it:

```sh
dokku apps:create dokku-ui
dokku storage:mount dokku-ui /var/lib/dokku/data/services/dokku-ui:/app/data
dokku config:set dokku-ui SECRET_KEY=$(openssl rand -hex 32) \
  DATABASE_URL=sqlite:///app/data/dokku-ui.db \
  DOKKU_SSH_KEY_PATH=/app/data/ssh/id_ed25519 \
  DOKKU_SSH_HOST_KEYS_PATH=/app/data/ssh/known_hosts \
  COOKIE_SECURE=true DOKKU_HOST=<your-host>
# …keypair as above…
dokku git:from-image dokku-ui ghcr.io/vital101/dokku-ui:v0.1.0
```

…or run it standalone (the compiled-in defaults point at `dev-data/`, so
all paths must be set explicitly):

```sh
mkdir -p ./data/ssh
chmod 777 ./data ./data/ssh   # image runs as uid 1000; SQLite must open its file here
ssh-keygen -t ed25519 -f ./data/ssh/id_ed25519 -N ''
# authorize ./data/ssh/id_ed25519.pub for the dokku user on the host
docker run -d --name dokku-ui -p 8080:8080 \
  -v "$PWD/data:/app/data" \
  -e SECRET_KEY="$(openssl rand -hex 32)" \
  -e DATABASE_URL="sqlite:///app/data/dokku-ui.db" \
  -e DOKKU_HOST="<your-host>" \
  -e DOKKU_SSH_KEY_PATH=/app/data/ssh/id_ed25519 \
  -e DOKKU_SSH_HOST_KEYS_PATH=/app/data/ssh/known_hosts \
  -e COOKIE_SECURE=true \
  ghcr.io/vital101/dokku-ui:v0.1.0
```

> ⚠️ **Never deploy with the compiled-in development `SECRET_KEY`.** It is
> committed to the source tree so local development runs out of the box.
> Always set a fresh random value (≥32 bytes; `openssl rand -hex 32`).

## Root-gated screens (plugins, SSH keys)

Dokku 0.38.4 refuses every `plugin:*` command except `list`/`help` unless
run as root. To make the Plugins page and SSH-key management work, opt
into a second SSH login:

```sh
# the app's public key must be a PLAIN authorized_keys entry for root —
# NOT sshcommand-forced — because the root session sends an explicit
# `dokku ` prefix which a forced command would double:
cat /var/lib/dokku/data/services/dokku-ui/ssh/id_ed25519.pub >> /root/.ssh/authorized_keys
dokku config:set dokku-ui DOKKU_ROOT_SSH_USER=root
```

`DOKKU_ROOT_SSH_KEY_PATH` defaults to the main key; set it if the root
login uses a different key. Without `DOKKU_ROOT_SSH_USER`, these commands
run over the main `dokku` connection and dokku's "must be run as root"
refusal gets a hint appended in the run log naming the variable.

## Scaling (`web=N`)

```sh
dokku ps:scale dokku-ui web=3
```

is safe on a single host. All request-path state (sessions, action runs and
jobs, the dashboard snapshot, capabilities, caches) lives in SQLite on the
shared `/app/data` mount (WAL + busy timeout); the run stream DB-polls, so
a modal started on one container streams fine from another. Each container
runs its own background refresher — bounded, acceptable. This is
**same-host only**: SQLite sharing does not extend across machines.

Boot-time migration races are handled: every container runs the embedded
migrations at startup, `storage::connect` retries with backoff, exactly
one wins the DDL race and the rest pick up its schema.

## Backups

Back up `/app/data` (the SQLite file + `ssh/` keys). Migrations are
forward-only embedded SQL: **before any upgrade that changes schema, take
a backup**, and treat downgrade-after-migration as a restore operation,
not a redeploy. Rollback of the *app version* only (no schema change) is
"redeploy the previous tag/image" — see [`releasing.md`](releasing.md).

## Operational notes

- **One persistent SSH connection**, one channel per command. Dashboard
  loads fan out over it; do not "optimize" this into a connection per
  command — it trips the host SSH rate limit.
- The background snapshot refresher runs every 30 minutes
  (`SNAPSHOT_REFRESH_SECS`); per-app detail loads on demand. A cold-starting
  container serves the stored snapshot row with zero SSH.
- Read commands time out at `COMMAND_TIMEOUT_SECS` (30s); mutating actions
  intentionally have **no timeout** so long builds stream to completion.
- Logs: `RUST_LOG` (default `dokku_ui=info,actix_web=info`). Health:
  `GET /healthz`.
