use std::fmt;
use std::str::FromStr;

/// Service plugins the UI knows how to drive. Dokku names services with a
/// plugin prefix (`postgres:info`, `redis:link`, …); keeping the set closed
/// means every `{plugin}` URL segment can be validated before any SSH command
/// is built. The sidebar renders only the plugins the host actually has
/// installed (via the capabilities probe), so this list can name the wider
/// official catalog.
pub const SERVICE_PLUGINS: [&str; 12] = [
    "postgres",
    "mysql",
    "redis",
    "mongo",
    "mariadb",
    "memcached",
    "rabbitmq",
    "clickhouse",
    "couchdb",
    "elasticsearch",
    "nats",
    "solr",
];

/// Which implementation generation of a datastore plugin the host runs.
///
/// The 1.x line is the bash plugin: every command is a `subcommands/*` shell
/// script, `upgrade --restart-apps` takes a value and calls the long-gone
/// `ps_stop` helper (so it aborts whenever a linked app exists), and `info`
/// has no machine-readable format. The 2.x line (2.0.0+, September 2026)
/// delegates to the `dokku-datastore` Go binary: `--restart-apps` is a bare
/// boolean, `info --format json` exists, and `logs` parses `--tail=<n>` with
/// an optional value.
///
/// The generation is derived from the version column of the `plugin:list`
/// capability probe ([`ServicePluginGeneration::from_version`]). Anything
/// unknown or unparseable fails safe to [`Self::Bash`], which is the shape
/// this UI was originally built and source-verified against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ServicePluginGeneration {
    /// 1.x bash generation (dokku-redis 1.42.1 and friends).
    #[default]
    Bash,
    /// 2.x `dokku-datastore` generation (dokku-redis 2.7.0+).
    Datastore,
}

impl ServicePluginGeneration {
    /// Parses the major segment of a plugin's `plugin:list` version column.
    /// `2.0.0` and later is the datastore generation; a missing, unparseable,
    /// or 1.x version is the bash generation.
    pub fn from_version(version: &str) -> Self {
        match version
            .split('.')
            .next()
            .and_then(|major| major.parse::<u64>().ok())
        {
            Some(major) if major >= 2 => Self::Datastore,
            _ => Self::Bash,
        }
    }

    /// Whether the upgrade card may offer `--restart-apps`. The 1.x bash
    /// generation's implementation calls the `ps_stop` helper that the Go
    /// `ps` core plugin no longer provides, so the flag aborts the upgrade
    /// whenever a linked app exists — it is never offered there.
    pub fn supports_restart_apps(&self) -> bool {
        matches!(self, Self::Datastore)
    }

    /// Whether an upgrade that omits `--custom-env`/`--config-options` keeps
    /// the service's current values. The 2.x `dokku-datastore` generation
    /// writes only the settings a flag names; the 1.x bash generation rewrites
    /// both files from the parsed flags, so omission clears them.
    pub fn preserves_unset_settings(&self) -> bool {
        matches!(self, Self::Datastore)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServicePlugin(&'static str);

impl ServicePlugin {
    pub fn all() -> impl Iterator<Item = ServicePlugin> {
        SERVICE_PLUGINS.into_iter().map(ServicePlugin)
    }

    pub fn as_str(&self) -> &'static str {
        self.0
    }

    /// Human-facing label (sidebar, headings, badges).
    pub fn display_name(&self) -> &'static str {
        match self.0 {
            "postgres" => "PostgreSQL",
            "mysql" => "MySQL",
            "redis" => "Redis",
            "mongo" => "MongoDB",
            "mariadb" => "MariaDB",
            "memcached" => "Memcached",
            "rabbitmq" => "RabbitMQ",
            "clickhouse" => "ClickHouse",
            "couchdb" => "CouchDB",
            "elasticsearch" => "Elasticsearch",
            "nats" => "NATS",
            "solr" => "Apache Solr",
            _ => self.0,
        }
    }

    /// Whether the installed plugin generation ships `<plugin>:upgrade`
    /// (needed by the image-upgrade card). Source-verified only for the plugins
    /// installed on the target host; unverified plugins hide the card rather
    /// than risk a failed command.
    pub fn supports_upgrade(&self) -> bool {
        matches!(self.0, "postgres" | "mysql" | "redis" | "mongo")
    }

    /// Whether the 2.x datastore splits this plugin's definitions by image
    /// major (`postgres-16`, `postgres-19`). A move between those definitions
    /// migrates data, which the CLI refuses without `--restart-apps`; the
    /// single-definition plugins (`redis`, `mysql`, `mongo`) keep their data
    /// path across a major tag bump.
    pub fn splits_by_major(&self) -> bool {
        matches!(self.0, "postgres")
    }

    /// Where the service's data directory is mounted inside its container.
    /// Used by the stats script's `du`/`df` calls; verified against the
    /// installed plugin generations' `/proc/mounts` output (the added plugins
    /// follow their official images' data directories; memcached keeps no
    /// persistent volume, so usage measures the container root — nats is the
    /// same, holding nothing across a restart).
    pub fn data_dir(&self) -> &'static str {
        match self.0 {
            "postgres" => "/var/lib/postgresql/data",
            "mysql" | "mariadb" => "/var/lib/mysql",
            "redis" => "/data",
            "mongo" => "/data/db",
            "memcached" | "nats" => "/",
            "rabbitmq" => "/var/lib/rabbitmq",
            "clickhouse" => "/var/lib/clickhouse",
            "couchdb" => "/opt/couchdb/data",
            "elasticsearch" => "/usr/share/elasticsearch/data",
            "solr" => "/var/solr",
            _ => "/data",
        }
    }

