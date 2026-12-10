use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn retake(cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
    for var in ["RETAKE_TAKES_DIR", "RETAKE_CONFIG", "RETAKE_FAIL_ON_STALE"] {
        cmd.env_remove(var);
    }
    cmd.current_dir(cwd).stdin(Stdio::null());
    cmd
}

fn run(cmd: &mut Command) -> Output {
    let out = cmd.output().expect("run retake");
    eprintln!("--- stderr ---\n{}", String::from_utf8_lossy(&out.stderr));
    out
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn json_output(out: &Output, validator: &jsonschema::Validator) -> Value {
    let value: Value = serde_json::from_slice(&out.stdout).expect("JSON on stdout");
    let found = retake::schema::violations(validator, &value);
    assert!(found.is_empty(), "{found:?}\n{value:#}");
    value
}

const HEADER: &str = r#"{"type":"header","format":1,"test_id":"TEST","recorded_at":"2026-12-01T00:00:00.000Z","retake_version":"VERSION"}"#;

fn header(test_id: &str, version: &str) -> String {
    HEADER.replace("TEST", test_id).replace("VERSION", version)
}

fn exchange(n: usize, turn: &str, answer: &str) -> String {
    let request = json!({"type": "request", "exchange": n, "provider": "anthropic",
        "method": "POST", "path": "/v1/messages",
        "headers": [["content-type", "application/json"]],
        "body": {"model": "claude-test", "max_tokens": 10,
                 "messages": [{"role": "user", "content": turn}]}});
    let response = json!({"type": "response", "exchange": n, "status": 200,
        "headers": [["content-type", "application/json"]],
        "body": {"model": "claude-test-20261201", "content": [{"type": "text", "text": answer}]}});
    format!("{request}\n{response}\n")
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn takes_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(takes_under(&path));
        } else if path.extension().is_some_and(|e| e == "take") {
            out.push(path);
        }
    }
    out
}

struct ExampleTakes {
    example: PathBuf,
    takes_dir: &'static str,
}

fn counted_takes(dir: &Path) -> usize {
    takes_under(dir)
        .iter()
        .filter(|p| !p.ends_with("_resource.take"))
        .count()
}

fn example_takes_dirs() -> Vec<ExampleTakes> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root().join("examples")).unwrap() {
        let example = entry.unwrap().path();
        if !example.is_dir() {
            continue;
        }
        let takes_dir = if example.join("takes").is_dir() {
            "takes"
        } else {
            "."
        };
        if !takes_under(&example.join(takes_dir)).is_empty() {
            out.push(ExampleTakes { example, takes_dir });
        }
    }
    out.sort_by(|a, b| a.example.cmp(&b.example));
    out
}

#[test]
fn check_passes_on_the_committed_examples() {
    let dirs = example_takes_dirs();
    let names: Vec<_> = dirs
        .iter()
        .map(|d| d.example.file_name().unwrap())
        .collect();
    for expected in ["pytest_refund", "refund", "refund_stream"] {
        assert!(names.iter().any(|n| *n == expected), "{names:?}");
    }
    for ExampleTakes {
        example,
        takes_dir: takes,
    } in &dirs
    {
        let count = counted_takes(&example.join(takes));
        let out = run(retake(example).args(["check", "--takes-dir", takes]));
        assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
        let text = stdout(&out);
        assert!(
            text.contains(&format!("{count} take(s) in {takes} checked in")),
            "{text}"
        );
        assert!(text.contains("0 error(s), 0 warning(s)"), "{text}");

        let out = run(retake(example).args(["check", "--json", "--takes-dir", takes]));
        assert_eq!(out.status.code(), Some(0));
        let report = json_output(&out, retake::schema::check_v1());
        assert_eq!(report["version"], 1);
        assert_eq!(report["takes"], count);
        assert_eq!(report["ok"], true);
        assert_eq!(report["findings"], json!([]));
    }
}

