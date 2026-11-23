-- Known deploy sources per app, backing the Deploy tab's "deploy from *"
-- cards. Rows are written at enqueue time (last_ok = 0) and the job executor
-- flips last_ok to 1 when the run succeeds, so the UI can pre-fill and roll
-- back to values that are known not to break the deployment. `value` may
-- carry URL credentials (a git remote's userinfo); it is stored server-side
-- only and never rendered raw — the forms submit a `stored:` sentinel instead.
CREATE TABLE app_deploy_sources (
  app     TEXT    NOT NULL,
  kind    TEXT    NOT NULL, -- 'repo' | 'image' | 'archive'
  value   TEXT    NOT NULL,
  last_ok INTEGER NOT NULL DEFAULT 0,
  used_at INTEGER NOT NULL,
  PRIMARY KEY (app, kind, value)
);

CREATE INDEX ix_deploy_sources_app_kind ON app_deploy_sources(app, kind, used_at DESC);

-- Last post-deploy health verdict per app: the executor polls `ps:report`
-- after a successful git:sync / git:from-image / git:from-archive and records
-- whether the app came up running. The Deploy tab shows a banner + rollback
-- button when the last check was unhealthy.
CREATE TABLE app_deploy_health (
  app        TEXT PRIMARY KEY,
  healthy    INTEGER NOT NULL,
  checked_at INTEGER NOT NULL
);
