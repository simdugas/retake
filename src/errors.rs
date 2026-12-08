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
//! - An error's type, from an `error` event in a stream ([`stream_error`]) or from the
//!   JSON body of a non-streamed error response ([`body_error`]), is classified with one
//!   table ([`error_type_class`]) and combined with the status's class: the more severe
//!   wins, so a type can make the class stricter, never milder (`400` with
//!   `billing_error` is an account error, `401` with `invalid_request_error` stays one).
//!   Message text is never matched. The take keeps the response as it is.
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
//! `--allow-errors` turns all of this off: every error is kept as recorded
//! ([`ErrorTracker::keeping_all`]).
//!
//! Errors kept on purpose, by `expect_errors` or `--allow-errors`, are listed in the take's
//! footer ([`Verdict::kept`]), so `retake check` does not warn about them.

use crate::exchange::{Request, StreamOutcome};
use crate::take::ExchangeId;
use std::sync::{Arc, Mutex};

pub type SharedErrors = Arc<Mutex<ErrorTracker>>;

/// How an exchange's outcome counts under ADR 0003 item 4. Ordered by severity: a later
/// variant is more severe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ErrorClass {
    /// A successful response: resolves earlier transient errors of the same request.
    Success,
    /// Kept as recorded, resolves nothing.
    Kept,
    /// Dropped if retried successfully, otherwise refuses the recording.
    Transient,
    /// Refuses the recording.
    Account,
}

impl ErrorClass {
    /// The class as messages name it, e.g. "an account error".
    pub fn described(self) -> &'static str {
        match self {
            ErrorClass::Success => "a success",
            ErrorClass::Kept => "a request error",
            ErrorClass::Transient => "a transient error",
            ErrorClass::Account => "an account error",
        }
    }
}

/// Classifies a response by status and, for streams, how the stream ended, and by the
/// type of its error, if it has one: an `error` event in a stream ([`stream_error`]) or a
/// non-streamed error body ([`body_error`]).
pub fn classify(
    status: u16,
    stream: Option<StreamOutcome>,
    error_type: Option<&str>,
) -> ErrorClass {
    let by_status = status_class(status);
    match (error_type, stream) {
        (Some(kind), _) => by_status.max(error_type_class(kind)),
        (None, Some(outcome)) => by_status.max(stream_class(outcome)),
        (None, None) => by_status,
    }
}

fn status_class(status: u16) -> ErrorClass {
    match status {
        401..=403 => ErrorClass::Account,
        429 | 500..=599 => ErrorClass::Transient,
        0..=399 => ErrorClass::Success,
        _ => ErrorClass::Kept,
    }
}

fn stream_class(outcome: StreamOutcome) -> ErrorClass {
    match outcome {
        StreamOutcome::Complete => ErrorClass::Success,
        StreamOutcome::ClientClosed => ErrorClass::Kept,
        StreamOutcome::UpstreamError => ErrorClass::Transient,
    }
}

/// The class of an error type, from an `error` event inside a stream or a non-streamed
/// error body (ADR 0003 item 4). Types not listed are transient, like an error the
/// provider has not documented yet.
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

/// The error type of a non-streamed error response (status `400` or above): its JSON
/// body's `error.type`, or `None` when the body is not JSON or has none, so the status
/// alone decides.
pub fn body_error(status: u16, body: &[u8]) -> Option<String> {
    if status < 400 {
        return None;
    }
    let value = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    Some(value.get("error")?.get("type")?.as_str()?.to_owned())
}

/// Of two error types seen in one stream, the one that decides its class: an account
/// error over a transient one over a kept one; the first on a tie.
pub fn worse_error(seen: Option<String>, new: String) -> String {
    match seen {
        Some(old) if error_type_class(&old) >= error_type_class(&new) => old,
        _ => new,
    }
}

