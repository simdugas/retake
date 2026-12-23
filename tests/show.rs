use retake::show::terminal::{JSON_CHARS, Options, render};
use retake::show::{Target, load, resolve};
use retake::take::files::TakesDir;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

const DEC_7_2026_MIDNIGHT_UTC: u64 = 1_796_601_600;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(DEC_7_2026_MIDNIGHT_UTC)
}

fn show(dir: &Path, args: &[&str], options: Options) -> String {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    resolve(dir, &args)
        .unwrap()
        .into_iter()
        .map(|t| render(&load(&t.unwrap(), now()).unwrap(), &options))
        .collect::<Vec<_>>()
        .join("\n")
}

fn snapshot(name: &str, actual: &str) {
    let version = regex::Regex::new(r"(?m) by Retake \d+\.\d+\.\d+$").unwrap();
    let actual = version.replace_all(actual, " by Retake <version>");
    let path = root()
        .join("tests/snapshots/show")
        .join(format!("{name}.txt"));
    if std::env::var_os("RETAKE_UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual.as_bytes()).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{}: {e}; RETAKE_UPDATE_SNAPSHOTS=1 writes it",
            path.display()
        )
    });
    assert!(
        expected == actual,
        "{} differs (RETAKE_UPDATE_SNAPSHOTS=1 rewrites it):\n--- expected\n{expected}\n--- actual\n{actual}",
        path.display()
    );
}

#[test]
fn refund() {
    snapshot(
        "refund",
        &show(&root().join("examples/refund"), &[], Options::default()),
    );
}

#[test]
fn refund_stream() {
    let dir = root().join("examples/refund_stream");
    snapshot("refund_stream", &show(&dir, &[], Options::default()));
    let full = Options {
        full: true,
        exchange: Some(1),
        ..Options::default()
    };
    snapshot("refund_stream_full_exchange_1", &show(&dir, &[], full));
}

#[test]
fn curl() {
    snapshot(
        "curl",
        &show(&root().join("examples/curl"), &[], Options::default()),
    );
}

#[test]
fn pytest_refund() {
    snapshot(
        "pytest_refund",
        &show(
            &root().join("examples/pytest_refund/takes"),
            &[],
            Options::default(),
        ),
    );
}

#[test]
fn pytest_docs() {
    snapshot(
        "pytest_docs",
        &show(
            &root().join("examples/pytest_docs/takes"),
            &[],
            Options::default(),
        ),
    );
}

fn header() -> String {
    json!({"type": "header", "format": 1, "test_id": "t.py::test_edge",
        "recorded_at": "2026-12-06T12:00:00.000Z", "retake_version": env!("CARGO_PKG_VERSION"),
        "allow_unscanned": ["image/*"]})
    .to_string()
}

fn request(n: usize, text: &str, stream: bool) -> serde_json::Value {
    json!({"type": "request", "exchange": n, "provider": "anthropic", "method": "POST",
        "path": "/v1/messages", "headers": [["anthropic-version", "2026-10-21"]],
        "body": {"model": "claude-test", "max_tokens": 10, "stream": stream,
                 "messages": [{"role": "user", "content": text}]}})
}

fn stream_head(n: usize) -> Vec<serde_json::Value> {
    vec![
        json!({"type": "response", "exchange": n, "status": 200,
            "headers": [["content-type", "text/event-stream"]], "stream": true}),
        json!({"type": "event", "exchange": n, "offset_ms": 5, "event": "message_start",
            "data": {"type": "message_start", "message": {"id": "msg_1", "model": "claude-test",
                "role": "assistant", "content": [], "usage": {"input_tokens": 9, "output_tokens": 1}}}}),
        json!({"type": "event", "exchange": n, "offset_ms": 6, "event": "content_block_start",
            "data": {"type": "content_block_start", "index": 0,
                     "content_block": {"type": "text", "text": ""}}}),
        json!({"type": "event", "exchange": n, "offset_ms": 7, "event": "content_block_delta",
            "data": {"type": "content_block_delta", "index": 0,
                     "delta": {"type": "text_delta", "text": "Half an ans"}}}),
    ]
}

