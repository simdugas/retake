#![cfg(unix)]

use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const API_KEY: &str = "sk-proj-SECRETabcdefghijklmnopqrstuvwxyz0123456789";

fn retake() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_ALLOW_ERRORS",
        "RETAKE_PACING",
        "RETAKE_RECORD_ANTHROPIC_URL",
        "RETAKE_RECORD_OPENAI_URL",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_API_KEY",
        "OPENAI_BASE_URL",
        "OPENAI_API_KEY",
    ] {
        cmd.env_remove(var);
    }
    cmd.stdin(Stdio::null());
    cmd
}

fn record(takes: &Path, upstream: &MockServer, script: &str) -> Command {
    let mut cmd = retake();
    cmd.args(["record", "--yes", "--takes-dir"])
        .arg(takes)
        .args(["--record-openai-url", &format!("{}/v1", upstream.uri())])
        .args(["--", "sh", "-c", script]);
    cmd
}

fn replay(takes: &Path, script: &str) -> Command {
    let mut cmd = retake();
    cmd.args(["replay", "--takes-dir"])
        .arg(takes)
        .args(["--", "sh", "-c", script]);
    cmd
}

fn run(cmd: &mut Command) -> (Output, String) {
    let out = cmd.output().expect("run retake");
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    eprintln!("--- retake stderr ---\n{err}");
    (out, err)
}

fn chat(content: &str) -> Value {
    json!({"model": "gpt-test", "messages": [{"role": "user", "content": content}]})
}

/// A curl call to Chat Completions through the proxy, writing the body to `out` and the
/// status to `out.status`.
fn post(body: &Value, out: &Path) -> String {
    format!(
        "curl -sS -N --noproxy '*' -o '{out}' -w '%{{http_code}}' -X POST \
         \"$OPENAI_BASE_URL/chat/completions\" \
         -H 'authorization: Bearer {API_KEY}' -H 'openai-organization: org-test' \
         -H 'content-type: application/json' --data-binary '{body}' > '{out}.status'\n",
        out = out.display(),
    )
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn status(out: &Path) -> String {
    let mut p = out.as_os_str().to_owned();
    p.push(".status");
    read(Path::new(&p))
}

fn completion(text: &str) -> Value {
    json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": "gpt-test",
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": text}}],
    })
}

fn json_response(status: u16, body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .insert_header("content-type", "application/json")
        .insert_header("x-request-id", "req_123")
        .insert_header("openai-organization", "org-response")
        .set_body_json(body)
}

fn sse(data: &[&str]) -> ResponseTemplate {
    let body: String = data.iter().map(|d| format!("data: {d}\n\n")).collect();
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_raw(body, "text/event-stream")
}

/// The `data` of each event, parsed when it is JSON.
fn events(text: &str) -> Vec<Value> {
    text.split("\n\n")
        .filter_map(|e| e.strip_prefix("data: "))
        .map(|d| serde_json::from_str(d).unwrap_or_else(|_| json!(d)))
        .collect()
}

