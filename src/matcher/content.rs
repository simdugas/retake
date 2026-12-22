//! Content matcher (ADR 0007, 0008).
//!
//! Every request, recorded or incoming, goes through `prepare` into a `Prepared`
//! form; two requests match when their prepared `Key`s are the same. The JSON body goes
//! through the normalization [`Pipeline`] (ADR 0008 item 15) on both sides first, with
//! the rules that apply to the take's test (item 8).
//!
//! Redaction (ADR 0005) comes before that. The take holds placeholders where the
//! recording saw secrets, and withheld hashes where it saw content it could not scan, but
//! the client sends the real values again. So:
//!
//! 1. The incoming request is put in stored form by the same [`Policy`] the recording
//!    used: unscannable bodies and base64 blocks become hashes (using the take's
//!    `--allow-unscanned` ranges), secrets become placeholders.
//! 2. Both sides run through the pipeline, where redaction is one built-in rule (ADR
//!    0007 item 16a): every distinct secret or placeholder of a pattern becomes
//!    `<redacted:NAME:N>`, numbered with the other placeholders in canonical order within
//!    the request. Which values are equal still counts, what they are does not, so the
//!    recording's numbers (per take) and the incoming request's never need to agree.
//!    Paths, queries and matched headers are renumbered the same way, with redaction only.
//!
//! When a take is loaded, the guard (ADR 0008 item 16) refuses it if the rules make two
//! different recordings indistinguishable. Each match is counted as exact or as
//! depending on the rules without which it would fail (item 17); redaction is not counted,
//! so a match that differs only in redacted values is exact.

use super::pipeline::{self, Pipeline, RuleId};
use super::{MatchStats, Matched, Matcher, MatcherReport, NoMatch, NoMatchKind, Role};
use crate::escape;
use crate::exchange::{Exchange, Headers, Provider, Request, Response, ResponseBody};
use crate::redact::body::MediaRange;
use crate::redact::policy::Policy;
use crate::redact::{Numbering, Placeholders};
use crate::take::Take;
use crate::take::jsonl::request_bytes;
use bytes::Bytes;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::Arc;

// Beta and API version headers are the provider's (ADR 0007 items 14–15,
// [`crate::provider::ProviderSpec`]). Transport headers (`accept`, `content-type`) are ignored (ADR 0007 item 13): they are
// simply never looked at.

const MAX_DIFF_LINES: usize = 20;
const MAX_VALUE_CHARS: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
enum CanonicalBody {
    /// Parsed JSON, normalized by the rules ([`Pipeline`]). `serde_json::Value` objects
    /// are key-sorted maps, so equality ignores key order and whitespace (ADR 0001 item
    /// 2). Numbers compare by their original text (`arbitrary_precision`), so `1.0` and
    /// `1` differ unless a tolerance rule covers them.
    Json(Value),
    Raw(Bytes),
}

impl CanonicalBody {
    fn same(&self, other: &CanonicalBody) -> bool {
        match (self, other) {
            (CanonicalBody::Json(a), CanonicalBody::Json(b)) => pipeline::equal(a, b),
            (a, b) => a == b,
        }
    }
}

/// Everything that must be equal for a match (ADR 0007 item 4, 15).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    provider: Provider,
    method: String,
    path: String,
    query: Option<String>,
    beta: BTreeSet<String>,
    matched: Vec<String>,
    body: CanonicalBody,
}

impl Key {
    fn same(&self, other: &Key) -> bool {
        self.provider == other.provider
            && self.method == other.method
            && self.path == other.path
            && self.query == other.query
            && self.beta == other.beta
            && self.matched == other.matched
            && self.body.same(&other.body)
    }
}

#[derive(Debug, Clone)]
struct Prepared {
    key: Key,
    json_before_rules: Option<Value>,
    fired: BTreeSet<RuleId>,
    versions: Vec<(String, String)>,
}

impl Prepared {
    fn key_without(&self, pipeline: &Pipeline, rule: RuleId) -> Key {
        let mut key = self.key.clone();
        if let Some(json) = &self.json_before_rules {
            key.body =
                CanonicalBody::Json(pipeline.run(key.provider, json.clone(), Some(rule)).body);
        }
        key
    }
}

