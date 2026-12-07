//! End-to-end tests of streamed (SSE) responses through the real `retake` binary
//! (ADR 0004).
//!
//! The upstream is a small hand-written HTTP server that sends a scripted, chunked SSE
//! response with pauses, so tests control exactly when each byte leaves it. The wrapped
//! command is `curl --no-buffer`, standing in for an SDK. Nothing here contacts the
//! internet.
#![cfg(unix)]

use retake::sse::{SseEvent, SseParser};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

const API_KEY: &str = "sk-ant-api03-SECRET-should-never-be-recorded";

/// One step of the upstream's scripted response.
#[derive(Clone)]
enum Step {
    /// Write these bytes as one HTTP chunk and flush.
    Send(Vec<u8>),
    Sleep(Duration),
    /// Wait until the test calls `notify_one` on this gate.
    Wait(Arc<Notify>),
    /// Close the connection without ending the chunked body (an upstream failure).
    Abort,
    /// As the only step: answer with this status and JSON body instead of a stream.
    Reply(u16, &'static str),
}

fn send(s: &str) -> Step {
    Step::Send(s.as_bytes().to_vec())
}

fn sleep(ms: u64) -> Step {
    Step::Sleep(Duration::from_millis(ms))
}

/// A scripted SSE upstream. Dropping it stops it.
struct SseUpstream {
    uri: String,
    connections: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for SseUpstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl SseUpstream {
    async fn start(script: Vec<Step>) -> SseUpstream {
        SseUpstream::start_many(vec![script]).await
    }

    /// Connection `n` gets `scripts[n]`; connections after the last script get the last.
    async fn start_many(scripts: Vec<Vec<Step>>) -> SseUpstream {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&connections);
        let task = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let script = scripts[n.min(scripts.len() - 1)].clone();
                tokio::spawn(serve(socket, script));
            }
        });
        SseUpstream {
            uri,
            connections,
            task,
        }
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

async fn serve(mut socket: TcpStream, script: Vec<Step>) {
    socket.set_nodelay(true).unwrap();
    // Read the request head and body; the content is not checked.
    let mut buf = Vec::new();
    let head_end = loop {
        let mut chunk = [0u8; 4096];
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0, "client closed before sending a request");
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
    assert!(head.contains(&format!("x-api-key: {}", API_KEY.to_lowercase())));
    let length: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .map(|v| v.trim().parse().unwrap())
        .unwrap_or(0);
    while buf.len() < head_end + length {
        let mut chunk = [0u8; 4096];
        let n = socket.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
    }

    if let [Step::Reply(status, body)] = script.as_slice() {
        let reply = format!(
            "HTTP/1.1 {status} Error\r\ncontent-type: application/json\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(reply.as_bytes()).await;
        let _ = socket.shutdown().await;
        return;
    }
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream; charset=utf-8\r\n\
                request-id: req_stream\r\nx-internal-trace: abc\r\n\
                transfer-encoding: chunked\r\nconnection: close\r\n\r\n";
    if socket.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    for step in script {
        match step {
            Step::Send(bytes) => {
                let mut chunk = format!("{:x}\r\n", bytes.len()).into_bytes();
                chunk.extend_from_slice(&bytes);
                chunk.extend_from_slice(b"\r\n");
                if socket.write_all(&chunk).await.is_err() || socket.flush().await.is_err() {
                    return; // the proxy went away
                }
            }
            Step::Sleep(d) => tokio::time::sleep(d).await,
            Step::Wait(gate) => gate.notified().await,
            Step::Abort => return,
            Step::Reply(..) => unreachable!("only as the only step"),
        }
    }
    let _ = socket.write_all(b"0\r\n\r\n").await;
    let _ = socket.shutdown().await;
}

fn retake() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_RECORD_ANTHROPIC_URL",
        "RETAKE_PACING",
        "RETAKE_ALLOW_ERRORS",
        "ANTHROPIC_BASE_URL",
    ] {
        cmd.env_remove(var);
    }
    cmd.stdin(Stdio::null());
    cmd
}

