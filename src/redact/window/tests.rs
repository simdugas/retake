use super::*;
use crate::redact::patterns::{BUILTINS, Pattern};
use crate::redact::spelling::{self, Rng};
use serde_json::json;
use std::time::Duration;

const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ_-xyz";

/// Compiled once: the PEM pattern's bounded repetition is costly to build.
static SET: std::sync::LazyLock<Arc<PatternSet>> = std::sync::LazyLock::new(|| {
    Arc::new(PatternSet::new(
        Vec::new(),
        BUILTINS.iter().map(Pattern::builtin).collect(),
    ))
});

fn stage() -> RedactingStage {
    RedactingStage::new(Arc::clone(&SET), Arc::default())
}

fn event(data: Value) -> StreamEvent {
    StreamEvent {
        offset: Duration::ZERO,
        event: data["type"].as_str().map(str::to_owned),
        id: None,
        data: Some(data.to_string()),
    }
}

fn text_delta(index: u64, text: &str) -> StreamEvent {
    event(json!({"type": "content_block_delta", "index": index,
                 "delta": {"type": "text_delta", "text": text}}))
}

fn json_delta(index: u64, fragment: &str) -> StreamEvent {
    event(json!({"type": "content_block_delta", "index": index,
                 "delta": {"type": "input_json_delta", "partial_json": fragment}}))
}

fn stop(index: u64) -> StreamEvent {
    event(json!({"type": "content_block_stop", "index": index}))
}

fn data(e: &StreamEvent) -> Value {
    serde_json::from_str(e.data.as_deref().unwrap()).unwrap()
}

fn run(events: Vec<StreamEvent>) -> Vec<StreamEvent> {
    let mut s = stage();
    let mut out = Vec::new();
    for e in events {
        s.push(e, &mut out);
    }
    s.finish(&mut out);
    out
}

fn pieces(out: &[StreamEvent], index: u64, field: &str) -> Vec<String> {
    out.iter()
        .map(data)
        .filter(|d| d["index"] == index && d["type"] == "content_block_delta")
        .map(|d| d["delta"][field].as_str().unwrap().to_owned())
        .collect()
}

fn split(text: &str, at: &[usize]) -> Vec<String> {
    let mut out = Vec::new();
    let mut last = 0;
    for &i in at {
        out.push(text[last..i].to_owned());
        last = i;
    }
    out.push(text[last..].to_owned());
    out
}

#[test]
fn secret_split_across_two_events() {
    let text = format!("my key is {KEY} ok");
    let parts = split(&text, &[20]);
    let out = run(vec![
        text_delta(0, &parts[0]),
        text_delta(0, &parts[1]),
        stop(0),
    ]);
    let got = pieces(&out, 0, "text");
    assert_eq!(got[0], "my key is <redacted:anthropic-api-key:1>");
    assert_eq!(got[1], " ok");
    assert_eq!(out.len(), 3);
}

#[test]
fn secret_split_across_three_events() {
    let text = format!("a {KEY} b");
    let parts = split(&text, &[10, 30]);
    let out = run(vec![
        text_delta(0, &parts[0]),
        text_delta(0, &parts[1]),
        text_delta(0, &parts[2]),
        stop(0),
    ]);
    assert_eq!(
        pieces(&out, 0, "text"),
        ["a <redacted:anthropic-api-key:1>", "", " b"]
    );
}

#[test]
fn every_split_point_is_caught() {
    let text = format!("x {KEY} y {KEY} z");
    for i in 1..text.len() {
        for j in (i + 1..text.len()).step_by(23) {
            let parts = split(&text, &[i, j]);
            let mut events: Vec<_> = parts.iter().map(|p| text_delta(0, p)).collect();
            events.push(stop(0));
            let out = run(events);
            let joined = pieces(&out, 0, "text").concat();
            assert_eq!(
                joined, "x <redacted:anthropic-api-key:1> y <redacted:anthropic-api-key:1> z",
                "split at {i}, {j}"
            );
        }
    }
}

