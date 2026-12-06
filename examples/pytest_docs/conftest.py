import os

import anthropic
import docs_agent
import pytest


@pytest.fixture(scope="session")
def client():
    return anthropic.Anthropic()


@pytest.fixture(scope="session")
def model():
    # Replay matches request bodies, so replay with the model the takes were recorded with.
    return os.environ.get("ANTHROPIC_MODEL", "claude-haiku-5-5")


@pytest.fixture(scope="session")
def policy_file(client):
    # Runs outside any test, so the upload is recorded in takes/_session.take, with a
    # `resource` record for the file it creates. Tests that send this file ID depend on
    # _session.take and are re-recorded with it. The file is not deleted here:
    # `retake reap` deletes it after recording.
    return docs_agent.upload_policy(client)
