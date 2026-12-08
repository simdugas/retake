//! Streamed (SSE) responses (ADR 0004): recording them as events while they pass
//! through, and serving recorded events on replay with a chosen [`Pacing`].
//!
//! The recording path for one stream is:
//!
//! ```text
//! upstream chunk ──> SseParser ──> timestamp ──> EventStage ──> TakeWriter::append_event
//!        │
//!        └──> client (the same bytes, unchanged)
//! ```
//!
//! [`EventStage`] is the seam for processing that must happen between parsing and
//! appending. The take writer supplies it ([`TakeWriter::event_stage`]); the JSONL writer
//! redacts there, holding content-block deltas back to catch secrets split across events
//! (ADR 0005 item 4, [`crate::redact::window`]).
//!
//! The events a stage releases from a chunk are appended before the chunk is handed to
//! the client. The client is never held back by the stage: it may see a delta before it
//! is on disk, while the stage holds it.

use crate::connection::{Breaker, interrupt};
use crate::errors::{Observed, RetryKey, SharedErrors, classify, stream_error, worse_error};
use crate::exchange::{Headers, RecordedStream, Request, StreamEnd, StreamEvent, StreamOutcome};
use crate::proxy::{ProxyState, SharedWriter, bump};
use crate::sse::SseParser;
use crate::sse::{self, SseEvent};
use crate::take::{ExchangeId, StreamId, TakeWriter};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Processing between parsing and appending.
///
/// A stage may hold events back and release them later, in order, but must release
/// everything it holds when [`EventStage::finish`] is called. Events it releases keep
/// the offset they were stamped with.
pub trait EventStage: Send {
    /// Takes the next parsed event; pushes the events now ready for the take to `out`.
    fn push(&mut self, event: StreamEvent, out: &mut Vec<StreamEvent>);

    /// The stream ended (in any way): pushes every event still held back to `out`.
    fn finish(&mut self, out: &mut Vec<StreamEvent>);
}

/// A stage that releases every event at once (writers without redaction).
#[derive(Debug, Default)]
pub struct PassThrough;

impl EventStage for PassThrough {
    fn push(&mut self, event: StreamEvent, out: &mut Vec<StreamEvent>) {
        out.push(event);
    }

    fn finish(&mut self, _out: &mut Vec<StreamEvent>) {}
}

/// What the recorder shares with the rest of the proxy.
#[derive(Clone)]
pub struct RecordContext {
    pub writer: SharedWriter,
    pub state: Arc<ProxyState>,
    /// `None` with `--allow-errors`: every exchange is kept as recorded.
    pub errors: Option<SharedErrors>,
}

impl RecordContext {
    /// The retry key of `request`, if errors are tracked.
    pub fn retry_key(&self, request: &Request) -> Option<RetryKey> {
        self.errors.as_ref().map(|_| RetryKey::of(request))
    }

    /// Tells the error tracker about a completed exchange and marks the exchanges it
    /// supersedes as dropped in the take (ADR 0003 item 4).
    pub async fn track(&self, observed: Observed) {
        let retry = observed.id;
        let drops = self.observe(observed);
        if drops.is_empty() {
            return;
        }
        let result = with_writer(&self.writer, move |w| {
            drops.iter().try_for_each(|d| w.drop_exchange(*d, retry))
        })
        .await;
        self.report_drop_error(result);
    }

    /// [`RecordContext::track`] for synchronous callers.
    fn track_sync(&self, observed: Observed) {
        let retry = observed.id;
        let drops = self.observe(observed);
        if drops.is_empty() {
            return;
        }
        let result = match self.writer.lock() {
            Ok(mut guard) => match guard.as_mut() {
                Some(w) => drops.iter().try_for_each(|d| w.drop_exchange(*d, retry)),
                None => Err(TakeClosed.into()),
            },
            Err(_) => Err(anyhow::anyhow!(
                "take writer is unusable after an earlier panic"
            )),
        };
        self.report_drop_error(result);
    }

    /// Tells the error tracker about a request that failed to reach the provider.
    pub fn track_unreached(&self, request: &Request) {
        let Some(errors) = &self.errors else { return };
        let what = format!(
            "{} {} (could not reach the provider)",
            request.method, request.path
        );
        match errors.lock() {
            Ok(mut tracker) => tracker.observe_unreached(RetryKey::of(request), what),
            Err(_) => {
                bump(&self.state.counters.write_errors);
                eprintln!("retake: error tracker is unusable after an earlier panic");
            }
        }
    }

