//! Binary content (ADR 0009) through the real `retake` binary against a local `wiremock`
//! upstream; the wrapped command is `curl`. Nothing here contacts the internet.
#![cfg(unix)]

use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn retake() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_RECORD_ANTHROPIC_URL",
        "RETAKE_CONFIG",
        "RETAKE_ALLOW_UNSCANNED",
        "RETAKE_ALLOW_ERRORS",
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

fn record(takes: &Path, upstream: &str, extra: &[&str], script: &str) -> (Output, String) {
    run(retake()
        .args(["record", "--yes", "--takes-dir"])
        .arg(takes)
        .args(["--record-anthropic-url", upstream])
        .args(extra)
        .args(["--", "sh", "-c", script]))
}

fn replay(takes: &Path, script: &str) -> (Output, String) {
    run(retake()
        .args(["replay", "--takes-dir"])
        .arg(takes)
        .args(["--", "sh", "-c", script]))
}

#[allow(dead_code)] // used by later tests
fn check(takes: &Path) -> (Output, String) {
    let out = retake()
        .args(["check", "--takes-dir"])
        .arg(takes)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    eprintln!("--- retake check ---\n{text}");
    (out, text)
}

/// Posts `body` (a file) to `/v1/messages`, saving the response body to `<out>` and its
/// headers to `<out>.h`, and the status to `<out>.s`.
fn post_file(body: &Path, out: &Path, content_type: &str) -> String {
    format!(
        "curl -sS --noproxy '*' -o '{o}' -D '{o}.h' -w '%{{http_code}}' -X POST \
         \"$ANTHROPIC_BASE_URL/v1/messages\" -H 'x-api-key: test' \
         -H 'anthropic-version: 2023-06-01' -H 'content-type: {content_type}' \
         --data-binary '@{b}' > '{o}.s'\n",
        o = out.display(),
        b = body.display(),
    )
}

/// Writes `body` as JSON to `<dir>/<name>.json` and returns a curl call posting it.
fn post_json(dir: &Path, name: &str, body: &Value) -> String {
    let file = dir.join(format!("{name}.json"));
    std::fs::write(&file, body.to_string()).unwrap();
    post_file(&file, &dir.join(name), "application/json")
}

fn take_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn records<'a>(lines: &'a [Value], kind: &str) -> Vec<&'a Value> {
    lines.iter().filter(|l| l["type"] == kind).collect()
}

fn setup() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    std::fs::create_dir_all(&takes).unwrap();
    (dir, takes)
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

fn brotli(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut w = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
        w.write_all(data).unwrap();
    }
    out
}

fn zstd(data: &[u8]) -> Vec<u8> {
    zstd::encode_all(data, 3).unwrap()
}

fn compressed(status: u16, content_type: &str, encoding: &str, body: &[u8]) -> ResponseTemplate {
    let packed = match encoding {
        "gzip" => gzip(body),
        "br" => brotli(body),
        "zstd" => zstd(body),
        other => panic!("{other}"),
    };
    ResponseTemplate::new(status)
        .insert_header("content-encoding", encoding)
        .set_body_raw(packed, content_type)
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn message(text: &str) -> Value {
    json!({"model": "m", "max_tokens": 10, "messages": [{"role": "user", "content": text}]})
}

/// ADR 0009 item 10: gzip, br and zstd responses, one of them streamed, are decoded
/// while recording, stored decoded and replayed uncompressed without content-encoding.
#[tokio::test(flavor = "multi_thread")]
async fn compressed_responses_are_decoded_recorded_and_replayed() {
    let (dir, takes) = setup();
    let d = dir.path();
    let server = MockServer::start().await;
    let reply = json!({"id": "msg_1", "content": [{"type": "text", "text": "plain"}]});
    let sse = "event: message_start\ndata: {\"message\":{\"id\":\"msg_s\"},\"type\":\"message_start\"}\n\n\
               event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    for (i, (encoding, content_type, body)) in [
        ("gzip", "application/json", reply.to_string()),
        ("br", "application/json", reply.to_string()),
        ("zstd", "text/event-stream", sse.to_owned()),
    ]
    .into_iter()
    .enumerate()
    {
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(wiremock::matchers::body_partial_json(
                json!({"max_tokens": i}),
            ))
            .respond_with(compressed(200, content_type, encoding, body.as_bytes()))
            .mount(&server)
            .await;
    }
    let mut script = String::new();
    for i in 0..3 {
        let mut body = message("hi");
        body["max_tokens"] = json!(i);
        script += &post_json(d, &format!("r{i}"), &body);
    }
    let (out, err) = record(&takes, &server.uri(), &[], &script);
    assert_eq!(out.status.code(), Some(0), "{err}");
    // The client got decoded bodies while recording, too.
    assert_eq!(
        serde_json::from_str::<Value>(&read(&d.join("r0"))).unwrap(),
        reply
    );
    assert_eq!(read(&d.join("r2")), sse);

    let lines = take_lines(&takes.join("_main.take"));
    let responses = records(&lines, "response");
    assert_eq!(responses.len(), 3);
    for r in &responses {
        assert!(
            !r["headers"].to_string().contains("content-encoding"),
            "{r}"
        );
    }
    assert_eq!(responses[0]["body"], reply);
    assert_eq!(responses[1]["body"], reply);
    assert_eq!(responses[2]["stream"], true);
    let events = records(&lines, "event");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["data"]["message"]["id"], "msg_s");

    for i in 0..3 {
        std::fs::remove_file(d.join(format!("r{i}"))).unwrap();
    }
    let (out, err) = replay(&takes, &script);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(
        serde_json::from_str::<Value>(&read(&d.join("r1"))).unwrap(),
        reply
    );
    assert_eq!(read(&d.join("r2")), sse);
    for i in 0..3 {
        let headers = read(&d.join(format!("r{i}.h"))).to_lowercase();
        assert!(!headers.contains("content-encoding"), "{headers}");
    }
}

/// ADR 0009 item 10 with ADR 0003 item 4: a compressed account error is classified.
#[tokio::test(flavor = "multi_thread")]
async fn a_gzip_401_refuses_the_recording() {
    let (dir, takes) = setup();
    std::fs::write(takes.join("_main.take"), "previous take\n").unwrap();
    let server = MockServer::start().await;
    let error = json!({"type": "error", "error": {"type": "authentication_error", "message": "x"}});
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(compressed(
            401,
            "application/json",
            "gzip",
            error.to_string().as_bytes(),
        ))
        .mount(&server)
        .await;
    let script = post_json(dir.path(), "r", &message("hi"));
    let (out, err) = record(&takes, &server.uri(), &[], &script);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("recording refused"), "{err}");
    assert!(err.contains("account error"), "{err}");
    assert_eq!(read(&takes.join("_main.take")), "previous take\n");
    // The kept `.partial` holds the decoded error, not a withheld body.
    let partial = take_lines(&takes.join("_main.take.partial"));
    assert_eq!(records(&partial, "response")[0]["body"], error);
}
