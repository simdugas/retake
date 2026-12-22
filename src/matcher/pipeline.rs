//! The normalization pipeline (ADR 0008 item 15), run on every request body on both
//! sides of a comparison:
//!
//! 1. Structural: CRLF → LF; JSON inside tool results parsed (item 11).
//! 2. Replace: one pass per string, leftmost-longest across every rule (item 14); a match
//!    becomes an unnumbered token holding its kind and value. Redaction is one of the
//!    rules (ADR 0007 item 16a): secrets and recorded placeholders become `redacted:NAME`
//!    tokens. Numbers under a tolerance rule become tolerance markers.
//! 3. Sort: unordered arrays, comparing tokens by kind only.
//! 4. Number: walk in canonical order (keys sorted); per kind, the first distinct value
//!    becomes `<KIND_1>`, the next `<KIND_2>` (`<redacted:NAME:N>` for redaction).
//! 5. Compare: [`equal`], canonical equality plus numeric tolerance.
//!
//! Tokens and markers are kept inside JSON strings, delimited by private-use characters
//! that never appear in step 4's output. Step 2 escapes those characters where the
//! request itself holds them, and step 4 marks every placeholder it writes, so text in a
//! request never reads as a token, marker or placeholder (ADR 0008 item 15).

use super::rules::{
    Action, CRLF, EMBEDDED_JSON, MatchRules, REDACTION, Rule, Structural, UNORDERED_TOOLS,
};
use super::select::{Region, Regions};
use crate::exchange::Provider;
use crate::redact::patterns::PatternSet;
use crate::redact::{self, Token};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

/// Key of the object that stands for a string holding embedded JSON (item 11). It adds no
/// segment to paths.
pub const EMBEDDED: &str = "⟨json⟩";

/// How many strings deep JSON is parsed inside tool results (ADR 0008 item 11); a string
/// deeper than that is compared as text.
pub const MAX_EMBEDDED_JSON_DEPTH: usize = 4;

/// Deepest nesting of arrays and objects a body may reach with its embedded JSON parsed
/// (ADR 0008 item 11): `serde_json`'s limit for the body itself.
pub const MAX_NESTING: usize = 128;

/// Starts every placeholder step 4 writes, so a literal `<UUID_1>` in a request differs.
const PLACEHOLDER: char = '\u{E000}';
const TOKEN_OPEN: char = '\u{E001}';
const TOKEN_SEP: char = '\u{E002}';
const TOKEN_CLOSE: char = '\u{E003}';
const TOL_OPEN: char = '\u{E004}';
const TOL_SEP: char = '\u{E005}';
/// Followed by a digit `d`: the request's own `U+E000 + d` ([`escape`]).
const ESCAPE: char = '\u{E006}';
const REDACTED_KIND: &str = "redacted:";

/// A rule as the pipeline knows it, for reporting which rules a result depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuleId {
    /// Index into [`MatchRules::rules`].
    Rule(usize),
    Redaction,
    Crlf,
    EmbeddedJson,
    UnorderedTools,
    /// Index into [`MatchRules::unordered`].
    Unordered(usize),
}

/// A normalized body and the rules that changed it.
#[derive(Debug, Clone, PartialEq)]
pub struct Normalized {
    pub body: Value,
    pub fired: BTreeSet<RuleId>,
}

/// The rules of one take, ready to run.
#[derive(Debug, Clone)]
pub struct Pipeline {
    rules: MatchRules,
    redaction: PatternSet,
}

impl Pipeline {
    pub fn new(rules: MatchRules, redaction: PatternSet) -> Pipeline {
        Pipeline { rules, redaction }
    }

    /// Only redaction: what [`redact::normalize_json`] does.
    pub fn redaction_only(redaction: PatternSet) -> Pipeline {
        let rules = MatchRules {
            rules: Vec::new(),
            structural: Structural {
                crlf: false,
                embedded_json: false,
                unordered_tools: false,
            },
            unordered: Vec::new(),
        };
        Pipeline::new(rules, redaction)
    }

