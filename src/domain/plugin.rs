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

/// A GitHub `owner/repo` pair identifying a plugin's upstream repository.
/// Segments are validated so a repo can be interpolated into an
/// `api.github.com` path without escaping concerns, and credentials from a
/// source URL never survive into a `PluginRepo` (only host/path are parsed).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PluginRepo {
    pub owner: String,
    pub repo: String,
}

impl PluginRepo {
    pub fn new(owner: &str, repo: &str) -> Option<Self> {
        (is_valid_repo_segment(owner) && is_valid_repo_segment(repo)).then(|| Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
        })
    }

    /// The `dokku/dokku` repository every core plugin ships from.
    pub fn dokku_core() -> Self {
        Self {
            owner: "dokku".to_owned(),
            repo: "dokku".to_owned(),
        }
    }

    /// Lowercase `owner/repo` cache/storage key (GitHub names are
    /// case-insensitive).
    pub fn key(&self) -> String {
        format!(
            "{}/{}",
            self.owner.to_ascii_lowercase(),
            self.repo.to_ascii_lowercase()
        )
    }

    /// Parses a [`PluginRepo::key`] back into a repo. Only ever fed rows
    /// written by the plugin-source store.
    pub fn from_key(key: &str) -> Option<Self> {
        let (owner, repo) = key.split_once('/')?;
        Self::new(owner, repo)
    }
}

fn is_valid_repo_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 100
        && segment != "."
        && segment != ".."
        && segment
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Extracts the GitHub repo from a plugin source URL (`https://`, `ssh://`,
/// `git://`, `git+ssh://`, or scp-style `git@host:path`). Userinfo (which may
/// carry credentials) and ports are discarded; non-GitHub hosts and tarball
/// URLs return `None` — latest-version lookups are GitHub-only.
pub fn github_repo_from_url(url: &str) -> Option<PluginRepo> {
    let url = url.trim();
    if url.is_empty()
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\'' | '"' | '`'))
    {
        return None;
    }
    let (host, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            if !matches!(scheme, "https" | "http" | "ssh" | "git" | "git+ssh") {
                return None;
            }
            let (authority, path) = rest.split_once('/')?;
            let authority = authority.rsplit('@').next()?;
            let host = authority.split(':').next()?;
            (host, path)
        }
        None => {
            let (authority, path) = url.split_once(':')?;
            if !authority.contains('@') {
                return None;
            }
            let host = authority.rsplit('@').next()?;
            (host, path)
        }
    };
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    let owner = segments.next()?;
    let repo = segments.next()?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    // A tarball file path (`/org/dokku-foo.tar.gz`) names a file, not a repo:
    // reject it so no bogus `owner/name.tar.gz` source is ever recorded.
    // Release-download URLs (`/owner/repo/releases/download/...`) carry the
    // repo as the second segment and are unaffected.
    if repo.ends_with(".tar.gz") || repo.ends_with(".tgz") {
        return None;
    }
    PluginRepo::new(owner, repo)
}

/// The name a `plugin:install` of `url` registers: the explicit `--name`
/// override when valid, else the name dokku derives from the URL.
pub fn effective_plugin_name(url: &str, name_override: Option<&str>) -> Option<String> {
    name_override
        .filter(|name| is_valid_plugin_name(name))
        .map(|name| name.to_owned())
        .or_else(|| derived_plugin_name(url))
}

/// Resolves the upstream repository whose latest release identifies a
/// plugin's newest version, in precedence order: core plugins share
/// `dokku/dokku`; then the source recorded when the plugin was installed
/// through this UI; then the curated catalog URL; finally the dokku-org
/// naming convention (`dokku/dokku-<name>`), which covers pre-existing
/// community plugins such as `redirect`. The convention is a heuristic — a
/// same-named plugin installed from elsewhere can resolve to the wrong repo
/// (a 404 there simply renders as unknown) — and it only ever feeds the
/// informational latest/changelog display, never an update argv.
pub fn upstream_plugin_repo(
    name: &str,
    is_core: bool,
    recorded: Option<&PluginRepo>,
    catalog: Option<&PluginCatalogEntry>,
) -> Option<PluginRepo> {
    if is_core {
        return Some(PluginRepo::dokku_core());
    }
    if let Some(recorded) = recorded {
        return Some(recorded.clone());
    }
    if let Some(entry) = catalog {
        if let Some(repo) = github_repo_from_url(entry.url) {
            return Some(repo);
        }
    }
    if is_valid_plugin_name(name) {
        PluginRepo::new("dokku", &format!("dokku-{name}"))
    } else {
        None
    }
}

