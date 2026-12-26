# 0004. Stream representation

- Status: Accepted
- Date: 2026-11-30
- Deciders: project owner

## Context

Most agent traffic is streamed as server-sent events (SSE). Streaming is where the subtle
problems live: partial tool-call JSON, thinking deltas and their signatures, errors in the
middle of a stream, usage reported at the end, and timing that affects timeouts and
cancellation. Replay must give the agent's streaming code real material to work with.

## Decision

1. **Streams are stored as parsed SSE events**, one `event` record per line. Each record
   holds:
   - the event name
   - the exact `data` payload: parsed JSON when it is JSON, a string otherwise (e.g.
     `[DONE]`)
   - the SSE `id` field, when present (`retry:` fields and comment lines are not stored)
   - a millisecond offset from when the response headers arrived

   A streamed `response` record carries `"stream": true` and has no body.

   An event may hold at most 16 MiB while it is parsed (its unfinished line and the
   `data:` lines before it). A longer event cuts the stream off for the client and the
   take, as `upstream_error` (item 5): the parser would otherwise hold it in memory
   however long it grew.

2. **Events are verbatim, except where redaction changed text across event boundaries.**
   When a secret spans events N and N+1, the whole placeholder goes into event N and the
   rest of the secret is trimmed from N+1 (see ADR 0005). In that case the split points
   differ from what the provider sent.

3. **Network chunk boundaries are not recorded.** Bugs caused by an event being split across
   two network chunks are out of scope.

4. **Replay sends the recorded events in order.** Pacing is selectable with `--pacing`
   (`RETAKE_PACING`): `instant` (default), `realtime`, or a speed-up factor.

5. **Every stream ends with a `stream_end` record** whose `outcome` is `complete`,
   `upstream_error` (the provider's connection broke) or `client_closed` (the client stopped
   reading). A stream with no `stream_end` was still in flight when recording stopped; it
   is not replayed, and replay warns. An `error` event inside the stream does not change
   `stream_end`; the exchange's error class is derived from its events (ADR 0003 #4).
   Nor does a missing ending: an OpenAI stream closed without the event its endpoint ends
   with, such as `data: [DONE]`, keeps the outcome it was recorded with, and only its
   class counts it as cut off (decision log rows OA6 and RSE1).

6. **Interrupted streams:**
   - `client_closed` streams are kept, and replay reproduces the break: an agent cancelling
     a stream is its own behaviour and worth testing.
   - The take holds every event the client received: events are appended before their
     bytes are handed to the client, and a stream's end is written only after every
     queued write. It may also hold events read from the provider that the client never
     read, because the proxy only notices the client is gone on its next write.
   - When the provider's end of the stream and the client's close race, whichever end was
     being written first wins: a stream already ending as `complete` or `upstream_error`
     keeps that outcome, and otherwise it ends `client_closed`.
   - `upstream_error` streams are treated as transient errors (ADR 0003 decision 4): if the
     same request is then retried successfully, the interrupted exchange is dropped;
     otherwise the recording is refused, unless the test opts in with `expect_errors` /
     `--allow-errors`.

## Alternatives considered

- **Raw bytes including network chunk boundaries.** Would catch SSE parser bugs at chunk
  splits, but boundaries vary by network and are irrelevant to the agent's logic.
- **Final assembled message only, with the stream rebuilt on replay.** Invents text split
  points, partial tool-call JSON and timing. Loses errors in the middle of a stream and
  thinking signatures. It reintroduces the "rebuild from a normalized model" approach
  rejected in ADR 0001.

## Consequences

- Positive: streaming parsers, partial tool-call handling, mid-stream errors and timeouts
  are tested against real provider behaviour.
- Negative: streamed cassettes are larger than final messages; the verbatim guarantee has
  a documented exception for redaction.
- Follow-ups: representation of non-SSE streaming formats (e.g. Bedrock event streams).
  Settled since: compressed streams are decoded and recorded (ADR 0009 #10), and streams
  the client cut off are recorded as `client_closed` (item 6).