#[test]
fn check_reports_broken_takes() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let good = format!(
        "{}\n{}",
        header("_main", current()),
        exchange(0, "hi", "yo")
    );
    let broken = good.replace("\"status\":200", "\"status\":\"200\"")
        + "{\"type\":\"lease\",\"exchange\":0}\n";
    write(&takes, "a/broken.take", &broken);
    write(&takes, "a/broken.take.partial", "");
    let key = format!("sk-ant-api03-{}", "A".repeat(90));
    let leak = format!("{good}{{\"type\":\"footer\",\"run_exit\":0}}\n")
        .replace("\"yo\"", &format!("\"{key}\""));
    write(&takes, "b/leak.take", &leak);
    write(
        &takes,
        "c/newer.take",
        "{\"type\":\"header\",\"format\":2,\"retake_version\":\"9.0.0\"}\n",
    );
    write(&takes, "d/incomplete.take", &good);
    let out = run(retake(dir.path())
        .args(["check", "--takes-dir"])
        .arg(&takes));
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    for expected in [
        "/a/broken.take:3: error: schema: /status: \"200\" is not of type \"integer\"",
        "/a/broken.take:4: error: format: unknown record type \"lease\"",
        "/a/broken.take.partial: warning: partial:",
        "/b/leak.take:3: error: secret: the current redaction patterns match (anthropic-api-key)",
        "/c/newer.take:1: error: format: recorded with format 2 by Retake 9.0.0",
        "/d/incomplete.take: error: incomplete: no footer record",
        "4 take(s) and 1 .partial file(s) in",
        "5 error(s), 1 warning(s)",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
    assert!(!text.contains(&key), "the secret is never printed");

    let out = run(retake(dir.path())
        .args(["check", "--json", "--takes-dir"])
        .arg(&takes));
    assert_eq!(out.status.code(), Some(1));
    let report = json_output(&out, retake::schema::check_v1());
    assert_eq!(report["errors"], 5);
    assert_eq!(report["ok"], false);
    let kinds: Vec<&str> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "schema",
            "format",
            "secret",
            "format",
            "incomplete",
            "partial"
        ]
    );
}

