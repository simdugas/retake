use super::*;
use crate::exchange::{Request, Response, ResponseBody};
use bytes::Bytes;

fn exchange(method: &str, path: &str, status: u16, body: &str) -> Exchange {
    Exchange {
        request: Request {
            provider: Provider::Anthropic,
            method: method.into(),
            path: path.into(),
            query: None,
            headers: Vec::new(),
            body: Bytes::new(),
        },
        response: Response {
            status,
            headers: Vec::new(),
            body: ResponseBody::Full(Bytes::from(body.to_owned())),
        },
    }
}

fn record(kind: &str, id: &str, action: Action, exchange: usize) -> ResourceRecord {
    ResourceRecord {
        exchange: Some(exchange),
        provider: "anthropic".into(),
        kind: kind.into(),
        id: id.into(),
        action,
        take: None,
        test_id: None,
    }
}

const FILE: &str = "file_011CNha8iCJcU1wXNR6q4V8w";
const BATCH: &str = "msgbatch_013Zva2CMHLNnXjNJJKqJ2EF";

#[test]
fn detects_uploads_batches_and_deletions() {
    let upload = format!(r#"{{"id":"{FILE}","type":"file","filename":"a.pdf"}}"#);
    let found = detect(&exchange("POST", "/v1/files", 200, &upload)).unwrap();
    assert_eq!((found.kind, found.id.as_str()), ("file", FILE));
    assert_eq!(found.action, Action::Created);

    let path = format!("/v1/files/{FILE}");
    let found = detect(&exchange("DELETE", &path, 200, "{}")).unwrap();
    assert_eq!((found.kind, found.action), ("file", Action::Deleted));
    assert_eq!(found.id, FILE);

    let batch = format!(r#"{{"id":"{BATCH}","type":"message_batch"}}"#);
    let found = detect(&exchange("POST", "/v1/messages/batches", 200, &batch)).unwrap();
    assert_eq!((found.kind, found.id.as_str()), ("message_batch", BATCH));
    let path = format!("/v1/messages/batches/{BATCH}");
    let found = detect(&exchange("DELETE", &path, 200, "{}")).unwrap();
    assert_eq!(found.action, Action::Deleted);
}

#[test]
fn ignores_failures_reads_and_other_endpoints() {
    let upload = format!(r#"{{"id":"{FILE}"}}"#);
    for (method, path, status) in [
        ("POST", "/v1/files", 400),
        ("POST", "/v1/files", 500),
        ("GET", "/v1/files", 200),
        ("GET", "/v1/files/file_x", 200),
        ("DELETE", "/v1/files/file_x", 404),
        ("DELETE", "/v1/files/", 200),
        ("DELETE", "/v1/files/a/b", 200),
        ("POST", "/v1/messages", 200),
        ("POST", "/v1/messages/batches/msgbatch_x/cancel", 200),
    ] {
        assert_eq!(
            detect(&exchange(method, path, status, &upload)),
            None,
            "{method} {path} {status}"
        );
    }
    assert_eq!(
        detect(&exchange("POST", "/v1/files", 200, "not json")),
        None
    );
    assert_eq!(
        detect(&exchange("POST", "/v1/files", 200, r#"{"id":""}"#)),
        None
    );
}

#[test]
fn endpoint_table_is_unique_and_well_formed() {
    let all: Vec<&Endpoint> = endpoints().collect();
    for (i, e) in all.iter().enumerate() {
        assert!(e.delete.1.ends_with("/{id}"), "{e:?}");
        assert!(!e.create.1.contains("{id}"), "{e:?}");
        assert_eq!(endpoint(e.provider.prefix(), e.kind), Some(*e));
        assert!(e.provider.spec().resources.contains(e), "{e:?}");
        let same = |o: &&&Endpoint| o.provider == e.provider && o.kind == e.kind;
        assert!(!all[..i].iter().any(|o| same(&o)), "{e:?}");
    }
    assert_eq!(
        endpoint("openai", "file").map(|e| e.delete.1),
        Some("/v1/files/{id}")
    );
    assert_eq!(endpoint("openai", "message_batch"), None);
    assert_eq!(endpoint("other", "file"), None);
    assert_eq!(fill("/v1/files/{id}", "f_1"), "/v1/files/f_1");
}

#[test]
fn outstanding_and_net() {
    let records = vec![
        record("file", "file_a", Action::Created, 0),
        record("file", "file_b", Action::Created, 1),
        record("file", "file_a", Action::Deleted, 2),
        record("file", "file_c", Action::Deleted, 3),
        record("file", "file_b", Action::Created, 4),
    ];
    let left = outstanding(&records);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, "file_b");
    let net = net(&records);
    let ids: Vec<(&str, Action)> = net.iter().map(|r| (r.id.as_str(), r.action)).collect();
    assert_eq!(
        ids,
        [
            ("file_b", Action::Created),
            ("file_c", Action::Deleted),
            ("file_b", Action::Created)
        ]
    );
    let lines = summary(&records);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[1].contains("file file_b (exchange 1)"), "{lines:?}");
    assert!(
        summary(
            &records[..1]
                .iter()
                .chain(&records[2..3])
                .cloned()
                .collect::<Vec<_>>()
        )
        .is_empty()
    );
}

#[test]
fn stash_creates_a_take_and_skips_what_it_has() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(RESOURCE_TAKE);
    let mut r = record("file", "file_a", Action::Created, 0);
    r.take = Some("t.py/test_a.take".into());
    assert_eq!(stash(&file, &[r.clone()]).unwrap(), 1);
    assert_eq!(stash(&file, &[r.clone()]).unwrap(), 0);
    let text = std::fs::read_to_string(&file).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["type"], "header");
    assert_eq!(lines[0]["test_id"], RESOURCE_TEST_ID);
    assert_eq!(lines[1]["type"], "resource");
    assert_eq!(lines[1]["take"], "t.py/test_a.take");
    let take = crate::take::jsonl::parse_bytes(text.as_bytes(), None).unwrap();
    assert_eq!(take.resources, [r.clone()]);
    assert!(take.footer.is_none());
    let (test_id, read_back) = read(&TakesDir::holding(&file), &file).unwrap();
    assert_eq!(test_id.as_deref(), Some(RESOURCE_TEST_ID));
    assert_eq!(read_back, [r]);
    rewrite(&file, &[]).unwrap();
    assert!(!file.exists());
}

#[test]
fn stash_starts_a_new_line_after_a_torn_one() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(RESOURCE_TAKE);
    let a = record("file", "file_a", Action::Created, 0);
    stash(&file, std::slice::from_ref(&a)).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    std::io::Write::write_all(&mut f, br#"{"type":"resource","provider":"anthr"#).unwrap();
    let b = record("file", "file_b", Action::Created, 1);
    assert_eq!(stash(&file, std::slice::from_ref(&b)).unwrap(), 1);
    assert_eq!(read(&TakesDir::holding(&file), &file).unwrap().1, [a, b]);
}

#[test]
fn records_without_an_id_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(RESOURCE_TAKE);
    let a = record("file", "file_a", Action::Created, 0);
    stash(&file, std::slice::from_ref(&a)).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    std::io::Write::write_all(
        &mut f,
        b"{\"type\":\"resource\",\"provider\":\"anthropic\",\"kind\":\"file\",\"id\":\"\",\"action\":\"created\"}\n",
    )
    .unwrap();
    assert_eq!(read(&TakesDir::holding(&file), &file).unwrap().1, [a]);
}

