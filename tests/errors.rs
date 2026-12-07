//! Errors while recording non-streamed exchanges (ADR 0003 item 4), through the real
//! `retake` binary against a local `wiremock` upstream. Streamed cases are in
//! `tests/stream.rs`.
#![cfg(unix)]

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn retake(takes: &Path, upstream: &str, script: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_ALLOW_ERRORS",
        "ANTHROPIC_BASE_URL",
    ] {
        cmd.env_remove(var);
    }
    cmd.stdin(Stdio::null())
        .args(["record", "--yes", "--takes-dir"])
        .arg(takes)
        .args(["--record-anthropic-url", upstream, "--", "sh", "-c", script]);
    cmd
}

fn run(cmd: &mut Command) -> (Output, String) {
    let out = cmd.output().expect("run retake");
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    eprintln!("--- retake stderr ---\n{err}");
    (out, err)
}

/// Posts a message with `content` and writes the HTTP status to `<dir>/<name>`.
fn post(dir: &Path, name: &str, content: &str) -> String {
    let body =
        json!({"model": "m", "max_tokens": 1, "messages": [{"role": "user", "content": content}]});
    format!(
        "curl -sS --noproxy '*' -o /dev/null -w '%{{http_code}}' -X POST \
         \"$ANTHROPIC_BASE_URL/v1/messages\" -H 'content-type: application/json' \
         --data-binary '{body}' > '{}'\n",
        dir.join(name).display()
    )
}

fn status(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap()
}

fn error(status: u16, kind: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .insert_header("content-type", "application/json")
        .set_body_json(json!({"type": "error", "error": {"type": kind, "message": "x"}}))
}

fn ok() -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/json")
        .set_body_json(json!({"id": "msg_ok", "content": []}))
}