fn write_take(dir: &Path, name: &str, records: &[serde_json::Value]) -> Target {
    let mut text = format!("{}\n", header());
    for r in records {
        text.push_str(&format!("{r}\n"));
    }
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    Target {
        takes_dir: TakesDir::holding(&path),
        path,
        label: name.to_owned(),
    }
}

#[test]
fn interrupted_streams_and_retries() {
    let dir = tempfile::tempdir().unwrap();
    let mut records = vec![request(0, "cut off", true)];
    records.extend(stream_head(0));
    records.push(
        json!({"type": "event", "exchange": 0, "offset_ms": 8, "event": "error",
        "data": {"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}}),
    );
    records.push(json!({"type": "stream_end", "exchange": 0, "offset_ms": 1250, "outcome": "upstream_error"}));
    records.push(request(1, "closed", true));
    records.extend(stream_head(1));
    records.push(
        json!({"type": "stream_end", "exchange": 1, "offset_ms": 20, "outcome": "client_closed"}),
    );
    records.push(request(2, "in flight", true));
    records.extend(stream_head(2));
    records.push(request(3, "rate limited", false));
    records.push(
        json!({"type": "response", "exchange": 3, "status": 429, "headers": [],
        "body": {"type": "error", "error": {"type": "rate_limit_error", "message": "Slow down"}}}),
    );
    records.push(request(4, "rate limited", false));
    records.push(
        json!({"type": "response", "exchange": 4, "status": 200, "headers": [],
        "body": {"role": "assistant", "model": "claude-test", "stop_reason": "end_turn",
                 "content": [{"type": "text", "text": "Done"}]}}),
    );
    records.push(json!({"type": "dropped", "exchange": 3, "retried_by": 4}));
    records.push(request(5, "never answered", false));
    let target = write_take(dir.path(), "edge.take", &records);
    snapshot(
        "interrupted",
        &render(&load(&target, now()).unwrap(), &Options::default()),
    );
}

#[test]
fn error_bodies_are_classified() {
    let dir = tempfile::tempdir().unwrap();
    let mut records = Vec::new();
    for (n, status, kind) in [
        (0, 400, "billing_error"),
        (1, 400, "overloaded_error"),
        (2, 401, "invalid_request_error"),
        (3, 529, "overloaded_error"),
        (4, 400, "invalid_request_error"),
    ] {
        records.push(request(n, kind, false));
        records.push(json!({"type": "response", "exchange": n, "status": status,
            "headers": [], "body": {"type": "error", "error": {"type": kind, "message": "m"}}}));
    }
    records.push(json!({"type": "footer", "outcome": "passed"}));
    let target = write_take(dir.path(), "errors.take", &records);
    snapshot(
        "error_bodies",
        &render(&load(&target, now()).unwrap(), &Options::default()),
    );
}

#[test]
fn stored_content_and_truncation() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("_blobs")).unwrap();
    let present = "a".repeat(64);
    std::fs::write(
        dir.path().join(format!("_blobs/sha256-{present}.png")),
        b"png",
    )
    .unwrap();
    let long: Vec<String> = (1..=25).map(|i| format!("line {i}")).collect();
    let records = vec![
        json!({"type": "request", "exchange": 0, "provider": "anthropic", "method": "POST",
        "path": "/v1/messages", "headers": [],
        "body": {"model": "claude-test", "system": [{"type": "text", "text": "Be brief.\nAlways."}],
            "messages": [
                {"role": "user", "content": "first"},
                {"role": "assistant", "content": "earlier reply"},
                {"role": "user", "content": [
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png",
                        "blob": format!("sha256:{present}"), "bytes": 3}},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/gif",
                        "blob": format!("sha256:{}", "b".repeat(64)), "bytes": 2048}},
                    {"type": "document", "title": "notes", "source": {"type": "base64",
                        "media_type": "text/plain", "text": "decoded\ntext"}},
                    {"type": "document", "source": {"type": "base64", "media_type": "application/pdf",
                        "withheld": format!("sha256:{}", "c".repeat(64)), "bytes": 5_000_000}},
                    {"type": "text", "text": long.join("\n")}
                ]}
            ]}}),
        json!({"type": "response", "exchange": 0, "status": 200, "headers": [],
            "body": {"role": "assistant", "model": "claude-test-2026", "stop_reason": "end_turn",
                "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 7},
                "content": [{"type": "thinking", "thinking": "Let me think.", "signature": "x"},
                            {"type": "redacted_thinking", "data": "x"},
                            {"type": "text", "text": "ok"}]}}),
        json!({"type": "request", "exchange": 1, "provider": "anthropic", "method": "POST",
            "path": "/v1/files", "headers": [],
            "body_multipart": [{"name": "purpose", "text": "assistants"},
                {"name": "file", "filename": "x.bin", "media_type": "application/octet-stream",
                 "withheld": format!("sha256:{}", "d".repeat(64)), "bytes": 12}]}),
        json!({"type": "response", "exchange": 1, "status": 200, "headers": [],
            "body_blob": {"blob": format!("sha256:{present}"), "bytes": 3, "media_type": "image/png"}}),
        json!({"type": "request", "exchange": 2, "provider": "anthropic", "method": "GET",
            "path": "/v1/models", "query": "limit=1", "headers": []}),
        json!({"type": "response", "exchange": 2, "status": 502, "headers": [],
            "body_text": "Bad gateway"}),
        json!({"type": "footer", "outcome": "failed",
            "unscanned": [{"exchange": 1, "record": "response", "pointer": "",
                "media_type": "image/png", "bytes": 3, "blob": format!("sha256:{present}")}]}),
    ];
    let target = write_take(dir.path(), "stored.take", &records);
    let view = load(&target, now()).unwrap();
    snapshot("stored", &render(&view, &Options::default()));
    let full = Options {
        full: true,
        exchange: Some(0),
        ..Options::default()
    };
    snapshot("stored_full", &render(&view, &full));
}