#[cfg(unix)]
#[test]
fn a_linked_resource_take_is_never_read_or_written_through() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("victim.txt");
    std::fs::write(&victim, "precious").unwrap();
    let file = dir.path().join(RESOURCE_TAKE);
    std::os::unix::fs::symlink(&victim, &file).unwrap();
    let a = record("file", "file_a", Action::Created, 0);
    let e = format!("{:#}", stash(&file, std::slice::from_ref(&a)).unwrap_err());
    assert!(e.contains("symbolic link"), "{e}");
    assert!(read(&TakesDir::holding(&file), &file).is_err());
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");

    std::fs::remove_file(&file).unwrap();
    let rewriting = dir.path().join(format!("{RESOURCE_TAKE}.rewriting"));
    std::os::unix::fs::symlink(&victim, &rewriting).unwrap();
    rewrite(&file, std::slice::from_ref(&a)).unwrap();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
    assert_eq!(read(&TakesDir::holding(&file), &file).unwrap().1, [a]);
}

#[test]
fn superseded_takes_hand_over_what_the_new_take_does_not_name() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(RESOURCE_TAKE);
    let write = |name: &str, records: &[ResourceRecord]| {
        let path = dir.path().join(name);
        let mut text = String::from(
            "{\"type\":\"header\",\"format\":1,\"test_id\":\"t.py::test_a\",\"recorded_at\":\"2026-12-04T10:00:00.000Z\"}\nnot json\n",
        );
        for r in records {
            text.push_str(std::str::from_utf8(&record_line(r).unwrap()).unwrap());
        }
        std::fs::write(&path, text).unwrap();
        path
    };
    let old = write(
        "a.take",
        &[
            record("file", "file_a", Action::Created, 0),
            record("file", "file_b", Action::Created, 1),
            record("file", "file_c", Action::Created, 2),
            record("file", "file_c", Action::Deleted, 3),
        ],
    );
    let new = write(
        "a.take.partial",
        &[record("file", "file_b", Action::Deleted, 0)],
    );
    assert_eq!(stash_superseded(&old, Some(&new), &file).unwrap(), 1);
    let (_, stashed) = read(&TakesDir::holding(&file), &file).unwrap();
    assert_eq!(stashed.len(), 1);
    assert_eq!(stashed[0].id, "file_a");
    assert_eq!(stashed[0].take.as_deref(), Some("a.take"));
    assert_eq!(stashed[0].test_id.as_deref(), Some("t.py::test_a"));
    assert_eq!(
        stash_superseded(&dir.path().join("missing.take"), None, &file).unwrap(),
        0
    );

    assert_eq!(stash_take(&new, &file).unwrap(), 1);
    let (_, stashed) = read(&TakesDir::holding(&file), &file).unwrap();
    assert_eq!(stashed[1].action, Action::Deleted);
    assert_eq!(stashed[1].take.as_deref(), Some("a.take"));
}
