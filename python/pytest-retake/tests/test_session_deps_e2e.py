"""End to end: `_session.take` dependents (ADR 0007 item 12), through the official
`anthropic` SDK, the plugin and the real `retake` binary.

A session fixture "uploads" something and gets a fresh provider ID on every recording
run; two tests send that ID. Re-recording only one of them must not finalize anything.
"""

from __future__ import annotations

import subprocess
import textwrap
from pathlib import Path

import pytest
from mock_upstream import MockUpstream
from test_end_to_end import clean_env, retake, retake_bin

SUITE = """
import os
import signal

import anthropic
import pytest

CLIENT = anthropic.Anthropic()


def ask(text):
    reply = CLIENT.messages.create(
        model="claude-test", max_tokens=16, messages=[{"role": "user", "content": text}]
    )
    return reply.content[0].text


@pytest.fixture(scope="session")
def upload():
    client = anthropic.Anthropic()
    reply = client.messages.create(
        model="claude-test", max_tokens=16, messages=[{"role": "user", "content": "upload"}]
    )
    return reply.id


def test_a(upload):
    assert ask(f"summarize {upload}") == f"re: summarize {upload}"


def test_b(upload):
    assert ask(f"count {upload}") == f"re: count {upload}"


def test_free():
    assert ask("free") == "re: free"
    if os.environ.get("CRASH") == "1":
        # Retake dies mid-run (the wrapped command is its child), then so does pytest.
        os.kill(os.getppid(), signal.SIGKILL)
        os._exit(3)
"""

ROOT = Path("tests/takes")
TAKES = [
    "_session.take",
    "tests/test_suite.py/test_a.take",
    "tests/test_suite.py/test_b.take",
    "tests/test_suite.py/test_free.take",
]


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


def snapshot(project: Path) -> dict[str, bytes]:
    return {name: (project / ROOT / name).read_bytes() for name in TAKES}


def partials(project: Path) -> list[str]:
    root = project / ROOT
    return sorted(str(p.relative_to(root)) for p in root.rglob("*.take.partial"))


def cli(project: Path, *args: str) -> subprocess.CompletedProcess:
    cmd = [retake_bin(), *args, "--takes-dir", str(ROOT)]
    out = subprocess.run(cmd, cwd=project, env=clean_env(), capture_output=True, text=True)
    print(f"$ {' '.join(cmd)}\n{out.stdout}\n{out.stderr}")
    return out


def test_dependents_are_finalized_together(project: Path, upstream: MockUpstream):
    record = ("--record-anthropic-url", upstream.url)
    env = clean_env(ANTHROPIC_API_KEY="sk-test")

    # First recording: no `_session.take` yet, so takes are finalized per test.
    out = retake(project, "record", *record, env=env)
    assert out.returncode == 0, out.stdout + out.stderr
    assert "use IDs from _session.take" not in out.stderr
    first = snapshot(project)
    assert partials(project) == []

    # Headless without --yes: refused before the command runs.
    out = retake(project, "record", *record, env=env)
    assert out.returncode == 2, out.stderr
    assert "2 test take(s) use IDs from _session.take" in out.stderr
    assert "tests/test_suite.py::test_a (tests/test_suite.py/test_a.take)" in out.stderr
    assert "tests/test_suite.py::test_b (tests/test_suite.py/test_b.take)" in out.stderr
    assert "pass --yes" in out.stderr
    assert snapshot(project) == first

    # Re-recording only one dependent: nothing is finalized, every take is unchanged.
    partial_env = dict(env, PYTEST_ADDOPTS="-k 'not test_b'")
    out = retake(project, "record", "--yes", *record, env=partial_env)
    assert out.returncode == 1, out.stdout + out.stderr
    assert "2 passed, 1 deselected" in out.stdout
    assert "test_a.take: recorded 1 exchange(s); waiting for the end of the run" in out.stderr
    assert "end-of-run finalization refused" in out.stderr
    assert "tests/test_suite.py::test_b (tests/test_suite.py/test_b.take): not run" in out.stderr
    assert "tests/test_suite.py::test_a (" not in out.stderr.split("must be included")[1]
    assert snapshot(project) == first
    assert partials(project) == [f"{name}.partial" for name in TAKES if "test_b" not in name]

    # `retake finalize` reaches the same verdict on what that run left.
    out = cli(project, "finalize")
    assert out.returncode == 1, out.stderr
    assert "test_b" in out.stderr.split("must be included")[1]
    assert snapshot(project) == first

    # Re-recording both: everything is finalized, with the new session ID.
    out = retake(project, "record", "--yes", *record, env=env)
    assert out.returncode == 0, out.stdout + out.stderr
    assert "finalized 4 take(s) at the end of the run" in out.stderr
    second = snapshot(project)
    assert all(second[name] != first[name] for name in TAKES[:3])
    assert partials(project) == []

    upstream.stop()
    out = retake(project, "replay", env=clean_env())
    assert out.returncode == 0, out.stdout + out.stderr
    assert "3 passed" in out.stdout


