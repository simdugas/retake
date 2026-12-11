//! Take storage interface (ADR 0001, 0002, 0003).
//!
//! This module defines the boundary the proxy talks to; the JSONL implementation is in
//! [`jsonl`].
//!
//! The proxy uses it like this:
//!
//! - record: [`TakeStore::create`] once at run start (after the replace guard, ADR 0002
//!   item 6), then [`TakeWriter::append`] once per completed non-streamed exchange, in
//!   completion order, and for each streamed exchange [`TakeWriter::begin_stream`] when the
//!   response headers arrive, [`TakeWriter::append_event`] per event as it completes and
//!   [`TakeWriter::end_stream`] when it ends (ADR 0003 item 1, ADR 0004). Streams may
//!   interleave with each other and with other exchanges. Then [`TakeWriter::finish`] once
//!   after the wrapped command has exited.
//! - replay: [`TakeStore::load`] once at run start; the result goes to the matcher.

pub mod blobs;
pub mod files;
pub mod format;
pub mod jsonl;

use crate::exchange::{Exchange, Headers, Request, StreamEnd, StreamEvent};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What the header record (ADR 0001 item 4) holds that the plumbing knows about.
///
/// The format version and anything else format-specific are the writer's to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeHeader {
    /// Wall-clock time the recording started (ADR 0001 item 4, used for time freezing in
    /// ADR 0006 item 8).
    pub recorded_at: SystemTime,
    /// The runner's full test ID (ADR 0002 item 3). `None` for `_main.take`.
    pub test_id: Option<String>,
    /// The Retake version that recorded the take (ADR 0010 item 1). `None` when unknown:
    /// takes recorded before the field existed lack it, and are never stale by version.
    pub retake_version: Option<String>,
}

impl TakeHeader {
    /// The header of a take this Retake records now.
    pub fn new(recorded_at: SystemTime, test_id: Option<String>) -> TakeHeader {
        TakeHeader {
            recorded_at,
            test_id,
            retake_version: Some(format::RETAKE_VERSION.to_owned()),
        }
    }

    /// Whether this is a shared take (`_main.take`, `_session.take`) rather than one
    /// test's take: unused exchanges in it warn instead of failing (ADR 0007 item 9).
    pub fn is_shared(&self) -> bool {
        match &self.test_id {
            None => true,
            Some(id) => id == SESSION_TEST_ID,
        }
    }
}

/// `test_id` of `_session.take`, which holds requests made outside any test while a
/// test-runner plugin is active (ADR 0002 item 7, ADR 0006 item 15).
pub const SESSION_TEST_ID: &str = "_session";

/// How a test ended, as the plugin reports it (ADR 0006 item 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestOutcome {
    Passed,
    Failed,
}

impl TestOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            TestOutcome::Passed => "passed",
            TestOutcome::Failed => "failed",
        }
    }
}

/// What the footer record (ADR 0001 item 4) holds: facts only known when the recording
/// ends. Its presence marks a finished take.
///
/// Shared takes (`_main.take`, `_session.take`) carry `run_exit`; per-test takes carry
/// the test's `outcome` instead, since the command is still running when a test ends.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TakeFooter {
    /// Exit code of the wrapped command (ADR 0002 item 6). A command killed by a signal
    /// reports `128 + signal number`.
    pub run_exit: Option<RunExit>,
    /// The test's outcome (ADR 0003 item 3). `failed` only appears with `--keep-failed`;
    /// replay refuses such a take unless `--allow-failed` is given.
    pub outcome: Option<TestOutcome>,
    /// Exchanges holding an account or transient error that the recording kept on
    /// purpose, because the test expected it (`expect_errors`) or the run passed
    /// `--allow-errors` (ADR 0003 item 4). `retake check` does not warn about them.
    pub kept_errors: Vec<ExchangeId>,
}

impl TakeFooter {
    pub fn run_exit(code: i32) -> TakeFooter {
        TakeFooter {
            run_exit: Some(RunExit::Code(code)),
            outcome: None,
            kept_errors: Vec::new(),
        }
    }

    /// The footer `retake finalize` gives a shared take completed after a crash: the run
    /// never exited, so `"run_exit": null` (ADR 0002 item 6).
    pub fn unfinished_run() -> TakeFooter {
        TakeFooter {
            run_exit: Some(RunExit::Unfinished),
            outcome: None,
            kept_errors: Vec::new(),
        }
    }

    /// Replay's warning about the run a shared take was recorded from (ADR 0002 item 6):
    /// it exited non-zero or did not finish. `None` for a clean exit or a per-test take.
    pub fn run_warning(&self, path: &Path) -> Option<String> {
        match self.run_exit? {
            RunExit::Code(0) => None,
            RunExit::Code(code) => Some(format!(
                "{} was recorded from a run that exited with {code}",
                crate::escape::path(path)
            )),
            RunExit::Unfinished => Some(format!(
                "{} was recorded from a run that did not finish (the recording run did not \
                 finish; `retake finalize` completed it after a crash)",
                crate::escape::path(path)
            )),
        }
    }

