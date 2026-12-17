use sqlx::SqlitePool;

use crate::domain::login_throttle::{
    ThrottleBucket, ThrottleScope, release_attempt, remaining_lock_secs, reserve_attempt,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReserveOutcome {
    Allowed,
    Locked { retry_after_secs: i64 },
}

/// Shared login throttle buckets. Every web container reads and writes the
/// same table, so the attempt limits cannot be multiplied by scaling out.
#[derive(Debug, Clone)]
pub struct SqliteLoginThrottle {
    pool: SqlitePool,
}

impl SqliteLoginThrottle {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Atomically checks both buckets and reserves one attempt in each. A
    /// reserved attempt is counted as a failure unless [`Self::record_success`]
    /// releases it (IP bucket) or clears it (account bucket).
    pub async fn reserve(
        &self,
        account_key: &str,
        ip_key: Option<&str>,
        now: i64,
    ) -> Result<ReserveOutcome, sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
        let result = async {
            let prune_window = ThrottleScope::Account
                .policy()
                .window_secs
                .max(ThrottleScope::Ip.policy().window_secs);
            sqlx::query(
                "DELETE FROM login_throttle \
                 WHERE blocked_until <= ? AND window_started_at <= ?",
            )
            .bind(now)
            .bind(now.saturating_sub(prune_window))
            .execute(&mut *conn)
            .await?;

            let account =
                load_bucket(&mut *conn, ThrottleScope::Account.as_str(), account_key).await?;
            let ip = match ip_key {
                Some(key) => load_bucket(&mut *conn, ThrottleScope::Ip.as_str(), key).await?,
                None => None,
            };

            let wait = remaining_lock_secs(account.as_ref(), now)
                .max(remaining_lock_secs(ip.as_ref(), now));
            if wait > 0 {
                return Ok(ReserveOutcome::Locked {
                    retry_after_secs: wait,
                });
            }

            let account_next = reserve_attempt(ThrottleScope::Account.policy(), account, now);
            save_bucket(
                &mut *conn,
                ThrottleScope::Account.as_str(),
                account_key,
                &account_next,
            )
            .await?;

            if let Some(key) = ip_key {
                let ip_next = reserve_attempt(ThrottleScope::Ip.policy(), ip, now);
                save_bucket(&mut *conn, ThrottleScope::Ip.as_str(), key, &ip_next).await?;
            }
            Ok(ReserveOutcome::Allowed)
        }
        .await;
        match result {
            Ok(value) => {
                if let Err(err) = sqlx::query("COMMIT").execute(&mut *conn).await {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                    return Err(err);
                }
                Ok(value)
            }
            Err(err) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                Err(err)
            }
        }
    }

    /// Clears the account bucket after a successful login and releases the
    /// IP reservation made for that attempt (without erasing prior IP
    /// failures, so a valid account cannot reset an IP-wide attack bucket).
    pub async fn record_success(
        &self,
        account_key: &str,
        ip_key: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
        let result = async {
            sqlx::query("DELETE FROM login_throttle WHERE scope = ? AND key = ?")
                .bind(ThrottleScope::Account.as_str())
                .bind(account_key)
                .execute(&mut *conn)
                .await?;
            if let Some(key) = ip_key {
                let current = load_bucket(&mut *conn, ThrottleScope::Ip.as_str(), key).await?;
                match current.and_then(release_attempt) {
                    Some(released) => {
                        save_bucket(&mut *conn, ThrottleScope::Ip.as_str(), key, &released).await?;
                    }
                    None => {
                        sqlx::query("DELETE FROM login_throttle WHERE scope = ? AND key = ?")
                            .bind(ThrottleScope::Ip.as_str())
                            .bind(key)
                            .execute(&mut *conn)
                            .await?;
                    }
                }
            }
            Ok(())
        }
        .await;
        match result {
            Ok(value) => {
                if let Err(err) = sqlx::query("COMMIT").execute(&mut *conn).await {
                    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                    return Err(err);
                }
                Ok(value)
            }
            Err(err) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                Err(err)
            }
        }
    }
}

async fn load_bucket<'e, E>(
    executor: E,
    scope: &str,
    key: &str,
) -> Result<Option<ThrottleBucket>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let row: Option<(i64, i64, i64)> = sqlx::query_as(
        "SELECT failures, window_started_at, blocked_until FROM login_throttle \
         WHERE scope = ? AND key = ?",
    )
    .bind(scope)
    .bind(key)
    .fetch_optional(executor)
    .await?;
    Ok(row.map(
        |(failures, window_started_at, blocked_until)| ThrottleBucket {
            failures: u32::try_from(failures).unwrap_or(u32::MAX),
            window_started_at,
            blocked_until,
        },
    ))
}