    pub fn name(&self, id: RuleId) -> String {
        match id {
            RuleId::Rule(i) => self.rules.rules[i].name.clone(),
            RuleId::Redaction => REDACTION.to_owned(),
            RuleId::Crlf => CRLF.to_owned(),
            RuleId::EmbeddedJson => EMBEDDED_JSON.to_owned(),
            RuleId::UnorderedTools => UNORDERED_TOOLS.to_owned(),
            RuleId::Unordered(i) => format!("unordered {}", self.rules.unordered[i].text),
        }
    }

    /// Whether any tolerance rule is active (comparison must then be pairwise).
    pub fn has_tolerance(&self) -> bool {
        self.rules
            .rules
            .iter()
            .any(|r| matches!(r.action, Action::Tolerance(_)))
    }

    /// Runs steps 1–4 on `body`, a request to `provider`. `without` leaves one rule out,
    /// to find out whether a match depended on it.
    pub fn run(&self, provider: Provider, body: Value, without: Option<RuleId>) -> Normalized {
        let spec = provider.spec();
        let mut run = Run {
            p: self,
            regions: (spec.regions)(&body),
            embedded_json_regions: spec.embedded_json_regions,
            without,
            fired: BTreeSet::new(),
            embedded_depth: 0,
        };
        let mut path = Vec::new();
        let body = run.structural(body, &mut path);
        let body = run.replace(body, &mut path);
        let body = run.sort(body, &mut path);
        let body = number(body, &mut Numbering::default());
        Normalized {
            body,
            fired: run.fired,
        }
    }
}

struct Run<'a> {
    p: &'a Pipeline,
    regions: Regions,
    embedded_json_regions: &'static [Region],
    without: Option<RuleId>,
    fired: BTreeSet<RuleId>,
    embedded_depth: usize,
}

fn descend<T>(path: &mut Vec<String>, key: &str, f: impl FnOnce(&mut Vec<String>) -> T) -> T {
    if key == EMBEDDED {
        return f(path);
    }
    path.push(key.to_owned());
    let out = f(path);
    path.pop();
    out
}

fn map_children(
    value: Value,
    path: &mut Vec<String>,
    f: &mut dyn FnMut(Value, &mut Vec<String>) -> Value,
) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .enumerate()
                .map(|(i, v)| descend(path, &i.to_string(), |p| f(v, p)))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    let v = descend(path, &k, |p| f(v, p));
                    (k, v)
                })
                .collect(),
        ),
        other => other,
    }
}