#[test]
fn secret_in_tool_input_json_fragments() {
    let input = json!({"command": format!("export ANTHROPIC_API_KEY={KEY}"), "n": 1}).to_string();
    let parts = split(&input, &[5, 40, 60]);
    let mut events: Vec<_> = parts.iter().map(|p| json_delta(1, p)).collect();
    events.push(stop(1));
    let out = run(events);
    let joined = pieces(&out, 1, "partial_json").concat();
    let parsed: Value = serde_json::from_str(&joined).unwrap();
    assert_eq!(
        parsed,
        json!({"command": "export ANTHROPIC_API_KEY=<redacted:anthropic-api-key:1>", "n": 1})
    );
    assert!(
        !out.iter()
            .any(|e| e.data.as_deref().unwrap().contains("abcdefghij"))
    );
}

#[test]
fn pem_key_in_a_json_fragment_keeps_the_json_valid() {
    let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\nBKcwggSjAgEAAoIBAQC7\n-----END PRIVATE KEY-----";
    let input = json!({"key": pem, "after": "\"quoted\""}).to_string();
    for i in (1..input.len()).step_by(3) {
        let parts = split(&input, &[i]);
        let out = run(vec![
            json_delta(0, &parts[0]),
            json_delta(0, &parts[1]),
            stop(0),
        ]);
        let joined = pieces(&out, 0, "partial_json").concat();
        let parsed: Value =
            serde_json::from_str(&joined).unwrap_or_else(|e| panic!("{i}: {e}: {joined}"));
        assert_eq!(parsed["key"], "<redacted:pem-private-key:1>", "{i}");
        assert_eq!(parsed["after"], "\"quoted\"");
    }
}

#[test]
fn same_secret_twice_gets_the_same_placeholder() {
    let first = format!("{KEY} and ");
    let out = run(vec![
        text_delta(0, &first[..15]),
        text_delta(0, &first[15..]),
        text_delta(0, KEY),
        stop(0),
    ]);
    assert_eq!(
        pieces(&out, 0, "text").concat(),
        "<redacted:anthropic-api-key:1> and <redacted:anthropic-api-key:1>"
    );
}

#[test]
fn keeps_order_and_holds_back_only_the_window() {
    let mut s = stage();
    let mut out = Vec::new();
    s.push(event(json!({"type": "message_start"})), &mut out);
    assert_eq!(out.len(), 1, "events outside content blocks are not held");
    s.push(text_delta(0, "Hello"), &mut out);
    s.push(event(json!({"type": "ping"})), &mut out);
    assert_eq!(
        out.len(),
        1,
        "the delta is held, and the ping waits behind it"
    );
    let long = "word ".repeat(s.window / 5 + 2);
    s.push(text_delta(0, &long), &mut out);
    let names: Vec<_> = out.iter().map(|e| e.event.clone().unwrap()).collect();
    assert_eq!(names, ["message_start", "content_block_delta", "ping"]);
    s.push(stop(0), &mut out);
    assert_eq!(out.len(), 5, "the block's stop releases the rest");
    s.finish(&mut out);
    assert_eq!(out.len(), 5);
}

#[test]
fn blocks_are_windowed_separately() {
    let text = format!("k={KEY}");
    let out = run(vec![
        text_delta(0, &text[..9]),
        json_delta(1, "{\"a\":"),
        text_delta(0, &text[9..]),
        stop(0),
        stop(1),
    ]);
    assert_eq!(
        pieces(&out, 0, "text").concat(),
        "k=<redacted:anthropic-api-key:1>"
    );
    assert_eq!(pieces(&out, 1, "partial_json"), ["{\"a\":"]);
}

const SLACK: &str = "xoxb-123456789012-1234567890123-AbCdEfGhIjKl";
const GH: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

