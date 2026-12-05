//! Header handling: what is forwarded upstream and what may enter an exchange.

use crate::exchange::{Headers, Provider};
use axum::http::HeaderMap;

/// Request headers that may be stored in an exchange, per provider (ADR 0005 item 2).
/// Auth headers and cookies are never on this list. `content-encoding` is kept so the
/// take writer can tell a compressed body, which it withholds (ADR 0005 item 9).
/// `retake.toml` can add more ([`crate::redact::policy::Policy`]).
pub fn request_allow_list(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Anthropic => &[
            "accept",
            "content-type",
            "anthropic-version",
            "anthropic-beta",
            "content-encoding",
        ],
    }
}

/// Response headers that may be stored in an exchange and served on replay
/// (ADR 0005 item 2).
pub fn response_allow_list(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Anthropic => &[
            "content-type",
            "content-encoding",
            "request-id",
            "retry-after",
            "location",
        ],
    }
}

/// Hop-by-hop headers (RFC 9110 section 7.6.1) plus headers the proxy recomputes.
/// Never forwarded in either direction.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

/// Whether a header must not be forwarded as-is from client to upstream.
///
/// Besides hop-by-hop headers, `host` is dropped (the client resolves the upstream's) and
/// `accept-encoding` is dropped so the proxy can set `identity` instead. The test-ID
/// header (ADR 0006 item 10) is Retake's and never reaches the provider.
pub fn is_dropped_from_request(name: &str) -> bool {
    HOP_BY_HOP.contains(&name)
        || name == "host"
        || name == "accept-encoding"
        || name == crate::control::TEST_HEADER
}

/// Whether a header must not be copied from the upstream response to the client.
pub fn is_dropped_from_response(name: &str) -> bool {
    HOP_BY_HOP.contains(&name)
}

/// Keeps only the headers named in `allow`, in received order, lowercase.
/// Values that are not valid UTF-8 are dropped.
pub fn allow_listed(map: &HeaderMap, allow: &[&str]) -> Headers {
    map.iter()
        .filter(|(name, _)| allow.contains(&name.as_str()))
        .filter_map(|(name, value)| {
            let value = value.to_str().ok()?;
            Some((name.as_str().to_owned(), value.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn allow_list_drops_auth_and_unknown_headers() {
        let mut map = HeaderMap::new();
        map.insert("x-api-key", HeaderValue::from_static("sk-ant-secret"));
        map.insert("authorization", HeaderValue::from_static("Bearer secret"));
        map.insert("cookie", HeaderValue::from_static("a=b"));
        map.insert("user-agent", HeaderValue::from_static("sdk/1.0"));
        map.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        map.insert("content-type", HeaderValue::from_static("application/json"));

        let kept = allow_listed(&map, request_allow_list(Provider::Anthropic));
        let names: Vec<&str> = kept.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"anthropic-version"));
        assert!(names.contains(&"content-type"));
    }

    #[test]
    fn no_secret_header_is_allow_listed() {
        for list in [
            request_allow_list(Provider::Anthropic),
            response_allow_list(Provider::Anthropic),
        ] {
            for secret in ["x-api-key", "authorization", "cookie", "set-cookie"] {
                assert!(!list.contains(&secret), "{secret} must never be recorded");
            }
        }
    }

    #[test]
    fn request_forwarding_drops_host_and_encoding() {
        for name in ["host", "accept-encoding", "connection", "content-length"] {
            assert!(is_dropped_from_request(name));
        }
        for name in ["x-api-key", "anthropic-version", "content-type"] {
            assert!(!is_dropped_from_request(name));
        }
    }
}
