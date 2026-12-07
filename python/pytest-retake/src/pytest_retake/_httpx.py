"""Adds the test-ID header to requests that `httpx` (or `httpx2`) sends to the proxy.

The official `anthropic` SDK sends every request through `Client.send` /
`AsyncClient.send` of `httpx2` (anthropic 2.x) or `httpx` (earlier releases, and
`openai` and most other modern Python SDKs). Wrapping those methods tags every request
whatever transport, retries or client instance the SDK uses, including clients created
before the test began (module-level or session-scoped).

The header names the test that started the work sending the request, not the test running
when it is sent. Work that outlives its test (a leaked asyncio task, thread or executor job)
still carries the ended test's ID, so Retake rejects its requests as late (ADR 0006 item
14) instead of recording them into the next test's take or into `_session.take`:

- The ID is kept in a `contextvars.ContextVar` that the plugin sets in pytest's context.
  asyncio tasks copy the context they are created in, so they keep the ID of the test that
  created them; so does code run in a copied context (`asyncio.to_thread`,
  `contextvars.copy_context().run`).
- `threading.Thread` does not copy the context (before Python 3.14), so `Thread.start` is
  wrapped: a thread started during a test acts for that test.
- `concurrent.futures.ThreadPoolExecutor.submit` (and so `Executor.map` and
  `loop.run_in_executor`) is wrapped to run each job for the test that submitted it, so a
  pool's worker threads, which outlive the test that started them, act for whichever test
  submitted the job.
- Work started outside any test (at import, or by a fixture wider than a function:
  session, module, class) acts for whichever test is running when it sends, as does work
  handed to a thread by other means (a `queue.Queue` read by a worker thread,
  `multiprocessing.pool.ThreadPool`, another library's thread pool that does not copy the
  context). A server a session fixture starts in a thread therefore serves each test as
  its own.
- Conversely, a thread a test starts and later tests keep using (a lazily started worker
  thread fed through a queue) acts for the test that started it, so the later tests'
  requests from it are rejected as late; start such a thread outside tests, for example in
  a session fixture.
- Requests that a fixture wider than a function sends itself, during its setup or
  teardown, and requests sent while no test is running, other than from work a test
  started, are not tagged and go to `_session.take`.
- Only requests to the proxy (`RETAKE_URL`'s host and port) are tagged, so the test ID
  never reaches another service.
- Clients that use neither (`requests`, `aiohttp`, `urllib`) are not tagged; their
  requests go to `_session.take`.
"""

from __future__ import annotations

import concurrent.futures
import contextvars
import functools
import importlib
import threading
import urllib.parse
from collections.abc import Callable
from typing import Any

from ._protocol import TEST_HEADER, encode_test_id


class _Follow:
    """The process's current test, whichever it is when the request is sent."""

    def __repr__(self) -> str:
        return "FOLLOW"


FOLLOW = _Follow()

#: The test whose work runs in this context, or `FOLLOW`. Unset in a context that never saw
#: the plugin, such as a new thread's: then the thread's `_THREAD_TEST`, else `FOLLOW`.
_test: contextvars.ContextVar[str | _Follow] = contextvars.ContextVar("retake_test")
#: The test running in this process, which pytest runs one at a time (pytest-xdist workers
#: are separate processes).
_current: str | None = None
#: Attribute of a `threading.Thread` started during a test: that test's ID.
_THREAD_TEST = "_retake_test"
_target: tuple[str, str, int] | None = None
_originals: dict[tuple[str, str], Callable[..., Any]] = {}
_thread_start: Callable[..., Any] | None = None
_pool_submit: Callable[..., Any] | None = None


def set_current_test(test_id: str | None) -> None:
    """Sets the test running in this process (`None`: no test). Called from pytest's hooks,
    so the context the test runs in, and every task created in it, carries the test; with
    `None`, work started from here follows whichever test runs when it sends."""
    global _current
    _current = test_id
    _test.set(FOLLOW if test_id is None else test_id)


def current_test() -> str | None:
    return _current


