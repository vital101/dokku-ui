//! Advanced `<plugin>:upgrade` options, source-verified against the 1.x bash
//! datastore-plugin generation (`redis:upgrade` 1.42.1, `postgres:upgrade`
//! 1.36.4, `mysql:upgrade` 1.44.3, `mongo:upgrade` 1.40.4) and the 2.x
//! `dokku-datastore` generation (`redis:upgrade` 2.7.0). Reuses the
//! create-option validators for `--image`/`--image-version`/`--custom-env`/
//! `--config-options` and adds `--restart-apps`, `--force`, `--shm-size`, and
//! the three network flags. Every value is normalized to `None` when blank and
//! validated to survive the SSH argv re-split.
//!
//! `--restart-apps` is a bare boolean on the 2.x generation. The 1.x
//! generation documents it as a value flag, but its implementation calls the
//! `ps_stop` bash helper that the Go `ps` core plugin no longer provides, so
//! `redis:upgrade --restart-apps true` aborts whenever a linked app exists.
//! The upgrade handler only sets [`ServiceUpgradeOptions::restart_apps`] for
//! hosts running the 2.x generation; see
//! [`crate::domain::ServicePluginGeneration::supports_restart_apps`].
//!
//! `--force` is also a bare boolean and only exists on the 2.x
//! `dokku-datastore` generation from v0.13.0. It lets a non-interactive
//! upgrade export and import data that cannot be migrated in place, and lets a
//! failed in-place migration fall back to the export/import path. The upgrade
//! handler only sets [`ServiceUpgradeOptions::force`] when the host's
//! `<plugin>:upgrade --help` probe advertises the flag.

use serde::{Deserialize, Serialize};

use crate::domain::service_create::{ServiceCreateOptions, ServiceCreateOptionsError};

const SHM_SIZE_MAX_LEN: usize = 32;
const NETWORK_MAX_LEN: usize = 128;

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ServiceUpgradeOptions {
    #[serde(flatten)]
    pub base: ServiceCreateOptions,
    #[serde(default)]
    pub restart_apps: bool,
    /// `--force`: export/import data that cannot be migrated in place without
    /// prompting. Only emitted on hosts whose datastore binary advertises it.
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub shm_size: Option<String>,
    #[serde(default)]
    pub initial_network: Option<String>,
    #[serde(default)]
    pub post_create_network: Option<String>,
    #[serde(default)]
    pub post_start_network: Option<String>,
}

impl ServiceUpgradeOptions {
    #[allow(clippy::too_many_arguments)]
    pub fn parse(
        image: Option<&str>,
        image_version: Option<&str>,
        custom_env: Option<&str>,
        config_options: Option<&str>,
        restart_apps: bool,
        force: bool,
        shm_size: Option<&str>,
        initial_network: Option<&str>,
        post_create_network: Option<&str>,
        post_start_network: Option<&str>,
    ) -> Result<Self, ServiceUpgradeOptionsError> {
        let options = Self {
            base: ServiceCreateOptions::parse(image, image_version, custom_env, config_options)?,
            restart_apps,
            force,
            shm_size: normalize(shm_size),
            initial_network: normalize(initial_network),
            post_create_network: normalize(post_create_network),
            post_start_network: normalize(post_start_network),
        };
        options.validate()?;
        Ok(options)
    }

    /// Re-checks values rehydrated from persisted job payloads.
    pub fn validate(&self) -> Result<(), ServiceUpgradeOptionsError> {
        self.base.validate()?;
        if let Some(shm) = &self.shm_size {
            if !is_valid_shm_size(shm) {
                return Err(ServiceUpgradeOptionsError::InvalidShmSize);
            }
        }
        for network in [
            &self.initial_network,
            &self.post_create_network,
            &self.post_start_network,
        ]
        .into_iter()
        .flatten()
        {
            if !is_valid_network_list(network) {
                return Err(ServiceUpgradeOptionsError::InvalidNetwork);
            }
        }
        Ok(())
    }

