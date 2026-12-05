import os

import anthropic
import pytest
from refund_agent import Database, Order


@pytest.fixture(scope="session")
def client():
    # Created once for the session; pytest-retake still attributes each request to the
    # test that makes it.
    return anthropic.Anthropic()


@pytest.fixture(scope="session")
def model():
    # Replay matches request bodies, so replay with the model the takes were recorded with.
    return os.environ.get("ANTHROPIC_MODEL", "claude-haiku-5-5")


@pytest.fixture
def db():
    return Database(
        Order(id=100, status="Arrived", total=8000),
        Order(id=101, status="Shipped", total=5000),
    )
