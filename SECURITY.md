# Security policy

## Supported versions

Dokku UI is pre-1.0. Only the **latest released `0.x`** version receives
security fixes; older `0.x` releases are not backpatched. Upgrade to the
latest release (and check `CHANGELOG.md` for security-relevant changes).

| Version | Supported |
|---|---|
| latest `0.x` | ✅ |
| older `0.x` | ❌ |

## Reporting a vulnerability

**Do not open a public issue for security vulnerabilities.**

Preferred: GitHub Private Vulnerability Reporting — go to the repository's
**Security** tab → **Report a vulnerability**. If you cannot use it, email
the maintainer at **jack.slingerland@gmail.com** with `SECURITY:` in the
subject.

Please include:

- Affected version(s) and Dokku / plugin versions.
- Description and impact, with reproduction steps or proof-of-concept.
- **Redacted** logs only (see below).

Response targets (best effort for a solo-maintainer project): acknowledge
within 72 hours, and provide a fix or published remediation plan within
30 days for confirmed issues. Please give us a reasonable window to ship a
fix before public disclosure; we will credit reporters in the release notes
unless you prefer anonymity.

## Never paste these into issues, PRs, or screenshots

- Service DSNs / connection strings, database passwords, TLS private keys.
- Unmasked `config:show` output, webhook secrets, or `SECRET_KEY`.
- SSH private keys (`id_ed25519`), `dev-data/` contents, or SQLite files.

Fixture DSNs are redacted to `XXXXXX` — keep them that way.

## Production hardening checklist

- **Set your own `SECRET_KEY`** (≥32 random bytes, e.g.
  `openssl rand -hex 32`). The compiled-in development default is public
  knowledge and must never be used in production.
- `COOKIE_SECURE=true` behind TLS; serve only over HTTPS.
- Scope the app's SSH key narrowly: it is a Dokku remote user. Review what
  it can do as if it were an admin credential — because it is one.
- Root login (`DOKKU_ROOT_SSH_USER`) is opt-in. The key must be a *plain*
  `authorized_keys` entry; treat its security accordingly.
- Reverse-proxy auth (`TRUSTED_PROXY_CIDRS`): only enable when the app port
  is unreachable except through trusted proxies. Anyone who can reach the
  socket and spoof the header from a trusted CIDR is trusted.
- Back up `/app/data` (SQLite + `ssh/`). Migrations are forward-only;
  restore is the downgrade path after a schema-changing upgrade.
- Keep Dokku and datastore plugins patched; capability gating means the UI
  adapts to newer hosts, but known-bad plugin generations are your host's
  responsibility too.

## Security design (summary)

CSRF tokens enforced by extractor on every POST; argon2id password hashing;
server-side SQLite sessions (revocable — password resets/changes purge other
sessions); strict CSP with no inline JS/CSS; secrets masked by default with
re-auth-gated reveals (`Cache-Control: no-store` + audit entry); run lines
redacted before persistence; constant-time HMAC-SHA256 webhook verification
with a 256 KiB body cap; RBAC enforced in auth middleware (403 authoritative,
UI hiding is cosmetic). Full notes: `docs/architecture.md`, `GAPS.md`.
