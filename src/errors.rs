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

/// Classifies a response by status and, for streams, how the stream ended.
pub fn classify(status: u16, stream: Option<StreamOutcome>) -> ErrorClass {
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
    /// Statuses kept as recorded (`expect_errors` in `test/begin`, ADR 0006 item 7).
    expected: Vec<u16>,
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

    /// A tracker that keeps responses with any of `statuses` as recorded, like
    /// `--allow-errors` does for every status (ADR 0003 item 4).
    pub fn expecting(statuses: Vec<u16>) -> ErrorTracker {
        ErrorTracker {
            expected: statuses,
            ..ErrorTracker::default()
        }
    }

    /// Records a completed exchange. Returns the earlier transient errors it supersedes,
    /// which the caller marks dropped in the take.
    pub fn observe(&mut self, exchange: Observed) -> Vec<ExchangeId> {
        let class = match exchange.class {
            ErrorClass::Account | ErrorClass::Transient
                if self.expected.contains(&exchange.status) =>
            {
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
            assert_eq!(classify(status, stream), want, "{status} {stream:?}");
        }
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
        let mut t = ErrorTracker::expecting(vec![529, 401]);
        t.observe(observed(0, "{}", ErrorClass::Transient));
        t.observe(observed(1, "{}", ErrorClass::Account));
        assert_eq!(t.verdict(), Verdict::default());
        let mut t = ErrorTracker::expecting(vec![429]);
        t.observe(observed(0, "{}", ErrorClass::Transient));
        assert_eq!(t.verdict().refusals.len(), 1, "529 is not expected");
    }
}