impl Run<'_> {
    fn on(&self, id: RuleId) -> bool {
        self.without != Some(id)
    }

    fn selects(&self, rule: &Rule, path: &[String]) -> bool {
        rule.select.iter().any(|s| s.covers(path, &self.regions))
            && !rule.except.iter().any(|s| s.covers(path, &self.regions))
    }

    fn structural(&mut self, value: Value, path: &mut Vec<String>) -> Value {
        let s = self.p.rules.structural;
        match value {
            Value::String(text) => {
                let text = if s.crlf && self.on(RuleId::Crlf) && text.contains("\r\n") {
                    self.fired.insert(RuleId::Crlf);
                    text.replace("\r\n", "\n")
                } else {
                    text
                };
                if s.embedded_json
                    && self.embedded_depth < MAX_EMBEDDED_JSON_DEPTH
                    && self.on(RuleId::EmbeddedJson)
                    && self
                        .embedded_json_regions
                        .iter()
                        .any(|&r| self.regions.contains(r, path))
                    && text.trim_start().starts_with(['{', '['])
                    && let Ok(parsed @ (Value::Object(_) | Value::Array(_))) =
                        serde_json::from_str::<Value>(&text)
                    && path.len() + self.embedded_depth + 1 + nesting(&parsed) <= MAX_NESTING
                {
                    self.fired.insert(RuleId::EmbeddedJson);
                    self.embedded_depth += 1;
                    let parsed = self.structural(parsed, path);
                    self.embedded_depth -= 1;
                    let mut wrapper = Map::new();
                    wrapper.insert(EMBEDDED.to_owned(), parsed);
                    return Value::Object(wrapper);
                }
                Value::String(text)
            }
            other => map_children(other, path, &mut |v, p| self.structural(v, p)),
        }
    }

    fn replace(&mut self, value: Value, path: &mut Vec<String>) -> Value {
        match value {
            Value::String(text) => Value::String(self.replace_text(&text, path, Position::Value)),
            Value::Number(n) if self.secret_number(&n) => {
                Value::String(self.replace_text(&n.to_string(), path, Position::Value))
            }
            Value::Number(n) => {
                let tolerance =
                    self.p
                        .rules
                        .rules
                        .iter()
                        .enumerate()
                        .find_map(|(i, r)| match r.action {
                            Action::Tolerance(t)
                                if self.on(RuleId::Rule(i)) && self.selects(r, path) =>
                            {
                                Some((i, t))
                            }
                            _ => None,
                        });
                match tolerance {
                    Some((i, t)) => {
                        self.fired.insert(RuleId::Rule(i));
                        Value::String(format!("{TOL_OPEN}{t}{TOL_SEP}{n}"))
                    }
                    None => Value::Number(n),
                }
            }
            Value::Object(map) if self.relaxed(&map, path).is_some() => {
                let (i, range) = self.relaxed(&map, path).expect("checked");
                self.fired.insert(RuleId::Rule(i));
                relax(map, &range)
            }
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .map(|(k, v)| {
                        let v = descend(path, &k, |p| self.replace(v, p));
                        let k = if k == EMBEDDED {
                            k
                        } else {
                            self.replace_text(&k, path, Position::Key)
                        };
                        (k, v)
                    })
                    .collect(),
            ),
            other => map_children(other, path, &mut |v, p| self.replace(v, p)),
        }
    }

    // ADR 0005 item 3: a number holding a secret is recorded as a string.
    fn secret_number(&self, n: &serde_json::Number) -> bool {
        self.on(RuleId::Redaction)
            && redact::tokens(&self.p.redaction, &n.to_string())
                .iter()
                .any(|(_, t)| matches!(t, Token::Secret { .. }))
    }

    fn relaxed(
        &self,
        map: &Map<String, Value>,
        path: &[String],
    ) -> Option<(usize, crate::redact::body::MediaRange)> {
        let media = binary_part_media(map)?;
        self.p
            .rules
            .rules
            .iter()
            .enumerate()
            .find_map(|(i, r)| match &r.action {
                Action::AnyMedia(range)
                    if self.on(RuleId::Rule(i))
                        && range.contains(media)
                        && self.selects(r, path) =>
                {
                    Some((i, range.clone()))
                }
                _ => None,
            })
    }

    fn replace_text(&mut self, text: &str, path: &[String], position: Position) -> String {
        let mut found: Vec<Replacement> = Vec::new();
        let rules = &self.p.rules.rules;
        let users = rules.iter().filter(|r| !r.builtin).count();
        if self.on(RuleId::Redaction) {
            for (range, token) in redact::tokens(&self.p.redaction, text) {
                let (kind, identity) = match token {
                    Token::Placeholder { name, number } => (name, format!("p{number}")),
                    Token::Secret { name, value } => (name, format!("v{value}")),
                };
                found.push(Replacement {
                    start: range.start,
                    end: range.end,
                    priority: Priority::Redaction,
                    rule: RuleId::Redaction,
                    kind: format!("{REDACTED_KIND}{kind}"),
                    identity,
                });
            }
        }
        let active: Vec<(usize, &regex::Regex, &str)> = match position {
            Position::Value => rules
                .iter()
                .enumerate()
                .filter(|(i, r)| self.on(RuleId::Rule(*i)) && self.selects(r, path))
                .filter_map(|(i, r)| match &r.action {
                    Action::Replace { regex, kind } => Some((i, regex, kind.as_str())),
                    Action::Tolerance(_) | Action::AnyMedia(_) => None,
                })
                .collect(),
            Position::Key => Vec::new(),
        };
        if found.is_empty() && active.is_empty() {
            return escape(text);
        }
        let mut next: Vec<Option<(usize, usize)>> = vec![None; active.len()];
        let mut stale = vec![true; active.len()];
        let mut redacted = found.into_iter().peekable();
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        loop {
            let mut best: Option<Replacement> = None;
            let mut consider = |c: Replacement| {
                if best.as_ref().is_none_or(|b| c.beats(b)) {
                    best = Some(c);
                }
            };
            for (j, (i, regex, kind)) in active.iter().enumerate() {
                if stale[j] || next[j].is_some_and(|(s, _)| s < at) {
                    next[j] = find_non_empty(regex, text, at);
                    stale[j] = false;
                }
                if let Some((s, e)) = next[j] {
                    let priority = if *i < users {
                        Priority::User(*i)
                    } else {
                        Priority::Builtin(*i)
                    };
                    consider(Replacement {
                        start: s,
                        end: e,
                        priority,
                        rule: RuleId::Rule(*i),
                        kind: kind.to_string(),
                        identity: text[s..e].to_owned(),
                    });
                }
            }
            while redacted.peek().is_some_and(|r| r.start < at) {
                redacted.next();
            }
            if let Some(r) = redacted.peek() {
                consider(r.clone());
            }
            let Some(best) = best else {
                break;
            };
            self.fired.insert(best.rule);
            out.push_str(&escape(&text[at..best.start]));
            out.push(TOKEN_OPEN);
            out.push_str(&escape(&best.kind));
            out.push(TOKEN_SEP);
            out.push_str(&escape(&best.identity));
            out.push(TOKEN_CLOSE);
            at = best.end;
        }
        out.push_str(&escape(&text[at..]));
        out
    }

    fn sort(&mut self, value: Value, path: &mut Vec<String>) -> Value {
        let value = map_children(value, path, &mut |v, p| self.sort(v, p));
        let Value::Array(items) = value else {
            return value;
        };
        let mut id = None;
        if self.p.rules.structural.unordered_tools
            && self.on(RuleId::UnorderedTools)
            && self.regions.is_root(Region::ToolDefinitions, path)
        {
            id = Some(RuleId::UnorderedTools);
        }
        for (i, u) in self.p.rules.unordered.iter().enumerate() {
            if id.is_none() && self.on(RuleId::Unordered(i)) && u.names(path) {
                id = Some(RuleId::Unordered(i));
            }
        }
        let Some(id) = id else {
            return Value::Array(items);
        };
        let mut keyed: Vec<(String, Value)> = items
            .into_iter()
            .map(|v| (kind_only(&v.to_string()), v))
            .collect();
        let before: Vec<String> = keyed.iter().map(|(k, _)| k.clone()).collect();
        keyed.sort_by(|a, b| a.0.cmp(&b.0));
        if keyed.iter().map(|(k, _)| k).ne(before.iter()) {
            self.fired.insert(id);
        }
        Value::Array(keyed.into_iter().map(|(_, v)| v).collect())
    }
}

