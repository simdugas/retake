//! Content matcher (ADR 0007).
//!
//! Every request, recorded or incoming, goes through `prepare` into a `Prepared`
//! form; two requests match when their prepared `Key`s are equal. The body passes
//! through a [`Normalizer`] on both sides first: today that is [`NoRules`] (canonical JSON
//! equality only), and ADR 0008's five-step pipeline (item 15) plugs in there later.
//!
//! Redaction (ADR 0005) comes before that. The take holds placeholders where the
//! recording saw secrets, and withheld hashes where it saw content it could not scan, but
//! the client sends the real values again. So:
//!
//! 1. The incoming request is put in stored form by the same [`Policy`] the recording
//!    used: unscannable bodies and base64 blocks become hashes (using the take's
//!    `--allow-unscanned` ranges), secrets become placeholders.
//! 2. Both sides are renumbered ([`normalize_json`]): every distinct secret or
//!    placeholder of a pattern becomes `<redacted:NAME:N>`, numbered by first appearance
//!    in canonical order within the request. This is ADR 0008's placeholder numbering
//!    (items 3 and 15), with redaction as a built-in rule: which values are equal still
//!    counts, what they are does not. The recording's numbers (per take) and the
//!    incoming request's (per request) therefore never need to agree.

use super::{Matched, Matcher, MatcherReport, NoMatch, NoMatchKind};
use crate::exchange::{Exchange, Headers, Request, Response};
use crate::redact::body::MediaRange;
use crate::redact::policy::Policy;
use crate::redact::{Numbering, Placeholders, normalize_json};
use crate::take::Take;
use crate::take::jsonl::request_bytes;
use bytes::Bytes;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::Arc;

/// Request headers compared as unordered sets of comma-separated values (ADR 0007
/// item 15).
const BETA_HEADERS: &[&str] = &["anthropic-beta"];
/// API version headers: a difference is a warning and marks the take stale (ADR 0007
/// item 14).
const VERSION_HEADERS: &[&str] = &["anthropic-version"];
// Transport headers (`accept`, `content-type`) are ignored (ADR 0007 item 13): they are
// simply never looked at.

/// Most body differences listed in a mismatch message.
const MAX_DIFF_LINES: usize = 20;
/// Longest value excerpt shown in a mismatch message.
const MAX_VALUE_CHARS: usize = 120;

/// Normalizes a JSON body before comparison. Applied identically to recorded and
/// incoming requests (ADR 0008 item 2). This is where ADR 0008's pipeline (structural
/// fixes, single-pass replacement, sorting unordered arrays, placeholder numbering) goes.
pub trait Normalizer: Send {
    fn normalize(&self, body: Value) -> Value;
}

/// No normalization rules: bodies must be equal as canonical JSON.
#[derive(Debug, Default)]
pub struct NoRules;

impl Normalizer for NoRules {
    fn normalize(&self, body: Value) -> Value {
        body
    }
}

/// A body in comparable form.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CanonicalBody {
    /// Parsed JSON. `serde_json::Value` objects are key-sorted maps, so equality ignores
    /// key order and whitespace (ADR 0001 item 2). Numbers compare by their original
    /// text (`arbitrary_precision`), so `1.0` and `1` differ.
    Json(Value),
    /// Anything that is not JSON, compared byte for byte.
    Raw(Bytes),
}

/// Everything that must be equal for a match (ADR 0007 item 4, 15).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    method: String,
    path: String,
    query: Option<String>,
    beta: BTreeSet<String>,
    /// User-added headers that count for matching (ADR 0007 item 16), as
    /// `name: value`, sorted.
    matched: Vec<String>,
    body: CanonicalBody,
}

/// A request ready for comparison.
#[derive(Debug, Clone)]
struct Prepared {
    key: Key,
    /// Values of version headers, compared for staleness only.
    versions: Vec<(String, String)>,
}

