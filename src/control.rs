//! Takes per test and the plugin control protocol (ADR 0002, 0003, 0006).
//!
//! [`Takes`] decides where each provider request's exchange goes (record) or comes from
//! (replay):
//!
//! - Until a test-runner plugin calls `hello`, everything uses `_main.take`, as without a
//!   plugin (ADR 0002 item 6).
//! - After `hello`, a request carrying the test-ID header ([`TEST_HEADER`]) uses that
//!   test's take, opened by `test/begin` and closed by `test/end`; a request without it
//!   uses `_session.take` (ADR 0006 items 10 and 15).
//!
//! The HTTP side of the protocol (`/_retake/hello`, `/_retake/v1/test/begin`,
//! `/_retake/v1/test/end`) is in [`handle`].

use crate::dependents::Dependent;
use crate::errors::{ErrorTracker, ExpectedError, SharedErrors, Verdict};
use crate::finalize::{Pending, Step};
use crate::matcher::{MatchStats, MatcherCtor, MatcherReport};
use crate::naming;
use crate::proxy::{SharedMatcher, SharedWriter};
use crate::take::{SESSION_TEST_ID, TakeFooter, TakeHeader, TakeStore, TakeWriter, TestOutcome};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::sync::watch;

/// Request header naming the test a provider request belongs to (ADR 0006 item 10, name
/// still provisional there). The value is the full test ID as sent in `test/begin`.
pub const TEST_HEADER: &str = "x-retake-test";

/// Oldest and newest control protocol versions this proxy speaks (ADR 0006 items 4–6).
pub const PROTOCOL_VERSIONS: (u32, u32) = (1, 1);

/// Default for how long `test/end` waits for the test's requests in flight (ADR 0006
/// item 11).
pub const DEFAULT_INFLIGHT_TIMEOUT: Duration = Duration::from_secs(120);

/// File name of the take for requests outside any test while a plugin is active.
pub const SESSION_TAKE: &str = "_session.take";

/// Where one take's exchanges go (record) or come from (replay).
#[derive(Clone)]
pub enum Sink {
    Record {
        writer: SharedWriter,
        /// `None` with `--allow-errors`.
        errors: Option<SharedErrors>,
    },
    Replay {
        /// `None` when there is no take to replay; requests then fail with `missing`.
        matcher: Option<SharedMatcher>,
        missing: String,
    },
}

/// The run-wide settings that decide how takes are opened and closed.
pub enum Kind {
    Record {
        store: Arc<dyn TakeStore>,
        /// `--allow-errors`: keep every error response.
        allow_errors: bool,
        /// `--keep-failed`: keep failed tests' takes, marked `outcome: failed`.
        keep_failed: bool,
    },
    Replay {
        store: Arc<dyn TakeStore>,
        matcher: MatcherCtor,
        /// `--allow-failed`: replay takes marked `outcome: failed`.
        allow_failed: bool,
    },
}

/// One test's take while the test runs.
pub struct Test {
    pub id: String,
    /// Relative to the takes directory, for messages.
    pub name: PathBuf,
    sink: Sink,
    keep_failed: bool,
    /// Set by `test/end`; later requests are late (ADR 0006 item 14). Changed only while
    /// holding [`Test::gate`], so a request either counts as in flight or is late.
    ended: AtomicBool,
    gate: Mutex<()>,
    inflight: watch::Sender<usize>,
    /// Replay requests of this test that got no recorded response.
    no_match: AtomicUsize,
    /// Requests routed to this test, finished or not.
    requests: AtomicUsize,
}

