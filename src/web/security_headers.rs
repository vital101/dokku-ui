use std::str::FromStr;

use actix_web::Error;
use actix_web::body::BoxBody;
use actix_web::dev::{ServiceRequest, ServiceResponse};
use actix_web::http::header::{HOST, HeaderName, HeaderValue};
use actix_web::middleware::Next;

use crate::domain::terminal::is_terminal_page_path;

const CONTENT_SECURITY_POLICY: &str =
    "default-src 'self'; style-src 'self'; img-src 'self' data:; frame-ancestors 'none'";

/// Processes hosts the xterm.js terminal modal. xterm injects `<style>`
/// elements (and occasionally a style attribute) at runtime, which the strict
/// policy blocks, so this one page allows inline styles. It also names the
/// current WebSocket origins explicitly for browsers where `'self'` does not
/// match `ws:`/`wss:`. Script execution stays `'self'` only.
fn terminal_content_security_policy(host: Option<&str>) -> String {
    let mut policy = String::from(
        "default-src 'self'; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data:; connect-src 'self'",
    );
    if let Some(host) = host.map(str::trim).filter(|host| {
        !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
    }) {
        policy.push_str(&format!(" ws://{host} wss://{host}"));
    }
    policy.push_str("; frame-ancestors 'none'");
    policy
}

const CACHE_CONTROL_STATIC: &str = "public, max-age=86400";

pub fn headers_for(path: &str) -> Vec<(&'static str, &'static str)> {
    let mut headers = vec![
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
        ("Referrer-Policy", "no-referrer"),
        ("Content-Security-Policy", CONTENT_SECURITY_POLICY),
    ];
    if path.starts_with("/static/") {
        headers.push(("Cache-Control", CACHE_CONTROL_STATIC));
    }
    headers
}

fn response_headers(path: &str, host: Option<&str>) -> Vec<(String, String)> {
    headers_for(path)
        .into_iter()
        .map(|(name, value)| {
            let value = if name == "Content-Security-Policy" && is_terminal_page_path(path) {
                terminal_content_security_policy(host)
            } else {
                value.to_owned()
            };
            (name.to_owned(), value)
        })
        .collect()
}

pub async fn security_headers_middleware(
    req: ServiceRequest,
    next: Next<BoxBody>,
) -> Result<ServiceResponse<BoxBody>, Error> {
    let mut res = next.call(req).await?;
    let host = res
        .request()
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    for (name, value) in response_headers(res.request().path(), host.as_deref()) {
        res.headers_mut().insert(
            HeaderName::from_str(&name).expect("valid header name constant"),
            HeaderValue::from_str(&value).expect("valid header value"),
        );
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_response_gets_the_global_security_headers() {
        for path in ["/", "/login", "/favicon.ico", "/apps/myapp", "/nope"] {
            let headers = headers_for(path);
            assert!(
                headers.contains(&("X-Content-Type-Options", "nosniff")),
                "{path}"
            );
            assert!(headers.contains(&("X-Frame-Options", "DENY")), "{path}");
            assert!(
                headers.contains(&("Referrer-Policy", "no-referrer")),
                "{path}"
            );
            assert!(
                headers.contains(&(
                    "Content-Security-Policy",
                    "default-src 'self'; style-src 'self'; img-src 'self' data:; frame-ancestors 'none'",
                )),
                "{path}"
            );
        }
    }

    #[test]
    fn processes_page_gets_the_terminal_csp_with_its_websocket_origins() {
        let headers = response_headers("/apps/alpha/processes", Some("ui.example.com"));
        let csp = headers
            .iter()
            .find(|(name, _)| name == "Content-Security-Policy")
            .map(|(_, value)| value)
            .expect("csp");
        assert!(csp.contains("style-src 'self' 'unsafe-inline'"), "{csp}");
        assert!(
            csp.contains("connect-src 'self' ws://ui.example.com wss://ui.example.com"),
            "{csp}"
        );
        assert!(csp.contains("frame-ancestors 'none'"), "{csp}");

        // A malformed Host never reaches the policy header.
        let headers = response_headers("/apps/alpha/processes", Some("evil; script-src *"));
        let csp = headers
            .iter()
            .find(|(name, _)| name == "Content-Security-Policy")
            .map(|(_, value)| value)
            .expect("csp");
        assert!(!csp.contains("evil"), "{csp}");
        assert!(csp.contains("connect-src 'self';"), "{csp}");
    }

    #[test]
    fn other_app_pages_keep_the_strict_policy() {
        for path in [
            "/apps/alpha",
            "/apps/alpha/config",
            "/apps/alpha/terminal/modal",
            "/apps/alpha/processes/extra",
        ] {
            let headers = response_headers(path, Some("ui.example.com"));
            let csp = headers
                .iter()
                .find(|(name, _)| name == "Content-Security-Policy")
                .map(|(_, value)| value)
                .expect("csp");
            assert_eq!(
                csp,
                "default-src 'self'; style-src 'self'; img-src 'self' data:; frame-ancestors 'none'",
                "{path}"
            );
        }
    }

    #[test]
    fn static_paths_get_cache_control() {
        let headers = headers_for("/static/css/app.css");
        assert!(headers.contains(&("Cache-Control", "public, max-age=86400")));
    }

    #[test]
    fn static_adjacent_paths_do_not_get_cache_control() {
        for path in ["/staticx", "/static.txt", "/static"] {
            let headers = headers_for(path);
            assert!(
                !headers.iter().any(|(name, _)| *name == "Cache-Control"),
                "{path} should not be cached"
            );
        }
    }
}