    fn observe(&self, observed: Observed) -> Vec<ExchangeId> {
        match self.errors.as_ref().map(|e| e.lock()) {
            Some(Ok(mut tracker)) => tracker.observe(observed),
            Some(Err(_)) => {
                bump(&self.state.counters.write_errors);
                eprintln!("retake: error tracker is unusable after an earlier panic");
                Vec::new()
            }
            None => Vec::new(),
        }
    }

    fn report_drop_error(&self, result: anyhow::Result<()>) {
        if let Err(e) = result {
            bump(&self.state.counters.write_errors);
            eprintln!("retake: failed to mark a retried exchange as dropped: {e:#}");
        }
    }
}

/// Records one stream as it passes through.
///
/// A write error is reported once; the recorder then stops writing, the stream is left
/// unfinished in the take (readers drop it) and the client still gets every byte.
///
/// Writes run on the blocking pool, one at a time. The recorder can be dropped (the
/// client went away) while one is still queued there; it then still runs, and `Drop`
/// waits for it and ends the stream after it, never before (ADR 0004 item 6).
pub struct StreamRecorder {
    ctx: RecordContext,
    id: StreamId,
    what: String,
    status: u16,
    retry_key: Option<RetryKey>,
    started: Instant,
    parser: SseParser,
    stage: Box<dyn EventStage>,
    /// `stream_end` was written, or writing failed: nothing more to do.
    done: bool,
    writes: Arc<Writes>,
    /// The write in progress ends the stream with this outcome.
    ending: Option<StreamOutcome>,
    /// The type of the stream's `error` event, the worst if several (ADR 0003 item 4).
    error_type: Option<String>,
    /// Dropped after `Drop` has written.
    _live: Live,
}

/// Counts a recorder in [`ProxyState::recorders`] while it exists.
struct Live(Arc<ProxyState>);

impl Live {
    fn new(state: &Arc<ProxyState>) -> Live {
        state.recorders.send_modify(|n| *n += 1);
        Live(Arc::clone(state))
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.0.recorders.send_modify(|n| *n -= 1);
    }
}

/// The state of a recorder's write on the blocking pool.
#[derive(Default)]
struct Writes {
    slot: std::sync::Mutex<WriteSlot>,
    landed: std::sync::Condvar,
}

#[derive(Default)]
struct WriteSlot {
    running: bool,
    /// The result of the last write, until someone takes it.
    result: Option<anyhow::Result<()>>,
}

impl Writes {
    fn slot(&self) -> std::sync::MutexGuard<'_, WriteSlot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until no write is running; returns the last write's result if nobody
    /// took it yet.
    fn wait(&self) -> Option<anyhow::Result<()>> {
        let mut slot = self.slot();
        while slot.running {
            slot = self.landed.wait(slot).unwrap_or_else(|e| e.into_inner());
        }
        slot.result.take()
    }
}

/// Hands a write's result to its [`Writes`] when dropped: after the write ran, or
/// without it if it panicked or the blocking pool dropped it unrun (runtime shutdown),
/// so that nobody waits for it forever.
struct Landing(Arc<Writes>, Option<anyhow::Result<()>>);

impl Drop for Landing {
    fn drop(&mut self) {
        let result = self.1.take().unwrap_or_else(|| {
            Err(anyhow::anyhow!(
                "the write did not run to the end (take writer panicked or shutting down)"
            ))
        });
        let mut slot = self.0.slot();
        slot.running = false;
        slot.result = Some(result);
        self.0.landed.notify_all();
    }
}

impl StreamRecorder {
    /// Writes the request and response head. `started` is when the response headers
    /// arrived; offsets count from it. Returns `None` (after reporting) if the write
    /// failed.
    pub async fn begin(
        ctx: RecordContext,
        request: Request,
        status: u16,
        headers: Headers,
        started: Instant,
    ) -> Option<StreamRecorder> {
        let live = Live::new(&ctx.state);
        let what = format!("{} {}", request.method, request.path);
        let retry_key = ctx.retry_key(&request);
        let result = with_writer(&ctx.writer, move |w| {
            let id = w.begin_stream(&request, status, &headers)?;
            Ok((id, w.event_stage()))
        })
        .await;
        match result {
            Ok((id, stage)) => Some(StreamRecorder {
                ctx,
                id,
                what,
                status,
                retry_key,
                started,
                parser: SseParser::new(),
                stage,
                done: false,
                writes: Arc::default(),
                ending: None,
                error_type: None,
                _live: live,
            }),
            Err(e) => {
                report_write_error(&ctx.state, &what, &e);
                None
            }
        }
    }

