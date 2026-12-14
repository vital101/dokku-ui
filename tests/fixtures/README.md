# Dokku output fixtures

Golden outputs from the commands `dokku-ui` executes over SSH, used by the
domain parsers' unit tests and the `MockClient` integration suite.

## Source

- **Host:** dokku.re-cycledair.com
- **Dokku version:** 0.38.4
- **Captured:** 2026-10-03, with deploy/TLS/logs-failed captures added 2026-10-06
- **Validation:** `tests/dokku_smoke.rs` (`-- --ignored`) runs `apps:list`
  through the real russh client against the live host and parses it with
  `parse_apps_list`. `tests/russh_integration.rs` runs the client against an
  in-process fake SSH server.

> **Installed plugin/dokku versions matter.** The App Detail fixtures were
> captured from the host above (dokku 0.38.4, redis 1.42.1, postgres 1.36.4).
> dokku 0.38.4 does **not** support `--format json` on `ps:scale`, so that
> report is parsed from its **plain-text** output. The service `<plugin>:info`
> commands depend on the plugin generation: the 1.x bash generation (redis
> 1.42.1, postgres 1.36.4) only prints a text table, while the 2.x
> `dokku-datastore` generation (redis/postgres/mysql/mongo 2.7.0) answers
> `--format json`. The UI derives the generation from the `plugin:list`
> version column (`2.0.0`+) and picks the argv + parser together; a missing or
> unparseable version fails safe to the 1.x shapes. Commands and argv live in
> `src/domain/command.rs`, in lockstep with the parsers.
>
> **The 1.x `--restart-apps` flag is broken on dokku 0.38.x**: its
> `subcommands/upgrade` calls the `ps_stop` bash helper, which the Go `ps`
> core plugin no longer defines, so the upgrade aborts with
> `ps_stop: command not found` whenever a linked app exists. The upgrade card
> only offers the flag on the 2.x generation, where it is a bare boolean.
>
> Service fixture DSNs contain credentials on the live host and are **redacted
> to `XXXXXX`** here. The parser now reads the `Dsn` line into `ServiceInfo`
> (policy reversed in the P4 increment — see `GAPS.md` locked decision 4), but
> the UI masks it by default (`scheme://••••••••@host/…`) and only the
> re-authenticated reveal endpoint emits it, with `Cache-Control: no-store`
> and an audit entry. A test asserts the masked form renders and the stored
> password never does. The 2.x `<plugin>:info --custom-env` value is treated
> the same way: parsed server-side for the `service_image_config` backfill and
> reveal flow, never serialized or logged.
>
> **Synthetic fixtures:** the service-list, service-log and
> `storage_report_empty.txt` fixtures (`*_list.txt`, `redis_logs.txt`,
> `storage_report_empty.txt`) are **not live captures yet** — no host access was
> available when the service/volume pages landed. Their formats were verified
> against the installed plugin sources (dokku-service
> `service_list`/`service_logs` in dokku-redis 1.42.1; `plugins/storage/report.go`
> + `subcommands.go` at dokku tag `v0.38.4`) and should be replaced by real
> captures on the next host session. The stats/entries fixtures below are real
> captures from 2026-10-04.
>
> **Ports/proxy/scheduler/http-auth/ssh-keys fixtures:** `ports_report.txt`,
> `proxy_report.txt`, `scheduler_report.txt`, `http_auth_report.txt`, and
> `ssh_keys_list.txt` are synthetic, source-verified against
> dokku tag `v0.38.4` (`plugins/ports/report.go`, `plugins/proxy/report.go`,
> `plugins/scheduler/report.go`, and `plugins/common/common.go::ReportSingleApp`
> for the header/padding conventions; `plugins/ssh-keys/subcommands/list` with
> the `sshcommand list` text format at `dokku/sshcommand`). The http-auth
> report format comes from `dokku/dokku-http-auth` (`command-functions`,
> `cmd-http-auth-report-single`). Replace with live captures on the next host
> session.
>
> **Ports/proxy fixtures:** `ports_report.txt` and `proxy_report.txt` are
> synthetic, source-verified against dokku tag `v0.38.4`
> (`plugins/ports/report.go` + `plugins/proxy/report.go` through
> `plugins/common/common.go::ReportSingleApp`, which fixes the
> `=====> <app> <type> information` header and the `Key:` right-padded value
> format). Replace with live captures on the next host session.
>
> **Added service plugins (mariadb, memcached, rabbitmq, clickhouse):** no new
> fixtures — the list/info/log commands share the generic plain-text shapes
> above. Plugin `display_name`/`data_dir` mappings were source-verified against
> the plugins' official images (`/var/lib/mysql`, container root for
> memcached's volume-less layout, `/var/lib/rabbitmq`, `/var/lib/clickhouse`).
> The sidebar only shows plugins the `plugin:list` capability probe reports as
> installed.