    pub fn outcome(outcome: TestOutcome) -> TakeFooter {
        TakeFooter {
            run_exit: None,
            outcome: Some(outcome),
            kept_errors: Vec::new(),
        }
    }

    /// The footer listing the errors the recording kept on purpose.
    pub fn with_kept_errors(self, kept_errors: Vec<ExchangeId>) -> TakeFooter {
        TakeFooter {
            kept_errors,
            ..self
        }
    }
}

/// How the run a shared take was recorded from ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunExit {
    /// The wrapped command's exit code.
    Code(i32),
    /// The run never exited (Retake crashed); stored as `"run_exit": null`.
    Unfinished,
}

/// A fully loaded take, as replay needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Take {
    pub header: TakeHeader,
    /// The take's format version (ADR 0011). A take in the previous format is read like
    /// the current one; callers warn about it.
    pub format: u32,
    /// `--allow-unscanned` media ranges the take was recorded with (ADR 0005 item 9):
    /// replay withholds incoming requests the same way before matching.
    pub allow_unscanned: Vec<crate::redact::body::MediaRange>,
    /// Exchanges in recorded (file) order. The position in this vector is the exchange's
    /// identity for the matcher (ADR 0007 item 6: earliest recorded is served first).
    pub exchanges: Vec<Exchange>,
    /// `None` when the take has no footer: it is incomplete (ADR 0001 item 4), e.g. the
    /// recording crashed or the file was cut short.
    pub footer: Option<TakeFooter>,
    /// Why the recording was refused, in the `.partial` a refused recording leaves
    /// ([`TakeWriter::keep`]); `None` everywhere else.
    pub refused: Option<String>,
    /// Streamed exchanges whose stream never ended (no end record). They are left out of
    /// [`Take::exchanges`]: an exchange still in flight when the recording ended is
    /// dropped (ADR 0003 item 6, ADR 0006 item 12).
    pub unfinished_streams: usize,
    /// Exchanges marked dropped because a retry superseded them (ADR 0003 item 4). They
    /// are left out of [`Take::exchanges`].
    pub dropped_exchanges: usize,
    /// `resource` records, in file order (ADR 0001 item 4). Informational during replay
    /// (ADR 0007 item 17).
    pub resources: Vec<crate::resource::ResourceRecord>,
}

impl Take {
    /// Replay's warning about streamed exchanges that never finished (ADR 0004 item 5):
    /// they are not replayed. `None` when there are none.
    pub fn unfinished_warning(&self, path: &Path) -> Option<String> {
        (self.unfinished_streams > 0).then(|| {
            format!(
                "{} holds {} streamed exchange(s) that never finished; they are not replayed",
                crate::escape::path(path),
                self.unfinished_streams
            )
        })
    }
}

/// Identifies an exchange within one [`TakeWriter`] (its exchange index).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExchangeId(pub usize);

/// Identifies an open stream within one [`TakeWriter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StreamId(pub usize);

impl StreamId {
    /// The exchange this stream is the response of.
    pub fn exchange(self) -> ExchangeId {
        ExchangeId(self.0)
    }
}

/// Opens takes for writing and reading.
///
/// One instance serves a whole `retake` run. It must be `Send + Sync` because the proxy
/// shares it across tasks.
pub trait TakeStore: Send + Sync {
    /// Starts a new recording that will become the take at `path` (e.g.
    /// `tests/takes/_main.take`) when finished.
    ///
    /// Must honour:
    /// - ADR 0003 item 2: write to `<path>.partial`; the existing take at `path` stays
    ///   untouched until [`TakeWriter::finish`].
    /// - ADR 0001 item 4: the header record is the first line.
    /// - ADR 0001 item 6: `--compress zstd` (not plumbed yet) selects `.take.zst`.
    ///
    /// The caller has already applied the replace guard (ADR 0002 item 6); `create` must
    /// not prompt.
    fn create(&self, path: &Path, header: &TakeHeader) -> anyhow::Result<Box<dyn TakeWriter>>;

    /// Reads the whole take at `path`.
    ///
    /// Must honour:
    /// - ADR 0001 items 2 and 4: rebuild each exchange from its `request` / `response`
    ///   records sharing an exchange index; JSON bodies come back as semantically equal
    ///   bytes (key order and whitespace may differ, number precision may not).
    /// - ADR 0001 item 6: detect zstd by magic bytes first, extension second.
    /// - ADR 0001 item 4: a take without a footer is incomplete ([`Take::footer`] is
    ///   `None`); loading still succeeds (replay refuses it; other tooling may inspect it). A truncated last line is
    ///   dropped rather than failing the load.
    ///
    /// Returns an error (not a panic) when the take does not exist or cannot be parsed;
    /// replay reports it and exits. The error does not name `path`: the caller does.
    fn load(&self, path: &Path) -> anyhow::Result<Take>;