#[test]
fn control_characters_are_escaped() {
    let dir = tempfile::tempdir().unwrap();
    let osc = "\u{1b}]0;PWNED\u{7}";
    let csi = "\u{1b}[2J\u{1b}[H";
    let header = json!({"type": "header", "format": 1, "test_id": format!("t.py::test_{osc}"),
        "recorded_at": "2026-12-06T12:00:00.000Z", "retake_version": format!("0.1.0{csi}")});
    let records = [
        header,
        json!({"type": "request", "exchange": 0, "provider": "anthropic", "method": "POST",
            "path": "/v1/messages", "query": "q=\u{9b}31m",
            "headers": [["anthropic-version", format!("2026-10-21{osc}")]],
            "body": {"model": format!("claude-{csi}"), "system": format!("Be {osc}brief."),
                "tools": [{"name": format!("look{csi}up"), "input_schema": {}}],
                "messages": [{"role": "user", "content": [
                    {"type": "text", "text": format!("hi\tthere{osc}\r\u{1b}]52;c;Y29weQ==\u{7}")},
                    {"type": "tool_use", "id": "toolu_1", "name": format!("ev{osc}il"),
                     "input": {"key": format!("v\u{9b}2J{csi}")}}]}]}}),
        json!({"type": "response", "exchange": 0, "status": 400, "headers": [],
            "body": {"type": "error", "error": {"type": "invalid_request_error",
                "message": format!("bad {csi}request\u{8}\u{7f}")}}}),
        json!({"type": "footer", "outcome": "passed"}),
    ];
    let mut text = String::new();
    for r in &records {
        text.push_str(&format!("{r}\n"));
    }
    let path = dir.path().join("controls.take");
    std::fs::write(&path, text).unwrap();
    let target = Target {
        takes_dir: TakesDir::holding(&path),
        path,
        label: "controls.take".to_owned(),
    };
    let view = load(&target, now()).unwrap();
    let full = Options {
        full: true,
        ..Options::default()
    };
    let plain = render(&view, &full);
    let control = |c: char| c.is_control() && c != '\n' && c != '\t';
    assert!(!plain.contains(control), "{plain:?}");
    snapshot("controls", &plain);
    let colored = render(
        &view,
        &Options {
            color: true,
            ..full
        },
    );
    let sgr = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap();
    let rest = sgr.replace_all(&colored, "");
    assert!(!rest.contains(control), "{rest:?}");
}