#[test]
fn check_warns_about_stale_failed_and_unfinished_takes() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let body = exchange(0, "hi", "yo");
    write(
        &takes,
        "_main.take",
        &format!(
            "{}\n{body}{{\"type\":\"footer\",\"run_exit\":3}}\n",
            header("_main", current())
        ),
    );
    write(
        &takes,
        "t/failed.take",
        &format!(
            "{}\n{body}{{\"type\":\"footer\",\"outcome\":\"failed\"}}\n",
            header("t::failed", current())
        ),
    );
    write(
        &takes,
        "t/old.take",
        &format!(
            "{}\n{body}{{\"type\":\"footer\",\"outcome\":\"passed\"}}\n",
            header("t::old", "0.0.1")
        ),
    );
    write(
        &takes,
        "t/x.take.partial.refusing",
        "a rewrite stopped here\n",
    );
    let check = |extra: &[&str]| {
        run(retake(dir.path())
            .arg("check")
            .args(extra)
            .arg("--takes-dir")
            .arg(&takes))
    };
    let out = check(&[]);
    assert_eq!(out.status.code(), Some(0), "warnings only");
    let text = stdout(&out);
    for expected in [
        "/_main.take: warning: run: recorded from a run that exited with 3",
        "/t/failed.take: warning: failed_test: recorded from a failed test",
        &format!(
            "/t/old.take: warning: stale: recorded by Retake 0.0.1; this is Retake {}",
            current()
        ),
        "/t/x.take.partial.refusing: warning: partial: leftover temporary copy of a .partial",
        "0 error(s), 4 warning(s)",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
    let out = check(&["--fail-on-stale"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("1 stale take(s) fail (--fail-on-stale)"));
    let out = run(retake(dir.path())
        .args(["check", "--json", "--takes-dir"])
        .arg(&takes)
        .env("RETAKE_FAIL_ON_STALE", "1"));
    assert_eq!(out.status.code(), Some(1));
    let report = json_output(&out, retake::schema::check_v1());
    assert_eq!(
        (report["stale"].clone(), report["ok"].clone()),
        (json!(1), json!(false))
    );
}

#[test]
fn check_applies_the_guard_of_the_current_retake_toml() {
    // ADR 0008 item 16: a rule that makes two different recordings indistinguishable.
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let text = format!(
        "{}\n{}{}{{\"type\":\"footer\",\"run_exit\":0}}\n",
        header("_main", current()),
        exchange(0, "day 1", "one"),
        exchange(1, "day 2", "two")
    );
    write(&takes, "_main.take", &text);
    let out = run(retake(dir.path()).args(["check", "--takes-dir", "takes"]));
    assert_eq!(out.status.code(), Some(0), "fine without rules");
    write(
        dir.path(),
        "retake.toml",
        "[[match.rules]]\nname = \"digits\"\nselect = \"all\"\npattern = '[0-9]'\nreplace = \"N\"\n",
    );
    let out = run(retake(dir.path()).args(["check", "--takes-dir", "takes"]));
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    assert!(text.contains("takes/_main.take: error: guard:"), "{text}");
    assert!(text.contains("digits"), "{text}");
}

#[test]
fn check_refuses_shared_takes_recorded_as_something_else() {
    // ADR 0007 item 9: replay matches these files as shared takes, whatever the header.
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let take = |test_id: &str| {
        format!(
            "{}\n{}{{\"type\":\"footer\",\"run_exit\":0}}\n",
            header(test_id, current()),
            exchange(0, "hi", "one"),
        )
    };
    write(&takes, "_main.take", &take("t.py::test_a"));
    write(&takes, "_session.take", &take("_main"));
    write(&takes, "t.py/test_b.take", &take("_session"));
    let out = run(retake(dir.path()).args(["check", "--takes-dir", "takes"]));
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    for line in [
        "takes/_main.take: error: structure: its header says it was recorded as a test's take",
        "takes/_session.take: error: structure: its header says it was recorded as _main.take",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
    assert!(!text.contains("test_b.take"), "{text}");
}

#[test]
fn check_needs_a_takes_directory() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(retake(dir.path()).args(["check", "--takes-dir", "missing"]));
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn ls_lists_the_committed_examples() {
    let out = run(retake(&root()).args(["ls", "--takes-dir", "examples"]));
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    let mut lines = text.lines();
    let head: Vec<&str> = lines.next().unwrap().split_whitespace().collect();
    assert_eq!(head, ["TEST", "AGE", "RETAKE", "MODELS", "RESULT", "STALE"]);
    assert!(
        text.lines()
            .any(|l| l.starts_with("refund/_main.take ") && l.contains(" exit 0")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l.starts_with("test_refund.py::test_refund_half ") && l.contains(" passed")),
        "{text}"
    );

    let out = run(retake(&root()).args(["ls", "--json", "--takes-dir", "examples"]));
    assert_eq!(out.status.code(), Some(0));
    let listing = json_output(&out, retake::schema::ls_v1());
    let takes = listing["takes"].as_array().unwrap();
    let on_disk = counted_takes(&root().join("examples"));
    assert_eq!(takes.len(), on_disk);
    let streamed = takes
        .iter()
        .find(|t| t["path"] == "refund_stream/_main.take")
        .unwrap();
    assert_eq!(streamed["run_exit"], 0);
    assert!(
        streamed["retake_version"].is_null() || streamed["retake_version"].is_string(),
        "{streamed}"
    );
    assert_eq!(streamed["stale"], Value::Null);
    assert!(!streamed["models"].as_array().unwrap().is_empty());
}

#[test]
fn ls_shows_outcomes_staleness_and_unreadable_takes() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let body = exchange(0, "hi", "yo");
    write(
        &takes,
        "_session.take",
        &format!(
            "{}\n{body}{{\"type\":\"footer\",\"run_exit\":null}}\n",
            header("_session", current())
        ),
    );
    write(
        &takes,
        "t/old.take",
        &format!(
            "{}\n{body}{{\"type\":\"footer\",\"outcome\":\"failed\"}}\n",
            header("t::old", "0.0.1")
        ),
    );
    write(
        &takes,
        "t/cut.take",
        &format!("{}\n{body}", header("t::cut", current())),
    );
    write(
        &takes,
        "t/newer.take",
        "{\"type\":\"header\",\"format\":7}\n",
    );

    let out = run(retake(dir.path()).args(["ls", "--takes-dir", "takes"]));
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("1 take(s) could not be read"),
        "{out:?}"
    );
    let text = stdout(&out);
    let row = |start: &str| {
        text.lines()
            .find(|l| l.starts_with(start))
            .unwrap_or_else(|| panic!("no {start} row in\n{text}"))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let v = current();
    let session = row("_session.take");
    assert!(
        session.ends_with(&format!(
            "{v} claude-test,claude-test-20261201 run unfinished -"
        )),
        "{session}"
    );
    assert!(row("t::old").contains(&format!(
        "failed recorded by Retake 0.0.1; this is Retake {v}"
    )));
    assert!(row("t::cut").contains(" incomplete "), "{text}");
    assert!(row("t/newer.take").contains(" unreadable: line 1: recorded with format 7"));

    let out = run(retake(dir.path()).args(["ls", "--json", "--takes-dir", "takes"]));
    assert_eq!(out.status.code(), Some(1));
    let listing = json_output(&out, retake::schema::ls_v1());
    assert_eq!(listing["takes"].as_array().unwrap().len(), 4, "all listed");
    let take = |path: &str| {
        listing["takes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["path"] == path)
            .unwrap()
            .clone()
    };
    let session = take("_session.take");
    assert_eq!(session["run_exit"], Value::Null);
    assert!(session.as_object().unwrap().contains_key("run_exit"));
    assert_eq!(session["retake_version"], current());
    assert_eq!(
        session["models"],
        json!(["claude-test", "claude-test-20261201"])
    );
    assert_eq!(take("t/old.take")["outcome"], "failed");
    assert_eq!(take("t/cut.take")["complete"], false);
    assert!(
        take("t/newer.take")["error"]
            .as_str()
            .unwrap()
            .contains("format 7")
    );
}

#[test]
fn check_enforces_exchange_ordering_and_dropped_references() {
    // ADR 0012 item 5: a response follows its request; `dropped` names existing exchanges.
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let footer = "{\"type\":\"footer\",\"run_exit\":0}\n";
    let head = header("_main", current());
    let ex = exchange(0, "hi", "yo");
    let (request, response) = ex.trim_end().split_once('\n').unwrap();
    write(
        &takes,
        "a/swapped.take",
        &format!("{head}\n{response}\n{request}\n{footer}"),
    );
    let dropped = |dropped: u64, retried_by: u64| {
        format!(
            "{head}\n{}{}{{\"type\":\"dropped\",\"exchange\":{dropped},\"retried_by\":{retried_by}}}\n{footer}",
            exchange(0, "hi", "err"),
            exchange(1, "hi", "yo")
        )
    };
    write(&takes, "b/ok-dropped.take", &dropped(0, 1));
    write(&takes, "c/bad-retry.take", &dropped(0, 7));
    write(&takes, "d/bad-dropped.take", &dropped(5, 1));
    let out = run(retake(dir.path()).args(["check", "--takes-dir", "takes"]));
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    for expected in [
        "takes/a/swapped.take:2: error: structure: the response of exchange 0 comes before its request",
        "takes/c/bad-retry.take:6: error: structure: dropped record: retried_by 7 names an exchange that does not exist",
        "takes/d/bad-dropped.take:6: error: structure: dropped record: exchange 5 names an exchange that does not exist",
        "4 take(s) in takes checked in",
        "3 error(s), 0 warning(s)",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
    assert!(!text.contains("ok-dropped"), "{text}");

    let out = run(retake(dir.path()).args(["check", "--json", "--takes-dir", "takes"]));
    let report = json_output(&out, retake::schema::check_v1());
    let lines: Vec<(Value, Value)> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["kind"].clone(), f["line"].clone()))
        .collect();
    assert_eq!(
        lines,
        [
            (json!("structure"), json!(2)),
            (json!("structure"), json!(6)),
            (json!("structure"), json!(6))
        ]
    );
}

fn error_stream(n: usize, kind: &str) -> String {
    let request = json!({"type": "request", "exchange": n, "provider": "anthropic",
        "method": "POST", "path": "/v1/messages", "headers": [],
        "body": {"model": "claude-test", "stream": true, "messages": [{"role": "user", "content": "hi"}]}});
    let response = json!({"type": "response", "exchange": n, "status": 200,
        "headers": [["content-type", "text/event-stream"]], "stream": true});
    let start = json!({"type": "event", "exchange": n, "offset_ms": 0, "event": "message_start",
        "data": {"type": "message_start"}});
    let error = json!({"type": "event", "exchange": n, "offset_ms": 1, "event": "error",
        "data": {"type": "error", "error": {"type": kind, "message": "m"}}});
    let end = json!({"type": "stream_end", "exchange": n, "offset_ms": 2, "outcome": "complete"});
    format!("{request}\n{response}\n{start}\n{error}\n{end}\n")
}

#[test]
fn check_warns_about_error_events_that_recording_now_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let footer = "{\"type\":\"footer\",\"run_exit\":0}\n";
    write(
        &takes,
        "_main.take",
        &format!(
            "{}\n{}{}{}{{\"type\":\"dropped\",\"exchange\":1,\"retried_by\":2}}\n{footer}",
            header("_main", current()),
            error_stream(0, "billing_error"),
            error_stream(1, "overloaded_error"),
            error_stream(2, "invalid_request_error"),
        ),
    );
    write(
        &takes,
        "t/x.take",
        &format!(
            "{}\n{}{{\"type\":\"footer\",\"outcome\":\"passed\"}}\n",
            header("t::x", current()),
            error_stream(0, "overloaded_error"),
        ),
    );
    let out = run(retake(dir.path())
        .arg("check")
        .arg("--takes-dir")
        .arg(&takes));
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "warnings only: {text}");
    for expected in [
        "/_main.take:5: warning: error_event: exchange 0 has a billing_error event in its \
         stream, an account error",
        "/t/x.take:5: warning: error_event: exchange 0 has an overloaded_error event in its \
         stream, a transient error",
        "0 error(s), 2 warning(s)",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
    let out = run(retake(dir.path())
        .args(["check", "--json", "--takes-dir"])
        .arg(&takes));
    let report = json_output(&out, retake::schema::check_v1());
    assert_eq!(report["warnings"], 2);
}

