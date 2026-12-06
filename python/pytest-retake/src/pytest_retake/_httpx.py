"""Adds the test-ID header to requests that `httpx` (or `httpx2`) sends to the proxy.

The official `anthropic` SDK sends every request through `Client.send` /
`AsyncClient.send` of `httpx2` (anthropic 2.x) or `httpx` (earlier releases, and
`openai` and most other modern Python SDKs). Wrapping those methods tags every request
whatever transport, retries or client instance the SDK uses, including clients created
before the test began (module-level or session-scoped).

What the header says is the test currently running in this process, which pytest runs one
at a time (pytest-xdist workers are separate processes). Consequences:

- Requests from threads and asyncio tasks started by the test are tagged too, as long as
  they are sent before the test ends.
- Work that outlives its test (a leaked thread or task) is sent after the test ended
  without a test ID and lands in `_session.take` rather than being rejected as late.
- Only requests to the proxy (`RETAKE_URL`'s host and port) are tagged, so the test ID
  never reaches another service.
- Clients that use neither (`requests`, `aiohttp`, `urllib`) are not tagged; their
  requests go to `_session.take`.
"""

from __future__ import annotations

import functools
import importlib
import urllib.parse
from collections.abc import Callable
from typing import Any

from ._protocol import TEST_HEADER, encode_test_id

_current: str | None = None
_target: tuple[str, str, int] | None = None
_originals: dict[tuple[str, str], Callable[..., Any]] = {}


def set_current_test(test_id: str | None) -> None:
    """Sets the test whose ID tagged requests carry (`None`: no test)."""
    global _current
    _current = test_id


def current_test() -> str | None:
    return _current


def _origin(scheme: str, host: str, port: int | None) -> tuple[str, str, int]:
    default = 443 if scheme == "https" else 80
    return (scheme, host.lower(), port or default)


def _tag(request: Any) -> None:
    test = _current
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
