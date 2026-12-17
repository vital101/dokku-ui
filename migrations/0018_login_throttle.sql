-- Shared login throttle buckets. Request-path state must be visible to every
-- web container, so attempts are serialized in the shared SQLite database
-- rather than kept in process memory. Keys are SHA-256 hex digests so arbitrary
-- submitted emails are never stored raw.
CREATE TABLE login_throttle (
  scope             TEXT    NOT NULL, -- 'account' | 'ip'
  key               TEXT    NOT NULL,
  failures          INTEGER NOT NULL,
  window_started_at INTEGER NOT NULL,
  blocked_until     INTEGER NOT NULL,
  PRIMARY KEY (scope, key)
);

CREATE INDEX idx_login_throttle_expiry
  ON login_throttle(blocked_until, window_started_at);
