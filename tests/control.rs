//! End-to-end tests of the plugin control protocol (ADR 0006) and per-test takes, with
//! the real `retake` binary.
//!
//! The wrapped command is a shell script that plays the test-runner plugin with `curl`:
//! `hello`, then `test/begin`, provider requests carrying the test-ID header, and
//! `test/end`. The upstream is a local `wiremock` server.
#![cfg(unix)]

use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn retake(mode: &str, takes: &Path, work: &Path, script: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_RECORD_ANTHROPIC_URL",
        "ANTHROPIC_BASE_URL",
        "RETAKE_URL",
        "RETAKE_TOKEN",
        "RETAKE_FAIL_ON_STALE",
    ] {
        cmd.env_remove(var);
    }
    cmd.stdin(Stdio::null())
        .current_dir(work)
        .arg(mode)
        .arg("--takes-dir")
        .arg(takes);
    std::fs::write(work.join("run.sh"), format!("{PRELUDE}{script}")).unwrap();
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

/// Shell helpers for the scripts:
/// - `ctl NAME PATH [BODY]`: a control call; saves the body to `NAME.json` and the status
///   to `NAME.status`.
/// - `ask NAME TEST TURN`: a provider request for `TEST` (empty: no test ID) asking
///   `TURN`; saves like `ctl`.
const PRELUDE: &str = r#"set -u
ctl() {
  if [ $# -ge 3 ]; then
    curl -sS --noproxy '*' -o "$1.json" -w '%{http_code}' -X POST "$RETAKE_URL$2" \
      -H "authorization: Bearer $RETAKE_TOKEN" -H 'content-type: application/json' \
      --data-binary "$3" > "$1.status"
  else
    curl -sS --noproxy '*' -o "$1.json" -w '%{http_code}' "$RETAKE_URL$2" \
      -H "authorization: Bearer $RETAKE_TOKEN" > "$1.status"
  fi
}
ask() {
  if [ -n "$2" ]; then set -- "$1" "$3" -H "x-retake-test: $2"; else set -- "$1" "$3"; fi
  name=$1; turn=$2; shift 2
  curl -sS --noproxy '*' -o "$name.json" -w '%{http_code}' -X POST \
    "$ANTHROPIC_BASE_URL/v1/messages" -H 'x-api-key: sk-test' \
    -H 'anthropic-version: 2023-06-01' -H 'content-type: application/json' "$@" \
    --data-binary "{\"model\":\"m\",\"max_tokens\":8,\"messages\":[{\"role\":\"user\",\"content\":\"$turn\"}]}" \
    > "$name.status"
}
begin() { ctl "$1" /_retake/v1/test/begin "{\"id\":\"$2\"}"; }
end() { ctl "$1" /_retake/v1/test/end "{\"id\":\"$2\",\"outcome\":\"$3\"}"; }
"#;

fn read(work: &Path, name: &str) -> (String, Value) {
    let status = std::fs::read_to_string(work.join(format!("{name}.status"))).unwrap();
    let body = std::fs::read(work.join(format!("{name}.json"))).unwrap();
    let value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, value)
}

/// Every line of the take at `path` as JSON.
fn lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Answers every request with the text of its first user message, after `delay`.
async fn echo_upstream(delay: Duration) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            let body: Value = serde_json::from_slice(&req.body).unwrap();
            let turn = body["messages"][0]["content"].as_str().unwrap().to_owned();
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .set_body_json(json!({
                    "id": format!("msg_{turn}"),
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "text", "text": format!("re: {turn}")}],
                }))
                .set_delay(delay)
        })
        .mount(&server)
        .await;
    server
}

fn sh(cmd: &mut Command) -> &mut Command {
    cmd.args(["--", "sh", "run.sh"])
}

const SUITE: &str = r#"
ctl hello /_retake/hello
ask session "" setup
begin b1 tests/test_a.py::test_one
ask a1 tests/test_a.py::test_one one
end e1 tests/test_a.py::test_one passed
begin b2 'tests/test_a.py::test_two[x]'
ask a2 'tests/test_a.py::test_two[x]' two
ask a3 'tests/test_a.py::test_two[x]' three
end e2 'tests/test_a.py::test_two[x]' passed
begin b3 tests/test_a.py::test_flaky
ask a4 tests/test_a.py::test_flaky "$FLAKY"
end e3 tests/test_a.py::test_flaky "$FLAKY_OUTCOME"
"#;

