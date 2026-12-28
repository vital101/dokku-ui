use sqlx::SqlitePool;

use crate::auth::csrf::generate_token;
use crate::domain::terminal::TERMINAL_TICKET_TTL_SECS;

/// A one-shot terminal ticket stored in shared SQLite. Tickets are bound to
/// the authenticated user, app, and `kind:value` target at issue time and are
/// consumed atomically by the WebSocket handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalTicket {
    pub token: String,
    pub user_id: i64,
    pub app: String,
    pub target_kind: String,
    pub target_value: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub struct SqliteTerminalTickets {
    pool: SqlitePool,
    ttl_secs: i64,
}

impl SqliteTerminalTickets {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            ttl_secs: TERMINAL_TICKET_TTL_SECS,
        }
    }

    pub fn with_ttl(pool: SqlitePool, ttl_secs: i64) -> Self {
        Self { pool, ttl_secs }
    }

    pub async fn issue(
        &self,
        user_id: i64,
        app: &str,
        target_kind: &str,
        target_value: &str,
    ) -> Result<TerminalTicket, sqlx::Error> {
        self.issue_at(user_id, app, target_kind, target_value, now_epoch())
            .await
    }

    pub async fn issue_at(
        &self,
        user_id: i64,
        app: &str,
        target_kind: &str,
        target_value: &str,
        now: i64,
    ) -> Result<TerminalTicket, sqlx::Error> {
        // Issuance is the natural place to keep the table bounded.
        sqlx::query("DELETE FROM terminal_tickets WHERE expires_at < ?")
            .bind(now)
            .execute(&self.pool)
            .await?;
        let token = generate_token();
        let expires_at = now.saturating_add(self.ttl_secs);
        sqlx::query(
            "INSERT INTO terminal_tickets \
             (token, user_id, app, target_kind, target_value, created_at, expires_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&token)
        .bind(user_id)
        .bind(app)
        .bind(target_kind)
        .bind(target_value)
        .bind(now)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        Ok(TerminalTicket {
            token,
            user_id,
            app: app.to_owned(),
            target_kind: target_kind.to_owned(),
            target_value: target_value.to_owned(),
            expires_at,
        })
    }

    /// Atomically redeems a ticket. The row is deleted in the same statement
    /// that returns it, so two containers racing on the same token can only
    /// win once. Expired tokens are not returned and are pruned on issuance.
    pub async fn consume(&self, token: &str) -> Result<Option<TerminalTicket>, sqlx::Error> {
        self.consume_at(token, now_epoch()).await
    }

    pub async fn consume_at(
        &self,
        token: &str,
        now: i64,
    ) -> Result<Option<TerminalTicket>, sqlx::Error> {
        let row: Option<(String, i64, String, String, String, i64)> = sqlx::query_as(
            "DELETE FROM terminal_tickets WHERE token = ? AND expires_at >= ? \
             RETURNING token, user_id, app, target_kind, target_value, expires_at",
        )
        .bind(token)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(token, user_id, app, target_kind, target_value, expires_at)| TerminalTicket {
                token,
                user_id,
                app,
                target_kind,
                target_value,
                expires_at,
            },
        ))
    }
}

fn now_epoch() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage;

    async fn repo() -> (SqliteTerminalTickets, tempfile::TempDir) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let url = format!("sqlite://{}/tickets.db", dir.path().display());
        let pool = storage::connect(&url).await.expect("connect");
        (SqliteTerminalTickets::new(pool), dir)
    }

    #[tokio::test]
    async fn issued_ticket_round_trips_and_is_single_use() {
        let (repo, _dir) = repo().await;
        let issued = repo
            .issue(7, "alpha", "container", "b1a216b5b1d4")
            .await
            .expect("issue");
        assert!(crate::domain::is_valid_terminal_ticket(&issued.token));

        let consumed = repo
            .consume(&issued.token)
            .await
            .expect("consume")
            .expect("ticket row");
        assert_eq!(consumed.user_id, 7);
        assert_eq!(consumed.app, "alpha");
        assert_eq!(consumed.target_kind, "container");
        assert_eq!(consumed.target_value, "b1a216b5b1d4");

        assert!(
            repo.consume(&issued.token)
                .await
                .expect("second consume")
                .is_none(),
            "tickets are single use"
        );
    }

    #[tokio::test]
    async fn expired_tickets_are_not_consumed_and_are_pruned() {
        let (repo, _dir) = repo().await;
        let issued = repo
            .issue_at(1, "alpha", "process", "web", 1_000)
            .await
            .expect("issue");
        assert_eq!(issued.expires_at, 1_000 + TERMINAL_TICKET_TTL_SECS);

        assert!(
            repo.consume_at(&issued.token, issued.expires_at + 1)
                .await
                .expect("expired consume")
                .is_none()
        );
        // Prune happens on the next issue.
        let _next = repo
            .issue_at(1, "alpha", "process", "web", issued.expires_at + 2)
            .await
            .expect("next issue");
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM terminal_tickets WHERE token = ?")
                .bind(&issued.token)
                .fetch_one(&repo.pool)
                .await
                .expect("count");
        assert_eq!(remaining, 0);
    }

    #[tokio::test]
    async fn tickets_are_shared_across_containers_and_consumed_once() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let url = format!("sqlite://{}/shared.db", dir.path().display());
        let pool = storage::connect(&url).await.expect("connect");
        let a = SqliteTerminalTickets::new(pool.clone());
        let b = SqliteTerminalTickets::new(pool);

        let issued = a
            .issue(1, "alpha", "process", "web")
            .await
            .expect("issue on A");
        // B (another web container) can redeem A's ticket.
        let consumed = b
            .consume(&issued.token)
            .await
            .expect("consume on B")
            .expect("row");
        assert_eq!(consumed.app, "alpha");
        assert!(
            a.consume(&issued.token)
                .await
                .expect("replay on A")
                .is_none()
        );
    }
}