/// How deeply `value`'s arrays and objects nest: 0 for a scalar.
fn nesting(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(nesting).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(nesting).max().unwrap_or(0),
        _ => 0,
    }
}

/// The media type of a binary part: an object with `media_type`, `bytes` and a
/// `withheld` or `blob` hash (ADR 0005 item 9, ADR 0009 items 1 and 3).
pub fn binary_part_media(map: &Map<String, Value>) -> Option<&str> {
    let hash = map.get("withheld").or_else(|| map.get("blob"))?;
    (hash.is_string() && map.get("bytes").is_some_and(Value::is_u64))
        .then(|| map.get("media_type")?.as_str())
        .flatten()
}

fn relax(map: Map<String, Value>, range: &crate::redact::body::MediaRange) -> Value {
    let mut map: Map<String, Value> = map
        .into_iter()
        .filter(|(k, _)| !["withheld", "blob", "bytes"].contains(&k.as_str()))
        .map(|(k, v)| (escape(&k), escape_all(v)))
        .collect();
    map.insert(
        "media_type".into(),
        Value::String(format!("{PLACEHOLDER}<any {}>", range.as_str())),
    );
    Value::Object(map)
}

/// `text` with the private-use characters the pipeline uses written as [`ESCAPE`] and a
/// digit, so they cannot be read as delimiters.
fn escape(text: &str) -> String {
    if !text.chars().any(is_reserved) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len() + 4);
    for c in text.chars() {
        if is_reserved(c) {
            out.push(ESCAPE);
            out.push(char::from(
                b'0' + (u32::from(c) - u32::from(PLACEHOLDER)) as u8,
            ));
        } else {
            out.push(c);
        }
    }
    out
}