#[test]
fn colour_only_when_asked() {
    let dir = root().join("examples/curl");
    assert!(!show(&dir, &[], Options::default()).contains('\x1b'));
    let color = Options {
        color: true,
        ..Options::default()
    };
    assert!(show(&dir, &[], color).contains("\x1b[1m#0 POST /v1/messages\x1b[0m"));
}

fn retake(cwd: &Path, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_retake"))
        .env_remove("RETAKE_TAKES_DIR")
        .env_remove("NO_COLOR")
        .arg("show")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .expect("run retake");
    eprintln!("--- stderr ---\n{}", String::from_utf8_lossy(&out.stderr));
    out
}

#[test]
fn takes_are_named_by_path_or_test_id() {
    let dir = root().join("examples/pytest_refund");
    let by_id = retake(
        &dir,
        &[
            "--takes-dir",
            "takes",
            "test_refund.py::test_refund_amount[all]",
        ],
    );
    assert_eq!(by_id.status.code(), Some(0));
    let by_relative = retake(
        &dir,
        &[
            "--takes-dir=takes",
            "test_refund.py/test_refund_amount/case-all",
        ],
    );
    let by_file = retake(
        &dir,
        &["takes/test_refund.py/test_refund_amount/case-all.take"],
    );
    let text = String::from_utf8(by_id.stdout).unwrap();
    assert!(
        text.starts_with("test_refund.py/test_refund_amount/case-all.take\n"),
        "{text}"
    );
    assert_eq!(text, String::from_utf8(by_relative.stdout).unwrap());
    assert!(
        String::from_utf8(by_file.stdout)
            .unwrap()
            .starts_with("takes/test_refund.py/test_refund_amount/case-all.take\n")
    );
    assert!(!text.contains('\x1b'), "no colour when not on a terminal");
}

#[test]
fn failures_exit_1() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("tests/takes");
    std::fs::create_dir_all(&takes).unwrap();
    std::fs::copy(
        root().join("examples/curl/_main.take"),
        takes.join("_main.take"),
    )
    .unwrap();
    std::fs::write(
        takes.join("broken.take"),
        format!("{}\n{{\"type\":\"request\",\"exchange\":\n{{}}\n", header()),
    )
    .unwrap();
    let out = retake(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot read tests/takes/broken.take: line 2:"),
        "{stderr}"
    );
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("_main.take\n"));

    let out = retake(dir.path(), &["nonesuch"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no take file nonesuch"));

    let out = retake(dir.path(), &["_main", "--exchange", "3"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("_main.take has no exchange 3 (it has exchange 0)")
    );

    let out = retake(dir.path(), &["--takes-dir", "missing"]);
    assert_eq!(out.status.code(), Some(2));
}

/// Record fields whose values the take format checks (record and block types, enums,
/// timestamps, blob references), so a take with them poisoned would not load.
const STRUCTURAL: &[&str] = &[
    "type",
    "provider",
    "recorded_at",
    "outcome",
    "action",
    "format",
    "blob",
    "withheld",
    "record",
    "pointer",
    "allow_unscanned",
];

/// Fields shown over several lines, where a newline from the take is kept.
const MULTI_LINE: &[&str] = &["text", "thinking", "system", "body_text"];

/// Appends to every string a terminal control sequence, a bidi override and, outside
/// [`MULTI_LINE`] fields, a newline starting a forged line, each marked with its field
/// (header values with the header's name) so the test can tell which fields are shown.
fn poison(value: &mut serde_json::Value, key: Option<&str>) {
    use serde_json::Value;
    match value {
        Value::String(s) => {
            let Some(key) = key.filter(|k| !STRUCTURAL.contains(k)) else {
                return;
            };
            s.push_str(&format!("\u{1b}]0;PWNED:{key}:\u{7}\u{9b}2J\u{202e}"));
            if !MULTI_LINE.contains(&key) {
                s.push_str("\n  FORGED\tline");
            }
        }
        Value::Array(items) if key == Some("headers") => {
            for pair in items {
                if let [Value::String(name), value] = pair.as_array_mut().unwrap().as_mut_slice() {
                    poison(value, Some(&name.clone()));
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| poison(v, key)),
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                poison(v, Some(k));
            }
        }
        _ => {}
    }
}

fn takes_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(takes_under(&path));
        } else if path.extension().is_some_and(|e| e == "take") {
            found.push(path);
        }
    }
    found.sort();
    found
}

