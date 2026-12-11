//! Test takes that depend on `_session.take` (ADR 0007 item 12).
//!
//! Session fixtures run again on every recording run and get new provider IDs, so a test
//! take whose requests carry an ID from the current `_session.take` breaks unless it is
//! re-recorded in the same run. This module finds those test takes, the *dependents*.
//!
//! # What counts as an ID
//!
//! Only whole JSON string values in `_session.take`'s responses (full bodies and the JSON
//! `data` of stream events; object keys and non-JSON bodies are ignored) that have one of
//! two shapes:
//!
//! - **Prefixed provider IDs**, as Anthropic and OpenAI issue them (`msg_01XFDUDYJg…`,
//!   `toolu_01A09q90…`, `file_011CNha8…`, `resp_67ccd2be…`, `chatcmpl-AbC123…`): a prefix
//!   of 2 to 20 lowercase ASCII letters, one `_` or `-`, then a run of at least
//!   [`MIN_TAIL`] ASCII letters and digits holding at least one of each. The tail has no
//!   separators, so model names (`claude-sonnet-4-5-20250929`), stop reasons and event
//!   types never match, and the minimum length keeps ordinary words out.
//! - **UUIDs** in the canonical 8-4-4-4-12 hexadecimal form.
//!
//! Every such ID is at least 19 characters long and practically unique, so a test take
//! depends on the session when any of its requests contains one of them anywhere (path,
//! query or body, as a substring). That is deliberately conservative in one direction
//! only: an ID quoted inside a prompt counts too, since replaying the test sends the same
//! text, while values that merely look alike (numbers, words, short codes) never count.
//!
//! The IDs named by `_session.take`'s `resource` records (ADR 0003 item 9) count too,
//! whatever their shape, when they are at least [`MIN_RESOURCE_ID`] characters long: a
//! shorter one (an empty ID most of all) would be found in almost any request.

use crate::control::SESSION_TAKE;
use crate::exchange::ResponseBody;
use crate::take::{Take, TakeStore};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Shortest ID tail after the prefix and separator.
pub const MIN_TAIL: usize = 16;

/// Shortest `resource` record ID that counts (see the module docs).
pub const MIN_RESOURCE_ID: usize = 8;

/// Whether `s` has the shape of a provider-issued ID (see the module docs).
pub fn is_id_like(s: &str) -> bool {
    prefixed(s) || uuid(s)
}

fn prefixed(s: &str) -> bool {
    let Some(sep) = s.find(['_', '-']) else {
        return false;
    };
    let (prefix, tail) = (&s[..sep], &s[sep + 1..]);
    (2..=20).contains(&prefix.len())
        && prefix.bytes().all(|b| b.is_ascii_lowercase())
        && tail.len() >= MIN_TAIL
        && tail.bytes().all(|b| b.is_ascii_alphanumeric())
        && tail.bytes().any(|b| b.is_ascii_digit())
        && tail.bytes().any(|b| b.is_ascii_alphabetic())
}

fn uuid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The IDs `_session.take` hands out: ID-like strings in its responses.
pub fn session_ids(take: &Take) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for exchange in &take.exchanges {
        match &exchange.response.body {
            ResponseBody::Full(bytes) => {
                if let Ok(v) = serde_json::from_slice::<Value>(bytes) {
                    collect(&v, &mut ids);
                }
            }
            ResponseBody::Stream(stream) => {
                for event in &stream.events {
                    if let Some(Ok(v)) = event.data.as_deref().map(serde_json::from_str::<Value>) {
                        collect(&v, &mut ids);
                    }
                }
            }
            ResponseBody::Withheld(_) => {}
        }
    }
    ids.extend(
        take.resources
            .iter()
            .filter(|r| r.id.chars().count() >= MIN_RESOURCE_ID)
            .map(|r| r.id.clone()),
    );
    ids
}

fn collect(value: &Value, ids: &mut BTreeSet<String>) {
    match value {
        Value::String(s) if is_id_like(s) => {
            ids.insert(s.clone());
        }
        Value::Array(items) => items.iter().for_each(|v| collect(v, ids)),
        Value::Object(map) => map.values().for_each(|v| collect(v, ids)),
        _ => {}
    }
}

/// The session IDs that `take`'s requests contain.
pub fn referenced(take: &Take, ids: &BTreeSet<String>) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for exchange in &take.exchanges {
        let r = &exchange.request;
        let body = String::from_utf8_lossy(&r.body);
        for id in ids {
            if r.path.contains(id.as_str())
                || r.query.as_deref().is_some_and(|q| q.contains(id.as_str()))
                || body.contains(id.as_str())
            {
                found.insert(id.clone());
            }
        }
    }
    found
}

/// A test take that depends on `_session.take`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependent {
    /// The test ID from the take's header.
    pub test_id: String,
    /// The take's path relative to the takes directory.
    pub take: PathBuf,
    /// The session IDs its requests contain.
    pub ids: BTreeSet<String>,
}