    /// The `--flag value` argv tail appended after `service`.
    pub fn flags(&self) -> Vec<String> {
        let mut flags = Vec::new();
        let mut push = |flag: &str, value: &str| {
            flags.push(flag.to_owned());
            flags.push(value.to_owned());
        };
        if let Some(image) = &self.base.image {
            push("--image", image);
        }
        if let Some(version) = &self.base.image_version {
            push("--image-version", version);
        }
        if let Some(custom_env) = &self.base.custom_env {
            push("--custom-env", custom_env);
        }
        if let Some(config_options) = &self.base.config_options {
            push("--config-options", config_options);
        }
        if let Some(shm) = &self.shm_size {
            push("--shm-size", shm);
        }
        if let Some(network) = &self.initial_network {
            push("--initial-network", network);
        }
        if let Some(network) = &self.post_create_network {
            push("--post-create-network", network);
        }
        if let Some(network) = &self.post_start_network {
            push("--post-start-network", network);
        }
        // Last so the value-pair closure above can own `flags` for its
        // lifetime. Bare boolean: the 2.x `dokku-datastore` generation takes
        // no value. The 1.x generation's value form is never emitted because
        // the upgrade handler gates the option on the generation (its
        // implementation calls the long-gone `ps_stop` helper).
        if self.restart_apps {
            flags.push("--restart-apps".to_owned());
        }
        if self.force {
            flags.push("--force".to_owned());
        }
        flags
    }

    pub fn redaction_fragments(&self) -> Vec<String> {
        self.base.redaction_fragments()
    }
}

