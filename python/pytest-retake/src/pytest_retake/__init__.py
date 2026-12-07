"""pytest plugin for Retake: one recorded take per test, replayed deterministically.

The plugin is enabled automatically (entry point `pytest11`). Under `retake record` or
`retake replay` it reports each test's begin and end to Retake and tags the test's HTTP
requests to the proxy with the test ID. Without Retake it does nothing.
"""

from __future__ import annotations

from . import _httpx
from ._protocol import TEST_HEADER, encode_test_id

__all__ = ["TEST_HEADER", "test_headers"]


def test_headers() -> dict[str, str]:
    """The header that attributes a request to the running test, for HTTP clients the
    plugin does not tag itself (anything not built on `httpx`). In work a test started
    (a task, a thread, an executor job), the test that started it, as for `httpx`. Empty
    outside a test or without Retake."""
    test = _httpx.request_test()
    return {} if test is None else {TEST_HEADER: encode_test_id(test)}


# Not a test, despite the name.
test_headers.__test__ = False  # type: ignore[attr-defined]