fn error_body(n: usize, status: u16, kind: &str) -> String {
    let request = json!({"type": "request", "exchange": n, "provider": "anthropic",
        "method": "POST", "path": "/v1/messages", "headers": [],
        "body": {"model": "claude-test", "messages": [{"role": "user", "content": "hi"}]}});
    let response = json!({"type": "response", "exchange": n, "status": status, "headers": [],
        "body": {"type": "error", "error": {"type": kind, "message": "m"}}});
    format!("{request}\n{response}\n")
}

#[test]
fn check_warns_about_error_bodies_that_recording_now_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    write(
        &takes,
        "_main.take",
        &format!(
            "{}\n{}{}{}{}{}{}{}{{\"type\":\"dropped\",\"exchange\":5,\"retried_by\":6}}\n\
             {{\"type\":\"footer\",\"run_exit\":0}}\n",
            header("_main", current()),
            error_body(0, 400, "billing_error"),
            error_body(1, 400, "overloaded_error"),
            error_body(2, 401, "invalid_request_error"),
            error_body(3, 529, "overloaded_error"),
            error_body(4, 400, "invalid_request_error"),
            error_body(5, 400, "api_error"),
            exchange(6, "hi", "ok"),
        ),
    );
    let out = run(retake(dir.path())
        .arg("check")
        .arg("--takes-dir")
        .arg(&takes));
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "warnings only: {text}");
    for expected in [
        "/_main.take:3: warning: error_body: exchange 0 has a 400 response with error type \
         billing_error, an account error (by its status alone, a request error)",
        "/_main.take:5: warning: error_body: exchange 1 has a 400 response with error type \
         overloaded_error, a transient error (by its status alone, a request error)",
        "0 error(s), 2 warning(s)",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
    let out = run(retake(dir.path())
        .args(["check", "--json", "--takes-dir"])
        .arg(&takes));
    let report = json_output(&out, retake::schema::check_v1());
    assert_eq!(report["warnings"], 2);
    let kinds: Vec<&Value> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| &f["kind"])
        .collect();
    assert_eq!(kinds, [&json!("error_body"), &json!("error_body")]);
}