fn run_with(set: PatternSet, events: Vec<StreamEvent>) -> Vec<StreamEvent> {
    let mut s = RedactingStage::new(Arc::new(set), Arc::default());
    let mut out = Vec::new();
    for e in events {
        s.push(e, &mut out);
    }
    s.finish(&mut out);
    out
}

fn deltas(text: &str, size: usize) -> Vec<StreamEvent> {
    let at: Vec<usize> = (size..text.len()).step_by(size).collect();
    let mut events: Vec<_> = split(text, &at).iter().map(|p| text_delta(0, p)).collect();
    events.push(stop(0));
    events
}

fn as_take(out: &[StreamEvent]) -> String {
    out.iter()
        .map(|e| {
            format!(
                "{}\n",
                json!({"type": "event", "exchange": 0, "data": data(e)})
            )
        })
        .collect()
}

#[test]
fn overlapping_builtins_split_across_events() {
    let text = format!("t {SLACK}-{GH} u");
    for size in [1, 3, 7, 40] {
        let out = run(deltas(&text, size));
        let joined = pieces(&out, 0, "text").concat();
        assert_eq!(joined, "t <redacted:slack-token:1> u", "{size}-byte deltas");
        let findings = crate::redact::scan::scan(&SET, as_take(&out).as_bytes()).unwrap();
        assert!(findings.is_empty(), "{findings:?}");
    }
}

#[test]
fn a_chain_of_overlaps_longer_than_the_window_is_redacted() {
    let set = || {
        PatternSet::new(
            vec![
                Pattern::user("p1", r"A[0-9]{7}", None).unwrap(),
                Pattern::user("p2", r"9[A-Z]{7}", None).unwrap(),
            ],
            Vec::new(),
        )
    };
    let chain = format!("A000000{}9CCCCCCC", "9CCCCCCA000000".repeat(10));
    let text = format!("x {chain} y");
    let placeholder = regex::Regex::new(r"<redacted:p[12]:[0-9]+>").unwrap();
    for size in [1, 2, 5, 13, 200] {
        let out = run_with(set(), deltas(&text, size));
        let joined = pieces(&out, 0, "text").concat();
        assert_eq!(
            placeholder.replace_all(&joined, ""),
            "x  y",
            "{size}-byte deltas: {joined}"
        );
        let findings = crate::redact::scan::scan(&set(), as_take(&out).as_bytes()).unwrap();
        assert!(findings.is_empty(), "{findings:?}");
    }
}

fn reassembled(set: PatternSet, fragments: &[&str]) -> String {
    let mut events: Vec<_> = fragments.iter().map(|p| json_delta(0, p)).collect();
    events.push(stop(0));
    pieces(&run_with(set, events), 0, "partial_json").concat()
}

#[test]
fn keys_after_a_json_escape_letter_are_caught_at_every_split() {
    let set = || PatternSet::new(Vec::new(), SET.patterns().to_vec());
    let aws = "AKIAIOSFODNN7EXAMPLE";
    for (name, key) in [("github-token", GH), ("aws-access-key-id", aws)] {
        for escape in ["\n", "\t", "\u{1}", "\""] {
            let input = json!({"content": format!("line1{escape}{key}{escape}line3")}).to_string();
            for i in 1..input.len() {
                let parts = split(&input, &[i]);
                let joined = reassembled(set(), &[&parts[0], &parts[1]]);
                let parsed: Value = serde_json::from_str(&joined)
                    .unwrap_or_else(|e| panic!("{name} {escape:?} split {i}: {e}: {joined}"));
                assert_eq!(
                    parsed["content"],
                    format!("line1{escape}<redacted:{name}:1>{escape}line3"),
                    "{escape:?} split {i}"
                );
            }
        }
    }
}