fn take_lines(takes: &Path) -> Vec<Value> {
    read(&takes.join("_main.take"))
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn records_and_replays_chat_completions_under_v1() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header(
            "authorization",
            format!("Bearer {API_KEY}").as_str(),
        ))
        .respond_with(json_response(200, &completion("hello")))
        .expect(1)
        .mount(&upstream)
        .await;

    let (rec, base) = (dir.path().join("rec.json"), dir.path().join("base.txt"));
    let script = format!(
        "echo \"$OPENAI_BASE_URL\" > '{}'\n{}",
        base.display(),
        post(&chat("hi"), &rec)
    );
    let (out, err) = run(&mut record(&takes, &upstream, &script));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(
        read(&base).trim_end().ends_with("/openai/v1"),
        "{}",
        read(&base)
    );
    assert_eq!(status(&rec), "200");
    let upstream_url = format!("{}/v1", upstream.uri());
    assert!(
        err.contains(&format!("OpenAI traffic via {upstream_url}")),
        "{err}"
    );
    assert!(
        err.contains("recorded 1 exchange(s) to") && !err.contains("(Anthropic traffic via"),
        "the summary names only providers that got traffic: {err}"
    );

    let text = read(&takes.join("_main.take"));
    assert!(!text.contains("SECRET"), "{text}");
    assert!(!text.contains("authorization"), "{text}");
    assert!(!text.contains("org-response"), "{text}");
    let lines = take_lines(&takes);
    let request = &lines[1];
    assert_eq!(request["provider"], "openai");
    assert_eq!(request["path"], "/v1/chat/completions");
    assert!(
        request["headers"]
            .as_array()
            .unwrap()
            .contains(&json!(["openai-organization", "org-test"])),
        "{request}"
    );
    assert!(
        lines[2]["headers"]
            .as_array()
            .unwrap()
            .contains(&json!(["x-request-id", "req_123"])),
        "{}",
        lines[2]
    );
    upstream.verify().await;
    drop(upstream);

    let (played, key) = (dir.path().join("played.json"), dir.path().join("key.txt"));
    let script = format!(
        "echo \"$OPENAI_API_KEY\" > '{}'\n{}",
        key.display(),
        post(&chat("hi"), &played)
    );
    let (out, err) = run(&mut replay(&takes, &script));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(read(&played), read(&rec));
    assert_eq!(read(&key).trim_end(), "retake-replay-placeholder-key");
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_call_arguments_match_as_json_and_mismatches_are_openai_shaped() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(json_response(200, &completion("done")))
        .mount(&upstream)
        .await;
    let body = |args: &str| {
        json!({"model": "gpt-test", "messages": [
            {"role": "user", "content": "refund"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "refund", "arguments": args}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "{\"ok\":true}"}
        ]})
    };
    let rec = dir.path().join("rec.json");
    let (out, err) = run(&mut record(
        &takes,
        &upstream,
        &post(&body("{\"order\":100,\"half\":true}"), &rec),
    ));
    assert_eq!(out.status.code(), Some(0), "{err}");
    drop(upstream);

    let reordered = dir.path().join("reordered.json");
    let (out, err) = run(&mut replay(
        &takes,
        &post(&body("{\"half\": true, \"order\": 100}"), &reordered),
    ));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(read(&reordered), read(&rec));

    let other = dir.path().join("other.json");
    let (out, err) = run(&mut replay(
        &takes,
        &post(&body("{\"order\":101,\"half\":true}"), &other),
    ));
    assert_ne!(out.status.code(), Some(0), "{err}");
    assert_eq!(status(&other), "400");
    let error: Value = serde_json::from_str(&read(&other)).unwrap();
    assert_eq!(error["error"]["type"], "retake_no_match", "{error}");
    assert_eq!(error["error"]["code"], "retake_no_match", "{error}");
    assert!(error["error"]["message"].is_string(), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_replay_as_recorded_and_need_done() {
    let dir = tempfile::tempdir().unwrap();
    let upstream = MockServer::start().await;
    let chunk = r#"{"id":"chatcmpl-1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"hi"}}]}"#;
    let stream_body = |content: &str| {
        json!({"model": "gpt-test", "stream": true,
               "messages": [{"role": "user", "content": content}]})
    };
    Mock::given(method("POST"))
        .and(body_partial_json(
            json!({"messages": [{"content": "done"}]}),
        ))
        .respond_with(sse(&[chunk, "[DONE]"]))
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"messages": [{"content": "cut"}]})))
        .respond_with(sse(&[chunk]))
        .mount(&upstream)
        .await;

    let takes = dir.path().join("complete");
    let rec = dir.path().join("rec.txt");
    let (out, err) = run(&mut record(
        &takes,
        &upstream,
        &post(&stream_body("done"), &rec),
    ));
    assert_eq!(out.status.code(), Some(0), "{err}");
    let played = dir.path().join("played.txt");
    let (out, err) = run(&mut replay(&takes, &post(&stream_body("done"), &played)));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(
        events(&read(&played)),
        events(&read(&rec)),
        "ADR 0001 item 2: values, not key order"
    );
    assert!(
        read(&played).ends_with("data: [DONE]\n\n"),
        "{}",
        read(&played)
    );

    let takes = dir.path().join("cut");
    let (out, err) = run(&mut record(
        &takes,
        &upstream,
        &post(&stream_body("cut"), &dir.path().join("cut.txt")),
    ));
    assert_ne!(out.status.code(), Some(0), "{err}");
    assert!(
        err.contains("transient error not retried successfully")
            && err.contains("stream ended without [DONE] from the provider"),
        "{err}"
    );
    assert!(
        !takes.join("_main.take").exists(),
        "the recording is refused"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn responses_streams_end_with_the_finished_response() {
    let dir = tempfile::tempdir().unwrap();
    let upstream = MockServer::start().await;
    let created = r#"{"type":"response.created","response":{"id":"resp_1"}}"#;
    let ending = |kind: &str, error: Value| {
        json!({"type": format!("response.{kind}"),
               "response": {"id": "resp_1", "status": kind, "error": error}})
        .to_string()
    };
    let error_event = r#"{"type":"error","code":"rate_limit_exceeded","message":"m","param":null}"#;
    let completed = ending("completed", json!(null));
    let incomplete = ending("incomplete", json!(null));
    let failed = ending("failed", json!({"code": "server_error", "message": "m"}));
    for (input, events) in [
        ("completed", vec![created, &completed]),
        ("incomplete", vec![created, &incomplete]),
        ("failed", vec![created, &failed]),
        ("error", vec![created, error_event]),
        ("cut", vec![created]),
    ] {
        Mock::given(method("POST"))
            .and(path("/v1/responses"))
            .and(body_partial_json(json!({"input": input})))
            .respond_with(sse(&events))
            .mount(&upstream)
            .await;
    }
    let script = |input: &str, out: &Path| {
        post(
            &json!({"model": "gpt-test", "stream": true, "input": input}),
            out,
        )
        .replace("/chat/completions", "/responses")
    };

    for input in ["completed", "incomplete"] {
        let takes = dir.path().join(input);
        let rec = dir.path().join("rec.txt");
        let (out, err) = run(&mut record(&takes, &upstream, &script(input, &rec)));
        assert_eq!(out.status.code(), Some(0), "{input}: {err}");
        let played = dir.path().join("played.txt");
        let (out, err) = run(&mut replay(&takes, &script(input, &played)));
        assert_eq!(out.status.code(), Some(0), "{input}: {err}");
        assert_eq!(events(&read(&played)), events(&read(&rec)), "{input}");
        assert_eq!(events(&read(&played)).len(), 2, "{input}");
    }

    for (input, why) in [
        ("failed", "server_error in the stream"),
        ("error", "rate_limit_exceeded in the stream"),
        ("cut", "stream ended without response.completed"),
    ] {
        let takes = dir.path().join(input);
        let (out, err) = run(&mut record(
            &takes,
            &upstream,
            &script(input, &dir.path().join("out.txt")),
        ));
        assert_ne!(out.status.code(), Some(0), "{input}: {err}");
        assert!(
            err.contains("transient error not retried successfully") && err.contains(why),
            "{input}: {err}"
        );
        assert!(!takes.join("_main.take").exists(), "{input}: refused");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn error_codes_and_stream_errors_are_classified() {
    let dir = tempfile::tempdir().unwrap();
    let upstream = MockServer::start().await;
    let quota = json!({"error": {"message": "You exceeded your current quota",
                                 "type": "insufficient_quota", "param": null,
                                 "code": "insufficient_quota"}});
    Mock::given(method("POST"))
        .and(body_partial_json(
            json!({"messages": [{"content": "quota"}]}),
        ))
        .respond_with(json_response(429, &quota))
        .mount(&upstream)
        .await;
    let bad = json!({"error": {"message": "bad", "type": "invalid_request_error",
                               "param": "messages", "code": "invalid_value"}});
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"messages": [{"content": "bad"}]})))
        .respond_with(json_response(400, &bad))
        .mount(&upstream)
        .await;
    let server_error =
        r#"{"error":{"message":"oops","type":"server_error","param":null,"code":null}}"#;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"messages": [{"content": "mid"}]})))
        .respond_with(sse(&[server_error, "[DONE]"]))
        .mount(&upstream)
        .await;

    let attempt = |name: &str| {
        let takes = dir.path().join(name);
        let script = post(&chat(name), &dir.path().join(format!("{name}.json")));
        let (out, err) = run(&mut record(&takes, &upstream, &script));
        (out.status.code(), err, takes.join("_main.take").exists())
    };

    let (code, err, kept) = attempt("quota");
    assert_ne!(code, Some(0), "{err}");
    assert!(
        err.contains("account error") && err.contains("429, insufficient_quota"),
        "a 429 out of quota is an account error, not a transient one: {err}"
    );
    assert!(!kept);

    let (code, err, kept) = attempt("bad");
    assert_eq!(code, Some(0), "a request error is kept as recorded: {err}");
    assert!(kept);

    let (code, err, kept) = attempt("mid");
    assert_ne!(code, Some(0), "{err}");
    assert!(err.contains("server_error in the stream"), "{err}");
    assert!(!kept);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_destination_without_v1_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let upstream = MockServer::start().await;

    let (out, err) = run(retake()
        .args(["record", "--yes", "--takes-dir"])
        .arg(&takes)
        .args(["--record-openai-url", &upstream.uri(), "--", "true"]));
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        err.contains("--record-openai-url") && err.contains("must end in /v1"),
        "{err}"
    );

    let rec = dir.path().join("rec.json");
    let (out, err) = run(retake()
        .args(["record", "--yes", "--takes-dir"])
        .arg(&takes)
        .env("OPENAI_BASE_URL", upstream.uri())
        .args(["--", "sh", "-c", &post(&chat("hi"), &rec)]));
    assert!(
        err.contains("warning: OPENAI_BASE_URL") && err.contains("OpenAI requests will fail"),
        "{err}"
    );
    assert_eq!(status(&rec), "502");
    assert!(err.contains("Retake has no OpenAI destination"), "{err}");
    assert_ne!(
        out.status.code(),
        Some(0),
        "the request never reached OpenAI: {err}"
    );
    assert!(upstream.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn one_take_holds_both_providers() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(json_response(200, &completion("from openai")))
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(json_response(200, &json!({"id": "msg_1", "content": []})))
        .mount(&upstream)
        .await;
    let anthropic = |out: &Path| {
        format!(
            "curl -sS --noproxy '*' -o '{}' -X POST \"$ANTHROPIC_BASE_URL/v1/messages\" \
             -H 'content-type: application/json' --data-binary '{}'\n",
            out.display(),
            json!({"model": "m", "max_tokens": 1, "messages": [{"role": "user", "content": "x"}]})
        )
    };
    let (a, o) = (dir.path().join("a.json"), dir.path().join("o.json"));
    let script = anthropic(&a) + &post(&chat("hi"), &o);
    let (out, err) =
        run(record(&takes, &upstream, &script).env("RETAKE_RECORD_ANTHROPIC_URL", upstream.uri()));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(
        err.contains(&format!(
            "(Anthropic traffic via {}, OpenAI traffic via {}/v1)",
            upstream.uri(),
            upstream.uri()
        )),
        "{err}"
    );
    let providers: Vec<Value> = take_lines(&takes)
        .into_iter()
        .filter(|l| l["type"] == "request")
        .map(|l| l["provider"].clone())
        .collect();
    assert_eq!(providers, [json!("anthropic"), json!("openai")]);
    drop(upstream);

    let (a2, o2) = (dir.path().join("a2.json"), dir.path().join("o2.json"));
    let (out, err) = run(&mut replay(
        &takes,
        &(anthropic(&a2) + &post(&chat("hi"), &o2)),
    ));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(read(&a2), read(&a));
    assert_eq!(read(&o2), read(&o));
}