#[test]
fn check_does_not_warn_about_errors_kept_on_purpose() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    write(
        &takes,
        "_main.take",
        &format!(
            "{}\n{}{}{}{}{{\"type\":\"footer\",\"run_exit\":0,\"kept_errors\":[0,2]}}\n",
            header("_main", current()),
            error_stream(0, "overloaded_error"),
            error_stream(1, "billing_error"),
            error_body(2, 400, "billing_error"),
            error_body(3, 400, "overloaded_error"),
        ),
    );
    let out = run(retake(dir.path())
        .args(["check", "--json", "--takes-dir"])
        .arg(&takes));
    let report = json_output(&out, retake::schema::check_v1());
    let found: Vec<(&Value, &Value)> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (&f["kind"], &f["line"]))
        .collect();
    assert_eq!(
        found,
        [
            (&json!("error_event"), &json!(10)),
            (&json!("error_body"), &json!(15)),
        ],
        "{report}"
    );
}

#[test]
fn ls_escapes_control_characters_from_takes() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let id = "t.py::test_\u{1b}]0;PWNED\u{7}\u{1b}[2J\nfake row";
    let response = json!({"type": "response", "exchange": 0, "status": 200, "headers": [],
        "body": {"model": "claude-\u{9b}31m", "content": []}});
    let request = json!({"type": "request", "exchange": 0, "provider": "anthropic",
        "method": "POST", "path": "/v1/messages", "headers": [], "body": {}});
    let head = json!({"type": "header", "format": 1, "test_id": id,
        "recorded_at": "2026-12-01T00:00:00.000Z", "retake_version": current()});
    write(
        &takes,
        "t.take",
        &format!("{head}\n{request}\n{response}\n{{\"type\":\"footer\",\"outcome\":\"passed\"}}\n"),
    );

    let out = run(retake(dir.path()).args(["ls", "--takes-dir", "takes"]));
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(
        !text.contains(|c: char| c.is_control() && c != '\n'),
        "{text:?}"
    );
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(
        text.contains("t.py::test_\\x1b]0;PWNED\\x07\\x1b[2J\\x0afake row"),
        "{text}"
    );
    assert!(text.contains("claude-\\x9b31m"), "{text}");

    let out = run(retake(dir.path()).args(["ls", "--json", "--takes-dir", "takes"]));
    let listing = json_output(&out, retake::schema::ls_v1());
    assert_eq!(listing["takes"][0]["test_id"], id);
}

