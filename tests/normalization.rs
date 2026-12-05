//! End-to-end tests of matcher normalization rules (ADR 0008) through the real `retake`
//! binary: record against a local mock upstream, then replay requests that differ in
//! ways the rules should (or should not) hide. Nothing here contacts the internet.
#![cfg(unix)]

use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

fn retake() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_RECORD_ANTHROPIC_URL",
        "RETAKE_CONFIG",
        "RETAKE_VERBOSE",
        "ANTHROPIC_BASE_URL",
    ] {
        cmd.env_remove(var);
    }
    cmd.stdin(Stdio::null());
    cmd
}

fn run(cmd: &mut Command) -> (Output, String) {
    let out = cmd.output().expect("run retake");
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    eprintln!("--- retake stderr ---\n{err}");
    (out, err)
}

/// Answers every request with a new message ID.
struct Counter(AtomicU32);

impl Respond for Counter {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        ResponseTemplate::new(200)
            .insert_header("content-type", "application/json")
            .set_body_string(
                json!({"id": format!("msg_{n}"), "type": "message", "role": "assistant",
                       "content": [{"type": "text", "text": format!("answer {n}")}]})
                .to_string(),
            )
    }
}

/// A shell script POSTing each body (written to files in `dir`) through the proxy; the
/// responses go to `<dir>/<prefix><i>.out`.
fn script(dir: &Path, prefix: &str, bodies: &[Value]) -> String {
    let mut s = String::from("set -e\n");
    for (i, body) in bodies.iter().enumerate() {
        let file = dir.join(format!("{prefix}{i}.json"));
        std::fs::write(&file, body.to_string()).unwrap();
        s.push_str(&format!(
            "curl -sS --noproxy '*' -o '{dir}/{prefix}{i}.out' -X POST \"$ANTHROPIC_BASE_URL/v1/messages\" \
             -H 'x-api-key: k' -H 'anthropic-version: 2023-06-01' -H 'content-type: application/json' \
             --data-binary @'{file}'\n",
            dir = dir.display(),
            file = file.display(),
        ));
    }
    s
}

async fn record(dir: &Path, bodies: &[Value]) {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::method("POST"))
        .respond_with(Counter(AtomicU32::new(0)))
        .mount(&server)
        .await;
    let (out, _) = run(retake()
        .args(["record", "--yes", "--takes-dir"])
        .arg(dir.join("takes"))
        .args(["--record-anthropic-url", &server.uri(), "--", "sh", "-c"])
        .arg(script(dir, "rec", bodies)));
    assert!(out.status.success());
}

fn replay(dir: &Path, bodies: &[Value], extra: &[&str]) -> (Output, String) {
    run(retake()
        .arg("replay")
        .args(extra)
        .arg("--takes-dir")
        .arg(dir.join("takes"))
        .args(["--", "sh", "-c"])
        .arg(script(dir, "rep", bodies)))
}

fn served(dir: &Path, i: usize) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join(format!("rep{i}.out"))).unwrap()).unwrap()
}

const KEY1: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
const KEY2: &str = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

const TOOLS_AB: &str = r#"[{"name": "a", "input_schema": {}}, {"name": "b", "input_schema": {}}]"#;

