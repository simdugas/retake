# `pytest_docs`: a showcase pytest suite

A small agent ([`docs_agent.py`](docs_agent.py)) that answers support questions about a
one-page PDF, [`returns-policy.pdf`](returns-policy.pdf) (fictional), with the official
`anthropic` Python SDK, and a pytest suite ([`test_docs.py`](test_docs.py)) for it. The
agent is kept small; the suite exists to show Retake's features in one place:

| Feature | Where | What the takes show |
|---|---|---|
| [Session-scoped fixture](../../docs/guide/src/session-dependents.md) | `policy_file` in [`conftest.py`](conftest.py) uploads the PDF through the Files API once per run | the upload in `takes/_session.take`; `test_return_window` and `test_ticket_reply` send its file ID, so they are dependents of `_session.take` and are re-recorded with it |
| [Server-side resources](../../docs/guide/src/resources.md) | the same upload | a `resource` record for the file in `_session.take`; `retake reap` deletes the file after recording |
| [Binary content](../../docs/guide/src/binary-content.md) | the multipart upload, and `test_refund_time_inline`, which sends the PDF as a base64 `document` block | recorded with `--allow-unscanned application/pdf`, both refer to one file in `takes/_blobs/` |
| [Normalization](../../docs/guide/src/normalization.md) | every request has a new request ID (`uuid4()`), trace ID and time; the ticket header has the time it was opened | the raw values; [`retake.toml`](retake.toml)'s `[match]` rules (built-in `uuid`, `iso-timestamp` widened to user messages, and a `trace-id` rule) make replay match |
| [Redaction](../../docs/guide/src/redaction.md) | `test_ticket_reply` sends an internal ticket token, an obviously fake `ACME-TKT-0000deadbeef0000` | `<redacted:acme-ticket:1>` in its place, from the `acme-ticket` pattern in `retake.toml` |
| [Skipped tests](../../docs/guide/src/pytest.md) | `test_answer_in_french` is marked `skip` | no take; the summary lists it as skipped |

The takes in `takes/` were recorded by a maintainer with a real API key.

Every command below runs from the repository root, with `retake`
[installed](../../docs/guide/src/installation.md), and passes
`--config examples/pytest_docs/retake.toml` so that this example's redaction pattern and
matching rules apply (Retake otherwise reads `retake.toml` from the current directory).
`--with ./python/pytest-retake` takes the plugin from the clone and builds its
`retake-cli` dependency from source; in your own project, `pip install pytest-retake`
installs both.

## Replay

No API key, no network. Use the model the takes were recorded with:

```sh
env -u ANTHROPIC_API_KEY ANTHROPIC_MODEL=claude-haiku-5-5 \
  retake replay --config examples/pytest_docs/retake.toml \
  --takes-dir examples/pytest_docs/takes \
  -- uv run --with anthropic --with pytest --with ./python/pytest-retake \
  pytest examples/pytest_docs
```

The summary counts the matches that needed rules, e.g.
`matches: 1 exact, 3 with rules (iso-timestamp 3, trace-id 3, uuid 3)`; add `--verbose`
to see each difference the rules hid.

## Record

Real, billed API calls, with your own key. `--allow-unscanned application/pdf` stores the
PDF in `takes/_blobs/` instead of keeping only its hash. Re-recording replaces
`_session.take`, which has dependents, so a run without a terminal needs `--yes`, and the
whole suite must run (no `-k`): see
[Session IDs and dependent takes](../../docs/guide/src/session-dependents.md).

```sh
ANTHROPIC_API_KEY=... ANTHROPIC_MODEL=claude-haiku-5-5 \
  retake record --config examples/pytest_docs/retake.toml \
  --allow-unscanned application/pdf --takes-dir examples/pytest_docs/takes \
  -- uv run --with anthropic --with pytest --with ./python/pytest-retake \
  pytest examples/pytest_docs
```

The recording leaves the uploaded file in your account. Delete it with
[`retake reap`](../../docs/guide/src/resources.md) (it asks first; `--dry-run` only lists):

```sh
ANTHROPIC_API_KEY=... retake reap --takes-dir examples/pytest_docs/takes
```

`takes/_resource.take`, the local worklist `reap` keeps, is ignored by git.

## Check and list

[`retake check`](../../docs/guide/src/checking-takes.md) checks the takes offline (schema,
blobs, the guard with these rules, and a re-scan with these redaction patterns);
`retake ls` lists them with their models and outcomes:

```sh
retake check --config examples/pytest_docs/retake.toml \
  --takes-dir examples/pytest_docs/takes
retake ls --takes-dir examples/pytest_docs/takes
```