fn prepare(request: &Request, normalizer: &dyn Normalizer, policy: &Policy) -> Prepared {
    let patterns = &policy.patterns;
    let renumber = |text: &str| Numbering::default().text(patterns, text);
    let body = match serde_json::from_slice::<Value>(&request.body) {
        Ok(v) if !request.body.is_empty() => {
            CanonicalBody::Json(normalizer.normalize(normalize_json(patterns, v)))
        }
        _ => match std::str::from_utf8(&request.body).ok().and_then(renumber) {
            Some(text) => CanonicalBody::Raw(Bytes::from(text)),
            None => CanonicalBody::Raw(request.body.clone()),
        },
    };
    let headers: Headers = request
        .headers
        .iter()
        .map(|(n, v)| (n.clone(), renumber(v).unwrap_or_else(|| v.clone())))
        .collect();
    let match_headers = policy.match_headers();
    let mut matched: Vec<String> = headers
        .iter()
        .filter(|(n, _)| match_headers.contains(n))
        .map(|(n, v)| format!("{n}: {v}"))
        .collect();
    matched.sort();
    Prepared {
        key: Key {
            method: request.method.to_ascii_uppercase(),
            path: renumber(&request.path).unwrap_or_else(|| request.path.clone()),
            query: request
                .query
                .as_deref()
                .filter(|q| !q.is_empty())
                .map(|q| renumber(q).unwrap_or_else(|| q.to_owned())),
            beta: header_set(&headers, BETA_HEADERS),
            matched,
            body,
        },
        versions: request
            .headers
            .iter()
            .filter(|(n, _)| VERSION_HEADERS.contains(&n.as_str()))
            .cloned()
            .collect(),
    }
}

fn header_set(headers: &Headers, names: &[&str]) -> BTreeSet<String> {
    headers
        .iter()
        .filter(|(n, _)| names.contains(&n.as_str()))
        .flat_map(|(n, v)| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(move |s| format!("{n}: {s}"))
        })
        .collect()
}

struct Candidate {
    prepared: Prepared,
    response: Response,
    used: bool,
}

/// The matcher the `retake` binary uses.
pub struct ContentMatcher {
    candidates: Vec<Candidate>,
    normalizer: Box<dyn Normalizer>,
    policy: Arc<Policy>,
    /// The take's `--allow-unscanned` ranges: incoming requests are withheld as the
    /// recording withheld them.
    allow_unscanned: Vec<MediaRange>,
    /// `_main.take` / `_session.take`: unused exchanges warn instead of failing (ADR
    /// 0007 item 9).
    shared: bool,
    /// Distinct (header, recorded, sent) version differences seen (ADR 0007 item 14).
    stale: BTreeSet<(String, String, String)>,
}

impl ContentMatcher {
    /// A [`crate::matcher::MatcherCtor`] with no normalization rules beyond redaction,
    /// redacting with `policy`.
    pub fn ctor(policy: Arc<Policy>) -> crate::matcher::MatcherCtor {
        Arc::new(move |take| {
            Ok(Box::new(ContentMatcher::with_policy(
                take,
                Box::new(NoRules),
                Arc::clone(&policy),
            )) as Box<dyn Matcher>)
        })
    }

    /// With the built-in redaction patterns.
    pub fn new(take: Take, normalizer: Box<dyn Normalizer>) -> ContentMatcher {
        ContentMatcher::with_policy(take, normalizer, Arc::new(Policy::builtin()))
    }

    pub fn with_policy(
        take: Take,
        normalizer: Box<dyn Normalizer>,
        policy: Arc<Policy>,
    ) -> ContentMatcher {
        let shared = take.header.is_shared();
        let candidates = take
            .exchanges
            .into_iter()
            .map(|Exchange { request, response }| Candidate {
                prepared: prepare(&request, normalizer.as_ref(), &policy),
                response,
                used: false,
            })
            .collect();
        ContentMatcher {
            candidates,
            normalizer,
            policy,
            allow_unscanned: take.allow_unscanned,
            shared,
            stale: BTreeSet::new(),
        }
    }

    fn version_warnings(&mut self, recorded: &Prepared, sent: &Prepared) -> Vec<String> {
        let mut warnings = Vec::new();
        for name in VERSION_HEADERS {
            let get = |p: &Prepared| {
                p.versions
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| "(none)".to_owned())
            };
            let (r, s) = (get(recorded), get(sent));
            if r != s && self.stale.insert((name.to_string(), r.clone(), s.clone())) {
                warnings.push(format!(
                    "take is stale: recorded with {name} {r}, request sent {s}"
                ));
            }
        }
        warnings
    }

    /// ADR 0007 item 8: the unused candidate sharing the longest common message prefix
    /// with the request; ties go to the earliest recorded.
    fn closest(&self, request: &Prepared) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        for (i, c) in self.candidates.iter().enumerate().filter(|(_, c)| !c.used) {
            let shared = common_message_prefix(&c.prepared.key.body, &request.key.body);
            if best.is_none_or(|(_, n)| shared > n) {
                best = Some((i, shared));
            }
        }
        best
    }
}

