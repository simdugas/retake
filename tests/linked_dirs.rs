//! Symbolic links to directories inside a takes directory (ADR 0003 item 10).
#![cfg(unix)]

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const REFUSED: &str = "is a symbolic link; Retake does not follow links in a takes directory";

const ESCAPE: &str = "x\u{1b}]0;X\u{7}\u{202e}";
const ESCAPED: &str = "x\\x1b]0;X\\x07\\u{202e}";

const PRELUDE: &str = r#"set -u
ctl() {
  curl -sS --noproxy '*' -o "$1.json" -w '%{http_code}' -X POST "$RETAKE_URL$2" \
    -H "authorization: Bearer $RETAKE_TOKEN" -H 'content-type: application/json' \
    --data-binary "$3" > "$1.status"
}
ask() {
  curl -sS --noproxy '*' -o reply.json -w '%{http_code}' -X POST \
    "$ANTHROPIC_BASE_URL/v1/messages" -H 'x-api-key: sk-test' -H "x-retake-test: $1" \
    -H 'anthropic-version: 2023-06-01' -H 'content-type: application/json' \
    --data-binary @body.json > reply.status
}
curl -sS --noproxy '*' -o hello.json "$RETAKE_URL/_retake/hello" \
  -H "authorization: Bearer $RETAKE_TOKEN"
"#;

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    /// An empty `takes/`, and `outside/` with a file a recording could replace.
    fn new() -> Project {
        let dir = tempfile::tempdir().unwrap();
        let p = Project { dir };
        p.write("takes/.keep", "");
        p.write("outside/test_a.take", &take("t::a"));
        p.write("outside/test_a.take.partial", "precious");
        p.write("body.json", &request().to_string());
        p
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn link(&self, target: &str, name: &str) {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(target, path).unwrap();
    }

    fn retake(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_retake"));
        for var in [
            "RETAKE_ASSUME_YES",
            "RETAKE_TAKES_DIR",
            "RETAKE_RECORD_ANTHROPIC_URL",
            "RETAKE_CONFIG",
            "RETAKE_ALLOW_UNSCANNED",
            "RETAKE_FAIL_ON_STALE",
            "ANTHROPIC_BASE_URL",
        ] {
            cmd.env_remove(var);
        }
        let out = cmd
            .current_dir(self.dir.path())
            .stdin(Stdio::null())
            .args(args)
            .output()
            .unwrap();
        eprintln!("--- {args:?}: {}\n{}", out.status, text(&out));
        out
    }

    /// One test, `id`, with the take name `name` if given.
    fn test(&self, args: &[&str], id: &str, name: Option<&str>) -> Output {
        let begin = json!({"id": id, "cassette_name": name});
        let end = json!({"id": id, "outcome": "passed"});
        self.write(
            "run.sh",
            &format!(
                "{PRELUDE}ctl begin /_retake/v1/test/begin '{begin}'\nask '{id}'\n\
                 ctl end /_retake/v1/test/end '{end}'\ntest \"$(cat reply.status)\" = 200\n"
            ),
        );
        let args: Vec<_> = args.iter().copied().chain(["--", "sh", "run.sh"]).collect();
        self.retake(&args)
    }

    fn record(&self, upstream: &MockServer, takes: &str, id: &str, name: Option<&str>) -> Output {
        let uri = upstream.uri();
        let args = [
            "record",
            "--yes",
            "--takes-dir",
            takes,
            "--record-anthropic-url",
            &uri,
            "--allow-unscanned",
            "image/*",
        ];
        self.test(&args, id, name)
    }

    fn replay(&self, takes: &str, id: &str, name: Option<&str>) -> Output {
        self.test(&["replay", "--takes-dir", takes], id, name)
    }

    fn begin(&self) -> (String, String) {
        let status = std::fs::read_to_string(self.path("begin.status")).unwrap();
        let body = std::fs::read(self.path("begin.json")).unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        (status, body.to_string())
    }

    /// Every file under `dir`, with its content.
    fn files(&self, dir: &str) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut found = BTreeMap::new();
        let mut dirs = vec![self.path(dir)];
        while let Some(d) = dirs.pop() {
            for entry in std::fs::read_dir(d).unwrap() {
                let entry = entry.unwrap();
                let kind = entry.file_type().unwrap();
                if kind.is_dir() {
                    dirs.push(entry.path());
                } else if kind.is_file() {
                    found.insert(entry.path(), std::fs::read(entry.path()).unwrap());
                }
            }
        }
        found
    }
}

fn text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
}

fn take(test_id: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    [
        json!({"type": "header", "format": 1, "test_id": test_id, "retake_version": version,
            "recorded_at": "2026-12-01T00:00:00.000Z"}),
        json!({"type": "request", "exchange": 0, "provider": "anthropic", "method": "POST",
            "path": "/v1/messages", "headers": [["content-type", "application/json"]],
            "body": {"model": "m", "max_tokens": 8,
                "messages": [{"role": "user", "content": "hi"}]}}),
        json!({"type": "response", "exchange": 0, "status": 200,
            "headers": [["content-type", "application/json"]], "body": {"content": []}}),
        json!({"type": "footer", "outcome": "passed"}),
    ]
    .iter()
    .map(|v| format!("{v}\n"))
    .collect()
}

fn request() -> Value {
    json!({"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": "hi"}]})
}

fn image_request() -> Value {
    let mut body = request();
    body["messages"][0]["content"] = json!([{"type": "image", "source":
        {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgoAAAANSUhEUgAA"}}]);
    body
}

async fn upstream() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"content": []})))
        .mount(&server)
        .await;
    server
}

/// A test ID, its explicit take name, and the directory of its take to make a link.
const CASES: [(&str, Option<&str>, &str); 3] = [
    ("tests/test_a", None, "takes/tests"),
    ("a/b/test_a", None, "takes/a/b"),
    ("t::named", Some("custom/test_a"), "takes/custom"),
];

/// Where a link at `takes/<...>` leads: outside, nowhere, to itself, and to its parent.
fn targets(p: &Project) -> Vec<String> {
    let outside = p.path("outside").display().to_string();
    vec![outside, "nowhere".into(), "LOOP".into(), ".".into()]
}

