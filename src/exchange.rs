//! The data passed between the proxy, the take store and the matcher.
//!
//! These types are deliberately plain: owned strings and bytes, no `http` crate types,
//! no serde. The proxy builds them, the take writer persists them, the take reader
//! rebuilds them and the matcher compares them. How they are serialized is the take
//! format's business (ADR 0001), not this module's.

use bytes::Bytes;

/// Which provider an exchange was sent to.
///
/// Requests reach the proxy under a Retake-owned prefix per provider (ADR 0006 item 1),
/// e.g. `/anthropic/v1/messages`. The prefix is stripped before the request is stored:
/// [`Request::path`] is the provider's own path (`/v1/messages`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    Anthropic,
}

impl Provider {
    /// The proxy route prefix for this provider, without slashes (`"anthropic"`).
    pub fn prefix(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
        }
    }

    /// Looks a provider up by its route prefix.
    pub fn from_prefix(prefix: &str) -> Option<Provider> {
        match prefix {
            "anthropic" => Some(Provider::Anthropic),
            _ => None,
        }
    }
}

/// Header name/value pairs, in the order they were received.
///
/// Names are lowercase ASCII. Only allow-listed headers ever appear here
/// (ADR 0005 item 2); see [`crate::headers`]. A name may repeat.
pub type Headers = Vec<(String, String)>;

/// Returns the first value of `name` (lowercase) in `headers`.
pub fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// One request as it crossed the wire, minus non-allow-listed headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub provider: Provider,
    /// Uppercase HTTP method, e.g. `"POST"`.
    pub method: String,
    /// Provider path with the Retake prefix removed, e.g. `"/v1/messages"`.
    pub path: String,
    /// Raw query string without the leading `?`, if any.
    pub query: Option<String>,
    /// Allow-listed request headers only (ADR 0005 item 2).
    pub headers: Headers,
    /// The body bytes exactly as received from the client (uncompressed; the proxy does
    /// not interpret them). Parsing into JSON for storage (ADR 0001 item 2) is the take
    /// writer's job; canonicalization for comparison is the matcher's.
    pub body: Bytes,
}

/// One non-streamed response as it crossed the wire, minus non-allow-listed headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// Allow-listed response headers only (ADR 0005 item 2).
    pub headers: Headers,
    /// The body bytes exactly as received from the provider. The proxy asks for an
    /// uncompressed body (`accept-encoding: identity`), and does not hand compressed or
    /// streamed responses to the writer in this slice.
    pub body: Bytes,
}

/// A completed request/response pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub request: Request,
    pub response: Response,
}