fn is_reserved(c: char) -> bool {
    (PLACEHOLDER..=ESCAPE).contains(&c)
}

/// [`escape`] on every string and key of `value`.
fn escape_all(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(escape(&s)),
        Value::Array(items) => Value::Array(items.into_iter().map(escape_all).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (escape(&k), escape_all(v)))
                .collect(),
        ),
        other => other,
    }
}

/// `text` as the request had it, with placeholders unmarked: for display only.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            PLACEHOLDER => {}
            ESCAPE => match chars.next().and_then(|d| d.to_digit(10)) {
                Some(d) => out.extend(char::from_u32(u32::from(PLACEHOLDER) + d)),
                None => out.push(c),
            },
            c => out.push(c),
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Position {
    Key,
    Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    User(usize),
    Redaction,
    Builtin(usize),
}

#[derive(Debug, Clone)]
struct Replacement {
    start: usize,
    end: usize,
    priority: Priority,
    rule: RuleId,
    kind: String,
    identity: String,
}

impl Replacement {
    fn beats(&self, other: &Replacement) -> bool {
        let rank = |r: &Replacement| (r.start, std::cmp::Reverse(r.end), r.priority);
        rank(self) < rank(other)
    }
}

#[derive(Debug, Default)]
struct Numbering {
    by_kind: HashMap<String, HashMap<String, usize>>,
}

impl Numbering {
    fn number(&mut self, kind: &str, identity: &str) -> usize {
        let numbers = self.by_kind.entry(kind.to_owned()).or_default();
        let next = numbers.len() + 1;
        *numbers.entry(identity.to_owned()).or_insert(next)
    }
}

fn find_non_empty(regex: &regex::Regex, text: &str, mut at: usize) -> Option<(usize, usize)> {
    while at <= text.len() {
        let m = regex.find_at(text, at)?;
        if !m.is_empty() {
            return Some((m.start(), m.end()));
        }
        at = text[m.end()..]
            .chars()
            .next()
            .map_or(text.len() + 1, |c| m.end() + c.len_utf8());
    }
    None
}

fn kind_only(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut until: Option<char> = None;
    for c in text.chars() {
        match until {
            Some(end) if c == end => {
                until = None;
                out.push(c);
            }
            Some(_) => {}
            None if c == TOKEN_SEP => until = Some(TOKEN_CLOSE),
            None if c == TOL_SEP => until = Some('"'),
            None => out.push(c),
        }
    }
    out
}