#[tokio::test(flavor = "multi_thread")]
async fn records_one_take_per_test_and_replays_them() {
    let upstream = echo_upstream(Duration::ZERO).await;
    let dir = tempfile::tempdir().unwrap();
    let (takes, work) = (dir.path().join("takes"), dir.path().join("work"));
    std::fs::create_dir_all(&work).unwrap();

    // First recording: everything passes.
    let mut cmd = retake("record", &takes, &work, SUITE);
    cmd.arg("--record-anthropic-url")
        .arg(upstream.uri())
        .env("FLAKY", "good")
        .env("FLAKY_OUTCOME", "passed");
    let out = run(sh(&mut cmd));
    assert!(out.status.success(), "{}", stderr(&out));

    let (status, hello) = read(&work, "hello");
    assert_eq!(status, "200");
    assert_eq!(hello["protocol"], json!({"min": 1, "max": 1}));
    assert_eq!(hello["mode"], "record");
    assert_eq!(hello["inflight_timeout_ms"], 120_000);
    let (status, b2) = read(&work, "b2");
    assert_eq!(status, "200");
    assert_eq!(b2["take"], "tests/test_a.py/test_two/case-x.take");
    let (_, e2) = read(&work, "e2");
    assert_eq!(e2["result"], "recorded 2 exchange(s)");
    assert_eq!(e2["failures"], json!([]));

    let one = lines(&takes.join("tests/test_a.py/test_one.take"));
    assert_eq!(one[0]["test_id"], "tests/test_a.py::test_one");
    assert_eq!(
        one.last().unwrap(),
        &json!({"type": "footer", "outcome": "passed"})
    );
    assert_eq!(one.len(), 4, "header, request, response, footer");
    let two = lines(&takes.join("tests/test_a.py/test_two/case-x.take"));
    assert_eq!(two.len(), 6);
    let session = lines(&takes.join("_session.take"));
    assert_eq!(session[0]["test_id"], "_session");
    assert_eq!(session.last().unwrap()["run_exit"], 0);
    assert!(!takes.join("_main.take").exists(), "_main.take is unused");
    let flaky_path = takes.join("tests/test_a.py/test_flaky.take");
    let good_flaky = std::fs::read(&flaky_path).unwrap();
    assert!(String::from_utf8_lossy(&good_flaky).contains("re: good"));

    // Second recording: the flaky test fails, so its previous take is kept.
    let mut cmd = retake("record", &takes, &work, SUITE);
    cmd.arg("--record-anthropic-url")
        .arg(upstream.uri())
        .env("FLAKY", "bad")
        .env("FLAKY_OUTCOME", "failed");
    let out = run(sh(&mut cmd));
    assert!(out.status.success(), "{}", stderr(&out));
    let (_, e3) = read(&work, "e3");
    assert_eq!(
        e3["result"],
        "test failed; recording discarded, previous take kept"
    );
    assert_eq!(std::fs::read(&flaky_path).unwrap(), good_flaky);
    assert!(
        !takes
            .join("tests/test_a.py/test_flaky.take.partial")
            .exists()
    );
    assert!(stderr(&out).contains("3 test take(s) recorded"));

    let received = upstream.received_requests().await.unwrap();
    assert_eq!(received.len(), 10, "two recordings of five requests");
    assert!(
        received
            .iter()
            .all(|r| !r.headers.contains_key("x-retake-test")),
        "the test-ID header is Retake's and never reaches the provider"
    );

    // Replay with the upstream gone: every test is served from its own take.
    drop(upstream);
    let mut cmd = retake("replay", &takes, &work, SUITE);
    cmd.env("FLAKY", "good").env("FLAKY_OUTCOME", "passed");
    let out = run(sh(&mut cmd));
    assert!(out.status.success(), "{}", stderr(&out));
    for (name, text) in [
        ("session", "re: setup"),
        ("a1", "re: one"),
        ("a3", "re: three"),
        ("a4", "re: good"),
    ] {
        let (status, body) = read(&work, name);
        assert_eq!(status, "200", "{name}");
        assert_eq!(body["content"][0]["text"], text, "{name}");
    }
    let (_, b1) = read(&work, "b1");
    assert!(b1["recorded_at"].as_str().unwrap().ends_with('Z'));
    let (_, e1) = read(&work, "e1");
    assert_eq!(e1["result"], "replayed");
    assert!(
        stderr(&out).contains("replayed 5 exchange(s)"),
        "{}",
        stderr(&out)
    );
}

fn work_dirs() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let (takes, work) = (dir.path().join("takes"), dir.path().join("work"));
    std::fs::create_dir_all(&work).unwrap();
    (dir, takes, work)
}