impl Matcher for ContentMatcher {
    fn find(&mut self, request: &Request) -> Result<Matched, NoMatch> {
        let stored = self.policy.request(
            request,
            &self.allow_unscanned,
            &mut Placeholders::default(),
            &mut Vec::new(),
        );
        let incoming = Request {
            path: stored.path,
            query: stored.query,
            headers: stored.headers,
            body: request_bytes(&stored.body),
            ..request.clone()
        };
        let prepared = prepare(&incoming, self.normalizer.as_ref(), &self.policy);
        let mut matching = 0;
        let mut chosen = None;
        for (i, c) in self.candidates.iter().enumerate() {
            if c.prepared.key == prepared.key {
                matching += 1;
                if chosen.is_none() && !c.used {
                    chosen = Some(i); // earliest recorded first (ADR 0007 item 6)
                }
            }
        }

        if let Some(i) = chosen {
            self.candidates[i].used = true;
            let recorded = self.candidates[i].prepared.clone();
            let warnings = self.version_warnings(&recorded, &prepared);
            return Ok(Matched {
                response: self.candidates[i].response.clone(),
                warnings,
            });
        }

        if matching > 0 {
            return Err(NoMatch {
                kind: NoMatchKind::Exhausted,
                message: format!(
                    "{matching} recorded exchange(s) match this request and all were already \
                     served; the command made more identical calls than were recorded"
                ),
            });
        }

        let message = match self.closest(&prepared) {
            Some((i, shared)) => {
                describe_mismatch(i, shared, &self.candidates[i].prepared, &prepared)
            }
            None if self.candidates.is_empty() => "the take has no recorded exchanges".to_owned(),
            None => format!(
                "all {} recorded exchange(s) were already served",
                self.candidates.len()
            ),
        };
        Err(NoMatch {
            kind: NoMatchKind::Unmatched,
            message,
        })
    }

    fn finish(&mut self) -> MatcherReport {
        let unused: Vec<String> = self
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.used)
            .map(|(i, _)| format!("#{i}"))
            .collect();
        let mut report = MatcherReport::default();
        if !unused.is_empty() {
            let severity = if self.shared { "warning" } else { "error" };
            report.lines.push(format!(
                "{severity}: {} recorded exchange(s) were never requested: {}",
                unused.len(),
                unused.join(", ")
            ));
            report.failed = !self.shared;
        }
        for (name, recorded, sent) in &self.stale {
            report.lines.push(format!(
                "warning: take is stale ({name}: recorded {recorded}, sent {sent}); re-record it"
            ));
        }
        report
    }
}

fn messages(body: &CanonicalBody) -> &[Value] {
    match body {
        CanonicalBody::Json(v) => v
            .get("messages")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice),
        CanonicalBody::Raw(_) => &[],
    }
}

fn common_message_prefix(a: &CanonicalBody, b: &CanonicalBody) -> usize {
    messages(a)
        .iter()
        .zip(messages(b))
        .take_while(|(x, y)| x == y)
        .count()
}

fn describe_mismatch(index: usize, shared: usize, recorded: &Prepared, sent: &Prepared) -> String {
    let (r, s) = (&recorded.key, &sent.key);
    let mut out = format!(
        "closest recorded exchange is #{index} (first {shared} of {} message(s) identical); \
         it differs in:",
        messages(&s.body).len()
    );
    let mut field = |name: &str, a: String, b: String| {
        if a != b {
            let _ = write!(out, "\n  {name}: recorded {a}, request {b}");
        }
    };
    field("method", r.method.clone(), s.method.clone());
    field("path", r.path.clone(), s.path.clone());
    field("query", format!("{:?}", r.query), format!("{:?}", s.query));
    field(
        "beta headers",
        format!("{:?}", r.beta),
        format!("{:?}", s.beta),
    );
    field(
        "matched headers",
        format!("{:?}", r.matched),
        format!("{:?}", s.matched),
    );

    match (&r.body, &s.body) {
        (CanonicalBody::Json(a), CanonicalBody::Json(b)) => {
            let mut lines = Vec::new();
            diff_json(String::new(), a, b, &mut lines);
            let total = lines.len();
            for line in lines.into_iter().take(MAX_DIFF_LINES) {
                let _ = write!(out, "\n  body {line}");
            }
            if total > MAX_DIFF_LINES {
                let _ = write!(
                    out,
                    "\n  ... and {} more body difference(s)",
                    total - MAX_DIFF_LINES
                );
            }
        }
        (a, b) if a != b => {
            let _ = write!(
                out,
                "\n  body: recorded {}, request {}",
                show_body(a),
                show_body(b)
            );
        }
        _ => {}
    }
    out
}

