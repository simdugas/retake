//! Runs `examples/refund_stream/main.rs` under the real `retake` binary.
//!
//! The first tests record it against a local mock of the Messages API that streams a
//! scripted multi-turn tool-use conversation, then replay that take with the mock gone.
//! The last replays the committed `examples/refund_stream/_main.take`, once it exists.
//! Nothing here contacts the internet.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MODEL: &str = "claude-haiku-5-5";
const API_KEY: &str = "sk-ant-api03-mock-key-for-tests";

/// The `refund_stream` example binary, built next to `retake`. `cargo test` builds
/// examples, but `cargo test --test refund_stream_example` does not, so build it if it is
/// missing.
fn refund_stream_example() -> PathBuf {
    let retake = Path::new(env!("CARGO_BIN_EXE_retake"));
    let example = retake
        .parent()
        .expect("retake binary has a parent directory")
        .join("examples")
        .join(format!("refund_stream{}", std::env::consts::EXE_SUFFIX));
    if !example.exists() {
        let status = Command::new(env!("CARGO"))
            .args(["build", "--example", "refund_stream"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("run cargo build --example refund_stream");
        assert!(
            status.success(),
            "cargo build --example refund_stream failed"
        );
    }
    example
}

/// `retake <mode> --takes-dir <takes> [args] -- refund_stream`, with no inherited
/// configuration.
fn retake(mode: &str, takes: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_BASE_URL",
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_RECORD_ANTHROPIC_URL",
        "RETAKE_PACING",
        "RETAKE_ALLOW_ERRORS",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("ANTHROPIC_MODEL", MODEL)
        .arg(mode)
        .arg("--takes-dir")
        .arg(takes)
        .args(args)
        .arg("--")
        .arg(refund_stream_example())
        .stdin(Stdio::null());
    cmd
}

fn run(cmd: &mut Command) -> Output {
    let out = cmd.output().expect("run retake");
    eprintln!(
        "--- stdout ---\n{}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn summary_line(out: &Output) -> String {
    stderr(out)
        .lines()
        .find(|l| l.starts_with("retake: replayed "))
        .expect("replay summary line")
        .to_owned()
}

// ---------------------------------------------------------------------------
// The mock Messages API
// ---------------------------------------------------------------------------

/// One SSE event, as `(name, data)`. The data's `type` repeats the name, as the API does.
type Event = (&'static str, Value);

fn message_start(id: &str) -> Event {
    (
        "message_start",
        json!({"type": "message_start", "message": {
            "id": id, "type": "message", "role": "assistant", "model": MODEL,
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 507, "cache_creation_input_tokens": 0,
                      "cache_read_input_tokens": 0, "output_tokens": 1,
                      "service_tier": "standard"}}}),
    )
}

fn ping() -> Event {
    ("ping", json!({"type": "ping"}))
}

fn block_start(index: usize, block: Value) -> Event {
    (
        "content_block_start",
        json!({"type": "content_block_start", "index": index, "content_block": block}),
    )
}

fn delta(index: usize, delta: Value) -> Event {
    (
        "content_block_delta",
        json!({"type": "content_block_delta", "index": index, "delta": delta}),
    )
}

fn block_stop(index: usize) -> Event {
    (
        "content_block_stop",
        json!({"type": "content_block_stop", "index": index}),
    )
}

/// A thinking block: `thinking` streamed in `pieces` (none when the display is
/// omitted), then its signature.
fn thinking(index: usize, pieces: &[&str], signature: &str) -> Vec<Event> {
    let mut events = vec![block_start(
        index,
        json!({"type": "thinking", "thinking": "", "signature": ""}),
    )];
    for piece in pieces {
        events.push(delta(
            index,
            json!({"type": "thinking_delta", "thinking": piece}),
        ));
    }
    events.push(delta(
        index,
        json!({"type": "signature_delta", "signature": signature}),
    ));
    events.push(block_stop(index));
    events
}

fn text(index: usize, pieces: &[&str]) -> Vec<Event> {
    let mut events = vec![block_start(index, json!({"type": "text", "text": ""}))];
    for piece in pieces {
        events.push(delta(index, json!({"type": "text_delta", "text": piece})));
    }
    events.push(block_stop(index));
    events
}

/// A tool_use block whose input JSON arrives in `pieces`; the first is empty, as the
/// API sends it.
fn tool_use(index: usize, id: &str, name: &str, pieces: &[&str]) -> Vec<Event> {
    let mut events = vec![block_start(
        index,
        json!({"type": "tool_use", "id": id, "name": name, "input": {},
               "caller": {"type": "direct"}}),
    )];
    for piece in [""].iter().chain(pieces) {
        events.push(delta(
            index,
            json!({"type": "input_json_delta", "partial_json": piece}),
        ));
    }
    events.push(block_stop(index));
    events
}

fn message_end(stop_reason: &str, output_tokens: u64) -> Vec<Event> {
    vec![
        (
            "message_delta",
            json!({"type": "message_delta",
                   "delta": {"stop_reason": stop_reason, "stop_sequence": null},
                   "usage": {"output_tokens": output_tokens}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ]
}

const SIGNATURE_1: &str = "EqQBCkYIBxgCKkDmockSignatureOneForTheFirstThinkingBlock==";
const SIGNATURE_2: &str = "EqQBCkYIBxgCKkDmockSignatureTwoForTheSecondThinkingBlock==";
const GET_ORDER_ID: &str = "toolu_01MockGetOrder";
const REFUND_ID: &str = "toolu_01MockRefundOrder";
const FINAL_ANSWER: &str =
    "Done: I refunded $40.00 (4000 cents), half of order 100's $80.00 total.";

/// The mock's answer to a request with `messages` messages: the same three turns as the
/// real refund conversation.
fn turn(messages: usize) -> Vec<Event> {
    let mut events = vec![message_start(&format!("msg_mock_{messages}"))];
    match messages {
        // Think (with readable text), say something, look the order up.
        1 => {
            events.push(ping());
            events.extend(thinking(
                0,
                &[
                    "The user wants half of order 100 ",
                    "refunded. I need its total first.",
                ],
                SIGNATURE_1,
            ));
            events.extend(text(1, &["I'll look", " up the order", " first."]));
            events.extend(tool_use(
                2,
                GET_ORDER_ID,
                "get_order",
                &["{\"id\"", ": 10", "0}"],
            ));
            events.extend(message_end("tool_use", 86));
        }
        // Think (display omitted: no text, only a signature), refund half.
        3 => {
            events.extend(thinking(0, &[], SIGNATURE_2));
            events.push(ping());
            events.extend(tool_use(
                1,
                REFUND_ID,
                "refund_order",
                &["{\"id\": 100", ", \"amou", "nt\": 4000}"],
            ));
            events.extend(message_end("tool_use", 64));
        }
        // The final answer, in several pieces.
        5 => {
            events.extend(text(
                0,
                &[
                    "Done: I refunded",
                    " $40.00 (4000 cents),",
                    " half of order 100's",
                    " $80.00 total.",
                ],
            ));
            events.extend(message_end("end_turn", 30));
        }
        n => panic!("unexpected request with {n} messages"),
    }
    events
}

/// A mid-stream failure: a little text, then an `error` event, and the stream ends.
fn overloaded(_messages: usize) -> Vec<Event> {
    let mut events = vec![message_start("msg_mock_overloaded")];
    events.push(block_start(0, json!({"type": "text", "text": ""})));
    events.push(delta(0, json!({"type": "text_delta", "text": "Let me"})));
    events.push((
        "error",
        json!({"type": "error",
               "error": {"type": "overloaded_error", "message": "Overloaded"}}),
    ));
    events
}

/// A local stand-in for the Messages API. Each request gets the events `script` returns
/// for its number of messages, written a few at a time with short pauses so they arrive
/// in separate network chunks, one event split across two. Request bodies are kept for
/// the test to check. Dropping it stops it.
struct MockApi {
    uri: String,
    requests: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockApi {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockApi {
    async fn start(script: fn(usize) -> Vec<Event>) -> MockApi {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(serve(socket, script, Arc::clone(&seen)));
            }
        });
        MockApi {
            uri,
            requests,
            task,
        }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

async fn serve(
    mut socket: TcpStream,
    script: fn(usize) -> Vec<Event>,
    seen: Arc<Mutex<Vec<Value>>>,
) {
    socket.set_nodelay(true).unwrap();
    let mut buf = Vec::new();
    let head_end = loop {
        let mut chunk = [0u8; 8192];
        let n = socket.read(&mut chunk).await.unwrap();
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
    assert!(head.starts_with("post /v1/messages "), "{head}");
    assert!(
        head.contains(&format!("x-api-key: {}", API_KEY.to_lowercase())),
        "{head}"
    );
    let length: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .map(|v| v.trim().parse().unwrap())
        .expect("content-length");
    while buf.len() < head_end + length {
        let mut chunk = [0u8; 8192];
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0, "request body cut short");
        buf.extend_from_slice(&chunk[..n]);
    }
    let body: Value = serde_json::from_slice(&buf[head_end..head_end + length]).unwrap();
    let messages = body["messages"].as_array().map_or(0, Vec::len);
    seen.lock().unwrap().push(body);

    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream; charset=utf-8\r\n\
                request-id: req_mock\r\ncache-control: no-cache\r\n\
                transfer-encoding: chunked\r\nconnection: close\r\n\r\n";
    socket.write_all(head.as_bytes()).await.unwrap();

    let mut sse = Vec::new();
    for (name, data) in script(messages) {
        sse.push(format!("event: {name}\ndata: {data}\n\n"));
    }
    // Send the events in chunks; the third event is split in the middle of its data.
    let mut chunks: Vec<String> = Vec::new();
    for (i, event) in sse.iter().enumerate() {
        if i == 2 {
            let mid = event.len() / 2;
            chunks.push(event[..mid].to_owned());
            chunks.push(event[mid..].to_owned());
        } else {
            chunks.push(event.clone());
        }
    }
    for chunk in chunks {
        let framed = format!("{:x}\r\n{chunk}\r\n", chunk.len());
        if socket.write_all(framed.as_bytes()).await.is_err() {
            return;
        }
        let _ = socket.flush().await;
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    let _ = socket.write_all(b"0\r\n\r\n").await;
    let _ = socket.shutdown().await;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

const EXPECTED_OUTPUT: &str = "\
> refund half of order 100
> (thinking)
> I'll look up the order first.
> [get_order {\"id\":100}]
>  {\"id\":100,\"status\":\"Arrived\",\"total\":8000,\"refund\":0}
> (thinking)
> [refund_order {\"amount\":4000,\"id\":100}]
>  order 100 refunded 4000 cents
> Done: I refunded $40.00 (4000 cents), half of order 100's $80.00 total.
";

/// Records the example against the mock, checks what it sent back to the API, then
/// replays the take with the mock gone and checks the output is the same.
#[tokio::test(flavor = "multi_thread")]
async fn records_against_a_streaming_mock_and_replays_identically() {
    assert!(EXPECTED_OUTPUT.contains(FINAL_ANSWER));
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let api = MockApi::start(turn).await;

    let recorded = run(
        retake("record", &takes, &["--record-anthropic-url", &api.uri])
            .env("ANTHROPIC_API_KEY", API_KEY),
    );
    assert_eq!(recorded.status.code(), Some(0), "retake record exit status");
    assert!(stderr(&recorded).contains("recorded 3 exchange(s)"));
    assert_eq!(stdout(&recorded), EXPECTED_OUTPUT);

    // Every response was recorded as a stream of events that ran to the end.
    let lines: Vec<Value> = std::fs::read_to_string(takes.join("_main.take"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let of_type = |t: &str| lines.iter().filter(|l| l["type"] == t).collect::<Vec<_>>();
    assert!(of_type("response").iter().all(|r| r["stream"] == true));
    let ends = of_type("stream_end");
    assert_eq!(ends.len(), 3);
    assert!(ends.iter().all(|e| e["outcome"] == "complete"));
    let events = of_type("event");
    let expected: usize = [1, 3, 5].map(|n| turn(n).len()).iter().sum();
    assert_eq!(events.len(), expected, "every event recorded");

    // The assistant messages sent back are the streamed blocks, rebuilt in full.
    let requests = api.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert_eq!(request["stream"], true);
        assert_eq!(request["model"], MODEL);
    }
    assert_eq!(
        requests[1]["messages"][1],
        json!({"role": "assistant", "content": [
            {"type": "thinking", "signature": SIGNATURE_1,
             "thinking": "The user wants half of order 100 refunded. I need its total first."},
            {"type": "text", "text": "I'll look up the order first."},
            {"type": "tool_use", "id": GET_ORDER_ID, "name": "get_order",
             "input": {"id": 100}, "caller": {"type": "direct"}},
        ]})
    );
    assert_eq!(
        requests[1]["messages"][2],
        json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": GET_ORDER_ID, "is_error": false,
             "content": "{\"id\":100,\"status\":\"Arrived\",\"total\":8000,\"refund\":0}"},
        ]})
    );
    assert_eq!(
        requests[2]["messages"][3],
        json!({"role": "assistant", "content": [
            {"type": "thinking", "thinking": "", "signature": SIGNATURE_2},
            {"type": "tool_use", "id": REFUND_ID, "name": "refund_order",
             "input": {"id": 100, "amount": 4000}, "caller": {"type": "direct"}},
        ]})
    );
    assert_eq!(
        requests[2]["messages"][4]["content"][0]["tool_use_id"],
        REFUND_ID
    );

    drop(api);

    for pacing in ["instant", "realtime"] {
        let replayed = run(&mut retake("replay", &takes, &["--pacing", pacing]));
        assert_eq!(replayed.status.code(), Some(0), "retake replay ({pacing})");
        assert_eq!(
            stdout(&replayed),
            stdout(&recorded),
            "replay ({pacing}) output"
        );
        assert_eq!(
            summary_line(&replayed),
            format!(
                "retake: replayed 3 exchange(s) from {}",
                takes.join("_main.take").display()
            )
        );
        assert!(!stderr(&replayed).contains("never requested"));
    }
}

/// An `error` event in the middle of a stream is printed and the example exits
/// non-zero, when recorded and again when replayed.
#[tokio::test(flavor = "multi_thread")]
async fn error_event_mid_stream_exits_non_zero() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let api = MockApi::start(overloaded).await;

    let recorded = run(
        // Kept with --allow-errors: an in-band overload is a transient error.
        retake(
            "record",
            &takes,
            &["--record-anthropic-url", &api.uri, "--allow-errors"],
        )
        .env("ANTHROPIC_API_KEY", API_KEY),
    );
    assert_eq!(recorded.status.code(), Some(1), "the example's exit status");
    assert_eq!(stdout(&recorded), "> refund half of order 100\n> Let me\n");
    assert!(
        stderr(&recorded).contains(
            "API error in the stream: {\"message\":\"Overloaded\",\"type\":\"overloaded_error\"}"
        ),
        "the error is printed"
    );
    assert_eq!(api.requests().len(), 1, "the example does not retry");
    drop(api);

    let replayed = run(&mut retake("replay", &takes, &[]));
    assert_eq!(replayed.status.code(), Some(1));
    assert_eq!(stdout(&replayed), stdout(&recorded));
    assert!(stderr(&replayed).contains("overloaded_error"));
}

/// Replays the committed take of the example, recorded against the real API with
/// `claude-haiku-5-5`. Skipped until that take is committed.
#[test]
fn refund_stream_example_replays_from_committed_take() {
    let takes = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/refund_stream");
    let take = takes.join("_main.take");
    if !take.exists() {
        eprintln!(
            "skipped: {} does not exist yet; record it with \
             `ANTHROPIC_MODEL={MODEL} ./target/debug/retake record --takes-dir \
             examples/refund_stream -- ./target/debug/examples/refund_stream`",
            take.display()
        );
        return;
    }

    let out = run(&mut retake("replay", &takes, &[]));
    assert_eq!(out.status.code(), Some(0), "retake replay exit status");
    let summary = summary_line(&out);
    let prefix = "retake: replayed ";
    let suffix = format!(" exchange(s) from {}", take.display());
    assert!(
        summary.starts_with(prefix)
            && summary.ends_with(&suffix)
            && summary[prefix.len()..summary.len() - suffix.len()]
                .parse::<usize>()
                .is_ok(),
        "every exchange replayed, none unmatched or exhausted: {summary}"
    );
    assert!(
        !stderr(&out).contains("never requested"),
        "every recorded exchange was used"
    );
    assert!(
        stdout(&out).contains("order 100 refunded 4000 cents"),
        "the agent refunded half of the order"
    );
}
