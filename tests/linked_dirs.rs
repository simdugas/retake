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
    let resource = json!({"type": "resource", "exchange": 0, "provider": "anthropic",
        "kind": "file", "id": "file_1", "action": "created"});
    p.write(
        "outside/test_a.take.partial",
        &take("t::a").replace(
            "{\"type\":\"footer\"",
            &format!("{resource}\n{{\"type\":\"footer\""),
        ),
    );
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