    /// Parses `chunk` and appends every event it completes.
    pub async fn chunk(&mut self, chunk: &[u8]) {
        if self.done {
            return;
        }
        let mut parsed = Vec::new();
        self.parser.feed(chunk, &mut parsed);
        let offset = self.started.elapsed();
        let mut ready = Vec::new();
        for sse in parsed {
            if let Some(kind) = stream_error(sse.event.as_deref(), sse.data.as_deref()) {
                self.error_type = Some(worse_error(self.error_type.take(), kind));
            }
            let event = StreamEvent {
                offset,
                event: sse.event,
                id: sse.id,
                data: sse.data,
            };
            self.stage.push(event, &mut ready);
        }
        if ready.is_empty() {
            return;
        }
        let id = self.id;
        let result = self
            .write(move |w| ready.iter().try_for_each(|e| w.append_event(id, e)))
            .await;
        self.check(result);
    }

    /// Runs `f` on the take writer on the blocking pool. If this future is dropped
    /// first, `f` still runs, and `Drop` takes its result.
    async fn write(&mut self, f: impl TakeWrite) -> anyhow::Result<()> {
        self.writes.slot().running = true;
        // Moved into the task, so it lands even if the task is dropped unrun.
        let landing = Landing(Arc::clone(&self.writes), None);
        let writer = Arc::clone(&self.ctx.writer);
        let task = tokio::task::spawn_blocking(move || {
            let mut landing = landing;
            landing.1 = Some(write_now(&writer, f));
        });
        let _ = task.await; // a panic lands as an error
        self.writes
            .wait()
            .unwrap_or_else(|| Err(anyhow::anyhow!("the write's result was lost")))
    }

    /// Ends the stream with `outcome`: flushes the stage and appends `stream_end`.
    pub async fn end(&mut self, outcome: StreamOutcome) {
        if let Some(write) = self.prepare_end(outcome) {
            self.ending = Some(outcome);
            let result = self.write(write).await;
            self.ending = None;
            if let Some(observed) = self.finish(result, outcome) {
                self.ctx.track(observed).await;
            }
        }
    }

    /// The writes that end the stream, or `None` if there is nothing left to do.
    fn prepare_end(&mut self, outcome: StreamOutcome) -> Option<impl TakeWrite> {
        if self.done {
            return None;
        }
        if self.parser.has_partial_event() {
            eprintln!(
                "retake: the stream for {} stopped in the middle of an event; \
                 the partial event is not recorded",
                self.what
            );
        }
        let mut ready = Vec::new();
        self.stage.finish(&mut ready);
        let end = StreamEnd {
            offset: self.started.elapsed(),
            outcome,
        };
        let id = self.id;
        Some(move |w: &mut dyn TakeWriter| {
            ready.iter().try_for_each(|e| w.append_event(id, e))?;
            w.end_stream(id, &end)
        })
    }

    /// Counts the ended stream; returns what the error tracker must be told, if errors
    /// are tracked.
    fn finish(&mut self, result: anyhow::Result<()>, outcome: StreamOutcome) -> Option<Observed> {
        if !self.check(result) {
            return None;
        }
        self.done = true;
        bump(&self.ctx.state.counters.recorded);
        if outcome != StreamOutcome::Complete {
            bump(&self.ctx.state.counters.interrupted_streams);
        }
        let mut detail = match outcome {
            StreamOutcome::Complete => self.status.to_string(),
            StreamOutcome::UpstreamError => "stream cut off by the provider".to_owned(),
            StreamOutcome::ClientClosed => "stream closed by the client".to_owned(),
        };
        if let Some(kind) = &self.error_type {
            detail.push_str(&format!(", {kind} in the stream"));
        }
        Some(Observed {
            id: self.id.exchange(),
            key: self.retry_key.take()?,
            class: classify(self.status, Some(outcome), self.error_type.as_deref()),
            status: self.status,
            error_type: self.error_type.clone(),
            streamed: true,
            what: format!("#{} {} ({detail})", self.id.0, self.what),
        })
    }

