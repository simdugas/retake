//! The data passed between the proxy, the take store and the matcher.
//!
//! These types are deliberately plain: owned strings and bytes, no `http` crate types,
//! no serde. The proxy builds them, the take writer persists them, the take reader
//! rebuilds them and the matcher compares them. How they are serialized is the take
//! format's business (ADR 0001), not this module's.

use bytes::Bytes;
use std::time::Duration;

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

/// One response as it crossed the wire, minus non-allow-listed headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// Allow-listed response headers only (ADR 0005 item 2).
    pub headers: Headers,
    pub body: ResponseBody,
}

/// What followed the response headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseBody {
    /// A non-streamed body, as received from the provider. The proxy asks for an
    /// uncompressed body (`accept-encoding: identity`); a body compressed anyway with
    /// gzip, br or zstd is decoded first and its `content-encoding` dropped (ADR 0009
    /// item 10). Other encodings keep the header, and the writer withholds them.
    Full(Bytes),
    /// A server-sent event stream (ADR 0004).
    Stream(RecordedStream),
    /// A body Retake could not scan, withheld from the take (ADR 0005 item 9). Only a
    /// loaded take has these; replaying one answers `502 retake_withheld`.
    Withheld(crate::redact::body::Withheld),
}

impl ResponseBody {
    /// The full body, or `None` for a stream.
    pub fn full(&self) -> Option<&Bytes> {
        match self {
            ResponseBody::Full(bytes) => Some(bytes),
            ResponseBody::Stream(_) | ResponseBody::Withheld(_) => None,
        }
    }
}

/// A finished stream: its events in order and how it ended.
///
/// A stream that was still open when the recording ended has no [`StreamEnd`] and never
/// becomes a `RecordedStream`: the take reader drops it (ADR 0003 item 6, ADR 0006 item
/// 12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedStream {
    pub events: Vec<StreamEvent>,
    pub end: StreamEnd,
}

/// One server-sent event (ADR 0004 item 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamEvent {
    /// When the event was complete, from the moment the response headers arrived. Stored
    /// with millisecond precision.
    pub offset: Duration,
    /// The `event:` field, if any.
    pub event: Option<String>,
    /// The `id:` field, if the event had one.
    pub id: Option<String>,
    /// The `data:` lines joined with `\n`, exactly as received, if any. Parsing it into
    /// JSON for storage is the take writer's job, as for bodies.
    pub data: Option<String>,
}

/// How and when a stream ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamEnd {
    /// From the moment the response headers arrived.
    pub offset: Duration,
    pub outcome: StreamOutcome,
}

/// Why a stream ended.
///
/// The ADRs leave interrupted streams open (ADR 0004 follow-ups); this is the slice-2
/// representation, listed as an open question for the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamOutcome {
    /// The provider ended the response normally.
    Complete,
    /// The connection to the provider failed mid-stream. Replay serves the recorded
    /// events, then breaks the connection.
    UpstreamError,
    /// The client went away before the stream ended. Replay serves the recorded events,
    /// then breaks the connection. The last events may never have reached the client:
    /// the proxy only notices the client is gone when it next writes.
    ClientClosed,
}

/// A completed request/response pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub request: Request,
    pub response: Response,
}
