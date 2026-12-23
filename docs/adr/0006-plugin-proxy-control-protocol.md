# 0006. Plugin–proxy control protocol

- Status: Accepted
- Date: 2026-12-01
- Deciders: project owner

## Context

The proxy sees HTTP traffic but not the test runner. Three things only the test-runner
plugin knows:

- when a test begins and ends (needed to finalize `.partial` files, ADR 0003)
- whether it passed (needed for discard-on-failure and `--keep-failed`, ADR 0003)
- per-test settings such as an explicit cassette name (ADR 0002)

Plugins exist for several languages (pytest, Vitest/Jest, `cargo test`, Go) and will be
released independently of the proxy, so the protocol must be small, versioned and
authenticated.

## Decision

### Transport and discovery

1. **HTTP on the same port as provider traffic, under `/_retake/v1/`.** Provider routes
   live under prefixes Retake owns (`/anthropic/...`, `/openai/...`), so the root namespace
   is Retake's and cannot collide. A provider whose SDKs put a path in their base URL
   keeps it after the prefix: OpenAI's is `/openai/v1` (decision log row OA3). The
   version in the path lets the proxy serve several protocol versions side by side.
2. **`retake` passes the proxy's base URL and a per-run token to the child process** through
   environment variables (`RETAKE_URL`, `RETAKE_TOKEN`).
3. **Authentication:** control calls send `Authorization: Bearer <RETAKE_TOKEN>`. Provider
   routes are **not** authenticated, so SDKs need no extra headers. The token is on the
   redaction list as defence in depth.
   - The token is 128 bits from the operating system's CSPRNG, in hex, fresh for every
     run, and is compared in constant time.
   - A call under `/_retake/` is authorized before any of its body is read, and control
     bodies are capped at 1 MiB (`413` beyond), so a local process without the token
     cannot make the proxy buffer a large body. Provider-bound bodies are not limited:
     an upload is as large as the provider allows.

### Handshake and versioning

4. **`GET /_retake/hello`** returns the protocol version range the proxy supports and its
   Retake version, plus the proxy's mode (`record` or `replay`) and the in-flight timeout
   (item 11), which the plugin needs for its own timeout (item 13):
   `{retake, protocol: {min, max}, mode, inflight_timeout_ms}`. The plugin picks the
   **highest version both sides support**.
5. **No common version is a hard failure** of the run, not a warning.
6. **Support window:** the proxy supports the current protocol version and the previous one.

### Messages

7. **`POST /_retake/v1/test/begin`** with `{id, cassette_name?, options?}`:
   - `id`: the runner's full test ID
   - `cassette_name`: explicit name override (ADR 0002)
   - `options`: per-test settings such as `keep_failed` and `expect_errors` (statuses, and
     error type names such as `"overloaded_error"`, of `error` events inside a stream or
     of non-streamed error bodies, to record as-is instead of refusing or dropping them,
     ADR 0003; a status keeps a non-streamed error of that status even when its body's
     error type is stricter, e.g. `[400]` keeps a `400` with `billing_error`)
   The response to `begin` carries `recorded_at` from the test's take header (in replay
   mode), so plugins never read take files themselves.
8. **Time freezing (opt-in).** Each plugin provides a helper that freezes the clock at
   `recorded_at` during replay, using the language's standard tools (e.g. `time-machine` or
   `freezegun` in Python, fake timers in Jest/Vitest). In record mode the helper does
   nothing. Time-dependent content that freezing cannot reach is handled by normalization
   rules (ADR 0008).
   *Not yet implemented:* the helper. pytest-retake exposes `recorded_at` through its
   `retake_take` fixture; nothing freezes the clock yet.
9. **`POST /_retake/v1/test/end`** with `{id, outcome}`, where `outcome` is `passed`,
   `failed` or `skipped`. The call is **synchronous**: the plugin waits for the acknowledgement.
   - `skipped`: while recording, anything the test recorded is discarded and its previous
     take is kept untouched (never deleted); on replay, its take is not checked for unused
     exchanges. A skip must not destroy a take, e.g. a `skipif` on a dependency missing on
     one machine.
   - Runners' other outcomes map onto these three: an expected failure (`xfail`) is
     `failed`.
10. **Every LLM request still carries the test ID** in the request header `X-Retake-Test`,
   percent-encoded UTF-8 (header values must be ASCII; `%` and non-printable or non-ASCII
   bytes are escaped). The proxy never forwards it upstream. With parallel workers, this
   is the only way to attribute concurrent requests to tests.

### End-of-test behaviour

11. On `end`, the proxy **waits until the test has no requests in flight**, up to the
    **in-flight timeout** (default **120 s**, at most a day, configurable globally, not
    per test).
    After the wrapped command exits, the proxy stops: it waits for requests still in
    flight and for stream recorders still writing (a stream's end is written when its
    response body is dropped, which can happen after the connection closed) within a fixed
    **shutdown grace of 10 s**, not the in-flight timeout, since the command that would
    finish them is gone. Whatever is still running then is dropped as in item 12. A test
    whose `end` was still waiting when the proxy stopped has no result: the run summary
    lists it as unfinished and the run fails, as for a test that never ended.