#[test]
fn check_escapes_strings_from_takes() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let osc = "\u{1b}]0;PWNED\u{7}\u{1b}[2J";
    write(
        &takes,
        "old.take",
        &format!(
            "{}\n{}{{\"type\":\"footer\",\"outcome\":\"passed\"}}\n",
            header(
                "t.py::test_old",
                &format!(
                    "0.0.0+{}",
                    osc.replace('\u{1b}', "\\u001b").replace('\u{7}', "\\u0007")
                )
            ),
            exchange(0, "hi", "hello")
        ),
    );
    write(&takes, "x\u{1b}]0;FN\u{7}\u{202e}.take", "not json\n");
    let refused = json!({"type": "header", "format": 1, "test_id": "t.py::test_r",
        "recorded_at": "2026-12-01T00:00:00.000Z", "retake_version": current(),
        "refused": format!("{osc}\n  forged")});
    write(&takes, "r.take.partial", &format!("{refused}\n"));

    let out = run(retake(dir.path()).args(["check", "--takes-dir", "takes"]));
    let text = stdout(&out);
    assert_eq!(retake::escape::text(&text), text, "{text:?}");
    assert!(
        text.contains("by Retake 0.0.0+\\x1b]0;PWNED\\x07\\x1b[2J"),
        "{text}"
    );
    assert!(text.contains("x\\x1b]0;FN\\x07\\u{202e}.take"), "{text}");
    assert!(
        text.contains("refused recording (\\x1b]0;PWNED\\x07\\x1b[2J\\x0a  forged)"),
        "{text}"
    );
    assert!(!text.lines().any(|l| l.starts_with("  forged")), "{text}");

    let out = run(retake(dir.path()).args(["check", "--json", "--takes-dir", "takes"]));
    let report = json_output(&out, retake::schema::check_v1());
    let paths: Vec<&str> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert!(
        paths.contains(&"takes/x\u{1b}]0;FN\u{7}\u{202e}.take"),
        "--json keeps paths as they are: {report}"
    );
}

#[cfg(unix)]
mod links {
    use super::*;
    use std::os::unix::fs::symlink;

    const LINK_ERROR: &str =
        "it is a symbolic link; Retake does not follow links in a takes directory";

    fn good_take() -> String {
        format!(
            "{}\n{}{{\"type\":\"footer\",\"outcome\":\"passed\"}}\n",
            header("t::good", current()),
            exchange(0, "hi", "yo")
        )
    }

    fn check(dir: &Path, json: bool) -> Output {
        let mut cmd = retake(dir);
        cmd.args(["check", "--takes-dir", "takes"]);
        if json {
            cmd.arg("--json");
        }
        run(&mut cmd)
    }