fn record_cmd(takes: &Path, upstream: &str, script: &str) -> Command {
    let mut cmd = retake();
    cmd.args(["record", "--yes", "--takes-dir"])
        .arg(takes)
        .args(["--record-anthropic-url", upstream, "--", "sh", "-c", script]);
    cmd
}

fn replay_cmd(takes: &Path, pacing: Option<&str>, script: &str) -> Command {
    let mut cmd = retake();
    cmd.args(["replay", "--takes-dir"]).arg(takes);
    if let Some(p) = pacing {
        cmd.args(["--pacing", p]);
    }
    cmd.args(["--", "sh", "-c", script]);
    cmd
}

fn run(cmd: &mut Command) -> Output {
    let out = cmd.output().expect("run retake");
    eprintln!(
        "--- retake stderr ---\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stream_body() -> String {
    json!({
        "model": "claude-test",
        "max_tokens": 1024,
        "stream": true,
        "messages": [{"role": "user", "content": "stream please"}],
    })
    .to_string()
}

/// A script that streams `/v1/messages` through the proxy with curl, unbuffered, saving
/// the body to `out`, curl's exit code to `out.exit` and its total time to `out.time`.
fn stream_post(out: &Path) -> String {
    format!(
        "curl -sS -N --noproxy '*' -o '{out}' -w '%{{time_total}}' -X POST \
         \"$ANTHROPIC_BASE_URL/v1/messages\" \
         -H 'x-api-key: {API_KEY}' -H 'anthropic-version: 2023-06-01' \
         -H 'content-type: application/json' -H 'accept: text/event-stream' \
         --data-binary '{body}' > '{out}.time'; echo $? > '{out}.exit'\n",
        out = out.display(),
        body = stream_body(),
    )
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

fn curl_exit(out: &Path) -> String {
    std::fs::read_to_string(sibling(out, ".exit"))
        .unwrap()
        .trim()
        .to_owned()
}

fn curl_seconds(out: &Path) -> f64 {
    std::fs::read_to_string(sibling(out, ".time"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

type ClientEvent = (Option<String>, Option<String>, Option<Value>);

/// What a client's SSE parser makes of `bytes` (name, id, data), with JSON data parsed
/// for comparison.
fn client_events(bytes: &[u8]) -> Vec<ClientEvent> {
    let mut parser = SseParser::new();
    let mut events = Vec::new();
    parser.feed(bytes, &mut events);
    events
        .into_iter()
        .map(|SseEvent { event, id, data }| {
            let data = data.map(|d| serde_json::from_str(&d).unwrap_or(Value::String(d)));
            (event, id, data)
        })
        .collect()
}

/// Replays `takes` with the upstream gone: a tripwire upstream is configured everywhere
/// record would look, and must see no connection. Returns the run and the client file.
async fn replay_offline(takes: &Path, pacing: Option<&str>, name: &str) -> (Output, PathBuf) {
    let tripwire = SseUpstream::start(vec![]).await;
    let out_file = takes.parent().unwrap().join(name);
    let out = run(replay_cmd(takes, pacing, &stream_post(&out_file))
        .env("ANTHROPIC_BASE_URL", &tripwire.uri)
        .env("RETAKE_RECORD_ANTHROPIC_URL", &tripwire.uri));
    assert_eq!(tripwire.connections(), 0, "replay contacted the network");
    (out, out_file)
}

fn take_lines(takes: &Path) -> Vec<Value> {
    std::fs::read_to_string(takes.join("_main.take"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn records<'a>(lines: &'a [Value], kind: &str) -> Vec<&'a Value> {
    lines.iter().filter(|l| l["type"] == kind).collect()
}

fn wait_for(child: &mut Child, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("retake exited ({status}) while waiting for {what}");
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

const MESSAGE_START: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":12345678901234567890}}}\n\n";
const BLOCK_START: &str = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n";
const DELTA_1: &str = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n";
const DELTA_2: &str = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n";
const PING: &str = "event: ping\ndata: {\"type\": \"ping\"}\n\n";
const BLOCK_STOP: &str =
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n";
const MESSAGE_STOP: &str = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
const OVERLOADED: &str = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";

#[tokio::test(flavor = "multi_thread")]
async fn streams_through_unbuffered_and_records_events_with_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let gate = Arc::new(Notify::new());
    let upstream = SseUpstream::start(vec![
        send(MESSAGE_START),
        // The upstream does not go on until the client has seen the first event.
        Step::Wait(Arc::clone(&gate)),
        sleep(300),
        send(BLOCK_START),
        send(PING),
        sleep(200),
        send(DELTA_1),
        send(DELTA_2),
        send(BLOCK_STOP),
        send(MESSAGE_STOP),
    ])
    .await;

    let rec = dir.path().join("rec.sse");
    let mut child = record_cmd(&takes, &upstream.uri, &stream_post(&rec))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&mut child, "the first event at the client", || {
        std::fs::read(&rec).is_ok_and(|b| b.windows(13).any(|w| w == b"message_start"))
    });
    // The client has the first event and the upstream has not finished: no buffering.
    let seen_early = std::fs::read_to_string(&rec).unwrap();
    assert!(!seen_early.contains("content_block_start"), "{seen_early}");
    // The first event is already on disk too.
    let partial = std::fs::read_to_string(takes.join("_main.take.partial")).unwrap();
    assert!(partial.contains("\"event\":\"message_start\""), "{partial}");
    gate.notify_one();
    let out = child.wait_with_output().unwrap();
    eprintln!("{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(curl_exit(&rec), "0");
    assert!(
        stderr(&out).contains("recorded 1 exchange(s)"),
        "{}",
        stderr(&out)
    );

    let sent = [
        MESSAGE_START,
        BLOCK_START,
        PING,
        DELTA_1,
        DELTA_2,
        BLOCK_STOP,
        MESSAGE_STOP,
    ]
    .concat();
    let received = std::fs::read(&rec).unwrap();
    assert_eq!(
        received,
        sent.as_bytes(),
        "the client gets the upstream's bytes"
    );

    let lines = take_lines(&takes);
    let text = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for secret in ["SECRET", "x-api-key", "x-internal-trace"] {
        assert!(!text.contains(secret), "{secret} leaked:\n{text}");
    }
    assert!(text.contains("12345678901234567890"), "number precision");
    let response = records(&lines, "response");
    assert_eq!(response.len(), 1);
    assert_eq!(response[0]["stream"], true);
    assert_eq!(
        response[0]["headers"],
        json!([
            ["content-type", "text/event-stream; charset=utf-8"],
            ["request-id", "req_stream"]
        ])
    );
    let events = records(&lines, "event");
    let names: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "message_start",
            "content_block_start",
            "ping",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "message_stop"
        ]
    );
    assert_eq!(events[3]["data"]["delta"]["text"], "Hel");
    assert_eq!(events[2]["data"], json!({"type": "ping"}));

    // Offsets are taken when the proxy has read an event, and truncated to whole ms
    // (floor(a + d) >= floor(a) + floor(d), so truncation loses nothing below). The first
    // event's offset was taken before the gate opened (it was in the partial take), and
    // the mock sends `content_block_start` at least 300 ms after the gate and the first
    // delta at least 200 ms after that. So the second event's offset is at least 300 ms,
    // and the fourth's at least 500 ms, after the first's. Gaps between later events have
    // no such bound: an event can be read late (here `ping`, sent just before the 200 ms
    // pause), which shortens the measured gap after it (CI once saw 199 ms).
    let ms: Vec<u64> = events
        .iter()
        .map(|e| e["offset_ms"].as_u64().unwrap())
        .collect();
    assert!(ms.windows(2).all(|w| w[0] <= w[1]), "{ms:?}");
    assert!(ms[1] >= ms[0] + 300, "{ms:?}");
    assert!(ms[3] >= ms[0] + 300 + 200, "{ms:?}");
    let end = records(&lines, "stream_end");
    assert_eq!(end.len(), 1);
    assert_eq!(end[0]["outcome"], "complete");
    assert!(end[0]["offset_ms"].as_u64().unwrap() >= ms[6]);
    assert_eq!(
        lines.last().unwrap(),
        &json!({"type": "footer", "run_exit": 0})
    );
}

/// The script of a stream the provider cuts off in the middle of an event.
fn cut_off() -> Vec<Step> {
    vec![
        send(MESSAGE_START),
        sleep(50),
        send("event: content_block_start\ndata: {\"type\":"),
        Step::Abort,
    ]
}

/// With `--allow-errors`, a stream the provider cut off is kept and replayed as recorded.
#[tokio::test(flavor = "multi_thread")]
async fn upstream_failure_mid_stream_is_recorded_as_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let upstream = SseUpstream::start(cut_off()).await;
    let rec = dir.path().join("rec.sse");
    let out =
        run(record_cmd(&takes, &upstream.uri, &stream_post(&rec)).env("RETAKE_ALLOW_ERRORS", "1"));
    assert_eq!(upstream.connections(), 1);
    assert_eq!(
        out.status.code(),
        Some(0),
        "curl's failure is in its own exit file"
    );
    assert_ne!(curl_exit(&rec), "0", "the client sees the stream break");
    let err = stderr(&out);
    assert!(err.contains("stopped in the middle of an event"), "{err}");
    assert!(err.contains("1 stream(s) recorded as interrupted"), "{err}");

    let lines = take_lines(&takes);
    let events = records(&lines, "event");
    assert_eq!(events.len(), 1, "the partial event is not recorded");
    assert_eq!(events[0]["event"], "message_start");
    let end = records(&lines, "stream_end");
    assert_eq!(end[0]["outcome"], "upstream_error");

    // Replay serves the recorded event, then breaks the connection the same way.
    drop(upstream);
    let (out, rep) = replay_offline(&takes, None, "rep.sse").await;
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        curl_exit(&rep),
        curl_exit(&rec),
        "the client sees the same failure"
    );
    assert_eq!(
        client_events(&std::fs::read(&rep).unwrap()),
        client_events(&std::fs::read(&rec).unwrap())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn client_going_away_mid_stream_is_recorded_as_client_closed() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let upstream = SseUpstream::start(vec![
        send(MESSAGE_START),
        sleep(1500),
        send(BLOCK_START),
        sleep(1500),
        send(MESSAGE_STOP),
    ])
    .await;
    let rec = dir.path().join("rec.sse");
    // curl gives up after 0.7 s, in the middle of the stream.
    let script = stream_post(&rec).replace("curl -sS", "curl -sS --max-time 0.7");
    let out = run(&mut record_cmd(&takes, &upstream.uri, &script));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(curl_exit(&rec), "28", "curl timed out");
    let err = stderr(&out);
    assert!(err.contains("1 stream(s) recorded as interrupted"), "{err}");

    let lines = take_lines(&takes);
    let end = records(&lines, "stream_end");
    assert_eq!(end.len(), 1, "{lines:?}");
    assert_eq!(end[0]["outcome"], "client_closed");
    let events = records(&lines, "event");
    // The proxy only notices the client has gone when it next writes, so the event that
    // arrived after the client left may be recorded too.
    assert!((1..=2).contains(&events.len()), "{events:?}");
    assert_eq!(events[0]["event"], "message_start");
    assert!(!events.iter().any(|e| e["event"] == "message_stop"));
}

#[tokio::test(flavor = "multi_thread")]
async fn mid_stream_error_event_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let upstream = SseUpstream::start(vec![
        send(MESSAGE_START),
        send(BLOCK_START),
        send(DELTA_1),
        sleep(30),
        send(OVERLOADED),
    ])
    .await;
    let rec = dir.path().join("rec.sse");
    // Kept with --allow-errors (its variable): an in-band overload is a transient error
    // (ADR 0003 #4).
    let out =
        run(record_cmd(&takes, &upstream.uri, &stream_post(&rec)).env("RETAKE_ALLOW_ERRORS", "1"));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(curl_exit(&rec), "0");

    let lines = take_lines(&takes);
    let events = records(&lines, "event");
    let error = events.last().unwrap();
    assert_eq!(error["event"], "error");
    assert_eq!(error["data"]["error"]["type"], "overloaded_error");
    assert_eq!(records(&lines, "stream_end")[0]["outcome"], "complete");
    assert_eq!(records(&lines, "response")[0]["status"], 200);

    drop(upstream);
    let (out, rep) = replay_offline(&takes, None, "rep.sse").await;
    assert_eq!(out.status.code(), Some(0));
    let received = client_events(&std::fs::read(&rec).unwrap());
    assert_eq!(client_events(&std::fs::read(&rep).unwrap()), received);
    assert_eq!(received.len(), 4);
    assert_eq!(received[3].0.as_deref(), Some("error"));
}

/// Non-JSON payloads, events without a name or data, comments, CRLF line endings and
/// events split across network chunks at awkward places, recorded and replayed.
#[tokio::test(flavor = "multi_thread")]
async fn odd_payloads_and_chunk_splits_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let upstream = SseUpstream::start(vec![
        send(": keep-alive comment\r\n\r\nevent: message_start\r\ndata: {\"type\":\"mess"),
        sleep(40),
        send("age_start\",\"text\":\"caf\u{e9}\"}\r"),
        sleep(40),
        send("\n\r\ndata: plain text, not JSON\n\ndata: \"a JSON string\"\n\ndata: line one\nda"),
        sleep(40),
        send("ta: line two\n\nevent: no_data\n\nid: evt_9\nretry: 3000\ndata:\n\ndata: null\n\ndata: [DONE]"),
        sleep(40),
        send("\n\n"),
    ])
    .await;
    let rec = dir.path().join("rec.sse");
    let out = run(&mut record_cmd(&takes, &upstream.uri, &stream_post(&rec)));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(curl_exit(&rec), "0");

    let lines = take_lines(&takes);
    let events: Vec<Value> = records(&lines, "event")
        .into_iter()
        .map(|e| {
            let mut e = e.clone();
            let o = e.as_object_mut().unwrap();
            for k in ["type", "exchange", "offset_ms"] {
                o.remove(k);
            }
            e
        })
        .collect();
    assert_eq!(
        events,
        vec![
            json!({"event": "message_start", "data": {"type": "message_start", "text": "caf\u{e9}"}}),
            json!({"data_text": "plain text, not JSON"}),
            json!({"data": "a JSON string"}),
            json!({"data_text": "line one\nline two"}),
            json!({"event": "no_data"}),
            json!({"id": "evt_9", "data_text": ""}),
            json!({"data_text": "null"}),
            json!({"data_text": "[DONE]"}),
        ]
    );

    drop(upstream);
    let (out, rep) = replay_offline(&takes, None, "rep.sse").await;
    assert_eq!(out.status.code(), Some(0));
    let received = std::fs::read(&rec).unwrap();
    let replayed = std::fs::read(&rep).unwrap();
    assert_eq!(client_events(&replayed), client_events(&received));
    assert_eq!(client_events(&replayed).len(), 8);
    let replayed = String::from_utf8(replayed).unwrap();
    assert!(replayed.contains("data: \"a JSON string\"\n"), "{replayed}");
    assert!(
        replayed.contains("data: line one\ndata: line two\n"),
        "{replayed}"
    );
    assert!(replayed.contains("event: no_data\n\n"), "{replayed}");
    assert!(replayed.contains("id: evt_9\ndata: \n\n"), "{replayed}");
    assert!(!replayed.contains("retry"), "{replayed}");
}

/// Writes a take with one streamed exchange whose events span 900 ms.
fn write_paced_take(takes: &Path) {
    std::fs::create_dir_all(takes).unwrap();
    let request = json!({
        "type": "request", "exchange": 0, "provider": "anthropic", "method": "POST",
        "path": "/v1/messages",
        "headers": [["accept", "text/event-stream"], ["anthropic-version", "2023-06-01"],
                    ["content-type", "application/json"]],
        "body": serde_json::from_str::<Value>(&stream_body()).unwrap(),
    });
    let lines = [
        json!({"type": "header", "format": 1, "test_id": "_main",
               "recorded_at": "2026-12-04T10:00:00.000Z"}),
        request,
        json!({"type": "response", "exchange": 0, "status": 200,
               "headers": [["content-type", "text/event-stream"]], "stream": true}),
        json!({"type": "event", "exchange": 0, "offset_ms": 0, "event": "message_start",
               "data": {"type": "message_start"}}),
        json!({"type": "event", "exchange": 0, "offset_ms": 400, "event": "ping",
               "data": {"type": "ping"}}),
        json!({"type": "event", "exchange": 0, "offset_ms": 800, "event": "message_stop",
               "data": {"type": "message_stop"}}),
        json!({"type": "stream_end", "exchange": 0, "offset_ms": 900, "outcome": "complete"}),
        json!({"type": "footer", "run_exit": 0}),
    ];
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(takes.join("_main.take"), text).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_pacing_instant_realtime_and_speedup() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    write_paced_take(&takes);

    let mut seconds = Vec::new();
    for (pacing, name) in [
        (None, "instant.sse"),
        (Some("realtime"), "realtime.sse"),
        (Some("3"), "fast.sse"),
    ] {
        let (out, file) = replay_offline(&takes, pacing, name).await;
        assert_eq!(out.status.code(), Some(0), "{pacing:?}");
        assert_eq!(curl_exit(&file), "0");
        let events = client_events(&std::fs::read(&file).unwrap());
        assert_eq!(events.len(), 3, "{pacing:?}");
        assert_eq!(events[2].0.as_deref(), Some("message_stop"));
        seconds.push(curl_seconds(&file));
    }
    let [instant, realtime, fast] = seconds[..] else {
        unreachable!()
    };
    eprintln!("instant {instant}s, realtime {realtime}s, 3x {fast}s");
    // Realtime takes at least the recorded 900 ms; instant does not wait for it.
    assert!(realtime >= 0.9, "realtime took {realtime}s");
    assert!(instant < 0.3, "instant took {instant}s");
    // 3x: 300 ms of recorded time.
    assert!((0.3..0.7).contains(&fast), "3x took {fast}s");

    // An invalid pacing is a usage error before anything runs.
    let out = run(&mut replay_cmd(&takes, Some("0"), "true"));
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("speed-up factor"), "{}", stderr(&out));
}