def _owner() -> str | _Follow:
    """The test the code running here works for, without resolving `FOLLOW`."""
    try:
        return _test.get()
    except LookupError:
        return getattr(threading.current_thread(), _THREAD_TEST, FOLLOW)


def request_test() -> str | None:
    """The test ID that a request sent from here carries (`None`: untagged)."""
    owner = _owner()
    return owner if isinstance(owner, str) else _current


def _origin(scheme: str, host: str, port: int | None) -> tuple[str, str, int]:
    default = 443 if scheme == "https" else 80
    return (scheme, host.lower(), port or default)


def _tag(request: Any) -> None:
    test = request_test()
    if test is None or _target is None:
        return
    url = request.url
    if _origin(url.scheme, url.host, url.port) != _target:
        return
    if TEST_HEADER not in request.headers:
        request.headers[TEST_HEADER] = encode_test_id(test)


#: HTTP client modules whose `Client.send` / `AsyncClient.send` are wrapped. `anthropic`
#: 2.x sends through `httpx2`, earlier releases and most other SDKs through `httpx`.
MODULES = ("httpx", "httpx2")


def install(retake_url: str) -> list[str]:
    """Patches every installed module of [`MODULES`] to tag requests to `retake_url`.
    Returns the names of the patched modules."""
    global _target
    parsed = urllib.parse.urlsplit(retake_url)
    _target = _origin(parsed.scheme, parsed.hostname or "", parsed.port)
    patched = []
    for name in MODULES:
        try:
            module = importlib.import_module(name)
        except ImportError:
            continue
        patched.append(name)
        if (name, "sync") not in _originals:
            _patch(name, module)
    _patch_threads()
    return patched


def _patch(name: str, module: Any) -> None:
    sync_send = module.Client.send
    async_send = module.AsyncClient.send

    @functools.wraps(sync_send)
    def send(self: Any, request: Any, *args: Any, **kwargs: Any) -> Any:
        _tag(request)
        return sync_send(self, request, *args, **kwargs)

    @functools.wraps(async_send)
    async def asend(self: Any, request: Any, *args: Any, **kwargs: Any) -> Any:
        _tag(request)
        return await async_send(self, request, *args, **kwargs)

    _originals[(name, "sync")], _originals[(name, "async")] = sync_send, async_send
    module.Client.send = send
    module.AsyncClient.send = asend


def _patch_threads() -> None:
    """Makes threads and `ThreadPoolExecutor` jobs act for the test that started them."""
    global _thread_start, _pool_submit
    if _thread_start is not None:
        return
    start = threading.Thread.start
    submit = concurrent.futures.ThreadPoolExecutor.submit

    @functools.wraps(start)
    def thread_start(self: threading.Thread, *args: Any, **kwargs: Any) -> Any:
        owner = _owner()
        if isinstance(owner, str):
            setattr(self, _THREAD_TEST, owner)
        return start(self, *args, **kwargs)

    @functools.wraps(submit)
    def pool_submit(self: Any, fn: Callable[..., Any], /, *args: Any, **kwargs: Any) -> Any:
        owner = _owner()

        def job() -> Any:
            _test.set(owner)
            return fn(*args, **kwargs)

        return submit(self, contextvars.copy_context().run, job)

    _thread_start, _pool_submit = start, submit
    threading.Thread.start = thread_start  # type: ignore[method-assign]
    concurrent.futures.ThreadPoolExecutor.submit = pool_submit  # type: ignore[method-assign]


def uninstall() -> None:
    """Restores the patched modules."""
    global _target
    _target = None
    for name, kind in list(_originals):
        if kind != "sync":
            continue
        module = importlib.import_module(name)
        module.Client.send = _originals.pop((name, "sync"))
        module.AsyncClient.send = _originals.pop((name, "async"))
    global _thread_start, _pool_submit
    if _thread_start is not None:
        threading.Thread.start = _thread_start  # type: ignore[method-assign]
        concurrent.futures.ThreadPoolExecutor.submit = _pool_submit  # type: ignore[method-assign]
        _thread_start = _pool_submit = None
