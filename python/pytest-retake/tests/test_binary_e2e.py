"""End to end: binary content (ADR 0009) through the official `anthropic` SDK, the
plugin and the real `retake` binary. Opted-in images go to the shared `_blobs/`
directory at the root of the takes directory; a relaxed media rule limited with a
`tests` glob lets a re-encoded image match in that test only.
"""

from __future__ import annotations

import textwrap
from pathlib import Path

import pytest
from mock_upstream import MockUpstream
from test_end_to_end import clean_env, retake

SUITE = """
import base64
import os

import anthropic

CLIENT = anthropic.Anthropic()


def screenshot():
    # A stand-in for a screenshot whose bytes change on every run (re-encoded).
    seed = int(os.environ["IMAGE_SEED"])
    return b"\\x89PNG\\r\\n\\x1a\\n" + bytes([seed]) * 64


def ask(text):
    image = {
        "type": "image",
        "source": {
            "type": "base64",
            "media_type": "image/png",
            "data": base64.b64encode(screenshot()).decode(),
        },
    }
    reply = CLIENT.messages.create(
        model="m",
        max_tokens=16,
        messages=[{"role": "user", "content": [image, {"type": "text", "text": text}]}],
    )
    return reply.content[0].text


def test_screenshot_home():
    assert ask("home") == "re:  home"


def test_exact():
    assert ask("exact") == "re:  exact"
"""

CONFIG = """
[[match.rules]]
name   = "screenshots"
select = "user_messages"
media  = "image/*"
match  = "any"
tests  = ["tests/test_suite.py::test_screenshot_*"]
"""


@pytest.fixture
def project(tmp_path: Path) -> Path:
    proj = tmp_path / "proj"
    (proj / "tests").mkdir(parents=True)
    (proj / "pytest.ini").write_text("[pytest]\n")
    (proj / "retake.toml").write_text(CONFIG)
    (proj / "tests" / "test_suite.py").write_text(textwrap.dedent(SUITE))
    return proj


def test_relaxed_media_rule_scoped_by_tests(project: Path):
    upstream = MockUpstream()
    try:
        env = clean_env(ANTHROPIC_API_KEY="sk-test", IMAGE_SEED="1")
        out = retake(
            project,
            "record",
            "--allow-unscanned",
            "image/*",
            "--record-anthropic-url",
            upstream.url,
            env=env,
        )
        assert out.returncode == 0, out.stdout + out.stderr
    finally:
        upstream.stop()

    takes = project / "tests" / "takes"
    # Both tests sent the same image: one blob, at the root of the takes directory.
    blobs = sorted((takes / "_blobs").iterdir())
    assert len(blobs) == 1, blobs
    assert blobs[0].name.startswith("sha256-") and blobs[0].suffix == ".png"
    take = (takes / "tests" / "test_suite.py" / "test_exact.take").read_text()
    assert '"blob":"sha256:' in take

    out = retake(project, "replay", env=clean_env(IMAGE_SEED="1"))
    assert out.returncode == 0, out.stdout + out.stderr
    assert "2 passed" in out.stdout

    # A re-encoded image: only the test the rule is scoped to still matches.
    out = retake(project, "replay", env=clean_env(IMAGE_SEED="2"))
    assert out.returncode == 1, out.stdout + out.stderr
    assert "1 failed, 1 passed" in out.stdout
    assert "FAILED tests/test_suite.py::test_exact" in out.stdout
    assert "matches: 0 exact, 1 with rules (screenshots 1)" in out.stderr
