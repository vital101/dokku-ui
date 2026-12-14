//! Validators and the curated catalog for host plugin management
//! (`plugin:install` / `plugin:update`).
//!
//! Everything here is shaped by the dokku 0.38.4 `plugin` core plugin:
//! `plugin:install` accepts URLs starting `https:`, `git…`, `ssh:`, `file:` or
//! ending `.tar.gz`/`.tgz`, derives the plugin name from the repo path
//! (`plugin_name` in the plugin's `functions`: last segment, strip `.git`,
//! strip a leading `dokku-`), and `plugin:update` rejects names that do not
//! match `^[0-9a-zA-Z_-]+$` (`fn-is-valid-plugin`). The UI deliberately narrows
//! the URL set: `file:` and bare host paths would install from the host
//! filesystem, so those stay terminal-only.

/// One installed plugin row from `plugin:list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginInfo {
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub description: String,
}

impl PluginInfo {
    /// Core plugins ship with dokku and cannot be updated or uninstalled via
    /// `plugin:*`; the plain-text list marks them by description
    /// (`dokku core … plugin`). The JSON list format that would name this
    /// directly does not exist on 0.38.4.
    ///
    /// Known limitation: dokku itself decides core-ness by symlink location,
    /// which the text list cannot show. A forked core plugin installed as a
    /// replacement under the same name usually keeps the stock
    /// `dokku core …` description and is therefore misclassified here (the
    /// update handler's error message points those cases at the terminal).
    pub fn is_core(&self) -> bool {
        self.description.starts_with("dokku core")
    }

    /// Whether `plugin:update` may target this plugin: third-party and
    /// enabled (dokku rejects core and not-enabled plugins itself; the UI
    /// refuses earlier so the confirm card never promises a doomed run).
    pub fn can_update(&self) -> bool {
        self.enabled && !self.is_core()
    }
}

/// A curated, known-good plugin source offered in the install dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginCatalogEntry {
    pub name: &'static str,
    pub url: &'static str,
    pub description: &'static str,
}

/// The curated install catalog: `letsencrypt` plus the datastore service
/// plugins the UI already drives. URLs follow the dokku-org convention
/// (`https://github.com/dokku/dokku-<name>.git`), spelled out per entry
/// because the catalog is a `&'static` table. Names not in the table are
/// never offered as catalog entries (see [`catalog_entry`]).
pub const PLUGIN_CATALOG: &[PluginCatalogEntry] = &[
    PluginCatalogEntry {
        name: "letsencrypt",
        url: "https://github.com/dokku/dokku-letsencrypt.git",
        description: "Automated installation of let's encrypt TLS certificates",
    },
    PluginCatalogEntry {
        name: "postgres",
        url: "https://github.com/dokku/dokku-postgres.git",
        description: "dokku postgres service plugin",
    },
    PluginCatalogEntry {
        name: "mysql",
        url: "https://github.com/dokku/dokku-mysql.git",
        description: "dokku mysql service plugin",
    },
    PluginCatalogEntry {
        name: "redis",
        url: "https://github.com/dokku/dokku-redis.git",
        description: "dokku redis service plugin",
    },
    PluginCatalogEntry {
        name: "mongo",
        url: "https://github.com/dokku/dokku-mongo.git",
        description: "dokku mongo service plugin",
    },
    PluginCatalogEntry {
        name: "mariadb",
        url: "https://github.com/dokku/dokku-mariadb.git",
        description: "dokku mariadb service plugin",
    },
    PluginCatalogEntry {
        name: "memcached",
        url: "https://github.com/dokku/dokku-memcached.git",
        description: "dokku memcached service plugin",
    },
    PluginCatalogEntry {
        name: "rabbitmq",
        url: "https://github.com/dokku/dokku-rabbitmq.git",
        description: "dokku rabbitmq service plugin",
    },
    PluginCatalogEntry {
        name: "clickhouse",
        url: "https://github.com/dokku/dokku-clickhouse.git",
        description: "dokku clickhouse service plugin",
    },
    PluginCatalogEntry {
        name: "couchdb",
        url: "https://github.com/dokku/dokku-couchdb.git",
        description: "dokku couchdb service plugin",
    },
    PluginCatalogEntry {
        name: "elasticsearch",
        url: "https://github.com/dokku/dokku-elasticsearch.git",
        description: "dokku elasticsearch service plugin",
    },
    PluginCatalogEntry {
        name: "nats",
        url: "https://github.com/dokku/dokku-nats.git",
        description: "dokku nats service plugin",
    },
    PluginCatalogEntry {
        name: "solr",
        url: "https://github.com/dokku/dokku-solr.git",
        description: "dokku solr service plugin",
    },
];

/// Looks up a catalog entry by plugin name. Unknown names are refused so a
/// tampered form post cannot smuggle an arbitrary "catalog" URL.
pub fn catalog_entry(name: &str) -> Option<&'static PluginCatalogEntry> {
    PLUGIN_CATALOG.iter().find(|entry| entry.name == name)
}

