//! Streamed (SSE) responses (ADR 0004): recording them as events while they pass through.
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
//! appending: redaction will hold back one event per content block there to catch secrets
//! split across events (ADR 0005 item 4). This slice only has [`PassThrough`].
//!
//! The events in a chunk are appended before the chunk is handed to the client, so by the
//! time the client has seen an event it is on disk (as for non-streamed exchanges, whose
//! records are written before the client gets the response).

use crate::exchange::{Headers, Request, StreamEnd, StreamEvent, StreamOutcome};
use crate::proxy::{ProxyState, SharedWriter, bump};
use crate::sse::SseParser;
use crate::take::{StreamId, TakeWriter};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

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

/// The stage used until redaction exists: every event is ready at once.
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
}

/// Records one stream as it passes through.
///
/// A write error is reported once; the recorder then stops writing, the stream is left
/// unfinished in the take (readers drop it) and the client still gets every byte.
pub struct StreamRecorder {
    ctx: RecordContext,
    id: StreamId,
    what: String,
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
        stage: Box<dyn EventStage>,
    ) -> Option<StreamRecorder> {
        let what = format!("{} {}", request.method, request.path);
        let result = with_writer(&ctx.writer, move |w| {
            w.begin_stream(&request, status, &headers)
        })
        .await;
        match result {
            Ok(id) => Some(StreamRecorder {
                ctx,
                id,
                what,
                started,
                parser: SseParser::new(),
                stage,
                done: false,
            }),
            Err(e) => {
                bump(&ctx.state.counters.write_errors);
                eprintln!("retake: failed to record {what}: {e:#}");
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
            self.finish(result, outcome);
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

    fn finish(&mut self, result: anyhow::Result<()>, outcome: StreamOutcome) {
        if self.check(result) {
            self.done = true;
            bump(&self.ctx.state.counters.recorded);
            if outcome != StreamOutcome::Complete {
                bump(&self.ctx.state.counters.interrupted_streams);
            }
        }
    }

    /// Reports a write error once and stops recording. Returns whether `result` is `Ok`.
    fn check<T>(&mut self, result: anyhow::Result<T>) -> bool {
        match result {
            Ok(_) => true,
            Err(e) => {
                self.done = true;
                bump(&self.ctx.state.counters.write_errors);
                eprintln!("retake: failed to record {}: {e:#}", self.what);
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
                    None => Err(anyhow::anyhow!("take already finished")),
                },
                Err(_) => Err(anyhow::anyhow!(
                    "take writer is unusable after an earlier panic"
                )),
            };
            self.finish(result, outcome);
        }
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
            None => Err(anyhow::anyhow!("take already finished")),
        }
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("take writer panicked: {e}")))
}
