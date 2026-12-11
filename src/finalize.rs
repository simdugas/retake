//! End-of-run finalization for runs where `_session.take` has dependents (ADR 0007
//! item 12), and `retake finalize`, which performs the same step after a crash.
//!
//! In such a run every take's `.partial` is sealed (footer written, final scan done) when
//! its test ends, but renamed only at the end of the run, all together, and only when
//! every dependent take and `_session.take` itself were re-recorded, or when the run made
//! no requests outside tests and so kept `_session.take` and the IDs its dependents use.
//! Otherwise nothing is renamed, the run fails and the tests that must be included are
//! listed; the sealed `.partial` files stay until `retake clean`.

use crate::control::SESSION_TAKE;
use crate::dependents::{self, Dependent};
use crate::leftovers;
use crate::take::files::TakesDir;
use crate::take::{Sealed, Take, TakeFooter, TakeStore};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What finalizing one take does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Rename its sealed `.partial` over the take.
    Rename(Sealed),
    /// Remove the take: a passing test that no longer makes requests (ADR 0003 item 3).
    Remove(PathBuf),
    /// Leave the take as it is: a `_session.take` the run made no requests for (ADR 0006
    /// item 15). Its dependents need not be re-recorded, since their IDs stay valid.
    Keep,
}

/// A take waiting for the end of the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// Relative to the takes directory.
    pub name: PathBuf,
    pub step: Step,
}

/// What the end-of-run step reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Summary lines, without the `retake: ` prefix.
    pub lines: Vec<String>,
    pub failed: bool,
}