    fn findings(report: &Value) -> Vec<(String, String, String, String)> {
        let field = |f: &Value, k: &str| f[k].as_str().unwrap().to_owned();
        report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                (
                    field(f, "path"),
                    field(f, "severity"),
                    field(f, "kind"),
                    field(f, "message"),
                )
            })
            .collect()
    }

    /// `takes/t/good.take`, and a link to each kind of target a commit could name.
    fn linked_takes(dir: &Path) {
        let takes = dir.join("takes");
        write(&takes, "t/good.take", &good_take());
        write(dir, "outside.take", &good_take());
        symlink("/dev/zero", takes.join("t/endless.take")).unwrap();
        symlink("nowhere", takes.join("t/dangling.take")).unwrap();
        symlink(dir.join("outside.take"), takes.join("t/outside.take")).unwrap();
        symlink("good.take", takes.join("t/inside.take")).unwrap();
        symlink("/", takes.join("t/directory.take")).unwrap();
        symlink("nowhere", takes.join("t/packed.take.zst")).unwrap();
    }

    const LINKED: [&str; 6] = [
        "t/dangling.take",
        "t/directory.take",
        "t/endless.take",
        "t/inside.take",
        "t/outside.take",
        "t/packed.take.zst",
    ];

    #[test]
    fn check_reports_linked_takes() {
        let dir = tempfile::tempdir().unwrap();
        linked_takes(dir.path());
        let out = check(dir.path(), true);
        assert_eq!(out.status.code(), Some(1));
        let report = json_output(&out, retake::schema::check_v1());
        let expected: Vec<_> = LINKED
            .iter()
            .map(|p| {
                (
                    format!("takes/{p}"),
                    "error".to_owned(),
                    "unreadable".to_owned(),
                    LINK_ERROR.to_owned(),
                )
            })
            .collect();
        assert_eq!(findings(&report), expected);
        assert_eq!(report["takes"], 7);

        let out = check(dir.path(), false);
        assert_eq!(out.status.code(), Some(1));
        let text = stdout(&out);
        for path in LINKED {
            let line = format!("takes/{path}: error: unreadable: {LINK_ERROR}\n");
            assert!(text.contains(&line), "missing {line:?} in\n{text}");
        }
    }

    #[test]
    fn check_reports_links_at_the_other_names_retake_uses() {
        let dir = tempfile::tempdir().unwrap();
        let takes = dir.path().join("takes");
        write(&takes, "t/good.take", &good_take());
        write(dir.path(), "elsewhere/hidden.take", "not a take\n");
        symlink("/dev/zero", takes.join("_resource.take")).unwrap();
        symlink("/dev/zero", takes.join("t/x.take.partial")).unwrap();
        symlink("nowhere", takes.join("t/x.take.partial.refusing")).unwrap();
        symlink(dir.path().join("elsewhere"), takes.join("linked")).unwrap();
        symlink("..", takes.join("t/cycle")).unwrap();
        symlink("nowhere", takes.join("notes.md")).unwrap();

        let out = check(dir.path(), true);
        assert_eq!(out.status.code(), Some(1));
        let report = json_output(&out, retake::schema::check_v1());
        let found = findings(&report);
        let found: Vec<_> = found
            .iter()
            .map(|(p, s, k, m)| (p.as_str(), s.as_str(), k.as_str(), m.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("takes/_resource.take", "error", "unreadable", LINK_ERROR),
                ("takes/t/x.take.partial", "error", "unreadable", LINK_ERROR),
                (
                    "takes/t/x.take.partial.refusing",
                    "warning",
                    "partial",
                    "a symbolic link where Retake keeps a temporary copy of a .partial file; \
                     remove it"
                ),
                ("takes/linked", "error", "unreadable", LINK_ERROR),
                ("takes/notes.md", "error", "unreadable", LINK_ERROR),
                ("takes/t/cycle", "error", "unreadable", LINK_ERROR),
            ]
        );
        assert_eq!(report["takes"], 1, "_resource.take is not counted");
        assert_eq!(report["partials"], 1);
    }

    #[test]
    fn a_linked_directory_alone_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "elsewhere/good.take", &good_take());
        std::fs::create_dir(dir.path().join("takes")).unwrap();
        symlink("../elsewhere", dir.path().join("takes/linked")).unwrap();
        let out = check(dir.path(), true);
        assert_eq!(out.status.code(), Some(1));
        let report = json_output(&out, retake::schema::check_v1());
        assert_eq!(
            (&report["errors"], &report["warnings"]),
            (&json!(1), &json!(0))
        );

        for command in ["ls", "show"] {
            let out = run(retake(dir.path()).args([command, "--takes-dir", "takes"]));
            assert_eq!(out.status.code(), Some(0));
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                err.contains(
                    "retake: warning: takes/linked is a symbolic link; Retake does not follow \
                     links in a takes directory; the takes in it are not read"
                ),
                "{command}: {err}"
            );
        }
    }

    #[test]
    fn check_reports_a_linked_blob_and_a_linked_blobs_directory() {
        use retake::take::blobs::{BlobDir, BlobRef};
        let dir = tempfile::tempdir().unwrap();
        let takes = dir.path().join("takes");
        let blob = BlobRef::of(b"png bytes", "image/png");
        let mut source = blob.to_json();
        source["type"] = json!("base64");
        let content = json!([{"type": "image", "source": source}]);
        write(
            &takes,
            "t/good.take",
            &good_take().replace("\"hi\"", &content.to_string()),
        );
        let elsewhere = BlobDir::of_takes_dir(&dir.path().join("elsewhere"));
        elsewhere.write(&blob, b"png bytes").unwrap();
        symlink("../elsewhere/_blobs", takes.join("_blobs")).unwrap();
        let out = check(dir.path(), true);
        assert_eq!(out.status.code(), Some(1));
        let report = json_output(&out, retake::schema::check_v1());
        let error = |path: &str, kind: &str, message: String| {
            (
                path.to_owned(),
                "error".to_owned(),
                kind.to_owned(),
                message,
            )
        };
        assert_eq!(
            findings(&report),
            [
                error(
                    "takes/t/good.take",
                    "blob",
                    format!(
                        "cannot read blob {}: takes/_blobs {}",
                        blob.file_name(),
                        LINK_ERROR.strip_prefix("it ").unwrap()
                    )
                ),
                error("takes/_blobs", "unreadable", LINK_ERROR.to_owned()),
            ]
        );

        std::fs::remove_file(takes.join("_blobs")).unwrap();
        let blobs = BlobDir::of_takes_dir(&takes);
        std::fs::create_dir(&blobs.dir).unwrap();
        symlink(elsewhere.path(&blob), blobs.path(&blob)).unwrap();
        let out = check(dir.path(), true);
        assert_eq!(out.status.code(), Some(1));
        let report = json_output(&out, retake::schema::check_v1());
        assert_eq!(
            findings(&report),
            [(
                "takes/t/good.take".to_owned(),
                "error".to_owned(),
                "blob".to_owned(),
                format!(
                    "cannot read blob takes/_blobs/{}: {LINK_ERROR}",
                    blob.file_name()
                )
            )]
        );
    }

    #[test]
    fn ls_lists_linked_takes_as_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        linked_takes(dir.path());
        let out = run(retake(dir.path()).args(["ls", "--json", "--takes-dir", "takes"]));
        assert_eq!(out.status.code(), Some(1));
        let listing = json_output(&out, retake::schema::ls_v1());
        let unreadable: Vec<_> = listing["takes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t.get("error").is_some())
            .map(|t| (t["path"].as_str().unwrap(), t["error"].as_str().unwrap()))
            .collect();
        assert_eq!(unreadable, LINKED.map(|p| (p, LINK_ERROR)));
        assert_eq!(listing["takes"].as_array().unwrap().len(), 7);
    }

    #[test]
    fn show_refuses_linked_takes() {
        let dir = tempfile::tempdir().unwrap();
        linked_takes(dir.path());
        let show = |args: &[&str]| {
            run(retake(dir.path())
                .args(["show", "--takes-dir", "takes"])
                .args(args))
        };
        let out = show(&[]);
        assert_eq!(out.status.code(), Some(1));
        assert!(stdout(&out).contains("t::good"), "the rest is shown");
        let err = String::from_utf8_lossy(&out.stderr);
        for path in LINKED {
            let line = format!("retake: cannot read takes/{path}: {LINK_ERROR}\n");
            assert!(err.contains(&line), "missing {line:?} in\n{err}");
        }
        for arg in [
            "t/dangling",
            "t/endless.take",
            "takes/t/dangling.take",
            "takes/t/outside.take",
        ] {
            let out = show(&[arg]);
            assert_eq!(out.status.code(), Some(1));
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(err.contains(LINK_ERROR), "{arg}: {err}");
        }
    }

    #[test]
    fn a_linked_takes_directory_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "real/t/good.take", &good_take());
        symlink("real", dir.path().join("takes")).unwrap();
        let out = check(dir.path(), true);
        assert_eq!(out.status.code(), Some(0));
        let report = json_output(&out, retake::schema::check_v1());
        assert_eq!(report["takes"], 1);
        assert_eq!(report["findings"], json!([]));
    }
}