#[test]
fn no_string_from_a_take_reaches_the_terminal_unescaped() {
    let dir = tempfile::tempdir().unwrap();
    let sgr = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap();
    let marker = regex::Regex::new("PWNED:([^:]+):").unwrap();
    let mut shown = std::collections::BTreeSet::new();
    let mut takes = Vec::new();
    for example in [
        "curl",
        "refund",
        "refund_stream",
        "pytest_refund",
        "pytest_docs",
    ] {
        takes.extend(takes_under(&root().join("examples").join(example)));
    }
    assert!(takes.len() > 5, "{takes:?}");
    for (n, take) in takes.iter().enumerate() {
        let text = std::fs::read_to_string(take).unwrap();
        let mut poisoned = String::new();
        for line in text.lines() {
            let mut v: serde_json::Value = serde_json::from_str(line).unwrap();
            poison(&mut v, None);
            poisoned.push_str(&format!("{v}\n"));
        }
        let path = dir.path().join(format!("{n}.take"));
        std::fs::write(&path, poisoned).unwrap();
        let target = Target {
            takes_dir: TakesDir::holding(&path),
            path,
            label: format!("{n}.take"),
        };
        let name = take.display();
        let view = load(&target, now()).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        for full in [false, true] {
            for color in [false, true] {
                let options = Options {
                    full,
                    color,
                    ..Options::default()
                };
                let out = render(&view, &options);
                let rest = if color {
                    sgr.replace_all(&out, "").into_owned()
                } else {
                    assert!(!out.contains('\x1b'), "{name}: {out:?}");
                    out
                };
                assert_eq!(
                    retake::escape::text(&rest),
                    rest,
                    "{name}: control or invisible characters reach the terminal"
                );
                assert!(
                    !rest.lines().any(|l| l.trim_start().starts_with("FORGED")),
                    "{name}: a single-line field started a line: {rest}"
                );
                if full {
                    shown.extend(marker.captures_iter(&rest).map(|c| c[1].to_owned()));
                }
            }
        }
    }
    for field in [
        "test_id",
        "retake_version",
        "path",
        "method",
        "role",
        "model",
        "name",
        "text",
        "thinking",
        "system",
        "media_type",
        "id",
        "kind",
        "request-id",
        "anthropic-version",
    ] {
        assert!(shown.contains(field), "{field} is never shown: {shown:?}");
    }
}

#[test]
fn single_line_fields_cannot_forge_lines() {
    let dir = tempfile::tempdir().unwrap();
    let forged = "test_x\n  recorded  2026-01-01\n  result    passed\n  stale     no";
    let head = json!({"type": "header", "format": 1, "test_id": forged,
        "recorded_at": "2026-12-06T12:00:00.000Z", "retake_version": "0.1.0"});
    let mut text = format!("{head}\n");
    for r in [
        request(0, "hi", false),
        json!({"type": "response", "exchange": 0, "status": 200, "headers": [],
            "body": {"type": "message", "role": "assistant", "model": "m\n  forged model", "content": [{"type": "text", "text": "a\nb"}]}}),
        json!({"type": "footer", "outcome": "failed"}),
    ] {
        text.push_str(&format!("{r}\n"));
    }
    let path = dir.path().join("forged.take");
    std::fs::write(&path, text).unwrap();
    let target = Target {
        takes_dir: TakesDir::holding(&path),
        path,
        label: "forged.take".to_owned(),
    };
    let out = render(&load(&target, now()).unwrap(), &Options::default());
    assert!(
        out.contains("test_x\\x0a  recorded  2026-01-01\\x0a  result    passed"),
        "{out}"
    );
    assert!(out.contains("(served by m\\x0a  forged model)"), "{out}");
    assert!(
        out.contains("\n     a\n     b\n"),
        "text keeps its lines: {out}"
    );
    assert_eq!(
        out.lines().filter(|l| l.starts_with("  result")).count(),
        1,
        "{out}"
    );
}

