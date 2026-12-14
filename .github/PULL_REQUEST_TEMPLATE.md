## Summary

<!-- What changed and why. Link the issue/PRD if there is one. -->

## Type of change

- [ ] Bug fix
- [ ] New feature
- [ ] Refactor / chore
- [ ] Docs only

## Checklist

- [ ] `make test` passes
- [ ] `make lint` clean (`cargo fmt --check` + clippy `-D warnings`)
- [ ] `make coverage-gate` ≥ 90% lines
- [ ] `CHANGELOG.md` `[Unreleased]` section updated
- [ ] Docs updated (`README.md` / `docs/`) if behavior or config changed

## Dokku compatibility

- [ ] No Dokku command output formats changed, **or** fixtures in
      `tests/fixtures/` recaptured/source-verified and
      `tests/fixtures/README.md` updated
- [ ] New `DokkuCommand` variants declare their `requirement()` gate
- [ ] Dokku 0.38.4 impact considered; datastore 1.x **and** 2.x
      (`dokku-datastore`) generations considered where relevant
- [ ] New argv payloads are single-line and single-quote-free

## Data / migrations

- [ ] No schema changes, **or** a new migration was added and existing
      databases upgrade cleanly (and `tests/horizontal.rs` still passes)
- [ ] Downgrade story noted (migrations are forward-only; `/app/data` backup)

## Security

- [ ] Every new POST takes `CsrfForm<T>`; no inline JS/CSS added
- [ ] Secrets (DSNs, config values, webhook secrets, keys) are redacted from
      persisted run lines and never captured in fixtures/screenshots
- [ ] No personal emails, hostnames, or credentials in code, docs, or images
