# pytest-retake

pytest plugin for [Retake](https://github.com/simdugas/retake). Under `retake record` or
`retake replay` it gives every test case its own take file, keeps the previous take when
a test fails, and fails a replayed test that makes fewer calls than were recorded.

```sh
pip install pytest-retake          # also installs the `retake` binary (the retake-cli wheel)
retake record -- pytest tests/     # real API, writes tests/takes/<test path>.take
retake replay -- pytest tests/     # no network, no API key
```

Retake points `ANTHROPIC_BASE_URL` and `OPENAI_BASE_URL` at its proxy, so the official
`anthropic` and `openai` SDKs need no changes.

Without Retake (`RETAKE_URL` unset) the plugin does nothing and warns once. Set
`RETAKE_REQUIRED=1` (e.g. in CI) to make that an error, so a misconfigured job cannot run
live, paid tests.

## What it does

- At start-up it calls Retake's `hello` and picks the highest control protocol version
  both sides speak (no common version is an error).
- Before each test's setup it sends `test/begin` with the pytest node ID
  (`tests/test_refund.py::test_partial[half]`). After teardown it sends `test/end` with
  the outcome and waits for the acknowledgement: up to Retake's in-flight timeout plus
  10 s. The outcome is `failed` for any failing phase or an expected failure (`xfail`),
  `skipped` for a skip (`skip`, `skipif`, `importorskip`, or `pytest.skip()` in setup or
  in the test), and `passed` otherwise, including an unexpected pass (`xpass`).
- A skipped test never loses its take: while recording, whatever it recorded is
  discarded and its previous take kept; on replay, its take is not checked for unused
  exchanges.
- If Retake reports a problem at the end (unused recorded exchanges, requests without a
  recorded response, a refused recording), the test is marked failed with the reason.
- Requests to Retake's proxy made during a test carry the `x-retake-test` header (see
  below). Requests outside tests (session fixtures, module-level calls) carry none and
  are recorded in `_session.take`, as are requests made while fixtures wider than a
  function are set up or torn down.

Take names follow the test ID: `tests/test_refund.py::test_partial[half]` becomes
`tests/takes/tests/test_refund.py/test_partial/case-half.take`. Unsafe or long IDs get a
short hash.

## Per-test settings

```python
@pytest.mark.retake("refund/partial-half")  # explicit take name (no .take)
@pytest.mark.retake(keep_failed=True)  # keep this test's take if it fails
@pytest.mark.retake(expect_errors=[429])  # record real 429s and their retries
@pytest.mark.retake(expect_errors=[529, "overloaded_error"])  # overloads, also in a stream
def test_partial(): ...
```

The `retake_take` fixture returns what Retake said at `test/begin`: the take path and, in
replay, `recorded_at` (useful for freezing time; see below).

## How the test-ID header is attached

The plugin wraps `Client.send` and `AsyncClient.send` of `httpx2` and `httpx`, whichever
are installed. The official `anthropic` SDK sends every request through one of them
(`httpx2` since anthropic 2.x, `httpx` before; `openai` uses `httpx`), so this works for
clients created at any time (module level, session fixtures, inside the test), for sync
and async clients, retries and streaming. Only requests to the proxy's host and port are
tagged.

The header names the test that started the work sending the request: the test running in
the process (pytest runs one test at a time per process; `pytest-xdist` workers are
processes, each with its own current test), or, for work the test started, that test even
after it ended. Retake rejects requests for an ended test as late (`400`,
`retake_test_finished`) and lists them at the end of the run, so work that outlives its
test never lands in another test's take.

- asyncio tasks keep the test that created them (they copy the `contextvars` context the
  ID is kept in), as does code run with `asyncio.to_thread` or in a copied context.
- A `threading.Thread` started during a test acts for that test. The plugin wraps
  `Thread.start` for this, since threads do not copy the context.
- A `concurrent.futures.ThreadPoolExecutor` job (`submit`, `map`,
  `loop.run_in_executor`) acts for the test that submitted it, whichever test started the
  pool's worker threads. The plugin wraps `ThreadPoolExecutor.submit` for this.
- Work started outside any test (at import time, or by a fixture wider than a function)
  acts for whichever test is running when it sends, so a server a session fixture starts
  in a thread serves each test as its own. So does work handed to a thread by other means
  (a queue read by a worker thread, `multiprocessing.pool.ThreadPool`, another library's
  thread pool that does not copy the context).
- A thread that a test starts and later tests keep feeding work (a worker thread started
  lazily on first use) acts for the test that started it, so the later tests' requests
  through it are rejected as late. Start such a thread outside tests, for example in a
  session fixture.
- Fixtures wider than a function (session, module, class scope) are set up and torn
  down outside any test: their own requests are untagged and go to `_session.take`, even
  though pytest runs them during the setup or teardown of some test.
- HTTP clients built on neither (`requests`, `aiohttp`, `urllib`) are not tagged.
  Add the header yourself with `pytest_retake.test_headers()`, which follows the same
  rules.
- Running several tests concurrently in one process (e.g. `pytest-asyncio-cooperative`,
  `pytest-parallel` threads) would mix their attributions; not supported.
- Rerunning a test in the same run (`pytest-rerunfailures`) is refused by Retake for now.

## Not done yet

- Time freezing (ADR 0006 item 8): a helper would freeze the clock at the
  `recorded_at` from `test/begin` during replay, e.g. with `time-machine`, and do nothing
  while recording. The value is already available from the `retake_take` fixture.

## Development

`pytest-retake` depends on `retake-cli`, the wheel that bundles the `retake` binary, at
the same version. In this repository, uv takes `retake-cli` from `../retake-cli` instead
of PyPI (`[tool.uv.sources]` in `pyproject.toml`), so `uv sync` and
`uv run --with ./python/pytest-retake ...` build the binary from the working tree with
maturin; a release build takes a minute or two the first time, then uv reuses the wheel
until the commit, `Cargo.toml` or `Cargo.lock` changes. `MATURIN_PEP517_ARGS="--profile
dev"` makes it a debug build, as CI does. The plugin's own end-to-end tests do not use
that binary: they run `$RETAKE_BIN`, else `target/debug/retake` (`cargo build`).

Published packages carry no uv sources: `pip install pytest-retake` gets `retake-cli`
from PyPI.

These commands test the plugin against your own build of Retake, not an installed
`retake`:

```sh
cargo build                         # the plugin's end-to-end tests run target/debug/retake
cd python/pytest-retake
uv sync
uv run pytest
uv run ruff check . && uv run ruff format --check .
```

Licensed under MIT OR Apache-2.0, like Retake.
