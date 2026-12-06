"""A small agent that answers support questions about a policy document.

Each request carries values that change on every run (a request ID, a trace ID and the
time), the way real agents log or tag their calls; `retake.toml` next to this file has
the normalization rules that let replay match them. A support ticket can be attached;
its ID is an internal token that `retake.toml` redacts before it reaches a take.
"""

from __future__ import annotations

import base64
import secrets
import uuid
from datetime import datetime, timezone
from pathlib import Path

import anthropic

#: The document every test asks about: a fictional one-page returns policy.
POLICY_PDF = Path(__file__).with_name("returns-policy.pdf")

MAX_TOKENS = 1024

INSTRUCTIONS = (
    "You answer questions from Acme support staff about the attached policy document. "
    "Answer in one or two sentences, using only the document."
)


def now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


def upload_policy(client: anthropic.Anthropic) -> str:
    """Uploads the policy PDF through the Files API and returns its file ID."""
    uploaded = client.files.upload(
        file=(POLICY_PDF.name, POLICY_PDF.read_bytes(), "application/pdf"),
    )
    return uploaded.id


def file_document(file_id: str) -> dict:
    """A document block that refers to an uploaded file."""
    return {"type": "document", "source": {"type": "file", "file_id": file_id}}


def inline_document() -> dict:
    """A document block that carries the PDF itself, base64-encoded."""
    data = base64.standard_b64encode(POLICY_PDF.read_bytes()).decode()
    return {
        "type": "document",
        "source": {"type": "base64", "media_type": "application/pdf", "data": data},
    }


def ask(
    client: anthropic.Anthropic,
    model: str,
    document: dict,
    question: str,
    *,
    ticket: str | None = None,
) -> str:
    """Asks one question about `document` and returns the model's answer."""
    # Different on every run: normalized on replay by retake.toml's [match] rules.
    system = (
        f"{INSTRUCTIONS}\n"
        f"Request ID: {uuid.uuid4()}\n"
        f"Trace: trace-{secrets.token_hex(8)}\n"
        f"Received: {now()}"
    )
    text = question
    if ticket is not None:
        # The ticket header goes in the user message, with the time it was opened.
        text = f"Ticket {ticket}, opened {now()}\n\n{question}"
    reply = client.messages.create(
        model=model,
        max_tokens=MAX_TOKENS,
        system=system,
        messages=[{"role": "user", "content": [document, {"type": "text", "text": text}]}],
    )
    return "".join(b.text for b in reply.content if b.type == "text")