/// A stream still open when the recording ended has no `stream_end`: replay warns and
/// does not serve it (ADR 0003 item 6, ADR 0006 item 12).
#[tokio::test(flavor = "multi_thread")]
async fn unfinished_streams_are_not_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    write_paced_take(&takes);
    let take = takes.join("_main.take");
    let text = std::fs::read_to_string(&take).unwrap();
    let kept: String = text
        .lines()
        .filter(|l| !l.contains("\"stream_end\""))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(&take, kept).unwrap();

    let (out, file) = replay_offline(&takes, None, "rep.sse").await;
    let err = stderr(&out);
    assert!(
        err.contains("1 streamed exchange(s) that never finished"),
        "{err}"
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "the request had no recorded response"
    );
    assert!(err.contains("retake_no_match"), "{err}");
    assert!(
        std::fs::read_to_string(file)
            .unwrap()
            .contains("retake_no_match")
    );
}

/// A stream the provider cut off is a transient error (ADR 0004 item 6): retried
/// successfully, it is marked dropped and not replayed.
#[tokio::test(flavor = "multi_thread")]
async fn cut_off_stream_retried_successfully_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let upstream = SseUpstream::start_many(vec![
        cut_off(),
        vec![send(MESSAGE_START), send(MESSAGE_STOP)],
    ])
    .await;
    let (first, retry) = (dir.path().join("first.sse"), dir.path().join("retry.sse"));
    let script = stream_post(&first) + &stream_post(&retry);
    let out = run(&mut record_cmd(&takes, &upstream.uri, &script));
    assert_eq!(upstream.connections(), 2);
    assert_ne!(curl_exit(&first), "0");
    assert_eq!(curl_exit(&retry), "0");
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(
        err.contains("dropped 1 exchange(s) that a successful retry superseded"),
        "{err}"
    );
    assert!(
        err.contains(
            "#0 POST /v1/messages (stream cut off by the provider) (superseded by retry #1)"
        ),
        "{err}"
    );

    let lines = take_lines(&takes);
    assert_eq!(
        records(&lines, "dropped"),
        [&json!({"type": "dropped", "exchange": 0, "retried_by": 1})]
    );
    assert_eq!(
        records(&lines, "stream_end")[0]["outcome"],
        "upstream_error"
    );

    // Replay serves only the successful retry, once.
    drop(upstream);
    let (out, rep) = replay_offline(&takes, None, "rep.sse").await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("replayed 1 exchange(s)"));
    assert_eq!(curl_exit(&rep), "0");
    assert_eq!(
        client_events(&std::fs::read(&rep).unwrap()),
        client_events(&std::fs::read(&retry).unwrap())
    );
}

