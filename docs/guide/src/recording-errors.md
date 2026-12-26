# Errors while recording

A take should hold the responses your tests normally get, not a one-off outage or a
problem with your account. So when the provider answers with an error while you record,
Retake decides whether to keep the error, drop it, or refuse the whole recording.

## What Retake does with each error

| Response while recording | Default | With `--allow-errors` |
|---|---|---|
| `401`, `402` or `403`, an account error | Refuses the recording | Kept |
| `429`, any `5xx`, a stream the provider cut off, or a failed connection, followed by a successful retry | Dropped, and the retry is kept | Kept |
| The same errors, never retried successfully | Refuses the recording | Kept |
| Other errors, such as `400` | Kept | Kept |
| Error type `overloaded_error`, `api_error`, `rate_limit_error`, or a type not listed here | Treated as a `529`: dropped if a retry succeeds, otherwise refuses | Kept |
| Error type `authentication_error`, `permission_error` or `billing_error` | Refuses the recording | Kept |
| Error type `invalid_request_error`, `not_found_error` or `request_too_large` | Treated as a `400`: kept | Kept |

OpenAI uses other names, listed in
[OpenAI error types](#openai-error-types).

A failed connection is a request that never reached the provider. Your command sees it as
a `502`.

Retake decides whether to refuse a recording when the test or the run ends. It never
stops a run early. The recording summary lists every exchange that Retake dropped or
refused.

## Refused recordings

A refused recording leaves the previous take in place, and the run exits with a non-zero
code.

Retake keeps the new recording as `<name>.take.partial` so you can see what went wrong.
The file has no footer, and its header gives the reason in a `"refused"` field. The
summary names the file, and `retake finalize` never completes it. Remove it with
`retake clean` once you're done. See
[Leftover `.partial` files](session-dependents.md#leftover-partial-files).

If the [final scan](redaction.md#final-scan) finds a secret in the refused recording,
Retake deletes the file instead.

## Failed writes

If Retake can't write part of a recording, for example because the disk is full or it
can't write to `_blobs/`, it refuses the recording. It does this even with
`--allow-errors`, because the take would be missing what failed to be written.

The previous take stays, Retake keeps the `.partial` file as for any refused recording,
the test fails and the run exits with a non-zero code.

## How Retake finds an error's type

An error's type can come from two places, and Retake uses the same table for both:

- An `error` event in a stream, which arrives after a `200` status. An overloaded
  provider is the common case. The event decides, even if your command closed the stream
  after it.
- The JSON body of a response that isn't streamed and has a status of `400` or above.
  Retake reads `error.type`, as in
  `{"type": "error", "error": {"type": "billing_error", ...}}`.

For a response body, the status and the error type can each put the error in a different
row of the table. The stricter row wins, so an error type can make an error stricter but
never milder. For example:

- A `400` with `billing_error` refuses the recording, like a `402`.
- A `400` with `overloaded_error` is a temporary error.
- A `401` with `invalid_request_error` is still an account error.

If the body isn't JSON or has no `error.type`, Retake goes by the status alone. Retake
never reads error messages, and the take stores the response exactly as it was.

## OpenAI error types

OpenAI errors have a `type` and often a `code`. Retake uses the code when it's one of
those below, and the type otherwise. That's the name `expect_errors` takes too.

| OpenAI code or type | Default |
|---|---|
| `insufficient_quota`, `invalid_api_key`, `account_deactivated`, `billing_hard_limit_reached`, `credit_balance_exhausted`, `organization_spend_limit_exceeded`, `project_spend_limit_exceeded`, `api_key_spend_limit_exceeded`, `organization_usage_limit_exceeded` | Refuses the recording |
| `invalid_request_error`, `model_not_found`, `context_length_exceeded` | Treated as a `400`: kept |
| Anything else, such as `server_error`, `rate_limit_error` or `service_unavailable_error` | Treated as a `529`: dropped if a retry succeeds, otherwise refuses |

So a `429` with `insufficient_quota`, which OpenAI sends when your account is out of
credit, refuses the recording instead of being retried.

In an OpenAI stream, an event whose data is a JSON object with an `error` member is an
error event. So are the Responses API's `error` and `response.failed` events.

A stream that stops before its last event counts as one the provider cut off. The take
still records how the stream really ended. The last event is:

- For Chat Completions, `data: [DONE]`.
- For the Responses API, `response.completed`, `response.incomplete` or
  `response.failed`.

## Keeping errors on purpose

Some tests need an error in their take, for example a test of how your code handles a
rate limit.

`--allow-errors`, or the `RETAKE_ALLOW_ERRORS` environment variable, keeps every error for
the whole run.

With the pytest plugin, `@pytest.mark.retake(expect_errors=[...])` keeps the listed errors
for one test. You can list statuses and error types:

- A status keeps every error with that status in a response that isn't streamed, even
  one whose error type is stricter. `expect_errors=[400]` keeps a `400` with
  `billing_error` too.
- An error type keeps that error however it arrives.
  `expect_errors=[529, "overloaded_error"]` keeps an overload whether it comes as a
  status, in an error body or in a stream. `expect_errors=["billing_error"]` keeps a
  billing error whether its status is `400` or `402`.

A status can't match an `error` event in a stream, because the stream's status is `200`.
List the error type instead. The plugin's
[README](https://github.com/simdugas/retake/blob/main/python/pytest-retake/README.md#per-test-settings)
has more detail.

The take's footer lists the account and temporary errors that a recording kept on purpose,
in `kept_errors`, and `retake check` doesn't warn about them.
