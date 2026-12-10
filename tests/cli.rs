#![cfg(unix)]

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const API_KEY: &str = "sk-ant-api03-SECRET-should-never-be-recorded";

fn retake() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in [
        "RETAKE_ASSUME_YES",
        "RETAKE_TAKES_DIR",
        "RETAKE_RECORD_ANTHROPIC_URL",
        "ANTHROPIC_BASE_URL",
        "RETAKE_FAIL_ON_STALE",
    ] {
        cmd.env_remove(var);
    }
    // No TTY: these are headless runs (ADR 0002 item 6).
    cmd.stdin(Stdio::null());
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

fn messages_body(turn: &str) -> String {
    json!({
        "model": "claude-test",
        "max_tokens": 1024,
        "messages": [{"role": "user", "content": turn}],
    })
    .to_string()
}

fn curl_post_script(body: &str, out: &Path) -> String {
    format!(
        "curl -sS --noproxy '*' -o '{out}' -w '%{{http_code}}' -X POST \"$ANTHROPIC_BASE_URL/v1/messages\" \
         -H 'x-api-key: {API_KEY}' -H 'authorization: Bearer tok-SECRET' -H 'cookie: session=SECRET' \
         -H 'anthropic-version: 2023-06-01' -H 'content-type: application/json' \
         --data-binary '{body}' > '{out}.status'\n",
        out = out.display(),
    )
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn read_status(path: &Path) -> String {
    let mut p = path.as_os_str().to_owned();
    p.push(".status");
    std::fs::read_to_string(PathBuf::from(p)).unwrap()
}

fn reply(n: u32) -> Value {
    json!({
        "id": format!("msg_{n}"),
        "type": "message",
        "role": "assistant",
        "content": [{"type": "text", "text": format!("answer {n}")}],
        "usage": {"input_tokens": 12345678901234567890u128, "output_tokens": 1},
    })
}

async fn mock_upstream() -> MockServer {
    let server = MockServer::start().await;
    for n in [1, 2] {
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(header("x-api-key", API_KEY))
            .and(wiremock::matchers::body_json(
                serde_json::from_str::<Value>(&messages_body(&format!("turn {n}"))).unwrap(),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .insert_header("request-id", format!("req_{n}"))
                    .insert_header("set-cookie", "upstream=SECRET")
                    .insert_header("x-internal-trace", "abc")
                    .set_body_string(reply(n).to_string()),
            )
            .expect(1)
            .mount(&server)
            .await;
    }
    server
}

#[tokio::test(flavor = "multi_thread")]
async fn record_then_replay_with_upstream_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let take = takes.join("_main.take");

    let upstream = mock_upstream().await;
    let (r1, r2) = (dir.path().join("rec1.json"), dir.path().join("rec2.json"));
    let script = curl_post_script(&messages_body("turn 1"), &r1)
        + &curl_post_script(&messages_body("turn 2"), &r2);
    let out = run(retake().args(["record", "--takes-dir"]).arg(&takes).args([
        "--record-anthropic-url",
        &upstream.uri(),
        "--",
        "sh",
        "-c",
        &script,
    ]));
    assert_eq!(out.status.code(), Some(0));
    assert!(
        stderr(&out).contains("recorded 2 exchange(s)"),
        "{}",
        stderr(&out)
    );
    assert!(stderr(&out).contains(&format!(
        "Recording Anthropic traffic via {}",
        upstream.uri()
    )));
    assert_eq!(read_json(&r1), reply(1));
    assert_eq!(read_json(&r2), reply(2));
    upstream.verify().await;
    drop(upstream);

    let text = std::fs::read_to_string(&take).unwrap();
    for secret in [
        "SECRET",
        "x-api-key",
        "authorization",
        "cookie",
        "x-internal-trace",
    ] {
        assert!(
            !text.contains(secret),
            "{secret} leaked into the take:\n{text}"
        );
    }
    assert!(text.contains("request-id") && text.contains("anthropic-version"));
    assert!(
        text.contains("12345678901234567890"),
        "number precision kept"
    );
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 6);
    assert_eq!(lines[0]["type"], "header");
    assert_eq!(lines[0]["test_id"], "_main");
    assert!(lines[0].get("run_exit").is_none());
    assert_eq!(lines[5], json!({"type": "footer", "run_exit": 0}));
    assert!(!takes.join("_main.take.partial").exists());

    let tripwire = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&tripwire)
        .await;
    let (p1, p2) = (dir.path().join("rep1.json"), dir.path().join("rep2.json"));
    let script = curl_post_script(&messages_body("turn 2"), &p2)
        + &curl_post_script(&messages_body("turn 1"), &p1);
    let out = run(retake()
        .args(["replay", "--takes-dir"])
        .arg(&takes)
        .env("ANTHROPIC_BASE_URL", tripwire.uri())
        .env("RETAKE_RECORD_ANTHROPIC_URL", tripwire.uri())
        .args(["--", "sh", "-c", &script]));
    assert_eq!(out.status.code(), Some(0));
    assert!(
        stderr(&out).contains("replayed 2 exchange(s)"),
        "{}",
        stderr(&out)
    );
    assert_eq!(read_json(&p1), reply(1));
    assert_eq!(read_json(&p2), reply(2));
    assert!(tripwire.received_requests().await.unwrap().is_empty());
}