fn linked(target: &str, name: &str) -> Project {
    let p = Project::new();
    let own = Path::new(name).file_name().unwrap().to_str().unwrap();
    let outside = p.path("outside").display().to_string();
    p.link(
        match target {
            "LOOP" => own,
            "." | "nowhere" => target,
            _ => &outside,
        },
        name,
    );
    p
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recording_never_writes_through_a_linked_directory() {
    let server = upstream().await;
    for (id, name, dir) in CASES {
        let id = if name.is_none() {
            format!("{}::test_a", id.strip_suffix("/test_a").unwrap())
        } else {
            id.to_owned()
        };
        for target in targets(&Project::new()) {
            let p = linked(&target, dir);
            let before = (p.files("outside"), p.files("takes"));
            let out = p.record(&server, "takes", &id, name);
            assert!(!out.status.success());
            let (status, message) = p.begin();
            assert_eq!(status, "409", "{dir} -> {target}: {message}");
            assert!(message.contains(&format!("{dir} {REFUSED}")), "{message}");
            assert_eq!(message.matches(dir).count(), 1, "{message}");
            assert_eq!(before.0, p.files("outside"), "{dir} -> {target}");
            let mut takes = p.files("takes");
            takes.retain(|f, _| f.parent() != Some(&p.path("takes")));
            let mut before = before.1;
            before.retain(|f, _| f.parent() != Some(&p.path("takes")));
            assert_eq!(before, takes, "{dir} -> {target}");
            assert!(std::fs::symlink_metadata(p.path(dir)).unwrap().is_symlink());
        }
    }
}

#[test]
fn replay_never_reads_through_a_linked_directory() {
    for target in targets(&Project::new()) {
        let p = linked(&target, "takes/custom");
        let out = p.replay("takes", "t::a", Some("custom/test_a"));
        assert!(!out.status.success());
        let (status, message) = p.begin();
        assert_eq!(status, "409", "{target}: {message}");
        assert!(
            message.contains(&format!("takes/custom {REFUSED}")),
            "{message}"
        );
        assert_eq!(message.matches("takes/custom").count(), 1, "{message}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recording_never_writes_blobs_through_a_linked_directory() {
    let server = upstream().await;
    let whole = Project::new();
    whole.write("body.json", &image_request().to_string());
    let out = whole.record(&server, "takes", "t::a", Some("test_a"));
    assert!(out.status.success());
    assert!(
        whole
            .replay("takes", "t::a", Some("test_a"))
            .status
            .success()
    );
    let blobs = whole.files("takes/_blobs");
    assert_eq!(blobs.len(), 1);

    for target in targets(&Project::new()) {
        for present in [false, true] {
            let p = linked(&target, "takes/_blobs");
            p.write("body.json", &image_request().to_string());
            if present {
                for (path, data) in &blobs {
                    let name = path.file_name().unwrap().to_str().unwrap();
                    std::fs::write(p.path("outside").join(name), data).unwrap();
                }
            }
            let before = p.files("outside");
            let out = p.record(&server, "takes", "t::a", Some("test_a"));
            assert!(!out.status.success(), "{target}");
            let err = text(&out);
            assert!(
                err.contains(&format!("takes/_blobs {REFUSED}")),
                "{target}: {err}"
            );
            assert_eq!(before, p.files("outside"), "{target}");
            assert!(!p.path("takes/test_a.take").exists(), "{target}");
            let stray: Vec<_> = p
                .files("takes")
                .into_keys()
                .filter(|f| f.to_string_lossy().contains("sha256"))
                .collect();
            assert!(stray.is_empty(), "{target}: {stray:?}");

            let recorded = std::fs::read_to_string(whole.path("takes/test_a.take")).unwrap();
            p.write("takes/test_a.take", &recorded);
            assert!(!p.replay("takes", "t::a", Some("test_a")).status.success());
            let (status, message) = p.begin();
            assert_eq!(status, "409", "{target}: {message}");
            assert!(
                message.contains(&format!("takes/_blobs {REFUSED}")),
                "{message}"
            );
            assert_eq!(message.matches("_blobs").count(), 1, "{message}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_linked_takes_directory_still_works() {
    let server = upstream().await;
    let p = Project::new();
    p.write("body.json", &image_request().to_string());
    p.link("../outside", "nested/real-parent");
    p.link("outside/real", "takes-link");
    std::fs::create_dir(p.path("outside/real")).unwrap();
    let absolute = p.path("takes-link").display().to_string();
    for takes in [
        "takes-link",
        "takes-link/",
        "./takes-link",
        "nested/../takes-link",
        "nested/real-parent/real",
        &absolute,
        &format!("{absolute}/"),
    ] {
        let out = p.record(&server, takes, "t.py::a", None);
        assert!(out.status.success(), "{takes}");
        assert!(p.path("outside/real/t.py/a.take").is_file(), "{takes}");
        assert_eq!(p.files("outside/real/_blobs").len(), 1, "{takes}");
        assert!(p.replay(takes, "t.py::a", None).status.success(), "{takes}");
        for command in ["check", "ls", "show", "upgrade", "clean", "finalize"] {
            let out = p.retake(&[command, "--takes-dir", takes]);
            assert_eq!(out.status.code(), Some(0), "{command} {takes}");
        }
        std::fs::remove_dir_all(p.path("outside/real/t.py")).unwrap();
        std::fs::remove_dir_all(p.path("outside/real/_blobs")).unwrap();
    }
}

/// `takes/good.take`, and links that lead to a directory or nowhere.
fn many_links() -> (Project, Vec<String>) {
    let p = Project::new();
    p.write("takes/good.take", &take("t::good"));
    p.link("../outside", "takes/_blobs");
    p.link("../../outside", "takes/a/_blobs");
    p.link("..", "takes/a/cycle");
    p.link("loop", "takes/loop");
    p.link("nowhere", "takes/dangling");
    p.link("../outside", &format!("takes/{ESCAPE}"));
    p.link("good.take", "takes/a-file-nothing-reads");
    let names = [
        "takes/_blobs",
        "takes/a/_blobs",
        "takes/a/cycle",
        "takes/dangling",
        "takes/loop",
    ];
    let mut names: Vec<_> = names.map(str::to_owned).into();
    names.push(format!("takes/{ESCAPE}"));
    (p, names)
}

#[test]
fn check_fails_on_a_linked_directory() {
    let (p, names) = many_links();
    let out = p.retake(&["check", "--takes-dir", "takes", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let violations = retake::schema::violations(retake::schema::check_v1(), &report);
    assert!(violations.is_empty(), "{violations:?}");
    let found: Vec<_> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            assert_eq!(
                (&f["severity"], &f["kind"], &f["message"]),
                (
                    &json!("error"),
                    &json!("unreadable"),
                    &json!(format!("it {REFUSED}"))
                ),
            );
            f["path"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(found, names);

    let out = p.retake(&["check", "--takes-dir", "takes"]);
    assert_eq!(out.status.code(), Some(1));
    let line = format!("takes/{ESCAPED}: error: unreadable: it {REFUSED}\n");
    assert!(text(&out).contains(&line));
}

#[test]
fn the_other_commands_name_each_linked_directory() {
    let (p, names) = many_links();
    let before = p.files("outside");
    for (args, code) in [
        (&["ls"][..], 0),
        (&["show"][..], 0),
        (&["show", "t::good"][..], 0),
        (&["show", "no-such-take"][..], 1),
        (&["upgrade"][..], 1),
        (&["clean"][..], 2),
        (&["clean", "--dry-run"][..], 2),
        (&["reap", "--dry-run"][..], 0),
        (&["finalize"][..], 0),
    ] {
        let args: Vec<_> = args
            .iter()
            .copied()
            .chain(["--takes-dir", "takes"])
            .collect();
        let out = p.retake(&args);
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        for name in &names {
            let name = name.replace(ESCAPE, ESCAPED);
            let reported = format!("{name} {REFUSED}");
            assert_eq!(err.matches(&reported).count(), 1, "{args:?} {name}\n{err}");
        }
        assert!(!err.contains('\u{1b}'), "{args:?}: {err:?}");
    }
    assert_eq!(before, p.files("outside"));
}

#[test]
fn show_refuses_a_take_named_through_a_linked_directory() {
    let p = Project::new();
    p.link("../outside", "takes/linked");
    p.link("takes", "takes-link");
    for takes in ["takes", "./takes/", "takes-link"] {
        for arg in [
            "linked/test_a.take".to_owned(),
            "linked/test_a".to_owned(),
            "takes/linked/test_a.take".to_owned(),
            "./takes/linked/test_a.take".to_owned(),
            "takes-link/linked/test_a.take".to_owned(),
            p.path("takes/linked/test_a.take").display().to_string(),
        ] {
            let out = p.retake(&["show", "--takes-dir", takes, &arg]);
            assert_eq!(out.status.code(), Some(1), "{takes} {arg}");
            assert!(out.stdout.is_empty());
            assert!(text(&out).contains(REFUSED));
        }
        let out = p.retake(&["show", "--takes-dir", takes, "outside/test_a.take"]);
        assert_eq!(out.status.code(), Some(0), "a take in no takes directory");
    }
}

#[test]
fn upgrade_reports_linked_takes_and_fails() {
    let p = Project::new();
    p.write("takes/good.take", &take("t::good"));
    p.link("../outside/test_a.take", "takes/outside.take");
    p.link("good.take", "takes/inside.take");
    p.link("nowhere", "takes/dangling.take");
    p.link("/dev/zero", "takes/endless.take");
    p.link("../outside", "takes/directory.take");
    p.link("nowhere", &format!("takes/{ESCAPE}.take"));
    let before = (p.files("takes"), p.files("outside"));
    let out = p.retake(&["upgrade", "--takes-dir", "takes"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out);
    for name in [
        "outside",
        "inside",
        "dangling",
        "endless",
        "directory",
        ESCAPED,
    ] {
        let line = format!("retake: takes/{name}.take: it {REFUSED}\n");
        assert_eq!(err.matches(&line).count(), 1, "{line:?}\n{err}");
    }
    assert!(
        err.contains("0 take(s) upgraded, 1 already in format 1, 6 not upgraded"),
        "{err}"
    );
    assert_eq!(before, (p.files("takes"), p.files("outside")));
}

#[test]
fn clean_removes_linked_leftovers_and_never_their_targets() {
    let p = Project::new();
    let names = [
        "takes/a.take.partial",
        "takes/dir.take.partial",
        "takes/t/b.take.partial",
        "takes/t/c.take.partial.refusing",
        "takes/t/d.take.partial.completing",
    ];
    p.write("outside/test_a.take.partial", &take_creating("file_1"));
    p.link("../outside/test_a.take.partial", names[0]);
    p.link("../outside", names[1]);
    p.link("nowhere", names[2]);
    p.link("/dev/zero", names[3]);
    p.link("nowhere", names[4]);
    let outside = p.files("outside");
    let there = |name: &str| std::fs::symlink_metadata(p.path(name)).is_ok();

    let out = p.retake(&["clean", "--dry-run", "--takes-dir", "takes"]);
    assert_eq!(out.status.code(), Some(0));
    let err = text(&out);
    for name in names {
        assert!(
            err.contains(&format!("retake: would remove {name}\n")),
            "{err}"
        );
        assert!(there(name));
    }

    let out = p.retake(&["clean", "--takes-dir", "takes"]);
    assert_eq!(out.status.code(), Some(0));
    let err = text(&out);
    for name in names {
        assert!(err.contains(&format!("retake: removed {name}\n")), "{err}");
        assert!(!there(name));
    }
    assert!(err.contains("removed 5 leftover .partial file(s)"), "{err}");
    assert_eq!(outside, p.files("outside"));
    assert!(!there("takes/_resource.take"));

    let out = p.retake(&["clean", "--takes-dir", "takes"]);
    assert!(text(&out).contains("no leftover .partial files in takes"));
}

#[test]
fn clean_keeps_every_blob_while_a_directory_is_linked() {
    let p = Project::new();
    let blob = format!("takes/_blobs/sha256-{}.png", "a".repeat(64));
    p.write(&blob, "x");
    p.link("../outside", "takes/linked");
    let out = p.retake(&["clean", "--takes-dir", "takes"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(p.path(&blob).exists());
    assert!(!text(&out).contains("no leftover"), "{}", text(&out));
    assert!(p.path("outside/test_a.take.partial").exists());
}

const BLOB: &str = "iVBORw0KGgoAAAANSUhEUgAA";

/// A blob at `takes/_blobs/`, its path, and a take that refers to it.
fn blob(p: &Project) -> (String, String) {
    let r = retake::take::blobs::BlobRef::of(BLOB.as_bytes(), "image/png");
    let path = format!("takes/_blobs/{}", r.file_name());
    p.write(&path, BLOB);
    let response = json!({"type": "response", "exchange": 0, "status": 200, "headers": [],
        "body_blob": r.to_json()});
    let lines: Vec<String> = take("t::a")
        .lines()
        .map(|l| match l.contains("\"type\":\"response\"") {
            true => format!("{response}\n"),
            false => format!("{l}\n"),
        })
        .collect();
    (path, lines.concat())
}

fn take_creating(id: &str) -> String {
    let resource = json!({"type": "resource", "exchange": 0, "provider": "anthropic",
        "kind": "file", "id": id, "action": "created"});
    let mut lines: Vec<String> = take("t::a").lines().map(str::to_owned).collect();
    lines.insert(lines.len() - 1, resource.to_string());
    lines.join("\n") + "\n"
}

fn there(p: &Project, name: &str) -> bool {
    std::fs::symlink_metadata(p.path(name)).is_ok()
}

#[test]
fn clean_keeps_every_blob_while_a_take_is_linked() {
    for (target, name) in [
        ("../outside/uses_blob.take", "linked.take".to_owned()),
        (
            "../../outside/uses_blob.take",
            "t.py/linked.take".to_owned(),
        ),
        ("../outside", "directory.take".to_owned()),
        ("nowhere", "dangling.take".to_owned()),
        ("linked.take", "linked.take".to_owned()),
        ("nowhere", "compressed.take.zst".to_owned()),
        ("/dev/zero", "endless.take".to_owned()),
        ("../outside/uses_blob.take", "t/_resource.take".to_owned()),
        ("nowhere", format!("{ESCAPE}.take")),
    ] {
        let p = Project::new();
        let (blob, take) = blob(&p);
        p.write("outside/uses_blob.take", &take);
        p.link(target, &format!("takes/{name}"));
        p.write("takes/left.take.partial", "x");
        p.write("takes/left.take.partial.refusing", "x");
        let outside = p.files("outside");
        for (dry_run, verb) in [(true, "would remove"), (false, "removed")] {
            let mut args = vec!["clean", "--takes-dir", "takes"];
            args.extend(dry_run.then_some("--dry-run"));
            let out = p.retake(&args);
            assert_eq!(out.status.code(), Some(2), "{name} {args:?}");
            let err = text(&out);
            let reported = format!("takes/{} {REFUSED}", name.replace(ESCAPE, ESCAPED));
            assert_eq!(err.matches(&reported).count(), 1, "{reported}: {err}");
            assert!(err.contains("no blobs"), "{err}");
            assert!(err.contains(&format!("{verb} takes/left.take.partial\n")));
            assert!(err.contains(&format!("{verb} 2 leftover")), "{err}");
            assert!(!err.contains('\u{1b}'), "{err:?}");
            assert!(there(&p, &blob), "{name} {args:?}");
            assert!(there(&p, &format!("takes/{name}")));
            assert_eq!(there(&p, "takes/left.take.partial"), dry_run);
            assert_eq!(there(&p, "takes/left.take.partial.refusing"), dry_run);
        }
        assert_eq!(outside, p.files("outside"));

        std::fs::remove_file(p.path(&format!("takes/{name}"))).unwrap();
        let out = p.retake(&["clean", "--takes-dir", "takes"]);
        assert_eq!(out.status.code(), Some(0), "{name}");
        assert!(!there(&p, &blob), "{name}");
    }
}

#[test]
fn clean_says_what_is_linked_when_nothing_is_left_over() {
    let p = Project::new();
    p.link("nowhere", "takes/a.take");
    p.link("../outside", "takes/b");
    for args in [&["clean"][..], &["clean", "--dry-run"]] {
        let args: Vec<_> = args
            .iter()
            .copied()
            .chain(["--takes-dir", "takes"])
            .collect();
        let out = p.retake(&args);
        assert_eq!(out.status.code(), Some(2));
        let err = text(&out);
        for name in ["a.take", "b"] {
            assert!(err.contains(&format!("takes/{name} {REFUSED}\n")), "{err}");
        }
        assert!(!err.contains("no leftover"), "{err}");
    }
}

#[test]
fn clean_removes_a_blob_only_a_leftover_uses_linked_or_not() {
    for linked in [false, true] {
        let p = Project::new();
        let (blob, take) = blob(&p);
        if linked {
            p.write("outside/a.take.partial", &take);
            p.link("../outside/a.take.partial", "takes/a.take.partial");
            p.link("nowhere", "takes/b.take.partial.refusing");
            p.link("nowhere", "takes/_resource.take");
        } else {
            p.write("takes/a.take.partial", &take);
            p.write("takes/b.take.partial.refusing", &take);
        }
        let outside = p.files("outside");
        for dry_run in [true, false] {
            let mut args = vec!["clean", "--takes-dir", "takes"];
            args.extend(dry_run.then_some("--dry-run"));
            assert_eq!(p.retake(&args).status.code(), Some(0), "{linked} {args:?}");
            assert_eq!(there(&p, &blob), dry_run, "{linked}");
            assert_eq!(there(&p, "takes/a.take.partial"), dry_run, "{linked}");
        }
        assert_eq!(outside, p.files("outside"));
        assert_eq!(there(&p, "takes/_resource.take"), linked);
    }
}

#[test]
fn clean_keeps_a_leftover_whose_resources_a_linked_resource_take_cannot_hold() {
    for target in ["../outside/victim", "nowhere"] {
        let p = Project::new();
        p.write("outside/victim", "precious");
        p.link(target, "takes/_resource.take");
        p.write("takes/a.take.partial", &take_creating("file_1"));
        let before = (p.files("takes"), p.files("outside"));
        for args in [&["clean", "--dry-run"][..], &["clean"]] {
            let args: Vec<_> = args
                .iter()
                .copied()
                .chain(["--takes-dir", "takes"])
                .collect();
            let out = p.retake(&args);
            assert_eq!(out.status.code(), Some(2), "{args:?}");
            let err = text(&out);
            assert!(
                err.contains("not removing takes/a.take.partial: cannot save its resources"),
                "{err}"
            );
            assert!(err.contains("symbolic link"), "{err}");
            assert_eq!(before, (p.files("takes"), p.files("outside")));
        }
    }
}

#[test]
fn a_clean_dry_run_says_which_resources_it_would_save() {
    let p = Project::new();
    p.write("takes/a.take.partial", &take_creating("file_1"));
    for (args, saved) in [
        (&["clean", "--dry-run"][..], "would save"),
        (&["clean"], "saved"),
    ] {
        let args: Vec<_> = args
            .iter()
            .copied()
            .chain(["--takes-dir", "takes"])
            .collect();
        let out = p.retake(&args);
        assert_eq!(out.status.code(), Some(0));
        let line = format!(
            "retake: {saved} 1 resource record(s) of takes/a.take.partial to takes/_resource.take\n"
        );
        assert!(text(&out).contains(&line), "{}", text(&out));
        assert_eq!(there(&p, "takes/_resource.take"), saved == "saved");
    }
}

#[test]
fn reap_names_each_linked_take() {
    let p = Project::new();
    p.write("outside/uploads.take", &take_creating("file_outside"));
    p.link("../outside/uploads.take", "takes/outside.take");
    p.link("../../outside/uploads.take", "takes/t/nested.take");
    p.link("nowhere", "takes/dangling.take");
    p.link("../outside", "takes/directory.take");
    p.link("/dev/zero", "takes/endless.take");
    p.link("nowhere", "takes/compressed.take.zst");
    p.link("nowhere", &format!("takes/{ESCAPE}.take"));
    let outside = p.files("outside");
    let names = [
        "outside.take",
        "t/nested.take",
        "dangling.take",
        "directory.take",
        "endless.take",
        "compressed.take.zst",
        &format!("{ESCAPED}.take"),
    ];
    for resource in [false, true] {
        if resource {
            p.write("takes/uploads.take", &take_creating("file_inside"));
        }
        for args in [&["reap", "--dry-run"][..], &["reap"]] {
            let args: Vec<_> = args
                .iter()
                .copied()
                .chain(["--takes-dir", "takes"])
                .collect();
            let out = p.retake(&args);
            let refused = resource && !args.contains(&"--dry-run");
            let code = if refused { 2 } else { 0 };
            assert_eq!(out.status.code(), Some(code), "{args:?}");
            let err = text(&out);
            for name in names {
                let line = format!(
                    "retake: warning: takes/{name} {REFUSED}; the resources in it are not listed\n"
                );
                assert_eq!(err.matches(&line).count(), 1, "{line}\n{err}");
            }
            assert_eq!(err.contains("file_inside"), resource, "{err}");
            assert!(!err.contains("file_outside"), "{err}");
            assert!(!err.contains('\u{1b}'), "{err:?}");
        }
    }
    assert_eq!(outside, p.files("outside"));
}

#[test]
fn reap_refuses_a_linked_resource_take_wherever_it_leads() {
    for target in ["../outside/uploads.take", "../outside", "nowhere"] {
        let p = Project::new();
        p.write("outside/uploads.take", &take_creating("file_outside"));
        p.write("takes/uploads.take", &take_creating("file_inside"));
        p.link(target, "takes/_resource.take");
        let outside = p.files("outside");
        for args in [&["reap", "--dry-run"][..], &["reap", "--yes"]] {
            let args: Vec<_> = args
                .iter()
                .copied()
                .chain(["--takes-dir", "takes"])
                .collect();
            let out = p.retake(&args);
            assert_eq!(out.status.code(), Some(2), "{target} {args:?}");
            let err = text(&out);
            assert!(err.contains("takes/_resource.take"), "{err}");
            assert!(err.contains("symbolic link"), "{err}");
            assert!(there(&p, "takes/_resource.take"));
        }
        assert_eq!(outside, p.files("outside"));
    }
}

#[test]
fn finalize_names_each_linked_partial() {
    let whole = take("_session");
    let crashed = whole.trim_end().rsplit_once('\n').unwrap().0.to_owned() + "\n";
    for session in [false, true] {
        let p = Project::new();
        p.write("outside/b.take.partial", &take("t::b"));
        p.link("../outside/b.take.partial", "takes/b.take.partial");
        p.link("nowhere", "takes/t/c.take.partial");
        p.link("nowhere", &format!("takes/{ESCAPE}.take.partial"));
        let names = [
            "b.take.partial".to_owned(),
            "t/c.take.partial".to_owned(),
            format!("{ESCAPED}.take.partial"),
        ];
        if session {
            p.write("takes/_session.take.partial", &crashed);
        }
        let outside = p.files("outside");
        let out = p.retake(&["finalize", "--takes-dir", "takes"]);
        assert_eq!(out.status.code(), Some(0), "{session}");
        let err = text(&out);
        for name in names {
            let line = format!("retake: warning: takes/{name} {REFUSED}; it is not finalized\n");
            assert_eq!(err.matches(&line).count(), 1, "{line}\n{err}");
        }
        assert!(!err.contains('\u{1b}'), "{err:?}");
        assert!(!there(&p, "takes/b.take"));
        assert_eq!(there(&p, "takes/_session.take"), session);
        assert_eq!(outside, p.files("outside"));
    }
}

#[test]
fn finalize_refuses_a_linked_session_partial() {
    let p = Project::new();
    p.write("outside/session", &take("_session"));
    p.link("../outside/session", "takes/_session.take.partial");
    let outside = p.files("outside");
    let out = p.retake(&["finalize", "--takes-dir", "takes"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out).contains("_session.take.partial"));
    assert!(text(&out).contains("symbolic link"));
    assert_eq!(outside, p.files("outside"));
}

#[test]
fn finalize_says_that_a_dependents_partial_is_linked() {
    let p = Project::new();
    let id = "file_011CNha8iCJcU1wXNR6q4V8w";
    let session = take("_session").replace("\"content\":[]", &format!("\"id\":\"{id}\""));
    let dependent = take("t::a").replace("\"content\":\"hi\"", &format!("\"content\":\"{id}\""));
    p.write("takes/_session.take", &session);
    p.write("takes/_session.take.partial", &session);
    p.write("takes/a.take", &dependent);
    p.write("outside/a.take.partial", &dependent);
    p.link("../outside/a.take.partial", "takes/a.take.partial");
    let out = p.retake(&["finalize", "--takes-dir", "takes"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out);
    assert!(
        err.contains("t::a (a.take): .partial is a symbolic link"),
        "{err}"
    );
    assert!(there(&p, "takes/_session.take.partial"));
}

/// What a link in a take's place leads to: a take, nothing, a directory, and itself.
const TAKE_TARGETS: [&str; 4] = ["../outside/uploads.take", "nowhere", "../outside", "LOOP"];

fn linked_take(target: &str, name: &str) -> Project {
    let p = Project::new();
    p.write("outside/uploads.take", &take_creating("file_outside"));
    p.link(
        if target == "LOOP" { name } else { target },
        &format!("takes/{name}"),
    );
    p
}

async fn upstream_requests(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recording_never_replaces_a_linked_take() {
    let server = upstream().await;
    for target in TAKE_TARGETS {
        let p = linked_take(target, "test_a.take");
        let before = (p.files("takes"), p.files("outside"));
        let out = p.record(&server, "takes", "t::a", Some("test_a"));
        assert!(!out.status.success(), "{target}");
        let (status, message) = p.begin();
        assert_eq!(status, "409", "{target}: {message}");
        assert!(message.contains("takes/test_a.take: "), "{message}");
        assert!(message.contains("it is a symbolic link"), "{message}");
        let link = p.path("takes/test_a.take");
        assert!(std::fs::symlink_metadata(link).unwrap().is_symlink());
        let mut takes = p.files("takes");
        takes.remove(&p.path("takes/_main.take"));
        assert_eq!(before, (takes, p.files("outside")), "{target}");
    }
    assert_eq!(upstream_requests(&server).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recording_refuses_a_linked_main_take_before_the_command_runs() {
    let server = upstream().await;
    let uri = server.uri();
    for target in TAKE_TARGETS {
        for yes in [&["--yes"][..], &[]] {
            let p = linked_take(target, "_main.take");
            let mut args = vec!["record", "--takes-dir", "takes"];
            args.extend(["--record-anthropic-url", &uri]);
            args.extend(yes);
            args.extend(["--", "touch", "ran"]);
            let out = p.retake(&args);
            assert_eq!(out.status.code(), Some(2), "{target} {yes:?}");
            let err = text(&out);
            assert!(err.contains("takes/_main.take"), "{err}");
            assert!(err.contains("it is a symbolic link"), "{err}");
            assert!(!err.contains("--yes"), "--yes would not help: {err}");
            assert!(!there(&p, "ran"), "{target}");
            assert!(there(&p, "takes/_main.take"), "{target}");
        }
    }
}

/// Runs one test, replacing what is at `takes/test_a.take` with a link while it runs.
fn record_while_linking(p: &Project, server: &MockServer, asks: bool) -> Output {
    let ask = if asks { "ask 't::a'\n" } else { "" };
    p.write(
        "run.sh",
        &format!(
            "{PRELUDE}ctl begin /_retake/v1/test/begin '{{\"id\":\"t::a\",\
             \"cassette_name\":\"test_a\"}}'\n{ask}\
             ln -sf ../outside/uploads.take takes/test_a.take\n\
             ctl end /_retake/v1/test/end '{{\"id\":\"t::a\",\"outcome\":\"passed\"}}'\n"
        ),
    );
    let uri = server.uri();
    let url = ["--record-anthropic-url", &uri];
    let mut args = vec!["record", "--yes", "--takes-dir", "takes"];
    args.extend(url);
    args.extend(["--", "sh", "run.sh"]);
    p.retake(&args)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_take_that_becomes_a_link_during_the_run_is_left_there() {
    let server = upstream().await;
    for asks in [true, false] {
        let p = Project::new();
        p.write("outside/uploads.take", &take_creating("file_outside"));
        let outside = p.files("outside");
        let out = record_while_linking(&p, &server, asks);
        assert_eq!(out.status.code(), Some(1), "{asks}");
        let err = text(&out);
        assert!(err.contains("takes/test_a.take"), "{err}");
        assert!(err.contains("symbolic link"), "{err}");
        assert!(there(&p, "takes/test_a.take"), "{asks}");
        assert_eq!(there(&p, "takes/test_a.take.partial"), asks);
        assert_eq!(outside, p.files("outside"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recording_never_replaces_a_take_it_cannot_read() {
    use std::os::unix::fs::PermissionsExt;
    let server = upstream().await;
    let p = Project::new();
    p.write("takes/test_a.take", &take_creating("file_old"));
    let path = p.path("takes/test_a.take");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).unwrap();
    if std::fs::read(&path).is_ok() {
        return;
    }
    assert!(
        !p.record(&server, "takes", "t::a", Some("test_a"))
            .status
            .success()
    );
    let (status, message) = p.begin();
    assert_eq!(status, "409", "{message}");
    assert!(message.contains("takes/test_a.take: "), "{message}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        take_creating("file_old")
    );
    assert_eq!(upstream_requests(&server).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recording_says_what_it_could_not_read_of_the_take_it_replaces() {
    let server = upstream().await;
    let whole = take_creating("file_old");
    let resource = |kind: &str, action: &str| {
        json!({"type": "resource", "provider": "anthropic", "kind": kind, "id": "x",
            "action": action})
    };
    let newer = resource("file", "moved");
    for (old, unread, saved) in [
        (whole.clone(), 0, true),
        (whole.replace("\"format\":1", "\"format\":99"), 0, true),
        (format!("{whole}\n{{\"type\":\"new-kind\"}}\n"), 0, true),
        (
            format!("{whole}{{\"type\":\"resource\",\"id\":\"fi"),
            1,
            true,
        ),
        (format!("<<<<<<< HEAD\n{whole}=======\n{newer}\n"), 3, true),
        ("\u{28}\u{b5}/\u{fd} compressed".to_owned(), 1, false),
    ] {
        let p = Project::new();
        p.write("takes/test_a.take", &old);
        let out = p.record(&server, "takes", "t::a", Some("test_a"));
        assert!(out.status.success(), "{old}");
        let warning = format!(
            "retake: warning: {unread} line(s) of takes/test_a.take, which is being replaced, \
             could not be read"
        );
        let err = text(&out);
        assert_eq!(err.contains(&warning), unread > 0, "{old}\n{err}");
        assert_eq!(err.contains("could not be read"), unread > 0, "{err}");
        assert_eq!(there(&p, "takes/_resource.take"), saved, "{old}");
    }
}

#[test]
fn finalize_never_replaces_a_linked_take() {
    let session = take("_session");
    let crashed = session.trim_end().rsplit_once('\n').unwrap().0.to_owned() + "\n";
    for target in TAKE_TARGETS {
        let p = linked_take(target, "test_a.take");
        p.write("takes/_session.take.partial", &crashed);
        p.write("takes/test_a.take.partial", &take("t::a"));
        let outside = p.files("outside");
        let out = p.retake(&["finalize", "--takes-dir", "takes"]);
        assert_eq!(out.status.code(), Some(1), "{target}");
        let err = text(&out);
        assert!(err.contains("could not finalize test_a.take"), "{err}");
        assert!(err.contains("symbolic link"), "{err}");
        let link = p.path("takes/test_a.take");
        assert!(std::fs::symlink_metadata(link).unwrap().is_symlink());
        assert!(there(&p, "takes/test_a.take.partial"));
        assert_eq!(outside, p.files("outside"));
    }
}

const SESSION_ID: &str = "file_011CNha8iCJcU1wXNR6q4V8w";

/// A `_session.take`, and a take whose request holds an ID from it.
fn session_and_dependent() -> (String, String) {
    (
        take("_session").replace("\"content\":[]", &format!("\"id\":\"{SESSION_ID}\"")),
        take("t::a").replace(
            "\"content\":\"hi\"",
            &format!("\"content\":\"{SESSION_ID}\""),
        ),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_linked_session_take_stops_record_and_finalize() {
    let server = upstream().await;
    let uri = server.uri();
    let (session, dependent) = session_and_dependent();
    for target in TAKE_TARGETS {
        let p = linked_take(target, "_session.take");
        p.write("takes/test_a.take", &dependent);
        p.write("takes/_session.take.partial", &session);
        let before = (p.files("takes"), p.files("outside"));
        let url = ["--record-anthropic-url", &uri];
        for args in [
            &["finalize", "--takes-dir", "takes"][..],
            &[
                "record",
                "--yes",
                "--takes-dir",
                "takes",
                url[0],
                url[1],
                "--",
                "touch",
                "ran",
            ],
        ] {
            let out = p.retake(args);
            assert_eq!(out.status.code(), Some(2), "{target} {args:?}");
            let err = text(&out);
            let reason = "cannot read takes/_session.take: cannot open: it is a symbolic link";
            assert!(err.contains(reason), "{target} {args:?}: {err}");
            assert!(!there(&p, "ran"), "{target}");
            assert_eq!(before, (p.files("takes"), p.files("outside")), "{target}");
        }
    }
}

#[test]
fn finalize_refuses_a_session_partial_wherever_its_link_leads() {
    for target in ["nowhere", "../outside", "_session.take.partial"] {
        let p = Project::new();
        p.link(target, "takes/_session.take.partial");
        p.write("takes/test_a.take.partial", &take("t::a"));
        let before = p.files("takes");
        let out = p.retake(&["finalize", "--takes-dir", "takes"]);
        assert_eq!(out.status.code(), Some(2), "{target}");
        let err = text(&out);
        assert!(err.contains("takes/_session.take.partial"), "{err}");
        assert!(err.contains("symbolic link"), "{err}");
        assert_eq!(before, p.files("takes"));
    }
}

#[test]
fn replay_names_a_linked_take_wherever_it_leads() {
    for target in TAKE_TARGETS {
        let p = linked_take(target, "test_a.take");
        assert!(!p.replay("takes", "t::a", Some("test_a")).status.success());
        let (status, message) = p.begin();
        assert_eq!(status, "409", "{target}: {message}");
        assert!(message.contains("it is a symbolic link"), "{message}");

        let p = linked_take(target, "_main.take");
        p.write("takes/other.take", &take("t::other"));
        let args = ["replay", "--takes-dir", "takes", "--", "touch", "ran"];
        let out = p.retake(&args);
        assert_eq!(out.status.code(), Some(2), "{target}");
        let err = text(&out);
        assert!(err.contains("cannot load takes/_main.take"), "{err}");
        assert!(err.contains("symbolic link"), "{err}");
        assert!(!there(&p, "ran"), "{target}");
    }
}

#[test]
fn a_take_that_is_not_there_is_still_only_missing() {
    let p = Project::new();
    p.write("takes/other.take", &take("t::other"));
    assert!(!p.replay("takes", "t::a", Some("test_a")).status.success());
    let (status, _) = p.begin();
    assert_eq!(status, "200");
    let out = p.retake(&["finalize", "--takes-dir", "takes"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out).contains("nothing to finalize"));
}

#[tokio::test(flavor = "multi_thread")]
async fn record_asks_about_a_linked_compressed_main_take_wherever_it_leads() {
    let server = upstream().await;
    let uri = server.uri();
    for target in TAKE_TARGETS {
        let p = linked_take(target, "_main.take.zst");
        let url = ["--record-anthropic-url", &uri];
        let mut args = vec!["record", "--takes-dir", "takes"];
        args.extend(url);
        args.extend(["--", "touch", "ran"]);
        let out = p.retake(&args);
        assert_eq!(out.status.code(), Some(2), "{target}");
        let err = text(&out);
        assert!(
            err.contains("refusing to replace takes/_main.take.zst"),
            "{err}"
        );
        assert!(!there(&p, "ran"));
    }
}

#[test]
fn check_refuses_a_nested_linked_blobs_directory_wherever_it_leads() {
    for target in ["../../outside", "nowhere"] {
        let p = Project::new();
        let (_, text_of_take) = blob(&p);
        p.write("takes/t/test_a.take", &text_of_take);
        p.link(target, "takes/t/_blobs");
        let out = p.retake(&["check", "--takes-dir", "takes"]);
        assert_eq!(out.status.code(), Some(1), "{target}");
        let found = text(&out);
        let line = "takes/t/test_a.take: error: ";
        assert!(found.contains(line), "{target}: {found}");
    }
}

#[test]
fn show_takes_no_session_take_from_beyond_a_linked_one() {
    let (session, dependent) = session_and_dependent();
    for target in ["../../outside/uploads.take", "nowhere"] {
        let p = Project::new();
        p.write("outside/uploads.take", &session);
        p.write("takes/_session.take", &session);
        p.write("takes/t/test_a.take", &dependent);
        p.link(target, "takes/t/_session.take");
        let show = || text(&p.retake(&["show", "--takes-dir", "takes", "t/test_a"]));
        let linked = show();
        assert!(!linked.contains("_session.take"), "{target}: {linked}");
        std::fs::remove_file(p.path("takes/t/_session.take")).unwrap();
        assert!(show().contains("_session.take"), "{target}");
    }
}

/// A name that would send the terminal a control sequence, hide text and forge a line.
const FORGED: &str = "x\u{1b}]0;X\u{7}\u{202e}\nretake: forged";
const FORGED_ESCAPED: &str = "x\\x1b]0;X\\x07\\u{202e}\\x0aretake: forged";

/// Asserts that `out` names [`FORGED`], escaped on one line.
fn assert_escaped(out: &Output, what: &str) {
    let shown = text(out);
    assert!(shown.contains(FORGED_ESCAPED), "{what}: {shown:?}");
    assert!(
        !shown.contains(['\u{1b}', '\u{7}', '\u{202e}']),
        "{what}: {shown:?}"
    );
    assert!(!shown.contains("\nretake: forged"), "{what}: {shown:?}");
}

/// `takes/` with a `_session.take` whose ID `takes/ok.take` uses.
fn forged_dependent() -> Project {
    let p = Project::new();
    let (session, dependent) = session_and_dependent();
    let id = serde_json::to_string(&format!("t::{FORGED}")).unwrap();
    p.write("takes/_session.take", &session);
    p.write("takes/ok.take", &dependent.replace("\"t::a\"", &id));
    p
}

#[tokio::test(flavor = "multi_thread")]
async fn record_escapes_the_takes_it_names() {
    let server = upstream().await;
    let uri = server.uri();
    let args = [
        "record",
        "--takes-dir",
        "takes",
        "--record-anthropic-url",
        &uri,
        "--",
        "true",
    ];
    let p = forged_dependent();
    p.write(&format!("takes/{FORGED}.take"), "damaged");
    let out = p.retake(&args);
    assert_escaped(&out, "a dependent, and a take that cannot be checked");
    assert!(text(&out).contains(&format!(
        "retake: warning: cannot check takes/{FORGED_ESCAPED}.take for IDs"
    )));

    let p = forged_dependent();
    p.link("nowhere", &format!("takes/{FORGED}.take"));
    assert_escaped(&p.retake(&args), "a linked take");
}

#[test]
fn the_other_commands_escape_the_names_of_takes() {
    let resource = take_creating("file_1");
    let refused = take("t::a").replacen(
        "\"type\":\"header\"",
        "\"type\":\"header\",\"refused\":\"why\"",
        1,
    );
    let unfinished = |text: &str| text.trim_end().rsplit_once('\n').unwrap().0.to_owned() + "\n";
    let missing_blob = |p: &Project| {
        let (path, text) = blob(p);
        std::fs::remove_file(p.path(&path)).unwrap();
        text
    };
    let (session, _) = session_and_dependent();
    let takes = format!("takes/{FORGED}.take");
    let partial = format!("{takes}.partial");
    for command in [
        "check", "ls", "show", "upgrade", "reap", "clean", "finalize",
    ] {
        for (case, name, content) in [
            ("damaged", &takes, "damaged".to_owned()),
            (
                "newer",
                &takes,
                take("t::a").replace("\"format\":1", "\"format\":99"),
            ),
            ("fine", &takes, take("_main")),
            ("resource", &takes, resource.clone()),
            ("blob", &takes, missing_blob(&Project::new())),
            ("unfinished", &takes, unfinished(&take("t::a"))),
            ("partial", &partial, resource.clone()),
            ("refused", &partial, refused.clone()),
            ("damaged partial", &partial, "damaged".to_owned()),
            ("unfinished partial", &partial, unfinished(&take("t::a"))),
        ] {
            for linked in [false, true] {
                let p = forged_dependent();
                let (kept, _) = blob(&p);
                assert!(there(&p, &kept));
                p.write("takes/_session.take.partial", &unfinished(&session));
                if linked {
                    p.link("nowhere", name);
                } else {
                    p.write(name, &content);
                }
                let mut args = vec![command, "--takes-dir", "takes"];
                args.extend((command == "reap").then_some("--dry-run"));
                let shown = text(&p.retake(&args));
                let what = format!("{command}, {case}, linked: {linked}: {shown:?}");
                assert!(!shown.contains(['\u{1b}', '\u{7}', '\u{202e}']), "{what}");
                assert!(!shown.contains("\nretake: forged"), "{what}");
            }
        }
    }
}

#[test]
fn clean_escapes_a_leftover_it_cannot_remove() {
    let p = Project::new();
    p.write(
        &format!("takes/{FORGED}.take.partial"),
        &take_creating("file_1"),
    );
    p.link("nowhere", "takes/_resource.take");
    assert_escaped(&p.retake(&["clean", "--takes-dir", "takes"]), "clean");
}

#[test]
fn replay_escapes_the_path_of_the_take_it_names() {
    let failed = take("t::a").replace("\"passed\"", "\"failed\"");
    let no_footer = failed.trim_end().rsplit_once('\n').unwrap().0.to_owned() + "\n";
    for (name, content) in [
        ("test_a.take", Some("damaged")),
        ("test_a.take", Some(failed.as_str())),
        ("test_a.take", Some(no_footer.as_str())),
        ("_main.take", Some("damaged")),
        ("_main.take", Some(no_footer.as_str())),
        ("_main.take", None),
    ] {
        let p = Project::new();
        let dir = format!("takes/{FORGED}");
        p.write(&format!("{dir}/other.take"), &take("t::other"));
        if let Some(content) = content {
            p.write(&format!("{dir}/{name}"), content);
        }
        let out = p.replay(&dir, "t::a", Some("test_a"));
        assert_escaped(&out, &format!("{name} {content:?}"));
    }
}
