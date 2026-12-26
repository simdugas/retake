//! What each provider supplies: one [`ProviderSpec`] per [`Provider`], so the proxy, the
//! matcher, error classification and the commands never name a provider themselves.
//!
//! Each provider's spec and the functions it points to live in one submodule
//! ([`anthropic`], [`openai`]); adding a provider is a new submodule and a new arm in
//! [`Provider::spec`].

use crate::errors::ErrorClass;
use crate::exchange::Provider;
use crate::matcher::select::{Region, Regions};
use crate::resource::Endpoint;
use serde_json::Value;

pub mod anthropic;
pub mod openai;

/// Everything Retake needs to know about one provider's API.
#[derive(Debug)]
pub struct ProviderSpec {
    /// The proxy route prefix, without slashes (ADR 0006 item 1), and the `provider`
    /// value of take records (ADR 0001 item 4).
    pub prefix: &'static str,
    /// The name messages use, e.g. `Anthropic`.
    pub name: &'static str,
    /// The environment variable SDKs read their base URL from. The wrapped command gets
    /// it pointing at the proxy.
    pub base_url_env: &'static str,
    /// The environment variable SDKs read their API key from. Replay sets it to
    /// [`crate::app::REPLAY_PLACEHOLDER_KEY`] when it is unset.
    pub api_key_env: &'static str,
    /// Where `retake record` sends requests when nothing else is configured, in the form
    /// SDKs take it: ending in [`base_path`](Self::base_path).
    pub default_url: &'static str,
    /// The path SDK base URLs end in, which request paths start with: `""` for
    /// Anthropic, `"/v1"` for OpenAI. The proxy's base URL for the provider ends in it, and
    /// a record destination must end in it; it is stripped from the destination, so a
    /// request's stored path keeps it (`/v1/chat/completions`).
    pub base_path: &'static str,
    /// Request headers that may be stored in an exchange (ADR 0005 item 2). Auth headers
    /// and cookies are never on this list. `content-encoding` is kept so the take writer
    /// can tell a compressed body, which it withholds (ADR 0005 item 9). `retake.toml`
    /// can add more ([`crate::redact::policy::Policy`]).
    pub request_headers: &'static [&'static str],
    /// Response headers that may be stored in an exchange and served on replay (ADR 0005
    /// item 2).
    pub response_headers: &'static [&'static str],
    /// The response header with the provider's ID for the request, which `retake show`
    /// prints.
    pub request_id_header: &'static str,
    /// Request headers compared as unordered sets of comma-separated values (ADR 0007
    /// item 15).
    pub beta_headers: &'static [&'static str],
    /// API version headers: a difference is a warning and marks the take stale (ADR 0007
    /// item 14).
    pub version_headers: &'static [&'static str],
    /// Maps a request body onto the regions rules select (ADR 0008 item 5).
    pub regions: fn(&Value) -> Regions,
    /// The regions whose strings holding JSON are parsed before comparison (ADR 0008
    /// item 11).
    pub embedded_json_regions: &'static [Region],
    /// How a finished stream from this request path ends, or `None` when Retake knows no
    /// ending for it. A stream the provider closes before its ending counts as cut off by
    /// the provider (ADR 0003 item 4); its recorded outcome is unchanged (ADR 0004).
    pub stream_ending: fn(&str) -> Option<&'static StreamEnding>,
    /// The class of an error type (ADR 0003 item 4), from
    /// [`stream_error`](Self::stream_error) or [`body_error`](Self::body_error).
    pub error_class: fn(&str) -> ErrorClass,
    /// The error type of a stream event, given its `event` field and `data`, or `None`
    /// when the event is not an error.
    pub stream_error: fn(Option<&str>, Option<&str>) -> Option<String>,
    /// The error type in the JSON body of an error response, if it names one.
    pub body_error: fn(&Value) -> Option<String>,
    /// The JSON body of an error Retake itself returns on this provider's routes, in the
    /// provider's own shape, so SDKs raise their usual error.
    pub error_body: fn(&str, &str) -> Value,
    /// The server-side resources a recording may create, which `resource` records track
    /// and `retake reap` deletes (ADR 0003 item 9).
    pub resources: &'static [Endpoint],
    /// How `retake reap` authenticates, with the user's own credentials as the SDKs take
    /// them (decisions RR5, OA13): the first of these variables that is set and not
    /// empty.
    pub credentials: &'static [Credential],
    /// Headers `retake reap` sends with every request.
    pub reap_headers: &'static [(&'static str, &'static str)],
    /// Environment variables `retake reap` sends, when set, as the header named with
    /// them.
    pub env_headers: &'static [(&'static str, &'static str)],
}

/// The event that shows a stream is finished.
#[derive(Debug)]
pub struct StreamEnding {
    /// What messages say is missing from a stream without it, e.g. `[DONE]`.
    pub name: &'static str,
    /// Whether an event with this `data` is the ending.
    pub is_ending: fn(&str) -> bool,
}

/// One way to authenticate to a provider: an environment variable, sent in a header.
#[derive(Debug)]
pub struct Credential {
    pub env: &'static str,
    pub header: &'static str,
    /// Whether the value is sent as `Bearer <value>`.
    pub bearer: bool,
}

impl Provider {
    /// Every provider, in route-prefix order.
    pub const ALL: &[Provider] = &[Provider::Anthropic, Provider::OpenAi];

    /// What Retake knows about this provider.
    pub fn spec(self) -> &'static ProviderSpec {
        match self {
            Provider::Anthropic => &anthropic::SPEC,
            Provider::OpenAi => &openai::SPEC,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_are_unique_and_round_trip() {
        for &p in Provider::ALL {
            assert_eq!(Provider::from_prefix(p.prefix()), Some(p));
            let same = Provider::ALL.iter().filter(|q| q.prefix() == p.prefix());
            assert_eq!(same.count(), 1, "{}", p.prefix());
        }
        assert_eq!(Provider::from_prefix("_retake"), None);
    }

    #[test]
    fn no_secret_header_is_allow_listed() {
        for &p in Provider::ALL {
            let spec = p.spec();
            for list in [spec.request_headers, spec.response_headers] {
                for secret in ["x-api-key", "authorization", "cookie", "set-cookie"] {
                    assert!(
                        !list.contains(&secret),
                        "{}: {secret} must never be recorded",
                        spec.name
                    );
                }
            }
        }
    }
}