/// An error a test expects (`expect_errors` in `test/begin`, ADR 0006 item 7): a status
/// such as `429`, or an error type such as `"overloaded_error"`, of an `error` event in a
/// stream or of a non-streamed error body.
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
    /// The error's type, from the stream's `error` event or the non-streamed body, which
    /// `expect_errors` can name instead.
    pub error_type: Option<String>,
    /// Whether the response was streamed: an `error` event in a stream is named by its
    /// type only, since its status (`200`) says nothing about it.
    pub streamed: bool,
    /// For messages, e.g. `#2 POST /v1/messages (529)`.
    pub what: String,
}

#[derive(Debug)]
enum InTake {
    Recorded(ExchangeId),
    Unreached,
}

#[derive(Debug)]
struct Pending {
    in_take: InTake,
    key: RetryKey,
    what: String,
}

/// Tracks a recording's errors until the end of the run.
#[derive(Debug, Default)]
pub struct ErrorTracker {
    pending: Vec<Pending>,
    account: Vec<String>,
    dropped: Vec<String>,
    expected: Vec<ExpectedError>,
    keep_all: bool,
    kept: Vec<ExchangeId>,
}

/// The tracker's conclusion at the end of the run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verdict {
    /// One line per exchange dropped because a retry superseded it.
    pub dropped: Vec<String>,
    /// Why the recording is refused; empty when it is not.
    pub refusals: Vec<String>,
    /// The account or transient errors kept because the test expected them or the run
    /// allowed every error, in recorded order.
    pub kept: Vec<ExchangeId>,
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

    /// A tracker that keeps every error as recorded (`--allow-errors`), listing the
    /// account and transient ones in [`Verdict::kept`].
    pub fn keeping_all() -> ErrorTracker {
        ErrorTracker {
            keep_all: true,
            ..ErrorTracker::default()
        }
    }

    fn expects(&self, exchange: &Observed) -> bool {
        if self.keep_all {
            return true;
        }
        let in_stream = exchange.streamed && exchange.error_type.is_some();
        self.expected.iter().any(|e| match e {
            ExpectedError::Type(want) => exchange.error_type.as_ref() == Some(want),
            ExpectedError::Status(want) => !in_stream && *want == exchange.status,
        })
    }

    /// Records a completed exchange. Returns the earlier transient errors it supersedes,
    /// which the caller marks dropped in the take.
    pub fn observe(&mut self, exchange: Observed) -> Vec<ExchangeId> {
        let class = match exchange.class {
            ErrorClass::Account | ErrorClass::Transient if self.expects(&exchange) => {
                self.kept.push(exchange.id);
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
                        match p.in_take {
                            InTake::Recorded(id) => Some(id),
                            InTake::Unreached => None,
                        }
                    })
                    .collect()
            }
            ErrorClass::Account => {
                self.account.push(exchange.what);
                Vec::new()
            }
            ErrorClass::Transient => {
                self.pending.push(Pending {
                    in_take: InTake::Recorded(exchange.id),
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
        if self.keep_all {
            return;
        }
        self.pending.push(Pending {
            in_take: InTake::Unreached,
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
        let mut kept = self.kept.clone();
        kept.sort_unstable();
        Verdict {
            dropped: self.dropped.clone(),
            refusals,
            kept,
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
            streamed: false,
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
            (401, Some(UpstreamError), Account),
            (401, Some(ClientClosed), Account),
            (429, Some(ClientClosed), Transient),
            (404, Some(ClientClosed), Kept),
            (404, Some(UpstreamError), Transient),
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
    fn body_error_types_combine_with_the_status_by_severity() {
        use ErrorClass::*;
        for (status, kind, want) in [
            (400, "billing_error", Account),
            (400, "overloaded_error", Transient),
            (400, "invalid_request_error", Kept),
            (401, "invalid_request_error", Account),
            (401, "overloaded_error", Account),
            (402, "billing_error", Account),
            (429, "invalid_request_error", Transient),
            (429, "permission_error", Account),
            (529, "overloaded_error", Transient),
            (500, "not_found_error", Transient),
            (404, "not_found_error", Kept),
            (413, "request_too_large", Kept),
        ] {
            assert_eq!(classify(status, None, Some(kind)), want, "{status} {kind}");
        }
        let typed = |kind: &str| format!(r#"{{"type":"error","error":{{"type":"{kind}"}}}}"#);
        assert_eq!(
            body_error(400, typed("billing_error").as_bytes()).as_deref(),
            Some("billing_error")
        );
        assert_eq!(body_error(399, typed("billing_error").as_bytes()), None);
        assert_eq!(body_error(200, typed("billing_error").as_bytes()), None);
        assert_eq!(body_error(400, b"billing_error"), None, "not JSON");
        assert_eq!(body_error(400, br#"{"error":{"message":"x"}}"#), None);
        assert_eq!(body_error(400, br#"{"error":"billing_error"}"#), None);
        assert_eq!(body_error(400, br#"{"error":{"type":1}}"#), None);
    }

    #[test]
    fn expected_error_types_keep_body_errors_and_statuses_still_work() {
        use ExpectedError::{Status, Type};
        let body = |id, status, kind: &str, class| Observed {
            status,
            error_type: Some(kind.to_owned()),
            ..observed(id, "{}", class)
        };
        for expected in [vec![Type("overloaded_error".into())], vec![Status(529)]] {
            let mut t = ErrorTracker::expecting(expected.clone());
            t.observe(body(0, 529, "overloaded_error", ErrorClass::Transient));
            assert_eq!(t.verdict(), kept(&[0]), "{expected:?}");
        }
        let mut t = ErrorTracker::expecting(vec![Type("billing_error".into())]);
        t.observe(body(0, 400, "billing_error", ErrorClass::Account));
        t.observe(body(1, 402, "billing_error", ErrorClass::Account));
        assert_eq!(t.verdict(), kept(&[0, 1]));
        let mut t = ErrorTracker::expecting(vec![Type("api_error".into())]);
        t.observe(body(0, 529, "overloaded_error", ErrorClass::Transient));
        assert_eq!(t.verdict().refusals.len(), 1);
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

    fn kept(ids: &[usize]) -> Verdict {
        Verdict {
            kept: ids.iter().copied().map(ExchangeId).collect(),
            ..Verdict::default()
        }
    }

    #[test]
    fn keeping_all_keeps_every_error_and_lists_the_account_and_transient_ones() {
        let mut t = ErrorTracker::keeping_all();
        t.observe(observed(0, "{}", ErrorClass::Account));
        t.observe(observed(1, "{}", ErrorClass::Transient));
        t.observe(observed(2, "{}", ErrorClass::Kept));
        t.observe_unreached(RetryKey::of(&request("{}")), "unreached".into());
        t.observe(observed(3, "{}", ErrorClass::Success));
        assert_eq!(t.verdict(), kept(&[0, 1]));
    }

    #[test]
    fn errors_resolved_or_refused_are_not_listed_as_kept() {
        let mut t = ErrorTracker::expecting(vec![ExpectedError::Status(401)]);
        t.observe(observed(0, "{\"a\":1}", ErrorClass::Transient));
        t.observe(observed(1, "{\"a\":1}", ErrorClass::Success));
        t.observe(observed(2, "{}", ErrorClass::Kept));
        assert_eq!(t.verdict().kept, []);
    }

    #[test]
    fn expected_statuses_are_kept() {
        use ExpectedError::Status;
        let mut t = ErrorTracker::expecting(vec![Status(529), Status(401)]);
        t.observe(observed(0, "{}", ErrorClass::Transient));
        t.observe(observed(1, "{}", ErrorClass::Account));
        assert_eq!(t.verdict(), kept(&[0, 1]));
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
            streamed: true,
            ..observed(id, "{}", ErrorClass::Transient)
        };
        let mut t = ErrorTracker::expecting(expected);
        t.observe(observed(0, "{}", ErrorClass::Transient));
        t.observe(in_band(1, "overloaded_error"));
        assert_eq!(t.verdict(), kept(&[0, 1]));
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
