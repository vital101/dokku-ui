-- Latest upstream plugin versions, backing the Plugins page's Latest column.
-- Rows are keyed by lowercase GitHub `owner/repo`; a NULL version is a
-- definitive "no upstream release/tag found" answer, negative-cached for the
-- TTL so guessed repos (the dokku-org naming convention) are not re-probed on
-- every page load. `failed_at` records transient refresh failures (0 after a
-- success) without discarding the last good version.
CREATE TABLE plugin_version_cache (
  repo          TEXT PRIMARY KEY,
  version       TEXT,
  changelog_url TEXT,
  fetched_at    INTEGER NOT NULL,
  failed_at     INTEGER NOT NULL DEFAULT 0
);

-- The GitHub repo each UI-installed plugin came from, recorded on successful
-- installs so the Plugins page can resolve its latest version. Only the
-- sanitised `owner/repo` key is stored — URL credentials never persist here.
-- Terminal installs (and plugins predating this table) resolve through the
-- catalog or the dokku-org naming convention instead. Uninstall is
-- terminal-only, so a stale row after a terminal uninstall is harmless: it is
-- overwritten by the next UI install of that name.
CREATE TABLE plugin_sources (
  name       TEXT PRIMARY KEY,
  repo       TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