async fn save_bucket<'e, E>(
    executor: E,
    scope: &str,
    key: &str,
    bucket: &ThrottleBucket,
) -> Result<(), sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query(
        "INSERT INTO login_throttle \
         (scope, key, failures, window_started_at, blocked_until) \
         VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT(scope, key) DO UPDATE SET \
           failures = excluded.failures, \
           window_started_at = excluded.window_started_at, \
           blocked_until = excluded.blocked_until",
    )
    .bind(scope)
    .bind(key)
    .bind(i64::from(bucket.failures))
    .bind(bucket.window_started_at)
    .bind(bucket.blocked_until)
    .execute(executor)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::storage;

    async fn repo() -> (SqliteLoginThrottle, SqlitePool, TempDir) {
        let dir = TempDir::new().expect("temp dir");
        let url = format!("sqlite://{}/throttle.db", dir.path().display());
        let pool = storage::connect(&url).await.expect("connect");
        (SqliteLoginThrottle::new(pool.clone()), pool, dir)
    }

    #[tokio::test]
    async fn account_locks_after_five_failures() {
        let (repo, _pool, _dir) = repo().await;
        let now = 1_000_000;
        for _ in 0..5 {
            assert_eq!(
                repo.reserve("acct", Some("ip-a"), now)
                    .await
                    .expect("reserve"),
                ReserveOutcome::Allowed
            );
        }
        assert_eq!(
            repo.reserve("acct", Some("ip-b"), now)
                .await
                .expect("reserve"),
            ReserveOutcome::Locked {
                retry_after_secs: 30
            }
        );
    }

    #[tokio::test]
    async fn ip_locks_after_ten_failures_even_across_accounts() {
        let (repo, _pool, _dir) = repo().await;
        let now = 1_000_000;
        for attempt in 0..10 {
            let account = format!("acct-{attempt}");
            assert_eq!(
                repo.reserve(&account, Some("ip-a"), now)
                    .await
                    .expect("reserve"),
                ReserveOutcome::Allowed
            );
        }
        assert_eq!(
            repo.reserve("fresh-account", Some("ip-a"), now)
                .await
                .expect("reserve"),
            ReserveOutcome::Locked {
                retry_after_secs: 30
            }
        );
        assert_eq!(
            repo.reserve("fresh-account", Some("ip-b"), now)
                .await
                .expect("reserve"),
            ReserveOutcome::Allowed
        );
    }

    #[tokio::test]
    async fn success_clears_account_and_releases_ip_reservation() {
        let (repo, _pool, _dir) = repo().await;
        let now = 1_000_000;
        for _ in 0..4 {
            assert_eq!(
                repo.reserve("acct", Some("ip-a"), now)
                    .await
                    .expect("reserve"),
                ReserveOutcome::Allowed
            );
        }
        // Fifth attempt is allowed, but the reservation sets the provisional
        // lock; a successful login must clear it again.
        assert_eq!(
            repo.reserve("acct", Some("ip-a"), now)
                .await
                .expect("reserve"),
            ReserveOutcome::Allowed
        );
        repo.record_success("acct", Some("ip-a"))
            .await
            .expect("success");
        assert_eq!(
            repo.reserve("acct", Some("ip-a"), now)
                .await
                .expect("reserve after success"),
            ReserveOutcome::Allowed,
            "success resets the account bucket and releases the IP lock"
        );
    }

    #[tokio::test]
    async fn after_lock_expiry_the_next_failure_escalates_the_backoff() {
        let (repo, _pool, _dir) = repo().await;
        let now = 1_000_000;
        for _ in 0..5 {
            repo.reserve("acct", Some("ip-a"), now)
                .await
                .expect("reserve");
        }
        // Lock is 30s; after it expires one attempt is allowed and a failure
        // escalates to 60s.
        assert_eq!(
            repo.reserve("acct", Some("ip-b"), now + 30)
                .await
                .expect("reserve"),
            ReserveOutcome::Allowed
        );
        assert_eq!(
            repo.reserve("acct", Some("ip-c"), now + 30)
                .await
                .expect("reserve"),
            ReserveOutcome::Locked {
                retry_after_secs: 60
            }
        );
    }

    #[tokio::test]
    async fn expired_buckets_are_pruned_and_reset_to_an_empty_window() {
        let (repo, pool, _dir) = repo().await;
        let now = 1_000_000;
        repo.reserve("old", Some("old-ip"), now)
            .await
            .expect("reserve");
        repo.reserve("fresh", Some("fresh-ip"), now + 901)
            .await
            .expect("reserve");
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM login_throttle WHERE key = 'old'")
                .fetch_one(&pool)
                .await
                .expect("count");
        assert_eq!(count, 0, "old bucket pruned");
    }
}
