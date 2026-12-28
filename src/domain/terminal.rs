use std::fmt;
use std::str::FromStr;

use crate::domain::resource::is_valid_process_type;

/// Single-use browser-terminal ticket lifetime. The browser requests a ticket
/// immediately before opening the WebSocket; the window only needs to cover
/// the handshake round trip.
pub const TERMINAL_TICKET_TTL_SECS: i64 = 30;

pub const TERMINAL_DEFAULT_COLS: u16 = 80;
pub const TERMINAL_DEFAULT_ROWS: u16 = 24;
pub const TERMINAL_MIN_DIM: u16 = 1;
pub const TERMINAL_MAX_DIM: u16 = 500;

/// A validated docker container id (or prefix) from `ps:inspect`. Dokku's
/// `enter --container-id` matches the value as a prefix against the app's
/// container ids; 12 characters is the short id the UI receives, and the
/// longer form is accepted for completeness. Lowercase hex only so the value
/// is also argv-safe for the SSH xargs wrapper.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContainerId(String);

impl ContainerId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ContainerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ContainerId {
    type Err = TerminalTargetError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let valid = (12..=64).contains(&value.len())
            && value
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(TerminalTargetError::InvalidContainerId(value.to_owned()))
        }
    }
}

/// Which running container `dokku enter` should target. Process types mirror
/// `dokku enter <app> <process-type>` (the first running container of that
/// type); container ids select a concrete instance with `--container-id`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TerminalTarget {
    Process(String),
    Container(ContainerId),
}

impl TerminalTarget {
    pub fn process(raw: &str) -> Result<Self, TerminalTargetError> {
        if raw.starts_with('-') || !is_valid_process_type(raw) {
            return Err(TerminalTargetError::InvalidProcessType(raw.to_owned()));
        }
        Ok(Self::Process(raw.to_owned()))
    }

    pub fn container(raw: &str) -> Result<Self, TerminalTargetError> {
        raw.parse::<ContainerId>().map(Self::Container)
    }

    /// Parses the `kind:value` form used by the reauth `next` round trip and
    /// the ticket storage columns (`process:web`, `container:0123abcd4567`).
    pub fn parse_kind(kind: &str, value: &str) -> Result<Self, TerminalTargetError> {
        match kind {
            "process" => Self::process(value),
            "container" => Self::container(value),
            other => Err(TerminalTargetError::UnknownKind(other.to_owned())),
        }
    }

    pub fn parse_tagged(raw: &str) -> Result<Self, TerminalTargetError> {
        let Some((kind, value)) = raw.split_once(':') else {
            return Err(TerminalTargetError::InvalidTaggedValue(raw.to_owned()));
        };
        Self::parse_kind(kind, value)
    }

    pub fn tagged(&self) -> String {
        format!("{}:{}", self.kind(), self.value())
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Process(_) => "process",
            Self::Container(_) => "container",
        }
    }

    pub fn value(&self) -> &str {
        match self {
            Self::Process(process) => process,
            Self::Container(id) => id.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalTargetError {
    #[error(
        "process type must be 1-64 characters of letters, digits, `_` or `-`, and must not start with `-`"
    )]
    InvalidProcessType(String),
    #[error("container id must be 12-64 lowercase hexadecimal characters")]
    InvalidContainerId(String),
    #[error("unknown terminal target kind `{0}`")]
    UnknownKind(String),
    #[error("terminal target must be `<kind>:<value>`, got `{0}`")]
    InvalidTaggedValue(String),
}

/// Initial pseudoterminal dimensions. Values arrive from browser query params
/// or a resize control frame, so they are clamped to a sane range before being
/// forwarded to the remote pty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self {
            cols: TERMINAL_DEFAULT_COLS,
            rows: TERMINAL_DEFAULT_ROWS,
        }
    }
}

impl TerminalSize {
    pub fn clamped(cols: u32, rows: u32) -> Self {
        Self {
            cols: cols.clamp(u32::from(TERMINAL_MIN_DIM), u32::from(TERMINAL_MAX_DIM)) as u16,
            rows: rows.clamp(u32::from(TERMINAL_MIN_DIM), u32::from(TERMINAL_MAX_DIM)) as u16,
        }
    }

    pub fn from_query(cols: Option<&str>, rows: Option<&str>) -> Self {
        let parse = |raw: Option<&str>, default: u16| {
            raw.and_then(|value| value.trim().parse::<u32>().ok())
                .map(|value| value.min(u32::from(TERMINAL_MAX_DIM)) as u16)
                .filter(|value| *value >= TERMINAL_MIN_DIM)
                .unwrap_or(default)
        };
        Self {
            cols: parse(cols, TERMINAL_DEFAULT_COLS),
            rows: parse(rows, TERMINAL_DEFAULT_ROWS),
        }
    }
}