    /// Whether `<plugin>:data-dir` size sampling is meaningful. Memcached and
    /// NATS have no persistent data volume, so their `data_dir()` is the
    /// container root; scanning it measures the image/writable layer, not the
    /// service dataset.
    pub fn supports_data_size(&self) -> bool {
        self.data_dir() != "/"
    }
}

impl TryFrom<&str> for ServicePlugin {
    type Error = ServicePluginError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        SERVICE_PLUGINS
            .into_iter()
            .find(|plugin| *plugin == value)
            .map(ServicePlugin)
            .ok_or_else(|| ServicePluginError::Unsupported(value.to_owned()))
    }
}

impl TryFrom<String> for ServicePlugin {
    type Error = ServicePluginError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_from(value.as_str())
    }
}

impl FromStr for ServicePlugin {
    type Err = ServicePluginError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from(s)
    }
}

impl fmt::Display for ServicePlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServicePluginError {
    #[error("unsupported service plugin `{0}`")]
    Unsupported(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_supported_plugins() {
        for (raw, display) in [
            ("postgres", "PostgreSQL"),
            ("mysql", "MySQL"),
            ("redis", "Redis"),
            ("mongo", "MongoDB"),
            ("mariadb", "MariaDB"),
            ("memcached", "Memcached"),
            ("rabbitmq", "RabbitMQ"),
            ("clickhouse", "ClickHouse"),
            ("couchdb", "CouchDB"),
            ("elasticsearch", "Elasticsearch"),
            ("nats", "NATS"),
            ("solr", "Apache Solr"),
        ] {
            let plugin = ServicePlugin::try_from(raw).expect("supported");
            assert_eq!(plugin.as_str(), raw);
            assert_eq!(plugin.display_name(), display);
        }
    }

    #[test]
    fn rejects_unknown_plugins() {
        for raw in ["", "maria", "postgres2", "POSTGRES", "core", "valkey"] {
            assert_eq!(
                ServicePlugin::try_from(raw),
                Err(ServicePluginError::Unsupported(raw.to_owned()))
            );
        }
    }

    #[test]
    fn all_lists_every_supported_plugin() {
        let names: Vec<&str> = ServicePlugin::all().map(|p| p.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "postgres",
                "mysql",
                "redis",
                "mongo",
                "mariadb",
                "memcached",
                "rabbitmq",
                "clickhouse",
                "couchdb",
                "elasticsearch",
                "nats",
                "solr",
            ]
        );
    }