    /// Turns a `.partial` left without a footer by a crash into a finished one, in place,
    /// for `retake finalize` (ADR 0007 item 12): drops a cut-off last line and requests
    /// whose response never reached the disk, appends `footer`, and runs the final secret
    /// scan (ADR 0005 item 8), deleting the file if it finds a secret. A `.partial` that
    /// already has a footer is left as it is.
    ///
    /// Refuses a `.partial` recorded with `--allow-unscanned`: the footer's list of parts
    /// stored unscanned (ADR 0005 item 9) was only in the crashed run's memory.
    fn complete(&self, partial: &Path, footer: &TakeFooter) -> anyhow::Result<()> {
        let _ = footer;
        anyhow::bail!(
            "this take store cannot complete {}; re-record it",
            crate::escape::path(partial)
        )
    }
}

/// An in-progress recording.
///
/// `Send` because appends run on a blocking thread pool, one at a time (the proxy holds
/// a mutex around the writer).
pub trait TakeWriter: Send {
    /// Appends one completed exchange.
    ///
    /// Must honour:
    /// - ADR 0003 item 1: written to disk before returning, not buffered for the run.
    /// - ADR 0003 item 7: calls arrive in completion order; keep that order.
    /// - ADR 0001 items 2–4: full request on every exchange, JSON bodies stored as parsed
    ///   JSON with original number precision, one record per line.
    /// - ADR 0005 item 3: redact before appending (request, response body, header
    ///   values), and withhold what cannot be scanned (item 9).
    ///
    /// Headers are already filtered to the allow-list (ADR 0005 item 2). An error is
    /// reported on stderr and makes the run fail; the client still gets its response.
    fn append(&mut self, exchange: &Exchange) -> anyhow::Result<ExchangeId>;

    /// Starts a streamed exchange when its response headers arrive: `request` with the
    /// response `status` and allow-listed `headers` (ADR 0004).
    ///
    /// Same rules as [`TakeWriter::append`]; the request and response head are on disk
    /// before returning. The stream stays open until [`TakeWriter::end_stream`]; a stream
    /// still open at [`TakeWriter::finish`] is unfinished, and readers drop it.
    fn begin_stream(
        &mut self,
        request: &Request,
        status: u16,
        headers: &Headers,
    ) -> anyhow::Result<StreamId>;

    /// The processing stage for a stream's events before [`TakeWriter::append_event`]
    /// (ADR 0005 item 4: redaction across events). Called once per stream, right after
    /// [`TakeWriter::begin_stream`]. The default does nothing.
    fn event_stage(&self) -> Box<dyn crate::stream::EventStage> {
        Box::new(crate::stream::PassThrough)
    }

    /// Appends one event of an open stream, on disk before returning (ADR 0003 item 1).
    /// Events arrive in stream order; they are already through any processing stage
    /// (e.g. redaction, ADR 0005 item 4), so the writer stores them as given.
    fn append_event(&mut self, stream: StreamId, event: &StreamEvent) -> anyhow::Result<()>;

    /// Ends an open stream. No events may follow.
    fn end_stream(&mut self, stream: StreamId, end: &StreamEnd) -> anyhow::Result<()>;

    /// Records that the completed exchange `exchange` created or deleted the server-side
    /// resource `found` (ADR 0003 item 9), on disk before returning, redacted. Returns
    /// the record as written, with `take` and `test_id` naming this take, for the run
    /// summary; the default keeps no record.
    fn resource(
        &mut self,
        exchange: ExchangeId,
        found: &crate::resource::Detected,
    ) -> anyhow::Result<Option<crate::resource::ResourceRecord>> {
        let _ = (exchange, found);
        Ok(None)
    }

    /// Marks the completed exchange `dropped` as superseded by the successful retry
    /// `retry` (ADR 0003 item 4). Its records stay in the file; readers leave it out. No
    /// rewrite happens.
    fn drop_exchange(&mut self, dropped: ExchangeId, retry: ExchangeId) -> anyhow::Result<()>;

    /// Abandons the recording: removes `<path>.partial` and leaves the take at `<path>`
    /// untouched (a failed or skipped test, ADR 0003 item 3). When the resources it
    /// created cannot be saved to `_resource.take`, the `.partial` is kept instead, as
    /// [`TakeWriter::keep`] does, and an error returned (ADR 0003 item 9).
    fn discard(self: Box<Self>) -> anyhow::Result<()>;

