use argon2::password_hash;
use argon2::password_hash::phc::PasswordHash;
use argon2::{Argon2, PasswordHasher, PasswordVerifier};

use crate::domain::Password;

/// A valid PHC string with the same Argon2 parameters as user hashes, used to
/// perform equivalent work when there is no real hash to verify against.
const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$oyjBr5HNMUGnC2OmAhuNBg$eFf6OXGdn846b94IuU+fk3WGC+C3OXf72yNpgetQtVQ";
const OVERSIZED_PASSWORD_INPUT: &[u8] = b"dokku-ui-oversized-password";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PasswordError {
    #[error("failed to hash password: {0}")]
    Hash(String),
    #[error("failed to parse stored hash: {0}")]
    Parse(String),
}

pub fn hash_password(password: &Password) -> Result<String, PasswordError> {
    let salt = password_hash::generate_salt();
    Argon2::default()
        .hash_password_with_salt(password.as_str().as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|err| PasswordError::Hash(err.to_string()))
}

fn verification_input(raw: &str) -> &[u8] {
    if raw.chars().count() > crate::domain::password::MAX_LENGTH {
        OVERSIZED_PASSWORD_INPUT
    } else {
        raw.as_bytes()
    }
}

/// Runs exactly one Argon2 verification. Missing, corrupt, and sentinel hashes
/// verify against the dummy hash so unknown accounts, proxy-registered users,
/// and invalid password lengths all pay the same hashing cost as a real
/// wrong-password check.
fn verify_with_one_argon2(input: &[u8], stored_hash: Option<&str>) -> bool {
    let stored = stored_hash.and_then(|value| PasswordHash::new(value).ok());
    let dummy = PasswordHash::new(DUMMY_PASSWORD_HASH).ok();
    let (hash, is_real) = match (&stored, &dummy) {
        (Some(hash), _) => (hash, true),
        (None, Some(hash)) => (hash, false),
        (None, None) => return false,
    };
    let matched = Argon2::default().verify_password(input, hash).is_ok();
    is_real && matched
}

/// Verifies a password against a stored hash (used by re-auth and tests).
/// A hash that cannot be parsed (corrupt row, or the `!proxy-auth` sentinel)
/// is a verification failure, not an internal error, and still performs the
/// dummy Argon2 work so it cannot become a fast path.
pub fn verify_password(password: &Password, stored_hash: &str) -> Result<bool, PasswordError> {
    Ok(verify_with_one_argon2(
        password.as_str().as_bytes(),
        Some(stored_hash),
    ))
}

/// Login verification with constant hashing work: the 12–128 character policy
/// is checked without skipping the Argon2 call, and a missing user or invalid
/// stored hash verifies against the dummy hash instead of returning early.
pub fn verify_login_password(
    raw_password: &str,
    stored_hash: Option<&str>,
) -> Result<bool, PasswordError> {
    let policy_ok = Password::new(raw_password).is_ok();
    let hash_ok = verify_with_one_argon2(verification_input(raw_password), stored_hash);
    Ok(policy_ok && hash_ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn password(raw: &str) -> Password {
        Password::new(raw).expect("valid password")
    }

    #[test]
    fn hash_then_verify_roundtrips() {
        let password = password("correct horse battery staple");
        let hash = hash_password(&password).expect("hash");
        assert!(verify_password(&password, &hash).expect("verify"));
    }

    #[test]
    fn wrong_password_fails_verification() {
        let hash = hash_password(&password("correct horse battery staple")).expect("hash");
        assert!(!verify_password(&password("wrong password here"), &hash).expect("verify"));
    }

    #[test]
    fn hashes_are_unique_per_salt() {
        let password = password("correct horse battery staple");
        let first = hash_password(&password).expect("first hash");
        let second = hash_password(&password).expect("second hash");
        assert_ne!(first, second);
    }

    #[test]
    fn dummy_hash_is_a_valid_argon2id_phc_string() {
        assert!(PasswordHash::new(DUMMY_PASSWORD_HASH).is_ok());
    }

    #[test]
    fn login_verification_covers_every_failure_path() {
        let password = password("correct horse battery staple");
        let hash = hash_password(&password).expect("hash");
        assert!(verify_login_password("correct horse battery staple", Some(&hash)).expect("ok"));
        assert!(!verify_login_password("wrong password here", Some(&hash)).expect("ok"));
        assert!(!verify_login_password("too-short", Some(&hash)).expect("ok"));
        assert!(
            !verify_login_password(
                &"a".repeat(crate::domain::password::MAX_LENGTH + 1),
                Some(&hash)
            )
            .expect("ok")
        );
        assert!(!verify_login_password("correct horse battery staple", None).expect("ok"));
        assert!(
            !verify_login_password("correct horse battery staple", Some("!proxy-auth"))
                .expect("ok")
        );
        assert!(
            !verify_login_password("correct horse battery staple", Some("not-a-phc-hash"))
                .expect("ok")
        );
    }

    #[test]
    fn malformed_stored_hash_fails_verification_instead_of_erroring() {
        // Covers corrupt rows and the `!proxy-auth` sentinel: callers must see
        // "invalid credentials", never a 500.
        assert!(
            !verify_password(&password("whatever password"), "not-a-phc-hash").expect("verify"),
            "an unparseable hash can never match"
        );
        assert!(!verify_password(&password("whatever password"), "!proxy-auth").expect("verify"),);
    }
}
