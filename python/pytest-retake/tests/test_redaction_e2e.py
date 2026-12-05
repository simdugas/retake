"""End to end: a secret passes through the official `anthropic` SDK, the plugin and the
real `retake` binary. It never reaches the takes directory, and replay still matches the
requests that carry it.
"""

from __future__ import annotations

import textwrap
from pathlib import Path

import pytest
from mock_upstream import MockUpstream
from test_end_to_end import clean_env, retake

SECRET = "sk-ant-api03-Zq7XwV3kLmN9pR2tY8uB4cD6eF1gH5jK0aS-_QwErTy"
PLACEHOLDER = "<redacted:anthropic-api-key:1>"

SUITE = """
import os

import anthropic

SECRET = os.environ["LEAK"]
PLACEHOLDER = "<redacted:anthropic-api-key:1>"
CLIENT = anthropic.Anthropic()


def test_secret_in_request_and_streamed_reply():
    reply = CLIENT.messages.create(
        model="m", max_tokens=16, messages=[{"role": "user", "content": f"key {SECRET}"}]
    )
    # Recording sees the provider's reply; replay serves the redacted one.
    assert reply.content[0].text in (f"re: key {SECRET}", f"re: key {PLACEHOLDER}")
    with CLIENT.messages.stream(
        model="m", max_tokens=16, messages=[{"role": "user", "content": f"again {SECRET}"}]
    ) as stream:
        text = "".join(stream.text_stream)
    assert text in (f"re:again{SECRET}", f"re:again{PLACEHOLDER}")
"""


@pytest.fixture
def project(tmp_path: Path) -> Path:
    proj = tmp_path / "proj"
    (proj / "tests").mkdir(parents=True)
    (proj / "pytest.ini").write_text("[pytest]\n")
    (proj / "tests" / "test_suite.py").write_text(textwrap.dedent(SUITE))
    return proj


def fragments() -> list[str]:
    tail = SECRET[len("sk-ant-api03-") :]
    return [tail[i : i + 8] for i in range(len(tail) - 7)]


def test_secret_never_reaches_disk_and_replay_matches(project: Path):
    upstream = MockUpstream()
    try:
        env = clean_env(ANTHROPIC_API_KEY="sk-test", LEAK=SECRET)
        out = retake(project, "record", "--record-anthropic-url", upstream.url, env=env)
        assert out.returncode == 0, out.stdout + out.stderr
    finally:
        upstream.stop()

    root = project / "tests" / "takes"
    files = [p for p in root.rglob("*") if p.is_file()]
    assert files
    for path in files:
        text = path.read_text()
        for fragment in fragments():
            assert fragment not in text, f"{fragment!r} in {path}"
    name = "test_secret_in_request_and_streamed_reply.take"
    take = (root / "tests/test_suite.py" / name).read_text()
    assert f"key {PLACEHOLDER}" in take
    # The streamed key was split across events; its placeholder sits whole in one.
    assert f'"text":"{PLACEHOLDER}"' in take, take

    # Replay with the provider gone: the test sends the real secret again and matches.
    out = retake(project, "replay", env=clean_env(LEAK=SECRET))
    assert out.returncode == 0, out.stdout + out.stderr
    assert "1 passed" in out.stdout