    /// Reports a write error once and stops recording. Returns whether `result` is `Ok`.
    fn check<T>(&mut self, result: anyhow::Result<T>) -> bool {
        match result {
            Ok(_) => true,
            Err(e) => {
                self.done = true;
                report_write_error(&self.ctx.state, &self.what, &e);
                false
            }
        }
    }
}

impl Drop for StreamRecorder {
    /// The response body was dropped before the stream ended: the client went away (or
    /// the proxy is shutting down). Runs inside the async runtime, so it writes
    /// synchronously; it is one short append.
    fn drop(&mut self) {
        if self.ctx.state.abandoned.load(Ordering::SeqCst) {
            return;
        }
        // A write may still be queued, its future dropped with the body: it holds events
        // (perhaps ones the client already has) or the stream's end. Wait for it, so the
        // end is written after it; this blocks for one write at most.
        if let Some(result) = self.writes.wait() {
            match self.ending.take() {
                Some(outcome) => {
                    if let Some(observed) = self.finish(result, outcome) {
                        self.ctx.track_sync(observed);
                    }
                    return;
                }
                None => {
                    self.check(result);
                }
            }
        }
        if self.done {
            return;
        }
        let outcome = StreamOutcome::ClientClosed;
        if let Some(write) = self.prepare_end(outcome) {
            let result = match self.ctx.writer.lock() {
                Ok(mut guard) => match guard.as_mut() {
                    Some(w) => write(w.as_mut()),
                    None => Err(TakeClosed.into()),
                },
                Err(_) => Err(anyhow::anyhow!(
                    "take writer is unusable after an earlier panic"
                )),
            };
            if let Some(observed) = self.finish(result, outcome) {
                self.ctx.track_sync(observed);
            }
        }
    }
}

/// The take was closed while this exchange was still in flight: its test ended and the
/// in-flight timeout expired (ADR 0006 item 12). The exchange is dropped.
#[derive(Debug, Clone, Copy)]
pub struct TakeClosed;

impl std::fmt::Display for TakeClosed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("take already finished")
    }
}

impl std::error::Error for TakeClosed {}

/// Reports a failed write of `what`. A write to a take closed by the end of its test is
/// an exchange dropped on purpose, not a write error.
pub fn report_write_error(state: &ProxyState, what: &str, e: &anyhow::Error) {
    if e.is::<TakeClosed>() {
        eprintln!("retake: dropped {what}: its test ended before it finished");
    } else {
        bump(&state.counters.write_errors);
        eprintln!("retake: failed to record {what}: {e:#}");
    }
}

/// A write that a stream recorder runs on the take writer.
trait TakeWrite: FnOnce(&mut dyn TakeWriter) -> anyhow::Result<()> + Send + 'static {}

impl<F> TakeWrite for F where F: FnOnce(&mut dyn TakeWriter) -> anyhow::Result<()> + Send + 'static {}

/// Runs `f` on the take writer on the blocking thread pool.
pub async fn with_writer<T: Send + 'static>(
    writer: &SharedWriter,
    f: impl FnOnce(&mut dyn TakeWriter) -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let writer = Arc::clone(writer);
    tokio::task::spawn_blocking(move || write_now(&writer, f))
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!("take writer panicked: {e}")))
}

/// Runs `f` on the take writer, on this thread.
fn write_now<T>(
    writer: &SharedWriter,
    f: impl FnOnce(&mut dyn TakeWriter) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let mut guard = writer
        .lock()
        .map_err(|_| anyhow::anyhow!("take writer is unusable after an earlier panic"))?;
    match guard.as_mut() {
        Some(w) => f(w.as_mut()),
        None => Err(TakeClosed.into()),
    }
}

/// The smallest speed-up factor `--pacing` accepts: a thousand times slower than recorded.
pub const MIN_SPEEDUP: f64 = 0.001;

/// The longest [`Pacing::delay`]: a year, far beyond any test, and small enough to add to
/// an instant.
const MAX_DELAY: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// How fast replay serves a recorded stream's events (ADR 0004 item 4).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Pacing {
    /// Every event at once (the default).
    #[default]
    Instant,
    /// Each event at its recorded offset from the start of the response.
    Realtime,
    /// Recorded offsets divided by this factor (finite, at least [`MIN_SPEEDUP`]); `2`
    /// is twice as fast as recorded, `0.5` half as fast.
    Speedup(f64),
}

