"""Adds the test-ID header to requests that `httpx` sends to the Retake proxy.

The official `anthropic` SDK (and `openai`, and most other modern Python SDKs) send
every request through `httpx.Client.send` / `httpx.AsyncClient.send`. Wrapping those two
methods tags every request whatever transport, retries or client instance the SDK uses,
including clients created before the test began (module-level or session-scoped).

What the header says is the test currently running in this process, which pytest runs one
at a time (pytest-xdist workers are separate processes). Consequences:

- Requests from threads and asyncio tasks started by the test are tagged too, as long as
  they are sent before the test ends.
- Work that outlives its test (a leaked thread or task) is sent after the test ended
  without a test ID and lands in `_session.take` rather than being rejected as late.
- Only requests to the proxy (`RETAKE_URL`'s host and port) are tagged, so the test ID
  never reaches another service.
- Clients that do not use `httpx` (`requests`, `aiohttp`, `urllib`) are not tagged; their
  requests go to `_session.take`.
"""

from __future__ import annotations

import functools
import urllib.parse
from typing import Any, Callable

from ._protocol import TEST_HEADER, encode_test_id

_current: str | None = None
_target: tuple[str, str, int] | None = None
_originals: dict[str, Callable[..., Any]] = {}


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


def install(retake_url: str) -> bool:
    """Patches `httpx` to tag requests to `retake_url`. Returns False if `httpx` is not
    installed (nothing to patch)."""
    global _target
    try:
        import httpx
    except ImportError:
        return False
    parsed = urllib.parse.urlsplit(retake_url)
    _target = _origin(parsed.scheme, parsed.hostname or "", parsed.port)
    if _originals:
        return True

    sync_send = httpx.Client.send
    async_send = httpx.AsyncClient.send

    @functools.wraps(sync_send)
    def send(self: Any, request: Any, *args: Any, **kwargs: Any) -> Any:
        _tag(request)
        return sync_send(self, request, *args, **kwargs)

    @functools.wraps(async_send)
    async def asend(self: Any, request: Any, *args: Any, **kwargs: Any) -> Any:
        _tag(request)
        return await async_send(self, request, *args, **kwargs)

    _originals["sync"], _originals["async"] = sync_send, async_send
    httpx.Client.send = send  # type: ignore[method-assign]
    httpx.AsyncClient.send = asend  # type: ignore[method-assign]
    return True


def uninstall() -> None:
    """Restores `httpx`."""
    global _target
    _target = None
    if not _originals:
        return
    import httpx

    httpx.Client.send = _originals.pop("sync")  # type: ignore[method-assign]
    httpx.AsyncClient.send = _originals.pop("async")  # type: ignore[method-assign]
