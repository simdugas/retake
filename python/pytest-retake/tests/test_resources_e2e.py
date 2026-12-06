"""End to end: server-side resources (ADR 0003 item 9) through the official `anthropic`
SDK, the plugin and the real `retake` binary: resource records, the run summary,
`_resource.take` and `retake reap`. Every request goes to a local mock; the API key is
fake.
"""

from __future__ import annotations

import json
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest
from mock_upstream import MockUpstream
from test_end_to_end import clean_env, retake_bin

SUITE = """
import io
import os

import anthropic
import pytest

CLIENT = anthropic.Anthropic()


def upload(name):
    return CLIENT.files.upload(file=(name, io.BytesIO(b"hello"), "text/plain")).id


@pytest.fixture(scope="session")
def shared():
    return upload("shared.txt")


def test_tidy():
    CLIENT.files.delete(upload("tidy.txt"))


def test_leaves(shared):
    upload("left.txt")
    reply = CLIENT.messages.create(
        model="claude-test",
        max_tokens=16,
        messages=[{"role": "user", "content": f"summarize {shared}"}],
    )
    assert reply.content[0].text == f"re: summarize {shared}"


def test_fails():
    upload("failed.txt")
    assert os.environ.get("FAIL") != "1"


def test_batch():
    messages = [{"role": "user", "content": "x"}]
    params = {"model": "claude-test", "max_tokens": 8, "messages": messages}
    CLIENT.messages.batches.create(requests=[{"custom_id": "a", "params": params}])
"""

TAKES = Path("tests/takes")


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


def run(
    project: Path, *args: str, env: dict[str, str], pytest_args=()
) -> subprocess.CompletedProcess:
    cmd = [retake_bin(), *args, "--takes-dir", str(TAKES)]
    if pytest_args is not None:
        cmd += ["--", sys.executable, "-m", "pytest", "-p", "no:cacheprovider", "tests"]
        cmd += list(pytest_args)
    out = subprocess.run(cmd, cwd=project, env=env, capture_output=True, text=True, timeout=120)
    print(f"$ {' '.join(cmd)}\n{out.stdout}\n{out.stderr}")
    return out


def resources(path: Path) -> list[dict]:
    lines = [json.loads(line) for line in path.read_text().splitlines()]
    return [r for r in lines if r["type"] == "resource"]


def test_resources_are_tracked_listed_and_reaped(project: Path, upstream: MockUpstream):
    env = clean_env(ANTHROPIC_API_KEY="sk-test-fake", RETAKE_RECORD_ANTHROPIC_URL=upstream.url)
    takes = project / TAKES

    out = run(project, "record", env=dict(env, FAIL="1"))
    assert out.returncode == 1, "test_fails fails; the recording itself is not refused"
    summary = out.stderr
    assert "4 resource(s) created by this recording and not deleted" in summary
    for where in [
        "(_session.take, exchange 0)",
        "(tests/test_suite.py/test_leaves.take, exchange 0)",
        "(tests/test_suite.py/test_fails.take, exchange 0)",
        "(tests/test_suite.py/test_batch.take, exchange 0)",
    ]:
        assert where in summary, where
    assert "test_tidy.take" not in summary.split("not deleted")[1]

    tidy = resources(takes / "tests/test_suite.py/test_tidy.take")
    assert [(r["kind"], r["action"]) for r in tidy] == [("file", "created"), ("file", "deleted")]
    batch = resources(takes / "tests/test_suite.py/test_batch.take")
    assert batch[0]["kind"] == "message_batch" and batch[0]["id"].startswith("msgbatch_")
    assert not (takes / "tests/test_suite.py/test_fails.take").exists()
    (failed,) = resources(takes / "_resource.take")
    assert failed["test_id"] == "tests/test_suite.py::test_fails"
    assert failed["take"] == "tests/test_suite.py/test_fails.take"
    assert run(project, "check", env=env, pytest_args=None).returncode == 0

    # Replay: recorded IDs, nothing created on the provider (ADR 0007 item 17).
    before = len(upstream.requests)
    out = run(project, "replay", env=env, pytest_args=["-k", "not fails"])
    assert out.returncode == 0
    assert len(upstream.requests) == before

    # The session upload is used by test_leaves: a dependency (ADR 0007 item 12).
    out = run(project, "record", env=env, pytest_args=["-k", "tidy"])
    assert out.returncode == 2
    assert "use IDs from _session.take" in out.stderr

    out = run(project, "reap", "--dry-run", env=env, pytest_args=None)
    assert out.returncode == 0
    assert "4 outstanding resource(s)" in out.stderr
    assert "dry run; nothing deleted" in out.stderr
    assert run(project, "reap", env=env, pytest_args=None).returncode == 2

    upstream.gone.add(failed["id"])
    out = run(project, "reap", "--yes", env=env, pytest_args=None)
    assert out.returncode == 0
    assert "reaped 4 of 4 resource(s)" in out.stderr
    assert f"file {failed['id']} was already deleted (404)" in out.stderr
    deletes = [path for path, headers, _ in upstream.requests if path.startswith("DELETE ")]
    assert len(deletes) == 1 + 4, "test_tidy's own delete, then the reaped ones"
    # The SDK sends its key as a bearer token; reap as `x-api-key`.
    keys = [
        {k.lower(): v for k, v in h.items()}.get("x-api-key")
        for p, h, _ in upstream.requests
        if p.startswith("DELETE ")
    ]
    assert keys[1:] == ["sk-test-fake"] * 4
    out = run(project, "reap", "--yes", env=env, pytest_args=None)
    assert "no outstanding resources" in out.stderr
