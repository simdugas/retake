use super::*;
use crate::redact::patterns::{BUILTINS, Pattern};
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

/// Runs `events` through a stage; returns what it released, in order.
fn run(events: Vec<StreamEvent>) -> Vec<StreamEvent> {
    let mut s = stage();
    let mut out = Vec::new();
    for e in events {
        s.push(e, &mut out);
    }
    s.finish(&mut out);
    out
}

/// The streamed strings of block `index`, per event.
fn pieces(out: &[StreamEvent], index: u64, field: &str) -> Vec<String> {
    out.iter()
        .map(data)
        .filter(|d| d["index"] == index && d["type"] == "content_block_delta")
        .map(|d| d["delta"][field].as_str().unwrap().to_owned())
        .collect()
}

/// Splits `text` into pieces at the given byte offsets.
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

#[test]
fn escape_widening() {
    let hay = r#"ab\"cd\u00e9f"#;
    assert_eq!(widen_escapes(hay, 3, 5, 0), (2, 5));
    assert_eq!(widen_escapes(hay, 0, 3, 0), (0, 4));
    assert_eq!(widen_escapes(hay, 0, 8, 0), (0, 12));
    assert_eq!(widen_escapes(hay, 0, 2, 0), (0, 2));
}

const SLACK: &str = "xoxb-123456789012-1234567890123-AbCdEfGhIjKl";
const GH: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

/// Runs `events` through a stage with `set`.
fn run_with(set: PatternSet, events: Vec<StreamEvent>) -> Vec<StreamEvent> {
    let mut s = RedactingStage::new(Arc::new(set), Arc::default());
    let mut out = Vec::new();
    for e in events {
        s.push(e, &mut out);
    }
    s.finish(&mut out);
    out
}

/// One text delta per `size` bytes of `text`, then the block's stop.
fn deltas(text: &str, size: usize) -> Vec<StreamEvent> {
    let at: Vec<usize> = (size..text.len()).step_by(size).collect();
    let mut events: Vec<_> = split(text, &at).iter().map(|p| text_delta(0, p)).collect();
    events.push(stop(0));
    events
}

/// The released events as take records, for the final scan.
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
    // Two 8-byte patterns that overlap by one byte, chained well past the window (16).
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