/// Plugin names follow dokku's `fn-is-valid-plugin` (`^[0-9a-zA-Z_-]+$`),
/// capped at 64 chars and never starting with `-` (option injection into
/// `plugin:update`'s positional parsing). The charset also guarantees
/// SSH-wrapper safety (single-line, quote-free).
pub fn is_valid_plugin_name(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && value.len() <= 64
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// A plugin source URL for `plugin:install`: an https/ssh/git remote, a
/// scp-style `git@host:path`, or an https tarball. `file:` URLs and bare host
/// paths are rejected — installing from the host filesystem stays a terminal
/// operation. Must stay single-line and quote-free (the dokku SSH wrapper
/// re-splits argv with `xargs -n 1`).
pub fn is_valid_plugin_url(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() || value.len() > 2048 || value.starts_with('-') {
        return false;
    }
    if value
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\'' | '"' | '`'))
    {
        return false;
    }
    if value.starts_with("file:") {
        return false;
    }
    if value.starts_with("https://") || value.starts_with("ssh://") || value.starts_with("git://") {
        return true;
    }
    // Tarball URLs are covered by the https check above; a `git+ssh://` form
    // reaches dokku's `git*` case arm too.
    if value.starts_with("git+ssh://") {
        return true;
    }
    // scp-style: user@host:path, e.g. git@github.com:org/repo.git
    value
        .split_once('@')
        .is_some_and(|(user, rest)| !user.is_empty() && rest.contains(':'))
}

/// The plugin name dokku derives from a source URL (`plugin_name` in the
/// 0.38.4 plugin `functions`): the last `/`-separated segment, minus a `.git`
/// suffix, minus a leading `dokku-`. Used for the audit subject and confirm
/// preview when the user did not pass `--name`. Returns `None` when nothing
/// name-like remains.
pub fn derived_plugin_name(url: &str) -> Option<String> {
    let last = url.trim().rsplit('/').next()?;
    let last = last.strip_suffix(".git").unwrap_or(last);
    let last = last
        .strip_suffix(".tar.gz")
        .or_else(|| last.strip_suffix(".tgz"))
        .unwrap_or(last);
    let last = last.strip_prefix("dokku-").unwrap_or(last);
    let last = last.trim();
    is_valid_plugin_name(last).then(|| last.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_names_follow_dokku_charset() {
        for value in ["redis", "letsencrypt", "00_dokku-standard", "my-plugin_1"] {
            assert!(is_valid_plugin_name(value), "{value}");
        }
        for value in [
            "",
            "-redis",
            "two words",
            "it's",
            "a/b",
            "a.b",
            "redis;rm",
            "redis\nnext",
        ] {
            assert!(!is_valid_plugin_name(value), "{value:?}");
        }
        assert!(!is_valid_plugin_name(&"x".repeat(65)));
    }

    #[test]
    fn plugin_urls_accept_remotes_and_tarballs() {
        for value in [
            "https://github.com/dokku/dokku-redis.git",
            "https://github.com/dokku/dokku-redis",
            "https://example.com/plugin.tar.gz",
            "https://example.com/plugin.tgz",
            "ssh://git@github.com/org/repo.git",
            "git://github.com/org/repo.git",
            "git+ssh://git@github.com/org/repo.git",
            "git@github.com:org/repo.git",
            "https://user:token@github.com/org/repo.git",
        ] {
            assert!(is_valid_plugin_url(value), "{value}");
        }
    }

    #[test]
    fn plugin_urls_reject_host_paths_and_junk() {
        for value in [
            "",
            "file:///tmp/plugin",
            "file:plugin.tar.gz",
            "/var/lib/dokku/plugins/x",
            "./local/repo",
            "-https://example.com/x.git",
            "https://example.com/a b.git",
            "https://example.com/it's.git",
            "https://example.com/repo\nnext",
            "http://example.com/repo.git",
            "github.com/org/repo",
        ] {
            assert!(!is_valid_plugin_url(value), "{value:?}");
        }
        assert!(!is_valid_plugin_url(&format!(
            "https://example.com/{}.git",
            "x".repeat(2048)
        )));
    }

    #[test]
    fn derived_names_mirror_dokku_plugin_name() {
        let cases = [
            (
                "https://github.com/dokku/dokku-redis.git",
                Some("redis".to_owned()),
            ),
            (
                "https://github.com/dokku/dokku-letsencrypt.git",
                Some("letsencrypt".to_owned()),
            ),
            (
                "git@github.com:org/my-plugin.git",
                Some("my-plugin".to_owned()),
            ),
            (
                "https://example.com/releases/custom.tar.gz",
                Some("custom".to_owned()),
            ),
            ("https://example.com/.git", None),
            ("", None),
        ];
        for (url, expected) in cases {
            assert_eq!(derived_plugin_name(url), expected, "{url}");
        }
    }

    #[test]
    fn catalog_entries_are_valid_and_unique() {
        assert!(PLUGIN_CATALOG.len() >= 12);
        let mut names: Vec<&str> = PLUGIN_CATALOG.iter().map(|e| e.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), PLUGIN_CATALOG.len(), "names are unique");
        for entry in PLUGIN_CATALOG {
            assert!(is_valid_plugin_name(entry.name), "{}", entry.name);
            assert!(is_valid_plugin_url(entry.url), "{}", entry.url);
            assert_eq!(
                derived_plugin_name(entry.url).as_deref(),
                Some(entry.name),
                "catalog url derives its own name: {}",
                entry.name
            );
        }
        assert_eq!(catalog_entry("redis").map(|e| e.name), Some("redis"));
        assert_eq!(catalog_entry("nope"), None);
    }

    #[test]
    fn core_detection_uses_the_description_prefix() {
        let core = PluginInfo {
            name: "apps".into(),
            version: "0.38.4".into(),
            enabled: true,
            description: "dokku core apps plugin".into(),
        };
        assert!(core.is_core());
        assert!(!core.can_update());

        let service = PluginInfo {
            name: "redis".into(),
            version: "1.42.1".into(),
            enabled: true,
            description: "dokku redis service plugin".into(),
        };
        assert!(!service.is_core());
        assert!(service.can_update());

        let mut disabled = service.clone();
        disabled.enabled = false;
        assert!(!disabled.can_update());
    }
}