fn prepare(request: &Request, pipeline: &Pipeline, policy: &Policy) -> Prepared {
    let patterns = &policy.patterns;
    let renumber = |text: &str| Numbering::default().text(patterns, text);
    let (body, json_before_rules, fired) = match serde_json::from_slice::<Value>(&request.body) {
        Ok(v) if !request.body.is_empty() => {
            let n = pipeline.run(request.provider, v.clone(), None);
            (CanonicalBody::Json(n.body), Some(v), n.fired)
        }
        _ => {
            let body = match std::str::from_utf8(&request.body).ok().and_then(renumber) {
                Some(text) => CanonicalBody::Raw(Bytes::from(text)),
                None => CanonicalBody::Raw(request.body.clone()),
            };
            (body, None, BTreeSet::new())
        }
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
            provider: request.provider,
            method: request.method.to_ascii_uppercase(),
            path: renumber(&request.path).unwrap_or_else(|| request.path.clone()),
            query: request
                .query
                .as_deref()
                .filter(|q| !q.is_empty())
                .map(|q| renumber(q).unwrap_or_else(|| q.to_owned())),
            beta: header_set(&headers, request.provider.spec().beta_headers),
            matched,
            body,
        },
        json_before_rules,
        fired,
        versions: request
            .headers
            .iter()
            .filter(|(n, _)| {
                request
                    .provider
                    .spec()
                    .version_headers
                    .contains(&n.as_str())
            })
            .cloned()
            .collect(),
    }
}

fn needed_or_all_fired_rules(pipeline: &Pipeline, a: &Prepared, b: &Prepared) -> Vec<RuleId> {
    if a.json_before_rules == b.json_before_rules {
        return Vec::new();
    }
    let fired: Vec<RuleId> = a.fired.union(&b.fired).copied().collect();
    let needed: Vec<RuleId> = fired
        .iter()
        .copied()
        .filter(|r| {
            !a.key_without(pipeline, *r)
                .same(&b.key_without(pipeline, *r))
        })
        .collect();
    if needed.is_empty() { fired } else { needed }
}

/// The rules a match is counted under in the summary and shown under by `--verbose`
/// (ADR 0008 item 17): [`needed_or_all_fired_rules`] without redaction. Redaction is not counted, since
/// recorded placeholders differ from the incoming request's on every replay; a match whose
/// bodies differ only in redacted values is exact. `redaction_only` runs redaction alone.
fn rules_counted(
    pipeline: &Pipeline,
    redaction_only: &Pipeline,
    a: &Prepared,
    b: &Prepared,
) -> Vec<RuleId> {
    let (Some(ra), Some(rb)) = (&a.json_before_rules, &b.json_before_rules) else {
        return Vec::new();
    };
    if ra == rb
        || redaction_only.run(a.key.provider, ra.clone(), None).body
            == redaction_only.run(b.key.provider, rb.clone(), None).body
    {
        return Vec::new();
    }
    let needed: Vec<RuleId> = needed_or_all_fired_rules(pipeline, a, b)
        .into_iter()
        .filter(|r| *r != RuleId::Redaction)
        .collect();
    if !needed.is_empty() {
        return needed;
    }
    a.fired
        .union(&b.fired)
        .copied()
        .filter(|r| *r != RuleId::Redaction)
        .collect()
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
    pipeline: Pipeline,
    /// Redaction alone: tells exact matches from rule-dependent ones (ADR 0008 item 17).
    redaction_only: Pipeline,
    policy: Arc<Policy>,
    allow_unscanned: Vec<MediaRange>,
    /// `_main.take` / `_session.take`: unused exchanges warn instead of failing (ADR
    /// 0007 item 9).
    shared: bool,
    stale: BTreeSet<(String, String, String)>,
    stats: MatchStats,
}

impl ContentMatcher {
    /// A [`crate::matcher::MatcherCtor`] matching with `policy`'s redaction patterns and
    /// normalization rules. Refuses a take the rules make ambiguous (ADR 0008 item 16).
    pub fn ctor(policy: Arc<Policy>) -> crate::matcher::MatcherCtor {
        Arc::new(move |take, role| {
            Ok(Box::new(ContentMatcher::with_policy(
                take,
                role,
                Arc::clone(&policy),
            )?) as Box<dyn Matcher>)
        })
    }

    /// With the built-in redaction patterns and normalization rules.
    pub fn new(take: Take, role: &Role) -> anyhow::Result<ContentMatcher> {
        ContentMatcher::with_policy(take, role, Arc::new(Policy::builtin()))
    }

    /// Matches `take` as `role`, which decides whether unused exchanges fail (ADR 0007
    /// item 9) and which rules limited by `tests` apply (ADR 0008 item 8). Refuses a take
    /// whose header does not fit `role` ([`Role::check`]).
    pub fn with_policy(
        take: Take,
        role: &Role,
        policy: Arc<Policy>,
    ) -> anyhow::Result<ContentMatcher> {
        role.check(&take.header)?;
        let shared = role.is_shared();
        let rules = policy.match_rules.for_test(role.test_id());
        let pipeline = Pipeline::new(rules, policy.patterns.clone());
        let candidates: Vec<Candidate> = take
            .exchanges
            .into_iter()
            .map(|Exchange { request, response }| Candidate {
                prepared: prepare(&request, &pipeline, &policy),
                response,
                used: false,
            })
            .collect();
        let redaction_only = Pipeline::redaction_only(policy.patterns.clone());
        guard(&pipeline, &redaction_only, &candidates)?;
        Ok(ContentMatcher {
            candidates,
            pipeline,
            redaction_only,
            policy,
            allow_unscanned: take.allow_unscanned,
            shared,
            stale: BTreeSet::new(),
            stats: MatchStats::default(),
        })
    }

