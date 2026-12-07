"""End to end: work a test starts but does not finish (an asyncio task, a thread, an
executor job) keeps that test's ID, so Retake rejects its requests as late (ADR 0006 item
14) instead of recording them into the next test's take or into `_session.take`.

Each piece of leaked work waits for a gate the next test (or the session's teardown) opens,
so the order is fixed without any sleep.
"""

from __future__ import annotations

import textwrap
from pathlib import Path

import pytest
from mock_upstream import MockUpstream
from test_end_to_end import clean_env, retake

SUITE = """
import asyncio
import concurrent.futures
import os
import threading

import anthropic
import pytest

MODEL = "claude-test"
CLIENT = anthropic.Anthropic(max_retries=0)
# Both outlive the test that first uses them.
LOOP = asyncio.new_event_loop()
POOL = concurrent.futures.ThreadPoolExecutor(max_workers=1)
THREAD_GATE = threading.Event()
JOB_GATE = threading.Event()
PENDING = {}


def note(what, text):
    with open(os.environ["LEAK_LOG"], "a") as f:
        f.write(f"{what}: {text}\\n")


def outcome(call):
    try:
        return call().content[0].text
    except anthropic.BadRequestError as e:
        return f"refused {e.body['error']['type']}"


def ask(text):
    return outcome(
        lambda: CLIENT.messages.create(
            model=MODEL, max_tokens=16, messages=[{"role": "user", "content": text}]
        )
    )


async def leaked_task():
    client = anthropic.AsyncAnthropic(max_retries=0)
    try:
        reply = await client.messages.create(
            model=MODEL, max_tokens=16, messages=[{"role": "user", "content": "leaked task"}]
        )
        note("task", reply.content[0].text)
    except anthropic.BadRequestError as e:
        note("task", f"refused {e.body['error']['type']}")


def leaked_thread():
    THREAD_GATE.wait()
    note("thread", ask("leaked thread"))


def leaked_job():
    JOB_GATE.wait()
    note("job", ask("leaked job"))


@pytest.fixture(scope="session")
def drain():
    yield
    # After the last test: the thread sends while no test is running.
    THREAD_GATE.set()
    PENDING["thread"].join()


def test_a_leaks(drain):
    # Created while the loop is not running: it runs during test_b.
    PENDING["task"] = LOOP.create_task(leaked_task())
    PENDING["thread"] = threading.Thread(target=leaked_thread)
    PENDING["thread"].start()
    # Starts the pool's only worker thread, which test_b then reuses.
    PENDING["job"] = POOL.submit(leaked_job)
    assert ask("a") == "re: a"


def test_b():
    LOOP.run_until_complete(PENDING["task"])
    JOB_GATE.set()
    PENDING["job"].result()
    # test_b's own work on the worker thread test_a started, and in a task, is test_b's.
    assert POOL.submit(ask, "b via pool").result() == "re: b via pool"

    async def own():
        return await asyncio.to_thread(ask, "b via to_thread")

    assert LOOP.run_until_complete(LOOP.create_task(own())) == "re: b via to_thread"
    assert ask("b") == "re: b"
"""


@pytest.fixture
def project(tmp_path: Path) -> Path:
    proj = tmp_path / "proj"
    (proj / "tests").mkdir(parents=True)
    (proj / "pytest.ini").write_text("[pytest]\n")
    (proj / "tests" / "test_suite.py").write_text(textwrap.dedent(SUITE))
    return proj


@pytest.fixture
def upstream():
    server = MockUpstream()
    yield server
    server.stop()


def test_leaked_work_is_rejected_as_late(project: Path, upstream: MockUpstream):
    log = project / "leaks.log"
    env = clean_env(ANTHROPIC_API_KEY="sk-test", LEAK_LOG=str(log))
    out = retake(project, "record", "--record-anthropic-url", upstream.url, env=env)
    assert out.returncode == 0, out.stdout + out.stderr
    assert "2 passed" in out.stdout

    # Each leaked request carried test_a's ID and was refused.
    assert sorted(log.read_text().splitlines()) == [
        "job: refused retake_test_finished",
        "task: refused retake_test_finished",
        "thread: refused retake_test_finished",
    ]
    assert "3 late request(s) rejected" in out.stderr
    assert out.stderr.count("tests/test_suite.py::test_a_leaks: POST /v1/messages") == 3

    # Nothing leaked reached the upstream or a take.
    sent = [body["messages"][-1]["content"] for _, _, body in upstream.requests]
    assert sorted(sent) == ["a", "b", "b via pool", "b via to_thread"]
    root = project / "tests" / "takes"
    test_b = (root / "tests/test_suite.py/test_b.take").read_text()
    assert test_b.count('"type":"request"') == 3
    assert not (root / "_session.take").exists()
