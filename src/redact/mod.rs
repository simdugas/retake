//! Redaction (ADR 0005): secrets matching a pattern are replaced by placeholders before
//! any record is written.
//!
//! - [`patterns`]: built-in and user patterns, and finding matches.
//! - [`Placeholders`]: one per take, so the same value always gets the same placeholder
//!   within a take (ADR 0005 item 7).
//! - [`rewrite`]: the one routine every caller uses to scan a string. It skips text that
//!   is already a placeholder, so redacting twice changes nothing and a placeholder is
//!   never matched again.
//! - The matching side lives in [`crate::matcher::pipeline`], where redaction is one
//!   built-in rule (ADR 0007 item 16a): on replay the client sends the real secret
//!   again; both the recorded and the incoming request are rewritten so that each
//!   distinct secret (or placeholder) becomes `<redacted:NAME:N>`, numbered by first
//!   appearance in canonical order within that request (ADR 0008 items 2–3 and 15).
//!   [`normalize_json`] runs it with redaction alone.

pub mod body;
pub mod escapes;
pub mod multipart;
pub mod patterns;
pub mod policy;
pub mod scan;
#[cfg(test)]
mod spelling;
pub mod window;

use crate::exchange::Provider;
use patterns::PatternSet;
use regex::Regex;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;

/// `<redacted:NAME:N>`: no quotes, no backslashes, nothing taken from the secret
/// (ADR 0005 item 7).
pub fn placeholder(name: &str, number: usize) -> String {
    format!("<redacted:{name}:{number}>")
}

static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"<redacted:([a-z0-9][a-z0-9-]{0,39}):([0-9]{1,9})>").expect("valid regex")
});

/// What [`rewrite`] found in a string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token<'a> {
    /// A placeholder already in the text: pattern name and number.
    Placeholder { name: &'a str, number: &'a str },
    /// A value matching a pattern, with the JSON escapes it was found through decoded, so
    /// that one secret has one value however it is spelled (ADR 0005 item 7).
    Secret { name: &'a str, value: Cow<'a, str> },
}

/// The placeholders in `text` and the pattern matches between them, in order.
pub fn tokens<'a>(set: &'a PatternSet, text: &'a str) -> Vec<(Range<usize>, Token<'a>)> {
    tokens_in(set, text, 0..text.len())
}

/// [`tokens`] for matches that start in `starts`; the rest of `text` is context.
/// Placeholders are reported wherever they are.
pub fn tokens_in<'a>(
    set: &'a PatternSet,
    text: &'a str,
    starts: Range<usize>,
) -> Vec<(Range<usize>, Token<'a>)> {
    let mut out = Vec::new();
    let mut seg_start = 0;
    let scan = |seg: Range<usize>, out: &mut Vec<(Range<usize>, Token<'a>)>| {
        let from = seg.start.max(starts.start);
        let until = seg.end.min(starts.end);
        if from >= until || set.is_empty() {
            return;
        }
        let base = seg.start;
        for f in set.find_in(&text[seg], from - base, until - base) {
            let range = base + f.start..base + f.end;
            let value = escapes::read(&text[range.clone()], f.depth);
            out.push((
                range,
                Token::Secret {
                    name: set.name(f.pattern),
                    value,
                },
            ));
        }
    };
    for caps in PLACEHOLDER.captures_iter(text) {
        let whole = caps.get(0).expect("group 0");
        scan(seg_start..whole.start(), &mut out);
        let name = caps.get(1).expect("group 1").as_str();
        let number = caps.get(2).expect("group 2").as_str();
        out.push((whole.range(), Token::Placeholder { name, number }));
        seg_start = whole.end();
    }
    scan(seg_start..text.len(), &mut out);
    out
}