    #[test]
    fn data_dirs_match_the_installed_plugins() {
        for (raw, dir) in [
            ("postgres", "/var/lib/postgresql/data"),
            ("mysql", "/var/lib/mysql"),
            ("redis", "/data"),
            ("mongo", "/data/db"),
            ("mariadb", "/var/lib/mysql"),
            ("memcached", "/"),
            ("rabbitmq", "/var/lib/rabbitmq"),
            ("clickhouse", "/var/lib/clickhouse"),
            ("couchdb", "/opt/couchdb/data"),
            ("elasticsearch", "/usr/share/elasticsearch/data"),
            ("nats", "/"),
            ("solr", "/var/solr"),
        ] {
            assert_eq!(
                ServicePlugin::try_from(raw).expect("supported").data_dir(),
                dir,
                "{raw}"
            );
        }
    }

    #[test]
    fn data_size_is_skipped_when_the_data_dir_is_the_container_root() {
        for raw in ["postgres", "mysql", "redis", "mongo", "solr"] {
            assert!(
                ServicePlugin::try_from(raw)
                    .expect("plugin")
                    .supports_data_size(),
                "{raw}"
            );
        }
        for raw in ["memcached", "nats"] {
            assert!(
                !ServicePlugin::try_from(raw)
                    .expect("plugin")
                    .supports_data_size(),
                "{raw}"
            );
        }
    }

    #[test]
    fn from_str_and_display_roundtrip() {
        let plugin: ServicePlugin = "redis".parse().expect("parse");
        assert_eq!(plugin.to_string(), "redis");
    }

    #[test]
    fn upgrade_support_is_source_verified_only() {
        for raw in ["postgres", "mysql", "redis", "mongo"] {
            assert!(
                ServicePlugin::try_from(raw)
                    .expect("plugin")
                    .supports_upgrade(),
                "{raw}"
            );
        }
        for raw in ["couchdb", "elasticsearch", "nats", "solr"] {
            assert!(
                !ServicePlugin::try_from(raw)
                    .expect("plugin")
                    .supports_upgrade(),
                "{raw}"
            );
        }
    }

    #[test]
    fn generation_comes_from_the_plugin_version_major() {
        use ServicePluginGeneration::{Bash, Datastore};
        assert_eq!(ServicePluginGeneration::from_version("1.42.1"), Bash);
        assert_eq!(ServicePluginGeneration::from_version("1.0.0"), Bash);
        assert_eq!(ServicePluginGeneration::from_version("0.9.9"), Bash);
        assert_eq!(ServicePluginGeneration::from_version("2.7.0"), Datastore);
        assert_eq!(ServicePluginGeneration::from_version("3.0.0"), Datastore);
        // Unknown or unparseable versions fail safe to the bash generation.
        assert_eq!(ServicePluginGeneration::from_version(""), Bash);
        assert_eq!(ServicePluginGeneration::from_version("latest"), Bash);
        assert_eq!(ServicePluginGeneration::from_version("x.2"), Bash);
        // Only the major segment matters, so a pre-release-ish string still
        // lands on the datastore generation.
        assert_eq!(ServicePluginGeneration::from_version("2.x"), Datastore);
        assert_eq!(ServicePluginGeneration::default(), Bash);
    }

    #[test]
    fn only_postgres_splits_its_definitions_by_major() {
        assert!(
            ServicePlugin::try_from("postgres")
                .expect("plugin")
                .splits_by_major()
        );
        for plugin in ["redis", "mysql", "mongo"] {
            assert!(
                !ServicePlugin::try_from(plugin)
                    .expect("plugin")
                    .splits_by_major(),
                "{plugin}"
            );
        }
    }

    #[test]
    fn restart_apps_is_only_offered_on_the_datastore_generation() {
        // The 1.x bash upgrade calls the removed `ps_stop` helper, so the flag
        // must never be offered there.
        assert!(!ServicePluginGeneration::Bash.supports_restart_apps());
        assert!(ServicePluginGeneration::Datastore.supports_restart_apps());
    }

    #[test]
    fn only_the_datastore_generation_preserves_omitted_settings() {
        // The 1.x `service_commit_config` rewrites ENV/CONFIG_OPTIONS from the
        // parsed flags, so omission clears them; 2.x writes only named flags.
        assert!(!ServicePluginGeneration::Bash.preserves_unset_settings());
        assert!(ServicePluginGeneration::Datastore.preserves_unset_settings());
    }
}
