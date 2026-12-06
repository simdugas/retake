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
use crate::errors::{Observed, RetryKey, SharedErrors, classify};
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
        let result = with_writer(&self.ctx.writer, move |w| {
            ready.iter().try_for_each(|e| w.append_event(id, e))
        })
        .await;
        self.check(result);
    }

    /// Ends the stream with `outcome`: flushes the stage and appends `stream_end`.
    pub async fn end(&mut self, outcome: StreamOutcome) {
        if let Some(write) = self.prepare_end(outcome) {
            let result = with_writer(&self.ctx.writer, write).await;
            if let Some(observed) = self.finish(result, outcome) {
                self.ctx.track(observed).await;
            }
        }
    }

    /// The writes that end the stream, or `None` if there is nothing left to do.
    #[allow(clippy::type_complexity)]
    fn prepare_end(
        &mut self,
        outcome: StreamOutcome,
    ) -> Option<impl FnOnce(&mut dyn TakeWriter) -> anyhow::Result<()> + Send + 'static> {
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
        let detail = match outcome {
            StreamOutcome::Complete => self.status.to_string(),
            StreamOutcome::UpstreamError => "stream cut off by the provider".to_owned(),
            StreamOutcome::ClientClosed => "stream closed by the client".to_owned(),
        };
        Some(Observed {
            id: self.id.exchange(),
            key: self.retry_key.take()?,
            class: classify(self.status, Some(outcome)),
            status: self.status,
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
        if self.done || self.ctx.state.abandoned.load(Ordering::SeqCst) {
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

/// Runs `f` on the take writer on the blocking thread pool.
pub async fn with_writer<T: Send + 'static>(
    writer: &SharedWriter,
    f: impl FnOnce(&mut dyn TakeWriter) -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let writer = Arc::clone(writer);
    tokio::task::spawn_blocking(move || {
        let mut guard = writer
            .lock()
            .map_err(|_| anyhow::anyhow!("take writer is unusable after an earlier panic"))?;
        match guard.as_mut() {
            Some(w) => f(w.as_mut()),
            None => Err(TakeClosed.into()),
        }
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("take writer panicked: {e}")))
}

/// How fast replay serves a recorded stream's events (ADR 0004 item 4).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Pacing {
    /// Every event at once (the default).
    #[default]
    Instant,
    /// Each event at its recorded offset from the start of the response.
    Realtime,
    /// Recorded offsets divided by this factor (finite, greater than 0); `2` is twice as
    /// fast as recorded, `0.5` half as fast.
    Speedup(f64),
}

impl Pacing {
    /// How long after the response starts something recorded at `offset` is served.
    pub fn delay(self, offset: Duration) -> Duration {
        match self {
            Pacing::Instant => Duration::ZERO,
            Pacing::Realtime => offset,
            Pacing::Speedup(factor) => offset.div_f64(factor),
        }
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
                    Ok(f) if f.is_finite() && f > 0.0 => Ok(Pacing::Speedup(f)),
                    _ => Err(format!(
                        "expected `instant`, `realtime` or a speed-up factor greater than 0 \
                         (e.g. `4`), got {s:?}"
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
}
