# Errors while recording

An account error (`401`, `402`, `403`) refuses the recording. A transient error (`429`,
any `5xx`, a stream the provider cut off, or a request that failed to reach the provider,
which the client sees as a `502`) is dropped from the take if the same request is then
retried successfully, and refuses the recording otherwise. A refused recording leaves the
previous take in place and exits non-zero; its new recording stays as
`<name>.take.partial`, without a footer and with the reason in its header (`"refused"`),
for debugging (the summary names it; `retake finalize` never completes it), unless the
[final scan](redaction.md#final-scan) finds a secret in it, in which case it is deleted.
Refusal is decided when the test or run ends; the run is never stopped early.
`--allow-errors` keeps every response as recorded. Other errors, such as `400`, are
always kept.

A write that fails while recording (a full disk, a `_blobs/` directory that cannot be
written) refuses the recording too, whatever `--allow-errors` says, since the take would
lack what failed to be written: the previous take stays, the `.partial` is kept the same
way, the test fails and the run exits non-zero.

| Response while recording | Default | With `--allow-errors` |
|---|---|---|
| `401`, `402`, `403` (account) | Refuses the recording | Kept |
| `429`, any `5xx`, a cut-off stream, a failed connection (`502`), then a successful retry | Dropped; the retry is kept | Kept |
| The same, never retried successfully | Refuses the recording | Kept |
| Other errors, such as `400` | Kept | Kept |
| Error type `overloaded_error`, `api_error`, `rate_limit_error`, or a type not listed here | As a `529`: dropped if retried successfully, otherwise refuses | Kept |
| Error type `authentication_error`, `permission_error`, or `billing_error` | Refuses the recording | Kept |
| Error type `invalid_request_error`, `not_found_error`, or `request_too_large` | As a `400`: kept | Kept |

An error's type comes from one of two places, classified with the same table:

- an `error` event in a stream, after the `200` status (the provider's overload is the
  common case). The event decides, also when the client closed the stream after it;
- the JSON body of a response that is not streamed, with a status of `400` or above:
  its `error.type`, as in `{"type": "error", "error": {"type": "billing_error", ...}}`.

For a body, the status and the error type each give a class, and the stricter one
decides: an error type can make an error stricter, never milder. A `400` with
`billing_error` refuses the recording like a `402`, a `400` with `overloaded_error` is
transient, and a `401` with `invalid_request_error` is still an account error. A body
that is not JSON, or has no `error.type`, is classified by its status alone. Error
messages are never read. The take stores the response as it was.

`--allow-errors` (`RETAKE_ALLOW_ERRORS`) applies to the whole run. With the pytest plugin,
`@pytest.mark.retake(expect_errors=[429])` keeps the listed statuses for one test, and
error types name errors however they arrive: `expect_errors=[529, "overloaded_error"]`
keeps an overload whether it comes as a status, in an error body, or in a stream, and
`expect_errors=["billing_error"]` keeps a billing error whether its status is `400` or
`402`. A status keeps every non-streamed error of that status, even one whose error type
is stricter: `expect_errors=[400]` keeps a `400` with `billing_error` too. A status does
not name an `error` event in a stream, whose status is `200`; see
the plugin's [README](https://github.com/simdugas/retake/blob/main/python/pytest-retake/README.md#per-test-settings).

Dropped and refused exchanges are listed in the recording summary. A refused recording's
`.partial` file can be removed with `retake clean`; see
[Leftover `.partial` files](session-dependents.md#leftover-partial-files).
