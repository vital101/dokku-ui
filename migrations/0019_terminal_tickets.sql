-- Single-use browser-terminal tickets. The modal's CSRF-protected POST mints
-- a short-lived ticket here, and the WebSocket handshake redeems it exactly
-- once. Shared SQLite so any web container can redeem a ticket minted by
-- another during a rolling deployment / multi-container setup.
CREATE TABLE terminal_tickets (
  token        TEXT PRIMARY KEY,
  user_id      INTEGER NOT NULL,
  app          TEXT NOT NULL,
  target_kind  TEXT NOT NULL, -- 'process' | 'container'
  target_value TEXT NOT NULL,
  created_at   INTEGER NOT NULL,
  expires_at   INTEGER NOT NULL
);

CREATE INDEX idx_terminal_tickets_expiry ON terminal_tickets(expires_at);
