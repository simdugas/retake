#![cfg(unix)]

use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use wiremock::matchers::{header, method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const FAKE_KEY: &str = "retake-test-key-not-real";

fn retake(upstream: &str, work: &Path, script: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_AUTH_TOKEN",
        "RETAKE_URL",
        "RETAKE_TOKEN",
        "RETAKE_FAIL_ON_STALE",
    ] {
        cmd.env_remove(var);
    }
    assert!(upstream.starts_with("http://127.0.0.1:"), "{upstream}");
    cmd.env("RETAKE_RECORD_ANTHROPIC_URL", upstream)
        .env("ANTHROPIC_API_KEY", FAKE_KEY)
        .stdin(Stdio::null())
        .current_dir(work);
    std::fs::write(work.join("run.sh"), format!("{PRELUDE}{script}")).unwrap();
    cmd
}

fn run(cmd: &mut Command) -> Output {
    let out = cmd.output().expect("run retake");
    eprintln!("--- retake stderr ---\n{}", stderr(&out));
    out
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

const PRELUDE: &str = r#"set -u
test_header() {
  test_id=$1
  if [ -n "$test_id" ]; then echo "x-retake-test: $test_id"; else echo "x-no-test: 1"; fi
}
upload() {
  name=$1 test_id=$2
  echo "hello" > "$name.txt"
  curl -sS --noproxy '*' -o "$name.json" -w '%{http_code}' -X POST "$ANTHROPIC_BASE_URL/v1/files" \
    -H "$(test_header "$test_id")" -H 'x-api-key: sk-test' -H 'anthropic-version: 2023-06-01' \
    -F "file=@$name.txt;type=text/plain" > "$name.status"
}
delete() {
  name=$1 test_id=$2 file_id=$3
  curl -sS --noproxy '*' -o "$name.json" -w '%{http_code}' -X DELETE "$ANTHROPIC_BASE_URL/v1/files/$file_id" \
    -H "$(test_header "$test_id")" -H 'x-api-key: sk-test' -H 'anthropic-version: 2023-06-01' > "$name.status"
}
batch() {
  name=$1 test_id=$2
  curl -sS --noproxy '*' -o "$name.json" -w '%{http_code}' -X POST "$ANTHROPIC_BASE_URL/v1/messages/batches" \
    -H "$(test_header "$test_id")" -H 'x-api-key: sk-test' -H 'anthropic-version: 2023-06-01' \
    -H 'content-type: application/json' --data-binary '{"requests":[]}' > "$name.status"
}
ask() {
  name=$1 test_id=$2 prompt=$3
  curl -sS --noproxy '*' -o "$name.json" -w '%{http_code}' -X POST "$ANTHROPIC_BASE_URL/v1/messages" \
    -H "$(test_header "$test_id")" -H 'x-api-key: sk-test' -H 'anthropic-version: 2023-06-01' \
    -H 'content-type: application/json' \
    --data-binary "{\"model\":\"m\",\"max_tokens\":8,\"messages\":[{\"role\":\"user\",\"content\":\"$prompt\"}]}" \
    > "$name.status"
}
ctl() {
  name=$1 route=$2 body=$3
  curl -sS --noproxy '*' -o "$name.json" -w '%{http_code}' -X POST "$RETAKE_URL$route" \
    -H "authorization: Bearer $RETAKE_TOKEN" -H 'content-type: application/json' \
    --data-binary "$body" > "$name.status"
}
hello() { curl -sS --noproxy '*' -o hello.json "$RETAKE_URL/_retake/hello" -H "authorization: Bearer $RETAKE_TOKEN"; }
begin() { name=$1 test_id=$2; ctl "$name" /_retake/v1/test/begin "{\"id\":\"$test_id\"}"; }
end() { name=$1 test_id=$2 outcome=$3; ctl "$name" /_retake/v1/test/end "{\"id\":\"$test_id\",\"outcome\":\"$outcome\"}"; }
"#;

const UNSHAPED_FILE_ID: &str = "file_up";

async fn provider() -> MockServer {
    let server = MockServer::start().await;
    let n = Arc::new(AtomicUsize::new(0));
    let uploads = Arc::clone(&n);
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(move |_: &Request| {
            let i = uploads.fetch_add(1, Ordering::SeqCst) + 1;
            ResponseTemplate::new(200)
                .set_body_json(json!({"id": format!("{UNSHAPED_FILE_ID}{i}"), "type": "file"}))
        })
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(format!("^/v1/files/{UNSHAPED_FILE_ID}[0-9]+$")))
        .respond_with(|req: &Request| {
            let id = req.url.path().rsplit('/').next().unwrap().to_owned();
            ResponseTemplate::new(200).set_body_json(json!({"id": id, "type": "file_deleted"}))
        })
        .mount(&server)
        .await;
    let batches = Arc::clone(&n);
    Mock::given(method("POST"))
        .and(path("/v1/messages/batches"))
        .respond_with(move |_: &Request| {
            let i = batches.fetch_add(1, Ordering::SeqCst) + 1;
            ResponseTemplate::new(200).set_body_json(json!({
                "id": format!("msgbatch_{i}"), "type": "message_batch",
                "processing_status": "in_progress"}))
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": "msg_1", "type": "message",
                "role": "assistant", "content": [{"type": "text", "text": "ok"}]})),
        )
        .mount(&server)
        .await;
    server
}

