/// The only `git:set` property the UI exposes; blank clears it and falls back
/// to the `--global` deploy branch.
pub const DEPLOY_BRANCH_PROPERTY: &str = "deploy-branch";

/// How `git:sync` should treat the fetched code (`--build`,
/// `--build-if-changes`, or neither = fetch only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum GitBuildMode {
    Build,
    BuildIfChanges,
    NoBuild,
}

impl GitBuildMode {
    /// The argv flag, if any. `git:sync` takes it before the app name.
    pub fn flag(&self) -> Option<&'static str> {
        match self {
            Self::Build => Some("--build"),
            Self::BuildIfChanges => Some("--build-if-changes"),
            Self::NoBuild => None,
        }
    }

    /// Stable form-encoded/storage spelling (`build_mode` form field and the
    /// `app_webhooks.build_mode` column).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::BuildIfChanges => "build-if-changes",
            Self::NoBuild => "no-build",
        }
    }

    /// Parses [`Self::as_str`]; a blank value means `NoBuild` (the form's
    /// "never" option is sometimes submitted empty).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "build" => Some(Self::Build),
            "build-if-changes" => Some(Self::BuildIfChanges),
            "" | "no-build" => Some(Self::NoBuild),
            _ => None,
        }
    }
}

/// A git branch or ref, used for `git:set <app> deploy-branch <value>` and the
/// optional `<git-ref>` of `git:sync`. A conservative subset of
/// `git check-ref-format`: the charset also guarantees SSH-wrapper safety
/// (single-line, quote-free).
pub fn is_valid_git_ref(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && value.len() <= 255
        && !value.starts_with('-')
        && !value.starts_with('/')
        && !value.ends_with('/')
        && !value.contains("..")
        && !value.contains("//")
        && !value.contains("@{")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
}

/// A git remote for `git:sync`: `https://`, `ssh://`, or scp-style
/// `git@host:path`. Must stay single-line and quote-free (the dokku SSH
/// wrapper re-splits argv with `xargs -n 1`).
pub fn is_valid_git_remote(value: &str) -> bool {
    if value.is_empty() || value.len() > 2048 {
        return false;
    }
    if value
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\'' | '"' | '`'))
    {
        return false;
    }
    if value.starts_with("https://") || value.starts_with("ssh://") {
        return true;
    }
    // scp-style: user@host:path, e.g. git@github.com:org/repo.git
    value
        .split_once('@')
        .is_some_and(|(user, rest)| !user.is_empty() && rest.contains(':'))
}

/// A docker image reference for `git:from-image`. Registry-safe charset only;
/// no shell metacharacters, no whitespace.
pub fn is_valid_image_ref(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.starts_with('-')
        && !value.starts_with('/')
        && !value.starts_with('.')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':' | '@'))
}

/// An archive URL for `git:from-archive`: https only (the dokku host fetches
/// it, so cleartext http would expose the archive and any URL credentials),
/// single-line, quote-free.
pub fn is_valid_archive_url(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 2048
        && !value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\'' | '"' | '`'))
        && value.starts_with("https://")
}

/// True when an image ref is a moving target: untagged (implies `:latest`) or
/// explicitly tagged `latest`. Digest-pinned refs (`…@sha256:…`) are immutable.
pub fn image_ref_is_mutable(value: &str) -> bool {
    if value.contains("@sha256:") {
        return false;
    }
    // A ':' after the last '/' is a tag; one before it is a registry port.
    let name = value.rsplit('/').next().unwrap_or(value);
    match name.rsplit_once(':') {
        Some((_, tag)) => tag.eq_ignore_ascii_case("latest"),
        None => true,
    }
}

/// True when a URL carries userinfo credentials (`https://user:token@host/…`).
pub fn has_url_credentials(value: &str) -> bool {
    value
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('@'))
        .is_some_and(|(userinfo, _)| userinfo.contains(':'))
}

/// Display form of a URL/remote with any userinfo masked. The stored value
/// keeps the credentials; only rendered copies (option labels, command
/// previews) go through this.
pub fn mask_url_credentials(value: &str) -> String {
    match value.split_once("://") {
        Some((scheme, rest)) => match rest.split_once('@') {
            Some((_, after)) => format!("{scheme}://***@{after}"),
            None => value.to_owned(),
        },
        None => value.to_owned(),
    }
}

