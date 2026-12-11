//! The final scan (ADR 0005 item 8): a backstop run over a finished `.partial` before it
//! becomes a take. It reads the file back line by line and looks for any pattern match
//! outside placeholders: in every JSON string (keys included) and number, and in each
//! content block's streamed text joined across events, with a window-sized tail so memory
//! stays bounded. The tail is measured with its escapes decoded and cut only between
//! them, so it is read through them as the window reads them ([`super::escapes`]).
//!
//! Findings name the pattern and the line, never the value.

use super::patterns::PatternSet;
use super::{Token, tokens};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::io::BufRead;

/// A pattern match the redaction missed: the line it is on and the pattern's name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub line: usize,
    pub pattern: String,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.pattern)
    }
}

/// `findings` as one comma-separated list, for messages.
pub fn describe(findings: &[Finding]) -> String {
    findings
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Scans a take file. Returns its findings in line order.
pub fn scan(set: &PatternSet, reader: impl BufRead) -> anyhow::Result<Vec<Finding>> {
    let mut findings = BTreeSet::new();
    let window = set.window() + super::escapes::MARGIN;
    let mut blocks: HashMap<DeltaStream, String> = HashMap::new();
    for (n, line) in reader.lines().enumerate() {
        let line = line?;
        let number = n + 1;
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let mut found = Vec::new();
        strings(set, &record, &mut found);
        if let Some((key, piece)) = delta(&record) {
            let tail = blocks.entry(key).or_default();
            let old = tail.len();
            tail.push_str(piece);
            for (range, token) in tokens(set, tail) {
                if let Token::Secret { name, .. } = token
                    && range.end > old
                {
                    found.push(name.to_owned());
                }
            }
            tail.drain(..super::escapes::tail_start(tail, window));
        }
        for pattern in found {
            findings.insert(Finding {
                line: number,
                pattern,
            });
        }
    }
    Ok(findings.into_iter().collect())
}

fn strings(set: &PatternSet, value: &Value, found: &mut Vec<String>) {
    let check = |s: &str, found: &mut Vec<String>| {
        for (_, token) in tokens(set, s) {
            if let Token::Secret { name, .. } = token {
                found.push(name.to_owned());
            }
        }
    };
    match value {
        Value::String(s) => check(s, found),
        Value::Number(n) => check(&n.to_string(), found),
        Value::Array(items) => items.iter().for_each(|v| strings(set, v, found)),
        Value::Object(map) => {
            for (k, v) in map {
                check(k, found);
                strings(set, v, found);
            }
        }
        _ => {}
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct DeltaStream {
    exchange: u64,
    index: u64,
    field: &'static str,
}

fn delta(record: &Value) -> Option<(DeltaStream, &str)> {
    if record.get("type")?.as_str()? != "event" {
        return None;
    }
    let exchange = record.get("exchange")?.as_u64()?;
    let data = record.get("data")?;
    let index = data.get("index")?.as_u64()?;
    let delta = data.get("delta")?.as_object()?;
    for field in ["text", "partial_json", "thinking", "signature"] {
        if let Some(text) = delta.get(field).and_then(Value::as_str) {
            let stream = DeltaStream {
                exchange,
                index,
                field,
            };
            return Some((stream, text));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::patterns::{BUILTINS, Pattern};
    use super::*;
    use serde_json::json;

    const GH: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

    fn set() -> PatternSet {
        let builtins = BUILTINS
            .iter()
            .filter(|b| b.name != "pem-private-key")
            .map(Pattern::builtin)
            .collect();
        PatternSet::new(Vec::new(), builtins)
    }

    fn lines(records: &[Value]) -> String {
        records.iter().map(|r| format!("{r}\n")).collect()
    }

    fn event(exchange: u64, index: u64, text: &str) -> Value {
        json!({"type": "event", "exchange": exchange, "offset_ms": 0,
               "data": {"type": "content_block_delta", "index": index,
                        "delta": {"type": "text_delta", "text": text}}})
    }

    #[test]
    fn clean_takes_pass() {
        let text = lines(&[
            json!({"type": "header"}),
            json!({"type": "request", "body": {"k": "<redacted:github-token:1>"}}),
            event(0, 0, "<redacted:github-token:1> and more"),
        ]);
        assert!(scan(&set(), text.as_bytes()).unwrap().is_empty());
    }

    fn named(findings: Vec<Finding>) -> Vec<String> {
        findings.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn base64_data_is_scanned_like_any_string() {
        let text = lines(&[
            json!({"type": "header"}),
            json!({"type": "request", "body": {"source": {"type": "base64", "data": GH}}}),
        ]);
        assert_eq!(
            named(scan(&set(), text.as_bytes()).unwrap()),
            ["line 2: github-token"]
        );
    }

    #[test]
    fn redacted_overlapping_secrets_pass_and_raw_ones_fail() {
        let set = PatternSet::new(
            vec![Pattern::user("bearer", r"Bearer [A-Za-z0-9._-]{8,40}", None).unwrap()],
            set().patterns().to_vec(),
        );
        let key = format!("sk-ant-api03-{}", "x1Y2".repeat(16));
        let slack = "xoxb-123456789012-1234567890123-AbCdEfGhIjKl";
        let raw = json!({"type": "request", "body": {"h": format!("Bearer {key}"),
                                                     "t": format!("{slack}-{GH}")}});
        let mut redacted = raw.clone();
        crate::redact::Placeholders::default().redact_json(&set, &mut redacted);
        assert!(!redacted.to_string().contains("x1Y2"), "{redacted}");
        assert!(!redacted.to_string().contains(&GH[4..]), "{redacted}");
        let text = lines(&[json!({"type": "header"}), redacted]);
        assert!(scan(&set, text.as_bytes()).unwrap().is_empty());
        let text = lines(&[json!({"type": "header"}), raw]);
        assert_eq!(
            named(scan(&set, text.as_bytes()).unwrap()),
            ["line 2: bearer", "line 2: slack-token"]
        );
    }

    #[test]
    fn finds_secrets_in_strings_keys_and_across_events() {
        let text = lines(&[
            json!({"type": "header"}),
            json!({"type": "request", "headers": [["x", format!("t {GH}")]]}),
            json!({"type": "response", "body": {GH: 1}}),
            event(0, 0, &GH[..10]),
            event(1, 0, &GH[..10]),
            event(0, 0, &GH[10..]),
        ]);
        let found = named(scan(&set(), text.as_bytes()).unwrap());
        assert_eq!(
            found,
            [
                "line 2: github-token",
                "line 3: github-token",
                "line 6: github-token"
            ]
        );
        assert!(!found.concat().contains(GH));
    }

    #[test]
    fn finds_keys_after_json_escape_letters() {
        let json_event = |text: &str| {
            json!({"type": "event", "exchange": 0, "offset_ms": 0,
                   "data": {"type": "content_block_delta", "index": 0,
                            "delta": {"type": "input_json_delta", "partial_json": text}}})
        };
        let raw = format!(r#"{{"content":"line1\n{GH}\nline3"}}"#);
        let text = lines(&[
            json!({"type": "header"}),
            json_event(&raw[..20]),
            json_event(&raw[20..]),
            json!({"type": "response", "body": format!(r#"{{"c":"x\n{GH}"}}"#)}),
        ]);
        assert_eq!(
            named(scan(&set(), text.as_bytes()).unwrap()),
            ["line 3: github-token", "line 4: github-token"]
        );
    }

    #[test]
    fn finds_escaped_secrets_split_across_events() {
        use super::super::escapes::MAX_DEPTH;
        use super::super::spelling::{self, Rng};
        let set = spelling::set();
        let mut rng = Rng::default();
        for &(name, secret) in spelling::SECRETS {
            for depth in 1..=MAX_DEPTH {
                let spelled = rng.spell_all(secret, depth);
                let filler = rng.spell(&"filler ".repeat(40), depth);
                let text = format!("{filler}{spelled} end");
                for size in spelling::sizes(&[1, 5, 64], depth) {
                    let mut records = vec![json!({"type": "header"})];
                    let deltas = spelling::chunks(&text, size);
                    records.extend(deltas.iter().map(|c| event(0, 0, c)));
                    records.push(json!({"type": "response", "body": format!("x {spelled}")}));
                    let found = scan(&set, lines(&records).as_bytes()).unwrap();
                    assert_eq!(
                        found.last().map(|f| f.line),
                        Some(records.len()),
                        "{name}, {depth} deep"
                    );
                    assert!(
                        found.iter().any(|f| f.line < records.len()),
                        "{name}, {depth} deep, {size}-byte deltas"
                    );
                    assert!(found.iter().all(|f| f.pattern == name), "{found:?}");
                }
            }
        }
    }

    #[test]
    fn finds_secrets_in_json_numbers() {
        let set = PatternSet::new(
            vec![Pattern::user("acct", "[0-9]{12}", None).unwrap()],
            Vec::new(),
        );
        let body: Value = serde_json::from_str(r#"{"acct": 123456789012}"#).unwrap();
        let text = lines(&[
            json!({"type": "header"}),
            json!({"type": "request", "body": body}),
        ]);
        assert_eq!(
            named(scan(&set, text.as_bytes()).unwrap()),
            ["line 2: acct"]
        );
    }
}