/// Responds with `first` once for messages containing `content`, then `then`.
async fn mount(
    server: &MockServer,
    content: &str,
    first: ResponseTemplate,
    then: ResponseTemplate,
) {
    let matcher = || body_partial_json(json!({"messages": [{"content": content}]}));
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(matcher())
        .respond_with(first)
        .up_to_n_times(1)
        .with_priority(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(matcher())
        .respond_with(then)
        .with_priority(2)
        .mount(server)
        .await;
}

fn take_lines(takes: &Path) -> Vec<Value> {
    std::fs::read_to_string(takes.join("_main.take"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn setup() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    std::fs::create_dir_all(&takes).unwrap();
    std::fs::write(takes.join("_main.take"), "previous take\n").unwrap();
    (dir, takes)
}

fn assert_refused(takes: &Path, out: &Output, err: &str, reason: &str) {
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("recording refused"), "{err}");
    assert!(err.contains(reason), "{err}");
    assert!(
        err.contains("pass --allow-errors to keep the recording despite these errors"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(takes.join("_main.take")).unwrap(),
        "previous take\n",
        "the previous take is kept"
    );
    // Decision D4: a refused recording's `.partial` is kept for debugging, without a
    // footer.
    let partial =
        std::fs::read_to_string(takes.join("_main.take.partial")).expect("the .partial is kept");
    assert!(!partial.contains(r#""type":"footer""#), "{partial}");
    assert!(
        err.contains("_main.take.partial kept for debugging"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn account_errors_refuse_the_recording() {
    for (code, kind) in [
        (401, "authentication_error"),
        (402, "billing_error"),
        (403, "permission_error"),
    ] {
        let (dir, takes) = setup();
        let server = MockServer::start().await;
        mount(&server, "a", error(code, kind), ok()).await;
        // Even a later success does not save it.
        let script = post(dir.path(), "1", "a") + &post(dir.path(), "2", "a");
        let (out, err) = run(&mut retake(&takes, &server.uri(), &script));
        assert_eq!(status(dir.path(), "1"), code.to_string());
        assert_refused(
            &takes,
            &out,
            &err,
            &format!("account error: #0 POST /v1/messages ({code})"),
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_5xx_is_transient() {
    // Decision D1: every 5xx, not only 500 and 529.
    let (dir, takes) = setup();
    let server = MockServer::start().await;
    mount(&server, "a", error(502, "api_error"), ok()).await;
    mount(&server, "b", error(503, "api_error"), ok()).await;
    mount(&server, "c", error(504, "api_error"), ok()).await;
    let d = dir.path();
    let script = post(d, "a1", "a")
        + &post(d, "a2", "a")
        + &post(d, "b1", "b")
        + &post(d, "b2", "b")
        + &post(d, "c1", "c")
        + &post(d, "c2", "c");
    let (out, err) = run(&mut retake(&takes, &server.uri(), &script));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(status(d, "b1"), "503");
    for line in [
        "#0 POST /v1/messages (502) (superseded by retry #1)",
        "#2 POST /v1/messages (503) (superseded by retry #3)",
        "#4 POST /v1/messages (504) (superseded by retry #5)",
    ] {
        assert!(err.contains(line), "{line}: {err}");
    }
    let dropped = take_lines(&takes)
        .iter()
        .filter(|l| l["type"] == "dropped")
        .count();
    assert_eq!(dropped, 3);

    // Not retried: refused.
    let (dir, takes) = setup();
    let server = MockServer::start().await;
    mount(&server, "a", error(503, "api_error"), ok()).await;
    let (out, err) = run(&mut retake(
        &takes,
        &server.uri(),
        &post(dir.path(), "1", "a"),
    ));
    assert_refused(
        &takes,
        &out,
        &err,
        "transient error not retried successfully: #0 POST /v1/messages (503)",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn transient_errors_retried_successfully_are_dropped() {
    let (dir, takes) = setup();
    let server = MockServer::start().await;
    mount(&server, "a", error(529, "overloaded_error"), ok()).await;
    mount(&server, "b", error(429, "rate_limit_error"), ok()).await;
    mount(&server, "c", error(500, "api_error"), ok()).await;
    // A request error is kept, and resolves nothing.
    mount(&server, "d", error(400, "invalid_request_error"), ok()).await;
    let d = dir.path();
    let script = post(d, "a1", "a")
        + &post(d, "b1", "b")
        + &post(d, "a2", "a")
        + &post(d, "c1", "c")
        + &post(d, "c2", "c")
        + &post(d, "b2", "b")
        + &post(d, "d1", "d");
    let (out, err) = run(&mut retake(&takes, &server.uri(), &script));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(status(d, "a1"), "529");
    assert_eq!(status(d, "d1"), "400");
    assert!(
        err.contains("dropped 3 exchange(s) that a successful retry superseded"),
        "{err}"
    );
    for line in [
        "#0 POST /v1/messages (529) (superseded by retry #2)",
        "#1 POST /v1/messages (429) (superseded by retry #5)",
        "#3 POST /v1/messages (500) (superseded by retry #4)",
    ] {
        assert!(err.contains(line), "{line}: {err}");
    }
    let lines = take_lines(&takes);
    let dropped: Vec<&Value> = lines.iter().filter(|l| l["type"] == "dropped").collect();
    assert_eq!(
        dropped,
        [
            &json!({"type": "dropped", "exchange": 0, "retried_by": 2}),
            &json!({"type": "dropped", "exchange": 3, "retried_by": 4}),
            &json!({"type": "dropped", "exchange": 1, "retried_by": 5}),
        ]
    );
    let statuses: Vec<u64> = lines
        .iter()
        .filter(|l| l["type"] == "response")
        .map(|l| l["status"].as_u64().unwrap())
        .collect();
    assert_eq!(
        statuses,
        [529, 429, 200, 500, 200, 200, 400],
        "lines stay in the file"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn transient_error_without_successful_retry_refuses() {
    let (dir, takes) = setup();
    let server = MockServer::start().await;
    mount(&server, "a", error(529, "overloaded_error"), ok()).await;
    // A retry of a different request does not count.
    mount(&server, "b", ok(), ok()).await;
    let script = post(dir.path(), "a", "a") + &post(dir.path(), "b", "b");
    let (out, err) = run(&mut retake(&takes, &server.uri(), &script));
    assert_refused(
        &takes,
        &out,
        &err,
        "transient error not retried successfully: #0 POST /v1/messages (529)",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn allow_errors_keeps_everything() {
    for opt_in in ["--allow-errors", "RETAKE_ALLOW_ERRORS"] {
        let (dir, takes) = setup();
        let server = MockServer::start().await;
        mount(&server, "a", error(401, "authentication_error"), ok()).await;
        mount(&server, "b", error(529, "overloaded_error"), ok()).await;
        let script = post(dir.path(), "a", "a")
            + &post(dir.path(), "b1", "b")
            + &post(dir.path(), "b2", "b");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
        cmd.env_remove("RETAKE_ALLOW_ERRORS")
            .stdin(Stdio::null())
            .arg("record");
        if opt_in == "--allow-errors" {
            cmd.arg(opt_in);
        } else {
            cmd.env(opt_in, "1");
        }
        cmd.args(["--yes", "--takes-dir"]).arg(&takes).args([
            "--record-anthropic-url",
            &server.uri(),
            "--",
            "sh",
            "-c",
            &script,
        ]);
        let (out, err) = run(&mut cmd);
        assert_eq!(out.status.code(), Some(0), "{err}");
        assert!(
            !err.contains("refused") && !err.contains("dropped"),
            "{err}"
        );
        let lines = take_lines(&takes);
        assert!(!lines.iter().any(|l| l["type"] == "dropped"));
        let statuses: Vec<u64> = lines
            .iter()
            .filter(|l| l["type"] == "response")
            .map(|l| l["status"].as_u64().unwrap())
            .collect();
        assert_eq!(statuses, [401, 529, 200]);
    }
}

/// A non-streamed error response's `error.type` is classified as an `error` event in a
/// stream is, and the stricter of its class and the status's wins (ADR 0003 item 4): an
/// account error type refuses whatever the status, and a type cannot make an account
/// status milder.
#[tokio::test(flavor = "multi_thread")]
async fn body_error_types_make_the_class_stricter_never_milder() {
    for (code, kind, reason) in [
        (
            400,
            "billing_error",
            "account error: #0 POST /v1/messages (400, billing_error)",
        ),
        (
            400,
            "permission_error",
            "account error: #0 POST /v1/messages (400, permission_error)",
        ),
        (
            401,
            "invalid_request_error",
            "account error: #0 POST /v1/messages (401)",
        ),
    ] {
        let (dir, takes) = setup();
        let server = MockServer::start().await;
        mount(&server, "a", error(code, kind), ok()).await;
        // Even a later success does not save it.
        let script = post(dir.path(), "1", "a") + &post(dir.path(), "2", "a");
        let (out, err) = run(&mut retake(&takes, &server.uri(), &script));
        assert_eq!(status(dir.path(), "1"), code.to_string());
        assert_refused(&takes, &out, &err, reason);
    }
}

/// A `400` whose body says `overloaded_error` is transient: dropped when retried
/// successfully, refusing the recording otherwise.
#[tokio::test(flavor = "multi_thread")]
async fn a_transient_body_error_type_is_transient_whatever_the_status() {
    let (dir, takes) = setup();
    let server = MockServer::start().await;
    mount(&server, "a", error(400, "overloaded_error"), ok()).await;
    let d = dir.path();
    let script = post(d, "1", "a") + &post(d, "2", "a");
    let (out, err) = run(&mut retake(&takes, &server.uri(), &script));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(status(d, "1"), "400");
    assert!(
        err.contains("#0 POST /v1/messages (400, overloaded_error) (superseded by retry #1)"),
        "{err}"
    );
    let dropped: Vec<Value> = take_lines(&takes)
        .into_iter()
        .filter(|l| l["type"] == "dropped")
        .collect();
    assert_eq!(
        dropped,
        [json!({"type": "dropped", "exchange": 0, "retried_by": 1})]
    );

    let (dir, takes) = setup();
    let server = MockServer::start().await;
    mount(&server, "a", error(400, "overloaded_error"), ok()).await;
    let (out, err) = run(&mut retake(
        &takes,
        &server.uri(),
        &post(dir.path(), "1", "a"),
    ));
    assert_refused(
        &takes,
        &out,
        &err,
        "transient error not retried successfully: #0 POST /v1/messages (400, overloaded_error)",
    );
}

/// A body that is not JSON, or has no `error.type`, is classified by its status alone.
#[tokio::test(flavor = "multi_thread")]
async fn without_an_error_type_the_status_decides() {
    let (dir, takes) = setup();
    let server = MockServer::start().await;
    let text = |status| {
        ResponseTemplate::new(status)
            .insert_header("content-type", "text/plain")
            .set_body_string("overloaded_error billing_error")
    };
    let untyped = |status| {
        ResponseTemplate::new(status)
            .insert_header("content-type", "application/json")
            .set_body_json(json!({"type": "error", "error": {"message": "billing_error"}}))
    };
    // Request errors: kept.
    mount(&server, "a", text(400), ok()).await;
    mount(&server, "b", untyped(400), ok()).await;
    // Transient by status: dropped once retried.
    mount(&server, "c", text(529), ok()).await;
    mount(&server, "d", untyped(503), ok()).await;
    let d = dir.path();
    let script = post(d, "a", "a")
        + &post(d, "b", "b")
        + &post(d, "c1", "c")
        + &post(d, "c2", "c")
        + &post(d, "d1", "d")
        + &post(d, "d2", "d");
    let (out, err) = run(&mut retake(&takes, &server.uri(), &script));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(status(d, "a"), "400");
    for line in [
        "#2 POST /v1/messages (529) (superseded by retry #3)",
        "#4 POST /v1/messages (503) (superseded by retry #5)",
    ] {
        assert!(err.contains(line), "{line}: {err}");
    }
    let dropped = take_lines(&takes)
        .iter()
        .filter(|l| l["type"] == "dropped")
        .count();
    assert_eq!(dropped, 2, "the 400s are kept");

    // A 401 with a body that is not JSON is still an account error.
    let (dir, takes) = setup();
    let server = MockServer::start().await;
    mount(&server, "a", text(401), ok()).await;
    let (out, err) = run(&mut retake(
        &takes,
        &server.uri(),
        &post(dir.path(), "1", "a"),
    ));
    assert_refused(
        &takes,
        &out,
        &err,
        "account error: #0 POST /v1/messages (401)",
    );
}

/// A port with nothing listening on it: every connection is refused.
async fn unreachable() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    uri
}

/// An upstream that closes its first connection after reading the request, before
/// sending any response headers, and answers later ones with `ok()`'s body.
async fn drops_first_connection() -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut first = true;
        while let Ok((mut socket, _)) = listener.accept().await {
            // Read the head and body of the request.
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = socket.read(&mut chunk).await.unwrap_or(0);
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_lowercase();
                let done = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse().unwrap());
                    body.len() >= length
                });
                if n == 0 || done {
                    break;
                }
            }
            if std::mem::take(&mut first) {
                continue; // dropping the socket closes the connection
            }
            let body = r#"{"id":"msg_ok","content":[]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (uri, task)
}

#[tokio::test(flavor = "multi_thread")]
async fn unreachable_provider_refuses_and_keeps_the_previous_take() {
    let (dir, takes) = setup();
    let upstream = unreachable().await;
    let script = post(dir.path(), "a1", "a") + &post(dir.path(), "a2", "a");
    // `retake` passes `--yes`: the previous take is still kept.
    let (out, err) = run(&mut retake(&takes, &upstream, &script));
    assert_eq!(status(dir.path(), "a1"), "502");
    assert_refused(
        &takes,
        &out,
        &err,
        "transient error not retried successfully: POST /v1/messages \
         (could not reach the provider)",
    );
    assert!(err.contains("2 upstream error(s)"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_dropped_before_headers_then_retried_successfully() {
    let (dir, takes) = setup();
    let (upstream, _server) = drops_first_connection().await;
    let script = post(dir.path(), "a1", "a") + &post(dir.path(), "a2", "a");
    let (out, err) = run(&mut retake(&takes, &upstream, &script));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(status(dir.path(), "a1"), "502");
    assert_eq!(status(dir.path(), "a2"), "200");
    assert!(
        err.contains("dropped 1 exchange(s) that a successful retry superseded"),
        "{err}"
    );
    assert!(
        err.contains("POST /v1/messages (could not reach the provider) (superseded by retry #0)"),
        "{err}"
    );
    let lines = take_lines(&takes);
    let types: Vec<&str> = lines.iter().map(|l| l["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        ["header", "request", "response", "footer"],
        "only the successful exchange is in the take"
    );
    assert_eq!(lines[2]["status"], 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn allow_errors_writes_the_take_when_the_provider_is_unreachable() {
    let (dir, takes) = setup();
    let upstream = unreachable().await;
    let script = post(dir.path(), "a1", "a");
    let (out, err) = run(retake(&takes, &upstream, &script).env("RETAKE_ALLOW_ERRORS", "1"));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(status(dir.path(), "a1"), "502");
    assert!(!err.contains("refused"), "{err}");
    let types: Vec<String> = take_lines(&takes)
        .iter()
        .map(|l| l["type"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        types,
        ["header", "footer"],
        "nothing recorded for the request"
    );
}
