#![cfg(unix)]

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use retake::decompress::MAX_DECODED_BYTES as DECODED_LIMIT;
use retake::sse::MAX_EVENT_BYTES as EVENT_LIMIT;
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

#[tokio::test(flavor = "multi_thread")]
async fn a_compressed_stream_cut_short_is_an_upstream_error() {
    let (dir, takes) = setup();
    let d = dir.path();
    let server = MockServer::start().await;
    let sse = "event: ping\ndata: {\"type\":\"ping\"}\n\n".repeat(500);
    let encodings = ["gzip", "br", "zstd"];
    for (i, encoding) in encodings.into_iter().enumerate() {
        let packed = match encoding {
            "gzip" => gzip(sse.as_bytes()),
            "br" => brotli(sse.as_bytes()),
            _ => zstd(sse.as_bytes()),
        };
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(wiremock::matchers::body_partial_json(
                json!({"max_tokens": i}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-encoding", encoding)
                    .set_body_raw(packed[..packed.len() / 2].to_vec(), "text/event-stream"),
            )
            .mount(&server)
            .await;
    }
    let mut script = String::new();
    for i in 0..encodings.len() {
        let mut body = message("hi");
        body["max_tokens"] = json!(i);
        script += &post_json(d, &format!("r{i}"), &body);
    }
    let (_, err) = record(&takes, &server.uri(), &["--allow-errors"], &script);
    let lines = take_lines(&takes.join("_main.take"));
    let ends = records(&lines, "stream_end");
    assert_eq!(ends.len(), encodings.len(), "{err}");
    for end in ends {
        let encoding = encodings[end["exchange"].as_u64().unwrap() as usize];
        assert_eq!(end["outcome"], "upstream_error", "{encoding}: {end}");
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
    let partial = take_lines(&takes.join("_main.take.partial"));
    assert_eq!(records(&partial, "response")[0]["body"], error);
}

fn png(fill: u8) -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    data.extend(std::iter::repeat_n(fill, 300));
    data
}

fn image_block(data: &[u8]) -> Value {
    json!({"type": "image", "source": {"type": "base64", "media_type": "image/png",
                                        "data": BASE64.encode(data)}})
}

fn image_turns(dir: &Path, image: &[u8]) -> String {
    let first = json!({"model": "m", "max_tokens": 10, "messages": [
        {"role": "user", "content": [image_block(image), {"type": "text", "text": "what is it?"}]}
    ]});
    let mut second = first.clone();
    second["messages"].as_array_mut().unwrap().extend([
        json!({"role": "assistant", "content": "a cat"}),
        json!({"role": "user", "content": "sure?"}),
    ]);
    post_json(dir, "t1", &first) + &post_json(dir, "t2", &second)
}

async fn ok_upstream() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"id": "msg_1", "content": [{"type": "text", "text": "a cat"}]}),
            ),
        )
        .mount(&server)
        .await;
    server
}

fn blob_files(takes: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(takes.join("_blobs"))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    files
}

