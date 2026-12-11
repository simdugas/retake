//! `retake show`: a take, readably.
//!
//! Two layers, so another output (HTML) can reuse the first:
//!
//! - [`model`]: a take's records become a [`model::TakeView`]: the conversation of each
//!   exchange, streams assembled from their events, blob references, resources and the
//!   take's relation to `_session.take`. Nothing is elided there.
//! - [`terminal`]: the view as text, eliding long parts unless `--full`.
//!
//! [`load`] reads one take file and builds its view; [`resolve`] finds the takes the
//! command line names. Neither calls anything nor reads the environment: a take is shown
//! as recorded, already redacted.

pub mod model;
pub mod terminal;

use crate::dependents;
use crate::take::blobs::BlobDir;
use crate::take::files::TakesDir;
use crate::take::{SESSION_TEST_ID, Take, jsonl};
use model::{Session, TakeView};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A take to show: its file, and how to name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub path: PathBuf,
    /// As given on the command line, or relative to the takes directory as `retake ls`
    /// prints it.
    pub label: String,
    /// The takes directory it is in.
    pub takes_dir: TakesDir,
}

/// The takes named by `args`, each a take file's path, a path relative to `takes_dir`
/// (with or without `.take`), or a test ID; every take under `takes_dir` when `args` is
/// empty. A test ID may name several takes. An argument that names none is an `Err`
/// in its place.
pub fn resolve(takes_dir: &Path, args: &[String]) -> anyhow::Result<Vec<Result<Target, String>>> {
    let under = |path: &Path| Target {
        label: crate::ls::display(path.strip_prefix(takes_dir).unwrap_or(path)),
        path: path.to_path_buf(),
        takes_dir: TakesDir::new(takes_dir),
    };
    if args.is_empty() {
        return Ok(crate::ls::paths(takes_dir)?
            .iter()
            .map(|p| Ok(under(p)))
            .collect());
    }
    let mut ids: Option<Vec<(PathBuf, String)>> = None;
    let mut targets = Vec::new();
    for arg in args {
        let given = Path::new(arg);
        if is_take(given) {
            targets.push(Ok(Target {
                path: given.to_path_buf(),
                label: arg.clone(),
                takes_dir: TakesDir::around(given, takes_dir),
            }));
            continue;
        }
        let relative = [takes_dir.join(arg), takes_dir.join(format!("{arg}.take"))];
        if let Some(path) = relative.iter().find(|p| is_take(p)) {
            targets.push(Ok(under(path)));
            continue;
        }
        if ids.is_none() {
            ids = Some(test_ids(takes_dir)?);
        }
        let found: Vec<_> = ids
            .iter()
            .flatten()
            .filter(|(_, id)| id == arg)
            .map(|(p, _)| Ok(under(p)))
            .collect();
        if found.is_empty() {
            targets.push(Err(format!(
                "no take file {arg}, and no take under {} with that test ID (`retake ls` \
                 lists them)",
                crate::escape::path(takes_dir)
            )));
        }
        targets.extend(found);
    }
    Ok(targets)
}

fn is_take(path: &Path) -> bool {
    path.is_file() || (path.is_symlink() && !path.is_dir())
}

fn test_ids(dir: &Path) -> anyhow::Result<Vec<(PathBuf, String)>> {
    let files = TakesDir::new(dir);
    Ok(crate::ls::paths(dir)?
        .into_iter()
        .filter_map(|path| {
            let text = files.read(&path).ok()?;
            let first = text.split(|&b| b == b'\n').next()?;
            let header: Value = serde_json::from_slice(first).ok()?;
            let id = header.get("test_id")?.as_str()?.to_owned();
            Some((path, id))
        })
        .collect())
}

/// Reads the take at `target` and builds its view, aged against `now`. Fails, with the
/// reason, when the take cannot be read or does not parse.
pub fn load(target: &Target, now: SystemTime) -> anyhow::Result<TakeView> {
    let bytes = target.takes_dir.read(&target.path)?;
    let take = jsonl::parse_bytes(&bytes, None)?;
    let records: Vec<Value> = bytes
        .split(|&b| b == b'\n')
        .map(<[u8]>::trim_ascii)
        .filter(|l| !l.is_empty())
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect();
    let summary = crate::ls::entry(target.label.clone(), &take, now);
    let session = session(&target.path, &take);
    Ok(model::build(
        &take,
        &records,
        summary,
        &BlobDir::near(&target.path),
        session,
    ))
}

fn session(path: &Path, take: &Take) -> Option<Session> {
    let parent = path.parent()?;
    let read = |p: &Path| {
        let bytes = TakesDir::holding(p).read(p).ok()?;
        jsonl::parse_bytes(&bytes, None).ok()
    };
    if take.header.test_id.as_deref() == Some(SESSION_TEST_ID) {
        let ids = dependents::session_ids(take);
        if ids.is_empty() {
            return None;
        }
        let mut users: Vec<String> = crate::ls::paths(parent)
            .ok()?
            .iter()
            .filter_map(|p| read(p))
            .filter(|t| !t.header.is_shared())
            .filter(|t| !dependents::referenced(t, &ids).is_empty())
            .filter_map(|t| t.header.test_id)
            .collect();
        users.sort();
        return (!users.is_empty()).then_some(Session::UsedBy(users));
    }
    if take.header.is_shared() {
        return None;
    }
    let file = parent
        .ancestors()
        .map(|a| a.join(crate::control::SESSION_TAKE))
        .find(|f| f.is_file() || f.is_symlink())?;
    let ids = dependents::session_ids(&read(&file)?);
    let used = dependents::referenced(take, &ids);
    (!used.is_empty()).then(|| Session::Uses(used.into_iter().collect()))
}

pub fn exchange_numbers(view: &TakeView) -> String {
    let numbers: Vec<usize> = view.exchanges.iter().map(|e| e.index).collect();
    match numbers.as_slice() {
        [] => "it has no exchanges".to_owned(),
        [n] => format!("it has exchange {n}"),
        [first, .., last] => format!("it has exchanges {first} to {last}"),
    }
}
