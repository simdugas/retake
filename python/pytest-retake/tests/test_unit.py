"""Unit tests: protocol helpers, outcome mapping and the httpx tagging."""

from __future__ import annotations

import asyncio
from types import SimpleNamespace

import pytest

import pytest_retake
from pytest_retake import _httpx
from pytest_retake._protocol import RetakeError, encode_test_id, pick_version
from pytest_retake.plugin import _outcome


def test_encodes_test_ids_as_ascii():
    assert encode_test_id("t.py::test[a b]") == "t.py::test[a b]"
    assert encode_test_id("t.py::test[café 100%]") == "t.py::test[caf%C3%A9 100%25]"
    assert encode_test_id("tab\there") == "tab%09here"


def test_picks_the_highest_common_version():
    assert pick_version((1, 1), (1, 1)) == 1
    assert pick_version((1, 3), (2, 5)) == 3
    with pytest.raises(RetakeError, match="upgrade"):
        pick_version((2, 3), (1, 1))


def report(when, outcome, xfail=False):
    r = SimpleNamespace(
        when=when,
        failed=outcome == "failed",
        skipped=outcome == "skipped",
        passed=outcome == "passed",
    )
    if xfail:
        r.wasxfail = "reason"
    return r


@pytest.mark.parametrize(
    "phases, want",
    [
        ([("setup", "passed"), ("call", "passed"), ("teardown", "passed")], "passed"),
        ([("setup", "passed"), ("call", "failed"), ("teardown", "passed")], "failed"),
        ([("setup", "failed"), ("teardown", "passed")], "failed"),
        ([("setup", "passed"), ("call", "passed"), ("teardown", "failed")], "failed"),
        ([("setup", "skipped"), ("teardown", "passed")], "skipped"),
        ([("setup", "passed"), ("call", "skipped"), ("teardown", "passed")], "skipped"),
        ([("setup", "passed"), ("call", "passed", True), ("teardown", "passed")], "passed"),
        ([("setup", "passed"), ("call", "skipped", True), ("teardown", "passed")], "failed"),
    ],
)
def test_outcome(phases, want):
    assert _outcome([report(*p) for p in phases]) == want


CLIENT_MODULES = [pytest.param(m, id=m) for m in _httpx.MODULES]


@pytest.fixture(params=CLIENT_MODULES)
def httpx(request):
    """`httpx` and `httpx2` (used by anthropic 2.x) are patched alike."""
    return pytest.importorskip(request.param)


@pytest.fixture
def tagging(httpx):
    _httpx.install("http://127.0.0.1:4321")
    _httpx.set_current_test("t.py::test_x[é]")
    yield
    _httpx.set_current_test(None)
    _httpx.uninstall()


def echo(httpx):
    def respond(request):
        return httpx.Response(200, json={"tag": request.headers.get("x-retake-test")})

    return httpx.MockTransport(respond)


def test_tags_sync_and_async_requests_to_the_proxy_only(tagging, httpx):
    with httpx.Client(transport=echo(httpx)) as client:
        assert client.get("http://127.0.0.1:4321/anthropic/v1/x").json()["tag"] == (
            "t.py::test_x[%C3%A9]"
        )
        assert client.get("http://127.0.0.1:9999/x").json()["tag"] is None
        assert client.get("https://api.anthropic.com/v1/x").json()["tag"] is None

    async def run():
        async with httpx.AsyncClient(transport=echo(httpx)) as client:
            r = await client.get("http://127.0.0.1:4321/anthropic/v1/x")
            return r.json()["tag"]

    assert asyncio.run(run()) == "t.py::test_x[%C3%A9]"
    assert pytest_retake.test_headers() == {"x-retake-test": "t.py::test_x[%C3%A9]"}


def test_no_tag_outside_a_test(tagging, httpx):
    _httpx.set_current_test(None)
    with httpx.Client(transport=echo(httpx)) as client:
        assert client.get("http://127.0.0.1:4321/x").json()["tag"] is None
    assert pytest_retake.test_headers() == {}


def test_uninstall_restores_httpx(httpx):
    original = httpx.Client.send
    _httpx.install("http://127.0.0.1:1")
    assert httpx.Client.send is not original
    _httpx.uninstall()
    assert httpx.Client.send is original
