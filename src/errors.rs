//! Errors caused by the recording environment (ADR 0003 item 4, ADR 0004 item 6).
//!
//! Every recorded exchange is classified when it completes:
//!
//! - *Account errors* (`401`, `402`, `403`) refuse the recording.
//! - *Transient errors* (`429`, every `5xx`, streams the provider cut off
//!   (`upstream_error`), and requests that failed to reach the provider) are dropped from
//!   the take when the same request (method, path, query and canonical body) is later
//!   retried successfully, and listed in the summary. If no successful retry follows, the
//!   recording is refused.
//! - Everything else is kept as recorded: other `4xx` (request errors a test may cover)
//!   and streams the client closed.
//! - A stream holding an `error` event (e.g. `overloaded_error` in a `200` stream) is
//!   classified by that error's type instead ([`error_type_class`]); the take keeps the
//!   event as it is.
//!
//! Superseded exchanges are not held in memory until their retry resolves: they are
//! appended as usual, and a `dropped` record is appended once the retry succeeds
//! ([`crate::take::TakeWriter::drop_exchange`]). Only the retry keys of unresolved
//! transient errors are kept in memory.
//!
//! A request that failed to reach the provider has no response, so nothing is written
//! for it: it is tracked in memory only ([`ErrorTracker::observe_unreached`]), and a
//! successful retry lists it in the summary without a `dropped` record.
//!
//! `--allow-errors` turns all of this off: the proxy then has no tracker.

use crate::exchange::{Request, StreamOutcome};
use crate::take::ExchangeId;
use std::sync::{Arc, Mutex};

pub type SharedErrors = Arc<Mutex<ErrorTracker>>;

/// How an exchange's outcome counts under ADR 0003 item 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// A successful response: resolves earlier transient errors of the same request.
    Success,
    /// Refuses the recording.
    Account,
    /// Dropped if retried successfully, otherwise refuses the recording.
    Transient,
    /// Kept as recorded, resolves nothing.
    Kept,
}

/// Classifies a response by status and, for streams, how the stream ended and the type of
/// its `error` event, if it has one ([`stream_error`]).
pub fn classify(
    status: u16,
    stream: Option<StreamOutcome>,
    error_type: Option<&str>,
) -> ErrorClass {
    // The error event decides, also when the client then closed the stream: the error
    // is what the provider answered.
    if let Some(kind) = error_type {
        return error_type_class(kind);
    }
    match (status, stream) {
        (_, Some(StreamOutcome::UpstreamError)) => ErrorClass::Transient,
        (401..=403, _) => ErrorClass::Account,
        (429 | 500..=599, _) => ErrorClass::Transient,
        // A stream the client gave up on is kept, but is no proof of a good retry.
        (_, Some(StreamOutcome::ClientClosed)) => ErrorClass::Kept,
        (0..=399, _) => ErrorClass::Success,
        _ => ErrorClass::Kept,
    }
}

/// The class of an `error` event inside a stream, by its error type (ADR 0003 item 4).
/// Types not listed are transient, like an error the provider has not documented yet.
pub fn error_type_class(kind: &str) -> ErrorClass {
    match kind {
        "authentication_error" | "permission_error" | "billing_error" => ErrorClass::Account,
        "invalid_request_error" | "not_found_error" | "request_too_large" => ErrorClass::Kept,
        _ => ErrorClass::Transient,
    }
}

/// The error type of a stream event that is an `error` event (`event: error`, or data
/// with `"type": "error"`): its `error.type`, or `"unknown"` when it has none.
pub fn stream_error(event: Option<&str>, data: Option<&str>) -> Option<String> {
    let value = data.and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok());
    let typed = value.as_ref().and_then(|v| v.get("type")?.as_str()) == Some("error");
    if event != Some("error") && !typed {
        return None;
    }
    let kind = value
        .as_ref()
        .and_then(|v| v.get("error")?.get("type")?.as_str())
        .unwrap_or("unknown");
    Some(kind.to_owned())
}

/// Of two error types seen in one stream, the one that decides its class: an account
/// error over a transient one over a kept one; the first on a tie.
pub fn worse_error(seen: Option<String>, new: String) -> String {
    let rank = |k: &str| match error_type_class(k) {
        ErrorClass::Account => 2,
        ErrorClass::Transient => 1,
        _ => 0,
    };
    match seen {
        Some(old) if rank(&old) >= rank(&new) => old,
        _ => new,
    }
}