fn show_body(body: &CanonicalBody) -> String {
    match body {
        CanonicalBody::Json(v) => excerpt(v),
        CanonicalBody::Raw(b) if b.is_empty() => "(empty)".to_owned(),
        CanonicalBody::Raw(b) => format!("{} non-JSON byte(s)", b.len()),
    }
}

/// Lists differences between two JSON values as `path: recorded X, request Y` lines.
fn diff_json(path: String, a: &Value, b: &Value, out: &mut Vec<String>) {
    let at = |p: &str| {
        if p.is_empty() {
            "(root)".to_owned()
        } else {
            p.to_owned()
        }
    };
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            for k in keys {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                match (x.get(k), y.get(k)) {
                    (Some(va), Some(vb)) => diff_json(p, va, vb, out),
                    (Some(va), None) => out.push(format!("{p}: only in recorded: {}", excerpt(va))),
                    (None, Some(vb)) => out.push(format!("{p}: only in request: {}", excerpt(vb))),
                    (None, None) => {}
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (va, vb)) in x.iter().zip(y).enumerate() {
                diff_json(format!("{path}[{i}]"), va, vb, out);
            }
            for (i, v) in x.iter().enumerate().skip(y.len()) {
                out.push(format!("{path}[{i}]: only in recorded: {}", excerpt(v)));
            }
            for (i, v) in y.iter().enumerate().skip(x.len()) {
                out.push(format!("{path}[{i}]: only in request: {}", excerpt(v)));
            }
        }
        _ if a != b => out.push(format!(
            "{}: recorded {}, request {}",
            at(&path),
            excerpt(a),
            excerpt(b)
        )),
        _ => {}
    }
}