/// Ticket tokens are random 64-hex tokens (`auth::csrf::generate_token`).
pub fn is_valid_terminal_ticket(token: &str) -> bool {
    token.len() == 64
        && token
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// True for every route under `/apps/{name}/terminal…` (modal, ticket, ws).
/// Used by the RBAC map so these GET routes still require `ManageApps`.
pub fn is_terminal_path(path: &str) -> bool {
    let mut segments = path.split('/');
    matches!(
        (
            segments.next(),
            segments.next(),
            segments.next(),
            segments.next()
        ),
        (Some(""), Some("apps"), Some(name), Some("terminal"))
            if !name.is_empty() && !name.contains('{')
    )
}

/// Exact route of the Processes page, which hosts the terminal modal and is
/// therefore the only document that needs the route-scoped xterm CSP
/// allowance.
pub fn is_terminal_page_path(path: &str) -> bool {
    let segments: Vec<&str> = path.split('/').collect();
    matches!(
        segments.as_slice(),
        ["", "apps", name, "processes"] if !name.is_empty()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_ids_require_twelve_to_sixty_four_lowercase_hex_chars() {
        assert_eq!(
            "b1a216b5b1d4"
                .parse::<ContainerId>()
                .expect("12 hex")
                .as_str(),
            "b1a216b5b1d4"
        );
        assert!("a".repeat(64).parse::<ContainerId>().is_ok());
        for bad in [
            "",
            "b1a216b5b1d",
            "B1A216B5B1D4",
            "b1a216b5b1d4 ",
            "b1a216b5b1dg",
            "it's",
            &"a".repeat(65),
        ] {
            assert!(
                matches!(
                    bad.parse::<ContainerId>(),
                    Err(TerminalTargetError::InvalidContainerId(_))
                ),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn process_targets_use_the_process_type_validator_without_leading_dash() {
        assert!(TerminalTarget::process("web").is_ok());
        assert!(TerminalTarget::process("worker_2").is_ok());
        for bad in [
            "",
            "web.1",
            "web 1",
            "it's",
            "-web",
            "--help",
            &"a".repeat(65),
        ] {
            assert!(
                matches!(
                    TerminalTarget::process(bad),
                    Err(TerminalTargetError::InvalidProcessType(_))
                ),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn tagged_targets_round_trip_and_reject_unknown_kinds() {
        let process = TerminalTarget::parse_tagged("process:web").expect("process");
        assert_eq!(process.tagged(), "process:web");
        assert_eq!(process.kind(), "process");
        assert_eq!(process.value(), "web");

        let container = TerminalTarget::parse_tagged("container:b1a216b5b1d4").expect("container");
        assert_eq!(container.tagged(), "container:b1a216b5b1d4");

        assert!(matches!(
            TerminalTarget::parse_tagged("pod:x"),
            Err(TerminalTargetError::UnknownKind(_))
        ));
        assert!(matches!(
            TerminalTarget::parse_tagged("web"),
            Err(TerminalTargetError::InvalidTaggedValue(_))
        ));
    }

    #[test]
    fn terminal_sizes_clamp_and_default() {
        assert_eq!(TerminalSize::default(), TerminalSize { cols: 80, rows: 24 });
        assert_eq!(
            TerminalSize::clamped(120, 40),
            TerminalSize {
                cols: 120,
                rows: 40
            }
        );
        assert_eq!(
            TerminalSize::clamped(0, 0),
            TerminalSize { cols: 1, rows: 1 }
        );
        assert_eq!(
            TerminalSize::clamped(10_000, 10_000),
            TerminalSize {
                cols: 500,
                rows: 500
            }
        );
        assert_eq!(
            TerminalSize::from_query(Some("100"), Some("30")),
            TerminalSize {
                cols: 100,
                rows: 30
            }
        );
        assert_eq!(
            TerminalSize::from_query(None, None),
            TerminalSize::default()
        );
        assert_eq!(
            TerminalSize::from_query(Some("soon"), Some("0")),
            TerminalSize::default()
        );
        assert_eq!(
            TerminalSize::from_query(Some("99999"), Some("10")),
            TerminalSize {
                cols: 500,
                rows: 10
            }
        );
    }

    #[test]
    fn ticket_tokens_are_64_lowercase_hex() {
        let token = crate::auth::csrf::generate_token();
        assert!(is_valid_terminal_ticket(&token));
        assert!(!is_valid_terminal_ticket(&token.to_ascii_uppercase()));
        assert!(!is_valid_terminal_ticket(&token[..63]));
        assert!(!is_valid_terminal_ticket(""));
    }

    #[test]
    fn terminal_paths_are_recognised_without_matching_similar_names() {
        for path in [
            "/apps/alpha/terminal",
            "/apps/alpha/terminal/modal",
            "/apps/alpha/terminal/ticket",
            "/apps/alpha/terminal/ws",
        ] {
            assert!(is_terminal_path(path), "{path}");
        }
        for path in [
            "/apps/alpha",
            "/apps/terminal",
            "/apps/terminal/processes",
            "/apps/alpha/terminals",
            "/apps/alpha/partials/terminal",
            "/terminal",
            "/apps//terminal",
        ] {
            assert!(!is_terminal_path(path), "{path}");
        }
        assert!(is_terminal_page_path("/apps/alpha/processes"));
        assert!(!is_terminal_page_path("/apps/alpha/processes/extra"));
        assert!(!is_terminal_page_path("/apps/alpha/terminal/modal"));
        assert!(!is_terminal_page_path("/apps//processes"));
        assert!(!is_terminal_page_path("/processes"));
    }
}