#[tokio::test(flavor = "multi_thread")]
async fn control_calls_need_the_token_and_late_requests_are_rejected() {
    let upstream = echo_upstream(Duration::ZERO).await;
    let (_dir, takes, work) = work_dirs();
    let script = r#"
curl -sS --noproxy '*' -o nohdr.json -w '%{http_code}' "$RETAKE_URL/_retake/hello" > nohdr.status
( RETAKE_TOKEN=wrong; ctl wrong /_retake/hello )
ctl hello /_retake/hello
[ -n "$GHOST" ] && ctl ghost /_retake/v1/test/begin '{"id":"t.py::ghost","cassette_name":"../x"}'
begin b t.py::test_late
end e t.py::test_late passed
ask late t.py::test_late hi
ask unknown t.py::never_begun hi
"#;
    // The wrong token is set in a subshell: `VAR=x func` keeps VAR set after the function
    // returns in some POSIX shells (macOS's /bin/sh, bash 3.2 in POSIX mode), which made
    // every later control call here unauthorized.
    // A refused begin fails the run, like a late request with --fail-on-late-requests.
    for (ghost, fail_on_late) in [(false, false), (false, true), (true, false)] {
        let mut cmd = retake("record", &takes, &work, script);
        cmd.arg("--record-anthropic-url")
            .arg(upstream.uri())
            .env("GHOST", if ghost { "1" } else { "" });
        if fail_on_late {
            cmd.arg("--fail-on-late-requests");
        }
        let out = run(sh(&mut cmd));
        let ok = !ghost && !fail_on_late;
        assert_eq!(out.status.success(), ok, "{}", stderr(&out));
        for name in ["nohdr", "wrong"] {
            let (status, body) = read(&work, name);
            assert_eq!(status, "401", "{name}");
            assert_eq!(body["error"]["type"], "retake_unauthorized");
        }
        for name in ["hello", "b", "e"] {
            let (status, body) = read(&work, name);
            assert_eq!(status, "200", "{name}: {body}");
        }
        if ghost {
            let (status, body) = read(&work, "ghost");
            assert_eq!(status, "400");
            assert_eq!(body["error"]["type"], "retake_bad_name");
            assert!(
                stderr(&out).contains("FAILED ../x: not started"),
                "{}",
                stderr(&out)
            );
        }
        let (status, body) = read(&work, "late");
        assert_eq!(status, "400");
        assert_eq!(body["type"], "error");
        assert_eq!(body["error"]["type"], "retake_test_finished");
        let (status, body) = read(&work, "unknown");
        assert_eq!(status, "400");
        assert_eq!(body["error"]["type"], "retake_unknown_test");
        let err = stderr(&out);
        assert!(err.contains("1 late request(s) rejected"), "{err}");
        assert!(err.contains("t.py::test_late: POST /v1/messages"), "{err}");
        let (_, e) = read(&work, "e");
        assert_eq!(e["result"], "no requests; nothing written");
        assert!(!takes.join("t.py/test_late.take").exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_fails_a_test_that_leaves_exchanges_unused() {
    let upstream = echo_upstream(Duration::ZERO).await;
    let (_dir, takes, work) = work_dirs();
    let script = r#"
ctl hello /_retake/hello
begin b t.py::test_x
ask a1 t.py::test_x one
[ "$MODE" = record ] && ask a2 t.py::test_x two
end e t.py::test_x passed
begin bm t.py::test_missing
ask m t.py::test_missing one
end em t.py::test_missing passed
"#;
    let mut cmd = retake("record", &takes, &work, script);
    cmd.arg("--record-anthropic-url")
        .arg(upstream.uri())
        .env("MODE", "record");
    assert!(run(sh(&mut cmd)).status.success());
    std::fs::remove_file(takes.join("t.py/test_missing.take")).unwrap();

    let mut cmd = retake("replay", &takes, &work, script);
    cmd.env("MODE", "replay");
    let out = run(sh(&mut cmd));
    assert_eq!(out.status.code(), Some(1), "Retake's part failed");
    let (_, e) = read(&work, "e");
    assert_eq!(e["result"], "replay failed");
    let failures = e["failures"].to_string();
    assert!(failures.contains("never requested"), "{failures}");
    let (status, body) = read(&work, "m");
    assert_eq!(status, "400");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no take recorded for \"t.py::test_missing\""),
        "{body}"
    );
    let (_, em) = read(&work, "em");
    assert_eq!(
        em["failures"],
        json!(["1 request(s) had no recorded response"])
    );
    assert!(
        stderr(&out).contains("FAILED t.py/test_x.take"),
        "{}",
        stderr(&out)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_reports_stale_per_test_takes() {
    // ADR 0010 items 4-5, for a per-test take recorded by an older Retake.
    let upstream = echo_upstream(Duration::ZERO).await;
    let (_dir, takes, work) = work_dirs();
    let script = r#"
ctl hello /_retake/hello
begin b t.py::test_old
ask a t.py::test_old one
end e t.py::test_old passed
"#;
    let mut cmd = retake("record", &takes, &work, script);
    cmd.arg("--record-anthropic-url").arg(upstream.uri());
    assert!(run(sh(&mut cmd)).status.success());
    let path = takes.join("t.py/test_old.take");
    let text = std::fs::read_to_string(&path).unwrap();
    let recorded = format!("\"retake_version\":\"{}\"", env!("CARGO_PKG_VERSION"));
    assert!(text.contains(&recorded), "{text}");
    std::fs::write(
        &path,
        text.replace(&recorded, "\"retake_version\":\"0.0.1\""),
    )
    .unwrap();

    let out = run(sh(&mut retake("replay", &takes, &work, script)));
    assert!(out.status.success(), "a warning by default");
    assert!(
        stderr(&out).contains("t.py/test_old.take is stale (recorded by Retake 0.0.1;"),
        "{}",
        stderr(&out)
    );
    let mut cmd = retake("replay", &takes, &work, script);
    cmd.arg("--fail-on-stale");
    let out = run(sh(&mut cmd));
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("1 stale take(s) (--fail-on-stale)"));
}

#[tokio::test(flavor = "multi_thread")]
async fn keep_failed_marks_the_take_and_replay_needs_allow_failed() {
    let upstream = echo_upstream(Duration::ZERO).await;
    let (_dir, takes, work) = work_dirs();
    let script = r#"
ctl hello /_retake/hello
begin b t.py::test_bad
ask a t.py::test_bad one
end e t.py::test_bad failed
"#;
    let mut cmd = retake("record", &takes, &work, script);
    cmd.arg("--record-anthropic-url")
        .arg(upstream.uri())
        .arg("--keep-failed");
    assert!(run(sh(&mut cmd)).status.success());
    let take = lines(&takes.join("t.py/test_bad.take"));
    assert_eq!(
        take.last().unwrap(),
        &json!({"type": "footer", "outcome": "failed"})
    );

    let out = run(sh(&mut retake("replay", &takes, &work, script)));
    assert!(!out.status.success());
    let (status, body) = read(&work, "b");
    assert_eq!(status, "409");
    assert_eq!(body["error"]["type"], "retake_failed_take");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--allow-failed")
    );

    let mut cmd = retake("replay", &takes, &work, script);
    cmd.arg("--allow-failed");
    let out = run(sh(&mut cmd));
    assert!(out.status.success(), "{}", stderr(&out));
    let (status, body) = read(&work, "a");
    assert_eq!(status, "200");
    assert_eq!(body["content"][0]["text"], "re: one");
}

#[tokio::test(flavor = "multi_thread")]
async fn end_waits_for_requests_in_flight_up_to_the_timeout() {
    let upstream = echo_upstream(Duration::from_millis(1500)).await;
    let (_dir, takes, work) = work_dirs();
    // The request runs in the background; `end` comes while it is in flight.
    let script = r#"
ctl hello /_retake/hello
begin b t.py::test_slow
ask a t.py::test_slow one &
sleep 0.5
end e t.py::test_slow passed
wait
"#;
    let mut cmd = retake("record", &takes, &work, script);
    cmd.arg("--record-anthropic-url").arg(upstream.uri());
    let out = run(sh(&mut cmd));
    assert!(out.status.success(), "{}", stderr(&out));
    let (_, e) = read(&work, "e");
    assert_eq!(e["result"], "recorded 1 exchange(s)", "end waited");

    let mut cmd = retake("record", &takes, &work, script);
    cmd.arg("--record-anthropic-url")
        .arg(upstream.uri())
        .args(["--inflight-timeout", "0"]);
    let out = run(sh(&mut cmd));
    assert!(out.status.success(), "{}", stderr(&out));
    let (_, e) = read(&work, "e");
    assert_eq!(
        e["result"],
        "no completed exchanges; nothing written, previous take kept; 1 request(s) still \
         in flight 0s after the test ended were dropped"
    );
    assert!(takes.join("t.py/test_slow.take").exists());
    assert_eq!(e["failures"], json!([]));
    assert!(
        stderr(&out).contains("dropped POST /v1/messages"),
        "{}",
        stderr(&out)
    );
    let (status, _) = read(&work, "a");
    assert_eq!(status, "200", "the client still gets its response");
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_without_any_take_fails_before_running_the_command() {
    let (_dir, takes, work) = work_dirs();
    // Neither a missing directory nor one holding only a leftover `.partial` has a take.
    for partial in [false, true] {
        if partial {
            std::fs::create_dir_all(takes.join("t.py")).unwrap();
            std::fs::write(takes.join("t.py/test_x.take.partial"), b"{}\n").unwrap();
        }
        let out = run(sh(&mut retake("replay", &takes, &work, "touch ran\n")));
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        assert!(stderr(&out).contains("cannot load"), "{}", stderr(&out));
        assert!(!work.join("ran").exists(), "the command must not run");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_with_only_per_test_takes_runs_without_main_take() {
    let upstream = echo_upstream(Duration::ZERO).await;
    let (_dir, takes, work) = work_dirs();
    let script = r#"
touch ran
ctl hello /_retake/hello
begin b t.py::test_x
ask a t.py::test_x one
end e t.py::test_x passed
"#;
    let mut cmd = retake("record", &takes, &work, script);
    cmd.arg("--record-anthropic-url").arg(upstream.uri());
    assert!(run(sh(&mut cmd)).status.success());
    assert!(!takes.join("_main.take").exists());
    std::fs::remove_file(work.join("ran")).unwrap();

    drop(upstream);
    let out = run(sh(&mut retake("replay", &takes, &work, script)));
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(work.join("ran").exists());
    let (status, body) = read(&work, "a");
    assert_eq!(status, "200");
    assert_eq!(body["content"][0]["text"], "re: one");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_passing_test_without_requests_removes_its_previous_take() {
    let upstream = echo_upstream(Duration::ZERO).await;
    let (_dir, takes, work) = work_dirs();
    let script = r#"
ctl hello /_retake/hello
begin b t.py::test_x
[ "$CALL" = 1 ] && ask a t.py::test_x one
end e t.py::test_x "$OUTCOME"
"#;
    let record = |call: &str, outcome: &str| {
        let mut cmd = retake("record", &takes, &work, script);
        cmd.arg("--record-anthropic-url")
            .arg(upstream.uri())
            .env("CALL", call)
            .env("OUTCOME", outcome);
        let out = run(sh(&mut cmd));
        assert!(out.status.success(), "{}", stderr(&out));
        (read(&work, "e").1, stderr(&out))
    };
    let take = takes.join("t.py/test_x.take");
    record("1", "passed");
    assert!(take.exists());

    // Failing without requests: the previous take stays.
    let (e, _) = record("0", "failed");
    assert_eq!(
        e["result"],
        "test failed; recording discarded, previous take kept"
    );
    assert!(take.exists());

    // Passing without requests: the stale take is removed and the summary says so.
    let (e, err) = record("0", "passed");
    assert_eq!(e["result"], "no requests; previous take removed");
    assert!(
        err.contains("t.py/test_x.take: no requests; previous take removed"),
        "{err}"
    );
    assert!(!take.exists());

    let (e, _) = record("0", "passed");
    assert_eq!(e["result"], "no requests; nothing written");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_skipped_test_keeps_its_take_and_is_not_checked_on_replay() {
    let upstream = echo_upstream(Duration::ZERO).await;
    let (_dir, takes, work) = work_dirs();
    let uri = upstream.uri();
    let script = r#"
ctl hello /_retake/hello
begin b t.py::test_x
[ "$CALL" -ge 1 ] && ask a t.py::test_x one
[ "$CALL" -ge 2 ] && ask a2 t.py::test_x two
end e t.py::test_x "$OUTCOME"
"#;
    let run_mode = |mode: &str, call: &str, outcome: &str| {
        let mut cmd = retake(mode, &takes, &work, script);
        if mode == "record" {
            cmd.arg("--record-anthropic-url").arg(&uri);
        }
        cmd.env("CALL", call).env("OUTCOME", outcome);
        let out = run(sh(&mut cmd));
        (out.status.success(), read(&work, "e").1, stderr(&out))
    };
    let take = takes.join("t.py/test_x.take");
    assert!(run_mode("record", "2", "passed").0);
    let recorded = std::fs::read(&take).unwrap();

    // Skipped before any request (skipif) or after one (skipped mid-test), with
    // --keep-failed or not: the previous take is kept byte for byte.
    for call in ["0", "1"] {
        let (ok, e, err) = run_mode("record", call, "skipped");
        assert!(ok, "{err}");
        assert_eq!(
            e["result"],
            "test skipped; recording discarded, previous take kept"
        );
        assert_eq!(e["failures"], json!([]));
        assert!(err.contains("t.py/test_x.take: test skipped"), "{err}");
        assert_eq!(std::fs::read(&take).unwrap(), recorded);
    }
    let mut cmd = retake("record", &takes, &work, script);
    cmd.arg("--record-anthropic-url")
        .arg(&uri)
        .arg("--keep-failed")
        .env("CALL", "1")
        .env("OUTCOME", "skipped");
    assert!(run(sh(&mut cmd)).status.success());
    assert_eq!(std::fs::read(&take).unwrap(), recorded);
    assert!(!takes.join("t.py/test_x.take.partial").exists());

    // Replay: a skipped test leaving exchanges unused passes; a passing one fails.
    drop(upstream);
    let (ok, e, err) = run_mode("replay", "1", "skipped");
    assert!(ok, "{err}");
    assert_eq!(e["result"], "test skipped");
    assert_eq!(e["failures"], json!([]));
    let (ok, e, _) = run_mode("replay", "1", "passed");
    assert!(!ok);
    assert!(e["failures"].to_string().contains("never requested"), "{e}");
}

/// ADR 0003 items 2–3: a recording with a failed write (here a blob that cannot be
/// stored, `_blobs` being a file) is refused like one with account errors: `_main.take`,
/// `_session.take` and the test's take each keep their previous version, their `.partial`
/// stays for debugging, the test fails through `test/end` and the run fails.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_write_keeps_every_previous_take_and_fails_the_test() {
    use base64::Engine;
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"id": "msg_1", "content": [{"type": "text", "text": "ok"}]})),
        )
        .mount(&upstream)
        .await;
    let (_dir, takes, work) = work_dirs();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend([7u8; 64]);
    let image = json!({"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": [
        {"type": "image", "source": {"type": "base64", "media_type": "image/png",
                                     "data": base64::engine::general_purpose::STANDARD.encode(&png)}}
    ]}]});
    std::fs::write(work.join("img.json"), image.to_string()).unwrap();
    let script = r#"
