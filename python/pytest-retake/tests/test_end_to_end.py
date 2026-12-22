"""End to end: pytest runs a suite using the official `anthropic` SDK under the real
`retake` binary, records against a local mock upstream, then replays with the mock
stopped.

The binary is `$RETAKE_BIN`, else `target/debug/retake` in the repository (`cargo build`).
"""

from __future__ import annotations

import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest
from mock_upstream import MockUpstream

REPO = Path(__file__).resolve().parents[3]

SUITE = """
import asyncio
import os
import threading

import anthropic
import pytest

MODEL = "claude-test"


def ask(client, text, **kw):
    reply = client.messages.create(
        model=MODEL, max_tokens=16, messages=[{"role": "user", "content": text}], **kw
    )
    return reply.content[0].text


# Module-level client, created before any test begins: still tagged per test.
CLIENT = anthropic.Anthropic()


@pytest.fixture(scope="session")
def greeting():
    client = anthropic.Anthropic()
    yield ask(client, "session hello")
    ask(client, "session bye")


def test_plain(greeting):
    assert greeting == "re: session hello"
    assert ask(CLIENT, "plain") == "re: plain"
    if os.environ.get("EXTRA") == "1":
        ask(CLIENT, "extra call")


@pytest.mark.parametrize("amount", ["full", "half"])
def test_refund(amount):
    assert ask(CLIENT, f"refund {amount}") == f"re: refund {amount}"


def test_streamed():
    with CLIENT.messages.stream(
        model=MODEL, max_tokens=16, messages=[{"role": "user", "content": "stream please"}]
    ) as stream:
        text = "".join(stream.text_stream)
    assert text == "re:streamplease"


def test_async_and_thread():
    async def go():
        client = anthropic.AsyncAnthropic()
        r = await client.messages.create(
            model=MODEL, max_tokens=16, messages=[{"role": "user", "content": "async"}]
        )
        return r.content[0].text

    assert asyncio.run(go()) == "re: async"
    out = []
    t = threading.Thread(target=lambda: out.append(ask(CLIENT, "thread")))
    t.start()
    t.join()
    assert out == ["re: thread"]


@pytest.mark.retake("named/explicit")
def test_named():
    assert ask(CLIENT, "named") == "re: named"


def test_flaky():
    word = os.environ.get("FLAKY", "good")
    assert ask(CLIENT, f"flaky {word}") == f"re: flaky {word}"
    assert word == "good"
"""


def retake_bin() -> str:
    path = os.environ.get("RETAKE_BIN") or str(REPO / "target" / "debug" / "retake")
    if not Path(path).is_file():
        pytest.fail(f"no retake binary at {path}: run `cargo build` or set RETAKE_BIN")
    return path


@pytest.fixture
def project(tmp_path: Path) -> Path:
    proj = tmp_path / "proj"
    (proj / "tests").mkdir(parents=True)
    (proj / "pytest.ini").write_text("[pytest]\n")
    (proj / "tests" / "test_suite.py").write_text(textwrap.dedent(SUITE))
    return proj


def clean_env(**extra: str) -> dict[str, str]:
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("RETAKE_", "ANTHROPIC_", "OPENAI_", "PYTEST_"))
    }
    env.update(extra)
    return env


def retake(
    project: Path, mode: str, *args: str, env: dict[str, str]
) -> subprocess.CompletedProcess:
    cmd = [retake_bin(), mode, "--takes-dir", "tests/takes", *args, "--"]
    cmd += [sys.executable, "-m", "pytest", "-p", "no:cacheprovider", "tests"]
    out = subprocess.run(cmd, cwd=project, env=env, capture_output=True, text=True, timeout=120)
    print(f"$ {' '.join(cmd)}\n{out.stdout}\n{out.stderr}")
    return out


def takes(project: Path) -> list[str]:
    root = project / "tests" / "takes"
    return sorted(str(p.relative_to(root)) for p in root.rglob("*") if p.is_file())


@pytest.fixture
def upstream():
    server = MockUpstream()
    yield server
    server.stop()


def test_record_then_replay(project: Path, upstream: MockUpstream):
    record = ("--record-anthropic-url", upstream.url)
    env = clean_env(ANTHROPIC_API_KEY="sk-test")

    out = retake(project, "record", *record, env=env)
    assert out.returncode == 0, out.stderr
    assert takes(project) == [
        "_session.take",
        "named/explicit.take",
        "tests/test_suite.py/test_async_and_thread.take",
        "tests/test_suite.py/test_flaky.take",
        "tests/test_suite.py/test_plain.take",
        "tests/test_suite.py/test_refund/case-full.take",
        "tests/test_suite.py/test_refund/case-half.take",
        "tests/test_suite.py/test_streamed.take",
    ]
    assert "retake: record (Retake" in out.stdout
    assert all("x-retake-test" not in {k.lower() for k in h} for _, h, _ in upstream.requests)
    session = (project / "tests/takes/_session.take").read_text()
    assert "session hello" in session and "session bye" in session
    assert (
        "session" not in (project / "tests/takes/tests/test_suite.py/test_plain.take").read_text()
    )
    thread_take = project / "tests/takes/tests/test_suite.py/test_async_and_thread.take"
    assert thread_take.read_text().count('"type":"request"') == 2
    flaky = project / "tests/takes/tests/test_suite.py/test_flaky.take"
    good = flaky.read_bytes()

    # The flaky test fails: pytest fails, its previous take is kept.
    out = retake(project, "record", *record, env=dict(env, FLAKY="bad"))
    assert out.returncode == 1
    assert "1 failed, 6 passed" in out.stdout
    assert "test_flaky.take: test failed; recording discarded, previous take kept" in out.stderr
    assert flaky.read_bytes() == good

    # Replay with the upstream gone and no API key.
    upstream.stop()
    out = retake(project, "replay", env=clean_env())
    assert out.returncode == 0, out.stdout + out.stderr
    assert "7 passed" in out.stdout
    assert "retake: replay (Retake" in out.stdout


