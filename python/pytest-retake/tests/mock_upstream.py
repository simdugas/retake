"""A local stand-in for the Anthropic Messages API, for end-to-end tests.

`POST /v1/messages` answers `re: <last user message>`, as JSON or, when the request has
`"stream": true`, as a server-sent event stream the official SDK can parse.

Two messages behave differently: `upload ...` gets a fresh provider-style ID
(`msg_01...`, 22 random characters) on every call, as a real provider would issue, and
`status NNN` gets an error response with that status.

`POST /v1/files` takes a `multipart/form-data` upload and answers a file object with a
fresh `file_011...` ID, as the Files API does.
"""

from __future__ import annotations

import json
import secrets
import string
import threading
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def _text(body: dict) -> str:
    content = body["messages"][-1]["content"]
    if isinstance(content, list):
        content = " ".join(part.get("text", "") for part in content)
    return f"re: {content}"


def _fresh_id() -> str:
    alphabet = string.ascii_letters + string.digits
    return "msg_01" + "".join(secrets.choice(alphabet) for _ in range(22))


def _message(text: str) -> dict:
    fresh = text.startswith("re: upload")
    return {
        "id": _fresh_id() if fresh else f"msg_{zlib.crc32(text.encode()):08x}",
        "type": "message",
        "role": "assistant",
        "model": "claude-test",
        "content": [{"type": "text", "text": text}],
        "stop_reason": "end_turn",
        "stop_sequence": None,
        "usage": {"input_tokens": 3, "output_tokens": 2},
    }


def _pieces(text: str) -> list[str]:
    """One delta per word; words longer than 20 characters go in 16-character chunks, so
    a long token (e.g. an API key) is split across events."""
    out = []
    for word in text.split(" "):
        if len(word) <= 20:
            out.append(word)
        else:
            out.extend(word[i : i + 16] for i in range(0, len(word), 16))
    return out


def _events(text: str) -> list[tuple[str, dict]]:
    message = _message(text)
    start = dict(message, content=[], stop_reason=None)
    return [
        ("message_start", {"type": "message_start", "message": start}),
        (
            "content_block_start",
            {
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""},
            },
        ),
        *[
            (
                "content_block_delta",
                {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {"type": "text_delta", "text": w},
                },
            )
            for w in _pieces(text)
        ],
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        (
            "message_delta",
            {
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                "usage": {"output_tokens": 2},
            },
        ),
        ("message_stop", {"type": "message_stop"}),
    ]


class _Handler(BaseHTTPRequestHandler):
    def do_POST(self) -> None:  # noqa: N802 (http.server's naming)
        length = int(self.headers.get("content-length", 0))
        raw = self.rfile.read(length)
        if self.path == "/v1/files":
            self.server.requests.append((self.path, dict(self.headers), raw))  # type: ignore[attr-defined]
            self._upload(raw)
            return
        body = json.loads(raw)
        self.server.requests.append((self.path, dict(self.headers), body))  # type: ignore[attr-defined]
        if self.path != "/v1/messages":
            self.send_error(404)
            return
        text = _text(body)
        if text.startswith("re: status "):
            status = int(text.split()[2])
            error = {"type": "error", "error": {"type": "api_error", "message": "mock"}}
            payload = json.dumps(error).encode()
            self.send_response(status)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        if body.get("stream"):
            self.send_response(200)
            self.send_header("content-type", "text/event-stream")
            self.send_header("connection", "close")
            self.end_headers()
            for name, data in _events(text):
                self.wfile.write(f"event: {name}\ndata: {json.dumps(data)}\n\n".encode())
                self.wfile.flush()
            return
        payload = json.dumps(_message(text)).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def _upload(self, raw: bytes) -> None:
        if not self.headers.get("content-type", "").startswith("multipart/form-data"):
            self.send_error(400)
            return
        alphabet = string.ascii_letters + string.digits
        file = {
            "id": "file_011" + "".join(secrets.choice(alphabet) for _ in range(21)),
            "type": "file",
            "filename": "upload",
            "size_bytes": len(raw),
        }
        payload = json.dumps(file).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *args: object) -> None:
        pass


class MockUpstream:
    """Runs in a background thread; `url` while started."""

    def __init__(self) -> None:
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        self.server.requests = []  # type: ignore[attr-defined]
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    @property
    def requests(self) -> list:
        return self.server.requests  # type: ignore[attr-defined]

    def stop(self) -> None:
        self.server.shutdown()
        self.server.server_close()
