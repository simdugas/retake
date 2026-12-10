# Reading a take: `retake show`

A take is JSON Lines, readable but long: every request repeats the whole conversation,
and a streamed reply is spread over dozens of event records. `retake show` prints a take
as the conversation it recorded. Like `retake check` and `retake ls`, it only reads files:
it calls no API, needs no key, and shows redacted values as they were recorded. It does not
follow symbolic links inside the takes directory, and warns about linked directories.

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

Each argument names takes in one of three ways, tried in this order:

- a take file's path, such as `tests/takes/test_refund.py/test_refund_half.take`;
- a path relative to the takes directory, with or without `.take`, as `retake ls --json`
  prints it: `test_refund.py/test_refund_half`;
- a test ID, as `retake ls` prints it: `test_refund.py::test_refund_half`. `_main` and
  `_session` name the shared takes.

Without arguments, it shows every take in the takes directory, in the order `retake ls`
lists them. The takes directory is `--takes-dir`, as for the other commands.

## What it shows

For the take: its test ID, when and by which Retake it was recorded, how the recording
ended (`passed`, `failed`, `exit N`, `run unfinished` or `incomplete`), whether it is
stale (see [Stale takes](checking-takes.md#stale-takes)), the models, the exchange count,
the media types allowed with `--allow-unscanned`, the server-side resources it created or
deleted (see [Server-side resources](resources.md)), and its link to `_session.take`: the
session IDs a test take uses, or which test takes use the IDs of `_session.take` (see
[Session IDs and dependent takes](session-dependents.md)).

For each exchange, numbered as in the take file:

- the method, path and status, the requested model (and the serving one when it
  differs), the `request-id` and the `anthropic-version` sent;
- for a Messages API request, the system prompt, the tool names and the new turn: the
  messages after the last assistant turn that the request answers. The earlier messages
  repeat what the previous exchanges showed;
- the reply: its text, tool calls (name and input as compact JSON), tool results,
  thinking, the stop reason, and token usage. An API error shows its type, its message,
  and how recording classifies it by its status and error type (see
  [Errors while recording](recording-errors.md)): `an account error`, `a transient
  error`, or `a request error, kept`, noting the status's own class when the error type
  made it stricter;
- for a stream, the reply assembled from its events, the number of events, and how the
  stream ended: `complete`, `upstream_error` (the provider connection failed; an `error`
  event the provider sent is shown, with how recording classifies its type),
  `client_closed`, or `unfinished` (still in flight when the recording stopped);
- exchanges that replay skips: those dropped for a successful retry, streams that never
  ended, and a request without a response;
- other bodies as compact JSON or text. Images, documents, and files stored in a blob or
  withheld are shown by media type, size, and blob file (or hash), never their content.
  A blob file that is missing is marked so.

The time a request took is not recorded for non-streamed responses, so only streams
show it: the offset of the stream's end.

## Options

Long parts are cut, each with a note saying what was left out: the system prompt after
its first line, the earlier messages of each request, thinking, text after 20 lines
(tool results after 6), and JSON after 200 characters. `--full` cuts nothing.

`--exchange N` shows only exchange `N` of each take; a take without one exits 1.

Output is coloured when it goes to a terminal, unless the `NO_COLOR` environment variable
is set to a non-empty value. Control characters in the take (such as the escape
sequences that set a terminal's title or clear its screen) are shown escaped, as `\x1b`,
so a take cannot send them to the terminal; invisible characters that reorder or hide
text (such as the right-to-left override) are shown as `\u{202e}`. Newline and tab are
kept only in text shown over several lines, such as messages; a test ID, model or path
always stays on its line. Other commands (`check`, `reap`, `replay`) escape what they
quote from a take the same way. There is no `--json`:
the take is already JSON, described by [its schema](schemas.md), and tools such as `jq`
read it directly.

A take that cannot be read or does not parse is reported on stderr with the line and the
reason, the other takes are still shown, and `retake show` exits 1; so does an argument
that names no take. A missing takes directory exits 2. `retake check` says more about a
take that does not parse.
