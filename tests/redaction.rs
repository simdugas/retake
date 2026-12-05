//! End-to-end tests of redaction (ADR 0005) through the real `retake` binary.
//!
//! The upstream is a small scripted SSE server (as in `tests/stream.rs`); the wrapped
//! command is `curl`. Nothing here contacts the internet.
#![cfg(unix)]

use retake::sse::{SseEvent, SseParser};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// The secret the model "leaks". Its random tail is what must never reach disk.
const SECRET: &str = "sk-ant-api03-Zq7XwV3kLmN9pR2tY8uB4cD6eF1gH5jK0aS-_QwErTy";
const PLACEHOLDER: &str = "<redacted:anthropic-api-key:1>";

#[derive(Clone)]
enum Step {
    Send(String),
    Wait(Arc<Notify>),
}

struct Upstream {
    uri: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn upstream(script: Vec<Step>) -> Upstream {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(serve(socket, script.clone()));
        }
    });
    Upstream { uri, task }
}

async fn serve(mut socket: TcpStream, script: Vec<Step>) {
    socket.set_nodelay(true).unwrap();
    let mut buf = Vec::new();
    let head_end = loop {
        let mut chunk = [0u8; 4096];
        let n = socket.read(&mut chunk).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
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
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                transfer-encoding: chunked\r\nconnection: close\r\n\r\n";
    if socket.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    for step in script {
        match step {
            Step::Send(s) => {
                let chunk = format!("{:x}\r\n{s}\r\n", s.len());
                if socket.write_all(chunk.as_bytes()).await.is_err() {
                    return;
                }
                let _ = socket.flush().await;
            }
            Step::Wait(gate) => gate.notified().await,
        }
    }
    let _ = socket.write_all(b"0\r\n\r\n").await;
    let _ = socket.shutdown().await;
}

fn sse(data: Value) -> Step {
    Step::Send(format!(
        "event: {}\ndata: {data}\n\n",
        data["type"].as_str().unwrap()
    ))
}

fn text_delta(index: u64, text: &str) -> Step {
    sse(json!({"type": "content_block_delta", "index": index,
               "delta": {"type": "text_delta", "text": text}}))
}

fn json_delta(index: u64, fragment: &str) -> Step {
    sse(json!({"type": "content_block_delta", "index": index,
               "delta": {"type": "input_json_delta", "partial_json": fragment}}))
}

fn block(index: u64, kind: &str) -> Step {
    let content = match kind {
        "text" => json!({"type": "text", "text": ""}),
        _ => json!({"type": "tool_use", "id": "toolu_1", "name": "run", "input": {}}),
    };
    sse(json!({"type": "content_block_start", "index": index, "content_block": content}))
}

fn stop(index: u64) -> Step {
    sse(json!({"type": "content_block_stop", "index": index}))
}

fn message(steps: Vec<Step>) -> Vec<Step> {
    let mut all = vec![sse(
        json!({"type": "message_start", "message": {"id": "msg_1"}}),
    )];
    all.extend(steps);
    all.push(sse(json!({"type": "message_stop"})));
    all
}

/// Splits `s` at byte offsets.
fn split(s: &str, at: &[usize]) -> Vec<String> {
    let mut out = Vec::new();
    let mut last = 0;
    for &i in at {
        out.push(s[last..i].to_owned());
        last = i;
    }
    out.push(s[last..].to_owned());
    out
}

fn retake() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_RECORD_ANTHROPIC_URL",
        "RETAKE_CONFIG",
        "RETAKE_ALLOW_UNSCANNED",
        "ANTHROPIC_BASE_URL",
    ] {
        cmd.env_remove(var);
    }
    cmd.stdin(Stdio::null());
    cmd
}

/// A curl call that streams `/v1/messages` with `prompt` in the request, saving the
/// response to `out`.
fn post(prompt: &str, out: &Path) -> String {
    let body = json!({"model": "m", "max_tokens": 10, "stream": true,
                      "messages": [{"role": "user", "content": prompt}]});
    format!(
        "curl -sS -N --noproxy '*' -o '{}' -X POST \"$ANTHROPIC_BASE_URL/v1/messages\" \
         -H 'x-api-key: test' -H 'anthropic-version: 2023-06-01' \
         -H 'content-type: application/json' --data-binary '{}'\n",
        out.display(),
        body
    )
}