askimg() {
  if [ -n "$2" ]; then set -- "$1" -H "x-retake-test: $2"; else set -- "$1"; fi
  name=$1; shift
  curl -sS --noproxy '*' -o "$name.json" -w '%{http_code}' -X POST \
    "$ANTHROPIC_BASE_URL/v1/messages" -H 'x-api-key: sk-test' \
    -H 'anthropic-version: 2023-06-01' -H 'content-type: application/json' "$@" \
    --data-binary @img.json > "$name.status"
}
ask m0 "" main
[ -n "$IMG" ] && askimg m1 ""
ctl hello /_retake/hello
ask s0 "" setup
[ -n "$IMG" ] && askimg s1 ""
begin b t.py::test_w
ask a0 t.py::test_w one
[ -n "$IMG" ] && askimg a1 t.py::test_w
end e t.py::test_w passed
"#;
    let record = |img: bool| {
        let mut cmd = retake("record", &takes, &work, script);
        cmd.arg("--record-anthropic-url")
            .arg(upstream.uri())
            .args(["--yes", "--allow-unscanned", "image/png"])
            .env("IMG", if img { "1" } else { "" });
        run(sh(&mut cmd))
    };
    let out = record(false);
    assert!(out.status.success(), "{}", stderr(&out));
    let names = ["_main.take", "_session.take", "t.py/test_w.take"];
    let before: Vec<Vec<u8>> = names
        .iter()
        .map(|n| std::fs::read(takes.join(n)).unwrap())
        .collect();

    // Blobs cannot be written: every image request fails to append.
    std::fs::write(takes.join("_blobs"), b"not a directory").unwrap();
    let out = record(true);
    let err = stderr(&out);
    assert!(!out.status.success(), "{err}");
    for name in ["m1", "s1", "a1"] {
        assert_eq!(
            read(&work, name).0,
            "200",
            "{name}: the client still gets its response"
        );
    }
    let (_, e) = read(&work, "e");
    assert!(
        e["failures"]
            .to_string()
            .contains("recording refused: a write failed"),
        "the test fails: {e}"
    );
    assert!(err.contains("FAILED t.py/test_w.take"), "{err}");
    for (name, before) in names.iter().zip(&before) {
        assert_eq!(
            &std::fs::read(takes.join(name)).unwrap(),
            before,
            "{name} was replaced"
        );
        assert!(
            takes.join(format!("{name}.partial")).exists(),
            "{name}.partial is kept for debugging"
        );
    }
}