    /// Abandons a refused recording but keeps `<path>.partial` for debugging, without a
    /// footer and marked refused for `reason`, so it can never be finalized (ADR 0003
    /// item 4, decision D4): `retake finalize` refuses it, and [`Take::refused`] says
    /// why. The take at `<path>` is untouched. The final secret scan (ADR 0005 item 8)
    /// still runs: a `.partial` it finds a secret in is deleted instead, as is one that
    /// cannot be marked.
    fn keep(self: Box<Self>, reason: &str) -> anyhow::Result<Leftover>;

    /// The first write that failed, if any (ADR 0003 items 2–3). The recording then
    /// lacks part of what the run saw, so callers refuse it like a recording with account
    /// errors ([`TakeWriter::keep`]), and [`TakeWriter::seal`] refuses it too, keeping the
    /// `.partial` the same way. The default never fails a write.
    fn write_error(&self) -> Option<String> {
        None
    }

    /// How many exchanges were begun so far (appended or streamed, dropped ones
    /// included).
    fn exchanges(&self) -> usize;

    /// Ends the recording without replacing the take yet: appends the footer and runs
    /// the final secret scan (ADR 0005 item 8). The returned [`Sealed`] renames it.
    /// A secret found by the scan deletes the `.partial` and returns an error; after a
    /// failed write ([`TakeWriter::write_error`]), the footer's included, it returns an
    /// error and keeps the `.partial` as [`TakeWriter::keep`] does.
    ///
    /// Must honour ADR 0001 item 4, ADR 0002 item 6: append the footer record;
    /// `_main.take` is always kept, even when `run_exit != 0`.
    fn seal(self: Box<Self>, footer: &TakeFooter) -> anyhow::Result<Sealed>;

    /// Ends the recording: for a shared take after the wrapped command exited, for a
    /// per-test take when the test ended. [`TakeWriter::seal`], then [`Sealed::commit`]
    /// (ADR 0003 item 2: rename `<path>.partial` to `<path>`, replacing the old take).
    fn finish(self: Box<Self>, footer: &TakeFooter) -> anyhow::Result<()> {
        self.seal(footer)?.commit()
    }
}

/// What [`TakeWriter::keep`] did with a refused recording's `.partial`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leftover {
    /// Kept at this path.
    Kept(PathBuf),
    /// Deleted, for this reason (the final secret scan found a secret).
    Deleted(String),
}

impl Leftover {
    /// For summaries, e.g. `; tests/takes/x.take.partial kept for debugging`.
    pub fn describe(&self) -> String {
        match self {
            Leftover::Kept(p) => format!("{} kept for debugging", crate::escape::path(p)),
            Leftover::Deleted(why) => format!("its .partial was not kept: {why}"),
        }
    }
}

/// A finished recording still at `<path>.partial`, footer written and scanned, waiting to
/// replace the take at `<path>` (ADR 0003 item 2, deferred to the end of the run by
/// ADR 0007 item 12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub partial: PathBuf,
    pub path: PathBuf,
    /// The takes directory both are in.
    pub takes_dir: files::TakesDir,
    /// `_resource.take`, which receives the replaced take's outstanding resources.
    pub resource_take: Option<PathBuf>,
}

impl Sealed {
    /// Renames the `.partial` over the take. Resources the replaced take created and
    /// did not delete, and that the new one does not name, go to `_resource.take` first,
    /// so `retake reap` still finds them. When they cannot be saved, the take is not
    /// replaced (it still names them) and the `.partial` stays (ADR 0003 item 9).
    pub fn commit(&self) -> anyhow::Result<()> {
        if let Some(file) = &self.resource_take {
            crate::resource::stash_superseded(&self.path, Some(&self.partial), file).map_err(
                |e| {
                    e.context(format!(
                        "cannot save the replaced take's resources, so {} was not replaced \
                         and {} is left in place",
                        crate::escape::path(&self.path),
                        crate::escape::path(&self.partial)
                    ))
                },
            )?;
        }
        self.takes_dir
            .rename(&self.partial, &self.path)
            .map_err(|e| {
                anyhow::anyhow!(
                    "cannot rename {} to {}: {e}",
                    crate::escape::path(&self.partial),
                    crate::escape::path(&self.path)
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_warnings() {
        let path = Path::new("_session.take");
        assert_eq!(TakeFooter::run_exit(0).run_warning(path), None);
        assert_eq!(
            TakeFooter::outcome(TestOutcome::Failed).run_warning(path),
            None
        );
        assert_eq!(
            TakeFooter::run_exit(7).run_warning(path).unwrap(),
            "_session.take was recorded from a run that exited with 7"
        );
        let unfinished = TakeFooter::unfinished_run().run_warning(path).unwrap();
        assert!(
            unfinished.contains("the recording run did not finish"),
            "{unfinished}"
        );
    }
}
