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
//! that never appear in step 4's output.

use super::rules::{
    Action, CRLF, EMBEDDED_JSON, MatchRules, REDACTION, Rule, Structural, UNORDERED_TOOLS,
};
use super::select::{Region, Regions};
use crate::redact::patterns::PatternSet;
use crate::redact::{self, Token};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

/// Key of the object that stands for a string holding embedded JSON (item 11). It adds no
/// segment to paths.
pub const EMBEDDED: &str = "⟨json⟩";

const TOKEN_OPEN: char = '\u{E001}';
const TOKEN_SEP: char = '\u{E002}';
const TOKEN_CLOSE: char = '\u{E003}';
const TOL_OPEN: char = '\u{E004}';
const TOL_SEP: char = '\u{E005}';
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

    /// Runs steps 1–4 on `body`. `without` leaves one rule out, to find out whether a
    /// match depended on it.
    pub fn run(&self, body: Value, without: Option<RuleId>) -> Normalized {
        let regions = Regions::anthropic(&body);
        let mut run = Run {
            p: self,
            regions,
            without,
            fired: BTreeSet::new(),
        };
        let mut path = Vec::new();
        let body = run.structural(body, &mut path);
        let body = run.replace(body, &mut path);
        let body = run.sort(body, &mut path);
        let body = number(body, &mut HashMap::new());
        Normalized {
            body,
            fired: run.fired,
        }
    }
}

struct Run<'a> {
    p: &'a Pipeline,
    regions: Regions,
    without: Option<RuleId>,
    fired: BTreeSet<RuleId>,
}