fn agent_turn(system: &str, tool_result: &str, tools: &str, text: &str) -> Value {
    json!({
        "model": "claude-test",
        "max_tokens": 64,
        "system": system,
        "tools": serde_json::from_str::<Value>(tools).unwrap(),
        "messages": [
            {"role": "user", "content": text},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_1", "name": "a", "input": {}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": tool_result}
            ]}
        ]
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn built_ins_hide_run_to_run_noise_and_the_summary_counts_them() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let base = |system: &str, result: &str, tools: &str, text: &str| {
        agent_turn(system, result, tools, text)
    };
    let recorded = [
        // A timestamp in the system prompt.
        base("Now: 2026-12-01T09:00:00Z", "ok", TOOLS_AB, "one"),
        // A UUID generated per run, in a JSON tool result serialized differently.
        base(
            "s",
            r#"{"job": "123e4567-e89b-12d3-a456-426614174000", "state": "done"}"#,
            TOOLS_AB,
            "two",
        ),
        // Windows line endings.
        base("line 1\r\nline 2", "ok", TOOLS_AB, "three"),
        // Tool definitions in another order.
        base("s", "ok", TOOLS_AB, "four"),
        // Exactly the same.
        base("s", "ok", TOOLS_AB, "five"),
        // Secrets: recorded as <redacted:github-token:1> and :2 (numbered per take),
        // compared as :1 in each request (numbered per request). The two are identical
        // requests, served in recorded order, and only redaction differs, so both count
        // as exact; redaction never triggers the guard.
        base("s", "ok", TOOLS_AB, KEY1),
        base("s", "ok", TOOLS_AB, KEY2),
    ];
    record(d, &recorded).await;

    let tools_ba = r#"[{"name": "b", "input_schema": {}}, {"name": "a", "input_schema": {}}]"#;
    let sent = [
        base("Now: 2026-12-05T17:45:12Z", "ok", TOOLS_AB, "one"),
        base(
            "s",
            r#"{"state":"done","job":"9f1c2d3e-0000-4abc-8def-0123456789ab"}"#,
            TOOLS_AB,
            "two",
        ),
        base("line 1\nline 2", "ok", TOOLS_AB, "three"),
        base("s", "ok", tools_ba, "four"),
        base("s", "ok", TOOLS_AB, "five"),
        base("s", "ok", TOOLS_AB, KEY1),
        base("s", "ok", TOOLS_AB, KEY2),
    ];
    let (out, err) = replay(d, &sent, &["--verbose"]);
    assert!(out.status.success(), "{err}");
    for i in 0..7 {
        assert_eq!(served(d, i)["id"], format!("msg_{i}"));
    }
    assert!(
        err.contains(
            "retake: matches: 3 exact, 4 with rules (crlf 1, embedded-json 1, \
             iso-timestamp 1, unordered-tool-definitions 1, uuid 1)"
        ),
        "{err}"
    );
    // --verbose shows each raw difference a rule hid.
    assert!(
        err.contains("matched recorded exchange #0 with rule(s) iso-timestamp"),
        "{err}"
    );
    assert!(
        err.contains(
            r#"system: recorded "Now: 2026-12-01T09:00:00Z", request "Now: 2026-12-05T17:45:12Z""#
        ),
        "{err}"
    );
    // Rules that never fired are not mentioned, nor is redaction.
    assert!(!err.contains("temp-path"), "{err}");
    assert!(!err.contains("redaction"), "{err}");

    // Without --verbose the hidden differences are not printed.
    let (out, err) = replay(d, &sent, &[]);
    assert!(out.status.success());
    assert!(!err.contains("differences hidden"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn reusing_an_id_where_the_recording_generated_one_still_mismatches() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let (u1, u2, u3) = (
        "11111111-1111-4111-8111-111111111111",
        "22222222-2222-4222-8222-222222222222",
        "33333333-3333-4333-8333-333333333333",
    );
    let turn = |a: &str, b: &str| {
        agent_turn(
            "s",
            &format!(r#"{{"created": "{a}", "parent": "{b}"}}"#),
            TOOLS_AB,
            "go",
        )
    };
    record(d, &[turn(u1, u2)]).await;
    // Fresh but distinct IDs match.
    let (out, err) = replay(d, &[turn(u3, u1)], &[]);
    assert!(out.status.success(), "{err}");
    // The same ID twice, where two different ones were recorded, does not.
    let (out, err) = replay(d, &[turn(u3, u3)], &[]);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains(r#"parent: recorded "<UUID_2>", request "<UUID_1>""#),
        "mismatch shows normalized values: {err}"
    );
    assert!(!err.contains(u3), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn user_rules_overlap_and_tolerance_from_retake_toml() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let config = d.join("retake.toml");
    std::fs::write(
        &config,
        r#"
[[match.rules]]
name    = "prompt-date"
select  = "system"
pattern = '\d{4}-\d{2}-\d{2}'
replace = "DATE"

[[match.rules]]
name      = "price-noise"
select    = "tool_results"
tolerance = 0.01
"#,
    )
    .unwrap();
    let turn = |system: &str, price: &str| {
        agent_turn(
            system,
            &format!(r#"{{"price": {price}}}"#),
            TOOLS_AB,
            "quote",
        )
    };
    record(
        d,
        &[turn("Booked 2026-12-01 at 2026-12-01T09:00:00Z", "19.99")],
    )
    .await;
    let cfg = config.to_str().unwrap();

    // The timestamp is one match for iso-timestamp, not a date plus a leftover time.
    let (out, err) = replay(
        d,
        &[turn("Booked 2026-12-24 at 2026-12-24T18:30:00Z", "19.995")],
        &["--config", cfg],
    );
    assert!(out.status.success(), "{err}");
    assert!(
        err.contains(
            "1 with rules (embedded-json 1, iso-timestamp 1, price-noise 1, prompt-date 1)"
        ),
        "{err}"
    );

    // Outside the tolerance: mismatch, shown as plain numbers.
    let (out, err) = replay(
        d,
        &[turn("Booked 2026-12-01 at 2026-12-01T09:00:00Z", "21.5")],
        &["--config", cfg],
    );
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("price: recorded 19.99, request 21.5"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_guard_refuses_a_rule_that_makes_recordings_indistinguishable() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let turn = |text: &str| agent_turn(&format!("Handle {text}"), "ok", TOOLS_AB, "go");
    record(d, &[turn("order 7"), turn("order 8")]).await;
    let config = d.join("retake.toml");
    std::fs::write(
        &config,
        "[[match.rules]]\nname = 'any-order'\nselect = 'system'\npattern = 'order [0-9]+'\nreplace = 'ORDER'\n",
    )
    .unwrap();
    let (out, err) = replay(
        d,
        &[turn("order 7")],
        &["--config", config.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        err.contains("_main.take: normalization rule(s) any-order make recorded exchanges #0 and #1 indistinguishable"),
        "{err}"
    );
    assert!(
        err.contains(r#"system: #0 "Handle order 7", #1 "Handle order 8""#),
        "{err}"
    );
    assert!(!d.join("rep0.out").exists(), "the command never ran");
}