fn normalize(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Leading numeric component of an image tag: `19.0`, `pg19`, and
/// `16.10-bookworm` all yield their major. Moving aliases (`latest`) yield
/// `None`, so the caller can leave the generation-specific behaviour alone.
pub fn tag_major(tag: &str) -> Option<u64> {
    let digits: String = tag
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// Trailing numeric component of a datastore definition: `postgres-16` and
/// `postgres-pgvector-pg18` yield 16 and 18. A definition that is not split by
/// major (`redis`) yields `None`.
pub fn definition_major(definition: &str) -> Option<u64> {
    definition
        .rsplit(|c: char| !c.is_ascii_digit())
        .next()
        .filter(|digits| !digits.is_empty())
        .and_then(|digits| digits.parse().ok())
}

/// Replaces the trailing major of a definition, for display:
/// `postgres-16` -> `postgres-19`, `postgres-pgvector-pg18` ->
/// `postgres-pgvector-pg19`.
pub fn definition_for_major(definition: &str, major: u64) -> String {
    let trimmed = definition.trim_end_matches(|c: char| c.is_ascii_digit());
    if trimmed.len() == definition.len() {
        if definition.is_empty() {
            major.to_string()
        } else {
            format!("{definition}-{major}")
        }
    } else {
        format!("{trimmed}{major}")
    }
}

/// Whether an upgrade moves the service onto a definition with a different
/// major. The current definition is authoritative when the 2.x report carries
/// one; the current tag is the fallback for the 1.x generation.
pub fn crosses_major_version(
    current_definition: &str,
    current_tag: &str,
    target_tag: &str,
) -> bool {
    let current = if current_definition.trim().is_empty() {
        tag_major(current_tag)
    } else {
        definition_major(current_definition)
    };
    let target = tag_major(target_tag);
    matches!((current, target), (Some(current), Some(target)) if current != target)
}

/// Docker size strings (`1g`, `512m`, `1073741824`); quote/whitespace-free by
/// construction.
fn is_valid_shm_size(value: &str) -> bool {
    let (digits, unit) = match value.chars().last() {
        Some(last) if last.is_ascii_alphabetic() => {
            (&value[..value.len() - 1], Some(last.to_ascii_lowercase()))
        }
        _ => (value, None),
    };
    !digits.is_empty()
        && value.len() <= SHM_SIZE_MAX_LEN
        && digits.chars().all(|c| c.is_ascii_digit())
        && unit.is_none_or(|unit| matches!(unit, 'b' | 'k' | 'm' | 'g'))
}

/// One or more comma-separated docker network names.
fn is_valid_network_list(value: &str) -> bool {
    value.split(',').all(|token| {
        let token = token.trim();
        !token.is_empty()
            && token.len() <= NETWORK_MAX_LEN
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    })
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceUpgradeOptionsError {
    #[error(transparent)]
    Base(#[from] ServiceCreateOptionsError),
    #[error("shared memory size must look like `512m` or `1g`")]
    InvalidShmSize,
    #[error("network names must be comma-separated and free of spaces or quotes")]
    InvalidNetwork,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_flags_for_every_option() {
        let options = ServiceUpgradeOptions::parse(
            Some("redis"),
            Some("7.4.11"),
            Some("USER=alpha;HOST=beta"),
            Some("--log-level=debug"),
            true,
            true,
            Some("1g"),
            Some("initial"),
            Some("post-create,other"),
            Some("post-start"),
        )
        .expect("valid options");
        assert_eq!(
            options.flags(),
            vec![
                "--image",
                "redis",
                "--image-version",
                "7.4.11",
                "--custom-env",
                "USER=alpha;HOST=beta",
                "--config-options",
                "--log-level=debug",
                "--shm-size",
                "1g",
                "--initial-network",
                "initial",
                "--post-create-network",
                "post-create,other",
                "--post-start-network",
                "post-start",
                "--restart-apps",
                "--force",
            ]
        );
        assert_eq!(options.redaction_fragments(), vec!["alpha", "beta"]);
    }

    #[test]
    fn blank_optionals_are_omitted() {
        let options = ServiceUpgradeOptions::parse(
            Some("redis"),
            Some("7.4.11"),
            None,
            Some("  "),
            false,
            false,
            Some(""),
            None,
            None,
            None,
        )
        .expect("valid");
        assert_eq!(
            options.flags(),
            vec!["--image", "redis", "--image-version", "7.4.11"]
        );
    }

    #[test]
    fn rejects_unsafe_values() {
        for shm in ["1 g", "1h", "big"] {
            assert!(
                ServiceUpgradeOptions::parse(
                    None,
                    None,
                    None,
                    None,
                    false,
                    false,
                    Some(shm),
                    None,
                    None,
                    None
                )
                .is_err(),
                "{shm}"
            );
        }
        for network in ["has space", "a'b", "a,,b"] {
            assert!(
                ServiceUpgradeOptions::parse(
                    None,
                    None,
                    None,
                    None,
                    false,
                    false,
                    None,
                    Some(network),
                    None,
                    None
                )
                .is_err(),
                "{network}"
            );
        }
    }

    #[test]
    fn rehydration_validate_rejects_tampered_shm_and_networks() {
        let tampered = ServiceUpgradeOptions {
            shm_size: Some("1 g".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            tampered.validate(),
            Err(ServiceUpgradeOptionsError::InvalidShmSize)
        );
        let tampered = ServiceUpgradeOptions {
            post_start_network: Some("bad'net".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            tampered.validate(),
            Err(ServiceUpgradeOptionsError::InvalidNetwork)
        );
    }

    #[test]
    fn extracts_tag_and_definition_majors() {
        for tag in ["19.0", "pg19", "16.10-bookworm", "v19"] {
            assert!(tag_major(tag).is_some(), "{tag}");
        }
        assert_eq!(tag_major("19.0"), Some(19));
        assert_eq!(tag_major("pg19"), Some(19));
        assert_eq!(tag_major("16.10-bookworm"), Some(16));
        assert_eq!(tag_major("latest"), None);
        assert_eq!(tag_major(""), None);

        assert_eq!(definition_major("postgres-16"), Some(16));
        assert_eq!(definition_major("postgres-pgvector-pg18"), Some(18));
        assert_eq!(definition_major("redis"), None);
        assert_eq!(definition_major(""), None);
    }

    #[test]
    fn detects_cross_major_from_definition_and_tag_fallback() {
        assert!(crosses_major_version("postgres-16", "16.10", "19.0"));
        assert!(!crosses_major_version("postgres-16", "16.10", "16.11"));
        assert!(
            !crosses_major_version("postgres-16", "16.10", ""),
            "a blank target keeps the current definition"
        );
        assert!(
            crosses_major_version("", "16.10", "19.0"),
            "the 1.x generation has no definition line; the tag major is the fallback"
        );
        assert!(!crosses_major_version("redis", "7.4.11", "8.12.0"));
        assert!(!crosses_major_version("postgres-16", "16.10", "latest"));
    }

    #[test]
    fn builds_the_target_definition_for_display() {
        assert_eq!(definition_for_major("postgres-16", 19), "postgres-19");
        assert_eq!(
            definition_for_major("postgres-pgvector-pg18", 19),
            "postgres-pgvector-pg19"
        );
        assert_eq!(definition_for_major("postgres", 19), "postgres-19");
        assert_eq!(definition_for_major("", 19), "19");
    }

    #[test]
    fn defers_base_flag_validation() {
        let err = ServiceUpgradeOptions::parse(
            Some("-rm"),
            None,
            None,
            None,
            false,
            false,
            None,
            None,
            None,
            None,
        )
        .expect_err("bad image");
        assert!(matches!(err, ServiceUpgradeOptionsError::Base(_)));
    }
}