impl Pacing {
    /// How long after the response starts something recorded at `offset` is served, at
    /// most [`MAX_DELAY`] (offsets come from the take, so they can be anything).
    pub fn delay(self, offset: Duration) -> Duration {
        let delay = match self {
            Pacing::Instant => Duration::ZERO,
            Pacing::Realtime => offset,
            Pacing::Speedup(factor) => {
                Duration::try_from_secs_f64(offset.as_secs_f64() / factor).unwrap_or(MAX_DELAY)
            }
        };
        delay.min(MAX_DELAY)
    }
}

impl FromStr for Pacing {
    type Err = String;

    /// `instant`, `realtime`, or a speed-up factor such as `4` or `4x`.
    fn from_str(s: &str) -> Result<Pacing, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "instant" => Ok(Pacing::Instant),
            "realtime" => Ok(Pacing::Realtime),
            other => {
                let number = other.strip_suffix('x').unwrap_or(other);
                match number.parse::<f64>() {
                    Ok(f) if f.is_finite() && f >= MIN_SPEEDUP => Ok(Pacing::Speedup(f)),
                    _ => Err(format!(
                        "expected `instant`, `realtime` or a speed-up factor of at least \
                         {MIN_SPEEDUP} (e.g. `4`, or `0.5` for half speed), got {s:?}"
                    )),
                }
            }
        }
    }
}

impl fmt::Display for Pacing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Pacing::Instant => f.write_str("instant"),
            Pacing::Realtime => f.write_str("realtime"),
            Pacing::Speedup(factor) => write!(f, "{factor}x"),
        }
    }
}