#[test]
fn a_match_after_a_dangling_backslash_keeps_the_json_valid() {
    let set = || {
        PatternSet::new(
            vec![Pattern::user("n", "n[0-9]{8}", None).unwrap()],
            Vec::new(),
        )
    };
    let joined = reassembled(set(), &[r#"{"a":"x\"#, r#"n12345678"}"#]);
    let parsed: Value = serde_json::from_str(&joined).unwrap_or_else(|e| panic!("{e}: {joined}"));
    assert!(
        !parsed["a"].as_str().unwrap().contains("12345678"),
        "{joined}"
    );
    let input = r#"{"a":"xAn12345678\n12345678"}"#;
    for i in 1..input.len() {
        let parts = split(input, &[i]);
        let joined = reassembled(set(), &[&parts[0], &parts[1]]);
        let parsed: Value =
            serde_json::from_str(&joined).unwrap_or_else(|e| panic!("split {i}: {e}: {joined}"));
        assert!(
            !parsed["a"].as_str().unwrap().contains("12345678"),
            "{joined}"
        );
    }
}

/// `parts` through a stage, as one block, and each event redacted as the take writer
/// does: its text as written, which the final scan must accept.
fn written(set: &Arc<PatternSet>, field: &str, parts: &[String]) -> String {
    let placeholders: Arc<Mutex<Placeholders>> = Arc::default();
    let mut s = RedactingStage::new(Arc::clone(set), Arc::clone(&placeholders));
    let mut out = Vec::new();
    for p in parts {
        let delta = match field {
            "text" => text_delta(0, p),
            _ => json_delta(0, p),
        };
        s.push(delta, &mut out);
    }
    s.push(stop(0), &mut out);
    assert_eq!(out.len(), parts.len() + 1);
    for e in &mut out {
        let mut v = data(e);
        placeholders.lock().unwrap().redact_json(set, &mut v);
        e.data = Some(v.to_string());
    }
    let findings = crate::redact::scan::scan(set, as_take(&out).as_bytes()).unwrap();
    assert!(findings.is_empty(), "{field}: {findings:?}: {parts:?}");
    pieces(&out, 0, field).concat()
}

fn small_set() -> Arc<PatternSet> {
    Arc::new(spelling::set())
}

#[test]
fn escaped_secrets_are_caught_at_every_split() {
    let set = small_set();
    let mut rng = Rng::default();
    for &(name, secret) in spelling::SECRETS {
        for depth in 1..=escapes::MAX_DEPTH {
            let input = format!(r#"{{"a":"x {}. {secret}"}}"#, rng.spell(secret, depth));
            for i in (1..input.len())
                .step_by(2 * depth - 1)
                .filter(|i| input.is_char_boundary(*i))
            {
                for field in ["text", "partial_json"] {
                    assert_eq!(
                        written(&set, field, &split(&input, &[i])),
                        format!(r#"{{"a":"x <redacted:{name}:1>. <redacted:{name}:1>"}}"#),
                        "{field}, {depth} deep, split at {i}: {input}"
                    );
                }
            }
        }
    }
}

#[test]
fn wholly_escaped_secrets_longer_than_the_raw_window_are_caught() {
    let set = small_set();
    let mut rng = Rng::default();
    let after = "z".repeat(set.window() * 2);
    for &(name, secret) in spelling::SECRETS {
        for depth in 1..=escapes::MAX_DEPTH {
            let spelled = rng.spell_all(secret, depth);
            assert!(spelled.len() > set.window() * 2, "{}", spelled.len());
            let input = format!(r#"{{"a":"{spelled} {after}"}}"#);
            for size in spelling::sizes(&[1, 2, 5, 64], depth) {
                for field in ["text", "partial_json"] {
                    assert_eq!(
                        written(&set, field, &spelling::chunks(&input, size)),
                        format!(r#"{{"a":"<redacted:{name}:1> {after}"}}"#),
                        "{field}, {depth} deep, {size}-byte deltas"
                    );
                }
            }
        }
    }
}

#[test]
fn random_escaped_text_is_redacted_and_stays_valid_json() {
    let set = small_set();
    let mut rng = Rng::default();
    let others = [
        "\\",
        "\\\\\\",
        "\"",
        "\n",
        "\u{e9}",
        "\u{1f600}",
        "u0067hp_",
        " ",
        "/",
        "word",
    ];
    for round in 0..100 {
        let mut value = String::new();
        let mut secrets = 0;
        for _ in 0..rng.below(12) {
            if rng.below(3) == 0 {
                let secret = spelling::SECRETS[rng.below(spelling::SECRETS.len())].1;
                let depth = rng.below(escapes::MAX_DEPTH);
                value.push_str(&format!(" {} ", rng.spell(secret, depth)));
                secrets += 1;
            } else {
                value.push_str(others[rng.below(others.len())]);
            }
        }
        let input = format!(r#"{{"a":"{}"}}"#, rng.spell(&value, 1));
        let size = 1 + rng.below(40);
        let parts = spelling::chunks(&input, size);
        let joined = written(&set, "partial_json", &parts);
        let parsed: Value = serde_json::from_str(&joined)
            .unwrap_or_else(|e| panic!("round {round}: {e}: {joined}: {parts:?}"));
        assert_eq!(
            parsed["a"].as_str().unwrap().matches("<redacted:").count(),
            secrets,
            "round {round}: {joined}"
        );
        written(&set, "text", &parts);
    }
}

#[test]
fn any_mix_of_backslashes_and_secrets_is_handled() {
    let set = small_set();
    let mut rng = Rng::default();
    let bits = [
        "\\",
        "\\",
        "\\\\",
        "u",
        "0067",
        "hp_",
        "d83d",
        "dc",
        "00",
        "g",
        "\"",
        "\u{1f600}",
        "x",
    ];
    for _ in 0..150 {
        let mut parts = Vec::new();
        for _ in 0..rng.below(60) {
            parts.push(if rng.below(12) == 0 {
                rng.spell(spelling::SECRETS[0].1, 1)
            } else {
                bits[rng.below(bits.len())].to_owned()
            });
        }
        written(&set, "partial_json", &parts);
        written(&set, "text", &parts);
    }
}

#[test]
fn a_block_of_escapes_is_written_before_it_ends() {
    let mut rng = Rng::default();
    for depth in 0..=escapes::MAX_DEPTH {
        let mut s = RedactingStage::new(small_set(), Arc::default());
        let mut out = Vec::new();
        for n in 0..s.window * 3 {
            s.push(json_delta(0, &rng.spell_all("a", depth)), &mut out);
            assert!(s.queue.len() <= s.window + 2, "{depth} deep");
            assert_eq!(out.len() + s.queue.len(), n + 1);
        }
        assert!(out.len() >= s.window, "{depth} deep: {}", out.len());
    }
}

#[test]
fn a_chain_of_escaped_overlaps_longer_than_the_window_is_redacted() {
    let set = Arc::new(PatternSet::new(
        vec![
            Pattern::user("p1", r"A[0-9]{7}", None).unwrap(),
            Pattern::user("p2", r"9[A-Z]{7}", None).unwrap(),
        ],
        Vec::new(),
    ));
    let chain = format!("A000000{}9CCCCCCC", "9CCCCCCA000000".repeat(10));
    let placeholder = regex::Regex::new(r"<redacted:p[12]:[0-9]+>").unwrap();
    let mut rng = Rng::default();
    for depth in 1..=escapes::MAX_DEPTH {
        let text = format!("x {} y", rng.spell(&chain, depth));
        for size in [1, 2, 5, 13, 200] {
            let joined = written(&set, "partial_json", &spelling::chunks(&text, size));
            assert_eq!(
                placeholder.replace_all(&joined, ""),
                "x  y",
                "{depth} deep, {size}-byte deltas: {joined}"
            );
        }
    }
}
