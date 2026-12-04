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
    assert_eq!(
        std::fs::read_to_string(takes.join("_main.take")).unwrap(),
        "previous take\n",
        "the previous take is kept"
    );
    assert!(
        !takes.join("_main.take.partial").exists(),
        "the .partial is discarded"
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
