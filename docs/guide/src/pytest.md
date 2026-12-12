# pytest: one take per test

The `pytest-retake` plugin gives each pytest test its own take. When you run pytest
through Retake, the plugin tells Retake which test is running and whether it passed.
Retake then saves each test's requests and responses in a separate take file.

## Use it in your project

Install the plugin. It also installs the `retake` command, so you need no Rust toolchain.
[Installation](installation.md) lists the other ways to install Retake.

```sh
pip install pytest-retake
```

Run `retake init` once in your project. It adds the files that Retake leaves behind to
`.gitignore`, and marks blob files as binary in `.gitattributes`.

Record your tests once, with an API key. These are real API calls, and they are billed:

```sh
ANTHROPIC_API_KEY=... retake record -- pytest tests/
```

Then replay them. Replay needs no API key:

```sh
retake replay -- pytest tests/
```

Retake keeps the takes in `tests/takes` unless you pass `--takes-dir`. Commit them with
your tests.

Parallel runs with pytest-xdist, such as `pytest -n 4`, work the same way.

## Try the example

[`examples/pytest_refund`](https://github.com/simdugas/retake/tree/main/examples/pytest_refund)
is a pytest suite for a Python version of the refund agent. It uses the official
`anthropic` SDK and has four tests: a plain test, a parametrized test, a refused refund
and a streamed run.

Run these commands from the root of a clone of the repository. `uv run --with` installs
`anthropic`, `pytest` and the plugin from PyPI into a temporary environment. Any
environment with those three packages works the same way.

Record the example. These are real API calls, and they are billed:

```sh
ANTHROPIC_API_KEY=... ANTHROPIC_MODEL=claude-haiku-5-5 \
  retake record --takes-dir examples/pytest_refund/takes \
  -- uv run --with anthropic --with pytest --with pytest-retake \
  pytest examples/pytest_refund
```

```text
retake: recorded 15 exchange(s) to per-test takes in examples/pytest_refund/takes (...)
retake: 5 test take(s) recorded:
retake:   test_refund.py/test_order_not_arrived.take: recorded 3 exchange(s)
retake:   test_refund.py/test_refund_amount/case-all.take: recorded 3 exchange(s)
retake:   test_refund.py/test_refund_amount/case-quarter.take: recorded 3 exchange(s)
retake:   test_refund.py/test_refund_half.take: recorded 3 exchange(s)
retake:   test_refund.py/test_refund_half_streamed.take: recorded 3 exchange(s)
```

Your exchange counts may differ, because they depend on what the model does.

Replay the example with the same model. Replay needs no API key and no internet access:

```sh
env -u ANTHROPIC_API_KEY ANTHROPIC_MODEL=claude-haiku-5-5 \
  retake replay --takes-dir examples/pytest_refund/takes \
  -- uv run --with anthropic --with pytest --with pytest-retake \
  pytest examples/pytest_refund
```

## How takes are named

Each take is named after the test's pytest node ID, relative to the takes directory. For
example, the take for `test_refund.py::test_refund_amount[quarter]` is
`test_refund.py/test_refund_amount/case-quarter.take`.

If a node ID has characters that can't go in a file name, or is too long, Retake shortens
the name with a hash. To choose a name yourself, mark the test with
`@pytest.mark.retake("some/name")`. The take's header always holds the full test ID.

## When recording

- A test that fails keeps its previous take, and Retake discards the new recording. With
  `--keep-failed`, Retake keeps the new recording and marks it `"outcome":"failed"` in its
  footer. Replay refuses such a take unless you pass `--allow-failed`.
- A test that passes without making any request loses its previous take, because replay
  would fail on the unused exchanges. The summary lists the take as removed.
- A skipped test never loses its take. This covers `skip`, `skipif`, `importorskip` and a
  skip in the middle of the test. Retake discards whatever the test recorded and keeps its
  previous take.
- Retake refuses or drops error responses, as
  [Errors while recording](recording-errors.md) explains. To record some errors as they
  are, list them with `@pytest.mark.retake(expect_errors=[...])`. You can list HTTP
  statuses such as `429`, and the types of `error` events in a stream, such as
  `"overloaded_error"`.

## When replaying

- A test fails if it leaves recorded exchanges unused, which means it made fewer calls
  than were recorded.
- A test with no take fails.
- Retake doesn't check a skipped test's take for unused exchanges.

## Requests outside tests

Requests made outside a test go to `_session.take`. These include requests made in
session- or module-scoped fixtures and at import.

Every recording run that makes such requests replaces `_session.take`. A run that makes
none keeps the file. For example, `pytest -k` might select no test that uses a session
fixture. Delete `_session.take` by hand once no test uses it.

Some tests send an ID that came from `_session.take`, such as the ID of a file uploaded in
a fixture. A run that records a new `_session.take` must re-record those tests too. See
[Session IDs and dependent takes](session-dependents.md).

## Running pytest without Retake

If you run pytest without Retake, `RETAKE_URL` is not set. The plugin then does nothing
and warns once. To make this an error, for example in CI, set `RETAKE_REQUIRED=1`.

## How the plugin tells tests apart

The plugin adds the test ID to each request by wrapping `httpx2` and `httpx`, the HTTP
libraries that the `anthropic` SDK uses. Its
[README](https://github.com/simdugas/retake/blob/main/python/pytest-retake/README.md)
explains how this works and its limits.
