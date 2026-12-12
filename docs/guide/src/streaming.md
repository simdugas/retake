# Streaming

When a request sets `"stream": true`, the provider sends its response as server-sent
events. Retake records each event in the take and replays the events in the same order,
so your streaming code gets the same partial text, partial tool-call JSON and errors that
the provider sent.

## Recording

While recording, each event reaches your command as soon as it arrives. Retake writes the
event to the take as an `event` record. Each `event` record holds the event's name, its
data, its `id` if it has one, and the time in milliseconds since the response headers
arrived. See [The take file](take-file.md).

Retake stores the events exactly as the provider sent them, with one exception. If a
secret is split across two events, Retake puts the whole placeholder in the first event
and removes the rest of the secret from the second. See
[Redaction: Streams](redaction.md#streams).

Retake doesn't record how the events were split into network packets.

## Replay speed

On replay, Retake sends the recorded events in order. `--pacing`, or the `RETAKE_PACING`
environment variable, sets how fast:

- `instant` sends every event at once. This is the default.
- `realtime` sends each event at the time it was recorded, so text appears at the speed
  the model generated it.
- A number is a speed-up factor. `4` replays four times faster than recorded, and `0.5`
  replays at half speed. The smallest factor is `0.001`.

## Streams that stop early

Every stream in a take ends with a `stream_end` record. It says how the stream ended:

- `complete`: the provider ended the stream.
- `client_closed`: your command stopped reading. Retake keeps these streams and replays
  them the same way, so you can test code that cancels a stream.
- `upstream_error`: the connection to the provider broke. Retake treats this as a
  temporary error. If your command retries the same request and the retry succeeds,
  Retake drops the broken exchange. Otherwise it refuses the recording, unless the test
  expects the error. See [Errors while recording](recording-errors.md).

A stream without a `stream_end` record was still running when the recording stopped.
Replay doesn't serve it, and warns.

## Example

[`examples/refund_stream/main.rs`](https://github.com/simdugas/retake/blob/main/examples/refund_stream/main.rs)
does the same task as the refund example with `"stream": true`. It reads the events
itself, prints text as it arrives, and rebuilds each assistant message from the events.
Its take is `examples/refund_stream/_main.take`.

To watch the text appear at the speed it was generated, replay it with
`--pacing realtime`:

```sh
env -u ANTHROPIC_API_KEY ANTHROPIC_MODEL=claude-haiku-5-5 \
  retake replay --pacing realtime --takes-dir examples/refund_stream \
  -- cargo run -q --example refund_stream
```