/// The latest upstream version of a plugin and where its changelog lives
/// (the GitHub release page, or the repo's releases index when the latest
/// version came from a bare tag).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestPluginVersion {
    pub version: String,
    pub changelog_url: String,
}

/// Parses a dotted-numeric version (`1.42.1`, `v0.38.34`, `2.7`) into its
/// numeric components. Anything else (branch names, `1.0.0-beta`, empty)
/// returns `None` and simply never compares as newer/older.
pub fn parse_dotted_version(value: &str) -> Option<Vec<u64>> {
    let value = value.trim();
    let value = value
        .strip_prefix('v')
        .or_else(|| value.strip_prefix('V'))
        .unwrap_or(value);
    if value.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for part in value.split('.') {
        if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        parts.push(part.parse().ok()?);
    }
    (parts.len() <= 6).then_some(parts)
}

/// Compares two dotted-numeric versions component-wise, padding the shorter
/// with zeros (`1.42` < `1.42.1`, `2.7.0` == `2.7`).
pub fn compare_dotted_version(left: &[u64], right: &[u64]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let len = left.len().max(right.len());
    for index in 0..len {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        match a.cmp(&b) {
            Ordering::Equal => {}
            ordering => return ordering,
        }
    }
    Ordering::Equal
}

/// Whether `latest` is a strictly newer dotted-numeric version than
/// `installed`. Unparseable inputs are never "newer".
pub fn is_newer_version(installed: &str, latest: &str) -> bool {
    let (Some(installed), Some(latest)) = (
        parse_dotted_version(installed),
        parse_dotted_version(latest),
    ) else {
        return false;
    };
    compare_dotted_version(&installed, &latest) == std::cmp::Ordering::Less
}