/// A curl upload to OpenAI's Files API through the proxy.
fn upload(name: &str) -> String {
    format!(
        "echo hello > {name}.txt\n\
         curl -sS --noproxy '*' -o {name}.json -X POST \"$OPENAI_BASE_URL/files\" \
         -H 'authorization: Bearer {API_KEY}' -F purpose=assistants -F 'file=@{name}.txt'\n"
    )
}

fn reap(work: &Path, args: &[&str]) -> Command {
    let mut cmd = retake();
    cmd.current_dir(work)
        .args(["reap", "--yes", "--takes-dir", "takes"])
        .args(args);
    cmd
}

async fn files_api(server: &MockServer, id: &str) {
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(json_response(
            200,
            &json!({"id": id, "object": "file", "bytes": 6, "filename": "f.txt",
                    "purpose": "assistants"}),
        ))
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("/v1/files/{id}")))
        .respond_with(json_response(
            200,
            &json!({"id": id, "object": "file", "deleted": true}),
        ))
        .mount(server)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn uploaded_files_are_tracked_and_reaped_with_the_users_key() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let upstream = MockServer::start().await;
    files_api(&upstream, "file-abc123").await;

    let (out, err) = run(record(&work.join("takes"), &upstream, &upload("u")).current_dir(work));
    assert_eq!(out.status.code(), Some(0), "{err}");
    let resources: Vec<Value> = take_lines(&work.join("takes"))
        .into_iter()
        .filter(|l| l["type"] == "resource")
        .collect();
    assert_eq!(
        resources,
        [
            json!({"type": "resource", "exchange": 0, "provider": "openai", "kind": "file",
                "id": "file-abc123", "action": "created"})
        ]
    );

    let (out, err) = run(reap(
        work,
        &["--record-openai-url", &format!("{}/v1", upstream.uri())],
    )
    .env("OPENAI_API_KEY", "sk-reap-key")
    .env("OPENAI_ORG_ID", "org-reap")
    .env("OPENAI_PROJECT_ID", "proj_reap"));
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("deleted file file-abc123"), "{err}");
    let deletes: Vec<_> = upstream
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == "DELETE")
        .collect();
    assert_eq!(deletes.len(), 1);
    let h = |name: &str| {
        deletes[0]
            .headers
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
    };
    assert_eq!(deletes[0].url.path(), "/v1/files/file-abc123");
    assert_eq!(h("authorization").as_deref(), Some("Bearer sk-reap-key"));
    assert_eq!(h("openai-organization").as_deref(), Some("org-reap"));
    assert_eq!(h("openai-project").as_deref(), Some("proj_reap"));
    assert_eq!(h("anthropic-version"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_without_a_key_fails_only_its_own_deletions() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let upstream = MockServer::start().await;
    files_api(&upstream, "file-openai1").await;
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .and(header("x-api-key", "sk-ant-test"))
        .respond_with(json_response(
            200,
            &json!({"id": "file_ant1", "type": "file"}),
        ))
        .with_priority(1)
        .mount(&upstream)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/v1/files/file_ant1"))
        .respond_with(json_response(
            200,
            &json!({"id": "file_ant1", "type": "file_deleted"}),
        ))
        .mount(&upstream)
        .await;
    let anthropic_upload = "echo hi > a.txt\n\
        curl -sS --noproxy '*' -o a.json -X POST \"$ANTHROPIC_BASE_URL/v1/files\" \
        -H 'x-api-key: sk-ant-test' -F 'file=@a.txt'\n";
    let script = format!("{anthropic_upload}{}", upload("o"));
    let (out, err) = run(record(&work.join("takes"), &upstream, &script)
        .current_dir(work)
        .env("RETAKE_RECORD_ANTHROPIC_URL", upstream.uri()));
    assert_eq!(out.status.code(), Some(0), "{err}");

    let urls = [
        "--record-anthropic-url".to_owned(),
        upstream.uri(),
        "--record-openai-url".to_owned(),
        format!("{}/v1", upstream.uri()),
    ];
    let urls: Vec<&str> = urls.iter().map(String::as_str).collect();
    let (out, err) = run(&mut reap(work, &urls));
    assert_eq!(
        out.status.code(),
        Some(2),
        "no provider can be reached: {err}"
    );
    assert!(
        err.contains("neither ANTHROPIC_API_KEY nor ANTHROPIC_AUTH_TOKEN is set")
            && err.contains("OPENAI_API_KEY is not set"),
        "{err}"
    );

    let (out, err) = run(reap(work, &urls).env("ANTHROPIC_API_KEY", "sk-ant-reap"));
    assert_eq!(
        out.status.code(),
        Some(1),
        "OpenAI's file is still outstanding: {err}"
    );
    assert!(
        err.contains("error: cannot delete OpenAI resources: OPENAI_API_KEY is not set"),
        "{err}"
    );
    assert!(err.contains("deleted file file_ant1"), "{err}");
    assert!(err.contains("could not delete file file-openai1"), "{err}");
    assert!(err.contains("reaped 1 of 2"), "{err}");
}