fn display(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// [`display`], for a line of the report (ADR 0015 item 7).
fn shown(path: &Path) -> String {
    crate::escape::line(&display(path))
}

/// The end-of-run step: renames (and removes) every pending take if `_session.take` and
/// every dependent are among them, or if `_session.take` is kept ([`Step::Keep`]);
/// otherwise touches nothing and fails. `why` says, for a take that is not pending, what
/// happened to its test in this run.
///
/// `_resource.take` in `takes_dir` (ADR 0002 item 8) receives the resources of the recordings that are
/// refused, and of takes removed.
pub fn end_of_run(
    dependents: &[Dependent],
    pending: &[Pending],
    takes_dir: &TakesDir,
    why: impl Fn(&Path) -> String,
) -> Outcome {
    let mut out = Outcome::default();
    let resource_take = takes_dir.path().join(crate::resource::RESOURCE_TAKE);
    let ready: BTreeMap<&Path, &Pending> = pending.iter().map(|p| (p.name.as_path(), p)).collect();
    let session = Path::new(SESSION_TAKE);
    let session_kept = ready.get(session).is_some_and(|p| p.step == Step::Keep);
    let missing: Vec<&Dependent> = dependents
        .iter()
        .filter(|d| !session_kept && !ready.contains_key(d.take.as_path()))
        .collect();
    if !ready.contains_key(session) || !missing.is_empty() {
        out.failed = true;
        out.lines.push(format!(
            "end-of-run finalization refused: {} take(s) use IDs from the previous \
             {SESSION_TAKE}; no take was finalized and the previous takes are unchanged",
            dependents.len()
        ));
        if !ready.contains_key(session) {
            out.lines.push(format!(
                "  {SESSION_TAKE} was not re-recorded: {}",
                why(session)
            ));
        }
        if !missing.is_empty() {
            out.lines.push(format!(
                "re-record them in one run; these tests must be included ({} missing):",
                missing.len()
            ));
            for d in &missing {
                out.lines.push(format!(
                    "  {} ({}): {}",
                    crate::escape::line(&d.test_id),
                    shown(&d.take),
                    why(&d.take)
                ));
            }
        }
        out.lines
            .push("the new recordings stay as .partial files; `retake clean` removes them".into());
        // ADR 0003 item 9: refused recordings hand their resources to `_resource.take`.
        for p in pending {
            if let Step::Rename(sealed) = &p.step
                && let Err(e) = crate::resource::stash_take(&sealed.partial, &resource_take)
            {
                out.lines.push(format!(
                    "could not save the resources of {}: {}",
                    shown(&p.name),
                    crate::escape::line(&format!("{e:#}"))
                ));
            }
        }
        return out;
    }
    let mut done = 0;
    for p in pending {
        let result = match &p.step {
            Step::Keep => continue,
            Step::Rename(sealed) => sealed.commit(),
            Step::Remove(path) => crate::resource::stash_superseded(path, None, &resource_take)
                .and_then(|_| match takes_dir.remove_file(path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(anyhow::anyhow!(
                        "cannot remove {}: {e}",
                        crate::escape::path(path)
                    )),
                    _ => Ok(()),
                }),
        };
        match result {
            Ok(()) => done += 1,
            Err(e) => {
                out.failed = true;
                out.lines.push(crate::escape::line(&format!(
                    "could not finalize {}: {e:#}",
                    display(&p.name)
                )));
            }
        }
    }
    let detail = if session_kept {
        format!(
            "{SESSION_TAKE} kept: no requests outside tests, so its {} dependent(s) still \
             match it",
            dependents.len()
        )
    } else {
        format!(
            "{} dependent(s) of {SESSION_TAKE} re-recorded",
            dependents.len()
        )
    };
    out.lines.insert(
        0,
        format!("finalized {done} take(s) at the end of the run ({detail})"),
    );
    out
}

/// `retake finalize`: the end-of-run step for the `.partial` files a crashed run left in
/// `dir`. Dependents are found from the committed takes, as at the start of that run.
/// `_session.take.partial` is completed if the crash left it without a footer (its
/// footer then has `"run_exit": null`, since the run never exited); one with no
/// exchanges is removed and the previous `_session.take` kept, as at the end of a run
/// that made no requests outside tests (ADR 0006 item 15); one a refused
/// recording left (decision D4) refuses the whole step. Other `.partial`
/// files take part when they are sealed (have a footer) and were started no earlier than
/// `_session.take.partial`, i.e. by the same run.
///
/// Limitation: a passing test that made no requests had its take removal pending in
/// memory only; after a crash its previous take stays.
pub fn from_disk(store: &dyn TakeStore, dir: &Path) -> anyhow::Result<Outcome> {
    let mut out = Outcome::default();
    let takes_dir = TakesDir::new(dir);
    let linked = leftovers::linked_dirs(dir)
        .map_err(|e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir)))?;
    out.lines.extend(
        linked
            .iter()
            .map(|l| format!("warning: {l}; nothing in it is finalized")),
    );
    let links = leftovers::links(dir)
        .map_err(|e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir)))?;
    let linked_partials = leftovers::links_ending(&links, leftovers::PARTIAL_SUFFIX);
    out.lines.extend(linked_partials.iter().map(|l| {
        let link = crate::take::files::linked(l);
        format!("warning: {link}; it is not finalized")
    }));
    let session_partial = dir.join(format!("{SESSION_TAKE}.partial"));
    let partials = leftovers::partials(dir)
        .map_err(|e| anyhow::anyhow!("cannot list {}: {e}", crate::escape::path(dir)))?;
    if !crate::take::files::present(&session_partial) {
        out.lines.push(format!(
            "nothing to finalize: no {SESSION_TAKE}.partial in {}",
            crate::escape::path(dir)
        ));
        if !partials.is_empty() {
            out.lines.push(format!(
                "{} other leftover .partial file(s) are not from an unfinished run; \
                 `retake clean` removes them",
                partials.len()
            ));
        }
        return Ok(out);
    }
    if let Ok(Take {
        refused: Some(why), ..
    }) = store.load(&session_partial)
    {
        out.failed = true;
        out.lines.push(format!(
            "nothing finalized: {SESSION_TAKE}.partial is a refused recording ({}), \
             not a crashed one, and a refused recording is never finalized; the previous \
             takes are unchanged",
            crate::escape::line(&why)
        ));
        out.lines.push(
            "re-record to replace them; `retake clean` removes the leftover .partial files".into(),
        );
        return Ok(out);
    }
    let found = dependents::find(store, dir)?;
    out.lines.extend(found.warnings);

    store.complete(&session_partial, &TakeFooter::unfinished_run())?;
    let session_take = store.load(&session_partial).map_err(|e| {
        e.context(format!(
            "cannot read {}",
            crate::escape::path(&session_partial)
        ))
    })?;
    let started = session_take.header.recorded_at;
    let session_empty = session_take.exchanges.is_empty()
        && session_take.unfinished_streams == 0
        && session_take.dropped_exchanges == 0;
    let mut pending = Vec::new();
    let mut left = BTreeMap::new();
    for partial in partials {
        let name = partial.strip_prefix(dir).unwrap_or(&partial);
        let name = PathBuf::from(
            display(name)
                .strip_suffix(".partial")
                .unwrap_or_default()
                .to_owned(),
        );
        if session_empty && name == Path::new(SESSION_TAKE) {
            takes_dir.remove_file(&partial).map_err(|e| {
                anyhow::anyhow!("cannot remove {}: {e}", crate::escape::path(&partial))
            })?;
            pending.push(Pending {
                name,
                step: Step::Keep,
            });
            continue;
        }
        let reason = match store.load(&partial) {
            Err(e) => Some(format!(
                "unreadable: {}",
                crate::escape::line(&format!("{e:#}"))
            )),
            Ok(Take {
                refused: Some(why), ..
            }) => Some(format!("refused: {}", crate::escape::line(&why))),
            Ok(t) if t.footer.is_none() => Some("unfinished (the test never ended)".to_owned()),
            Ok(t) if t.header.recorded_at < started => Some("from an earlier run".to_owned()),
            Ok(_) => None,
        };
        match reason {
            Some(r) => {
                left.insert(name, r);
            }
            None => pending.push(Pending {
                step: Step::Rename(Sealed {
                    path: dir.join(&name),
                    partial,
                    takes_dir: takes_dir.clone(),
                    resource_take: Some(dir.join(crate::resource::RESOURCE_TAKE)),
                }),
                name,
            }),
        }
    }
    let why = |name: &Path| {
        left.get(name)
            .map(|r| format!(".partial {r}"))
            .or_else(|| {
                let partial = dir.join(format!("{}.partial", display(name)));
                linked_partials
                    .contains(&partial)
                    .then(|| ".partial is a symbolic link".to_owned())
            })
            .unwrap_or_else(|| "no .partial left by the run".to_owned())
    };
    let result = end_of_run(&found.dependents, &pending, &takes_dir, why);
    out.lines.extend(result.lines);
    out.failed = result.failed;
    if !out.failed {
        for (name, reason) in &left {
            out.lines
                .push(format!("left in place: {}.partial ({reason})", shown(name)));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dependent(name: &str) -> Dependent {
        Dependent {
            test_id: format!("t.py::{name}"),
            take: PathBuf::from(format!("t.py/{name}.take")),
            ids: Default::default(),
        }
    }

    fn sealed(dir: &Path, name: &str) -> Pending {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let partial = dir.join(format!("{name}.partial"));
        std::fs::write(&partial, format!("new {name}")).unwrap();
        std::fs::write(&path, format!("old {name}")).unwrap();
        Pending {
            name: name.into(),
            step: Step::Rename(Sealed {
                partial,
                path,
                takes_dir: TakesDir::new(dir),
                resource_take: None,
            }),
        }
    }

    fn exchange() -> crate::exchange::Exchange {
        use crate::exchange::{Exchange, Provider, Request, Response, ResponseBody};
        Exchange {
            request: Request {
                provider: Provider::Anthropic,
                method: "POST".into(),
                path: "/v1/messages".into(),
                query: None,
                headers: vec![("content-type".into(), "application/json".into())],
                body: r#"{"model":"m","messages":[{"role":"user","content":"setup"}]}"#.into(),
            },
            response: Response {
                status: 200,
                headers: vec![],
                body: ResponseBody::Full(r#"{"id":"msg_0123456789abcdefgh","content":[]}"#.into()),
            },
        }
    }

    #[test]
    fn a_kept_session_needs_no_dependents() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join(SESSION_TAKE), "old _session.take").unwrap();
        let deps = [dependent("test_a"), dependent("test_b")];
        let pending = vec![
            Pending {
                name: SESSION_TAKE.into(),
                step: Step::Keep,
            },
            sealed(d, "t.py/test_c.take"),
        ];
        let out = end_of_run(&deps, &pending, &TakesDir::new(d), |_| unreachable!());
        assert!(!out.failed, "{:?}", out.lines);
        assert_eq!(
            out.lines[0],
            "finalized 1 take(s) at the end of the run (_session.take kept: no requests \
             outside tests, so its 2 dependent(s) still match it)"
        );
        assert_eq!(
            std::fs::read_to_string(d.join(SESSION_TAKE)).unwrap(),
            "old _session.take"
        );
        assert_eq!(
            std::fs::read_to_string(d.join("t.py/test_c.take")).unwrap(),
            "new t.py/test_c.take"
        );
    }

    #[test]
    fn renames_all_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let deps = [dependent("test_a"), dependent("test_b")];
        let mut pending = vec![sealed(d, SESSION_TAKE), sealed(d, "t.py/test_a.take")];
        let out = end_of_run(&deps, &pending, &TakesDir::new(d), |_| "not run".into());
        assert!(out.failed);
        let text = out.lines.join("\n");
        assert!(
            text.contains("t.py::test_b (t.py/test_b.take): not run"),
            "{text}"
        );
        assert!(!text.contains("t.py::test_a"), "{text}");
        assert_eq!(
            std::fs::read_to_string(d.join(SESSION_TAKE)).unwrap(),
            "old _session.take"
        );

        let only_tests = [sealed(d, "t.py/test_a.take"), sealed(d, "t.py/test_b.take")];
        let out = end_of_run(&deps, &only_tests, &TakesDir::new(d), |_| "refused".into());
        assert!(out.failed);
        assert!(out.lines[1].contains("_session.take was not re-recorded: refused"));

        pending.push(sealed(d, "t.py/test_b.take"));
        std::fs::write(d.join("t.py/gone.take"), "stale").unwrap();
        pending.push(Pending {
            name: "t.py/gone.take".into(),
            step: Step::Remove(d.join("t.py/gone.take")),
        });
        let out = end_of_run(&deps, &pending, &TakesDir::new(d), |_| unreachable!());
        assert!(!out.failed, "{:?}", out.lines);
        assert!(
            out.lines[0].starts_with("finalized 4 take(s)"),
            "{:?}",
            out.lines
        );
        assert_eq!(
            std::fs::read_to_string(d.join("t.py/test_b.take")).unwrap(),
            "new t.py/test_b.take"
        );
        assert!(!d.join("t.py/gone.take").exists());
        assert!(leftovers::partials(d).unwrap().is_empty());
    }

    #[test]
    fn from_disk_completes_crashed_partials_and_refuses_refused_ones() {
        use crate::take::TakeHeader;
        use crate::take::jsonl::JsonlTakeStore;
        use std::time::SystemTime;
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let store = JsonlTakeStore::default();
        let open = |name: &str| {
            std::fs::create_dir_all(d.join(name).parent().unwrap()).unwrap();
            let header = TakeHeader::new(SystemTime::now(), Some(name.to_owned()));
            store.create(&d.join(name), &header).unwrap()
        };
        let mut session = open(SESSION_TAKE);
        session.append(&exchange()).unwrap();
        drop(session);
        drop(open("t.py/unfinished.take"));
        open("t.py/refused.take")
            .keep("account error: #0 (401)")
            .unwrap();
        let out = from_disk(&store, d).unwrap();
        assert!(!out.failed, "{:?}", out.lines);
        let text = out.lines.join("\n");
        assert!(
            text.contains(
                "left in place: t.py/refused.take.partial (refused: account error: #0 (401))"
            ),
            "{text}"
        );
        assert!(
            text.contains("left in place: t.py/unfinished.take.partial (unfinished"),
            "{text}"
        );
        assert!(
            d.join(SESSION_TAKE).exists(),
            "the crashed one is finalized"
        );

        std::fs::remove_file(d.join(SESSION_TAKE)).unwrap();
        open(SESSION_TAKE).keep("account error: #0 (401)").unwrap();
        let out = from_disk(&store, d).unwrap();
        assert!(out.failed);
        assert!(
            out.lines[0].contains("_session.take.partial is a refused recording"),
            "{:?}",
            out.lines
        );
        assert!(!d.join(SESSION_TAKE).exists());

        std::fs::remove_file(d.join(format!("{SESSION_TAKE}.partial"))).unwrap();
        open(SESSION_TAKE).keep("\u{1b}]0;X\u{7}\nforged").unwrap();
        open("t.py/refused.take").keep("\u{202e}x").unwrap();
        let out = from_disk(&store, d).unwrap();
        let text = out.lines.join("\n");
        assert!(text.contains("(\\x1b]0;X\\x07\\x0aforged)"), "{text}");
        assert!(!text.lines().any(|l| l.starts_with("forged")), "{text}");
        std::fs::remove_file(d.join(format!("{SESSION_TAKE}.partial"))).unwrap();
        let mut session = open(SESSION_TAKE);
        session.append(&exchange()).unwrap();
        drop(session);
        let out = from_disk(&store, d).unwrap();
        let text = out.lines.join("\n");
        assert!(text.contains("(refused: \\u{202e}x)"), "{text}");
    }

    #[test]
    fn from_disk_keeps_the_session_take_when_the_crashed_run_made_no_session_requests() {
        use crate::take::TakeHeader;
        use crate::take::jsonl::JsonlTakeStore;
        use std::time::{Duration, SystemTime};
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let store = JsonlTakeStore::default();
        let earlier = SystemTime::now() - Duration::from_secs(60);
        let mut previous = store
            .create(
                &d.join(SESSION_TAKE),
                &TakeHeader::new(earlier, Some("_session".into())),
            )
            .unwrap();
        previous.append(&exchange()).unwrap();
        previous.finish(&TakeFooter::run_exit(0)).unwrap();
        let before = std::fs::read(d.join(SESSION_TAKE)).unwrap();

        let open = |name: &str| {
            std::fs::create_dir_all(d.join(name).parent().unwrap()).unwrap();
            let header = TakeHeader::new(SystemTime::now(), Some(name.to_owned()));
            store.create(&d.join(name), &header).unwrap()
        };
        drop(open(SESSION_TAKE));
        let mut test = open("t.py/test_c.take");
        test.append(&exchange()).unwrap();
        test.seal(&TakeFooter::outcome(crate::take::TestOutcome::Passed))
            .unwrap();

        let out = from_disk(&store, d).unwrap();
        assert!(!out.failed, "{:?}", out.lines);
        assert!(
            out.lines.join("\n").contains("_session.take kept"),
            "{:?}",
            out.lines
        );
        assert_eq!(std::fs::read(d.join(SESSION_TAKE)).unwrap(), before);
        assert!(d.join("t.py/test_c.take").exists());
        assert!(leftovers::partials(d).unwrap().is_empty());
    }
}
