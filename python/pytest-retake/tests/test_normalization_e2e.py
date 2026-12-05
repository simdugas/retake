"""End to end: matcher normalization rules (ADR 0008) through the official `anthropic`
SDK, the plugin and the real `retake` binary. A rule limited with `tests` globs applies to
the matching tests' takes only; the built-in `uuid` rule applies everywhere.
"""

from __future__ import annotations

import textwrap
from pathlib import Path

import pytest
from mock_upstream import MockUpstream
from test_end_to_end import clean_env, retake

SUITE = """
import os
import uuid

import anthropic

CLIENT = anthropic.Anthropic()


def ask(text):
    system = f"Ticket T-{os.environ['TICKET']}, session {uuid.uuid4()}"
    reply = CLIENT.messages.create(
        model="m", max_tokens=16, system=system, messages=[{"role": "user", "content": text}]
    )
    return reply.content[0].text


def test_scoped():
    assert ask("scoped") == "re: scoped"


def test_unscoped():
    assert ask("unscoped") == "re: unscoped"
"""

CONFIG = """
[[match.rules]]
name    = "ticket"
select  = "system"
pattern = 'T-[0-9]+'
replace = "TICKET"
tests   = ["tests/test_suite.py::test_scoped"]
"""


@pytest.fixture
def project(tmp_path: Path) -> Path:
    proj = tmp_path / "proj"
    (proj / "tests").mkdir(parents=True)
    (proj / "pytest.ini").write_text("[pytest]\n")
    (proj / "retake.toml").write_text(CONFIG)
    (proj / "tests" / "test_suite.py").write_text(textwrap.dedent(SUITE))
    return proj


def test_rules_scoped_by_test_globs(project: Path):
    upstream = MockUpstream()
    try:
        env = clean_env(ANTHROPIC_API_KEY="sk-test", TICKET="100")
        out = retake(project, "record", "--record-anthropic-url", upstream.url, env=env)
        assert out.returncode == 0, out.stdout + out.stderr
    finally:
        upstream.stop()

    # Same ticket, new session UUIDs: the built-in `uuid` rule matches both tests.
    out = retake(project, "replay", env=clean_env(TICKET="100"))
    assert out.returncode == 0, out.stdout + out.stderr
    assert "2 passed" in out.stdout
    assert "matches: 0 exact, 2 with rules (uuid 2)" in out.stderr

    # A new ticket number: only the test the `ticket` rule is scoped to still matches.
    out = retake(project, "replay", env=clean_env(TICKET="200"))
    assert out.returncode == 1, out.stdout + out.stderr
    assert "1 failed, 1 passed" in out.stdout
    assert "FAILED tests/test_suite.py::test_unscoped" in out.stdout
    assert 'system: recorded "Ticket T-100, session <UUID_1>"' in out.stderr
    assert "matches: 0 exact, 1 with rules (ticket 1, uuid 1)" in out.stderr