/// The body that replays `stream`: its events in order as SSE, each at the time `pacing`
/// gives for its offset, counted from now.
///
/// A stream recorded as complete ends normally. An interrupted one (upstream error,
/// client gone) breaks the connection after its last event, as the recording saw it end;
/// `breaker` is the connection's, so that the break comes only after every event has
/// been written ([`interrupt`]).
pub fn replay_body(
    stream: RecordedStream,
    pacing: Pacing,
    breaker: Option<Breaker>,
) -> axum::body::Body {
    struct Replay {
        events: std::vec::IntoIter<StreamEvent>,
        end: StreamEnd,
        start: tokio::time::Instant,
        pacing: Pacing,
        breaker: Option<Breaker>,
        done: bool,
    }
    let replay = Replay {
        events: stream.events.into_iter(),
        end: stream.end,
        start: tokio::time::Instant::now(),
        pacing,
        breaker,
        done: false,
    };
    let body = futures_util::stream::unfold(replay, |mut r| async move {
        if r.done {
            return None;
        }
        if let Some(event) = r.events.next() {
            tokio::time::sleep_until(r.start + r.pacing.delay(event.offset)).await;
            let encoded = sse::encode(&SseEvent {
                event: event.event,
                id: event.id,
                data: event.data,
            });
            return Some((Ok(bytes::Bytes::from(encoded)), r));
        }
        tokio::time::sleep_until(r.start + r.pacing.delay(r.end.offset)).await;
        r.done = true;
        match r.end.outcome {
            StreamOutcome::Complete => None,
            StreamOutcome::UpstreamError | StreamOutcome::ClientClosed => {
                let e = std::io::Error::other("the recorded stream was interrupted here");
                let e = interrupt(r.breaker.as_ref(), e).await;
                Some((Err(e), r))
            }
        }
    });
    axum::body::Body::from_stream(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::BreakableListener;
    use crate::connection::testing::{OneConnection, dechunk};
    use axum::extract::ConnectInfo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn parses_pacing() {
        assert_eq!("instant".parse(), Ok(Pacing::Instant));
        assert_eq!("Realtime".parse(), Ok(Pacing::Realtime));
        assert_eq!("4".parse(), Ok(Pacing::Speedup(4.0)));
        assert_eq!("2.5x".parse(), Ok(Pacing::Speedup(2.5)));
        assert_eq!("0.5".parse(), Ok(Pacing::Speedup(0.5)));
        for bad in ["0", "-1", "x", "inf", "NaN", "fast", ""] {
            assert!(bad.parse::<Pacing>().is_err(), "{bad}");
        }
        assert_eq!(Pacing::default(), Pacing::Instant);
        for p in [Pacing::Instant, Pacing::Realtime, Pacing::Speedup(2.5)] {
            assert_eq!(p.to_string().parse(), Ok(p));
        }
    }

    #[test]
    fn pacing_delays() {
        let d = Duration::from_millis(800);
        assert_eq!(Pacing::Instant.delay(d), Duration::ZERO);
        assert_eq!(Pacing::Realtime.delay(d), d);
        assert_eq!(Pacing::Speedup(4.0).delay(d), Duration::from_millis(200));
        assert_eq!(Pacing::Speedup(0.5).delay(d), Duration::from_millis(1600));
        // A take's offsets are input too: no factor or offset makes the delay panic, and
        // it stays small enough to add to the response's start.
        let huge = Duration::from_millis(u64::MAX);
        for p in [
            Pacing::Realtime,
            Pacing::Speedup(MIN_SPEEDUP),
            Pacing::Speedup(1e300),
        ] {
            let delay = p.delay(huge);
            assert!(
                tokio::time::Instant::now().checked_add(delay).is_some(),
                "{p}"
            );
        }
    }

    /// `--pacing` refuses factors so small that the delays overflow (`1e-28` panicked
    /// replay's connection task).
    #[test]
    fn pacing_refuses_tiny_factors() {
        for tiny in ["1e-28", "0.0001x", "5e-324"] {
            let err = tiny.parse::<Pacing>().unwrap_err();
            assert!(err.contains("at least 0.001"), "{tiny}: {err}");
        }
        assert_eq!("0.001x".parse(), Ok(Pacing::Speedup(0.001)));
    }

    struct HoldOne(Option<StreamEvent>);

    impl EventStage for HoldOne {
        fn push(&mut self, event: StreamEvent, out: &mut Vec<StreamEvent>) {
            out.extend(self.0.replace(event));
        }
        fn finish(&mut self, out: &mut Vec<StreamEvent>) {
            out.extend(self.0.take());
        }
    }

    /// The contract a hold-back stage (e.g. redaction) relies on: what it holds comes
    /// out, in order, by `finish`.
    #[test]
    fn stages_may_hold_events_back() {
        let ev = |n: u64| StreamEvent {
            offset: Duration::from_millis(n),
            event: None,
            id: None,
            data: Some(n.to_string()),
        };
        for stage in [
            Box::new(PassThrough) as Box<dyn EventStage>,
            Box::new(HoldOne(None)),
        ] {
            let mut stage = stage;
            let mut out = Vec::new();
            for n in 0..3 {
                stage.push(ev(n), &mut out);
            }
            stage.finish(&mut out);
            assert_eq!(out, vec![ev(0), ev(1), ev(2)]);
        }
    }

    async fn collect(body: axum::body::Body) -> anyhow::Result<bytes::Bytes> {
        Ok(axum::body::to_bytes(body, usize::MAX).await?)
    }

    fn recorded(outcome: StreamOutcome) -> RecordedStream {
        RecordedStream {
            events: vec![
                StreamEvent {
                    offset: Duration::from_millis(0),
                    event: Some("a".into()),
                    id: Some("e1".into()),
                    data: Some("{}".into()),
                },
                StreamEvent {
                    offset: Duration::from_millis(150),
                    event: None,
                    id: None,
                    data: Some("[DONE]".into()),
                },
            ],
            end: StreamEnd {
                offset: Duration::from_millis(200),
                outcome,
            },
        }
    }

    #[tokio::test]
    async fn replays_events_and_ends_as_recorded() {
        let t = std::time::Instant::now();
        let bytes = collect(replay_body(
            recorded(StreamOutcome::Complete),
            Pacing::Instant,
            None,
        ))
        .await
        .unwrap();
        assert!(t.elapsed() < Duration::from_millis(100));
        assert_eq!(
            &bytes[..],
            b"event: a\nid: e1\ndata: {}\n\ndata: [DONE]\n\n"
        );

        let t = std::time::Instant::now();
        let bytes = collect(replay_body(
            recorded(StreamOutcome::Complete),
            Pacing::Speedup(2.0),
            None,
        ))
        .await
        .unwrap();
        let elapsed = t.elapsed();
        assert!(elapsed >= Duration::from_millis(100), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(200), "{elapsed:?}");
        assert!(bytes.ends_with(b"[DONE]\n\n"));

        let t = std::time::Instant::now();
        let result = collect(replay_body(
            recorded(StreamOutcome::UpstreamError),
            Pacing::Realtime,
            None,
        ))
        .await;
        assert!(t.elapsed() >= Duration::from_millis(200));
        assert!(result.is_err(), "interrupted streams break off");
    }

    /// The client has stopped reading while the last recorded events are still on
    /// their way (the connection holds only 4 KiB). They must all reach it when it
    /// reads again, and only then must the connection break: the break may not
    /// overtake the events (ADR 0004 item 6).
    #[tokio::test]
    async fn interrupted_replay_delivers_every_event_to_a_client_that_lags() {
        let events: Vec<StreamEvent> = (0..64)
            .map(|n| StreamEvent {
                offset: Duration::ZERO,
                event: Some("content_block_delta".into()),
                id: None,
                data: Some(format!("{n:02}{}", "x".repeat(1000))),
            })
            .collect();
        let expected: String = events
            .iter()
            .map(|e| {
                sse::encode(&SseEvent {
                    event: e.event.clone(),
                    id: None,
                    data: e.data.clone(),
                })
            })
            .collect();
        for outcome in [StreamOutcome::ClientClosed, StreamOutcome::UpstreamError] {
            let stream = RecordedStream {
                events: events.clone(),
                end: StreamEnd {
                    offset: Duration::ZERO,
                    outcome,
                },
            };
            let app =
                axum::Router::new().fallback(move |ConnectInfo(breaker): ConnectInfo<Breaker>| {
                    let stream = stream.clone();
                    async move {
                        let body = replay_body(stream, Pacing::Instant, Some(breaker));
                        axum::response::Response::new(body)
                    }
                });
            let (mut client, server) = tokio::io::duplex(4096);
            let listener = BreakableListener(OneConnection(Some(server)));
            let app = app.into_make_service_with_connect_info::<Breaker>();
            let serve = tokio::spawn(axum::serve(listener, app).into_future());
            client
                .write_all(b"GET / HTTP/1.1\r\nhost: retake\r\n\r\n")
                .await
                .unwrap();
            // Let the replay run ahead of the client: it reaches the end of the
            // recorded stream while most of it is still waiting to be written.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut raw = Vec::new();
            let _ = client.read_to_end(&mut raw).await;
            serve.abort();
            let (body, ended_normally) = dechunk(&raw);
            assert!(!ended_normally, "{outcome:?}: the stream breaks off");
            assert_eq!(
                String::from_utf8_lossy(&body).matches("event: ").count(),
                events.len(),
                "{outcome:?}: every recorded event reaches the client"
            );
            assert_eq!(body, expected.as_bytes(), "{outcome:?}");
        }
    }

    /// A recorder writing a real JSONL take at `dir/_main.take` (with its redacting
    /// stage), and the path of the file being written.
    fn jsonl_recorder_context(dir: &std::path::Path) -> (RecordContext, std::path::PathBuf) {
        use crate::control::{Kind, Sink, Takes};
        use crate::take::{TakeHeader, TakeStore, jsonl::JsonlTakeStore};
        let policy = Arc::new(crate::redact::policy::Policy::builtin());
        let store = Arc::new(JsonlTakeStore::new(Arc::clone(&policy)));
        let path = dir.join("_main.take");
        let header = TakeHeader::new(std::time::SystemTime::now(), None);
        let writer: SharedWriter = Arc::new(std::sync::Mutex::new(Some(
            store.create(&path, &header).unwrap(),
        )));
        let sink = Sink::Record {
            writer: Arc::clone(&writer),
            errors: None,
        };
        let kind = Kind::Record {
            store,
            allow_errors: true,
            keep_failed: false,
        };
        let takes = Takes::new(
            kind,
            dir.to_owned(),
            sink,
            Duration::from_secs(1),
            "t".into(),
        );
        let mode = crate::proxy::Mode::Replay {
            pacing: Pacing::Instant,
            verbose: false,
        };
        let state = Arc::new(ProxyState::new(mode, Arc::new(takes), policy));
        let ctx = RecordContext {
            writer,
            state,
            errors: None,
        };
        (ctx, dir.join("_main.take.partial"))
    }

    /// Records `first` (written at once), then queues `last(recorder)` behind a busy
    /// one-thread blocking pool, as on a loaded machine, and drops it there: the client
    /// went away and the body holding the recorder is dropped. Returns the event names
    /// and `stream_end` outcomes in the take.
    fn drop_while_queued<F, Fut>(first: &'static [u8], last: F) -> (Vec<String>, Vec<String>)
    where
        F: FnOnce(StreamRecorder) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (ctx, partial) = jsonl_recorder_context(dir.path());
        rt.block_on(async move {
            let mut recorder = begin(ctx).await;
            recorder.chunk(first).await;

            // Occupy the only blocking thread, so the next write waits in the queue.
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
            let busy = tokio::task::spawn_blocking(move || {
                started_tx.send(()).unwrap();
                let _ = gate_rx.recv();
            });
            started_rx.recv().unwrap();
            let mut queued = Box::pin(last(recorder));
            let timeout = tokio::time::timeout(Duration::from_millis(20), &mut queued);
            assert!(timeout.await.is_err(), "the write is queued");
            // Free the blocking thread a little later, from elsewhere: dropping the
            // recorder may wait for its queued write.
            let opener = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                gate_tx.send(()).unwrap();
            });
            drop(queued);
            opener.join().unwrap();
            busy.await.unwrap();
            // Let anything still queued run.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
        });

        take_events_and_ends(&partial)
    }

    async fn begin(ctx: RecordContext) -> StreamRecorder {
        let request = Request {
            provider: crate::exchange::Provider::Anthropic,
            method: "POST".into(),
            path: "/v1/messages".into(),
            query: None,
            headers: Vec::new(),
            body: bytes::Bytes::from_static(b"{}"),
        };
        StreamRecorder::begin(ctx, request, 200, Vec::new(), Instant::now())
            .await
            .unwrap()
    }

    /// The event names and `stream_end` outcomes in the take being written at `partial`.
    fn take_events_and_ends(partial: &std::path::Path) -> (Vec<String>, Vec<String>) {
        let text = std::fs::read_to_string(partial).unwrap();
        eprintln!("{text}");
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let field = |kind: &str, name: &str| -> Vec<String> {
            lines
                .iter()
                .filter(|l| l["type"] == kind)
                .map(|l| l[name].as_str().unwrap().to_owned())
                .collect()
        };
        (field("event", "event"), field("stream_end", "outcome"))
    }

    const START: &[u8] = b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n";

    /// A text delta, which the redacting stage holds back, and an error event behind it.
    const DELTA_AND_ERROR: &[u8] = b"event: content_block_delta\ndata: {\"type\":\
        \"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\
        \"text\":\"Let me\"}}\n\nevent: error\ndata: {\"type\":\"error\"}\n\n";

    /// The provider ended the stream, and the client went away while that end (with the
    /// events the redacting stage held back) waited to be written: everything is
    /// written, and the stream ends as the provider ended it (ADR 0004 item 6).
    #[test]
    fn a_recorder_dropped_while_its_end_is_queued_still_records_every_event() {
        let (events, ends) = drop_while_queued(START, |mut recorder| async move {
            recorder.chunk(DELTA_AND_ERROR).await;
            recorder.end(StreamOutcome::Complete).await;
        });
        assert_eq!(events, ["message_start", "content_block_delta", "error"]);
        assert_eq!(ends, ["complete"]);
    }

    /// The client went away while events were waiting to be written: they are written,
    /// then the stream ends as closed by the client.
    #[test]
    fn a_recorder_dropped_while_events_are_queued_still_records_them() {
        let (events, ends) = drop_while_queued(START, |mut recorder| async move {
            recorder
                .chunk(
                    b"event: message_delta\ndata: {\"type\":\"message_delta\"}\n\n\
                      event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                )
                .await;
        });
        assert_eq!(events, ["message_start", "message_delta", "message_stop"]);
        assert_eq!(ends, ["client_closed"]);
    }

    /// The proxy's server can finish before a connection drops its last response body,
    /// and the recorder in it (axum drops the connection after reporting it closed).
    /// Stopping the proxy waits for the recorder, so its end reaches the take before
    /// the take is closed.
    #[tokio::test(flavor = "multi_thread")]
    async fn stopping_the_proxy_waits_for_recorders_to_end_their_streams() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, partial) = jsonl_recorder_context(dir.path());
        let proxy = crate::proxy::Proxy::start(Arc::clone(&ctx.state))
            .await
            .unwrap();
        let mut recorder = begin(ctx).await;
        recorder.chunk(START).await;
        let mut stop = tokio::spawn(proxy.stop());
        let early = tokio::time::timeout(Duration::from_millis(100), &mut stop).await;
        assert!(early.is_err(), "stopping waits for the recorder");
        drop(recorder); // the client went away; the body is dropped late
        tokio::time::timeout(Duration::from_secs(5), stop)
            .await
            .unwrap()
            .unwrap();
        let (events, ends) = take_events_and_ends(&partial);
        assert_eq!(events, ["message_start"]);
        assert_eq!(ends, ["client_closed"]);
    }
}