async fn record_one(takes: &Path, work: &Path) {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .set_body_string(reply(1).to_string()),
        )
        .mount(&upstream)
        .await;
    let script = curl_post_script(&messages_body("turn 1"), &work.join("seed.json"));
    let out = run(retake()
        .args(["record", "--yes", "--takes-dir"])
        .arg(takes)
        .env("RETAKE_RECORD_ANTHROPIC_URL", upstream.uri())
        .args(["--", "sh", "-c", &script]));
    assert_eq!(out.status.code(), Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_without_match_returns_provider_style_400() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    record_one(&takes, dir.path()).await;

    let out_file = dir.path().join("miss.json");
    let script = curl_post_script(&messages_body("turn 1, but different"), &out_file);
    let out = run(retake()
        .args(["replay", "--takes-dir"])
        .arg(&takes)
        .args(["--", "sh", "-c", &script]));
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(read_status(&out_file), "400");
    let body = read_json(&out_file);
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "retake_no_match");
    let err = stderr(&out);
    assert!(err.contains("retake_no_match"), "{err}");
    assert!(
        err.contains(r#"messages[0].content: recorded "turn 1", request "turn 1, but different""#),
        "{err}"
    );
    assert!(err.contains("1 unmatched"), "{err}");
    assert!(err.contains("never requested: #0"), "unused warning: {err}");
    assert!(
        err.contains(
            "replay failed: 1 request(s) had no recorded response (1 unmatched, 0 exhausted, 0 withheld)"
        ),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_exhausted_fails_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    record_one(&takes, dir.path()).await;

    let (a, b) = (dir.path().join("a.json"), dir.path().join("b.json"));
    let script = curl_post_script(&messages_body("turn 1"), &a)
        + &curl_post_script(&messages_body("turn 1"), &b);
    let out = run(retake()
        .args(["replay", "--takes-dir"])
        .arg(&takes)
        .args(["--", "sh", "-c", &script]));
    assert_eq!(out.status.code(), Some(1), "ADR 0007 item 7");
    assert_eq!(read_status(&a), "200");
    assert_eq!(read_status(&b), "400");
    assert_eq!(read_json(&b)["error"]["type"], "retake_exhausted");
    let err = stderr(&out);
    assert!(err.contains("1 exhausted"), "{err}");
    assert!(
        err.contains("(0 unmatched, 1 exhausted, 0 withheld)"),
        "{err}"
    );

    let out = run(retake().args(["replay", "--takes-dir"]).arg(&takes).args([
        "--",
        "sh",
        "-c",
        &(script + "exit 9"),
    ]));
    assert_eq!(out.status.code(), Some(9));
}

#[tokio::test(flavor = "multi_thread")]
async fn inherited_anthropic_base_url_is_the_record_destination() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/json")
                .set_body_string(reply(1).to_string()),
        )
        .expect(1)
        .mount(&gateway)
        .await;

    let out_file = dir.path().join("out.json");
    let script = curl_post_script(&messages_body("turn 1"), &out_file);
    let out = run(retake()
        .args(["record", "--takes-dir"])
        .arg(dir.path().join("takes"))
        .env("ANTHROPIC_BASE_URL", gateway.uri())
        .args(["--", "sh", "-c", &script]));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(read_json(&out_file), reply(1));
    let err = stderr(&out);
    assert!(
        err.contains(&format!(
            "Recording Anthropic traffic via {}",
            gateway.uri()
        )),
        "{err}"
    );
    assert!(
        err.contains("recorded 1 exchange(s)"),
        "went through the proxy: {err}"
    );
    gateway.verify().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_refuses_take_without_footer() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    record_one(&takes, dir.path()).await;
    let take = takes.join("_main.take");
    let text = std::fs::read_to_string(&take).unwrap();
    let without_footer: Vec<&str> = text.lines().take(text.lines().count() - 1).collect();
    std::fs::write(&take, without_footer.join("\n") + "\n").unwrap();

    let marker = dir.path().join("ran");
    let script = format!("touch '{}'", marker.display());
    let out = run(retake()
        .args(["replay", "--takes-dir"])
        .arg(&takes)
        .args(["--", "sh", "-c", &script]));
    assert_eq!(
        out.status.code(),
        Some(2),
        "setup failure (ADR 0001 item 4)"
    );
    assert!(!marker.exists(), "the command must not run");
    let err = stderr(&out);
    assert!(
        err.contains(&format!(
            "retake: {} is incomplete (no footer record); re-record it or repair the file",
            take.display()
        )),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exit_codes_propagate_and_failed_runs_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");

    let out = run(retake()
        .args(["record", "--takes-dir"])
        .arg(&takes)
        .args(["--", "sh", "-c", "exit 7"]));
    assert_eq!(out.status.code(), Some(7));
    let take = std::fs::read_to_string(takes.join("_main.take")).unwrap();
    let footer: Value = serde_json::from_str(take.lines().last().unwrap()).unwrap();
    assert_eq!(
        footer,
        json!({"type": "footer", "run_exit": 7}),
        "kept with the exit code (ADR 0002 item 6)"
    );

    let out = run(retake()
        .args(["replay", "--takes-dir"])
        .arg(&takes)
        .args(["--", "sh", "-c", "exit 5"]));
    assert_eq!(out.status.code(), Some(5));
    assert!(
        stderr(&out).contains("exited with 7"),
        "warns about failed recording"
    );

    let out = run(retake()
        .args(["replay", "--takes-dir"])
        .arg(&takes)
        .args(["--", "retake-no-such-command"]));
    assert_eq!(out.status.code(), Some(127));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_cannot_start_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let files = |dir: &Path| -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(dir)
            .map(|e| {
                e.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        out.sort();
        out
    };

    let out = run(retake()
        .args(["record", "--takes-dir"])
        .arg(&takes)
        .args(["--", "retake-no-such-command"]));
    assert_eq!(out.status.code(), Some(127));
    assert!(stderr(&out).contains("cannot run retake-no-such-command"));
    assert!(
        stderr(&out).contains("nothing recorded"),
        "{}",
        stderr(&out)
    );
    assert!(!stderr(&out).contains("recorded 0 exchange(s)"));
    assert_eq!(files(&takes), Vec::<String>::new(), "no take, no .partial");

    record_one(&takes, dir.path()).await;
    let before = std::fs::read(takes.join("_main.take")).unwrap();
    let not_executable = dir.path().join("not-executable.sh");
    std::fs::write(&not_executable, "#!/bin/sh\n").unwrap();
    for (command, code) in [
        (Path::new("retake-no-such-command"), 127),
        (not_executable.as_path(), 126),
    ] {
        let out = run(retake()
            .args(["record", "--yes", "--takes-dir"])
            .arg(&takes)
            .arg("--")
            .arg(command));
        assert_eq!(out.status.code(), Some(code), "{}", stderr(&out));
        assert!(
            stderr(&out).contains("was left unchanged"),
            "{}",
            stderr(&out)
        );
        assert_eq!(std::fs::read(takes.join("_main.take")).unwrap(), before);
        assert_eq!(files(&takes), ["_main.take"]);

        let out = run(retake()
            .args(["replay", "--takes-dir"])
            .arg(&takes)
            .arg("--")
            .arg(command));
        assert_eq!(out.status.code(), Some(code), "{}", stderr(&out));
        assert!(
            stderr(&out).contains("nothing replayed"),
            "{}",
            stderr(&out)
        );
        assert!(
            !stderr(&out).contains("never requested"),
            "{}",
            stderr(&out)
        );
    }
}

#[test]
fn replay_warns_about_a_take_whose_run_did_not_finish() {
    // A shared take completed by `retake finalize` after a crash (ADR 0002 item 6).
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    std::fs::create_dir_all(&takes).unwrap();
    std::fs::write(
        takes.join("_main.take"),
        "{\"type\":\"header\",\"format\":1,\"test_id\":\"_main\",\
         \"recorded_at\":\"2026-12-01T00:00:00.000Z\"}\n\
         {\"type\":\"footer\",\"run_exit\":null}\n",
    )
    .unwrap();
    let out = run(retake()
        .args(["replay", "--takes-dir"])
        .arg(&takes)
        .args(["--", "true"]));
    assert_eq!(out.status.code(), Some(0), "a warning, not a failure");
    let err = stderr(&out);
    assert!(err.contains("warning:"), "{err}");
    assert!(err.contains("the recording run did not finish"), "{err}");
}

#[test]
fn replay_warns_about_takes_from_an_older_retake_and_can_fail_on_them() {
    // ADR 0010 items 4-5: recorded by an older minor version before 1.0.
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    std::fs::create_dir_all(&takes).unwrap();
    std::fs::write(
        takes.join("_main.take"),
        "{\"type\":\"header\",\"format\":1,\"test_id\":\"_main\",\
         \"recorded_at\":\"2026-12-01T00:00:00.000Z\",\"retake_version\":\"0.0.9\"}\n\
         {\"type\":\"footer\",\"run_exit\":0}\n",
    )
    .unwrap();
    let replay = || {
        let mut cmd = retake();
        cmd.args(["replay", "--takes-dir"]).arg(&takes);
        cmd
    };
    let out = run(replay().args(["--", "true"]));
    assert_eq!(out.status.code(), Some(0), "a warning by default");
    let err = stderr(&out);
    let expected = format!(
        "is stale (recorded by Retake 0.0.9; this is Retake {})",
        env!("CARGO_PKG_VERSION")
    );
    assert!(err.contains(&expected), "{err}");

    let out = run(replay().args(["--fail-on-stale", "--", "true"]));
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("1 stale take(s) (--fail-on-stale)"));
    let out = run(replay()
        .env("RETAKE_FAIL_ON_STALE", "1")
        .args(["--", "true"]));
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn replay_escapes_strings_from_takes_in_warnings_and_errors() {
    // ADR 0015 item 7.
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    std::fs::create_dir_all(&takes).unwrap();
    let osc = "\u{1b}]0;X\u{7}\u{202e}";
    let head = json!({"type": "header", "format": 1, "test_id": "_main",
        "recorded_at": "2026-12-01T00:00:00.000Z", "retake_version": format!("0.0.9+{osc}")});
    let take = takes.join("_main.take");
    std::fs::write(
        &take,
        format!("{head}\n{{\"type\":\"footer\",\"run_exit\":0}}\n"),
    )
    .unwrap();
    let replay = || {
        let mut cmd = retake();
        cmd.args(["replay", "--takes-dir"])
            .arg(&takes)
            .args(["--", "true"]);
        cmd
    };
    let err = stderr(&run(&mut replay()));
    assert_eq!(retake::escape::text(&err), err, "{err:?}");
    assert!(
        err.contains("recorded by Retake 0.0.9+\\x1b]0;X\\x07\\u{202e};"),
        "{err}"
    );

    let footer = json!({"type": "footer", "outcome": osc});
    std::fs::write(&take, format!("{head}\n{footer}\n")).unwrap();
    let out = run(&mut replay());
    assert_eq!(out.status.code(), Some(2));
    let err = stderr(&out);
    assert_eq!(retake::escape::text(&err), err, "{err:?}");
    assert!(
        err.contains("unknown variant `\\x1b]0;X\\x07\\u{202e}`"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn an_unopenable_take_is_named_once() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    std::fs::create_dir_all(&takes).unwrap();
    let take = takes.join("_main.take");
    let shown = take.display().to_string();
    let replay = || {
        let out = run(retake()
            .args(["replay", "--takes-dir"])
            .arg(&takes)
            .args(["--", "true"]));
        assert_eq!(out.status.code(), Some(2));
        stderr(&out)
    };
    std::os::unix::fs::symlink("/dev/zero", &take).unwrap();
    let err = replay();
    assert!(
        err.contains("it is a symbolic link; Retake does not follow links"),
        "{err}"
    );
    assert_eq!(err.matches(&shown).count(), 1, "{err}");

    std::fs::remove_file(&take).unwrap();
    std::fs::create_dir(&take).unwrap();
    let err = replay();
    assert!(err.contains("it is not a regular file"), "{err}");
    assert_eq!(err.matches(&shown).count(), 1, "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_reports_a_different_api_version_as_stale() {
    // ADR 0007 item 14, ADR 0010 item 4.
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    record_one(&takes, dir.path()).await;
    let script = curl_post_script(&messages_body("turn 1"), &dir.path().join("r.json")).replace(
        "anthropic-version: 2023-06-01",
        "anthropic-version: 2026-10-21",
    );
    let out = run(retake()
        .args(["replay", "--takes-dir"])
        .arg(&takes)
        .args(["--", "sh", "-c", &script]));
    assert_eq!(out.status.code(), Some(0));
    let err = stderr(&out);
    assert!(
        err.contains(
            "_main.take is stale (anthropic-version: recorded 2023-06-01, sent 2026-10-21)"
        ),
        "{err}"
    );
    let out = run(retake()
        .args(["replay", "--fail-on-stale", "--takes-dir"])
        .arg(&takes)
        .args(["--", "sh", "-c", &script]));
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn headless_run_refuses_to_replace_main_take_without_yes() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    std::fs::create_dir_all(&takes).unwrap();
    let take = takes.join("_main.take");
    std::fs::write(&take, "old take\n").unwrap();
    let marker = dir.path().join("ran");
    let script = format!("touch '{}'", marker.display());

    let out = run(retake()
        .args(["record", "--takes-dir"])
        .arg(&takes)
        .args(["--", "sh", "-c", &script]));
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("--yes"), "{}", stderr(&out));
    assert_eq!(std::fs::read_to_string(&take).unwrap(), "old take\n");
    assert!(!marker.exists(), "the command must not run");

    for opt_in in [&["--yes"][..], &[]] {
        std::fs::write(&take, "old take\n").unwrap();
        let mut cmd = retake();
        cmd.args(["record", "--takes-dir"]).arg(&takes).args(opt_in);
        if opt_in.is_empty() {
            cmd.env("RETAKE_ASSUME_YES", "1");
        }
        let out = run(cmd.args(["--", "sh", "-c", &script]));
        assert_eq!(out.status.code(), Some(0));
        assert!(marker.exists());
        assert_ne!(std::fs::read_to_string(&take).unwrap(), "old take\n");
        std::fs::remove_file(&marker).unwrap();
    }
}

#[test]
fn assume_yes_env_accepts_only_the_documented_yes_values() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    std::fs::create_dir_all(&takes).unwrap();
    let take = takes.join("_main.take");
    let record = |value: &str| {
        std::fs::write(&take, "old take\n").unwrap();
        let out = run(retake()
            .env("RETAKE_ASSUME_YES", value)
            .args(["record", "--takes-dir"])
            .arg(&takes)
            .args(["--", "true"]));
        (
            out.status.code(),
            std::fs::read_to_string(&take).unwrap() != "old take\n",
        )
    };
    for yes in ["1", "true", "yes", "on", "TRUE"] {
        assert_eq!(record(yes), (Some(0), true), "{yes:?}");
    }
    for no in ["0", "false", "no", "off", "OFF", ""] {
        assert_eq!(record(no), (Some(2), false), "{no:?}");
    }
}

#[test]
fn sigterm_is_forwarded_to_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let script = format!(
        "trap 'exit 42' TERM; touch '{}'; while :; do sleep 0.05; done",
        ready.display()
    );
    let mut child = retake()
        .args(["record", "--takes-dir"])
        .arg(dir.path().join("takes"))
        .args(["--", "sh", "-c", &script])
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "command never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(child.wait().unwrap().code(), Some(42));
}

#[test]
fn sigint_is_forwarded_when_not_in_terminal_foreground() {
    use std::os::unix::process::CommandExt;

    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let script = format!(
        "trap 'exit 43' INT; touch '{}'; while :; do sleep 0.05; done",
        ready.display()
    );
    // A new process group is never the terminal's foreground group, so this is the
    // non-interactive case even when the tests themselves run in a terminal.
    let mut child = retake()
        .args(["record", "--takes-dir"])
        .arg(dir.path().join("takes"))
        .args(["--", "sh", "-c", &script])
        .process_group(0)
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "command never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(child.wait().unwrap().code(), Some(43));
}

#[test]
fn clean_lists_and_removes_leftover_partials() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    std::fs::create_dir_all(takes.join("t.py")).unwrap();
    std::fs::write(takes.join("_session.take.partial"), "x").unwrap();
    std::fs::write(takes.join("t.py/test_x.take.partial"), "x").unwrap();
    std::fs::write(takes.join("t.py/test_x.take"), "kept").unwrap();

    let out = run(retake()
        .args(["clean", "--dry-run", "--takes-dir"])
        .arg(&takes));
    assert!(out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("would remove 2 leftover .partial file(s)"),
        "{err}"
    );
    assert!(err.contains("t.py/test_x.take.partial"), "{err}");
    assert!(takes.join("t.py/test_x.take.partial").exists());

    let out = run(retake().args(["clean", "--takes-dir"]).arg(&takes));
    assert!(out.status.success());
    let err = stderr(&out);
    assert!(err.contains("removed"), "{err}");
    assert!(err.contains("_session.take.partial"), "{err}");
    assert!(!takes.join("_session.take.partial").exists());
    assert!(!takes.join("t.py/test_x.take.partial").exists());
    assert_eq!(
        std::fs::read_to_string(takes.join("t.py/test_x.take")).unwrap(),
        "kept"
    );
}

#[test]
fn init_adds_partials_to_gitignore_once() {
    let dir = tempfile::tempdir().unwrap();
    for _ in 0..2 {
        let out = run(retake().arg("init").current_dir(dir.path()));
        assert!(out.status.success());
    }
    let text = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
    assert_eq!(text.matches("*.take.partial").count(), 1, "{text}");
    assert_eq!(text.matches("\n_resource.take\n").count(), 1, "{text}");
    let text = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert_eq!(
        text.matches("tests/takes/_blobs/** binary").count(),
        1,
        "{text}"
    );

    let out = run(retake()
        .args(["init", "--takes-dir", "spec/takes"])
        .current_dir(dir.path()));
    assert!(out.status.success());
    let text = std::fs::read_to_string(dir.path().join(".gitattributes")).unwrap();
    assert!(text.contains("tests/takes/_blobs/** binary\n"), "{text}");
    assert!(text.contains("spec/takes/_blobs/** binary\n"), "{text}");
    let text = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
    assert_eq!(text.matches("*.take.partial").count(), 1, "{text}");
}