fn number(value: Value, seen: &mut Numbering) -> Value {
    match value {
        Value::String(s) => Value::String(number_text(&s, seen)),
        Value::Array(items) => Value::Array(items.into_iter().map(|v| number(v, seen)).collect()),
        Value::Object(map) => {
            // serde_json's map is ordered by key (no `preserve_order`): canonical.
            let mut out = Map::new();
            for (k, v) in map {
                let k = number_text(&k, seen);
                let v = number(v, seen);
                out.insert(k, v);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn number_text(text: &str, seen: &mut Numbering) -> String {
    if !text.contains(TOKEN_OPEN) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(TOKEN_OPEN) {
        out.push_str(&rest[..open]);
        let after = &rest[open + TOKEN_OPEN.len_utf8()..];
        let (Some(sep), Some(close)) = (after.find(TOKEN_SEP), after.find(TOKEN_CLOSE)) else {
            out.push_str(&rest[open..]);
            return out;
        };
        let kind = &after[..sep];
        let identity = &after[sep + TOKEN_SEP.len_utf8()..close];
        let n = seen.number(kind, identity);
        out.push(PLACEHOLDER);
        match kind.strip_prefix(REDACTED_KIND) {
            Some(name) => out.push_str(&redact::placeholder(name, n)),
            None => out.push_str(&format!("<{kind}_{n}>")),
        }
        rest = &after[close + TOKEN_CLOSE.len_utf8()..];
    }
    out.push_str(rest);
    out
}

fn tolerance(s: &str) -> Option<(f64, f64)> {
    let (t, n) = s.strip_prefix(TOL_OPEN)?.split_once(TOL_SEP)?;
    Some((t.parse().ok()?, n.parse().ok()?))
}

/// Step 5: canonical equality, with numbers under a tolerance rule equal when they
/// differ by at most the tolerance.
pub fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(x), Value::String(y)) if x != y => match (tolerance(x), tolerance(y)) {
            (Some((tx, nx)), Some((ty, ny))) => (nx - ny).abs() <= tx.min(ty),
            _ => false,
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| equal(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y)
                    .all(|((ka, va), (kb, vb))| ka == kb && equal(va, vb))
        }
        _ => a == b,
    }
}

/// `value` for display: tolerance markers back to plain numbers, placeholders unmarked
/// and escaped characters as the request had them.
pub fn display(value: &Value) -> Value {
    match value {
        Value::String(s) if s.starts_with(TOL_OPEN) => s
            .split_once(TOL_SEP)
            .and_then(|(_, n)| serde_json::from_str(n).ok())
            .unwrap_or_else(|| value.clone()),
        Value::String(s) => Value::String(unescape(s)),
        Value::Array(items) => Value::Array(items.iter().map(display).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (unescape(k), display(v))).collect())
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::redact::patterns::{BUILTINS, Pattern};
    use serde_json::json;

    fn pipeline(toml: &str) -> Pipeline {
        let c = Config::parse(toml, None).unwrap();
        Pipeline::new(
            c.match_rules,
            PatternSet::new(Vec::new(), BUILTINS.iter().map(Pattern::builtin).collect()),
        )
    }

    fn norm(p: &Pipeline, v: Value) -> Value {
        p.run(Provider::Anthropic, v, None).body
    }

    fn shown(p: &Pipeline, v: Value) -> Value {
        display(&norm(p, v))
    }

    const U1: &str = "123e4567-e89b-12d3-a456-426614174000";
    const U2: &str = "00000000-1111-2222-3333-444444444444";

    #[test]
    fn placeholders_numbered_per_request_in_canonical_order() {
        let p = pipeline("");
        let a = json!({"system": format!("run {U1}"), "z": [U2, U1]});
        let b = json!({"system": format!("run {U2}"), "z": [U1, U2]});
        assert_eq!(
            shown(&p, a.clone()),
            json!({"system": "run <UUID_1>", "z": ["<UUID_2>", "<UUID_1>"]})
        );
        assert_eq!(norm(&p, a), norm(&p, b));
        let reused = json!({"system": format!("run {U1}"), "z": [U1, U1]});
        assert_ne!(
            norm(&p, reused),
            norm(&p, json!({"system": format!("run {U1}"), "z": [U2, U1]}))
        );
    }

    #[test]
    fn iso_timestamp_is_off_in_user_messages() {
        let p = pipeline("");
        let body = |t: &str| {
            json!({"system": format!("now {t}"),
            "messages": [{"role": "user", "content": format!("at {t}")}]})
        };
        let n = shown(&p, body("2026-12-05T10:00:00Z"));
        assert_eq!(n["system"], "now <TIMESTAMP_1>");
        assert_eq!(n["messages"][0]["content"], "at 2026-12-05T10:00:00Z");
    }

    #[test]
    fn overlapping_rules_leftmost_longest_then_user_first() {
        let p = pipeline("[match.builtins]\niso-date = true");
        assert_eq!(
            shown(&p, json!({"system": "2026-12-05T10:00:00Z and 2026-12-06"})),
            json!({"system": "<TIMESTAMP_1> and <DATE_1>"})
        );
        let p = pipeline(
            "[[match.rules]]\nname = 'mine'\nselect = 'all'\npattern = '[0-9a-f]{8}-[0-9a-f-]{27}'\nreplace = 'ID'\n\
             [[match.rules]]\nname = 'word'\nselect = 'all'\npattern = 'run [0-9a-f]{4}'\nreplace = 'W'",
        );
        assert_eq!(
            shown(&p, json!({"system": format!("{U1} run {U2}")})),
            json!({"system": "<ID_1> <W_1>0000-1111-2222-3333-444444444444"})
        );
    }

    #[test]
    fn structural_crlf_embedded_json_and_unordered_tools() {
        let p = pipeline("");
        let a = json!({
            "system": "a\r\nb",
            "tools": [{"name": "b"}, {"name": "a"}],
            "messages": [{"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t", "content": "{\"y\": 1, \"x\": \"r\\r\\n\"}"}
            ]}]
        });
        let b = json!({
            "system": "a\nb",
            "tools": [{"name": "a"}, {"name": "b"}],
            "messages": [{"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t", "content": "{\"x\":\"r\\n\",\"y\":1}"}
            ]}]
        });
        let na = p.run(Provider::Anthropic, a, None);
        assert_eq!(na.body, norm(&p, b));
        assert_eq!(
            na.fired,
            [RuleId::Crlf, RuleId::EmbeddedJson, RuleId::UnorderedTools].into()
        );
        let off = json!({"system": "{\"y\":1, \"x\":2}"});
        assert_eq!(norm(&p, off.clone()), off);
    }

    #[test]
    fn embedded_json_is_parsed_up_to_the_depth_cap() {
        let p = pipeline("");
        let nested = |levels: usize| {
            let mut inner = json!({"b": 1, "a": 2}).to_string();
            for _ in 1..levels {
                inner = json!([inner]).to_string();
            }
            json!({"messages": [{"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t", "content": inner}
            ]}]})
        };
        let innermost = |v: &Value, levels: usize| {
            let mut at = &v["messages"][0]["content"][0]["content"];
            for _ in 1..levels {
                at = &at[EMBEDDED][0];
            }
            at.clone()
        };
        let at_cap = norm(&p, nested(MAX_EMBEDDED_JSON_DEPTH));
        assert_eq!(
            innermost(&at_cap, MAX_EMBEDDED_JSON_DEPTH),
            json!({EMBEDDED: {"a": 2, "b": 1}})
        );
        let past = MAX_EMBEDDED_JSON_DEPTH + 1;
        let past_cap = norm(&p, nested(past));
        assert_eq!(
            innermost(&past_cap, past),
            json!(json!({"b": 1, "a": 2}).to_string())
        );

        let arrays = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        let tool_result = |content: String| {
            json!({"messages": [{"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t", "content": content}
            ]}]})
        };
        let at = |v: &Value| v["messages"][0]["content"][0]["content"].clone();
        let fits = MAX_NESTING - 6;
        assert!(at(&norm(&p, tool_result(arrays(fits))))[EMBEDDED].is_array());
        assert_eq!(
            at(&norm(&p, tool_result(arrays(fits + 1)))),
            json!(arrays(fits + 1))
        );
    }

    #[test]
    fn literal_placeholders_and_delimiters_are_only_text() {
        let p = pipeline("");
        let body =
            |text: &str| json!({"system": text, "messages": [{"role": "user", "content": text}]});
        assert_ne!(
            norm(&p, body("delete <UUID_1>")),
            norm(&p, body(&format!("delete {U1}")))
        );
        assert_ne!(
            norm(&p, body("key <redacted:github-token:1>")),
            norm(&p, body("key <redacted:github-token:1"))
        );
        let marked = |n: &str| norm(&p, body(&format!("\u{E004}1000\u{E005}{n}")));
        assert!(!equal(&marked("1"), &marked("5")));
        let token = |id: &str| norm(&p, body(&format!("\u{E001}UUID\u{E002}{id}\u{E003}")));
        assert_ne!(token("a"), token("b"));
        assert_ne!(
            norm(&p, json!({"\u{E001}K\u{E002}a\u{E003}": 1})),
            norm(&p, json!({"\u{E001}K\u{E002}b\u{E003}": 1}))
        );
        for text in ["delete <UUID_1>", "\u{E000}\u{E004}1\u{E005}2 \u{E006}<x>"] {
            assert_eq!(display(&norm(&p, body(text))), body(text), "{text:?}");
        }
        assert_eq!(
            display(&norm(&p, body(&format!("delete {U1}")))),
            body("delete <UUID_1>")
        );
    }

    #[test]
    fn unordered_sorts_by_kind_only() {
        let p = pipeline("[match]\nunordered = ['/ids']");
        let a = norm(
            &p,
            json!({"ids": [format!("x {U1}"), format!("x {U2}"), "a"]}),
        );
        let b = norm(
            &p,
            json!({"ids": [format!("x {U2}"), "a", format!("x {U1}")]}),
        );
        assert_eq!(a, b);
        assert_eq!(
            display(&a),
            json!({"ids": ["a", "x <UUID_1>", "x <UUID_2>"]})
        );
    }

    #[test]
    fn numeric_tolerance() {
        let p =
            pipeline("[[match.rules]]\nname = 'price'\nselect = 'tool_results'\ntolerance = 0.01");
        let body = |n: &str| {
            json!({"messages": [{"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t", "content": format!("{{\"price\": {n}}}")}
            ]}], "max_tokens": 100})
        };
        let (a, b, c) = (
            norm(&p, body("9.999")),
            norm(&p, body("10.005")),
            norm(&p, body("10.1")),
        );
        assert!(equal(&a, &b));
        assert!(!equal(&a, &c));
        assert_eq!(
            display(&a)["messages"][0]["content"][0]["content"][EMBEDDED]["price"],
            json!(9.999)
        );
        let mut d = body("9.999");
        d["max_tokens"] = json!(101);
        assert!(!equal(&a, &norm(&p, d)));
    }

    #[test]
    fn media_rules_relax_binary_parts_in_their_selection() {
        let p = pipeline(
            "[[match.rules]]\nname = 'shots'\nselect = 'user_messages'\nmedia = 'image/*'\nmatch = 'any'",
        );
        let part = |hash: &str, media: &str| json!({"type": "base64", "media_type": media, "withheld": hash, "bytes": 3});
        let body = |role: &str, source: Value| json!({"messages": [{"role": role, "content": [{"type": "image", "source": source}]}]});
        let h1 = crate::redact::body::sha256(b"one");
        let h2 = crate::redact::body::sha256(b"two");
        let a = p.run(
            Provider::Anthropic,
            body("user", part(&h1, "image/png")),
            None,
        );
        let b = p.run(
            Provider::Anthropic,
            body("user", part(&h2, "image/jpeg")),
            None,
        );
        assert_eq!(a.body, b.body);
        assert_eq!(a.fired, [RuleId::Rule(0)].into());
        assert_eq!(
            display(&a.body)["messages"][0]["content"][0]["source"],
            json!({"type": "base64", "media_type": "<any image/*>"})
        );
        let mut blob = part(&h2, "image/png");
        blob.as_object_mut().unwrap().remove("withheld");
        blob["blob"] = json!(h2);
        assert_eq!(norm(&p, body("user", blob)), a.body);
        assert_ne!(
            norm(&p, body("user", part(&h1, "application/pdf"))),
            norm(&p, body("user", part(&h2, "application/pdf")))
        );
        assert_ne!(
            norm(&p, body("assistant", part(&h1, "image/png"))),
            norm(&p, body("assistant", part(&h2, "image/png")))
        );
        assert_ne!(
            p.run(
                Provider::Anthropic,
                body("user", part(&h1, "image/png")),
                Some(RuleId::Rule(0))
            )
            .body,
            p.run(
                Provider::Anthropic,
                body("user", part(&h2, "image/png")),
                Some(RuleId::Rule(0))
            )
            .body
        );
    }

    #[test]
    fn redaction_is_a_rule_and_can_be_left_out() {
        let p = pipeline("");
        let a = json!({"k": "<redacted:github-token:3>"});
        let b = json!({"k": "<redacted:github-token:1>"});
        let na = p.run(Provider::Anthropic, a.clone(), None);
        assert_eq!(display(&na.body), json!({"k": "<redacted:github-token:1>"}));
        assert_eq!(na.fired, [RuleId::Redaction].into());
        assert_ne!(
            p.run(Provider::Anthropic, a, Some(RuleId::Redaction)).body,
            p.run(Provider::Anthropic, b, Some(RuleId::Redaction)).body
        );
    }
}