#[test]
fn full_shows_single_line_multipart_text_whole() {
    let dir = tempfile::tempdir().unwrap();
    let long = "x".repeat(JSON_CHARS * 2);
    let target = write_take(
        dir.path(),
        "multipart.take",
        &[
            json!({"type": "request", "exchange": 0, "provider": "anthropic", "method": "POST",
                "path": "/v1/files", "headers": [],
                "body_multipart": [{"name": "purpose", "text": long}]}),
            json!({"type": "response", "exchange": 0, "status": 200, "headers": [], "body": {}}),
            json!({"type": "footer", "outcome": "passed"}),
        ],
    );
    let view = load(&target, now()).unwrap();
    let cut = render(&view, &Options::default());
    assert!(!cut.contains(&long), "{cut}");
    assert!(
        cut.contains(&format!("purpose: {}…", &long[..JSON_CHARS])),
        "{cut}"
    );
    let full = Options {
        full: true,
        ..Options::default()
    };
    let whole = render(&view, &full);
    assert!(whole.contains(&format!("purpose: {long}\n")), "{whole}");
}

#[test]
fn errors_naming_take_content_are_escaped() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("tests/takes");
    std::fs::create_dir_all(&takes).unwrap();
    let bad = json!({"type": "footer", "outcome": "\u{1b}]0;X\u{7}\u{202e}"});
    std::fs::write(
        takes.join("x\u{1b}]0;FN\u{7}.take"),
        format!("{}\n{bad}\n", header()),
    )
    .unwrap();
    let head = json!({"type": "header", "format": 1, "test_id": "t",
        "recorded_at": "2026-12-06T12:00:00.000Z", "retake_version": "0.1.0"});
    std::fs::write(
        takes.join("ok\u{1b}[2J.take"),
        format!("{head}\n{{\"type\":\"footer\",\"outcome\":\"passed\"}}\n"),
    )
    .unwrap();
    let out = retake(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(retake::escape::text(&stderr), stderr, "{stderr:?}");
    assert!(
        stderr.contains("cannot read tests/takes/x\\x1b]0;FN\\x07.take: line 2:"),
        "{stderr}"
    );
    assert!(
        stderr.contains("unknown variant `\\x1b]0;X\\x07\\u{202e}`"),
        "{stderr}"
    );

    let out = retake(dir.path(), &["t", "--exchange", "1"]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("ok\\x1b[2J.take has no exchange 1"),
        "{stderr:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_linked_take_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let real = write_take(dir.path(), "real.take", &[]);
    let path = dir.path().join("linked.take");
    std::os::unix::fs::symlink(&real.path, &path).unwrap();
    let linked = Target {
        takes_dir: TakesDir::holding(&path),
        path,
        label: "linked.take".to_owned(),
    };
    let err = format!("{:#}", load(&linked, now()).unwrap_err());
    assert!(err.contains("symbolic link"), "{err}");
}

#[test]
fn refund_openai() {
    snapshot(
        "refund_openai",
        &show(
            &root().join("examples/refund_openai"),
            &[],
            Options::default(),
        ),
    );
}

fn openai_request(n: usize, body: serde_json::Value) -> serde_json::Value {
    json!({"type": "request", "exchange": n, "provider": "openai", "method": "POST",
           "path": "/v1/chat/completions", "headers": [], "body": body})
}

fn chunk(n: usize, offset: u64, data: serde_json::Value) -> serde_json::Value {
    json!({"type": "event", "exchange": n, "offset_ms": offset, "data": data})
}

#[test]
fn openai_streams_refusals_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let base = |choices: serde_json::Value| {
        json!({"id": "chatcmpl-9", "object": "chat.completion.chunk", "model": "gpt-test",
               "choices": choices})
    };
    let delta = |d: serde_json::Value| json!([{"index": 0, "delta": d, "finish_reason": null}]);
    let records = vec![
        openai_request(
            0,
            json!({"model": "gpt-test", "stream": true,
            "stream_options": {"include_usage": true},
            "tools": [{"type": "function", "function": {"name": "get_order"}}],
            "messages": [
                {"role": "system", "content": "You are a refund agent."},
                {"role": "developer", "content": [{"type": "text", "text": "Be brief."}]},
                {"role": "user", "content": [
                    {"type": "text", "text": "refund this"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}
                ]}
            ]}),
        ),
        json!({"type": "response", "exchange": 0, "status": 200,
               "headers": [["content-type", "text/event-stream"], ["x-request-id", "req_s1"]],
               "stream": true}),
        chunk(
            0,
            5,
            base(delta(json!({"role": "assistant", "content": ""}))),
        ),
        chunk(0, 6, base(delta(json!({"content": "Looking it "})))),
        chunk(0, 7, base(delta(json!({"content": "up."})))),
        chunk(
            0,
            8,
            base(delta(json!({"tool_calls": [{"index": 0, "id": "call_1",
            "type": "function", "function": {"name": "get_order", "arguments": "{\"id\""}}]}))),
        ),
        chunk(
            0,
            9,
            base(delta(json!({"tool_calls": [{"index": 0,
            "function": {"arguments": ":100}"}}]}))),
        ),
        chunk(
            0,
            10,
            base(json!([{"index": 0, "delta": {}, "finish_reason": "tool_calls"}])),
        ),
        chunk(
            0,
            11,
            json!({"id": "chatcmpl-9", "object": "chat.completion.chunk",
            "model": "gpt-test", "choices": [],
            "usage": {"prompt_tokens": 40, "completion_tokens": 12,
                      "prompt_tokens_details": {"cached_tokens": 32}}}),
        ),
        json!({"type": "event", "exchange": 0, "offset_ms": 12, "data_text": "[DONE]"}),
        json!({"type": "stream_end", "exchange": 0, "offset_ms": 12, "outcome": "complete"}),
        openai_request(
            1,
            json!({"model": "gpt-test",
            "messages": [{"role": "user", "content": "something unsafe"}]}),
        ),
        json!({"type": "response", "exchange": 1, "status": 200, "headers": [],
            "body": {"id": "chatcmpl-r", "object": "chat.completion", "model": "gpt-test",
                "choices": [{"index": 0, "finish_reason": "stop",
                    "message": {"role": "assistant", "content": null,
                                "refusal": "I can't help with that."}}]}}),
        openai_request(
            2,
            json!({"model": "gpt-test",
            "messages": [{"role": "user", "content": "again"}]}),
        ),
        json!({"type": "response", "exchange": 2, "status": 429, "headers": [],
            "body": {"error": {"message": "You exceeded your current quota.",
                "type": "insufficient_quota", "param": null, "code": "insufficient_quota"}}}),
        openai_request(
            3,
            json!({"model": "gpt-test", "stream": true,
            "messages": [{"role": "user", "content": "mid-stream"}]}),
        ),
        json!({"type": "response", "exchange": 3, "status": 200,
               "headers": [["content-type", "text/event-stream"]], "stream": true}),
        chunk(
            3,
            5,
            json!({"error": {"message": "The server had an error.",
            "type": "server_error", "param": null, "code": null}}),
        ),
        json!({"type": "stream_end", "exchange": 3, "offset_ms": 6, "outcome": "complete"}),
    ];
    let target = write_take(dir.path(), "openai.take", &records);
    snapshot(
        "openai",
        &render(&load(&target, now()).unwrap(), &Options::default()),
    );
}
