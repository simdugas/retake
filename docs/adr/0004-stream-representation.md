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
   - a millisecond offset from the start of the response
2. **Events are verbatim, except where redaction changed text across event boundaries.**
   When a secret spans events N and N+1, the whole placeholder goes into event N and the
   rest of the secret is trimmed from N+1 (see ADR 0005). In that case the split points
   differ from what the provider sent.
3. **Network chunk boundaries are not recorded.** Bugs caused by an event being split across
   two network chunks are out of scope.
4. **Replay sends the recorded events in order.** Pacing is selectable: `instant` (default),
   `realtime`, or a speed-up factor.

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
- Negative: streamed cassettes are larger than final messages; the verbatim guarantee has a
  documented exception for redaction.
- Follow-ups: representation of non-SSE streaming formats (e.g. Bedrock event streams);
  recording of streams cut off by the client.