fn excerpt(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() <= MAX_VALUE_CHARS {
        return s;
    }
    let cut: String = s.chars().take(MAX_VALUE_CHARS).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::{Provider, ResponseBody};
    use crate::take::TakeHeader;
    use std::time::SystemTime;

    fn request(body: &str, headers: &[(&str, &str)]) -> Request {
        Request {
            provider: Provider::Anthropic,
            method: "POST".into(),
            path: "/v1/messages".into(),
            query: None,
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            body: Bytes::from(body.to_owned()),
        }
    }

    fn response(id: &str) -> Response {
        Response {
            status: 200,
            headers: vec![],
            body: ResponseBody::Full(Bytes::from(format!(r#"{{"id":"{id}"}}"#))),
        }
    }

    fn take(test_id: Option<&str>, exchanges: Vec<(Request, &str)>) -> Take {
        Take {
            header: TakeHeader {
                recorded_at: SystemTime::now(),
                test_id: test_id.map(str::to_owned),
            },
            allow_unscanned: Vec::new(),
            footer: Some(crate::take::TakeFooter::run_exit(0)),
            unfinished_streams: 0,
            dropped_exchanges: 0,
            exchanges: exchanges
                .into_iter()
                .map(|(request, id)| Exchange {
                    request,
                    response: response(id),
                })
                .collect(),
        }
    }

    fn served(m: &mut ContentMatcher, req: &Request) -> String {
        let matched = m.find(req).expect("should match");
        let v: Value = serde_json::from_slice(matched.response.body.full().unwrap()).unwrap();
        v["id"].as_str().unwrap().to_owned()
    }

    const A: &str = r#"{"model":"m","messages":[{"role":"user","content":"a"}]}"#;
    const B: &str = r#"{"model":"m","messages":[{"role":"user","content":"b"}]}"#;

    #[test]
    fn matches_canonical_json_in_any_order() {
        let mut m = ContentMatcher::new(
            take(None, vec![(request(A, &[]), "1"), (request(B, &[]), "2")]),
            Box::new(NoRules),
        );
        let b_reordered = r#"{ "messages": [ {"content":"b","role":"user"} ], "model": "m" }"#;
        assert_eq!(served(&mut m, &request(b_reordered, &[])), "2");
        assert_eq!(served(&mut m, &request(A, &[])), "1");
        assert!(m.finish().lines.is_empty());
    }

    #[test]
    fn identical_requests_served_in_recorded_order_then_exhausted() {
        let mut m = ContentMatcher::new(
            take(
                None,
                vec![(request(A, &[]), "first"), (request(A, &[]), "second")],
            ),
            Box::new(NoRules),
        );
        assert_eq!(served(&mut m, &request(A, &[])), "first");
        assert_eq!(served(&mut m, &request(A, &[])), "second");
        let err = m.find(&request(A, &[])).unwrap_err();
        assert_eq!(err.kind, NoMatchKind::Exhausted);
        assert!(err.message.contains('2'), "{}", err.message);
    }

    #[test]
    fn method_path_and_query_must_match() {
        let mut m =
            ContentMatcher::new(take(None, vec![(request(A, &[]), "1")]), Box::new(NoRules));
        let mut other = request(A, &[]);
        other.query = Some("beta=true".into());
        assert_eq!(m.find(&other).unwrap_err().kind, NoMatchKind::Unmatched);
        let mut other = request(A, &[]);
        other.path = "/v1/complete".into();
        assert_eq!(m.find(&other).unwrap_err().kind, NoMatchKind::Unmatched);
    }

    #[test]
    fn header_rules() {
        let recorded = request(
            A,
            &[
                ("content-type", "application/json"),
                ("anthropic-version", "2023-06-01"),
                ("anthropic-beta", "a, b"),
            ],
        );
        let mut m = ContentMatcher::new(
            take(None, vec![(recorded.clone(), "1"), (recorded, "2")]),
            Box::new(NoRules),
        );

        // Transport header ignored, beta set unordered, version change only warns.
        let sent = request(
            A,
            &[
                ("accept", "text/plain"),
                ("anthropic-version", "2026-10-21"),
                ("anthropic-beta", "b,a"),
            ],
        );
        let matched = m.find(&sent).unwrap();
        assert_eq!(matched.warnings.len(), 1, "{:?}", matched.warnings);
        assert!(matched.warnings[0].contains("stale"));

        // Beta flags must match.
        let other_beta = request(A, &[("anthropic-beta", "a")]);
        let err = m.find(&other_beta).unwrap_err();
        assert_eq!(err.kind, NoMatchKind::Unmatched);
        assert!(err.message.contains("beta"), "{}", err.message);

        let report = m.finish();
        assert!(report.lines.iter().any(|l| l.contains("stale")));
    }

    #[test]
    fn mismatch_diffs_against_longest_common_prefix() {
        let two_turns = |last: &str| {
            format!(
                r#"{{"model":"m","messages":[{{"role":"user","content":"hi"}},{{"role":"assistant","content":"yo"}},{{"role":"user","content":"{last}"}}]}}"#
            )
        };
        let mut m = ContentMatcher::new(
            take(
                None,
                vec![
                    (request(A, &[]), "unrelated"),
                    (request(&two_turns("refund order 7"), &[]), "close"),
                ],
            ),
            Box::new(NoRules),
        );
        let err = m
            .find(&request(&two_turns("refund order 8"), &[]))
            .unwrap_err();
        assert_eq!(err.kind, NoMatchKind::Unmatched);
        assert!(err.message.contains("#1"), "{}", err.message);
        assert!(err.message.contains("first 2 of 3"), "{}", err.message);
        assert!(
            err.message.contains(
                "messages[2].content: recorded \"refund order 7\", request \"refund order 8\""
            ),
            "{}",
            err.message
        );
    }

    #[test]
    fn ties_go_to_earliest_recorded() {
        let mut m = ContentMatcher::new(
            take(None, vec![(request(A, &[]), "1"), (request(B, &[]), "2")]),
            Box::new(NoRules),
        );
        let c = r#"{"model":"m","messages":[{"role":"user","content":"c"}]}"#;
        let err = m.find(&request(c, &[])).unwrap_err();
        assert!(err.message.contains("#0"), "{}", err.message);
    }

    #[test]
    fn unused_exchanges_warn_in_shared_takes_and_fail_in_test_takes() {
        let mut shared =
            ContentMatcher::new(take(None, vec![(request(A, &[]), "1")]), Box::new(NoRules));
        let report = shared.finish();
        assert!(!report.failed);
        assert!(report.lines[0].starts_with("warning"), "{:?}", report.lines);

        let mut per_test = ContentMatcher::new(
            take(
                Some("tests/test_x.py::test_y"),
                vec![(request(A, &[]), "1")],
            ),
            Box::new(NoRules),
        );
        assert!(per_test.finish().failed);
    }

    #[test]
    fn normalizer_runs_on_both_sides() {
        struct DropModel;
        impl Normalizer for DropModel {
            fn normalize(&self, mut body: Value) -> Value {
                body["model"] = Value::from("<MODEL>");
                body
            }
        }
        let mut m = ContentMatcher::new(
            take(None, vec![(request(A, &[]), "1")]),
            Box::new(DropModel),
        );
        let other_model = A.replace(r#""model":"m""#, r#""model":"n""#);
        assert_eq!(served(&mut m, &request(&other_model, &[])), "1");
    }

    const KEY: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    const KEY2: &str = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

    #[test]
    fn recorded_placeholders_match_the_real_secret_sent_again() {
        let recorded = r#"{"messages":[{"role":"user","content":"use <redacted:github-token:2> then <redacted:github-token:1> and <redacted:github-token:2>"}]}"#;
        let mut m = ContentMatcher::new(
            take(None, vec![(request(recorded, &[]), "1")]),
            Box::new(NoRules),
        );
        let sent = format!(
            r#"{{"messages":[{{"role":"user","content":"use {KEY} then {KEY2} and {KEY}"}}]}}"#
        );
        // The same values in a different pattern of equality do not match.
        let wrong = format!(
            r#"{{"messages":[{{"role":"user","content":"use {KEY} then {KEY} and {KEY}"}}]}}"#
        );
        let err = m.find(&request(&wrong, &[])).unwrap_err();
        assert!(
            !err.message.contains(KEY),
            "secrets never appear in mismatch messages"
        );
        assert_eq!(served(&mut m, &request(&sent, &[])), "1");
    }

    #[test]
    fn withheld_base64_blocks_match_by_hash() {
        let block = |data: &str| {
            serde_json::json!({"messages": [{"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}}
            ]}]})
            .to_string()
        };
        let mut stored = serde_json::from_str::<Value>(&block("iVBORw0KGgo=")).unwrap();
        let source = &mut stored["messages"][0]["content"][0]["source"];
        let obj = source.as_object_mut().unwrap();
        obj.remove("data");
        obj.insert(
            "withheld".into(),
            crate::redact::body::sha256(b"iVBORw0KGgo=").into(),
        );
        obj.insert("bytes".into(), 12.into());
        let mut m = ContentMatcher::new(
            take(None, vec![(request(&stored.to_string(), &[]), "img")]),
            Box::new(NoRules),
        );
        assert!(m.find(&request(&block("AAAA"), &[])).is_err());
        assert_eq!(served(&mut m, &request(&block("iVBORw0KGgo="), &[])), "img");
    }

    #[test]
    fn user_headers_count_only_when_declared() {
        let config = crate::config::Config::parse(
            "[headers]\nrequest = [{ name = \"x-tenant\", match = true }, { name = \"x-trace\", match = false }]",
            None,
        )
        .unwrap();
        let policy = Arc::new(Policy::new(&config, None, Vec::new()));
        let recorded = request(A, &[("x-tenant", "acme"), ("x-trace", "1")]);
        let mut m = ContentMatcher::with_policy(
            take(None, vec![(recorded, "1")]),
            Box::new(NoRules),
            policy,
        );
        assert!(
            m.find(&request(A, &[("x-tenant", "other"), ("x-trace", "1")]))
                .is_err()
        );
        assert_eq!(
            served(
                &mut m,
                &request(A, &[("x-tenant", "acme"), ("x-trace", "2")])
            ),
            "1"
        );
    }
}