    fn version_warnings(&mut self, recorded: &Prepared, sent: &Prepared) -> Vec<String> {
        let mut warnings = Vec::new();
        for name in recorded.key.provider.spec().version_headers {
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
                    "take is stale: recorded with {name} {}, request sent {}",
                    escape::line(&r),
                    escape::line(&s)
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
        let prepared = prepare(&incoming, &self.pipeline, &self.policy);
        let mut matching = 0;
        let mut chosen = None;
        for (i, c) in self.candidates.iter().enumerate() {
            if c.prepared.key.same(&prepared.key) {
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
            let needed = rules_counted(&self.pipeline, &self.redaction_only, &recorded, &prepared);
            let mut hidden = Vec::new();
            if needed.is_empty() {
                self.stats.exact += 1;
            } else {
                self.stats.with_rules += 1;
                let names: Vec<String> = needed.iter().map(|r| self.pipeline.name(*r)).collect();
                for name in &names {
                    *self.stats.by_rule.entry(name.clone()).or_default() += 1;
                }
                hidden = hidden_differences(i, &names, &self.redaction_only, &recorded, &prepared);
            }
            return Ok(Matched {
                response: self.candidates[i].response.clone(),
                warnings,
                hidden,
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
        let mut report = MatcherReport {
            stats: self.stats.clone(),
            ..MatcherReport::default()
        };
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
            report.stale.push(format!(
                "{name}: recorded {}, sent {}",
                escape::line(recorded),
                escape::line(sent)
            ));
        }
        report
    }
}

/// ADR 0008 item 16: refuses the take when the rules make two recorded requests with
/// different raw bodies and different responses compare equal, since replay could serve
/// either one. Redaction is exempt: requests that differ only in which secret they carry
/// are identical requests, served in recorded order (ADR 0007 item 6), and redaction is
/// never named.
fn guard(
    pipeline: &Pipeline,
    redaction_only: &Pipeline,
    candidates: &[Candidate],
) -> anyhow::Result<()> {
    for (i, a) in candidates.iter().enumerate() {
        for (j, b) in candidates.iter().enumerate().skip(i + 1) {
            let (pa, pb) = (&a.prepared, &b.prepared);
            if pa.json_before_rules.is_none()
                || pa.json_before_rules == pb.json_before_rules
                || !pa.key.same(&pb.key)
                || same_status_and_body(&a.response, &b.response)
            {
                continue;
            }
            let names: Vec<String> = rules_counted(pipeline, redaction_only, pa, pb)
                .into_iter()
                .map(|r| pipeline.name(r))
                .collect();
            if names.is_empty() {
                continue;
            }
            let mut message = format!(
                "normalization rule(s) {} make recorded exchanges #{i} and #{j} \
                 indistinguishable: their requests differ but normalize to the same value, \
                 and their responses differ, so replay could serve the wrong one. Narrow the \
                 rule in retake.toml (e.g. with `select` or `tests`). The requests differ \
                 in:",
                names.join(", ")
            );
            let mut lines = Vec::new();
            let (la, lb) = (format!("#{i}"), format!("#{j}"));
            let renumbered = |p: &Prepared| {
                let json = p.json_before_rules.clone().expect("checked");
                pipeline::display(&redaction_only.run(p.key.provider, json, None).body)
            };
            diff_labelled(
                String::new(),
                &renumbered(pa),
                &renumbered(pb),
                (&la, &lb),
                &mut lines,
            );
            for line in lines.iter().take(MAX_DIFF_LINES) {
                let _ = write!(message, "\n  body {line}");
            }
            anyhow::bail!(message);
        }
    }
    Ok(())
}

fn same_status_and_body(a: &Response, b: &Response) -> bool {
    a.status == b.status
        && match (&a.body, &b.body) {
            (ResponseBody::Full(x), ResponseBody::Full(y)) => {
                match (
                    serde_json::from_slice::<Value>(x),
                    serde_json::from_slice::<Value>(y),
                ) {
                    (Ok(x), Ok(y)) => x == y,
                    _ => x == y,
                }
            }
            (ResponseBody::Stream(x), ResponseBody::Stream(y)) => {
                x.events.len() == y.events.len()
                    && x.events
                        .iter()
                        .zip(&y.events)
                        .all(|(e, f)| e.event == f.event && e.data == f.data)
            }
            (ResponseBody::Withheld(x), ResponseBody::Withheld(y)) => x == y,
            _ => false,
        }
}

fn hidden_differences(
    index: usize,
    rules: &[String],
    redaction_only: &Pipeline,
    recorded: &Prepared,
    sent: &Prepared,
) -> Vec<String> {
    let mut out = vec![format!(
        "matched recorded exchange #{index} with rule(s) {}; differences hidden:",
        rules.join(", ")
    )];
    if let (Some(a), Some(b)) = (&recorded.json_before_rules, &sent.json_before_rules) {
        let a = redaction_only.run(recorded.key.provider, a.clone(), None);
        let b = redaction_only.run(sent.key.provider, b.clone(), None);
        let (a, b) = (pipeline::display(&a.body), pipeline::display(&b.body));
        let mut lines = Vec::new();
        diff_json(String::new(), &a, &b, &mut lines);
        out.extend(lines.into_iter().map(|l| format!("  body {l}")));
    }
    out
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
            let (a, b) = (escape::line(&a), escape::line(&b));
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
            diff_json(
                String::new(),
                &pipeline::display(a),
                &pipeline::display(b),
                &mut lines,
            );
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

fn diff_json(path: String, a: &Value, b: &Value, out: &mut Vec<String>) {
    diff_labelled(path, a, b, ("recorded", "request"), out);
}

fn diff_labelled(path: String, a: &Value, b: &Value, labels: (&str, &str), out: &mut Vec<String>) {
    let (la, lb) = labels;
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
                    escape::line(k)
                } else {
                    format!("{path}.{}", escape::line(k))
                };
                match (x.get(k), y.get(k)) {
                    (Some(va), Some(vb)) => diff_labelled(p, va, vb, labels, out),
                    (Some(va), None) => out.push(format!("{p}: only in {la}: {}", excerpt(va))),
                    (None, Some(vb)) => out.push(format!("{p}: only in {lb}: {}", excerpt(vb))),
                    (None, None) => {}
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (va, vb)) in x.iter().zip(y).enumerate() {
                diff_labelled(format!("{path}[{i}]"), va, vb, labels, out);
            }
            for (i, v) in x.iter().enumerate().skip(y.len()) {
                out.push(format!("{path}[{i}]: only in {la}: {}", excerpt(v)));
            }
            for (i, v) in y.iter().enumerate().skip(x.len()) {
                out.push(format!("{path}[{i}]: only in {lb}: {}", excerpt(v)));
            }
        }
        _ if a != b => out.push(format!(
            "{}: {la} {}, {lb} {}",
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
        return escape::line(&s);
    }
    let cut: String = s.chars().take(MAX_VALUE_CHARS).collect();
    format!("{}…", escape::line(&cut))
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
                retake_version: None,
            },
            format: crate::take::format::CURRENT,
            allow_unscanned: Vec::new(),
            footer: Some(crate::take::TakeFooter::run_exit(0)),
            refused: None,
            unfinished_streams: 0,
            dropped_exchanges: 0,
            resources: Vec::new(),
            exchanges: exchanges
                .into_iter()
                .map(|(request, id)| Exchange {
                    request,
                    response: response(id),
                })
                .collect(),
        }
    }

    /// The role a take of `t`'s header is opened as.
    pub(super) fn role_of(t: &Take) -> Role {
        match t.header.test_id.as_deref() {
            None => Role::Main,
            Some(crate::take::SESSION_TEST_ID) => Role::Session,
            Some(id) => Role::Test(id.to_owned()),
        }
    }

    fn new_matcher(t: Take) -> anyhow::Result<ContentMatcher> {
        let role = role_of(&t);
        ContentMatcher::new(t, &role)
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
        let mut m = new_matcher(take(
            None,
            vec![(request(A, &[]), "1"), (request(B, &[]), "2")],
        ))
        .unwrap();
        let b_reordered = r#"{ "messages": [ {"content":"b","role":"user"} ], "model": "m" }"#;
        assert_eq!(served(&mut m, &request(b_reordered, &[])), "2");
        assert_eq!(served(&mut m, &request(A, &[])), "1");
        assert!(m.finish().lines.is_empty());
    }

    #[test]
    fn identical_requests_served_in_recorded_order_then_exhausted() {
        let mut m = new_matcher(take(
            None,
            vec![(request(A, &[]), "first"), (request(A, &[]), "second")],
        ))
        .unwrap();
        assert_eq!(served(&mut m, &request(A, &[])), "first");
        assert_eq!(served(&mut m, &request(A, &[])), "second");
        let err = m.find(&request(A, &[])).unwrap_err();
        assert_eq!(err.kind, NoMatchKind::Exhausted);
        assert!(err.message.contains('2'), "{}", err.message);
    }

    #[test]
    fn method_path_and_query_must_match() {
        let mut m = new_matcher(take(None, vec![(request(A, &[]), "1")])).unwrap();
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
        let mut m =
            new_matcher(take(None, vec![(recorded.clone(), "1"), (recorded, "2")])).unwrap();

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

        let other_beta = request(A, &[("anthropic-beta", "a")]);
        let err = m.find(&other_beta).unwrap_err();
        assert_eq!(err.kind, NoMatchKind::Unmatched);
        assert!(err.message.contains("beta"), "{}", err.message);

        let report = m.finish();
        assert_eq!(
            report.stale,
            ["anthropic-version: recorded 2023-06-01, sent 2026-10-21"]
        );
    }

    #[test]
    fn mismatch_diffs_against_longest_common_prefix() {
        let two_turns = |last: &str| {
            format!(
                r#"{{"model":"m","messages":[{{"role":"user","content":"hi"}},{{"role":"assistant","content":"yo"}},{{"role":"user","content":"{last}"}}]}}"#
            )
        };
        let mut m = new_matcher(take(
            None,
            vec![
                (request(A, &[]), "unrelated"),
                (request(&two_turns("refund order 7"), &[]), "close"),
            ],
        ))
        .unwrap();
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
    fn messages_escape_strings_from_the_take_and_the_request() {
        let osc = "\u{1b}]0;X\u{7}\u{202e}";
        let body = |key: &str, value: &str| {
            serde_json::json!({"model": "m", key: value,
                "messages": [{"role": "user", "content": "hi"}]})
            .to_string()
        };
        let mut recorded = request(
            &body(&format!("k{osc}\nforged"), &format!("v{osc}")),
            &[("anthropic-version", &format!("2023{osc}"))],
        );
        recorded.path = format!("/v1/messages{osc}");
        let mut m = new_matcher(take(None, vec![(recorded.clone(), "1")])).unwrap();
        let sent = request(
            &body("other", "w"),
            &[("anthropic-version", &format!("2026{osc}\nforged"))],
        );
        let err = m.find(&sent).unwrap_err();
        let message = err.message;
        assert_eq!(crate::escape::text(&message), message, "{message:?}");
        assert!(
            message.contains("/v1/messages\\x1b]0;X\\x07\\u{202e}"),
            "{message}"
        );
        assert!(
            message.contains("body k\\x1b]0;X\\x07\\u{202e}\\x0aforged: only in recorded"),
            "{message}"
        );
        assert!(
            !message.lines().any(|l| l.starts_with("forged")),
            "{message}"
        );

        let mut sent = recorded.clone();
        sent.headers = vec![("anthropic-version".into(), format!("2026{osc}\nforged"))];
        let matched = m.find(&sent).unwrap();
        let warning = matched.warnings.join("\n");
        assert!(
            warning.contains(
                "anthropic-version 2023\\x1b]0;X\\x07\\u{202e}, request sent \
                 2026\\x1b]0;X\\x07\\u{202e}\\x0aforged"
            ),
            "{warning}"
        );
        let stale = m.finish().stale.join("\n");
        assert_eq!(crate::escape::line(&stale), stale, "{stale:?}");
    }

    #[test]
    fn ties_go_to_earliest_recorded() {
        let mut m = new_matcher(take(
            None,
            vec![(request(A, &[]), "1"), (request(B, &[]), "2")],
        ))
        .unwrap();
        let c = r#"{"model":"m","messages":[{"role":"user","content":"c"}]}"#;
        let err = m.find(&request(c, &[])).unwrap_err();
        assert!(err.message.contains("#0"), "{}", err.message);
    }

    #[test]
    fn unused_exchanges_warn_in_shared_takes_and_fail_in_test_takes() {
        let mut shared = new_matcher(take(None, vec![(request(A, &[]), "1")])).unwrap();
        let report = shared.finish();
        assert!(!report.failed);
        assert!(report.lines[0].starts_with("warning"), "{:?}", report.lines);

        let mut per_test = new_matcher(take(
            Some("tests/test_x.py::test_y"),
            vec![(request(A, &[]), "1")],
        ))
        .unwrap();
        assert!(per_test.finish().failed);
    }

    const KEY: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    const KEY2: &str = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

    #[test]
    fn recorded_placeholders_match_the_real_secret_sent_again() {
        let recorded = r#"{"messages":[{"role":"user","content":"use <redacted:github-token:2> then <redacted:github-token:1> and <redacted:github-token:2>"}]}"#;
        let mut m = new_matcher(take(None, vec![(request(recorded, &[]), "1")])).unwrap();
        let sent = format!(
            r#"{{"messages":[{{"role":"user","content":"use {KEY} then {KEY2} and {KEY}"}}]}}"#
        );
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
        // The hash and size of the decoded image (ADR 0009 item 1).
        obj.insert(
            "withheld".into(),
            crate::redact::body::sha256(b"\x89PNG\r\n\x1a\n").into(),
        );
        obj.insert("bytes".into(), 8.into());
        let mut m =
            new_matcher(take(None, vec![(request(&stored.to_string(), &[]), "img")])).unwrap();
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
        let mut m =
            ContentMatcher::with_policy(take(None, vec![(recorded, "1")]), &Role::Main, policy)
                .unwrap();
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

    /// A tool result holding JSON nested in a string `levels` times, each level 120
    /// arrays deep.
    fn nested_embedded_json(levels: usize) -> String {
        let mut inner = "1".to_owned();
        for _ in 0..levels {
            let encoded = serde_json::to_string(&inner).unwrap();
            inner = format!("{}{encoded}{}", "[".repeat(120), "]".repeat(120));
        }
        serde_json::json!({"messages": [{"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t", "content": inner}
        ]}]})
        .to_string()
    }

    const DEEP_CHILD: &str = "RETAKE_TEST_DEEP_EMBEDDED_JSON_CHILD";

    #[test]
    fn deeply_embedded_json_fits_a_blocking_thread_stack() {
        let body = nested_embedded_json(18);
        assert!(body.len() < 4 << 20, "{} bytes", body.len());
        if std::env::var_os(DEEP_CHILD).is_some() {
            let worker = std::thread::Builder::new()
                .stack_size(2 << 20)
                .spawn(move || {
                    let mut m = new_matcher(take(None, vec![(request(&body, &[]), "1")])).unwrap();
                    assert_eq!(served(&mut m, &request(&body, &[])), "1");
                })
                .unwrap();
            worker.join().unwrap();
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "matcher::content::tests::deeply_embedded_json_fits_a_blocking_thread_stack",
                "--test-threads=1",
            ])
            .env(DEEP_CHILD, "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}\n{}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    }
}

#[cfg(test)]
mod rule_tests {
    use super::tests::role_of;
    use super::*;
    use crate::config::Config;
    use crate::exchange::Provider;
    use crate::take::TakeHeader;
    use std::time::SystemTime;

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

    fn take(test_id: Option<&str>, bodies: &[(&str, &str)]) -> Take {
        Take {
            header: TakeHeader {
                recorded_at: SystemTime::now(),
                test_id: test_id.map(str::to_owned),
                retake_version: None,
            },
            format: crate::take::format::CURRENT,
            allow_unscanned: Vec::new(),
            footer: Some(crate::take::TakeFooter::run_exit(0)),
            refused: None,
            unfinished_streams: 0,
            dropped_exchanges: 0,
            resources: Vec::new(),
            exchanges: bodies
                .iter()
                .map(|(body, id)| Exchange {
                    request: request(body),
                    response: Response {
                        status: 200,
                        headers: vec![],
                        body: ResponseBody::Full(Bytes::from(format!(r#"{{"id":"{id}"}}"#))),
                    },
                })
                .collect(),
        }
    }

    fn matcher(toml: &str, t: Take) -> anyhow::Result<ContentMatcher> {
        let config = Config::parse(toml, None).unwrap();
        let role = role_of(&t);
        ContentMatcher::with_policy(t, &role, Arc::new(Policy::new(&config, None, Vec::new())))
    }

    fn system(text: &str) -> String {
        serde_json::json!({"system": text, "messages": [{"role": "user", "content": "hi"}]})
            .to_string()
    }

    #[test]
    fn counts_exact_and_rule_dependent_matches_and_shows_hidden_differences() {
        let recorded = system("Today is 2026-12-01T09:00:00Z");
        let mut m = matcher("", take(None, &[(&recorded, "1"), (&system("plain"), "2")])).unwrap();
        let matched = m
            .find(&request(&system("Today is 2026-12-05T10:30:00Z")))
            .unwrap();
        assert_eq!(matched.hidden.len(), 2, "{:?}", matched.hidden);
        assert!(matched.hidden[0].contains("#0 with rule(s) iso-timestamp"));
        assert!(
            matched.hidden[1].contains(
                r#"system: recorded "Today is 2026-12-01T09:00:00Z", request "Today is 2026-12-05T10:30:00Z""#
            ),
            "{:?}",
            matched.hidden
        );
        assert!(
            m.find(&request(&system("plain")))
                .unwrap()
                .hidden
                .is_empty()
        );
        let stats = m.finish().stats;
        assert_eq!((stats.exact, stats.with_rules), (1, 1));
        assert_eq!(
            stats.by_rule.into_iter().collect::<Vec<_>>(),
            [("iso-timestamp".to_owned(), 1)]
        );
    }

    #[test]
    fn redaction_is_not_counted_as_a_rule() {
        const KEY: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let recorded = system("key <redacted:github-token:2>");
        let with_time = system("key <redacted:github-token:2> at 2026-12-01T09:00:00Z");
        let mut m = matcher("", take(None, &[(&recorded, "1"), (&with_time, "2")])).unwrap();
        let matched = m.find(&request(&system(&format!("key {KEY}")))).unwrap();
        assert!(matched.hidden.is_empty(), "{:?}", matched.hidden);
        let matched = m
            .find(&request(&system(&format!(
                "key {KEY} at 2026-12-05T10:30:00Z"
            ))))
            .unwrap();
        assert!(
            matched.hidden[0].contains("with rule(s) iso-timestamp;"),
            "{:?}",
            matched.hidden
        );
        assert_eq!(matched.hidden.len(), 2, "{:?}", matched.hidden);
        assert!(
            matched.hidden[1]
                .contains(r#"recorded "key <redacted:github-token:1> at 2026-12-01T09:00:00Z""#),
            "{:?}",
            matched.hidden
        );
        let stats = m.finish().stats;
        assert_eq!((stats.exact, stats.with_rules), (1, 1));
        assert_eq!(
            stats.by_rule.into_iter().collect::<Vec<_>>(),
            [("iso-timestamp".to_owned(), 1)]
        );
    }

    #[test]
    fn mismatch_shows_normalized_values_only() {
        let mut m = matcher(
            "",
            take(None, &[(&system("At 2026-12-01T09:00:00Z do A"), "1")]),
        )
        .unwrap();
        let err = m
            .find(&request(&system("At 2026-12-05T10:30:00Z do B")))
            .unwrap_err();
        assert!(
            err.message.contains(
                r#"system: recorded "At <TIMESTAMP_1> do A", request "At <TIMESTAMP_1> do B""#
            ),
            "{}",
            err.message
        );
    }

    #[test]
    fn guard_refuses_a_rule_that_collapses_different_recordings() {
        let rule = "[[match.rules]]\nname = 'order'\nselect = 'system'\npattern = 'order [0-9]+'\nreplace = 'ORDER'\n";
        let t = || {
            take(
                None,
                &[
                    (&system("refund order 7"), "a"),
                    (&system("refund order 8"), "b"),
                ],
            )
        };
        let err = format!("{:#}", matcher(rule, t()).err().unwrap());
        assert!(
            err.contains("rule(s) order make recorded exchanges #0 and #1"),
            "{err}"
        );
        assert!(
            err.contains(r#"system: #0 "refund order 7", #1 "refund order 8""#),
            "{err}"
        );
        let same = take(
            None,
            &[
                (&system("refund order 7"), "a"),
                (&system("refund order 8"), "a"),
            ],
        );
        assert!(matcher(rule, same).is_ok());
        let scoped = format!("{rule}tests = ['other::*']\n");
        assert!(
            matcher(
                &scoped,
                take(
                    Some("mine::t"),
                    &[
                        (&system("refund order 7"), "a"),
                        (&system("refund order 8"), "b")
                    ]
                )
            )
            .is_ok()
        );
        let poisoned = |n: &str| {
            serde_json::json!({"messages": [{"role": "user", "content": "hi"}],
                "k\u{1b}]0;X\u{7}\nforged": n})
            .to_string()
        };
        let digits =
            "[[match.rules]]\nname = 'digits'\nselect = 'all'\npattern = '[0-9]'\nreplace = 'N'\n";
        let err = format!(
            "{:#}",
            matcher(
                digits,
                take(None, &[(&poisoned("7"), "a"), (&poisoned("8"), "b")])
            )
            .err()
            .unwrap()
        );
        assert!(
            err.contains(r#"body k\x1b]0;X\x07\x0aforged: #0 "7", #1 "8""#),
            "{err}"
        );
        assert!(!err.lines().any(|l| l.starts_with("forged")), "{err}");
        // Identical recordings with different responses are allowed (ADR 0007 item 6).
        assert!(matcher("", take(None, &[(&system("x"), "a"), (&system("x"), "b")])).is_ok());
    }

    #[test]
    fn media_rules_are_guarded_and_counted() {
        let rule = "[[match.rules]]\nname = 'shots'\nselect = 'user_messages'\nmedia = 'image/*'\nmatch = 'any'\n";
        let shot = |content: &[u8]| {
            serde_json::json!({"messages": [{"role": "user", "content": [{"type": "image",
                "source": {"type": "base64", "media_type": "image/png",
                           "withheld": crate::redact::body::sha256(content), "bytes": content.len()}}]}]})
            .to_string()
        };
        let err = format!(
            "{:#}",
            matcher(rule, take(None, &[(&shot(b"a"), "x"), (&shot(b"b"), "y")]))
                .err()
                .unwrap()
        );
        assert!(
            err.contains("rule(s) shots make recorded exchanges #0 and #1"),
            "{err}"
        );

        let mut m = matcher(rule, take(None, &[(&shot(b"a"), "x")])).unwrap();
        let incoming = serde_json::json!({"messages": [{"role": "user", "content": [{"type": "image",
            "source": {"type": "base64", "media_type": "image/jpeg", "data": "AAAA"}}]}]});
        assert!(m.find(&request(&incoming.to_string())).is_ok());
        let report = m.finish();
        assert_eq!(report.stats.with_rules, 1);
        assert_eq!(report.stats.by_rule["shots"], 1);
    }

    #[test]
    fn redaction_never_triggers_the_guard() {
        let t = || {
            take(
                None,
                &[
                    (&system("key <redacted:github-token:1>"), "a"),
                    (&system("key <redacted:github-token:2>"), "b"),
                ],
            )
        };
        let mut m = matcher("", t()).expect("redaction alone is not refused");
        // Identical requests are served in recorded order (ADR 0007 item 6).
        const K1: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        const K2: &str = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let id = |m: &mut ContentMatcher, key: &str| {
            let r = m.find(&request(&system(&format!("key {key}")))).unwrap();
            let v: Value = serde_json::from_slice(r.response.body.full().unwrap()).unwrap();
            v["id"].as_str().unwrap().to_owned()
        };
        assert_eq!(id(&mut m, K2), "a");
        assert_eq!(id(&mut m, K1), "b");
        assert_eq!(m.finish().stats.exact, 2);

        let rule = "[[match.rules]]\nname = 'order'\nselect = 'system'\npattern = 'order [0-9]+'\nreplace = 'ORDER'\n";
        let mixed = take(
            None,
            &[
                (&system("key <redacted:github-token:1> order 7"), "a"),
                (&system("key <redacted:github-token:2> order 8"), "b"),
            ],
        );
        let err = format!("{:#}", matcher(rule, mixed).err().unwrap());
        assert!(err.contains("rule(s) order make"), "{err}");
        assert!(!err.contains("redaction"), "{err}");
        assert!(
            err.contains(r#"system: #0 "key <redacted:github-token:1> order 7", #1 "key <redacted:github-token:1> order 8""#),
            "{err}"
        );
    }

    #[test]
    fn tests_globs_select_rules_per_take() {
        let rule = "[[match.rules]]\nname = 'order'\nselect = 'system'\npattern = 'order [0-9]+'\nreplace = 'ORDER'\ntests = ['tests/a.py::*']\n";
        let recorded = system("refund order 7");
        let mut on = matcher(rule, take(Some("tests/a.py::t"), &[(&recorded, "1")])).unwrap();
        assert!(on.find(&request(&system("refund order 9"))).is_ok());
        let mut off = matcher(rule, take(Some("tests/b.py::t"), &[(&recorded, "1")])).unwrap();
        assert!(off.find(&request(&system("refund order 9"))).is_err());
    }

    #[test]
    fn rules_and_unused_exchanges_follow_the_role_not_the_header() {
        let rule = "[[match.rules]]\nname = 'order'\nselect = 'system'\npattern = 'order [0-9]+'\nreplace = 'ORDER'\ntests = ['*']\n";
        let policy = || {
            let config = Config::parse(rule, None).unwrap();
            Arc::new(Policy::new(&config, None, Vec::new()))
        };
        let recorded = system("refund order 7");
        let as_test = Role::Test("tests/a.py::t".into());
        let mut m = ContentMatcher::with_policy(
            take(Some("tests/b.py::t"), &[(&recorded, "1"), (&recorded, "2")]),
            &as_test,
            policy(),
        )
        .unwrap();
        assert!(m.find(&request(&system("refund order 9"))).is_ok());
        assert!(m.finish().failed, "an unused exchange fails a test take");

        let mut session = ContentMatcher::with_policy(
            take(Some(crate::take::SESSION_TEST_ID), &[(&recorded, "1")]),
            &Role::Session,
            policy(),
        )
        .unwrap();
        assert!(
            session.find(&request(&system("refund order 9"))).is_err(),
            "rules limited by tests skip _session.take"
        );

        for (header, role) in [
            (Some(crate::take::SESSION_TEST_ID), as_test.clone()),
            (None, as_test),
            (Some("tests/a.py::t"), Role::Session),
            (Some("tests/a.py::t"), Role::Main),
        ] {
            let refused =
                ContentMatcher::with_policy(take(header, &[(&recorded, "1")]), &role, policy());
            assert!(refused.is_err(), "{header:?} as {role:?}");
        }
    }
}