/// Credentials embedded in a remote URL that must never surface in run logs.
/// For `https://user:token@host/repo` this returns the full URL, the
/// `user:token` userinfo, and the bare token — error output can echo any of
/// them, and literal redaction covers every occurrence.
pub fn remote_secret_fragments(url: &str) -> Vec<String> {
    let mut fragments = vec![url.to_owned()];
    if let Some((_, rest)) = url.split_once("://") {
        if let Some((userinfo, _)) = rest.split_once('@') {
            if userinfo.contains(':') {
                fragments.push(userinfo.to_owned());
                if let Some((_, password)) = userinfo.split_once(':') {
                    if !password.is_empty() {
                        fragments.push(password.to_owned());
                    }
                }
            }
        }
    }
    fragments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_refs_accept_branches_and_reject_junk() {
        for value in ["main", "master", "feature/thing", "release-1.2", "v1.0.0"] {
            assert!(is_valid_git_ref(value), "{value}");
        }
        for value in [
            "",
            "-main",
            "/main",
            "main/",
            "feat..ure",
            "a//b",
            "a@{b",
            "it's",
            "two words",
            "main\nnext",
        ] {
            assert!(!is_valid_git_ref(value), "{value:?}");
        }
        assert!(!is_valid_git_ref(&"x".repeat(256)));
    }

    #[test]
    fn git_remotes_accept_https_ssh_and_scp_forms() {
        for value in [
            "https://github.com/org/repo.git",
            "https://user:token@github.com/org/repo.git",
            "ssh://git@github.com/org/repo.git",
            "git@github.com:org/repo.git",
            "git@github.com:org/repo",
        ] {
            assert!(is_valid_git_remote(value), "{value}");
        }
        for value in [
            "",
            "github.com/org/repo",
            "git://github.com/org/repo.git",
            "https://github.com/it's/repo",
            "https://github.com/a repo",
            "git@github.com:org/repo\nHEAD",
        ] {
            assert!(!is_valid_git_remote(value), "{value:?}");
        }
    }

    #[test]
    fn image_refs_accept_registry_safe_charsets() {
        for value in [
            "alpine",
            "alpine:3.19",
            "ghcr.io/org/app:v1.2.3",
            "registry.example.com:5000/team/app",
            "app@sha256:abc123",
        ] {
            assert!(is_valid_image_ref(value), "{value}");
        }
        for value in ["", "-app", "/app", "it's", "app name", "app;rm"] {
            assert!(!is_valid_image_ref(value), "{value:?}");
        }
    }

    #[test]
    fn archive_urls_accept_https_only() {
        for value in [
            "https://example.com/app.tar.gz",
            "https://example.com/app.zip",
            "https://user:token@example.com/app.tar.gz",
        ] {
            assert!(is_valid_archive_url(value), "{value}");
        }
        for value in [
            "",
            "ftp://example.com/app.tar.gz",
            "http://example.com/app.zip",
            "https://example.com/it's.tar.gz",
            "https://example.com/a b.tar.gz",
        ] {
            assert!(!is_valid_archive_url(value), "{value:?}");
        }
    }

    #[test]
    fn image_refs_detect_mutable_tags() {
        for value in [
            "alpine",
            "ghcr.io/org/app",
            "ghcr.io/org/app:latest",
            "app:LATEST",
            // untagged refs pull :latest, even with a registry port
            "registry.example.com:5000/team/app",
            "registry.example.com:5000/team/app:latest",
        ] {
            assert!(image_ref_is_mutable(value), "{value}");
        }
        for value in [
            "alpine:3.19",
            "ghcr.io/org/app:v1.2.3",
            "registry.example.com:5000/team/app:v1.2.3",
            "app@sha256:abc123",
            "ghcr.io/org/app:latest@sha256:abc123",
        ] {
            assert!(!image_ref_is_mutable(value), "{value}");
        }
    }

    #[test]
    fn url_credentials_are_detected_and_masked() {
        assert!(has_url_credentials(
            "https://alice:tok3n@github.com/org/repo.git"
        ));
        assert!(!has_url_credentials("https://github.com/org/repo.git"));
        assert!(!has_url_credentials("git@github.com:org/repo.git"));
        assert!(!has_url_credentials("https://github.com/a@b/repo.git"));

        assert_eq!(
            mask_url_credentials("https://alice:tok3n@github.com/org/repo.git"),
            "https://***@github.com/org/repo.git"
        );
        assert_eq!(
            mask_url_credentials("https://github.com/org/repo.git"),
            "https://github.com/org/repo.git"
        );
        assert_eq!(
            mask_url_credentials("git@github.com:org/repo.git"),
            "git@github.com:org/repo.git"
        );
    }

    #[test]
    fn build_modes_map_to_sync_flags() {
        assert_eq!(GitBuildMode::Build.flag(), Some("--build"));
        assert_eq!(
            GitBuildMode::BuildIfChanges.flag(),
            Some("--build-if-changes")
        );
        assert_eq!(GitBuildMode::NoBuild.flag(), None);
    }

    #[test]
    fn build_modes_roundtrip_through_strings() {
        for mode in [
            GitBuildMode::Build,
            GitBuildMode::BuildIfChanges,
            GitBuildMode::NoBuild,
        ] {
            assert_eq!(GitBuildMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(GitBuildMode::parse(""), Some(GitBuildMode::NoBuild));
        assert_eq!(GitBuildMode::parse("always"), None);
    }

    #[test]
    fn remote_secret_fragments_cover_userinfo_and_token() {
        assert_eq!(
            remote_secret_fragments("https://alice:tok3n@github.com/org/repo.git"),
            vec![
                "https://alice:tok3n@github.com/org/repo.git",
                "alice:tok3n",
                "tok3n",
            ]
        );
        assert_eq!(
            remote_secret_fragments("https://github.com/org/repo.git"),
            vec!["https://github.com/org/repo.git"]
        );
        assert_eq!(
            remote_secret_fragments("git@github.com:org/repo.git"),
            vec!["git@github.com:org/repo.git"],
            "scp-style user is not a secret"
        );
        assert_eq!(
            remote_secret_fragments("https://github.com/a@b/repo.git"),
            vec!["https://github.com/a@b/repo.git"],
            "an @ in the path without a scheme userinfo is not a credential"
        );
    }
}