fn run(cmd: &mut Command) -> Output {
    let out = cmd.output().expect("run retake");
    eprintln!(
        "--- retake stderr ---\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn record(takes: &Path, upstream: &str, script: &str) -> Output {
    run(retake()
        .args(["record", "--yes", "--takes-dir"])
        .arg(takes)
        .args(["--record-anthropic-url", upstream, "--", "sh", "-c", script]))
}

fn replay(takes: &Path, script: &str) -> Output {
    run(retake()
        .args(["replay", "--takes-dir"])
        .arg(takes)
        .args(["--", "sh", "-c", script]))
}

/// Every fragment of the secret's random part, long enough to be unmistakable.
fn fragments() -> Vec<&'static str> {
    let tail = &SECRET["sk-ant-api03-".len()..];
    (0..=tail.len() - 8).map(|i| &tail[i..i + 8]).collect()
}

/// Asserts no file under `dir` (`.partial` files included) holds any fragment of the
/// secret.
fn assert_no_secret_under(dir: &Path) {
    let mut stack = vec![dir.to_owned()];
    let mut files = 0;
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            files += 1;
            let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
            for f in fragments() {
                assert!(
                    !text.contains(f),
                    "{f:?} found in {}:\n{text}",
                    path.display()
                );
            }
        }
    }
    assert!(files > 0, "nothing under {}", dir.display());
}