#[tokio::test(flavor = "multi_thread")]
async fn images_go_to_one_blob_verified_on_load_and_cleaned() {
    let (dir, takes) = setup();
    let d = dir.path();
    let server = ok_upstream().await;
    let image = png(7);
    let script = image_turns(d, &image);
    let (out, err) = record(
        &takes,
        &server.uri(),
        &["--allow-unscanned", "image/*"],
        &script,
    );
    assert_eq!(out.status.code(), Some(0), "{err}");

    let blobs = blob_files(&takes);
    assert_eq!(blobs.len(), 1, "{blobs:?}");
    let name = blobs[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("sha256-") && name.ends_with(".png"),
        "{name}"
    );
    assert_eq!(std::fs::read(&blobs[0]).unwrap(), image);
    let lines = take_lines(&takes.join("_main.take"));
    for r in records(&lines, "request") {
        let source = &r["body"]["messages"][0]["content"][0]["source"];
        assert_eq!(
            source["blob"],
            format!("sha256:{}", &name[7..71]),
            "{source}"
        );
        assert_eq!(source["bytes"], image.len());
        assert!(source.get("data").is_none(), "{source}");
    }
    let footer = records(&lines, "footer")[0];
    assert_eq!(footer["unscanned"].as_array().unwrap().len(), 2, "{footer}");

    let (out, err) = replay(&takes, &script);
    assert_eq!(out.status.code(), Some(0), "{err}");
    let other = tempfile::tempdir().unwrap();
    let (out, err) = replay(&takes, &image_turns(other.path(), &png(8)));
    assert_eq!(out.status.code(), Some(1), "{err}");
    let (out, text) = check(&takes);
    assert_eq!(out.status.code(), Some(0), "{text}");

    std::fs::write(&blobs[0], png(9)).unwrap();
    let (out, err) = replay(&takes, &script);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("was changed") && err.contains(&name), "{err}");
    let (out, text) = check(&takes);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("blob") && text.contains("was changed"),
        "{text}"
    );
    std::fs::remove_file(&blobs[0]).unwrap();
    let (out, err) = replay(&takes, &script);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("is missing") && err.contains(&name), "{err}");
    let (_, text) = check(&takes);
    assert!(text.contains("is missing"), "{text}");

    std::fs::write(&blobs[0], &image).unwrap();
    let orphan = takes
        .join("_blobs")
        .join(format!("sha256-{}.pdf", "0".repeat(64)));
    std::fs::write(&orphan, b"%PDF").unwrap();
    let out = retake()
        .args(["clean", "--dry-run", "--takes-dir"])
        .arg(&takes)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("would remove"));
    assert!(orphan.exists());
    let out = retake()
        .args(["clean", "--takes-dir"])
        .arg(&takes)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(!orphan.exists());
    assert_eq!(blob_files(&takes), blobs);
    let (out, err) = replay(&takes, &script);
    assert_eq!(out.status.code(), Some(0), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn check_finds_blobs_of_nested_takes_directories() {
    let (dir, _) = setup();
    let d = dir.path();
    let parent = d.join("examples");
    let server = ok_upstream().await;
    let mut blobs = Vec::new();
    for (name, fill) in [("a/takes", 1), ("b", 2)] {
        let takes = parent.join(name);
        let script = image_turns(d, &png(fill));
        let (out, err) = record(
            &takes,
            &server.uri(),
            &["--allow-unscanned", "image/*"],
            &script,
        );
        assert_eq!(out.status.code(), Some(0), "{err}");
        blobs.extend(blob_files(&takes));
    }
    assert_eq!(blobs.len(), 2, "{blobs:?}");
    assert!(!parent.join("_blobs").exists());
    let (out, text) = check(&parent);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("2 take(s)"), "{text}");

    std::fs::remove_file(&blobs[1]).unwrap();
    let (out, text) = check(&parent);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        text.contains("b/_main.take") && text.contains(&*blobs[1].to_string_lossy()),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn images_not_opted_in_stay_hash_only() {
    let (dir, takes) = setup();
    let server = ok_upstream().await;
    let image = png(7);
    let script = image_turns(dir.path(), &image);
    let (out, err) = record(&takes, &server.uri(), &[], &script);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(blob_files(&takes).is_empty());
    let text = read(&takes.join("_main.take"));
    assert!(!text.contains(&BASE64.encode(&image)[..40]), "{text}");
    let lines = take_lines(&takes.join("_main.take"));
    let source = &records(&lines, "request")[0]["body"]["messages"][0]["content"][0]["source"];
    assert!(
        source["withheld"].as_str().unwrap().starts_with("sha256:"),
        "{source}"
    );
    let (out, err) = replay(&takes, &script);
    assert_eq!(out.status.code(), Some(0), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn base64_text_documents_are_decoded_redacted_and_replayed() {
    let (dir, takes) = setup();
    let d = dir.path();
    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let doc = format!("Quarterly notes\ndeploy token: {secret}\n");
    let server = MockServer::start().await;
    let echo = json!({"id": "msg_1", "content": [{"type": "document", "source":
        {"type": "base64", "media_type": "text/plain", "data": BASE64.encode("summary: fine")}}]});
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(echo.clone()))
        .mount(&server)
        .await;
    let body = json!({"model": "m", "max_tokens": 10, "messages": [{"role": "user", "content": [
        {"type": "document", "source": {"type": "base64", "media_type": "text/plain",
                                        "data": BASE64.encode(&doc)}},
        {"type": "text", "text": "summarize"}
    ]}]});
    let script = post_json(d, "r", &body);
    let (out, err) = record(&takes, &server.uri(), &[], &script);
    assert_eq!(out.status.code(), Some(0), "{err}");
    let text = read(&takes.join("_main.take"));
    assert!(!text.contains(&secret[4..]), "{text}");
    let lines = take_lines(&takes.join("_main.take"));
    let source = &records(&lines, "request")[0]["body"]["messages"][0]["content"][0]["source"];
    assert_eq!(
        source,
        &json!({"type": "base64", "media_type": "text/plain",
                "text": "Quarterly notes\ndeploy token: <redacted:github-token:1>\n"})
    );
    let response = &records(&lines, "response")[0]["body"]["content"][0]["source"];
    assert_eq!(response["text"], "summary: fine");

    std::fs::remove_file(d.join("r")).unwrap();
    let (out, err) = replay(&takes, &script);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(
        serde_json::from_str::<Value>(&read(&d.join("r"))).unwrap(),
        echo
    );
    let (out, text) = check(&takes);
    assert_eq!(out.status.code(), Some(0), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn binary_responses_are_withheld_unless_opted_in() {
    let image = png(3);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(image.clone(), "image/png"))
        .mount(&server)
        .await;
    for opt_in in [false, true] {
        let (dir, takes) = setup();
        let d = dir.path();
        let script = post_json(d, "r", &message("draw"));
        let extra: &[&str] = if opt_in {
            &["--allow-unscanned", "image/png"]
        } else {
            &[]
        };
        let (out, err) = record(&takes, &server.uri(), extra, &script);
        assert_eq!(out.status.code(), Some(0), "{err}");
        let lines = take_lines(&takes.join("_main.take"));
        let response = records(&lines, "response")[0];
        std::fs::remove_file(d.join("r")).unwrap();
        let (out, err) = replay(&takes, &script);
        if opt_in {
            assert_eq!(
                response["body_blob"]["media_type"], "image/png",
                "{response}"
            );
            assert_eq!(blob_files(&takes).len(), 1);
            assert_eq!(out.status.code(), Some(0), "{err}");
            assert_eq!(std::fs::read(d.join("r")).unwrap(), image);
        } else {
            assert!(response["body_withheld"].is_object(), "{response}");
            assert!(blob_files(&takes).is_empty());
            assert_eq!(out.status.code(), Some(1), "{err}");
            assert_eq!(read(&d.join("r.s")), "502");
            assert!(read(&d.join("r")).contains("retake_withheld"));
        }
    }
}

fn upload(file: &Path, out: &Path) -> String {
    format!(
        "curl -sS --noproxy '*' -o '{o}' -w '%{{http_code}}' -X POST \
         \"$ANTHROPIC_BASE_URL/v1/files\" -H 'x-api-key: test' \
         -H 'anthropic-beta: files-api-2025-04-14' -F 'purpose=notes' \
         -F 'file=@{f};type=image/png' > '{o}.s'\n",
        o = out.display(),
        f = file.display(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn multipart_uploads_replay_with_a_new_boundary() {
    let (dir, takes) = setup();
    let d = dir.path();
    let server = MockServer::start().await;
    let file = json!({"id": "file_011CNha8iCJcU1wXNR6q4V8w", "type": "file"});
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(file.clone()))
        .mount(&server)
        .await;
    let image = d.join("shot.png");
    std::fs::write(&image, png(5)).unwrap();
    let script = upload(&image, &d.join("r"));
    let (out, err) = record(&takes, &server.uri(), &[], &script);
    assert_eq!(out.status.code(), Some(0), "{err}");

    let lines = take_lines(&takes.join("_main.take"));
    let request = records(&lines, "request")[0];
    assert!(
        request["headers"]
            .as_array()
            .unwrap()
            .contains(&json!(["content-type", "multipart/form-data"])),
        "{request}"
    );
    let parts = request["body_multipart"].as_array().unwrap();
    assert_eq!(parts[0], json!({"name": "purpose", "text": "notes"}));
    assert_eq!(parts[1]["filename"], "shot.png");
    assert_eq!(parts[1]["media_type"], "image/png");
    assert_eq!(parts[1]["bytes"], png(5).len());
    assert!(parts[1]["withheld"].is_string(), "{request}");
    assert!(!read(&takes.join("_main.take")).contains("boundary"));

    std::fs::remove_file(d.join("r")).unwrap();
    let (out, err) = replay(&takes, &script);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(
        serde_json::from_str::<Value>(&read(&d.join("r"))).unwrap(),
        file
    );
    let (out, text) = check(&takes);
    assert_eq!(out.status.code(), Some(0), "{text}");

    std::fs::write(&image, png(6)).unwrap();
    let (out, err) = replay(&takes, &script);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("multipart[1].withheld"), "{err}");
}

fn image_stream(image: &[u8]) -> String {
    let start = json!({"message": {"id": "msg_img"}, "type": "message_start"});
    let block = json!({"content_block": {"source": {"data": BASE64.encode(image),
        "media_type": "image/png", "type": "base64"}, "type": "image"},
        "index": 0, "type": "content_block_start"});
    let stop = json!({"type": "message_stop"});
    format!(
        "event: message_start\ndata: {start}\n\nevent: content_block_start\ndata: {block}\n\n\
         event: message_stop\ndata: {stop}\n\n"
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn base64_blocks_in_streamed_events_are_withheld_or_blobs() {
    let image = png(4);
    let sse = image_stream(&image);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(sse.clone(), "text/event-stream"))
        .mount(&server)
        .await;
    for opt_in in [false, true] {
        let (dir, takes) = setup();
        let d = dir.path();
        let mut body = message("draw");
        body["stream"] = json!(true);
        let script = post_json(d, "r", &body);
        let extra: &[&str] = if opt_in {
            &["--allow-unscanned", "image/*"]
        } else {
            &[]
        };
        let (out, err) = record(&takes, &server.uri(), extra, &script);
        assert_eq!(out.status.code(), Some(0), "{err}");
        assert_eq!(read(&d.join("r")), sse, "the client gets the real stream");

        let text = read(&takes.join("_main.take"));
        assert!(!text.contains(&BASE64.encode(&image)[..40]), "{text}");
        let lines = take_lines(&takes.join("_main.take"));
        let events = records(&lines, "event");
        assert_eq!(events.len(), 3);
        let source = &events[1]["data"]["content_block"]["source"];
        assert_eq!(source["bytes"], image.len(), "{source}");
        let footer = records(&lines, "footer")[0];

        std::fs::remove_file(d.join("r")).unwrap();
        let (out, err) = replay(&takes, &script);
        if opt_in {
            assert!(source["blob"].is_string(), "{source}");
            assert_eq!(blob_files(&takes).len(), 1);
            assert_eq!(footer["unscanned"][0]["record"], "event", "{footer}");
            assert_eq!(out.status.code(), Some(0), "{err}");
            assert_eq!(read(&d.join("r")), sse);
            let (out, text) = check(&takes);
            assert_eq!(out.status.code(), Some(0), "{text}");
            std::fs::remove_file(&blob_files(&takes)[0]).unwrap();
            let (out, text) = check(&takes);
            assert_eq!(out.status.code(), Some(1), "{text}");
            assert!(text.contains("is missing"), "{text}");
            let (out, err) = replay(&takes, &script);
            assert_eq!(out.status.code(), Some(2), "{err}");
        } else {
            assert!(source["withheld"].is_string(), "{source}");
            assert!(blob_files(&takes).is_empty());
            assert_eq!(out.status.code(), Some(1), "{err}");
            assert_eq!(read(&d.join("r.s")), "502");
            assert!(read(&d.join("r")).contains("retake_withheld"));
            assert!(err.contains("1 withheld"), "{err}");
        }
    }
}

/// ADR 0009 item 10: a body that decodes past the limit is not decoded; it is withheld,
/// and the client gets it as the provider sent it.
#[tokio::test(flavor = "multi_thread")]
async fn a_body_that_decodes_past_the_limit_is_withheld() {
    let (dir, takes) = setup();
    let d = dir.path();
    let server = MockServer::start().await;
    let packed = gzip(&vec![b' '; DECODED_LIMIT + 1]);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-encoding", "gzip")
                .set_body_raw(packed.clone(), "application/json"),
        )
        .mount(&server)
        .await;
    let script = post_json(d, "r", &message("hi"));
    let (_, err) = record(&takes, &server.uri(), &[], &script);
    assert!(err.contains("cannot decode"), "{err}");
    assert_eq!(std::fs::read(d.join("r")).unwrap(), packed);
    assert!(
        read(&d.join("r.h"))
            .to_lowercase()
            .contains("content-encoding: gzip")
    );
    let lines = take_lines(&takes.join("_main.take"));
    let response = records(&lines, "response")[0];
    assert!(response["body_withheld"].is_object(), "{response}");
}

fn stream_mock(status: u16, encodings: &[&str], body: Vec<u8>) -> ResponseTemplate {
    let mut template = ResponseTemplate::new(status);
    for encoding in encodings {
        template = template.append_header("content-encoding", *encoding);
    }
    template.set_body_raw(body, "text/event-stream")
}

async fn record_one_stream(template: ResponseTemplate) -> (tempfile::TempDir, PathBuf, String) {
    let (dir, takes) = setup();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(template)
        .mount(&server)
        .await;
    let script = post_json(dir.path(), "r", &message("hi"));
    let (_, err) = record(&takes, &server.uri(), &["--allow-errors"], &script);
    (dir, takes, err)
}

/// ADR 0009 item 10: a stream that decodes past the limit is cut off as an upstream error.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_decodes_past_the_limit_is_an_upstream_error() {
    let packed = zstd(&vec![b' '; DECODED_LIMIT + 1]);
    let (_dir, takes, err) = record_one_stream(stream_mock(200, &["zstd"], packed)).await;
    let lines = take_lines(&takes.join("_main.take"));
    let ends = records(&lines, "stream_end");
    assert_eq!(ends.len(), 1, "{err}");
    assert_eq!(ends[0]["outcome"], "upstream_error", "{err}");
}

/// ADR 0004 item 1: an event longer than the limit cuts the stream off as an upstream
/// error.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_past_the_limit_is_an_upstream_error() {
    let mut body = b"data: ".to_vec();
    body.resize(EVENT_LIMIT + 1, b'a');
    body.extend(b"\n\n");
    let (_dir, takes, err) = record_one_stream(stream_mock(200, &[], body)).await;
    let lines = take_lines(&takes.join("_main.take"));
    assert!(records(&lines, "event").is_empty(), "{err}");
    let ends = records(&lines, "stream_end");
    assert_eq!(ends.len(), 1, "{err}");
    assert_eq!(ends[0]["outcome"], "upstream_error", "{err}");
}

/// ADR 0005 item 9: two `content-encoding` lines are layered encodings, which Retake does
/// not decode; the body stays compressed and is withheld, never stored as a blob.
#[tokio::test(flavor = "multi_thread")]
async fn layered_encoding_lines_are_not_decoded() {
    let (dir, takes) = setup();
    let d = dir.path();
    let server = MockServer::start().await;
    let packed = gzip(&gzip(&png(1)));
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .append_header("content-encoding", "gzip")
                .append_header("content-encoding", "gzip")
                .set_body_raw(packed.clone(), "image/png"),
        )
        .mount(&server)
        .await;
    let script = post_json(d, "r", &message("hi"));
    let (_, err) = record(
        &takes,
        &server.uri(),
        &["--allow-unscanned", "image/png"],
        &script,
    );
    assert_eq!(std::fs::read(d.join("r")).unwrap(), packed);
    let lines = take_lines(&takes.join("_main.take"));
    let response = records(&lines, "response")[0];
    assert!(response["body_withheld"].is_object(), "{err}\n{response}");
    assert!(blob_files(&takes).is_empty());
}

/// ADR 0009 item 10: a stream with layered or mixed `content-encoding` lines is not
/// decoded or recorded; the client gets it as sent, with its `content-encoding`.
#[tokio::test(flavor = "multi_thread")]
async fn streams_with_several_encoding_lines_are_not_recorded() {
    let sse = "event: ping\ndata: {\"type\":\"ping\"}\n\n".repeat(20);
    for encodings in [["gzip", "gzip"], ["identity", "gzip"]] {
        let packed = if encodings[0] == "gzip" {
            gzip(&gzip(sse.as_bytes()))
        } else {
            gzip(sse.as_bytes())
        };
        let (dir, takes, err) =
            record_one_stream(stream_mock(200, &encodings, packed.clone())).await;
        assert_eq!(
            std::fs::read(dir.path().join("r")).unwrap(),
            packed,
            "{encodings:?}"
        );
        let headers = read(&dir.path().join("r.h")).to_lowercase();
        assert!(
            headers.contains("content-encoding"),
            "{encodings:?}: {headers}"
        );
        assert!(err.contains("not recording"), "{encodings:?}: {err}");
        let lines = take_lines(&takes.join("_main.take"));
        assert!(records(&lines, "response").is_empty(), "{encodings:?}");
    }
}