/// ADR 0003 item 4 (decision D4): a refused recording's `.partial` can never be
/// finalized. `_session.take` refused by a 401 must not become a take through
/// `retake finalize`, while a crashed one still can.
#[tokio::test(flavor = "multi_thread")]
async fn finalize_refuses_a_refused_session_partial() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "type": "error",
            "error": {"type": "authentication_error", "message": "invalid x-api-key"}
        })))
        .mount(&upstream)
        .await;
    let (_dir, takes, work) = work_dirs();
    let script = "ctl hello /_retake/hello\nask s \"\" setup\n";
    let mut cmd = retake("record", &takes, &work, script);
    cmd.arg("--record-anthropic-url").arg(upstream.uri());
    let out = run(sh(&mut cmd));
    let err = stderr(&out);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("_session.take refused"), "{err}");
    let partial = takes.join("_session.take.partial");
    assert!(partial.exists());

    let finalize = |takes: &Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_retake"))
            .args(["finalize", "--takes-dir"])
            .arg(takes)
            .output()
            .unwrap();
        (out.status.code(), stderr(&out))
    };
    let (code, err) = finalize(&takes);
    eprintln!("--- retake finalize ---\n{err}");
    assert!(
        !takes.join("_session.take").exists(),
        "a refused recording became a take"
    );
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("refused"), "{err}");
    assert!(partial.exists(), "kept for debugging until `retake clean`");

    let check = Command::new(env!("CARGO_BIN_EXE_retake"))
        .args(["check", "--takes-dir"])
        .arg(&takes)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&check.stdout);
    assert!(
        text.contains("refused recording (account error: #0 POST /v1/messages (401))"),
        "{text}"
    );
}