/// Rewrites every placeholder and pattern match in `text` with `f`'s result. Returns
/// `None` when there is neither.
pub fn rewrite(
    set: &PatternSet,
    text: &str,
    mut f: impl FnMut(Token<'_>) -> String,
) -> Option<String> {
    let found = tokens(set, text);
    if found.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (range, token) in found {
        out.push_str(&text[copied..range.start]);
        out.push_str(&f(token));
        copied = range.end;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

/// The placeholders handed out in one take (ADR 0005 item 7): per pattern, the first
/// distinct value is 1, the next 2, and a repeat gets its first number again. The values
/// live only in memory, for the length of the recording.
#[derive(Debug, Default)]
pub struct Placeholders {
    numbers: HashMap<String, HashMap<String, usize>>,
}

impl Placeholders {
    pub fn get(&mut self, name: &str, value: &str) -> String {
        let numbers = self.numbers.entry(name.to_owned()).or_default();
        let next = numbers.len() + 1;
        let n = *numbers.entry(value.to_owned()).or_insert(next);
        placeholder(name, n)
    }

    /// Redacts `text`; `None` when nothing matched. Placeholders already in the text are
    /// kept as they are.
    pub fn redact(&mut self, set: &PatternSet, text: &str) -> Option<String> {
        let mut changed = false;
        let out = rewrite(set, text, |token| match token {
            Token::Placeholder { name, number } => format!("<redacted:{name}:{number}>"),
            Token::Secret { name, value } => {
                changed = true;
                self.get(name, &value)
            }
        })?;
        changed.then_some(out)
    }

    /// Redacts every string (and object key) in `value`, and every number whose text
    /// holds a match: it becomes a string with the placeholder in it (ADR 0005 item 3).
    /// Returns whether anything changed.
    pub fn redact_json(&mut self, set: &PatternSet, value: &mut Value) -> bool {
        match value {
            Value::String(s) => match self.redact(set, s) {
                Some(r) => {
                    *s = r;
                    true
                }
                None => false,
            },
            Value::Number(n) => match self.redact(set, &n.to_string()) {
                Some(r) => {
                    *value = Value::String(r);
                    true
                }
                None => false,
            },
            Value::Array(items) => items
                .iter_mut()
                .fold(false, |acc, v| self.redact_json(set, v) | acc),
            Value::Object(map) => {
                let mut changed = false;
                let old = std::mem::take(map);
                for (key, mut v) in old {
                    changed |= self.redact_json(set, &mut v);
                    let key = match self.redact(set, &key) {
                        Some(k) => {
                            changed = true;
                            k
                        }
                        None => key,
                    };
                    map.insert(key, v);
                }
                changed
            }
            _ => false,
        }
    }
}

/// Per-request numbering for matching: every distinct secret value or recorded
/// placeholder of a pattern gets the next number, in the order met.
#[derive(Debug, Default)]
pub struct Numbering {
    numbers: HashMap<String, HashMap<String, usize>>,
}

impl Numbering {
    fn label(&mut self, token: Token<'_>) -> String {
        let (name, identity) = match token {
            Token::Placeholder { name, number } => (name, format!("p{number}")),
            Token::Secret { name, value } => (name, format!("v{value}")),
        };
        let numbers = self.numbers.entry(name.to_owned()).or_default();
        let next = numbers.len() + 1;
        let n = *numbers.entry(identity).or_insert(next);
        placeholder(name, n)
    }

    /// `text` with every secret and placeholder renumbered.
    pub fn text(&mut self, set: &PatternSet, text: &str) -> Option<String> {
        rewrite(set, text, |t| self.label(t))
    }
}

/// Rewrites `value` for comparison: secrets and placeholders become placeholders
/// numbered by first appearance, walking in canonical order (object keys sorted).
/// The same function runs on the recorded and the incoming request, so a recorded
/// `<redacted:x:3>` and the real value it stood for compare equal, as long as the same
/// values are equal on both sides. `value` is a request body sent to `provider`.
///
/// This is the matcher's pipeline (ADR 0008 item 15) with redaction as its only rule.
pub fn normalize_json(set: &PatternSet, provider: Provider, value: Value) -> Value {
    crate::matcher::pipeline::Pipeline::redaction_only(set.clone())
        .run(provider, value, None)
        .body
}

#[cfg(test)]
mod tests {
    use super::patterns::{BUILTINS, Pattern};
    use super::spelling::Rng;
    use super::*;
    use crate::exchange::Provider;
    use serde_json::json;

    const A: Provider = Provider::Anthropic;

    fn set() -> PatternSet {
        PatternSet::new(
            vec![Pattern::user("emp", "EMP-[0-9]{6}", None).unwrap()],
            BUILTINS.iter().map(Pattern::builtin).collect(),
        )
    }

    const GH: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    const GH2: &str = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

    #[test]
    fn same_value_same_placeholder_and_idempotent() {
        let set = set();
        let mut ph = Placeholders::default();
        let text = format!("{GH} and EMP-123456 then {GH2} and {GH}");
        let out = ph.redact(&set, &text).unwrap();
        assert_eq!(
            out,
            "<redacted:github-token:1> and <redacted:emp:1> then \
             <redacted:github-token:2> and <redacted:github-token:1>"
        );
        assert_eq!(
            ph.redact(&set, &out),
            None,
            "placeholders are not re-matched"
        );
        assert_eq!(
            ph.redact(&set, &format!("again {GH2}")).unwrap(),
            "again <redacted:github-token:2>"
        );
        for c in ['"', '\\'] {
            assert!(!out.contains(c));
        }
    }

    #[test]
    fn redacts_json_strings_and_keys() {
        let set = set();
        let mut ph = Placeholders::default();
        let mut v = json!({"a": [GH, 1, {"b": format!("x {GH}.")}], GH: true});
        assert!(ph.redact_json(&set, &mut v));
        assert_eq!(
            v,
            json!({"a": ["<redacted:github-token:1>", 1, {"b": "x <redacted:github-token:1>."}],
                   "<redacted:github-token:1>": true})
        );
        assert!(!ph.redact_json(&set, &mut v));
    }

    const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ_-xyz";
    const SLACK: &str = "xoxb-123456789012-1234567890123-AbCdEfGhIjKl";

    fn with_bearer() -> PatternSet {
        PatternSet::new(
            vec![Pattern::user("bearer", r"Bearer [A-Za-z0-9._-]{8,40}", None).unwrap()],
            BUILTINS.iter().map(Pattern::builtin).collect(),
        )
    }

    #[test]
    fn overlapping_secrets_leave_nothing_in_clear() {
        let set = with_bearer();
        let mut ph = Placeholders::default();
        let out = ph
            .redact(&set, &format!("Authorization: Bearer {KEY} end"))
            .unwrap();
        assert_eq!(out, "Authorization: <redacted:bearer:1> end");
        let out = ph.redact(&set, &format!("{SLACK}-{GH} end")).unwrap();
        assert_eq!(out, "<redacted:slack-token:1> end");
    }

    #[test]
    fn overlapping_secrets_still_match_on_replay() {
        let set = with_bearer();
        let real = json!({"h": format!("Bearer {KEY}"), "t": format!("{SLACK}-{GH}"),
                          "u": format!("{SLACK}-{GH}")});
        let mut recorded = real.clone();
        Placeholders::default().redact_json(&set, &mut recorded);
        assert_eq!(
            normalize_json(&set, A, real.clone()),
            normalize_json(&set, A, recorded.clone())
        );
        let other = json!({"h": format!("Bearer {KEY}"), "t": format!("{SLACK}-{GH}"),
                           "u": format!("{SLACK}-{GH2}")});
        assert_ne!(
            normalize_json(&set, A, other),
            normalize_json(&set, A, recorded)
        );
    }

    #[test]
    fn recorded_placeholders_and_real_values_normalize_alike() {
        let set = set();
        let incoming = json!({"m": [GH, "EMP-000001", GH2, GH], "z": GH2});
        let recorded = json!({"m": ["<redacted:github-token:7>", "<redacted:emp:2>",
                                    "<redacted:github-token:4>", "<redacted:github-token:7>"],
                              "z": "<redacted:github-token:4>"});
        assert_eq!(
            normalize_json(&set, A, incoming.clone()),
            normalize_json(&set, A, recorded)
        );
        let wrong = json!({"m": ["<redacted:github-token:7>", "<redacted:emp:2>",
                                 "<redacted:github-token:7>", "<redacted:github-token:7>"],
                           "z": "<redacted:github-token:4>"});
        assert_ne!(
            normalize_json(&set, A, incoming),
            normalize_json(&set, A, wrong)
        );
    }

    #[test]
    fn keys_after_escape_letters_in_decoded_strings_are_redacted() {
        let set = set();
        let mut ph = Placeholders::default();
        let mut v = json!({"tool_result": format!(r#"{{"out":"a\n{GH}\tb\u0001{GH2}"}}"#)});
        assert!(ph.redact_json(&set, &mut v));
        assert_eq!(
            v["tool_result"],
            r#"{"out":"a\n<redacted:github-token:1>\tb\u0001<redacted:github-token:2>"}"#
        );
    }

    #[test]
    fn escaped_secrets_are_redacted_like_the_plain_ones() {
        let set = spelling::set();
        let mut rng = Rng::default();
        for &(name, secret) in spelling::SECRETS {
            for depth in 1..=escapes::MAX_DEPTH {
                for _ in 0..40 {
                    let mut ph = Placeholders::default();
                    let spelled = rng.spell(secret, depth);
                    let mut v = json!([secret, format!(r#"{{"k": "x {spelled} y"}}"#)]);
                    assert!(ph.redact_json(&set, &mut v));
                    assert_eq!(
                        v,
                        json!([
                            format!("<redacted:{name}:1>"),
                            format!(r#"{{"k": "x <redacted:{name}:1> y"}}"#)
                        ]),
                        "{depth} deep: {spelled}"
                    );
                }
            }
        }
    }

    #[test]
    fn escapes_deeper_than_the_limit_are_not_read() {
        let set = spelling::set();
        let deep = Rng::default().spell_all(GH, escapes::MAX_DEPTH + 1);
        assert_eq!(Placeholders::default().redact(&set, &deep), None);
    }

    #[test]
    fn escaped_secrets_still_match_on_replay() {
        let set = spelling::set();
        let mut rng = Rng::default();
        for &(_, secret) in spelling::SECRETS {
            for depth in 1..=escapes::MAX_DEPTH {
                let real = json!({"a": rng.spell_all(secret, depth), "b": secret, "c": GH2});
                let mut recorded = real.clone();
                Placeholders::default().redact_json(&set, &mut recorded);
                assert_ne!(recorded["a"], real["a"]);
                let incoming = json!({"a": rng.spell(secret, depth), "b": secret, "c": GH2});
                assert_eq!(
                    normalize_json(&set, A, incoming),
                    normalize_json(&set, A, recorded.clone())
                );
                let other = json!({"a": rng.spell(GH2, depth), "b": secret, "c": GH2});
                assert_ne!(
                    normalize_json(&set, A, other),
                    normalize_json(&set, A, recorded)
                );
            }
        }
    }

    #[test]
    fn escaped_text_holding_no_secret_is_left_alone() {
        let set = spelling::set();
        for text in [
            r"\\u0067hp_abcdefghijklmnopqrstuvwxyz012345678",
            r"\u0041ghp_abc \ud800 \udc00 \ud83d\u0041 \u12 \u \x \\",
            r"C:\\new\\users\\table \u00e9\u4e2d",
            r"\u+067hp_abcdefghijklmnopqrstuvwxyz0123456789",
            r"\",
        ] {
            assert_eq!(Placeholders::default().redact(&set, text), None, "{text}");
        }
    }

    #[test]
    fn backslash_runs_are_read_with_the_right_parity() {
        let set = PatternSet::new(
            vec![Pattern::user("tok", "gXX[0-9]{4}", None).unwrap()],
            Vec::new(),
        );
        for run in 1..=33 {
            let text = format!("{}u0067XX1234", r"\".repeat(run));
            let out = Placeholders::default().redact(&set, &text);
            assert_eq!(out.is_some(), run % 8 != 0, "{run}: {out:?}");
        }
    }

    #[test]
    fn user_patterns_that_mention_backslashes_match_both_spellings() {
        let set = PatternSet::new(
            vec![Pattern::user("login", r"CORP\\[a-z]{5}", None).unwrap()],
            Vec::new(),
        );
        assert_eq!(
            Placeholders::default()
                .redact(
                    &set,
                    r"as CORP\nadia, CORP\\nadia, CORP\u005cnadia or CORP\nbobby"
                )
                .unwrap(),
            "as <redacted:login:1>, <redacted:login:1>, <redacted:login:1> or <redacted:login:2>y"
        );
    }

    #[test]
    fn an_escaped_secret_overlapping_a_plain_match_is_one_span() {
        let set = with_bearer();
        let out = Placeholders::default()
            .redact(&set, &format!(r"Bearer abcdefgh-\u0073{} end", &KEY[1..]))
            .unwrap();
        assert_eq!(out, "<redacted:bearer:1> end");
    }

    #[test]
    fn numbers_matching_a_pattern_become_placeholders_and_still_match() {
        let set = PatternSet::new(
            vec![Pattern::user("acct", "[0-9]{12}", None).unwrap()],
            Vec::new(),
        );
        let real: Value = serde_json::from_str(r#"{"acct": 123456789012, "n": 1.5}"#).unwrap();
        let mut recorded = real.clone();
        assert!(Placeholders::default().redact_json(&set, &mut recorded));
        assert_eq!(recorded, json!({"acct": "<redacted:acct:1>", "n": 1.5}));
        assert_eq!(
            normalize_json(&set, A, real),
            normalize_json(&set, A, recorded.clone())
        );
        let other: Value = serde_json::from_str(r#"{"acct": 999999999999, "n": 1.5}"#).unwrap();
        assert_eq!(
            normalize_json(&set, A, other),
            normalize_json(&set, A, recorded)
        );
    }
}