/// Keeps a request counted as in flight for its test until dropped (after the response
/// body, streamed or not, is done).
pub struct InFlight(Arc<Test>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.inflight.send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// Where a provider request goes.
pub enum Route {
    Take {
        sink: Sink,
        /// `Some` for a request of a test: holds the test's in-flight count.
        inflight: Option<InFlight>,
    },
    /// Refused with a provider-style error (`status`, `error_type`, message).
    Refuse(u16, &'static str, String),
}

/// What happened to one test's take, for the run summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestResult {
    pub id: String,
    pub name: PathBuf,
    pub summary: String,
    /// Retake's part failed for this test (refused recording, unused or unmatched
    /// exchanges in replay, write error).
    pub failed: bool,
}

#[derive(Default)]
struct Registry {
    session: Option<Sink>,
    tests: HashMap<String, Arc<Test>>,
    /// Lower-cased take path → test ID, to refuse two tests sharing a file on
    /// case-insensitive file systems. Includes tests still opening their take.
    paths: HashMap<String, String>,
    /// Test IDs whose `test/begin` is opening their take: reserved, with their path in
    /// [`Registry::paths`], so that a concurrent begin is refused.
    opening: HashSet<String>,
    /// Late requests as `test ID: METHOD /path` (ADR 0006 item 14).
    late: Vec<String>,
    results: Vec<TestResult>,
    /// Takes sealed and waiting for the end of the run (ADR 0007 item 12).
    pending: Vec<Pending>,
    /// Why `_session.take` was not re-recorded, when it was not.
    session_note: Option<String>,
}

/// All takes of one run, and the plugin's state.
pub struct Takes {
    kind: Kind,
    dir: PathBuf,
    /// `RETAKE_TOKEN` (ADR 0006 item 3).
    pub token: String,
    pub inflight_timeout: Duration,
    main: Sink,
    plugin: AtomicBool,
    registry: Mutex<Registry>,
    /// Matches in the run's test takes and `_session.take` (ADR 0008 item 17).
    stats: Mutex<MatchStats>,
    /// Stale takes replayed in this run (ADR 0010 item 4), as (path, reason).
    stale: Mutex<Vec<(PathBuf, String)>>,
    /// Record runs where `_session.take` has these dependents finalize every take at the
    /// end of the run instead of per test (ADR 0007 item 12).
    deferred: Option<Vec<Dependent>>,
    /// Tests: called by `test/begin` with the test ID after its checks, before it opens
    /// the take.
    #[cfg(test)]
    before_open: Mutex<Option<BeginHook>>,
}

#[cfg(test)]
type BeginHook = Arc<dyn Fn(&str) + Send + Sync>;

/// A fresh per-run token: 128 bits from the operating system's CSPRNG, in hex. It is the
/// only authentication of the control endpoints (ADR 0006 item 3).
pub fn new_token() -> String {
    let mut bytes = [0u8; 16];
    // The OS generator does not fail on supported platforms once the process runs; if
    // it does, no run can be authenticated, so stop.
    getrandom::fill(&mut bytes).expect("the operating system's random number generator failed");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `header` is `Bearer <token>`, compared in constant time: how long the check
/// takes does not depend on how much of the token a caller guessed.
fn bearer_matches(header: Option<&[u8]>, token: &str) -> bool {
    let Some(header) = header else {
        return false;
    };
    let expected = format!("Bearer {token}");
    if header.len() != expected.len() {
        return false;
    }
    let diff = header
        .iter()
        .zip(expected.as_bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    std::hint::black_box(diff) == 0
}

/// Decodes the test-ID header: the test ID as UTF-8 with `%XX` escapes (plugins escape
/// `%` and every byte outside printable ASCII, since header values must be ASCII).
pub fn decode_test_header(value: &[u8]) -> Option<String> {
    let mut out = Vec::with_capacity(value.len());
    let mut i = 0;
    while i < value.len() {
        if value[i] == b'%' {
            let hex = value.get(i + 1..i + 3)?;
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(value[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A panic while holding the lock leaves plain data behind; keep going.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `path` with `/` separators, for messages and protocol replies.
fn display(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

impl Takes {
    /// `main` is `_main.take`'s sink, opened by the caller. `token` is the run's
    /// `RETAKE_TOKEN` ([`new_token`]); the caller needs it first to redact it.
    pub fn new(
        kind: Kind,
        dir: PathBuf,
        main: Sink,
        inflight_timeout: Duration,
        token: String,
    ) -> Takes {
        Takes {
            kind,
            dir,
            token,
            inflight_timeout,
            main,
            plugin: AtomicBool::new(false),
            registry: Mutex::new(Registry::default()),
            stats: Mutex::new(MatchStats::default()),
            stale: Mutex::new(Vec::new()),
            deferred: None,
            #[cfg(test)]
            before_open: Mutex::new(None),
        }
    }

    /// Finalizes every take at the end of the run, because `_session.take` has
    /// `dependents` (ADR 0007 item 12). Record runs only; nothing changes when
    /// `dependents` is empty.
    pub fn finalize_at_end(mut self, dependents: Vec<Dependent>) -> Takes {
        if self.is_record() && !dependents.is_empty() {
            self.deferred = Some(dependents);
        }
        self
    }

    fn defer(&self, name: &Path, step: Step) {
        lock(&self.registry).pending.push(Pending {
            name: name.to_path_buf(),
            step,
        });
    }

    /// Whether a plugin has called `hello` in this run.
    pub fn plugin_active(&self) -> bool {
        self.plugin.load(Ordering::SeqCst)
    }

    /// Where a provider request carrying test ID `test` (if any) goes. `what` (method and
    /// path) is for the late-request list.
    pub fn route(&self, test: Option<&str>, what: &str) -> Route {
        if !self.plugin_active() {
            return Route::Take {
                sink: self.main.clone(),
                inflight: None,
            };
        }
        let mut registry = lock(&self.registry);
        let Some(id) = test else {
            let sink = registry
                .session
                .clone()
                .unwrap_or_else(|| self.main.clone());
            return Route::Take {
                sink,
                inflight: None,
            };
        };
        let Some(test) = registry.tests.get(id).cloned() else {
            return Route::Refuse(
                400,
                "retake_unknown_test",
                format!("Retake has no test {id:?}: the plugin did not begin it"),
            );
        };
        let _gate = lock(&test.gate);
        if test.ended.load(Ordering::SeqCst) {
            registry.late.push(format!("{id}: {what}"));
            return Route::Refuse(
                400,
                "retake_test_finished",
                format!(
                    "test {id:?} has already ended; this request came from work that \
                     outlived its test"
                ),
            );
        }
        test.inflight.send_modify(|n| *n += 1);
        test.requests.fetch_add(1, Ordering::SeqCst);
        Route::Take {
            sink: test.sink.clone(),
            inflight: Some(InFlight(Arc::clone(&test))),
        }
    }

    /// Counts a replay request of `inflight`'s test that got no recorded response.
    pub fn no_match(inflight: &Option<InFlight>) {
        if let Some(InFlight(test)) = inflight {
            test.no_match.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// A refused control call: HTTP status, error type, message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal(pub u16, pub &'static str, pub String);

impl Takes {
    /// Opens the take at `name` (relative to the takes directory) for `test_id`.
    /// Returns the sink and, in replay, the take's `recorded_at`. Blocking I/O.
    fn open(
        &self,
        name: &Path,
        test_id: &str,
        expect_errors: Vec<ExpectedError>,
    ) -> Result<(Sink, Option<SystemTime>), Refusal> {
        let path = self.dir.join(name);
        let unusable = |e: anyhow::Error| {
            Refusal(
                409,
                "retake_take_unusable",
                format!("{}: {e:#}", path.display()),
            )
        };
        match &self.kind {
            Kind::Record {
                store,
                allow_errors,
                ..
            } => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| unusable(e.into()))?;
                }
                let header = TakeHeader::new(SystemTime::now(), Some(test_id.to_owned()));
                let writer = store.create(&path, &header).map_err(unusable)?;
                let errors = (!allow_errors)
                    .then(|| Arc::new(Mutex::new(ErrorTracker::expecting(expect_errors))));
                let sink = Sink::Record {
                    writer: Arc::new(Mutex::new(Some(writer))),
                    errors,
                };
                Ok((sink, None))
            }
            Kind::Replay {
                store,
                matcher,
                allow_failed,
            } => {
                if !path.exists() {
                    let missing = format!(
                        "no take recorded for {test_id:?} (looked for {}); record it with \
                         `retake record`",
                        path.display()
                    );
                    return Ok((
                        Sink::Replay {
                            matcher: None,
                            missing,
                        },
                        None,
                    ));
                }
                let take = store.load(&path).map_err(unusable)?;
                let Some(footer) = &take.footer else {
                    return Err(unusable(anyhow::anyhow!(
                        "incomplete (no footer record); re-record it or repair the file"
                    )));
                };
                if footer.outcome == Some(TestOutcome::Failed) && !allow_failed {
                    return Err(Refusal(
                        409,
                        "retake_failed_take",
                        format!(
                            "{} was recorded from a failed test (kept with --keep-failed); \
                             pass --allow-failed to replay it",
                            path.display()
                        ),
                    ));
                }
                // ADR 0002 item 6: `_session.take` carries the run's exit, like `_main.take`.
                if let Some(warning) = footer.run_warning(&path) {
                    eprintln!("retake: warning: {warning}");
                }
                // ADR 0004 item 5, as for `_main.take`.
                if let Some(warning) = take.unfinished_warning(&path) {
                    eprintln!("retake: warning: {warning}");
                }
                let recorded_at = take.header.recorded_at;
                let by_version =
                    crate::staleness::by_version(take.header.retake_version.as_deref());
                let matcher = matcher(take).map_err(unusable)?;
                if let Some(reason) = by_version {
                    lock(&self.stale).push((path.clone(), reason));
                }
                let sink = Sink::Replay {
                    matcher: Some(Arc::new(Mutex::new(matcher))),
                    missing: String::new(),
                };
                Ok((sink, Some(recorded_at)))
            }
        }
    }

    /// `hello` (ADR 0006 item 4): from now on requests are attributed to tests, and
    /// requests without a test ID go to `_session.take`, opened here. Blocking I/O.
    pub fn hello(&self) -> Result<(), Refusal> {
        let mut registry = lock(&self.registry);
        if registry.session.is_none() {
            let (sink, _) = self.open(Path::new(SESSION_TAKE), SESSION_TEST_ID, Vec::new())?;
            registry.session = Some(sink);
        }
        self.plugin.store(true, Ordering::SeqCst);
        Ok(())
    }
}

/// Body of `POST /_retake/v1/test/begin` (ADR 0006 item 7).
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct Begin {
    pub id: String,
    #[serde(default)]
    pub cassette_name: Option<String>,
    #[serde(default)]
    pub options: BeginOptions,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct BeginOptions {
    /// Keep this test's take even if it fails, like `--keep-failed`.
    #[serde(default)]
    pub keep_failed: bool,
    /// Statuses, and error types of `error` events in a stream, recorded as-is instead of
    /// refusing or dropping them (ADR 0003 item 4, ADR 0006 item 7).
    #[serde(default)]
    pub expect_errors: Vec<ExpectedError>,
}

/// Reply to `test/begin`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BeginReply {
    /// The take's path relative to the takes directory, `/`-separated.
    pub take: String,
    /// Replay only: when the take was recorded (ADR 0006 item 7), for time freezing.
    pub recorded_at: Option<String>,
}

/// Body of `POST /_retake/v1/test/end` (ADR 0006 item 9).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct End {
    pub id: String,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Passed,
    Failed,
    /// Recording discards what the test recorded and keeps its previous take; replay
    /// does not check its take for unused exchanges (ADR 0006 item 9).
    Skipped,
}

/// Reply to `test/end`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct EndReply {
    pub take: String,
    /// What happened to the take, e.g. `recorded 2 exchange(s)`.
    pub result: String,
    /// Reasons the plugin must fail the test even if it passed: a refused recording,
    /// unused or unmatched exchanges in replay (ADR 0007 item 9).
    pub failures: Vec<String>,
}

impl Takes {
    /// `test/begin`: opens the test's take. A refusal fails the run too, since the
    /// plugin fails the test. Blocking I/O.
    pub fn begin(&self, begin: Begin) -> Result<BeginReply, Refusal> {
        let id = begin.id.clone();
        let name = begin
            .cassette_name
            .clone()
            .unwrap_or_else(|| display(&naming::derived(&id)));
        self.begin_test(begin)
            .inspect_err(|Refusal(_, _, message)| {
                lock(&self.registry).results.push(TestResult {
                    id,
                    name: PathBuf::from(name),
                    summary: format!("not started: {message}"),
                    failed: true,
                });
            })
    }

    fn begin_test(&self, begin: Begin) -> Result<BeginReply, Refusal> {
        if !self.plugin_active() {
            return Err(Refusal(
                409,
                "retake_no_hello",
                "call /_retake/hello before beginning tests".into(),
            ));
        }
        let name = match &begin.cassette_name {
            Some(n) => naming::explicit(n).map_err(|e| Refusal(400, "retake_bad_name", e))?,
            None => naming::derived(&begin.id),
        };
        let key = display(&name).to_lowercase();
        {
            let mut registry = lock(&self.registry);
            if registry.tests.contains_key(&begin.id) || registry.opening.contains(&begin.id) {
                return Err(Refusal(
                    409,
                    "retake_test_repeated",
                    format!(
                        "test {:?} already ran in this run; Retake records each test once \
                         per run (reruns are not supported yet)",
                        begin.id
                    ),
                ));
            }
            if let Some(other) = registry.paths.get(&key) {
                return Err(Refusal(
                    409,
                    "retake_name_collision",
                    format!(
                        "test {:?} would use {}, which test {other:?} already uses in this \
                         run (names that differ only in case share a file on some file \
                         systems); give one of them an explicit take name",
                        begin.id,
                        display(&name)
                    ),
                ));
            }
            // Reserved under the same lock as the checks, so that a concurrent begin
            // (pytest-xdist workers) sees them while this one opens the take.
            registry.paths.insert(key.clone(), begin.id.clone());
            registry.opening.insert(begin.id.clone());
        }
        #[cfg(test)]
        {
            let hook = lock(&self.before_open).clone();
            if let Some(hook) = hook {
                hook(&begin.id);
            }
        }
        let (sink, recorded_at) = match self.open(&name, &begin.id, begin.options.expect_errors) {
            Ok(opened) => opened,
            Err(refusal) => {
                let mut registry = lock(&self.registry);
                registry.paths.remove(&key);
                registry.opening.remove(&begin.id);
                return Err(refusal);
            }
        };
        let keep_failed = begin.options.keep_failed
            || matches!(
                self.kind,
                Kind::Record {
                    keep_failed: true,
                    ..
                }
            );
        let test = Arc::new(Test {
            id: begin.id.clone(),
            name: name.clone(),
            sink,
            keep_failed,
            ended: AtomicBool::new(false),
            gate: Mutex::new(()),
            inflight: watch::Sender::new(0),
            no_match: AtomicUsize::new(0),
            requests: AtomicUsize::new(0),
        });
        let mut registry = lock(&self.registry);
        registry.opening.remove(&begin.id);
        registry.tests.insert(begin.id, test);
        let recorded_at = match recorded_at {
            Some(t) => Some(crate::take::jsonl::format_time(t).map_err(|e| {
                Refusal(409, "retake_take_unusable", format!("recorded_at: {e:#}"))
            })?),
            None => None,
        };
        Ok(BeginReply {
            take: display(&name),
            recorded_at,
        })
    }
}

impl Takes {
    /// `test/end`: waits for the test's requests in flight (ADR 0006 item 11), then
    /// finalizes or discards its take (ADR 0003 items 2–3) in record mode, or checks for
    /// unused exchanges (ADR 0007 item 9) in replay mode.
    pub async fn end(self: &Arc<Self>, end: End) -> Result<EndReply, Refusal> {
        let test = lock(&self.registry).tests.get(&end.id).cloned();
        let Some(test) = test else {
            return Err(Refusal(
                404,
                "retake_unknown_test",
                format!(
                    "Retake has no test {:?}: the plugin did not begin it",
                    end.id
                ),
            ));
        };
        {
            let _gate = lock(&test.gate);
            if test.ended.swap(true, Ordering::SeqCst) {
                return Err(Refusal(
                    409,
                    "retake_test_ended",
                    format!("test {:?} has already ended", end.id),
                ));
            }
        }
        let mut rx = test.inflight.subscribe();
        let idle = tokio::time::timeout(self.inflight_timeout, rx.wait_for(|n| *n == 0))
            .await
            .is_ok();
        let abandoned = if idle { 0 } else { *test.inflight.borrow() };
        let outcome = end.outcome;
        let takes = Arc::clone(self);
        let closing = Arc::clone(&test);
        let reply = tokio::task::spawn_blocking(move || takes.close(&closing, outcome, abandoned))
            .await
            .map_err(|e| Refusal(500, "retake_internal_error", e.to_string()))?;
        let mut registry = lock(&self.registry);
        let mut summary = reply.result.clone();
        for failure in &reply.failures {
            summary.push_str(&format!("; {failure}"));
        }
        registry.results.push(TestResult {
            id: test.id.clone(),
            name: test.name.clone(),
            summary,
            failed: !reply.failures.is_empty(),
        });
        Ok(reply)
    }

    /// The blocking part of [`Takes::end`]. `abandoned` requests were still in flight when
    /// the in-flight timeout expired.
    fn close(&self, test: &Test, outcome: Outcome, abandoned: usize) -> EndReply {
        let mut failures = Vec::new();
        let result = match &test.sink {
            Sink::Record { writer, errors } => {
                let writer = lock(writer).take();
                let verdict = match errors {
                    Some(e) => lock(e).verdict(),
                    None => Verdict::default(),
                };
                let Some(writer) = writer else {
                    failures.push("the take writer was lost after an earlier error".into());
                    return self.reply(test, "not written".into(), failures);
                };
                let exchanges = writer.exchanges();
                let (result, keep) = if outcome == Outcome::Skipped {
                    // A skip must never destroy a take (ADR 0006 item 9).
                    (
                        "test skipped; recording discarded, previous take kept".into(),
                        false,
                    )
                } else if let Some(reasons) = refusals(&verdict, writer.as_ref()) {
                    failures.push(format!("recording refused: {reasons}"));
                    // Decision D4: the `.partial` is kept for debugging.
                    let kept = match writer.keep(&reasons) {
                        Ok(l) => l.describe(),
                        Err(e) => format!("its .partial could not be kept: {e:#}"),
                    };
                    let mut result = format!("recording refused; previous take kept; {kept}");
                    for line in &verdict.dropped {
                        result.push_str(&format!("; dropped {line}"));
                    }
                    return self.reply(test, self.abandoned(result, abandoned), failures);
                } else if outcome == Outcome::Failed && !test.keep_failed {
                    (
                        "test failed; recording discarded, previous take kept".into(),
                        false,
                    )
                } else if test.requests.load(Ordering::SeqCst) == 0 && outcome == Outcome::Passed {
                    // The test no longer calls the API: its previous take is stale and
                    // would fail replay with unused exchanges.
                    let path = self.dir.join(&test.name);
                    if self.deferred.is_some() {
                        self.defer(&test.name, Step::Remove(path));
                        (
                            "no requests; previous take removed at the end of the run".into(),
                            false,
                        )
                    } else {
                        let resource_take = self.dir.join(crate::resource::RESOURCE_TAKE);
                        if let Err(e) =
                            crate::resource::stash_superseded(&path, None, &resource_take)
                        {
                            failures.push(format!("{e:#}"));
                        }
                        match std::fs::remove_file(&path) {
                            Ok(()) => ("no requests; previous take removed".into(), false),
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                                ("no requests; nothing written".into(), false)
                            }
                            Err(e) => {
                                failures.push(format!("could not remove {}: {e}", path.display()));
                                ("no requests; previous take not removed".into(), false)
                            }
                        }
                    }
                } else if exchanges == 0 {
                    (
                        "no completed exchanges; nothing written, previous take kept".into(),
                        false,
                    )
                } else if outcome == Outcome::Failed {
                    (
                        format!("recorded {exchanges} exchange(s), marked outcome: failed"),
                        true,
                    )
                } else {
                    (format!("recorded {exchanges} exchange(s)"), true)
                };
                let footer = if outcome == Outcome::Failed {
                    TestOutcome::Failed
                } else {
                    TestOutcome::Passed
                };
                let done = match (keep, self.deferred.is_some()) {
                    (true, false) => writer.finish(&TakeFooter::outcome(footer)),
                    // ADR 0007 item 12: renamed at the end of the run.
                    (true, true) => writer
                        .seal(&TakeFooter::outcome(footer))
                        .map(|sealed| self.defer(&test.name, Step::Rename(sealed))),
                    (false, _) => writer.discard(),
                };
                let result = if keep && self.deferred.is_some() {
                    format!("{result}; waiting for the end of the run")
                } else {
                    result
                };
                if let Err(e) = done {
                    failures.push(format!("could not write {}: {e:#}", display(&test.name)));
                }
                let mut result = result;
                for line in &verdict.dropped {
                    result.push_str(&format!("; dropped {line}"));
                }
                result
            }
            Sink::Replay { matcher, .. } => {
                let report = match matcher {
                    Some(m) => lock(m).finish(),
                    None => MatcherReport::default(),
                };
                lock(&self.stats).add(&report.stats);
                self.note_stale(&self.dir.join(&test.name), &report.stale);
                let mut result = "replayed".to_owned();
                if outcome == Outcome::Skipped {
                    // Not checked for unused exchanges (ADR 0006 item 9).
                    result = "test skipped".to_owned();
                } else if report.failed {
                    failures.extend(report.lines);
                } else {
                    for line in report.lines {
                        result.push_str(&format!("; {line}"));
                    }
                }
                let no_match = test.no_match.load(Ordering::SeqCst);
                if no_match > 0 {
                    failures.push(format!("{no_match} request(s) had no recorded response"));
                }
                if !failures.is_empty() {
                    result = "replay failed".to_owned();
                }
                result
            }
        };
        self.reply(test, self.abandoned(result, abandoned), failures)
    }

    /// ADR 0006 item 12: completed exchanges are finalized; the unfinished ones are
    /// dropped and show up on replay as late requests.
    fn abandoned(&self, result: String, abandoned: usize) -> String {
        if abandoned > 0 {
            format!(
                "{result}; {abandoned} request(s) still in flight {}s after the test ended \
                 were dropped",
                self.inflight_timeout.as_secs()
            )
        } else {
            result
        }
    }

    fn reply(&self, test: &Test, result: String, failures: Vec<String>) -> EndReply {
        EndReply {
            take: display(&test.name),
            result,
            failures,
        }
    }
}

/// What [`Takes::finish_run`] reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunReport {
    /// Summary lines, without the `retake: ` prefix.
    pub lines: Vec<String>,
    /// Retake's part of the run failed (per-test failures, refused or unwritable
    /// `_session.take`, late requests with `--fail-on-late-requests`).
    pub failed: bool,
    /// Matches in the test takes and `_session.take` (replay).
    pub stats: MatchStats,
    /// Stale test takes and `_session.take` (replay), as (path, reason).
    pub stale: Vec<(PathBuf, String)>,
}

impl Takes {
    /// At the end of the run: closes `_session.take` (record: footer with `run_exit`;
    /// replay: unused-exchange warnings), and reports per-test results, tests that never
    /// ended and late requests. Blocking I/O. Does nothing about `_main.take`.
    pub fn finish_run(&self, run_exit: i32, fail_on_late: bool) -> RunReport {
        let mut report = RunReport::default();
        if !self.plugin_active() {
            return report;
        }
        let mut registry = lock(&self.registry);
        if let Some(session) = registry.session.take() {
            self.finish_session(session, run_exit, &mut registry, &mut report);
        }
        let mut results = std::mem::take(&mut registry.results);
        results.sort_by(|a, b| a.name.cmp(&b.name));
        let what = if self.is_record() {
            "recorded"
        } else {
            "replayed"
        };
        report
            .lines
            .push(format!("{} test take(s) {what}:", results.len()));
        for r in &results {
            let mark = if r.failed { "FAILED " } else { "" };
            report
                .lines
                .push(format!("  {mark}{}: {}", display(&r.name), r.summary));
            report.failed |= r.failed;
        }
        let mut unended: Vec<&Arc<Test>> = registry
            .tests
            .values()
            .filter(|t| !t.ended.load(Ordering::SeqCst))
            .collect();
        unended.sort_by(|a, b| a.name.cmp(&b.name));
        for test in unended {
            let left = if self.is_record() {
                format!("; {}.partial left in place", display(&test.name))
            } else {
                String::new()
            };
            report
                .lines
                .push(format!("test {:?} began but never ended{left}", test.id));
            report.failed = true;
        }
        if !registry.late.is_empty() {
            report.lines.push(format!(
                "{} late request(s) rejected (sent after their test ended):",
                registry.late.len()
            ));
            for late in &registry.late {
                report.lines.push(format!("  {late}"));
            }
            report.failed |= fail_on_late;
        }
        if let Some(dependents) = &self.deferred {
            // ADR 0007 item 12: all takes or none.
            let pending = std::mem::take(&mut registry.pending);
            let session_note = registry.session_note.clone().unwrap_or_default();
            let ran: HashMap<&Path, &str> = results
                .iter()
                .map(|r| (r.name.as_path(), r.summary.as_str()))
                .collect();
            let unended: Vec<&Path> = registry
                .tests
                .values()
                .filter(|t| !t.ended.load(Ordering::SeqCst))
                .map(|t| t.name.as_path())
                .collect();
            let why = |name: &Path| {
                if name == Path::new(SESSION_TAKE) {
                    session_note.clone()
                } else if unended.contains(&name) {
                    "began but never ended".to_owned()
                } else {
                    ran.get(name)
                        .map_or("not run".to_owned(), |s| (*s).to_owned())
                }
            };
            let resource_take = self.dir.join(crate::resource::RESOURCE_TAKE);
            let outcome =
                crate::finalize::end_of_run(dependents, &pending, Some(&resource_take), why);
            report.lines.extend(outcome.lines);
            report.failed |= outcome.failed;
        }
        report.stats = lock(&self.stats).clone();
        report.stale = lock(&self.stale).clone();
        report
    }

    fn note_stale(&self, path: &Path, reasons: &[String]) {
        let mut stale = lock(&self.stale);
        for reason in reasons {
            stale.push((path.to_owned(), reason.clone()));
        }
    }

    fn is_record(&self) -> bool {
        matches!(self.kind, Kind::Record { .. })
    }

    fn finish_session(
        &self,
        session: Sink,
        run_exit: i32,
        registry: &mut Registry,
        report: &mut RunReport,
    ) {
        let path = self.dir.join(SESSION_TAKE);
        let deferred = self.deferred.is_some();
        registry.session_note = Some("its recording was not finished".into());
        match session {
            Sink::Record { writer, errors } => {
                let Some(writer) = lock(&writer).take() else {
                    report.lines.push(format!(
                        "{} was lost after an earlier error",
                        path.display()
                    ));
                    registry.session_note = Some("lost after an earlier error".into());
                    report.failed = true;
                    return;
                };
                let verdict = errors.map(|e| lock(&e).verdict()).unwrap_or_default();
                let exchanges = writer.exchanges();
                let result = if let Some(reasons) = refusals(&verdict, writer.as_ref()) {
                    report.failed = true;
                    report.lines.push(format!(
                        "recording of {} refused; previous take kept: {reasons}",
                        path.display(),
                    ));
                    registry.session_note = Some("its recording was refused".into());
                    // Decision D4: the `.partial` is kept for debugging.
                    writer
                        .keep(&reasons)
                        .map(|l| report.lines.push(format!("  {}", l.describe())))
                } else if exchanges == 0 && deferred {
                    // Removed at the end of the run (ADR 0007 item 12).
                    writer.discard().map(|()| {
                        registry.pending.push(Pending {
                            name: SESSION_TAKE.into(),
                            step: Step::Remove(path.clone()),
                        })
                    })
                } else if exchanges == 0 {
                    // ADR 0006 item 15: replaced on every recording run, here by nothing.
                    let resource_take = self.dir.join(crate::resource::RESOURCE_TAKE);
                    writer
                        .discard()
                        .and_then(|()| {
                            crate::resource::stash_superseded(&path, None, &resource_take)
                        })
                        .and_then(|_| match std::fs::remove_file(&path) {
                            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                            _ => Ok(()),
                        })
                } else {
                    report.lines.push(format!(
                        "recorded {exchanges} exchange(s) outside tests to {}",
                        path.display()
                    ));
                    let footer = TakeFooter::run_exit(run_exit);
                    if deferred {
                        writer.seal(&footer).map(|sealed| {
                            registry.pending.push(Pending {
                                name: SESSION_TAKE.into(),
                                step: Step::Rename(sealed),
                            })
                        })
                    } else {
                        writer.finish(&footer)
                    }
                };
                if let Err(e) = result {
                    report
                        .lines
                        .push(format!("could not write {}: {e:#}", path.display()));
                    report.failed = true;
                }
            }
            Sink::Replay {
                matcher: Some(m), ..
            } => {
                let r = lock(&m).finish();
                lock(&self.stats).add(&r.stats);
                self.note_stale(&path, &r.stale);
                report.lines.extend(r.lines);
                report.failed |= r.failed;
            }
            Sink::Replay { matcher: None, .. } => {}
        }
    }
}

/// Why a recording is refused, if it is: the account and provider errors of `verdict`
/// (ADR 0003 item 4) and a failed write (items 2–3), which leaves it incomplete.
pub fn refusals(verdict: &Verdict, writer: &dyn TakeWriter) -> Option<String> {
    let mut reasons = verdict.refusals.clone();
    if let Some(e) = writer.write_error() {
        reasons.push(format!("a write failed: {e}"));
    }
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

/// Reply to `GET /_retake/hello`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HelloReply {
    /// Retake's version.
    pub retake: String,
    /// Supported protocol versions; the plugin uses the highest one it also supports.
    pub protocol: VersionRange,
    /// `record` or `replay`.
    pub mode: &'static str,
    /// The in-flight timeout `test/end` may wait for; the plugin waits for the reply
    /// that long plus a margin (ADR 0006 item 13).
    pub inflight_timeout_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct VersionRange {
    pub min: u32,
    pub max: u32,
}

type HttpResponse = axum::response::Response;

fn json_response(status: u16, body: &impl serde::Serialize) -> HttpResponse {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    axum::http::Response::builder()
        .status(status)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(bytes))
        .unwrap_or_default()
}

fn refusal_response(Refusal(status, error_type, message): Refusal) -> HttpResponse {
    axum::http::Response::builder()
        .status(status)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(crate::proxy::error_body(
            error_type, &message,
        )))
        .unwrap_or_default()
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Refusal> {
    serde_json::from_slice(body)
        .map_err(|e| Refusal(400, "retake_bad_request", format!("invalid body: {e}")))
}

/// The 401 for a control call without the run's token, or `None` when it has it. The
/// proxy checks it before reading the body.
pub fn unauthorized(takes: &Takes, parts: &axum::http::request::Parts) -> Option<HttpResponse> {
    let header = parts.headers.get(axum::http::header::AUTHORIZATION);
    (!bearer_matches(header.map(|v| v.as_bytes()), &takes.token)).then(|| {
        refusal_response(Refusal(
            401,
            "retake_unauthorized",
            "control calls need `Authorization: Bearer $RETAKE_TOKEN`".into(),
        ))
    })
}

/// Serves a request under `/_retake/` (ADR 0006 items 1–9).
pub async fn handle(
    takes: &Arc<Takes>,
    parts: &axum::http::request::Parts,
    body: &[u8],
) -> HttpResponse {
    if let Some(refused) = unauthorized(takes, parts) {
        return refused;
    }
    let method = parts.method.as_str();
    let result = match (method, parts.uri.path()) {
        ("GET", "/_retake/hello") => {
            let t = Arc::clone(takes);
            match tokio::task::spawn_blocking(move || t.hello()).await {
                Ok(Ok(())) => Ok(json_response(
                    200,
                    &HelloReply {
                        retake: env!("CARGO_PKG_VERSION").to_owned(),
                        protocol: VersionRange {
                            min: PROTOCOL_VERSIONS.0,
                            max: PROTOCOL_VERSIONS.1,
                        },
                        mode: if takes.is_record() {
                            "record"
                        } else {
                            "replay"
                        },
                        inflight_timeout_ms: takes.inflight_timeout.as_millis() as u64,
                    },
                )),
                Ok(Err(r)) => Err(r),
                Err(e) => Err(Refusal(500, "retake_internal_error", e.to_string())),
            }
        }
        ("POST", "/_retake/v1/test/begin") => match parse::<Begin>(body) {
            Ok(begin) => {
                let t = Arc::clone(takes);
                match tokio::task::spawn_blocking(move || t.begin(begin)).await {
                    Ok(r) => r.map(|reply| json_response(200, &reply)),
                    Err(e) => Err(Refusal(500, "retake_internal_error", e.to_string())),
                }
            }
            Err(r) => Err(r),
        },
        ("POST", "/_retake/v1/test/end") => match parse::<End>(body) {
            Ok(end) => takes.end(end).await.map(|reply| json_response(200, &reply)),
            Err(r) => Err(r),
        },
        (_, path) => Err(Refusal(
            404,
            "retake_unknown_route",
            format!("no control endpoint {method} {path}; this proxy speaks protocol v1"),
        )),
    };
    result.unwrap_or_else(refusal_response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_percent_escaped_test_ids() {
        assert_eq!(
            decode_test_header(b"t.py::test[caf%C3%A9 100%25]").as_deref(),
            Some("t.py::test[café 100%]")
        );
        assert_eq!(decode_test_header(b"plain").as_deref(), Some("plain"));
        assert_eq!(decode_test_header(b"bad%2"), None);
        assert_eq!(decode_test_header(b"bad%zz"), None);
        assert_eq!(decode_test_header(b"%ff"), None, "not UTF-8");
    }

    fn record_takes(dir: &Path) -> Arc<Takes> {
        let store: Arc<dyn TakeStore> = Arc::new(crate::take::jsonl::JsonlTakeStore::default());
        let main = store
            .create(
                &dir.join("_main.take"),
                &TakeHeader::new(SystemTime::now(), None),
            )
            .unwrap();
        let takes = Takes::new(
            Kind::Record {
                store,
                allow_errors: true,
                keep_failed: false,
            },
            dir.to_owned(),
            Sink::Record {
                writer: Arc::new(Mutex::new(Some(main))),
                errors: None,
            },
            Duration::from_secs(1),
            "token".into(),
        );
        takes.hello().unwrap();
        Arc::new(takes)
    }

    fn begin(takes: &Takes, id: &str) -> Result<BeginReply, Refusal> {
        takes.begin(Begin {
            id: id.into(),
            ..Default::default()
        })
    }

    /// ADR 0006 item 10: `test/begin` refuses a test ID already begun and a take path
    /// already in use (names differing only in case), also while the first begin is
    /// still opening its take (concurrent pytest-xdist workers). The first begin is held
    /// between its checks and opening its take while the second one runs.
    #[test]
    fn concurrent_begins_cannot_share_a_test_or_a_take() {
        for (first, second, refusal) in [
            (
                "t.py::test_x[A]",
                "t.py::test_x[a]",
                "retake_name_collision",
            ),
            ("t.py::test_y", "t.py::test_y", "retake_test_repeated"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let takes = record_takes(dir.path());
            let (reached, wait_reached) = std::sync::mpsc::channel();
            let (release, wait_release) = std::sync::mpsc::channel::<()>();
            let wait_release = Mutex::new(wait_release);
            let held = first.to_owned();
            let once = Mutex::new(Some(reached));
            *lock(&takes.before_open) = Some(Arc::new(move |id| {
                let reached = if id == held { lock(&once).take() } else { None };
                if let Some(reached) = reached {
                    reached.send(()).unwrap();
                    lock(&wait_release).recv().unwrap();
                }
            }));
            let t = Arc::clone(&takes);
            let first_begin = std::thread::spawn(move || begin(&t, first));
            wait_reached.recv().unwrap();
            let refused = begin(&takes, second);
            release.send(()).unwrap();
            assert!(first_begin.join().unwrap().is_ok(), "{first}");
            match refused {
                Err(Refusal(409, kind, _)) => assert_eq!(kind, refusal, "{second}"),
                Err(Refusal(status, kind, m)) => panic!("{second}: {status} {kind} {m}"),
                Ok(reply) => panic!("{second} began too, sharing {}", reply.take),
            }
        }
    }

    /// A begin whose take cannot be opened reserves nothing: the test can begin again.
    #[test]
    fn a_begin_that_cannot_open_its_take_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let takes = record_takes(dir.path());
        std::fs::write(dir.path().join("t.py"), "a file, not a directory").unwrap();
        let Err(Refusal(_, kind, _)) = begin(&takes, "t.py::test_z") else {
            panic!("its take cannot be created")
        };
        assert_eq!(kind, "retake_take_unusable");
        std::fs::remove_file(dir.path().join("t.py")).unwrap();
        assert_eq!(
            begin(&takes, "t.py::test_z").unwrap().take,
            "t.py/test_z.take"
        );
        assert!(
            begin(&takes, "t.py::test_Z").is_err(),
            "the path is in use now"
        );
    }

    #[test]
    fn tokens_are_long_and_fresh() {
        let tokens: std::collections::HashSet<String> = (0..1000).map(|_| new_token()).collect();
        assert_eq!(tokens.len(), 1000);
        for t in &tokens {
            assert_eq!(t.len(), 32);
            assert!(t.bytes().all(|c| c.is_ascii_hexdigit()), "{t}");
        }
    }

    #[test]
    fn bearer_must_match_exactly() {
        let token = "retake-test-token-not-real";
        let ok = format!("Bearer {token}");
        assert!(bearer_matches(Some(ok.as_bytes()), token));
        assert!(!bearer_matches(None, token));
        for bad in [
            String::new(),
            "Bearer ".to_owned(),
            ok[..ok.len() - 1].to_owned(),
            format!("{ok}l"),
            format!("{}L", &ok[..ok.len() - 1]),
            format!("bearer {token}"),
            token.to_owned(),
        ] {
            assert!(!bearer_matches(Some(bad.as_bytes()), token), "{bad:?}");
        }
    }
}