/// ADR 0004 item 5: replay warns about streamed exchanges that never finished (no
/// `stream_end`) in per-test takes and `_session.take`, as it does for `_main.take`.
#[test]
fn replay_warns_about_unfinished_streams_in_every_take() {
    let (_dir, takes, work) = work_dirs();
    let take = |test_id: &str, footer: &str| {
        format!(
            "{{\"type\":\"header\",\"format\":1,\"test_id\":\"{test_id}\",\
             \"recorded_at\":\"2026-12-01T00:00:00.000Z\"}}\n\
             {{\"type\":\"request\",\"exchange\":0,\"provider\":\"anthropic\",\
             \"method\":\"POST\",\"path\":\"/v1/messages\",\"headers\":[],\
             \"body\":{{\"model\":\"m\"}}}}\n\
             {{\"type\":\"response\",\"exchange\":0,\"status\":200,\
             \"headers\":[[\"content-type\",\"text/event-stream\"]],\"stream\":true}}\n\
             {{\"type\":\"event\",\"exchange\":0,\"offset_ms\":0,\"event\":\"ping\",\
             \"data\":{{\"type\":\"ping\"}}}}\n\
             {{\"type\":\"footer\",{footer}}}\n"
        )
    };
    std::fs::create_dir_all(takes.join("t.py")).unwrap();
    std::fs::write(
        takes.join("_session.take"),
        take("_session", "\"run_exit\":0"),
    )
    .unwrap();
    std::fs::write(
        takes.join("t.py/test_s.take"),
        take("t.py::test_s", "\"outcome\":\"passed\""),
    )
    .unwrap();
    let script = "ctl hello /_retake/hello\nbegin b t.py::test_s\nend e t.py::test_s passed\n";
    let out = run(sh(&mut retake("replay", &takes, &work, script)));
    let err = stderr(&out);
    assert!(out.status.success(), "{err}");
    for name in ["_session.take", "t.py/test_s.take"] {
        assert!(
            err.contains(&format!(
                "{name} holds 1 streamed exchange(s) that never finished; they are not replayed"
            )),
            "{name}: {err}"
        );
    }
}