/// An error a test expects (`expect_errors` in `test/begin`, ADR 0006 item 7): a status
/// such as `429`, or an error type of an `error` event in a stream such as
/// `"overloaded_error"`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(untagged)]
pub enum ExpectedError {
    Status(u16),
    Type(String),
}

/// What makes two requests "the same request" for retries: method, path, query and the
/// canonical body (JSON parsed and re-serialized with sorted keys; other bodies as-is).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryKey {
    method: String,
    path: String,
    query: Option<String>,
    body: Vec<u8>,
}

impl RetryKey {
    pub fn of(request: &Request) -> RetryKey {
        let body = serde_json::from_slice::<serde_json::Value>(&request.body)
            .ok()
            .and_then(|v| serde_json::to_vec(&v).ok())
            .unwrap_or_else(|| request.body.to_vec());
        RetryKey {
            method: request.method.clone(),
            path: request.path.clone(),
            query: request.query.clone(),
            body,
        }
    }
}

/// A completed exchange, as the tracker sees it.
#[derive(Debug, Clone)]
pub struct Observed {
    pub id: ExchangeId,
    pub key: RetryKey,
    pub class: ErrorClass,
    /// The response status, so statuses a test expects (`expect_errors`) are kept.
    pub status: u16,
    /// The type of the stream's `error` event, which `expect_errors` can name instead.
    pub error_type: Option<String>,
    /// For messages, e.g. `#2 POST /v1/messages (529)`.
    pub what: String,
}

#[derive(Debug)]
struct Pending {
    /// `None` for a request that never reached the provider and so is not in the take.
    id: Option<ExchangeId>,
    key: RetryKey,
    what: String,
}

/// Tracks a recording's errors until the end of the run.
#[derive(Debug, Default)]
pub struct ErrorTracker {
    pending: Vec<Pending>,
    account: Vec<String>,
    dropped: Vec<String>,
    /// Errors kept as recorded (`expect_errors` in `test/begin`, ADR 0006 item 7).
    expected: Vec<ExpectedError>,
}

/// The tracker's conclusion at the end of the run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    /// One line per exchange dropped because a retry superseded it.
    pub dropped: Vec<String>,
    /// Why the recording is refused; empty when it is not.
    pub refusals: Vec<String>,
}

impl ErrorTracker {
    pub fn new() -> ErrorTracker {
        ErrorTracker::default()
    }

    /// A tracker that keeps the `expected` errors as recorded, like `--allow-errors` does
    /// for every error (ADR 0003 item 4).
    pub fn expecting(expected: Vec<ExpectedError>) -> ErrorTracker {
        ErrorTracker {
            expected,
            ..ErrorTracker::default()
        }
    }

    /// Whether the test expects `exchange`'s error: an `error` event in a stream by its
    /// type, any other error by its status.
    fn expects(&self, exchange: &Observed) -> bool {
        self.expected
            .iter()
            .any(|e| match (e, &exchange.error_type) {
                (ExpectedError::Type(want), Some(kind)) => want == kind,
                (ExpectedError::Status(want), None) => *want == exchange.status,
                _ => false,
            })
    }

    /// Records a completed exchange. Returns the earlier transient errors it supersedes,
    /// which the caller marks dropped in the take.
    pub fn observe(&mut self, exchange: Observed) -> Vec<ExchangeId> {
        let class = match exchange.class {
            ErrorClass::Account | ErrorClass::Transient if self.expects(&exchange) => {
                ErrorClass::Kept
            }
            class => class,
        };
        match class {
            ErrorClass::Success => {
                let (resolved, still): (Vec<Pending>, Vec<Pending>) =
                    std::mem::take(&mut self.pending)
                        .into_iter()
                        .partition(|p| p.key == exchange.key);
                self.pending = still;
                let retry = exchange.id.0;
                resolved
                    .into_iter()
                    .filter_map(|p| {
                        self.dropped
                            .push(format!("{} (superseded by retry #{retry})", p.what));
                        p.id
                    })
                    .collect()
            }
            ErrorClass::Account => {
                self.account.push(exchange.what);
                Vec::new()
            }
            ErrorClass::Transient => {
                self.pending.push(Pending {
                    id: Some(exchange.id),
                    key: exchange.key,
                    what: exchange.what,
                });
                Vec::new()
            }
            ErrorClass::Kept => Vec::new(),
        }
    }

