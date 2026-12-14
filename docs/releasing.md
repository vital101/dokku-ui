# Releasing

Releases are **tag-driven**: pushing an annotated `vX.Y.Z` tag runs
`.github/workflows/release.yml`, which re-runs the gates, builds the
multi-arch container image to GHCR with provenance/SBOM attestations, and
publishes a GitHub Release. There is no scheduled cadence — release when
ready, and control of the tag is the approval (solo-maintainer workflow).

## Versioning

- [Semantic Versioning](https://semver.org/spec/v2.0.0.html), pre-1.0:
  `0.x` minors **may break** (including schema/env changes, called out in
  the changelog); patches are fixes.
- One source of truth: `version` in `Cargo.toml` (and `Cargo.lock` after a
  build). The release workflow asserts the tag matches it.
- `CHANGELOG.md` follows Keep a Changelog. `[Unreleased]` accumulates
  changes; a release promotes it to a dated `## [X.Y.Z]` section.

## Release checklist

Maintainer steps, in order:

1. **Finish work on `main`** with CI green (fmt, clippy, tests, hard
   ≥90% coverage gate, Docker smoke).
2. **Promote the changelog**: rename `## [Unreleased]` → `## [X.Y.Z] - <date>`,
   start a fresh empty `[Unreleased]`, and update the link refs at the
   bottom of `CHANGELOG.md`. Commit as `Release vX.Y.Z`.
3. **Bump the version** in `Cargo.toml` to `X.Y.Z` (same commit or its own
   `Bump version to X.Y.Z` commit), and run `cargo update -w` (in the dev
   container) so `Cargo.lock` agrees.
4. **Run the full local gates**: `make test`, `make lint`,
   `make coverage-gate`, `make prod-build`.
5. **Verify against real hosts (manual, never CI)**: deploy the candidate
   to the Dokku 0.38.4 host and a 2.x-datastore host if available; walk
   apps list/info/logs/stats/upgrade and the ignored smoke test:
   `cargo test -- --ignored` with `DOKKU_HOST`/`DOKKU_SSH_KEY_PATH`/
   `DOKKU_SSH_USER` pointed at the host. Back up `/app/data` on the live
   instance first.
6. **Dry-run the release workflow**: Actions → *Release* → Run workflow →
   `dry_run=true`. Confirm both architectures build and the smoke boot
   passes. (Nothing is pushed.)
7. **Tag and push**:
   ```sh
   git tag -a vX.Y.Z -m "Dokku UI vX.Y.Z"
   git push origin main vX.Y.Z
   ```
8. **Watch the Release workflow**: gates → multi-arch image to GHCR
   (`ghcr.io/vital101/dokku-ui:vX.Y.Z`, `:X.Y`, `:latest`) → GitHub
   Release created from the `CHANGELOG.md` section (edit notes if needed).
   Verify the image pulls and boots, and the release page shows the digest.
9. **Deploy**: on the live host, `git push dokku main` (version must match
   the tag) or `dokku git:from-image dokku-ui ghcr.io/vital101/dokku-ui:vX.Y.Z`.
   Confirm `/healthz`, complete any migration, and smoke the UI.

## What the tag push produces

- Image `ghcr.io/vital101/dokku-ui` for `linux/amd64` + `linux/arm64`
  (native build jobs merged into one manifest), tags `X.Y.Z`, `vX.Y.Z`,
  `X.Y` (moving minor), and `latest` (stable releases only — pre-release
  tags like `v0.2.0-rc.1` never move `latest` or `X.Y`).
- GitHub provenance attestation + SBOM for the image (verify with
  `gh attestation verify oci://ghcr.io/vital101/dokku-ui:vX.Y.Z`).
- A GitHub Release whose body is the matching `CHANGELOG.md` section —
  no binary tarballs; the image is the artifact.

## Rollback

- **App-only rollback** (no schema change): redeploy the previous tag
  (`git push dokku <previous-tag>:main` is *not* a thing — check out the
  tag and push, or `dokku git:from-image …:vX.Y.(Z-1)`), or re-pull the
  previous image digest.
- **Schema-changing releases are forward-only** (embedded migrations).
  Downgrading after a migration means restoring the `/app/data` backup
  taken in step 5/9. The changelog must call out any release whose
  downgrade needs a restore.

## Hotfixes

Cut a patch from a `release/X.Y` branch off the last tag, cherry-pick the
fix, bump patch in `Cargo.toml`, tag `vX.Y.(Z+1)`, and follow the same
checklist. Note it in `CHANGELOG.md`.

## First release

`v0.1.0` is the first tag. `Cargo.toml` already says `0.1.0`, and nothing
is tagged yet, so the checklist above (promote the backfilled changelog
section, date it, tag) produces it directly.