/// What [`find`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// Sorted by take path.
    pub dependents: Vec<Dependent>,
    /// Takes that could not be read, with the reason; they are not counted.
    pub warnings: Vec<String>,
}

/// The test takes under `dir` that depend on `dir/_session.take`. None when there is no
/// `_session.take`. An unreadable `_session.take` is an error, since then nothing can be
/// said about its dependents.
pub fn find(store: &dyn TakeStore, dir: &Path) -> anyhow::Result<Found> {
    let session = dir.join(SESSION_TAKE);
    let mut found = Found::default();
    if !crate::take::files::present(&session) {
        return Ok(found);
    }
    let take = store
        .load(&session)
        .map_err(|e| e.context(format!("cannot read {}", crate::escape::path(&session))))?;
    let ids = session_ids(&take);
    if ids.is_empty() {
        return Ok(found);
    }
    let mut paths = Vec::new();
    takes(dir, &mut paths)?;
    paths.sort();
    for path in paths {
        let take = match store.load(&path) {
            Ok(t) => t,
            Err(e) => {
                found.warnings.push(crate::escape::line(&format!(
                    "cannot check {} for IDs from {SESSION_TAKE}: {e:#}",
                    path.display()
                )));
                continue;
            }
        };
        let Some(test_id) = take
            .header
            .test_id
            .clone()
            .filter(|_| !take.header.is_shared())
        else {
            continue;
        };
        let refs = referenced(&take, &ids);
        if !refs.is_empty() {
            found.dependents.push(Dependent {
                test_id,
                take: path.strip_prefix(dir).unwrap_or(&path).to_path_buf(),
                ids: refs,
            });
        }
    }
    Ok(found)
}