fn resources(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["type"] == "resource")
        .collect()
}

fn record(upstream: &str, work: &Path, script: &str) -> Output {
    run(retake(upstream, work, script).args([
        "record",
        "--yes",
        "--takes-dir",
        "takes",
        "--",
        "sh",
        "run.sh",
    ]))
}

fn reap(upstream: &str, work: &Path, args: &[&str]) -> Output {
    run(retake(upstream, work, "")
        .args(["reap", "--takes-dir", "takes"])
        .args(args))
}

async fn received(server: &MockServer, method: &str, prefix: &str) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == method && r.url.path().starts_with(prefix))
        .map(|r| r.url.path().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_then_delete_leaves_nothing_and_replay_creates_nothing() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let upstream = provider().await;
    let out = record(
        &upstream.uri(),
        work,
        "upload u '' && delete d '' file_up1\n",
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(!stderr(&out).contains("not deleted"), "{}", stderr(&out));
    let take = work.join("takes/_main.take");
    assert_eq!(
        resources(&take),
        [
            json!({"type": "resource", "exchange": 0, "provider": "anthropic", "kind": "file",
                "id": "file_up1", "action": "created"}),
            json!({"type": "resource", "exchange": 1, "provider": "anthropic", "kind": "file",
                "id": "file_up1", "action": "deleted"}),
        ]
    );
    let out = run(retake(&upstream.uri(), work, "").args(["check", "--takes-dir", "takes"]));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = reap(&upstream.uri(), work, &["--dry-run"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        stderr(&out).contains("no outstanding resources"),
        "{}",
        stderr(&out)
    );

    // ADR 0007 item 17: replay serves the recorded IDs and creates nothing.
    let before = upstream.received_requests().await.unwrap().len();
    let out = run(retake(
        &upstream.uri(),
        work,
        "upload u '' && delete d '' file_up1\n",
    )
    .args(["replay", "--takes-dir", "takes", "--", "sh", "run.sh"]));
    assert_eq!(out.status.code(), Some(0));
    assert!(
        std::fs::read_to_string(work.join("u.json"))
            .unwrap()
            .contains("file_up1")
    );
    assert_eq!(upstream.received_requests().await.unwrap().len(), before);
    assert!(!work.join("takes/_resource.take").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn leftover_upload_is_listed_then_reaped_with_yes_only() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let upstream = provider().await;
    let out = record(&upstream.uri(), work, "upload u ''\n");
    assert_eq!(out.status.code(), Some(0), "never refused for leftovers");
    let err = stderr(&out);
    assert!(
        err.contains("1 resource(s) created by this recording and not deleted; `retake reap`"),
        "{err}"
    );
    assert!(
        err.contains("retake:   file file_up1 (_main.take, exchange 0)"),
        "{err}"
    );

    let out = reap(&upstream.uri(), work, &["--dry-run"]);
    assert_eq!(out.status.code(), Some(0));
    let err = stderr(&out);
    assert!(err.contains("1 outstanding resource(s)"), "{err}");
    assert!(
        err.contains("file file_up1 (from _main.take, exchange 0)"),
        "{err}"
    );
    assert!(err.contains("dry run; nothing deleted"), "{err}");

    let out = reap(&upstream.uri(), work, &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("pass --yes"), "{}", stderr(&out));
    let out = run(retake(&upstream.uri(), work, "")
        .env("RETAKE_ASSUME_YES", "off")
        .args(["reap", "--takes-dir", "takes"]));
    assert_eq!(out.status.code(), Some(2));
    assert!(received(&upstream, "DELETE", "/v1/files").await.is_empty());

    let committed = std::fs::read(work.join("takes/_main.take")).unwrap();
    let out = run(retake(&upstream.uri(), work, "")
        .env("RETAKE_ASSUME_YES", "yes")
        .args(["reap", "--takes-dir", "takes"]));
    assert_eq!(out.status.code(), Some(0));
    assert!(
        stderr(&out).contains("deleted file file_up1"),
        "{}",
        stderr(&out)
    );
    assert!(stderr(&out).contains("reaped 1 of 1"), "{}", stderr(&out));
    // RR2: reap never modifies committed takes; its status lives in `_resource.take`.
    assert_eq!(
        std::fs::read(work.join("takes/_main.take")).unwrap(),
        committed
    );
    let deletes = upstream.received_requests().await.unwrap();
    let delete = deletes
        .iter()
        .find(|r| r.method.as_str() == "DELETE")
        .unwrap();
    assert_eq!(delete.url.path(), "/v1/files/file_up1");
    assert_eq!(delete.headers.get("x-api-key").unwrap(), FAKE_KEY);

    let marks = resources(&work.join("takes/_resource.take"));
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0]["action"], "reaped");
    assert!(marks[0].get("exchange").is_none());
    let out = reap(&upstream.uri(), work, &["--yes"]);
    assert!(
        stderr(&out).contains("no outstanding resources"),
        "{}",
        stderr(&out)
    );
    assert_eq!(received(&upstream, "DELETE", "/v1/files").await.len(), 1);
    let out = run(retake(&upstream.uri(), work, "").args(["check", "--takes-dir", "takes"]));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn failing_tests_upload_goes_to_resource_take_and_404_counts_as_reaped() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let upstream = provider().await;
    let script =
        "hello\nbegin b1 't.py::test_a'\nupload u 't.py::test_a'\nend e1 't.py::test_a' failed\n";
    let out = record(&upstream.uri(), work, script);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("file file_up1"), "{}", stderr(&out));
    let takes = work.join("takes");
    assert!(!takes.join("t.py/test_a.take").exists(), "discarded");
    let stashed = resources(&takes.join("_resource.take"));
    assert_eq!(
        stashed,
        [
            json!({"type": "resource", "exchange": 0, "provider": "anthropic", "kind": "file",
            "id": "file_up1", "action": "created", "take": "t.py/test_a.take",
            "test_id": "t.py::test_a"})
        ]
    );
    let out = run(retake(&upstream.uri(), work, "").args(["check", "--takes-dir", "takes"]));
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("0 take(s) in takes checked in"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = run(retake(&upstream.uri(), work, "").args(["ls", "--takes-dir", "takes"]));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("_resource"));

    let out = reap(&upstream.uri(), work, &["--dry-run"]);
    let err = stderr(&out);
    assert!(
        err.contains("file file_up1 (_resource.take, from t.py/test_a.take, exchange 0)"),
        "{err}"
    );

    let gone = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(header("x-api-key", FAKE_KEY))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&gone)
        .await;
    let out = reap(&gone.uri(), work, &["--yes"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        stderr(&out).contains("file file_up1 was already deleted (404)"),
        "{}",
        stderr(&out)
    );
    assert!(!takes.join("_resource.take").exists());
    gone.verify().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn batches_are_cancelled_before_they_are_deleted() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let upstream = provider().await;
    let out = record(&upstream.uri(), work, "batch b ''\n");
    assert_eq!(out.status.code(), Some(0));
    assert!(
        stderr(&out).contains("message_batch msgbatch_1"),
        "{}",
        stderr(&out)
    );
    assert_eq!(
        resources(&work.join("takes/_main.take"))[0]["kind"],
        "message_batch"
    );

    let reaper = MockServer::start().await;
    let cancelled = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&cancelled);
    Mock::given(method("DELETE"))
        .and(path("/v1/messages/batches/msgbatch_1"))
        .respond_with(move |_: &Request| {
            // Anthropic refuses to delete a batch that is still processing.
            if seen.load(Ordering::SeqCst) == 0 {
                ResponseTemplate::new(400)
            } else {
                ResponseTemplate::new(200)
            }
        })
        .expect(2)
        .mount(&reaper)
        .await;
    let count = Arc::clone(&cancelled);
    Mock::given(method("POST"))
        .and(path("/v1/messages/batches/msgbatch_1/cancel"))
        .respond_with(move |_: &Request| {
            count.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200)
        })
        .expect(1)
        .mount(&reaper)
        .await;
    let out = reap(&reaper.uri(), work, &["--yes"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        stderr(&out).contains("deleted message_batch msgbatch_1"),
        "{}",
        stderr(&out)
    );
    reaper.verify().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn session_fixture_upload_used_by_a_test_is_a_dependency() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let upstream = provider().await;
    let script = "hello\nupload s ''\nbegin b1 't.py::test_a'\nask a 't.py::test_a' 'summarize file_up1'\nend e1 't.py::test_a' passed\n";
    let out = record(&upstream.uri(), work, script);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(resources(&work.join("takes/_session.take")).len(), 1);

    let out = run(retake(&upstream.uri(), work, "hello\nupload s ''\n").args([
        "record",
        "--takes-dir",
        "takes",
        "--",
        "sh",
        "run.sh",
    ]));
    assert_eq!(out.status.code(), Some(2));
    let err = stderr(&out);
    assert!(
        err.contains("1 test take(s) use IDs from _session.take"),
        "{err}"
    );
    assert!(err.contains("t.py::test_a (t.py/test_a.take)"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn reap_asks_before_deleting() {
    use retake::resource::{Action, ResourceRecord, stash};
    let dir = tempfile::tempdir().unwrap();
    let worklist = dir.path().join("_resource.take");
    let record = ResourceRecord {
        exchange: Some(0),
        provider: "anthropic".into(),
        kind: "file".into(),
        id: "file_up9".into(),
        action: Action::Created,
        take: Some("t.py/test_a.take".into()),
        test_id: Some("t.py::test_a".into()),
    };
    stash(&worklist, &[record]).unwrap();
    let upstream = provider().await;
    let to = retake::reap::Destination::new(
        retake::exchange::Provider::Anthropic,
        Ok(upstream.uri()),
        |v| (v == "ANTHROPIC_API_KEY").then(|| FAKE_KEY.to_owned()),
    );
    let client = retake::reap::Client::new(vec![to]).unwrap();
    let options = retake::reap::Options {
        dry_run: false,
        assume_yes: false,
        interactive: true,
    };
    let mut out = Vec::new();
    let code = retake::reap::run(dir.path(), &client, &options, &mut &b"n\n"[..], &mut out)
        .await
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(code, 0);
    assert!(
        text.contains("delete these 1 resource(s) via http://127.0.0.1:"),
        "{text}"
    );
    assert!(text.contains("nothing deleted"), "{text}");
    assert!(received(&upstream, "DELETE", "/").await.is_empty());
    assert!(worklist.exists());

    let mut out = Vec::new();
    let code = retake::reap::run(dir.path(), &client, &options, &mut &b"y\n"[..], &mut out)
        .await
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("deleted file file_up9"), "{text}");
    assert_eq!(
        received(&upstream, "DELETE", "/").await,
        ["/v1/files/file_up9"]
    );
    assert!(!worklist.exists(), "nothing left on the worklist");
}

/// RR4: a batch that is still cancelling stays outstanding and reap exits 1.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_still_cancelling_fails_the_reap_until_it_ends() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let upstream = provider().await;
    let out = record(&upstream.uri(), work, "batch b ''\n");
    assert_eq!(out.status.code(), Some(0));

    let busy = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/v1/messages/batches/msgbatch_1"))
        .respond_with(ResponseTemplate::new(400))
        .expect(2)
        .mount(&busy)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages/batches/msgbatch_1/cancel"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&busy)
        .await;
    let out = reap(&busy.uri(), work, &["--yes"]);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(
        err.contains("message_batch msgbatch_1: cancelled but still processing"),
        "{err}"
    );
    assert!(err.contains("run `retake reap` again later"), "{err}");
    assert!(err.contains("reaped 0 of 1"), "{err}");
    busy.verify().await;

    let ended = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/v1/messages/batches/msgbatch_1"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&ended)
        .await;
    let out = reap(&ended.uri(), work, &["--yes"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    ended.verify().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reap_uses_the_auth_token_when_there_is_no_api_key() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let upstream = provider().await;
    let out = record(&upstream.uri(), work, "upload u ''\n");
    assert_eq!(out.status.code(), Some(0));

    let reaper = MockServer::start().await;
    let mut cmd = retake(&reaper.uri(), work, "");
    cmd.env_remove("ANTHROPIC_API_KEY");
    let out = run(cmd.args(["reap", "--yes", "--takes-dir", "takes"]));
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("ANTHROPIC_AUTH_TOKEN"),
        "{}",
        stderr(&out)
    );
    assert!(reaper.received_requests().await.unwrap().is_empty());

    Mock::given(method("DELETE"))
        .and(path("/v1/files/file_up1"))
        .and(header("authorization", "Bearer retake-test-token-not-real"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&reaper)
        .await;
    let mut cmd = retake(&reaper.uri(), work, "");
    cmd.env_remove("ANTHROPIC_API_KEY");
    let out = run(cmd
        .args(["reap", "--yes", "--takes-dir", "takes"])
        .env("ANTHROPIC_AUTH_TOKEN", "retake-test-token-not-real"));
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    reaper.verify().await;
    let requests = reaper.received_requests().await.unwrap();
    assert!(requests[0].headers.get("x-api-key").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn reap_escapes_strings_from_takes() {
    let work = tempfile::tempdir().unwrap();
    let work = work.path();
    let upstream = provider().await;
    let takes = work.join("takes");
    std::fs::create_dir_all(&takes).unwrap();
    let head = json!({"type": "header", "format": 1, "test_id": "t.py::test_x",
        "recorded_at": "2026-12-01T00:00:00.000Z", "retake_version": env!("CARGO_PKG_VERSION")});
    let resource = json!({"type": "resource", "exchange": 0, "provider": "anthropic",
        "kind": "fi\u{1b}]0;KIND\u{7}le", "id": "file_\u{1b}[2J\u{202e}1", "action": "created"});
    std::fs::write(
        takes.join("x\u{1b}]0;FN\u{7}.take"),
        format!("{head}\n{resource}\n{{\"type\":\"footer\",\"outcome\":\"passed\"}}\n"),
    )
    .unwrap();
    for args in [&["--dry-run"][..], &["--yes"]] {
        let out = reap(&upstream.uri(), work, args);
        let err = stderr(&out);
        assert_eq!(retake::escape::text(&err), err, "{err:?}");
        assert!(
            err.contains(
                "fi\\x1b]0;KIND\\x07le file_\\x1b[2J\\u{202e}1 (from x\\x1b]0;FN\\x07.take"
            ),
            "{err}"
        );
    }
    assert!(received(&upstream, "DELETE", "/").await.is_empty());
}