/// Pushes `key` onto `path` for the duration of `f`, unless it is [`EMBEDDED`].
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

    /// Step 1.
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
                    && self.on(RuleId::EmbeddedJson)
                    && self.regions.contains(Region::ToolResults, path)
                    && text.trim_start().starts_with(['{', '['])
                    && let Ok(parsed @ (Value::Object(_) | Value::Array(_))) =
                        serde_json::from_str::<Value>(&text)
                {
                    self.fired.insert(RuleId::EmbeddedJson);
                    let parsed = self.structural(parsed, path);
                    let mut wrapper = Map::new();
                    wrapper.insert(EMBEDDED.to_owned(), parsed);
                    return Value::Object(wrapper);
                }
                Value::String(text)
            }
            other => map_children(other, path, &mut |v, p| self.structural(v, p)),
        }
    }

    /// Step 2.
    fn replace(&mut self, value: Value, path: &mut Vec<String>) -> Value {
        match value {
            Value::String(text) => Value::String(self.replace_text(&text, path, true)),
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
                        // Keys are only redacted, as before ADR 0008.
                        let k = if k == EMBEDDED {
                            k
                        } else {
                            self.replace_text(&k, path, false)
                        };
                        (k, v)
                    })
                    .collect(),
            ),
            other => map_children(other, path, &mut |v, p| self.replace(v, p)),
        }
    }

    /// The first media rule (ADR 0009 item 2) covering `map` at `path`, if `map` is a
    /// binary part (withheld or in a blob) of a media type the rule names.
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

    /// One left-to-right pass over `text`: at each position the earliest match wins,
    /// then the longest, then the rule first in tie-break order (user rules in file
    /// order, redaction, then the other built-ins).
    fn replace_text(&mut self, text: &str, path: &[String], values: bool) -> String {
        // (start, end, priority, rule, kind, identity)
        let mut found: Vec<(usize, usize, usize, RuleId, String, String)> = Vec::new();
        let rules = &self.p.rules.rules;
        let users = rules.iter().filter(|r| !r.builtin).count();
        if self.on(RuleId::Redaction) {
            for (range, token) in redact::tokens(&self.p.redaction, text) {
                let (kind, identity) = match token {
                    Token::Placeholder { name, number } => (name, format!("p{number}")),
                    Token::Secret { name, value } => (name, format!("v{value}")),
                };
                found.push((
                    range.start,
                    range.end,
                    users,
                    RuleId::Redaction,
                    format!("{REDACTED_KIND}{kind}"),
                    identity,
                ));
            }
        }
        let active: Vec<(usize, &regex::Regex, &str)> = if values {
            rules
                .iter()
                .enumerate()
                .filter(|(i, r)| self.on(RuleId::Rule(*i)) && self.selects(r, path))
                .filter_map(|(i, r)| match &r.action {
                    Action::Replace { regex, kind } => Some((i, regex, kind.as_str())),
                    Action::Tolerance(_) | Action::AnyMedia(_) => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        if found.is_empty() && active.is_empty() {
            return text.to_owned();
        }
        // Each rule's next match at or after `at`, recomputed when `at` passes it.
        let mut next: Vec<Option<(usize, usize)>> = vec![None; active.len()];
        let mut stale = vec![true; active.len()];
        let mut redacted = found.into_iter().peekable();
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        loop {
            let mut best: Option<(usize, usize, usize, RuleId, String, String)> = None;
            let mut consider = |c: (usize, usize, usize, RuleId, String, String)| {
                let better = best.as_ref().is_none_or(|b| {
                    (c.0, std::cmp::Reverse(c.1), c.2) < (b.0, std::cmp::Reverse(b.1), b.2)
                });
                if better {
                    best = Some(c);
                }
            };
            for (j, (i, regex, kind)) in active.iter().enumerate() {
                if stale[j] || next[j].is_some_and(|(s, _)| s < at) {
                    next[j] = find_non_empty(regex, text, at);
                    stale[j] = false;
                }
                if let Some((s, e)) = next[j] {
                    let priority = if *i < users { *i } else { *i + 1 };
                    consider((
                        s,
                        e,
                        priority,
                        RuleId::Rule(*i),
                        kind.to_string(),
                        text[s..e].to_owned(),
                    ));
                }
            }
            while redacted.peek().is_some_and(|r| r.0 < at) {
                redacted.next();
            }
            if let Some(r) = redacted.peek() {
                consider(r.clone());
            }
            let Some((s, e, _, id, kind, identity)) = best else {
                break;
            };
            self.fired.insert(id);
            out.push_str(&text[at..s]);
            out.push(TOKEN_OPEN);
            out.push_str(&kind);
            out.push(TOKEN_SEP);
            out.push_str(&identity);
            out.push(TOKEN_CLOSE);
            at = e;
        }
        out.push_str(&text[at..]);
        out
    }

    /// Step 3.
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

/// The media type of a binary part: an object with `media_type`, `bytes` and a
/// `withheld` or `blob` hash (ADR 0005 item 9, ADR 0009 items 1 and 3).
pub fn binary_part_media(map: &Map<String, Value>) -> Option<&str> {
    let hash = map.get("withheld").or_else(|| map.get("blob"))?;
    (hash.is_string() && map.get("bytes").is_some_and(Value::is_u64))
        .then(|| map.get("media_type")?.as_str())
        .flatten()
}

/// A binary part relaxed by a media rule: its content (hash, size) and exact media type
/// give way to the rule's media range, so any content of that range compares equal.
fn relax(mut map: Map<String, Value>, range: &crate::redact::body::MediaRange) -> Value {
    for key in ["withheld", "blob", "bytes"] {
        map.remove(key);
    }
    map.insert(
        "media_type".into(),
        Value::String(format!("<any {}>", range.as_str())),
    );
    Value::Object(map)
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

/// `text` with every token's value and every tolerance marker's number dropped, so
/// sorting compares kinds only (step 3).
fn kind_only(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // Inside a token's value (until its close), or a marker's number (until the string's
    // closing quote; numbers hold no quotes).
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

/// Step 4, walking in canonical order. `seen`: kind → (identity → number).
fn number(value: Value, seen: &mut HashMap<String, HashMap<String, usize>>) -> Value {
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

fn number_text(text: &str, seen: &mut HashMap<String, HashMap<String, usize>>) -> String {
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
        let numbers = seen.entry(kind.to_owned()).or_default();
        let next = numbers.len() + 1;
        let n = *numbers.entry(identity.to_owned()).or_insert(next);
        match kind.strip_prefix(REDACTED_KIND) {
            Some(name) => out.push_str(&redact::placeholder(name, n)),
            None => out.push_str(&format!("<{kind}_{n}>")),
        }
        rest = &after[close + TOKEN_CLOSE.len_utf8()..];
    }
    out.push_str(rest);
    out
}

/// A tolerance marker's tolerance and number.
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

/// `value` for display: tolerance markers back to plain numbers.
pub fn display(value: &Value) -> Value {
    match value {
        Value::String(s) if s.starts_with(TOL_OPEN) => s
            .split_once(TOL_SEP)
            .and_then(|(_, n)| serde_json::from_str(n).ok())
            .unwrap_or_else(|| value.clone()),
        Value::Array(items) => Value::Array(items.iter().map(display).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), display(v))).collect())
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
        p.run(v, None).body
    }

    const U1: &str = "123e4567-e89b-12d3-a456-426614174000";
    const U2: &str = "00000000-1111-2222-3333-444444444444";

    #[test]
    fn placeholders_numbered_per_request_in_canonical_order() {
        let p = pipeline("");
        let a = json!({"system": format!("run {U1}"), "z": [U2, U1]});
        let b = json!({"system": format!("run {U2}"), "z": [U1, U2]});
        assert_eq!(
            norm(&p, a.clone()),
            json!({"system": "run <UUID_1>", "z": ["<UUID_2>", "<UUID_1>"]})
        );
        assert_eq!(norm(&p, a), norm(&p, b));
        // Reusing an ID where a new one was recorded does not match.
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
        let n = norm(&p, body("2026-12-05T10:00:00Z"));
        assert_eq!(n["system"], "now <TIMESTAMP_1>");
        assert_eq!(n["messages"][0]["content"], "at 2026-12-05T10:00:00Z");
    }

    #[test]
    fn overlapping_rules_leftmost_longest_then_user_first() {
        // iso-date (on) and iso-timestamp overlap: the longer timestamp wins, so the time
        // part is not left over.
        let p = pipeline("[match.builtins]\niso-date = true");
        assert_eq!(
            norm(&p, json!({"system": "2026-12-05T10:00:00Z and 2026-12-06"})),
            json!({"system": "<TIMESTAMP_1> and <DATE_1>"})
        );
        // Same start and length: the user rule wins; an earlier start wins regardless.
        let p = pipeline(
            "[[match.rules]]\nname = 'mine'\nselect = 'all'\npattern = '[0-9a-f]{8}-[0-9a-f-]{27}'\nreplace = 'ID'\n\
             [[match.rules]]\nname = 'word'\nselect = 'all'\npattern = 'run [0-9a-f]{4}'\nreplace = 'W'",
        );
        assert_eq!(
            norm(&p, json!({"system": format!("{U1} run {U2}")})),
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
        let na = p.run(a, None);
        assert_eq!(na.body, norm(&p, b));
        assert_eq!(
            na.fired,
            [RuleId::Crlf, RuleId::EmbeddedJson, RuleId::UnorderedTools].into()
        );
        // Embedded JSON is only parsed in tool results.
        let off = json!({"system": "{\"y\":1, \"x\":2}"});
        assert_eq!(norm(&p, off.clone()), off);
    }

    #[test]
    fn unordered_sorts_by_kind_only() {
        let p = pipeline("[match]\nunordered = ['/ids']");
        // Sorting by value would put the UUIDs in a different order on each side; by
        // kind they keep their order and are numbered consistently.
        let a = norm(
            &p,
            json!({"ids": [format!("x {U1}"), format!("x {U2}"), "a"]}),
        );
        let b = norm(
            &p,
            json!({"ids": [format!("x {U2}"), "a", format!("x {U1}")]}),
        );
        assert_eq!(a, b);
        assert_eq!(a, json!({"ids": ["a", "x <UUID_1>", "x <UUID_2>"]}));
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
        // Numbers outside the rule's selection are exact.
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
        let a = p.run(body("user", part(&h1, "image/png")), None);
        let b = p.run(body("user", part(&h2, "image/jpeg")), None);
        assert_eq!(a.body, b.body);
        assert_eq!(a.fired, [RuleId::Rule(0)].into());
        assert_eq!(
            a.body["messages"][0]["content"][0]["source"],
            json!({"type": "base64", "media_type": "<any image/*>"})
        );
        // Blob references are relaxed too; other media types and locations are not.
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
        // Left out, the hashes count again.
        assert_ne!(
            p.run(body("user", part(&h1, "image/png")), Some(RuleId::Rule(0)))
                .body,
            p.run(body("user", part(&h2, "image/png")), Some(RuleId::Rule(0)))
                .body
        );
    }

    #[test]
    fn redaction_is_a_rule_and_can_be_left_out() {
        let p = pipeline("");
        let a = json!({"k": "<redacted:github-token:3>"});
        let b = json!({"k": "<redacted:github-token:1>"});
        let na = p.run(a.clone(), None);
        assert_eq!(na.body, json!({"k": "<redacted:github-token:1>"}));
        assert_eq!(na.fired, [RuleId::Redaction].into());
        assert_ne!(
            p.run(a, Some(RuleId::Redaction)).body,
            p.run(b, Some(RuleId::Redaction)).body
        );
    }
}