def test_finalize_after_a_crash(project: Path, upstream: MockUpstream):
    record = ("--record-anthropic-url", upstream.url)
    env = clean_env(ANTHROPIC_API_KEY="sk-test")
    assert retake(project, "record", *record, env=env).returncode == 0
    before = snapshot(project)

    # Retake is killed during test_free, after test_a and test_b ended.
    out = retake(project, "record", "--yes", *record, env=dict(env, CRASH="1"))
    assert out.returncode != 0
    assert snapshot(project) == before, "a crash finalizes nothing"
    # `_main.take.partial` is opened at the start of every recording run.
    assert partials(project) == ["_main.take.partial"] + [f"{name}.partial" for name in TAKES]

    out = cli(project, "finalize")
    assert out.returncode == 0, out.stderr
    assert "finalized 3 take(s) at the end of the run" in out.stderr
    assert "left in place: tests/test_suite.py/test_free.take.partial (unfinished" in out.stderr
    after = snapshot(project)
    assert all(after[name] != before[name] for name in TAKES[:3])
    assert after["tests/test_suite.py/test_free.take"] == before[TAKES[3]]
    leftover = ["_main.take.partial", "tests/test_suite.py/test_free.take.partial"]
    assert partials(project) == leftover

    # The run never exited, so `_session.take` says so (ADR 0002 item 6).
    session = (project / ROOT / "_session.take").read_text().splitlines()
    assert session[-1] == '{"type":"footer","run_exit":null}'

    # The finalized takes replay, with a warning about the unfinished run.
    upstream.stop()
    out = retake(project, "replay", env=clean_env())
    assert out.returncode == 0, out.stdout + out.stderr
    assert "warning: tests/takes/_session.take was recorded from a run that did not finish" in (
        out.stderr
    )
    assert "the recording run did not finish" in out.stderr

    # `retake clean` lists, then removes, the leftovers.
    out = cli(project, "clean", "--dry-run")
    assert out.returncode == 0
    for name in leftover:
        assert f"would remove tests/takes/{name}" in out.stderr
    assert "would remove 2 leftover .partial file(s)" in out.stderr
    assert partials(project) == leftover
    out = cli(project, "clean")
    assert out.returncode == 0
    for name in leftover:
        assert f"removed tests/takes/{name}" in out.stderr
    assert partials(project) == []


REFUSED = """
import anthropic
import pytest

CLIENT = anthropic.Anthropic()


def test_denied():
    with pytest.raises(anthropic.AuthenticationError):
        CLIENT.messages.create(
            model="claude-test", max_tokens=16,
            messages=[{"role": "user", "content": "status 401"}],
        )
"""


def test_refused_recording_keeps_its_partial(project: Path, upstream: MockUpstream):
    (project / "tests" / "test_suite.py").write_text(REFUSED)
    out = retake(
        project,
        "record",
        "--record-anthropic-url",
        upstream.url,
        env=clean_env(ANTHROPIC_API_KEY="sk-test"),
    )
    assert out.returncode == 1, out.stdout + out.stderr
    assert "account error: #0 POST /v1/messages (401)" in out.stderr
    assert "test_denied.take.partial kept for debugging" in out.stderr
    partial = project / ROOT / "tests/test_suite.py/test_denied.take.partial"
    text = partial.read_text()
    assert '"status":401' in text and '"type":"footer"' not in text
    assert not (project / ROOT / "tests/test_suite.py/test_denied.take").exists()


UPLOADS = """
import anthropic
import pytest

CLIENT = anthropic.Anthropic()


@pytest.fixture(scope="session")
def notes():
    # A Files API upload (multipart/form-data) in a session fixture.
    uploaded = CLIENT.beta.files.upload(file=("notes.txt", b"q3 numbers", "text/plain"))
    return uploaded.id


def ask(file_id, text):
    content = [
        {"type": "document", "source": {"type": "file", "file_id": file_id}},
        {"type": "text", "text": text},
    ]
    reply = CLIENT.messages.create(
        model="claude-test", max_tokens=16, messages=[{"role": "user", "content": content}]
    )
    return reply.content[0].text


def test_summary(notes):
    assert ask(notes, "summarize") == "re:  summarize"


def test_free():
    assert CLIENT.messages.create(
        model="claude-test", max_tokens=16, messages=[{"role": "user", "content": "x"}]
    ).content[0].text == "re: x"
"""


def test_uploaded_file_ids_make_dependents(project: Path, upstream: MockUpstream):
    """ADR 0009 items 11-12: a multipart upload in a session fixture is recorded and
    replayed whatever its boundary, and the file ID it returns makes the tests that use it
    dependents of `_session.take`."""
    (project / "tests" / "test_suite.py").write_text(UPLOADS)
    record = ("--record-anthropic-url", upstream.url)
    env = clean_env(ANTHROPIC_API_KEY="sk-test")
    out = retake(project, "record", *record, env=env)
    assert out.returncode == 0, out.stdout + out.stderr
    session = (project / ROOT / "_session.take").read_text()
    assert '"body_multipart":[' in session
    assert '"text":"q3 numbers"' in session
    assert "boundary" not in session

    out = retake(project, "record", *record, env=env)
    assert out.returncode == 2, out.stderr
    assert "1 test take(s) use IDs from _session.take" in out.stderr
    assert "tests/test_suite.py::test_summary" in out.stderr

    # The SDK picks a new boundary on every run; replay still matches the upload.
    upstream.stop()
    out = retake(project, "replay", env=clean_env())
    assert out.returncode == 0, out.stdout + out.stderr
    assert "2 passed" in out.stdout