/// ADR 0006 item 7: `expect_errors` in `test/begin` takes error type names of `error`
/// events in a stream as well as statuses; an expected type is kept, others still
/// refuse.
#[tokio::test(flavor = "multi_thread")]
async fn expect_errors_accepts_error_type_names() {
    let upstream = MockServer::start().await;
    let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n\n\
               event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
        .mount(&upstream)
        .await;
    let (_dir, takes, work) = work_dirs();
    let script = r#"
ctl hello /_retake/hello
ctl b /_retake/v1/test/begin "{\"id\":\"t.py::test_x\",\"options\":{\"expect_errors\":$EXPECT}}"
ask a t.py::test_x one
end e t.py::test_x passed
"#;
    for (expect, kept) in [(r#"[529, "overloaded_error"]"#, true), ("[529]", false)] {
        let mut cmd = retake("record", &takes, &work, script);
        cmd.arg("--record-anthropic-url")
            .arg(upstream.uri())
            .env("EXPECT", expect);
        let out = run(sh(&mut cmd));
        let (status, b) = read(&work, "b");
        assert_eq!(status, "200", "{expect}: {b}");
        let (_, e) = read(&work, "e");
        assert_eq!(out.status.success(), kept, "{expect}: {}", stderr(&out));
        if kept {
            assert_eq!(e["failures"], json!([]), "{expect}");
            assert_eq!(e["result"], "recorded 1 exchange(s)");
        } else {
            assert!(
                e["failures"]
                    .to_string()
                    .contains("overloaded_error in the stream"),
                "{expect}: {e}"
            );
        }
    }
}

/// ADR 0006 item 7: an error type name in `expect_errors` also keeps a non-streamed error
/// whose body has that `error.type`, whatever its status; the status still works too.
#[tokio::test(flavor = "multi_thread")]
async fn expect_errors_names_match_error_types_in_bodies() {
    let error = |status: u16, kind: &str| {
        ResponseTemplate::new(status)
            .insert_header("content-type", "application/json")
            .set_body_json(json!({"type": "error", "error": {"type": kind, "message": "x"}}))
    };
    let script = r#"
ctl hello /_retake/hello
ctl b /_retake/v1/test/begin "{\"id\":\"t.py::test_x\",\"options\":{\"expect_errors\":$EXPECT}}"
ask a t.py::test_x one
end e t.py::test_x passed
"#;
    for (status, kind, expect, kept) in [
        (529, "overloaded_error", r#"["overloaded_error"]"#, true),
        (529, "overloaded_error", "[529]", true),
        (529, "overloaded_error", r#"["api_error"]"#, false),
        (400, "billing_error", r#"["billing_error"]"#, true),
        (402, "billing_error", r#"["billing_error"]"#, true),
        (400, "billing_error", "[400]", true),
        (400, "billing_error", "[402]", false),
    ] {
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(error(status, kind))
            .mount(&upstream)
            .await;
        let (_dir, takes, work) = work_dirs();
        let mut cmd = retake("record", &takes, &work, script);
        cmd.arg("--record-anthropic-url")
            .arg(upstream.uri())
            .env("EXPECT", expect);
        let out = run(sh(&mut cmd));
        let what = format!("{status} {kind}, expecting {expect}");
        let (_, e) = read(&work, "e");
        assert_eq!(out.status.success(), kept, "{what}: {}", stderr(&out));
        if kept {
            assert_eq!(e["failures"], json!([]), "{what}");
            assert_eq!(e["result"], "recorded 1 exchange(s)", "{what}");
        } else {
            assert_ne!(e["failures"], json!([]), "{what}: {e}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_without_session_requests_keeps_the_session_take() {
    let upstream = echo_upstream(Duration::ZERO).await;
    let (_dir, takes, work) = work_dirs();
    let script = r#"
ctl hello /_retake/hello
[ -n "$SESSION" ] && ask s "" setup0123456789abcdef
if [ -n "$DEP" ]; then
  begin b1 t.py::test_dep
  ask d t.py::test_dep msg_setup0123456789abcdef
  end e1 t.py::test_dep passed
fi
begin b2 t.py::test_other
ask o t.py::test_other other
end e2 t.py::test_other passed
"#;
    let go = |mode: &str, session: bool, dep: bool| {
        let mut cmd = retake(mode, &takes, &work, script);
        if mode == "record" {
            cmd.arg("--record-anthropic-url")
                .arg(upstream.uri())
                .arg("--yes");
        }
        cmd.env("SESSION", if session { "1" } else { "" })
            .env("DEP", if dep { "1" } else { "" });
        let out = run(sh(&mut cmd));
        (out.status.success(), stderr(&out))
    };
    let session = takes.join("_session.take");
    let dep = takes.join("t.py/test_dep.take");
    let other = takes.join("t.py/test_other.take");

    let (ok, err) = go("record", true, true);
    assert!(ok, "{err}");
    let (session_before, dep_before) = (
        std::fs::read(&session).unwrap(),
        std::fs::read(&dep).unwrap(),
    );

    std::fs::remove_file(&other).unwrap();
    let (ok, err) = go("record", false, false);
    assert!(ok, "{err}");
    assert!(
        err.contains("1 test take(s) use IDs from _session.take"),
        "{err}"
    );
    assert!(
        err.contains(
            "_session.take kept: no requests outside tests, so its 1 dependent(s) still match it"
        ),
        "{err}"
    );
    assert!(err.contains("no requests outside tests; previous"), "{err}");
    assert_eq!(std::fs::read(&session).unwrap(), session_before);
    assert_eq!(std::fs::read(&dep).unwrap(), dep_before);
    assert!(other.exists(), "test_other was finalized");
    assert!(!takes.join("_session.take.partial").exists());

    let (ok, err) = go("replay", true, true);
    assert!(ok, "the full suite still replays: {err}");

    let (ok, err) = go("record", true, false);
    assert!(!ok, "{err}");
    assert!(err.contains("end-of-run finalization refused"), "{err}");
    assert!(
        err.contains("t.py::test_dep (t.py/test_dep.take): not run"),
        "{err}"
    );
    assert_eq!(std::fs::read(&session).unwrap(), session_before);

    std::fs::remove_file(&dep).unwrap();
    let (ok, err) = go("record", false, false);
    assert!(ok, "{err}");
    assert!(!err.contains("use IDs from _session.take"), "{err}");
    assert!(err.contains("no requests outside tests; previous"), "{err}");
    assert_eq!(std::fs::read(&session).unwrap(), session_before);
}
