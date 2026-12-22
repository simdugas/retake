"""End to end with the official `openai` SDK: Chat Completions calls, plain and streamed,
recorded per test against the local mock upstream and replayed with it stopped and no API
key set (decision log rows OA4 and OA15)."""

from __future__ import annotations

import json
import textwrap
from pathlib import Path

import pytest
from mock_upstream import MockUpstream
from test_end_to_end import clean_env, retake

SUITE = """
import openai

CLIENT = openai.OpenAI()


def test_plain():
    reply = CLIENT.chat.completions.create(
        model="gpt-test", messages=[{"role": "user", "content": "plain"}]
    )
    assert reply.choices[0].message.content == "re: plain"


def test_streamed():
    stream = CLIENT.chat.completions.create(
        model="gpt-test", messages=[{"role": "user", "content": "streamed"}], stream=True
    )
    text = "".join(chunk.choices[0].delta.content or "" for chunk in stream)
    assert text == "re: streamed"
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


def test_record_then_replay_with_the_openai_sdk(project: Path, upstream: MockUpstream):
    env = clean_env(OPENAI_API_KEY="sk-proj-test")
    out = retake(project, "record", "--record-openai-url", f"{upstream.url}/v1", env=env)
    assert out.returncode == 0, out.stdout + out.stderr
    assert "2 passed" in out.stdout
    assert len(upstream.requests) == 2
    assert all(path == "/v1/chat/completions" for path, _, _ in upstream.requests)
    auth = [
        {k.lower(): v for k, v in h.items()}.get("authorization") for _, h, _ in upstream.requests
    ]
    assert auth == ["Bearer sk-proj-test"] * 2

    takes = project / "tests" / "takes" / "tests" / "test_suite.py"
    for name in ["test_plain.take", "test_streamed.take"]:
        text = (takes / name).read_text()
        assert "sk-proj-test" not in text
        request = next(r for r in map(json.loads, text.splitlines()) if r["type"] == "request")
        assert request["provider"] == "openai"
        assert request["path"] == "/v1/chat/completions"

    upstream.stop()
    out = retake(project, "replay", env=clean_env())
    assert out.returncode == 0, out.stdout + out.stderr
    assert "2 passed" in out.stdout