12. **If the timeout expires,** completed exchanges are finalized and the unfinished
    exchange is **dropped**: it is not replayed, though lines already appended to the take
    stay in the file and readers ignore them (no rewrite at finalization). Such an
    exchange belongs to work that outlived its test, and on replay it shows up as a late
    request (item 14). The test itself does not fail; the drop is reported in the `end`
    reply and the run summary.
13. **Plugin-side timeout:** the plugin waits for the acknowledgement of `end` for the
    in-flight timeout plus a margin. If it expires, **the test fails**.
14. **Late requests** (a request for a test that has already ended) are **rejected in both
    record and replay mode** with a provider-style `400` error of type
    `retake_test_finished`, shaped like that provider's own errors (decision log
    row OA8).
    - `400` is used because SDKs automatically retry `408`, `409`, `429` and `5xx`.
    - Each rejection is listed in the run summary with its test ID and request path.
    - `--fail-on-late-requests` (or a `retake.toml` setting) makes them fail the run.
      *Not yet implemented:* the `retake.toml` setting; the flag and
      `RETAKE_FAIL_ON_LATE_REQUESTS` exist.
    - Which work counts as a test's is the plugin's to decide. pytest-retake keeps the
      test ID in a `contextvars` context variable: asyncio tasks and code run in a copied
      context (`asyncio.to_thread`) act for the test that started them; a thread started
      during a test acts for that test (the plugin wraps `Thread.start`); a
      `ThreadPoolExecutor` job (`submit`, `map`, `run_in_executor`) acts for the test that
      submitted it (the plugin wraps `submit`). So work that outlives its test is
      rejected as late rather than recorded into another test's take. Work started
      outside any test (at import, by a fixture wider than a function) acts for the test
      running when it sends. Documented limits: work handed over by other means (a queue
      read by a long-lived thread, `multiprocessing.pool.ThreadPool`, another library's
      pool that does not copy the context) acts for the running test too, and a worker
      thread one test starts lazily and later tests feed acts for the first test, so the
      later tests' requests through it are late.

### Requests outside tests

15. **Requests without a test ID while a plugin is active** (session-scoped fixtures,
    module-level clients) are recorded in **`_session.take`**. A recording run that makes
    such requests replaces it, **without** a confirmation prompt, because with a plugin
    active it only holds session-scoped calls (see ADR 0002).
    - A recording run that makes **none keeps the previous `_session.take`**, and its
      summary says so. Such a run usually records a subset of the tests (`pytest -k`)
      that does not use the session fixtures. Deleting the take would break the replay
      of the tests that do; keeping a take that is no longer used only costs a warning
      on replay (unused exchanges in a shared take, decision I11). To drop it, delete the
      file.

### Plugin without Retake

16. **The plugin is a no-op when `RETAKE_URL` is absent**, with a warning printed **once
    per session**. `RETAKE_REQUIRED=1` (or a `retake.toml` setting) turns this into a hard
    failure, so CI cannot accidentally run live, paid tests.
    *Not yet implemented:* the `retake.toml` setting; `RETAKE_REQUIRED` exists.

## Alternatives considered

- **Separate control port.** No security gain (anything local can reach either port; the
  token is what provides security), plus a second listener and a second variable.
- **No control channel:**
  - *Plugin renames files itself:* every plugin would have to repeat the proxy's naming
    rules exactly.
  - *JUnit XML read after the run:* runner-specific name formats, and JUnit output must be
    enabled.
  - *Outcome file written by the plugin:* still a channel, only asynchronous and through a
    file.
- **Fire-and-forget `end`.** Faster, but ordering is unclear, and a lost message leaves the
  test's cassette state unknown.
- **Rejecting late requests only in record mode.** Record and replay would behave
  differently, so a test could pass in one and fail in the other.
- **Recording dropped exchanges in the cassette header.** Considered for visibility in
  review, but rejected as redundant: the drop surfaces on replay as a late request.
- **A recorded sequence of clock readings (rig-cassette's approach).** Precise, but user
  code must call a Retake clock API, and the order of readings varies with threads and
  background tasks, which undermines determinism.
- **Matcher ignore rules only.** No plugin work, but the replayed agent still sees today's
  date, so its behaviour can differ from the recording.
- **Per-test in-flight timeout.** More flexible, but adds a setting nobody is likely to tune
  per test.
- **Authenticating provider routes.** Every SDK would need an extra header, breaking use
  without a plugin. In replay mode those routes serve only recorded data; in record mode
  the SDK uses its own API key.

## Consequences

- Positive: precise finalization and pass/fail handling; plugins stay small (two calls and
  one header); independent plugin and proxy releases work within the support window;
  leaked background tasks become visible.
- Negative: a protocol to maintain and version across several plugin languages; a hung
  proxy fails tests after the timeout; record runs are slower by one round trip per test.
- Follow-ups: JSON schemas for each message; a conformance suite that every plugin must
  pass. Settled since: outcomes beyond `passed` and `failed` (`skipped`, and an expected
  failure mapped to `failed`, item 9), the test-ID header's name (`X-Retake-Test`, item
  10), and the environment variable names (`RETAKE_URL`, `RETAKE_TOKEN`, item 2).