    /// Records a request that failed to reach the provider (connection, DNS or TLS
    /// failure, or the connection dropped before a complete response): a transient error
    /// with nothing in the take.
    pub fn observe_unreached(&mut self, key: RetryKey, what: String) {
        self.pending.push(Pending {
            id: None,
            key,
            what,
        });
    }

    pub fn verdict(&self) -> Verdict {
        let refusals = self
            .account
            .iter()
            .map(|w| format!("account error: {w}"))
            .chain(
                self.pending
                    .iter()
                    .map(|p| format!("transient error not retried successfully: {}", p.what)),
            )
            .collect();
        Verdict {
            dropped: self.dropped.clone(),
            refusals,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::Provider;
    use bytes::Bytes;

    fn request(body: &str) -> Request {
        Request {
            provider: Provider::Anthropic,
            method: "POST".into(),
            path: "/v1/messages".into(),
            query: None,
            headers: vec![],
            body: Bytes::from(body.to_owned()),
        }
    }

    fn observed(id: usize, body: &str, class: ErrorClass) -> Observed {
        Observed {
            id: ExchangeId(id),
            key: RetryKey::of(&request(body)),
            class,
            status: match class {
                ErrorClass::Account => 401,
                ErrorClass::Transient => 529,
                ErrorClass::Success => 200,
                ErrorClass::Kept => 400,
            },
            error_type: None,
            what: format!("#{id}"),
        }
    }

    #[test]
    fn classifies_statuses_and_stream_outcomes() {
        use ErrorClass::*;
        use StreamOutcome::*;
        for (status, stream, want) in [
            (200, None, Success),
            (200, Some(Complete), Success),
            (200, Some(UpstreamError), Transient),
            (200, Some(ClientClosed), Kept),
            (401, None, Account),
            (402, None, Account),
            (403, None, Account),
            (429, None, Transient),
            (500, None, Transient),
            (529, None, Transient),
            (400, None, Kept),
            (404, None, Kept),
            (413, None, Kept),
            (501, None, Transient),
            (502, None, Transient),
            (503, None, Transient),
            (504, None, Transient),
            (599, None, Transient),
            (600, None, Kept),
        ] {
            assert_eq!(classify(status, stream, None), want, "{status} {stream:?}");
        }
    }

    #[test]
    fn classifies_error_events_by_type() {
        use ErrorClass::*;
        use StreamOutcome::*;
        for (kind, want) in [
            ("overloaded_error", Transient),
            ("api_error", Transient),
            ("rate_limit_error", Transient),
            ("unknown", Transient),
            ("authentication_error", Account),
            ("permission_error", Account),
            ("billing_error", Account),
            ("invalid_request_error", Kept),
            ("not_found_error", Kept),
            ("request_too_large", Kept),
        ] {
            for outcome in [Complete, UpstreamError, ClientClosed] {
                assert_eq!(classify(200, Some(outcome), Some(kind)), want, "{kind}");
            }
        }
        let e = |event, data| stream_error(event, data);
        let overloaded = r#"{"type":"error","error":{"type":"overloaded_error"}}"#;
        assert_eq!(
            e(Some("error"), Some(overloaded)).as_deref(),
            Some("overloaded_error")
        );
        assert_eq!(
            e(None, Some(overloaded)).as_deref(),
            Some("overloaded_error")
        );
        assert_eq!(e(Some("error"), Some("oops")).as_deref(), Some("unknown"));
        assert_eq!(e(Some("ping"), Some(r#"{"type":"ping"}"#)), None);
        assert_eq!(e(None, None), None);
        assert_eq!(worse_error(None, "api_error".into()), "api_error");
        assert_eq!(
            worse_error(Some("invalid_request_error".into()), "api_error".into()),
            "api_error"
        );
        assert_eq!(
            worse_error(Some("billing_error".into()), "api_error".into()),
            "billing_error"
        );
    }

    #[test]
    fn retry_key_uses_canonical_json() {
        assert_eq!(
            RetryKey::of(&request(r#"{"a":1,"b":[2]}"#)),
            RetryKey::of(&request(r#"{ "b": [2], "a": 1 }"#))
        );
        assert_ne!(
            RetryKey::of(&request(r#"{"a":1}"#)),
            RetryKey::of(&request(r#"{"a":2}"#))
        );
        let mut other_path = request(r#"{"a":1}"#);
        other_path.path = "/v1/messages/count_tokens".into();
        assert_ne!(
            RetryKey::of(&other_path),
            RetryKey::of(&request(r#"{"a":1}"#))
        );
    }

    #[test]
    fn successful_retry_drops_transient_errors_of_the_same_request() {
        let mut t = ErrorTracker::new();
        assert!(
            t.observe(observed(0, r#"{"a":1}"#, ErrorClass::Transient))
                .is_empty()
        );
        assert!(
            t.observe(observed(1, r#"{"a":2}"#, ErrorClass::Transient))
                .is_empty()
        );
        assert!(
            t.observe(observed(2, r#"{"a":1}"#, ErrorClass::Transient))
                .is_empty()
        );
        assert!(
            t.observe(observed(3, r#"{"a":1}"#, ErrorClass::Kept))
                .is_empty()
        );
        assert_eq!(
            t.observe(observed(4, r#"{"a":1}"#, ErrorClass::Success)),
            vec![ExchangeId(0), ExchangeId(2)]
        );
        let v = t.verdict();
        assert_eq!(
            v.dropped,
            ["#0 (superseded by retry #4)", "#2 (superseded by retry #4)"]
        );
        assert_eq!(v.refusals, ["transient error not retried successfully: #1"]);
        assert!(
            t.observe(observed(5, r#"{"a":2}"#, ErrorClass::Success))
                .len()
                == 1
        );
        assert!(t.verdict().refusals.is_empty());
    }

    #[test]
    fn unreached_requests_are_transient_with_nothing_to_drop() {
        let mut t = ErrorTracker::new();
        t.observe_unreached(RetryKey::of(&request(r#"{"a":1}"#)), "POST x".into());
        t.observe_unreached(RetryKey::of(&request(r#"{"a":2}"#)), "POST y".into());
        assert_eq!(
            t.verdict().refusals,
            [
                "transient error not retried successfully: POST x",
                "transient error not retried successfully: POST y"
            ]
        );
        assert!(
            t.observe(observed(0, r#"{"a":1}"#, ErrorClass::Success))
                .is_empty(),
            "nothing in the take to mark dropped"
        );
        let v = t.verdict();
        assert_eq!(v.dropped, ["POST x (superseded by retry #0)"]);
        assert_eq!(
            v.refusals,
            ["transient error not retried successfully: POST y"]
        );
    }

    #[test]
    fn account_errors_refuse() {
        let mut t = ErrorTracker::new();
        t.observe(observed(0, "{}", ErrorClass::Account));
        t.observe(observed(1, "{}", ErrorClass::Success));
        assert_eq!(t.verdict().refusals, ["account error: #0"]);
    }

    #[test]
    fn expected_statuses_are_kept() {
        use ExpectedError::Status;
        let mut t = ErrorTracker::expecting(vec![Status(529), Status(401)]);
        t.observe(observed(0, "{}", ErrorClass::Transient));
        t.observe(observed(1, "{}", ErrorClass::Account));
        assert_eq!(t.verdict(), Verdict::default());
        let mut t = ErrorTracker::expecting(vec![Status(429)]);
        t.observe(observed(0, "{}", ErrorClass::Transient));
        assert_eq!(t.verdict().refusals.len(), 1, "529 is not expected");
    }

    #[test]
    fn expected_error_types_are_kept() {
        let expected: Vec<ExpectedError> =
            serde_json::from_str(r#"[529, "overloaded_error"]"#).unwrap();
        let in_band = |id, kind: &str| Observed {
            status: 200,
            error_type: Some(kind.to_owned()),
            ..observed(id, "{}", ErrorClass::Transient)
        };
        let mut t = ErrorTracker::expecting(expected);
        t.observe(observed(0, "{}", ErrorClass::Transient));
        t.observe(in_band(1, "overloaded_error"));
        assert_eq!(t.verdict(), Verdict::default());
        t.observe(in_band(2, "api_error"));
        assert_eq!(
            t.verdict().refusals,
            ["transient error not retried successfully: #2"]
        );
        let mut t = ErrorTracker::expecting(vec![ExpectedError::Status(200)]);
        t.observe(in_band(0, "overloaded_error"));
        assert_eq!(
            t.verdict().refusals.len(),
            1,
            "an error event is named by type"
        );
    }
}