/// Without a successful retry, a cut-off stream refuses the recording: the previous take
/// stays and the new one is discarded.
#[tokio::test(flavor = "multi_thread")]
async fn cut_off_stream_without_retry_refuses_the_recording() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    std::fs::create_dir_all(&takes).unwrap();
    std::fs::write(takes.join("_main.take"), "previous take\n").unwrap();
    let upstream = SseUpstream::start(cut_off()).await;
    let rec = dir.path().join("rec.sse");
    let out = run(&mut record_cmd(&takes, &upstream.uri, &stream_post(&rec)));
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("recording refused"), "{err}");
    assert!(
        err.contains(
            "transient error not retried successfully: #0 POST /v1/messages \
             (stream cut off by the provider)"
        ),
        "{err}"
    );
    assert!(err.contains("--allow-errors"), "{err}");
    assert_eq!(
        std::fs::read_to_string(takes.join("_main.take")).unwrap(),
        "previous take\n"
    );
    // Decision D4: kept for debugging.
    assert!(takes.join("_main.take.partial").exists());
}

fn error_event(kind: &str) -> String {
    format!(
        "event: error\ndata: {{\"type\":\"error\",\"error\":{{\"type\":\"{kind}\",\
         \"message\":\"m\"}}}}\n\n"
    )
}

