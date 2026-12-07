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
| An `error` event in a `200` stream: `overloaded_error`, `api_error`, `rate_limit_error` or a type not listed here | As a `529`: dropped if retried successfully, otherwise refuses | Kept |
| An `error` event of type `authentication_error`, `permission_error` or `billing_error` | Refuses the recording | Kept |
| An `error` event of type `invalid_request_error`, `not_found_error` or `request_too_large` | Kept | Kept |

A stream can report an error in the middle, as an `error` event after the `200` status
(the provider's overload is the common case). The event's error type decides, as in the
table, also when the client closed the stream after it; the take stores the stream as
it was, event included.

`--allow-errors` (`RETAKE_ALLOW_ERRORS`) applies to the whole run. With the pytest plugin,
`@pytest.mark.retake(expect_errors=[429])` keeps the listed statuses for one test, and
error types name `error` events in a stream: `expect_errors=[529, "overloaded_error"]`
keeps an overload whether it comes as a status or in the stream; see the
plugin's [README](https://github.com/simdugas/retake/blob/main/python/pytest-retake/README.md#per-test-settings).

Dropped and refused exchanges are listed in the recording summary. A refused recording's
`.partial` file can be removed with `retake clean`; see
[Leftover `.partial` files](session-dependents.md#leftover-partial-files).
