"""The pytest plugin: tells Retake when each test begins and ends (ADR 0006)."""

from __future__ import annotations

import os
from typing import Any

import pytest

from . import _httpx
from ._protocol import END_MARGIN_S, Client, Hello, RetakeError

_TRUE = {"1", "true", "yes", "on"}

_BEGUN = pytest.StashKey[dict]()
_REPORTS = pytest.StashKey[list]()


class RetakeWarning(UserWarning):
    """pytest-retake is installed but not running under Retake."""


NOT_UNDER_RETAKE = (
    "RETAKE_URL is not set, so pytest-retake does nothing and LLM calls go to the real "
    "API. Run pytest under `retake record -- pytest ...` or `retake replay -- pytest ...`; "
    "set RETAKE_REQUIRED=1 to make this an error."
)


def _truthy(value: str | None) -> bool:
    return (value or "").strip().lower() in _TRUE


def pytest_configure(config: pytest.Config) -> None:
    config.addinivalue_line(
        "markers",
        "retake(name=None, *, keep_failed=False, expect_errors=()): Retake settings for "
        "this test: an explicit take name (a /-separated path without .take, relative to "
        "the takes directory), keeping its take if it fails, HTTP statuses and error "
        "types of error events in a stream to record as-is.",
    )
    url = os.environ.get("RETAKE_URL", "").strip()
    if not url:
        if _truthy(os.environ.get("RETAKE_REQUIRED")):
            raise pytest.UsageError(
                "pytest-retake: RETAKE_REQUIRED is set but RETAKE_URL is not; run pytest "
                "under `retake record` or `retake replay`"
            )
        # Once per session: pytest-xdist workers stay quiet, the controller warns.
        if not hasattr(config, "workerinput"):
            config.issue_config_time_warning(RetakeWarning(NOT_UNDER_RETAKE), stacklevel=2)
        return
    client = Client(url, os.environ.get("RETAKE_TOKEN", ""))
    try:
        hello = client.hello()
    except RetakeError as e:
        raise pytest.UsageError(f"pytest-retake: {e}") from None
    _httpx.install(url)
    config.pluginmanager.register(RetakePlugin(client, hello), "retake-session")


def pytest_unconfigure(config: pytest.Config) -> None:
    _httpx.uninstall()
    _httpx.set_current_test(None)


def _marker_settings(item: pytest.Item) -> tuple[str | None, dict[str, Any]]:
    marker = item.get_closest_marker("retake")
    if marker is None:
        return None, {}
    name = marker.kwargs.get("name", marker.args[0] if marker.args else None)
    options: dict[str, Any] = {}
    if marker.kwargs.get("keep_failed"):
        options["keep_failed"] = True
    expect = marker.kwargs.get("expect_errors")
    if expect:
        # Statuses (429, or "429") and error types of `error` events in a stream
        # ("overloaded_error"), ADR 0006 item 7.
        options["expect_errors"] = [
            e if isinstance(e, str) and not e.strip().isdigit() else int(e) for e in expect
        ]
    return name, options


def _outcome(reports: list) -> str:
    """The outcome for `test/end` (ADR 0006 item 9).

    - `failed` if any phase failed, or the test failed as expected (xfail): a recording of
      a failing run is not kept (ADR 0003 item 3).
    - `skipped` for skip, skipif, importorskip and skips raised in setup or in the test
      body: Retake keeps the previous take and does not check it for unused exchanges.
    - `passed` otherwise, including an unexpected pass (xpass) that pytest reports as
      passed.
    """
    if any(r.failed or (r.skipped and hasattr(r, "wasxfail")) for r in reports):
        return "failed"
    if any(r.skipped for r in reports):
        return "skipped"
    return "passed"


class RetakePlugin:
    """Registered once Retake answered `hello`."""

    def __init__(self, client: Client, hello: Hello) -> None:
        self.client = client
        self.hello = hello
        # Test IDs to restore after the teardown of a wider-scoped fixture, by fixture.
        self._untagged: dict[int, list[str | None]] = {}

    @pytest.hookimpl(hookwrapper=True)
    def pytest_fixture_setup(self, fixturedef: Any, request: Any) -> Any:
        """Fixtures wider than a function (session, module, class) are set up during the
        setup of whichever test needs them first, and torn down during another test's
        teardown. Their requests belong to no test: they go untagged, to `_session.take`
        (ADR 0006 item 15)."""
        if fixturedef.scope == "function":
            yield
            return
        saved = _httpx.current_test()
        _httpx.set_current_test(None)
        try:
            yield
        finally:
            _httpx.set_current_test(saved)
        # Finalizers run last-added first, so this runs before the fixture's own teardown;
        # pytest_fixture_post_finalizer runs after it.
        key = id(fixturedef)

        def untag() -> None:
            self._untagged.setdefault(key, []).append(_httpx.current_test())
            _httpx.set_current_test(None)

        fixturedef.addfinalizer(untag)

    def pytest_fixture_post_finalizer(self, fixturedef: Any, request: Any) -> None:
        saved = self._untagged.get(id(fixturedef))
        if saved:
            _httpx.set_current_test(saved.pop())

    def pytest_report_header(self) -> str:
        h = self.hello
        return f"retake: {h.mode} (Retake {h.retake}, control protocol v{h.version})"

    @pytest.hookimpl(tryfirst=True)
    def pytest_runtest_setup(self, item: pytest.Item) -> None:
        name, options = _marker_settings(item)
        try:
            reply = self.client.begin(item.nodeid, name, options)
        except RetakeError as e:
            pytest.fail(f"retake: {e}", pytrace=False)
        item.stash[_BEGUN] = reply
        _httpx.set_current_test(item.nodeid)

    @pytest.hookimpl(hookwrapper=True)
    def pytest_runtest_makereport(self, item: pytest.Item, call: pytest.CallInfo) -> Any:
        result = yield
        report = result.get_result()
        item.stash.setdefault(_REPORTS, []).append(report)
        if report.when != "teardown" or _BEGUN not in item.stash:
            return
        del item.stash[_BEGUN]
        _httpx.set_current_test(None)
        timeout = self.hello.inflight_timeout_s + END_MARGIN_S
        try:
            end = self.client.end(item.nodeid, _outcome(item.stash[_REPORTS]), timeout)
            failures = end.failures
        except RetakeError as e:
            # ADR 0006 item 13: no acknowledgement in time fails the test.
            failures = [str(e)]
        if not failures:
            return
        text = "\n".join(f"retake: {f}" for f in failures)
        if report.failed:
            report.sections.append(("retake", text))
        else:
            report.outcome = "failed"
            report.longrepr = text


@pytest.fixture
def retake_take(request: pytest.FixtureRequest) -> dict | None:
    """The running test's take as Retake reported it at `test/begin`: `take` (path
    relative to the takes directory) and, in replay, `recorded_at` (ISO 8601, UTC), the
    value a time-freezing helper would use. `None` when not running under Retake."""
    return request.node.stash.get(_BEGUN, None)