/// ADR 0003 item 4: an `error` event in a `200` stream classifies the exchange by its
/// error type: transient and account errors refuse the recording, request errors are
/// kept.
#[tokio::test(flavor = "multi_thread")]
async fn error_events_in_a_stream_are_classified_by_type() {
    for (kind, refusal) in [
        (
            "overloaded_error",
            Some("transient error not retried successfully"),
        ),
        (
            "api_error",
            Some("transient error not retried successfully"),
        ),
        (
            "rate_limit_error",
            Some("transient error not retried successfully"),
        ),
        (
            "some_future_error",
            Some("transient error not retried successfully"),
        ),
        ("authentication_error", Some("account error")),
        ("permission_error", Some("account error")),
        ("billing_error", Some("account error")),
        ("invalid_request_error", None),
        ("not_found_error", None),
        ("request_too_large", None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let takes = dir.path().join("takes");
        let upstream = SseUpstream::start(vec![
            send(MESSAGE_START),
            Step::Send(error_event(kind).into()),
        ])
        .await;
        let rec = dir.path().join("rec.sse");
        let out = run(&mut record_cmd(&takes, &upstream.uri, &stream_post(&rec)));
        let err = stderr(&out);
        match refusal {
            Some(refusal) => {
                assert_eq!(out.status.code(), Some(1), "{kind}: {err}");
                assert!(
                    err.contains(&format!(
                        "{refusal}: #0 POST /v1/messages (200, {kind} in the stream)"
                    )),
                    "{kind}: {err}"
                );
                assert!(!takes.join("_main.take").exists(), "{kind}");
            }
            None => {
                assert_eq!(out.status.code(), Some(0), "{kind}: {err}");
                assert!(takes.join("_main.take").exists(), "{kind}");
            }
        }
    }
}

/// An in-band overload is dropped when the same request is retried successfully.
#[tokio::test(flavor = "multi_thread")]
async fn an_in_band_overload_retried_successfully_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let upstream = SseUpstream::start_many(vec![
        vec![send(MESSAGE_START), send(OVERLOADED)],
        vec![send(MESSAGE_START), send(MESSAGE_STOP)],
    ])
    .await;
    let (first, retry) = (dir.path().join("first.sse"), dir.path().join("retry.sse"));
    let script = stream_post(&first) + &stream_post(&retry);
    let out = run(&mut record_cmd(&takes, &upstream.uri, &script));
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(
        err.contains(
            "#0 POST /v1/messages (200, overloaded_error in the stream) (superseded by retry #1)"
        ),
        "{err}"
    );
    let lines = take_lines(&takes);
    assert_eq!(
        records(&lines, "dropped"),
        [&json!({"type": "dropped", "exchange": 0, "retried_by": 1})]
    );
}