## Formats

| Fixture | Command | Notes |
|---|---|---|
| `apps_list.txt` | `dokku apps:list` | Plain text: `=====> My Apps` header, one app per line. **`apps:list` has no `--format` flag** (exit 2 on 0.38.4); the parser strips ANSI, trims, and skips blank/header lines. |
| `apps_report.json` | `dokku apps:report <app> --format json` | Flat map with **hyphenated keys** (`app-created-at`, `app-locked`). `created_at` is a unix-epoch string, formatted to UTC at parse time. Spaced keys from older dokku are accepted as a fallback. |
| `ps_report.json` | `dokku ps:report <app> --format json` | Captured from a running app. `status-<type>.<n>` keys (e.g. `status-web.1`) hold `<state> (CID: ...)`. |
| `ps_report_all.txt` | `dokku ps:report <app1> <app2> ...` | **Dashboard uses this** (JSON mode ignores extra apps). One command reports every app: `=====> <app> ps information` sections with indented `Key: value` lines; `Status web 1` maps to process `web.1`. |
| `ps_report_not_deployed.json` | `dokku ps:report <app> --format json` | Captured from a created-but-never-deployed app: `deployed=false`, `processes=0`, no `status-*` keys. |
| `ps_report_missing.json` | synthetic | Covers the `missing` process state for a removed container. |
| `builds_report.json` | `dokku builds:report <app> --format json` | Latest build record for a succeeded build (`build-status: succeeded`, exit 0). Drives the "Image status" detail. |
| `builds_report_failed.json` | synthetic | A `build-status: failed` record with exit code 1, for the error branch. |
| `builds_report_empty.json` | `dokku builds:report <app> --format json` | Captured from a created-but-never-built app (`starwars`): every `build-*` value is an empty string. |
| `domains_report.json` | `dokku domains:report <app> --format json` | App with a custom vhost (`app-vhosts: dokku.re-cycledair.com`). Drives the "DNS record" detail. |
| `domains_report_default.json` | `dokku domains:report <app> --format json` | App relying on the auto-assigned `<app>.<global-vhost>` (`starwars.re-cycledair.com`). |
| `plugin_list.txt` | `dokku plugin:list` | Full plugin listing; the parser keeps enabled plugins whose description ends in `service plugin` (mongo, mysql, postgres, redis here). The Plugins page parses every row (`name version enabled|disabled description`); core plugins are recognised by the `dokku core … plugin` description prefix. |
| `plugin_help.txt` | `dokku plugin:help` | Synthetic, **source-verified** against dokku v0.38.4 `plugins/plugin/help-functions`: locks the `plugin:install [--core\|git-url] [--committish …] [--name …] [--skip-install-trigger]` and `plugin:update [name [branch\|commit\|tag]]` shapes the UI builds. |
| `app_links.txt` | `dokku postgres:app-links <app>` | Names of services linked to the app (`roboswarm-db`). Drives the "Link exists" detail. |
| `config_show.txt` | `dokku config:show <app>` | `=====> <app> env vars` header + `KEY:  value` lines. Values are fetched **unmasked**; the UI masks client-side with a fixed-length glyph string (deviation from plan.md §8's `--masked`, same visible result). |
| `config_show_empty.txt` | `dokku config:show <app>` | No env vars set. |
| `logs.txt` | `dokku logs <app> --num 200` | Docker log lines **with ANSI color codes**; the parser strips them. |
| `ps_scale.txt` | `dokku ps:scale <app>` | Plain text: `-----> Scaling for <app>`, `proctype: qty` / `--------: ---` header, then `<type>: <qty>` rows (real capture: release 0, web 1, worker 2). **No `--format json` on 0.38.4.** |
| `ps_inspect.json` | `dokku ps:inspect <app>` | Sanitized `docker inspect` array. Real-host keys confirmed: `Id`, `Name`, `Config.Image`, `State.{Status,StartedAt,RestartCount,OOMKilled,ExitCode}`. Fixture body is representative (trimmed). |
| `resource_report.txt` | `dokku resource:report <app>` | Indented `web limit memory: 1024` / `web reservation cpu:` lines (synthetic populated case). Parser keeps cpu/memory/memory-swap limits + cpu/memory reservations; ignores network/GPU. |
| `resource_report_empty.txt` | `dokku resource:report <app>` | Real capture for an app with no limits: the header line only. |
| `redis_info.txt` | `dokku redis:info <service>` | 1.x generation plain-text report (real capture, DSN redacted): `Status`, `Version` (`redis:7.2.4`), `Exposed ports` (`-` when unset), `Internal ip` (often empty), `Id`, `Links` (apps). The 1.x plugin has **no `--format json`**. |
| `redis_info_2x.json` | `dokku redis:info <service> --format json` | **Synthetic, source-verified** against dokku/dokku-datastore (`commands/info.go` + `internal/info.go` `InfoKeys`): one JSON object keyed by the info flag names (`status`, `version`, `dsn`, `config-options`, `custom-env`, `image`/`image-version`, `links`, …). Covers the rich-value branches. The parser also accepts `--`-prefixed keys, JSON-lines, and an array, so a helper format tweak degrades instead of blanking the page. |
| `redis_info_2x_candid.json` | `dokku redis:info candid --format json` | **Real capture (2026-11-30, dokku 0.38.34, dokku-redis 2.7.0; DSN redacted to `XXXXXX`)**. Locks the actual key set and values: `version` is the running container (`redis:7.2.4`) while `image-version` is the recorded target (`8.12.0`, committed by the failed 1.x upgrade before it aborted); `exposed-ports` prints `-`; `custom-env`/`config-options` print empty. |
| `postgres_info.txt` | `dokku postgres:info <service>` | Same format (real capture, DSN redacted); shows `Exposed ports: 5432->15432`. |
| `redis_list.txt` | `dokku redis:list` | Synthetic (source-verified): `=====> Redis services` banner + one bare service name per line. Both generations print **no status/version columns** — the 2.x `dokku-datastore` table helper prints the header and each row (a bare name) verbatim. `parse_service_list` skips banners and `!` warnings and validates the name charset. |
| `postgres_list.txt`, `mysql_list.txt`, `mongo_list.txt` | `dokku <plugin>:list` | Same shape for the other service plugins (synthetic). |
| `service_list_empty.txt` | `dokku redis:list` | Synthetic empty listing: ` !     There are no Redis services` warning line only. |
| `redis_logs.txt` | `dokku redis:logs candid '' 200` (1.x) | Synthetic log tail. The 1.x plugin takes the follow flag as `$2` and the line count as `$3`, so the argv carries an explicit empty string that `russh_client::shell_command` quotes to preserve it. The 2.x argv is `redis:logs <svc> --tail=<n>` when following (only the `=` form takes a value; the flag's presence requests the follow) and the bare command for a snapshot, which is the binary's 100-line default. |
| `storage_report.txt` | `dokku storage:report` (no app) | Real capture (2026-10-04, 14 apps): one `=====> <app> storage information` section per app with `Storage build/deploy/run mounts: -v host:container[:opts]` lines. Only these three keys exist on 0.38.4 (the dotted `attachment.N.*` keys are newer). `parse_storage_report` merges phases per mount. |
| `storage_report_empty.txt` | `dokku storage:report` | Synthetic: an app with the three mount lines all empty. |
| `redis_stats.txt` | `dokku redis:enter candid sh -c '<stats script>'` | Real capture (2026-10-04). The plugin prints a `-----> Filesystem changes may not persist…` banner first; then the fixed script's `key=value` lines: host `/proc/meminfo`, cgroup v2 `memory.current`/`memory.max` (`max` = unlimited), `memory.stat` inactive_file, `cpu.stat` sampled twice over ~1s, `nproc`, `du`/`df` of the data dir. |
| `volume_usage.txt` | `dokku storage:exec legacy-90db719326 -- sh -c '<usage script>'` | Real capture (stdout only; docker pull progress goes to stderr): `du`/`df` of the entry mounted at `/data` in the throwaway `alpine:3` container. |
| `list_entries.json` | `dokku storage:list-entries --format json` | Real capture (2026-10-04): `name`/`scheduler`/`host_path`/`schema_version`. Maps a mount's host path onto its `legacy-<hash>` entry name, which `storage:exec` needs. |
| `dokku_version.txt` | `dokku version` | `dokku version 0.38.4`. **Not `--version`** — the flag does not survive the SSH wrapper (the host rejects a coreutils banner as the command name). |
| `logs_help.txt` | `dokku logs:help` | Real capture (2026-10-05). `<cmd>:help` is dokku's help convention over SSH; `<cmd> --help` is parsed as an app name by the logs plugin. The `logs` line names `-t|--tail`, which is how live-tail support is probed. |
| `nginx_help.txt` | `dokku nginx:help` | Real capture (2026-10-05). The `nginx` plugin's help lists `nginx:access-logs <app> [-t]` and `nginx:error-logs <app> [-t]` — the capability probe scopes the `-t` match to each command's line. |
| `apps_report_locked.json` | `dokku apps:report <app> --format json` | Real capture (2026-10-05) of a locked app (`app-locked: "true"`). |
| `cron_list_empty.json` | `dokku cron:list <app> --format json` | Real capture (2026-10-05): `[]` for an app with no cron tasks. Populated entries (id/schedule/concurrency/maintenance/command) are parsed tolerantly. |
| `buildpacks_list_empty.txt` | `dokku buildpacks:list <app>` | Real capture (2026-10-05): the `-----> <app> buildpack urls` header with no URLs. |
| `builder_report.txt` | `dokku builder:report <app>` | Real capture (2026-10-05): `Builder selected:`, `Builder computed selected:`, etc. `builder:set <app> selected <builder>` sets; no value clears. |
| `git_report.txt` | `dokku git:report dokku-ui` | Real capture (2026-10-06). Header `=====> <app> git information` + space-padded `Git <key>: value` lines. `Git sha` is `git rev-parse HEAD` on the app's bare repo — it literally prints `HEAD` on unborn refs, so the parser only accepts commit-hash-shaped values. `Git last updated at` is the deploy-branch ref mtime (unix seconds) and is empty when the branch ref does not exist yet. |
| `ports_report.txt` | `dokku ports:report alpha` | Synthetic (source-verified v0.38.4): `=====> alpha ports information` + `Ports map:` / `Ports map detected:` lines. Drives the Ports tab. |
| `proxy_report.txt` | `dokku proxy:report alpha` | Synthetic (source-verified v0.38.4): `Proxy enabled`, `Proxy computed type`, `Proxy global type`, `Proxy type`. Informational card on the Ports tab. |
| `scheduler_report.txt` | `dokku scheduler:report alpha` | Synthetic (source-verified v0.38.4): `Scheduler selected` / `computed selected` / `global selected`. Scheduler card on the Build tab. |
| `http_auth_report.txt` | `dokku http-auth:report alpha` | Synthetic (source-verified `dokku-http-auth` master): enabled, allowed IPs, scoped domains, users. Drives the allowed-IP bypass list. |
| `ssh_keys_list.txt` | `dokku ssh-keys:list` | Synthetic (source-verified sshcommand text format): `SHA256:… NAME="…" SSHCOMMAND_ALLOWED_KEYS="no-agent-forwarding,…"` lines — the final field is the authorized_keys options list, not the key type. Drives the admin SSH-keys screen. |
| `github_release.json` | `GET https://api.github.com/repos/dokku/dokku-redis/releases/latest` | Trimmed real capture (2026-12-14): only `tag_name`/`html_url` are parsed — they feed the Plugins page Latest column (version + changelog link). Core `dokku/dokku` releases use a `v`-prefixed tag (`v0.38.34`); plugin repos use bare tags (`2.7.0`). |
| `github_tags.json` | `GET https://api.github.com/repos/{owner}/{repo}/tags` | Trimmed capture shape: the fallback when a repo has published no release — the parser keeps the highest dotted-numeric tag and ignores names like `nightly-2026-01`. |
| `dockerhub_redis_tags.json` | `https://hub.docker.com/v2/repositories/library/redis/tags` | Trimmed real capture (2026-10-10): the `results[].name` field feeds the service upgrade selector; the full response is large, so only a representative slice is kept. |
| `dockerhub_postgres_tags.json` | `https://hub.docker.com/v2/repositories/library/postgres/tags` | Trimmed capture of the two-component tag scheme (`16.2`, `17.11`, bare major `16`, `latest`): the upgrade selector must accept postgres tags while still excluding moving aliases. |
| `git_report_not_deployed.txt` | `dokku git:report starwars` | Real capture: no explicit deploy branch (computed falls back to the `--global` value, `master`), real sha. |
| `git_report_fresh.txt` | `dokku git:report scratch-m20` | Real capture of a just-created app (scratch app, destroyed after): empty deploy branch and last-updated, `Git sha: HEAD`. |
| `git_report_synced.txt` | `dokku git:report scratch-m20` (after `git:sync`) | Real capture: `git:sync` auto-set `deploy-branch` to the detected branch, real sha, last-updated set. |
| `git_public_key_missing.txt` | `dokku git:public-key` | Real capture (2026-10-06): the host has no deploy key, so the plugin prints a three-line warning on stdout and exits 1. The key-present form (`ssh-ed25519 AAAA...`) cannot be captured without generating a key and is fixture-free; the parser is unit-tested for both shapes. |
| `git_sync.txt` | `dokku git:sync scratch-m20 https://github.com/octocat/Hello-World.git` | Real capture (2026-10-06): clone banner plus `Detected branch, setting deploy-branch to master`. No flags means no build/deploy. Flags are `--build` / `--build-if-changes` / `--skip-deploy-branch`, and they precede the app. |
| `letsencrypt_list.txt` | `dokku letsencrypt:list` | Real capture (2026-10-06): `-----> App name ...` banner + fixed-width rows (app, absolute expiry `YYYY-MM-DD HH:MM:SS` UTC, time before expiry, time before renewal). The countdown columns drift; parsers should key on app + absolute expiry. |
| `letsencrypt_active_true.txt`, `letsencrypt_active_false.txt` | `dokku letsencrypt:active <app>` | Real captures: the literal string `true`/`false`, exit 0 either way. |
| `letsencrypt_help.txt` | `dokku letsencrypt:help` | Real capture. Confirms `cron-job [--add --remove]` (no status query on 0.20.4 — no-args prints `Specify --add or --remove to modify the cron-job`), plus `auto-renew`, `cleanup`, `disable`, `enable`, `revoke`, `set`. |
| `certs_report.txt` | `dokku certs:report` (no app) | Real capture (2026-10-06): one `=====> <app> ssl information` section per app; keys `Ssl dir/enabled/hostnames/expires at/issuer/starts at/subject/verified` (no `--format json` on 0.38.4). |
| `certs_report_app.txt` | `dokku certs:report dokku-ui` | Real capture: single-app form of the same section shape. |
| `certs_report_disabled.txt` | `dokku certs:report scratch-m20` | Real capture of an app without TLS: `Ssl enabled: false`, every other value empty. |
| `logs_failed.txt` | `dokku logs:failed dokku-ui` | Real capture (2026-10-06): the `=====> <app> failed deploy logs` header only. No app on the host currently has failed deploy logs, and 0.38.4 prints **no** `!` warning for the empty case (unlike older docs); parser drops the header, keeps the rest. |
| `logs_failed_populated.txt` | synthetic | Source-verified against dokku v0.38.4 `plugins/logs/logs.go` (`GetFailedLogs`: header + streamed `scheduler-logs-failed` output). Covers the populated branch, including `remote: !` error lines the parser must keep. |

## Maintenance

When dokku output drifts (after a host upgrade), re-capture with the exact
argv built by `src/domain/command.rs` and refresh the fixtures; the parsers
are tolerant (unknown keys ignored, empty/`-` values treated as unset) so minor
additions should not break anything. If a plugin upgrade adds `--format json`,
prefer switching the command + parser together and re-capturing — the 2.x
datastore generation's `info --format json` is already wired that way through
the generation switch.

When a datastore plugin moves from the 1.x bash line to 2.x
`dokku-datastore`, `plugin:update` changes that family's argv shapes
immediately: the `plugin:list` probe reports the new version on its next
refresh (the generation is derived from it), so the UI follows within one
capability-refresh interval. The smoke tests (`-- --ignored`) and a manual
walk of list/info/logs/stats/upgrade are the rollout gate.
