import docs_agent
import pytest

#: An internal ticket token, obviously fake. retake.toml redacts it, so takes show
#: `<redacted:acme-ticket:1>` in its place.
TICKET = "ACME-TKT-0000deadbeef0000"


def test_return_window(client, model, policy_file):
    # Refers to the file uploaded by the session fixture: a dependent of _session.take.
    answer = docs_agent.ask(
        client,
        model,
        docs_agent.file_document(policy_file),
        "Within how many days of delivery can a customer return an item?",
    )
    assert "30" in answer


def test_ticket_reply(client, model, policy_file):
    # The ticket ID goes out in the request; the take keeps only a placeholder.
    answer = docs_agent.ask(
        client,
        model,
        docs_agent.file_document(policy_file),
        "The customer opened a software box and wants to return it. Can they?",
        ticket=TICKET,
    )
    assert answer


def test_refund_time_inline(client, model):
    # Sends the PDF inline as a base64 document block instead of a file ID. Recorded
    # with --allow-unscanned application/pdf, its bytes go to takes/_blobs/, the same
    # blob as the upload in _session.take.
    answer = docs_agent.ask(
        client,
        model,
        docs_agent.inline_document(),
        "How many business days does a refund take?",
    )
    assert "5" in answer


@pytest.mark.skip(reason="answers in other languages are not supported yet")
def test_answer_in_french(client, model, policy_file):
    # Skipped: never recorded, never replayed, and any take it had would be kept.
    docs_agent.ask(
        client,
        model,
        docs_agent.file_document(policy_file),
        "Réponds en français : combien de jours pour un retour ?",
    )