fn takes(dir: &Path, out: &mut Vec<PathBuf>) -> anyhow::Result<()> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir)))?;
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            takes(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "take")
            && path
                .file_name()
                .is_some_and(|n| n != crate::resource::RESOURCE_TAKE)
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Summary lines naming each dependent, e.g. `  t.py::test_a (t.py/test_a.take)`, with the
/// take's strings escaped (ADR 0015 item 7).
pub fn describe(dependents: &[Dependent]) -> Vec<String> {
    dependents
        .iter()
        .map(|d| {
            format!(
                "  {} ({})",
                crate::escape::line(&d.test_id),
                crate::escape::line(&d.take.to_string_lossy().replace('\\', "/"))
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_shapes() {
        for id in [
            "msg_01XFDUDYJgAACzvnptvVoYEL",
            "toolu_01A09q90qw90lq917835lq9",
            "file_011CNha8iCJcU1wXNR6q4V8w",
            "resp_67ccd2bed1ec8190b14f964abc0542670bb6a6b452d3795b",
            "chatcmpl-AbCdEf1234567890xyz",
            "msgbatch_013Zva2CMHLNnXjNJJKqJ2EF",
            "550e8400-e29b-41d4-a716-446655440000",
        ] {
            assert!(is_id_like(id), "{id}");
        }
        for not in [
            "claude-sonnet-4-5-20250929",
            "claude-3-5-sonnet-20241022",
            "content_block_delta",
            "end_turn",
            "msg_short1",
            "msg_abcdefghijklmnopqrstuvwxyz",
            "msg_12345678901234567890",
            "Msg_01XFDUDYJgAACzvnptvVoYEL",
            "a_01XFDUDYJgAACzvnptvVoYEL",
            "msg_01XFDUDYJgAACzvn ptvVoYEL",
            "x-01XFDUDYJgAACzvnptvVoYEL",
            "550e8400-e29b-41d4-a716-44665544000",
            "hello world, this is a sentence",
        ] {
            assert!(!is_id_like(not), "{not}");
        }
    }

    #[test]
    fn collects_string_values_only() {
        let v: Value = serde_json::json!({
            "id": "msg_01XFDUDYJgAACzvnptvVoYEL",
            "model": "claude-sonnet-4-5-20250929",
            "content": [{"type": "tool_use", "id": "toolu_01A09q90qw90lq917835lq9"}],
            "file_011CNha8iCJcU1wXNR6q4V8w": 1,
        });
        let mut ids = BTreeSet::new();
        collect(&v, &mut ids);
        assert_eq!(
            ids.into_iter().collect::<Vec<_>>(),
            [
                "msg_01XFDUDYJgAACzvnptvVoYEL",
                "toolu_01A09q90qw90lq917835lq9"
            ]
        );
    }

    #[test]
    fn resource_ids_count_whatever_their_shape() {
        let text = r#"{"type":"header","format":1,"test_id":"_session","recorded_at":"2026-12-04T10:00:00.000Z"}
{"type":"request","exchange":0,"provider":"anthropic","method":"POST","path":"/v1/files","headers":[]}
{"type":"response","exchange":0,"status":200,"headers":[],"body_text":"uploaded"}
{"type":"resource","exchange":0,"provider":"anthropic","kind":"file","id":"file_short","action":"created"}
{"type":"footer","run_exit":0}
"#;
        let take = crate::take::jsonl::parse_bytes(text.as_bytes(), None).unwrap();
        assert!(!is_id_like("file_short"));
        assert_eq!(
            session_ids(&take).into_iter().collect::<Vec<_>>(),
            ["file_short"]
        );
    }

    #[test]
    fn short_resource_ids_do_not_count() {
        let text = r#"{"type":"header","format":1,"test_id":"_session","recorded_at":"2026-12-04T10:00:00.000Z"}
{"type":"request","exchange":0,"provider":"anthropic","method":"POST","path":"/v1/files","headers":[]}
{"type":"response","exchange":0,"status":200,"headers":[],"body_text":"uploaded"}
{"type":"resource","exchange":0,"provider":"anthropic","kind":"file","id":"f1","action":"created"}
{"type":"resource","exchange":0,"provider":"anthropic","kind":"file","id":"file_ab","action":"created"}
{"type":"footer","run_exit":0}
"#;
        let take = crate::take::jsonl::parse_bytes(text.as_bytes(), None).unwrap();
        assert!(session_ids(&take).is_empty(), "{:?}", session_ids(&take));
    }

    use crate::exchange::{Exchange, Provider, Request, Response};
    use crate::take::jsonl::JsonlTakeStore;
    use crate::take::{TakeFooter, TakeHeader};
    use bytes::Bytes;
    use std::time::SystemTime;

    fn write(dir: &Path, name: &str, test_id: &str, exchanges: &[(&str, &str)]) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let header = TakeHeader {
            recorded_at: SystemTime::now(),
            test_id: Some(test_id.to_owned()),
            retake_version: None,
        };
        let mut w = JsonlTakeStore::default().create(&path, &header).unwrap();
        for (request, response) in exchanges {
            w.append(&Exchange {
                request: Request {
                    provider: Provider::Anthropic,
                    method: "POST".into(),
                    path: "/v1/messages".into(),
                    query: None,
                    headers: Vec::new(),
                    body: Bytes::from(request.to_string()),
                },
                response: Response {
                    status: 200,
                    headers: Vec::new(),
                    body: ResponseBody::Full(Bytes::from(response.to_string())),
                },
            })
            .unwrap();
        }
        w.finish(&TakeFooter::run_exit(0)).unwrap();
    }

    #[test]
    fn finds_test_takes_whose_requests_carry_session_ids() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonlTakeStore::default();
        assert_eq!(find(&store, dir.path()).unwrap(), Found::default());
        const ID: &str = "file_011CNha8iCJcU1wXNR6q4V8w";
        let model = r#""model":"claude-sonnet-4-5-20250929""#;
        write(
            dir.path(),
            SESSION_TAKE,
            "_session",
            &[(
                &format!("{{{model}}}"),
                &format!(r#"{{"id":"{ID}",{model}}}"#),
            )],
        );
        let uses = format!(r#"{{{model},"messages":[{{"content":"read {ID}"}}]}}"#);
        let other = format!(r#"{{{model},"messages":[{{"content":"hi"}}]}}"#);
        write(
            dir.path(),
            "t.py/test_a.take",
            "t.py::test_a",
            &[(&other, "{}"), (&uses, "{}")],
        );
        write(
            dir.path(),
            "t.py/test_b.take",
            "t.py::test_b",
            &[(&other, "{}")],
        );
        std::fs::write(dir.path().join("t.py/broken.take"), "not a take").unwrap();

        let found = find(&store, dir.path()).unwrap();
        assert_eq!(
            found.dependents,
            [Dependent {
                test_id: "t.py::test_a".into(),
                take: PathBuf::from("t.py/test_a.take"),
                ids: BTreeSet::from([ID.to_owned()]),
            }],
            "the shared model name makes nobody a dependent"
        );
        assert_eq!(found.warnings.len(), 1, "{:?}", found.warnings);
        assert!(found.warnings[0].contains("broken.take"));
        assert_eq!(
            describe(&found.dependents),
            ["  t.py::test_a (t.py/test_a.take)"]
        );
    }

    #[test]
    fn describe_escapes_test_ids_and_paths() {
        let d = Dependent {
            test_id: "t.py::test_\u{1b}]0;X\u{7}\n  forged".into(),
            take: PathBuf::from("t.py/\u{202e}a.take"),
            ids: BTreeSet::new(),
        };
        assert_eq!(
            describe(&[d]),
            ["  t.py::test_\\x1b]0;X\\x07\\x0a  forged (t.py/\\u{202e}a.take)"]
        );
    }
}
