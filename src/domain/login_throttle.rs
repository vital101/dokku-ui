use std::net::IpAddr;

use super::password_reset::hash_token;

/// A login throttle policy: after `free_attempts` failures inside
/// `window_secs`, the next attempt is locked out for `base_lock_secs`, doubling
/// with each further failure up to `max_lock_secs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottlePolicy {
    pub window_secs: i64,
    pub free_attempts: u32,
    pub base_lock_secs: i64,
    pub max_lock_secs: i64,
}

pub const ACCOUNT_POLICY: ThrottlePolicy = ThrottlePolicy {
    window_secs: 900,
    free_attempts: 5,
    base_lock_secs: 30,
    max_lock_secs: 900,
};

pub const IP_POLICY: ThrottlePolicy = ThrottlePolicy {
    window_secs: 900,
    free_attempts: 10,
    base_lock_secs: 30,
    max_lock_secs: 900,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrottleScope {
    Account,
    Ip,
}

impl ThrottleScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Ip => "ip",
        }
    }

    pub fn policy(self) -> &'static ThrottlePolicy {
        match self {
            Self::Account => &ACCOUNT_POLICY,
            Self::Ip => &IP_POLICY,
        }
    }
}

/// The persisted state of one throttle bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottleBucket {
    pub failures: u32,
    pub window_started_at: i64,
    pub blocked_until: i64,
}

/// Number of seconds to wait before the next attempt, zero when allowed.
pub fn remaining_lock_secs(bucket: Option<&ThrottleBucket>, now: i64) -> i64 {
    bucket
        .map(|bucket| (bucket.blocked_until - now).max(0))
        .unwrap_or(0)
}

/// Delay applied once a failure count reaches the free allowance.
pub fn lock_delay_secs(policy: &ThrottlePolicy, failures: u32) -> i64 {
    if failures < policy.free_attempts {
        return 0;
    }
    let exponent = (failures - policy.free_attempts).min(30);
    let factor = 1_i64 << exponent;
    policy
        .base_lock_secs
        .saturating_mul(factor)
        .min(policy.max_lock_secs)
}

/// Reserves one attempt in the bucket before password verification. The
/// reservation increments the failure count and, once the threshold is
/// reached, sets a provisional lock so parallel requests cannot slip through
/// while this attempt is in flight. A successful login releases/replaces it.
pub fn reserve_attempt(
    policy: &ThrottlePolicy,
    current: Option<ThrottleBucket>,
    now: i64,
) -> ThrottleBucket {
    let base = match current {
        Some(bucket) if now < bucket.window_started_at.saturating_add(policy.window_secs) => bucket,
        _ => ThrottleBucket {
            failures: 0,
            window_started_at: now,
            blocked_until: 0,
        },
    };
    let failures = base.failures.saturating_add(1);
    let delay = lock_delay_secs(policy, failures);
    ThrottleBucket {
        failures,
        window_started_at: base.window_started_at,
        blocked_until: if delay > 0 {
            now.saturating_add(delay)
        } else {
            0
        },
    }
}

/// Releases a reserved attempt after a successful password verification,
/// clearing the provisional lock. Returns `None` when no failures remain.
pub fn release_attempt(mut reserved: ThrottleBucket) -> Option<ThrottleBucket> {
    reserved.failures = reserved.failures.saturating_sub(1);
    reserved.blocked_until = 0;
    (reserved.failures > 0).then_some(reserved)
}

/// Whether a bucket is fully expired and safe to prune.
pub fn bucket_expired(policy: &ThrottlePolicy, bucket: &ThrottleBucket, now: i64) -> bool {
    bucket.blocked_until <= now
        && now >= bucket.window_started_at.saturating_add(policy.window_secs)
}

/// Stable key for the account throttle bucket. Mirrors the `users.email`
/// `COLLATE NOCASE` lookup semantics (ASCII lowercase); hashing keeps raw
/// submitted addresses out of the throttle table.
pub fn account_key(email: &str) -> String {
    hash_token(&email.trim().to_ascii_lowercase())
}

/// Stable key for the client-IP throttle bucket.
pub fn ip_key(ip: IpAddr) -> String {
    hash_token(&ip.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000;

    #[test]
    fn no_lock_before_the_threshold() {
        for failures in 0..ACCOUNT_POLICY.free_attempts {
            assert_eq!(lock_delay_secs(&ACCOUNT_POLICY, failures), 0);
        }
        assert_eq!(lock_delay_secs(&ACCOUNT_POLICY, 5), 30);
        assert_eq!(lock_delay_secs(&ACCOUNT_POLICY, 6), 60);
        assert_eq!(lock_delay_secs(&ACCOUNT_POLICY, 7), 120);
        assert_eq!(lock_delay_secs(&ACCOUNT_POLICY, 10), 900);
        assert_eq!(lock_delay_secs(&ACCOUNT_POLICY, 100), 900);
    }

    #[test]
    fn reserve_starts_and_extends_the_lockout() {
        let first = reserve_attempt(&ACCOUNT_POLICY, None, NOW);
        assert_eq!(first.failures, 1);
        assert_eq!(first.window_started_at, NOW);
        assert_eq!(first.blocked_until, 0);

        let mut bucket = None;
        for index in 1..=5_i64 {
            let next = reserve_attempt(&ACCOUNT_POLICY, bucket, NOW + index);
            assert_eq!(next.failures, u32::try_from(index).expect("small index"));
            bucket = Some(next);
        }
        let bucket = bucket.expect("bucket");
        assert_eq!(bucket.blocked_until, NOW + 5 + 30);

        let retry = remaining_lock_secs(Some(&bucket), NOW + 5);
        assert_eq!(retry, 30);
        assert_eq!(remaining_lock_secs(Some(&bucket), NOW + 35), 0);
    }

    #[test]
    fn window_expiry_starts_a_fresh_bucket() {
        let old = ThrottleBucket {
            failures: 3,
            window_started_at: NOW,
            blocked_until: 0,
        };
        let fresh = reserve_attempt(&ACCOUNT_POLICY, Some(old), NOW + 900);
        assert_eq!(fresh.failures, 1);
        assert_eq!(fresh.window_started_at, NOW + 900);
    }

    #[test]
    fn release_undoes_a_reservation_and_clears_the_lock() {
        let reserved = ThrottleBucket {
            failures: 5,
            window_started_at: NOW,
            blocked_until: NOW + 30,
        };
        let released = release_attempt(reserved).expect("still has failures");
        assert_eq!(released.failures, 4);
        assert_eq!(released.blocked_until, 0);
        assert_eq!(
            release_attempt(ThrottleBucket {
                failures: 1,
                window_started_at: NOW,
                blocked_until: 0,
            }),
            None
        );
    }

    #[test]
    fn expired_buckets_are_detected() {
        let bucket = ThrottleBucket {
            failures: 5,
            window_started_at: NOW,
            blocked_until: NOW + 30,
        };
        assert!(!bucket_expired(&ACCOUNT_POLICY, &bucket, NOW + 30));
        assert!(bucket_expired(&ACCOUNT_POLICY, &bucket, NOW + 900));
    }

    #[test]
    fn keys_are_case_insensitive_hashes() {
        let upper = account_key("Admin@Example.com");
        assert_eq!(upper, account_key(" admin@example.com "));
        assert_eq!(upper.len(), 64);
        assert!(!upper.contains("admin"));

        let v4 = ip_key("203.0.113.7".parse().expect("ip"));
        let v6 = ip_key("::1".parse().expect("ip"));
        assert_eq!(v4.len(), 64);
        assert_eq!(v6.len(), 64);
        assert_ne!(v4, v6);
    }
}