def test_replay_fails_a_test_with_unused_exchanges(project: Path, upstream: MockUpstream):
    env = clean_env(ANTHROPIC_API_KEY="sk-test")
    out = retake(
        project, "record", "--record-anthropic-url", upstream.url, env=dict(env, EXTRA="1")
    )
    assert out.returncode == 0, out.stderr
    upstream.stop()
    out = retake(project, "replay", env=clean_env())
    assert out.returncode == 1
    assert "1 error" in out.stdout, out.stdout
    assert "ERROR at teardown of test_plain" in out.stdout
    assert "retake: error: 1 recorded exchange(s) were never requested" in out.stdout


def test_keep_failed_and_allow_failed(project: Path, upstream: MockUpstream):
    env = clean_env(ANTHROPIC_API_KEY="sk-test", FLAKY="bad")
    out = retake(
        project, "record", "--keep-failed", "--record-anthropic-url", upstream.url, env=env
    )
    assert out.returncode == 1
    assert "marked outcome: failed" in out.stderr
    upstream.stop()
    out = retake(project, "replay", env=clean_env(FLAKY="bad"))
    assert "--allow-failed" in out.stdout
    out = retake(project, "replay", "--allow-failed", env=clean_env(FLAKY="bad"))
    assert "1 failed, 6 passed" in out.stdout, "replayed, and fails as recorded"


def test_without_retake(project: Path, upstream: MockUpstream):
    cmd = [sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", "tests", "-k", "refund"]
    env = clean_env(ANTHROPIC_API_KEY="sk-test", ANTHROPIC_BASE_URL=upstream.url)
    out = subprocess.run(cmd, cwd=project, env=env, capture_output=True, text=True)
    assert out.returncode == 0, out.stdout
    assert out.stdout.count("RETAKE_URL is not set") == 1
    assert not (project / "tests" / "takes").exists()

    out = subprocess.run(
        cmd, cwd=project, env=dict(env, RETAKE_REQUIRED="1"), capture_output=True, text=True
    )
    assert out.returncode == 4, out.stdout + out.stderr
    assert "RETAKE_REQUIRED is set but RETAKE_URL is not" in out.stderr
    assert upstream.requests and len(upstream.requests) == 2, "the strict run made no calls"


SKIPS = """
import os

import anthropic
import pytest

CLIENT = anthropic.Anthropic()


def ask(text):
    reply = CLIENT.messages.create(
        model="claude-test", max_tokens=16, messages=[{"role": "user", "content": text}]
    )
    return reply.content[0].text


@pytest.mark.skipif(os.environ.get("SKIP") == "1", reason="skipped on request")
def test_skipif():
    assert ask("skipif") == "re: skipif"


def test_midskip():
    assert ask("before") == "re: before"
    if os.environ.get("MIDSKIP") == "1":
        pytest.skip("skipped after a request")
    assert ask("after") == "re: after"


@pytest.mark.xfail(strict=False)
def test_xfail():
    assert ask("xfail") == "re: xfail"
    assert os.environ.get("XPASS") == "1"
"""


def test_skipped_tests_keep_their_takes(project: Path, upstream: MockUpstream):
    (project / "tests" / "test_suite.py").write_text(SKIPS)
    root = project / "tests/takes/tests/test_suite.py"
    record = ("--record-anthropic-url", upstream.url)
    env = clean_env(ANTHROPIC_API_KEY="sk-test")

    # Everything runs; the xfail test passes unexpectedly (xpass), which is `passed`.
    out = retake(project, "record", *record, env=dict(env, XPASS="1"))
    assert out.returncode == 0, out.stdout + out.stderr
    before = {
        n: (root / f"{n}.take").read_bytes() for n in ("test_skipif", "test_midskip", "test_xfail")
    }

    # skipif before any request, a skip after one, and an expected failure: all keep
    # their previous takes byte for byte.
    out = retake(project, "record", *record, env=dict(env, SKIP="1", MIDSKIP="1"))
    assert out.returncode == 0, out.stdout + out.stderr
    assert "2 skipped, 1 xfailed" in out.stdout
    for name, data in before.items():
        assert (root / f"{name}.take").read_bytes() == data, name
    assert "test_skipif.take: test skipped; recording discarded, previous take kept" in out.stderr
    assert "test_midskip.take: test skipped; recording discarded, previous take kept" in out.stderr
    assert "test_xfail.take: test failed; recording discarded, previous take kept" in out.stderr

    # Replay: skipped tests leave exchanges unused without failing; xfail replays and fails
    # as expected.
    upstream.stop()
    out = retake(project, "replay", env=clean_env(SKIP="1", MIDSKIP="1"))
    assert out.returncode == 0, out.stdout + out.stderr
    assert "2 skipped, 1 xfailed" in out.stdout
    out = retake(project, "replay", env=clean_env(XPASS="1"))
    assert out.returncode == 0, out.stdout + out.stderr
    assert "2 passed, 1 xpassed" in out.stdout