fn take_lines(takes: &Path) -> Vec<Value> {
    std::fs::read_to_string(takes.join("_main.take"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The streamed strings of `field` in the take's event records, in order.
fn recorded_pieces(lines: &[Value], field: &str) -> Vec<String> {
    lines
        .iter()
        .filter(|l| l["type"] == "event")
        .filter_map(|l| l["data"]["delta"][field].as_str().map(str::to_owned))
        .collect()
}

/// What a client reassembles from an SSE body: the streamed strings of `field`.
fn client_text(path: &Path, field: &str) -> String {
    let mut parser = SseParser::new();
    let mut events = Vec::new();
    parser.feed(&std::fs::read(path).unwrap(), &mut events);
    events
        .into_iter()
        .filter_map(|SseEvent { data, .. }| data)
        .filter_map(|d| serde_json::from_str::<Value>(&d).ok())
        .filter_map(|d| d["delta"][field].as_str().map(str::to_owned))
        .collect()
}

/// Records `steps` with `prompt` in the request, checks the disk, then replays the same
/// request (real secret included) and returns (take lines, replayed client file).
async fn round_trip(prompt: &str, steps: Vec<Step>) -> (Vec<Value>, PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let up = upstream(message(steps)).await;
    let rec = dir.path().join("rec.sse");
    let out = record(&takes, &up.uri, &post(prompt, &rec));
    assert_eq!(out.status.code(), Some(0));
    assert_no_secret_under(&takes);
    let lines = take_lines(&takes);
    drop(up);

    let rep = dir.path().join("rep.sse");
    let out = replay(&takes, &post(prompt, &rep));
    assert_eq!(out.status.code(), Some(0), "replay matches the real secret");
    (lines, rep, dir)
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_split_across_two_events() {
    let text = format!("Your key is {SECRET}, keep it safe.");
    let parts = split(&text, &[30]);
    let steps = vec![
        block(0, "text"),
        text_delta(0, &parts[0]),
        text_delta(0, &parts[1]),
        stop(0),
    ];
    let (lines, rep, _dir) = round_trip("hello", steps).await;
    assert_eq!(
        recorded_pieces(&lines, "text"),
        [
            format!("Your key is {PLACEHOLDER}"),
            ", keep it safe.".into()
        ]
    );
    assert_eq!(
        client_text(&rep, "text"),
        format!("Your key is {PLACEHOLDER}, keep it safe.")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_split_across_three_events_and_sent_in_the_request() {
    let text = format!("Key: {SECRET} done");
    let parts = split(&text, &[12, 40]);
    let steps = vec![
        block(0, "text"),
        text_delta(0, &parts[0]),
        text_delta(0, &parts[1]),
        text_delta(0, &parts[2]),
        stop(0),
    ];
    let prompt = format!("my key is {SECRET}");
    let (lines, rep, _dir) = round_trip(&prompt, steps).await;
    let request = lines.iter().find(|l| l["type"] == "request").unwrap();
    assert_eq!(
        request["body"]["messages"][0]["content"],
        format!("my key is {PLACEHOLDER}"),
        "request body redacted; same value, same placeholder as the response"
    );
    assert_eq!(
        recorded_pieces(&lines, "text"),
        [format!("Key: {PLACEHOLDER}"), String::new(), " done".into()]
    );
    assert_eq!(
        client_text(&rep, "text"),
        format!("Key: {PLACEHOLDER} done")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_in_tool_use_input_json() {
    let input = json!({"cmd": format!("export KEY={SECRET}")}).to_string();
    let parts = split(&input, &[3, 25, 50]);
    let mut steps = vec![block(0, "tool")];
    steps.extend(parts.iter().map(|p| json_delta(0, p)));
    steps.push(stop(0));
    let (_lines, rep, _dir) = round_trip("run it", steps).await;
    let reassembled: Value = serde_json::from_str(&client_text(&rep, "partial_json")).unwrap();
    assert_eq!(
        reassembled,
        json!({"cmd": format!("export KEY={PLACEHOLDER}")})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn same_secret_twice_gets_the_same_placeholder() {
    let other = "sk-ant-api03-Other0000000000000000000000000000000000000";
    let text = format!("{SECRET} vs {other} vs {SECRET}");
    let parts = split(&text, &[20, 70, 100]);
    let mut steps = vec![block(0, "text")];
    steps.extend(parts.iter().map(|p| text_delta(0, p)));
    steps.push(stop(0));
    let (lines, _rep, _dir) = round_trip("x", steps).await;
    assert_eq!(
        recorded_pieces(&lines, "text").concat(),
        format!("{PLACEHOLDER} vs <redacted:anthropic-api-key:2> vs {PLACEHOLDER}")
    );
}

/// The client gets each event as it arrives, though the take holds deltas back; nothing
/// of the secret is on disk while the stream waits mid-secret.
#[tokio::test(flavor = "multi_thread")]
async fn holding_back_does_not_delay_the_client_or_leak_to_the_partial() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let gate = Arc::new(Notify::new());
    let half = &SECRET[..30];
    let up = upstream(message(vec![
        block(0, "text"),
        text_delta(0, &format!("key {half}")),
        Step::Wait(Arc::clone(&gate)),
        text_delta(0, &SECRET[30..]),
        stop(0),
    ]))
    .await;
    let rec = dir.path().join("rec.sse");
    let mut child = retake()
        .args(["record", "--yes", "--takes-dir"])
        .arg(&takes)
        .args([
            "--record-anthropic-url",
            &up.uri,
            "--",
            "sh",
            "-c",
            &post("x", &rec),
        ])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !std::fs::read_to_string(&rec).is_ok_and(|t| t.contains(half)) {
        assert!(child.try_wait().unwrap().is_none(), "retake exited early");
        assert!(
            Instant::now() < deadline,
            "the client never got the first delta"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // The upstream is waiting mid-secret: the client already has the first half, the
    // take has the events before it but not the held delta.
    let partial = std::fs::read_to_string(takes.join("_main.take.partial")).unwrap();
    assert!(partial.contains("content_block_start"), "{partial}");
    assert!(!partial.contains("Zq7XwV3k"), "{partial}");
    assert_no_secret_under(&takes);
    gate.notify_one();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_no_secret_under(&takes);
}

#[tokio::test(flavor = "multi_thread")]
async fn user_patterns_from_retake_toml() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let config = dir.path().join("retake.toml");
    std::fs::write(
        &config,
        "[[redact.patterns]]\nname = \"employee-id\"\nregex = 'EMP-[0-9]{6}'\n",
    )
    .unwrap();
    let up = upstream(message(vec![
        block(0, "text"),
        text_delta(0, "id EMP-12"),
        text_delta(0, "3456 ok"),
        stop(0),
    ]))
    .await;
    let rec = dir.path().join("rec.sse");
    let out = run(retake()
        .current_dir(dir.path())
        .args(["record", "--yes", "--takes-dir"])
        .arg(&takes)
        .args([
            "--record-anthropic-url",
            &up.uri,
            "--",
            "sh",
            "-c",
            &post("EMP-123456", &rec),
        ]));
    assert_eq!(out.status.code(), Some(0));
    let text = std::fs::read_to_string(takes.join("_main.take")).unwrap();
    assert!(!text.contains("123456"), "{text}");
    assert!(text.contains("<redacted:employee-id:1>"), "{text}");

    // An unbounded pattern is refused at load, before anything runs.
    std::fs::write(
        &config,
        "[[redact.patterns]]\nname = \"x\"\nregex = 'tok_\\w+'\n",
    )
    .unwrap();
    let out = run(retake()
        .args(["record", "--yes", "--config"])
        .arg(&config)
        .arg("--takes-dir")
        .arg(&takes)
        .args(["--", "true"]));
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("max_len"));
}

/// A request carrying a base64 image, answered by a PNG: withheld by default (replay
/// matches the request by hash, answers 502 `retake_withheld` and fails the run), stored with
/// `--allow-unscanned image/*` (replay serves the bytes; the footer lists both parts).
#[tokio::test(flavor = "multi_thread")]
async fn unscannable_content_is_withheld_unless_allowed() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    let png: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00binary";
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(png, "image/png"))
        .mount(&server)
        .await;
    let body = json!({"model": "m", "max_tokens": 1, "messages": [{"role": "user", "content": [
        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgoAAAANSUhEUg=="}}
    ]}]});
    let call = |out: &Path| {
        format!(
            "curl -sS --noproxy '*' -o '{}' -w '%{{http_code}}' -X POST \
             \"$ANTHROPIC_BASE_URL/v1/messages\" -H 'content-type: application/json' \
             --data-binary '{body}' > '{}.status'\n",
            out.display(),
            out.display()
        )
    };
    let status = |out: &Path| std::fs::read_to_string(format!("{}.status", out.display())).unwrap();

    for allow in [None, Some("image/*")] {
        let dir = tempfile::tempdir().unwrap();
        let takes = dir.path().join("takes");
        let rec = dir.path().join("rec.bin");
        let mut cmd = retake();
        cmd.args(["record", "--yes", "--takes-dir"]).arg(&takes);
        if let Some(a) = allow {
            cmd.args(["--allow-unscanned", a]);
        }
        let out = run(cmd.args([
            "--record-anthropic-url",
            &server.uri(),
            "--",
            "sh",
            "-c",
            &call(&rec),
        ]));
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(
            std::fs::read(&rec).unwrap(),
            png,
            "the client gets the real bytes"
        );
        let lines = take_lines(&takes);
        let source = &lines[1]["body"]["messages"][0]["content"][0]["source"];
        let response = &lines[2];

        let rep = dir.path().join("rep.bin");
        let out = replay(&takes, &call(&rep));
        let replayed = std::fs::read(&rep).unwrap();
        match allow {
            None => {
                assert!(source.get("data").is_none(), "{source}");
                assert!(source["withheld"].as_str().unwrap().starts_with("sha256:"));
                assert_eq!(response["body_withheld"]["media_type"], "image/png");
                assert_eq!(status(&rep), "502");
                let err: Value = serde_json::from_slice(&replayed).unwrap();
                assert_eq!(err["error"]["type"], "retake_withheld");
                // The command succeeded, but replaying a withheld response fails the run.
                assert_eq!(out.status.code(), Some(1));
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(
                    stderr.contains("replayed 0 exchange(s) from") && stderr.contains("1 withheld"),
                    "{stderr}"
                );
                assert!(
                    stderr.contains("(0 unmatched, 0 exhausted, 1 withheld)"),
                    "{stderr}"
                );
            }
            Some(_) => {
                // ADR 0009 item 3: opted-in content goes to blob files.
                assert!(source.get("data").is_none(), "{source}");
                let image_blob = source["blob"].as_str().unwrap();
                assert_eq!(source["bytes"], 16, "the decoded size");
                let response_blob = response["body_blob"]["blob"].as_str().unwrap();
                assert_eq!(lines[0]["allow_unscanned"], json!(["image/*"]));
                let footer = lines.last().unwrap();
                assert_eq!(
                    footer["unscanned"],
                    json!([
                        {"exchange": 0, "record": "request", "pointer": "/messages/0/content/0/source",
                         "media_type": "image/png", "bytes": 16, "blob": image_blob},
                        {"exchange": 0, "record": "response", "pointer": "",
                         "media_type": "image/png", "bytes": png.len(), "blob": response_blob}
                    ])
                );
                assert_eq!(status(&rep), "200");
                assert_eq!(replayed, png);
                assert_eq!(out.status.code(), Some(0));
            }
        }
    }
}
