# Reading a take: `retake show`

A take is JSON Lines, which you can read but is long. Every request repeats the whole
conversation, and a streamed reply is spread over dozens of event records. `retake show`
prints a take as the conversation it recorded.

Like `retake check` and `retake ls`, `retake show` only reads files. It calls no API,
needs no API key, and shows redacted values as they were recorded. It doesn't follow
symbolic links inside the takes directory, and warns about linked directories.

```text
$ retake show --takes-dir examples/pytest_refund/takes test_refund.py::test_refund_half_streamed
test_refund.py/test_refund_half_streamed.take
  test      test_refund.py::test_refund_half_streamed
  recorded  2026-12-06T03:52:14.152Z (2h ago) by Retake 0.1.0
  result    passed
  stale     no
  models    claude-haiku-5-5
  exchanges 3

#0 POST /v1/messages -> 200, streamed
   model claude-haiku-5-5, request-id req_011ChjnyiZ6HtERiFVgvUcJQ, anthropic-version 2026-10-21
   tools     get_order, refund_order
   user
     refund half of order 100
   assistant  stop tool_use, tokens 507 in, 85 out
     thinking (no text returned, only its signature)
     tool_use get_order {"id":100}  toolu_013K8LmYfzy2hwaJkNmcykP1
   stream    13 events, complete after 0.325s

#1 POST /v1/messages -> 200, streamed
   ...
```

## Which takes

Each argument names takes in one of three ways. Retake tries them in this order:

1. A take file's path, such as `tests/takes/test_refund.py/test_refund_half.take`.
2. A path relative to the takes directory, with or without `.take`, as `retake ls --json`
   prints it. For example, `test_refund.py/test_refund_half`.
3. A test ID, as `retake ls` prints it. For example, `test_refund.py::test_refund_half`.
   `_main` and `_session` name the shared takes.

Without arguments, `retake show` shows every take in the takes directory, in the order
`retake ls` lists them. As for the other commands, `--takes-dir` sets the takes
directory.

## What it shows

For the take itself, `retake show` shows:

- its test ID
- when it was recorded, and by which version of Retake
- how the recording ended: `passed`, `failed`, `exit N`, `run unfinished` or
  `incomplete`
- whether it is [stale](checking-takes.md#stale-takes)
- the models and the number of exchanges
- the media types allowed with `--allow-unscanned`
- the [server-side resources](resources.md) it created or deleted
- its link to `_session.take`: the session IDs a test take uses, or which test takes use
  the IDs in `_session.take`. See
  [Session IDs and dependent takes](session-dependents.md).

For each exchange, numbered as in the take file, it shows:

- The method, path and status, and the requested model. It also shows the serving model
  if that differs, the request ID (`request-id`, or OpenAI's `x-request-id`) and the
  `anthropic-version` sent.
- For a Messages API or Chat Completions request, the system prompt, the tool names and
  the new turn. For OpenAI, the system prompt joins the `system` and `developer`
  messages, and `tool` messages show as tool results. The new turn is the messages after
  the last assistant turn, which the request answers. The earlier messages repeat what
  the previous exchanges showed.
- The reply: its text, tool calls with their name and input as compact JSON, tool
  results, thinking, refusals, the stop reason (OpenAI's `finish_reason`) and token
  usage. OpenAI tool-call arguments are parsed from their JSON string, and a stream's
  tool-call fragments are joined.
- For an API error, its type, its message, and how recording classifies it by its status
  and error type: `an account error`, `a transient error` or `a request error, kept`. If
  the error type made the class stricter, it also notes the status's own class. See
  [Errors while recording](recording-errors.md).
- For a stream, the reply assembled from its events, the number of events, and how the
  stream ended: `complete`, `upstream_error`, `client_closed`, or `unfinished` if it was
  still running when the recording stopped. With `upstream_error`, the connection to the
  provider failed. If the provider sent an `error` event, `retake show` shows it with how
  recording classifies its type.
- Exchanges that replay skips: those dropped because a retry succeeded, streams that
  never ended, and a request without a response.
- Other bodies, as compact JSON or text. Images, documents and files stored in a blob or
  withheld are shown by media type, size, and blob file or hash, never their content. A
  missing blob file is marked as missing.

Retake doesn't record how long a request took when the response isn't streamed. So only
streams show a time, which is when the stream ended.

## Options

`retake show` shortens long parts, and adds a note to each saying what it left out:

- the system prompt after its first line
- the earlier messages of each request
- thinking
- text after 20 lines, or tool results after 6
- JSON after 200 characters

`--full` shortens nothing.

`--exchange N` shows only exchange `N` of each take. A take without that exchange makes
`retake show` exit with code 1.

### Colour and escaping

Output is in colour when it goes to a terminal, unless the `NO_COLOR` environment
variable is set to a non-empty value.

`retake show` escapes control characters in the take, so a take can't send them to your
terminal. For example, an escape sequence that sets a terminal's title or clears its
screen is shown as `\x1b`. Invisible characters that reorder or hide text, such as the
right-to-left override, are shown as `\u{202e}`.

Newlines and tabs are kept only in text shown over several lines, such as messages. A
test ID, model or path always stays on one line. The other commands that quote from a
take, such as `check`, `reap` and `replay`, escape it the same way.

### No JSON output

`retake show` has no `--json` option. The take is already JSON, described by
[its schema](schemas.md), and tools such as `jq` read it directly.

## Errors

If a take can't be read or doesn't parse, `retake show` reports it on stderr with the line
and the reason. It still shows the other takes, then exits with code 1. An argument that
names no take also makes it exit with code 1. A missing takes directory exits with code
2. `retake check` says more about a take that doesn't parse.