/// An in-band overload is no successful retry of an earlier `529`.
#[tokio::test(flavor = "multi_thread")]
async fn an_in_band_overload_does_not_resolve_an_earlier_529() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let (first, retry) = (dir.path().join("first.sse"), dir.path().join("retry.sse"));
    let upstream = SseUpstream::start_many(vec![
        vec![Step::Reply(
            529,
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
        )],
        vec![send(MESSAGE_START), send(OVERLOADED)],
    ])
    .await;
    let script = stream_post(&first) + &stream_post(&retry);
    let out = run(&mut record_cmd(&takes, &upstream.uri, &script));
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("not retried successfully: #0 POST /v1/messages (529)"),
        "{err}"
    );
    assert!(
        err.contains(
            "not retried successfully: #1 POST /v1/messages (200, overloaded_error in the stream)"
        ),
        "{err}"
    );
}

/// ADR 0003 item 4: the error event decides the class even when the client then closed
/// the stream. The client is killed once it has the error event; the upstream then sends
/// more, so the proxy finds the client gone.
#[tokio::test(flavor = "multi_thread")]
async fn an_error_event_decides_even_when_the_client_then_closes() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let gate = Arc::new(Notify::new());
    let mut script = vec![
        send(MESSAGE_START),
        send(OVERLOADED),
        Step::Wait(Arc::clone(&gate)),
    ];
    script.extend((0..500).flat_map(|_| [send(PING), sleep(10)]));
    let upstream = SseUpstream::start(script).await;
    let d = dir.path();
    let rec = d.join("rec.sse");
    let curl = stream_post(&rec);
    let curl = curl.split(" > ").next().unwrap();
    let script = format!(
        "cd '{d}'\n{curl} > /dev/null &\npid=$!\n\
         until grep -q overloaded_error '{rec}' 2>/dev/null; do sleep 0.01; done\n\
         kill $pid\ntouch killed\nuntil [ -e done ]; do sleep 0.01; done\n",
        d = d.display(),
        rec = rec.display(),
    );
    let mut child = record_cmd(&takes, &upstream.uri, &script)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&mut child, "the client to be killed", || {
        d.join("killed").exists()
    });
    gate.notify_one();
    let partial = takes.join("_main.take.partial");
    wait_for(&mut child, "the proxy to find the client gone", || {
        std::fs::read_to_string(&partial).is_ok_and(|t| t.contains("client_closed"))
    });
    std::fs::write(d.join("done"), "").unwrap();
    let out = child.wait_with_output().unwrap();
    let err = stderr(&out);
    eprintln!("{err}");
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains(
            "transient error not retried successfully: #0 POST /v1/messages (stream closed \
             by the client, overloaded_error in the stream)"
        ),
        "{err}"
    );
}