/// Display form of an upstream tag: the leading `v` is stripped when the
/// remainder is a dotted-numeric version (core tags are `v0.38.34`, plugin
/// tags are bare `2.7.0`, installed versions print without the `v`).
pub fn normalize_version_tag(tag: &str) -> String {
    let tag = tag.trim();
    if parse_dotted_version(tag).is_some() {
        tag.strip_prefix('v')
            .or_else(|| tag.strip_prefix('V'))
            .unwrap_or(tag)
            .to_owned()
    } else {
        tag.to_owned()
    }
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

    #[test]
    fn github_repos_parse_from_every_accepted_url_shape() {
        let cases = [
            "https://github.com/dokku/dokku-redis.git",
            "https://github.com/dokku/dokku-redis",
            "https://user:tok3n@github.com/org/dokku-myplugin.git",
            "ssh://git@github.com/org/repo.git",
            "ssh://git@github.com:2222/org/repo.git",
            "git://github.com/org/repo.git",
            "git+ssh://git@github.com/org/repo.git",
            "git@github.com:org/repo.git",
        ];
        for url in cases {
            let repo = github_repo_from_url(url).unwrap_or_else(|| panic!("{url}"));
            // Credentials never survive into the parsed repo.
            assert!(!repo.key().contains("tok3n"), "{url} -> {}", repo.key());
            assert!(
                !repo.owner.contains('@') && !repo.owner.contains(':'),
                "{url}"
            );
        }
        assert_eq!(
            github_repo_from_url("https://github.com/dokku/dokku-redis.git").expect("redis"),
            PluginRepo::new("dokku", "dokku-redis").expect("repo")
        );
        assert_eq!(
            github_repo_from_url("git@github.com:org/repo.git").expect("scp"),
            PluginRepo::new("org", "repo").expect("repo")
        );
        for url in [
            "https://gitlab.com/org/repo.git",
            "https://example.com/plugin.tar.gz",
            // Tarball file paths name a file, not a repo, even on github.com.
            "https://github.com/org/dokku-foo.tar.gz",
            "https://github.com/org/dokku-foo.tgz",
            "https://github.com/onlyowner",
            "https://github.com",
            "file:///tmp/plugin",
            "github.com/org/repo",
            "",
            "https://github.com/org/re po.git",
        ] {
            assert_eq!(github_repo_from_url(url), None, "{url}");
        }
        // Keys round-trip case-insensitively.
        let repo = PluginRepo::new("Dokku", "Dokku-Redis").expect("repo");
        assert_eq!(repo.key(), "dokku/dokku-redis");
        assert_eq!(
            PluginRepo::from_key(&repo.key()),
            PluginRepo::new("dokku", "dokku-redis")
        );
        assert_eq!(PluginRepo::from_key("noslash"), None);
        assert_eq!(PluginRepo::from_key("../evil"), None);
    }

    #[test]
    fn upstream_resolution_prefers_core_then_recorded_then_catalog_then_convention() {
        let recorded = PluginRepo::new("fork", "dokku-redis").expect("repo");
        let catalog = catalog_entry("redis");
        // Core always resolves to dokku/dokku.
        assert_eq!(
            upstream_plugin_repo("apps", true, None, None),
            Some(PluginRepo::dokku_core())
        );
        // A recorded source (installed from a fork via this UI) wins over
        // the catalog entry for the same name.
        assert_eq!(
            upstream_plugin_repo("redis", false, Some(&recorded), catalog),
            Some(recorded.clone())
        );
        assert_eq!(
            upstream_plugin_repo("redis", false, None, catalog),
            PluginRepo::new("dokku", "dokku-redis")
        );
        // Pre-existing third-party plugins fall back to the dokku-org
        // convention (e.g. redirect on the target host).
        assert_eq!(
            upstream_plugin_repo("redirect", false, None, None),
            PluginRepo::new("dokku", "dokku-redirect")
        );
        // Names that cannot form a repo segment resolve to nothing.
        assert_eq!(upstream_plugin_repo("two words", false, None, None), None);
        assert_eq!(upstream_plugin_repo("-bad", false, None, None), None);
        // Every catalog URL resolves to its own dokku-org repo.
        for entry in PLUGIN_CATALOG {
            assert_eq!(
                upstream_plugin_repo(entry.name, false, None, Some(entry)),
                PluginRepo::new("dokku", &format!("dokku-{}", entry.name)),
                "{}",
                entry.name
            );
        }
    }

    #[test]
    fn effective_names_prefer_valid_overrides() {
        assert_eq!(
            effective_plugin_name("https://github.com/org/dokku-foo.git", Some("bar")),
            Some("bar".to_owned())
        );
        assert_eq!(
            effective_plugin_name("https://github.com/org/dokku-foo.git", None),
            Some("foo".to_owned())
        );
        assert_eq!(
            effective_plugin_name("https://github.com/org/dokku-foo.git", Some("two words")),
            Some("foo".to_owned())
        );
        assert_eq!(
            effective_plugin_name("https://example.com/.git", None),
            None
        );
    }

    #[test]
    fn dotted_versions_parse_compare_and_normalize() {
        assert_eq!(parse_dotted_version("1.42.1"), Some(vec![1, 42, 1]));
        assert_eq!(parse_dotted_version("v0.38.34"), Some(vec![0, 38, 34]));
        assert_eq!(parse_dotted_version(" V2.7 "), Some(vec![2, 7]));
        for value in [
            "",
            "v",
            "main",
            "1.0.0-beta",
            "1..2",
            "1.2.x",
            "1.2.3.4.5.6.7",
        ] {
            assert_eq!(parse_dotted_version(value), None, "{value}");
        }
        assert!(is_newer_version("1.42.1", "1.43.0"));
        assert!(is_newer_version("0.38.4", "v0.38.34"));
        assert!(is_newer_version("1.42", "1.42.1"));
        assert!(!is_newer_version("2.7.0", "2.7"));
        assert!(!is_newer_version("2.7.0", "2.7.0"));
        assert!(!is_newer_version("1.43.0", "1.42.1"));
        assert!(!is_newer_version("main", "1.0.0"));
        assert!(!is_newer_version("1.0.0", "main"));
        assert_eq!(normalize_version_tag("v0.38.34"), "0.38.34");
        assert_eq!(normalize_version_tag("2.7.0"), "2.7.0");
        assert_eq!(normalize_version_tag("nightly"), "nightly");
    }
}
