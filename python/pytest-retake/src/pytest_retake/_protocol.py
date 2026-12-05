"""Client for Retake's control protocol (ADR 0006).

Uses only the standard library, with proxies disabled, so control calls never pass
through the HTTP-client patch in `_httpx` or an `HTTP_PROXY` setting.
"""

from __future__ import annotations

import json
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from typing import Any

#: Protocol versions this plugin speaks (ADR 0006 items 4-6).
SUPPORTED_VERSIONS = (1, 1)

#: Header carrying the test ID on provider requests (ADR 0006 item 10).
TEST_HEADER = "x-retake-test"

#: Extra time the plugin waits for `test/end` beyond the proxy's in-flight timeout
#: (ADR 0006 item 13).
END_MARGIN_S = 10.0


class RetakeError(Exception):
    """A control call failed or was refused."""


def encode_test_id(test_id: str) -> str:
    """The test-ID header value: UTF-8 with `%XX` for `%` and bytes outside printable
    ASCII, since header values must be ASCII. The proxy decodes it."""
    out = []
    for byte in test_id.encode("utf-8"):
        if 0x20 <= byte <= 0x7E and byte != 0x25:
            out.append(chr(byte))
        else:
            out.append(f"%{byte:02X}")
    return "".join(out)


def pick_version(theirs: tuple[int, int], ours: tuple[int, int] = SUPPORTED_VERSIONS) -> int:
    """The highest version both sides support; `RetakeError` if there is none."""
    low, high = max(theirs[0], ours[0]), min(theirs[1], ours[1])
    if low > high:
        raise RetakeError(
            f"Retake speaks control protocol v{theirs[0]}-v{theirs[1]}, this pytest-retake "
            f"speaks v{ours[0]}-v{ours[1]}; upgrade whichever is older"
        )
    return high


@dataclass
class Hello:
    retake: str
    version: int
    mode: str
    inflight_timeout_s: float


@dataclass
class EndResult:
    take: str
    result: str
    failures: list[str] = field(default_factory=list)


class Client:
    """Talks to one Retake proxy at `url` with `token`."""

    def __init__(self, url: str, token: str, timeout_s: float = 30.0) -> None:
        self.url = url.rstrip("/")
        self.token = token
        self.timeout_s = timeout_s
        self.version = SUPPORTED_VERSIONS[1]
        self._opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def _call(
        self, method: str, path: str, body: dict | None = None, timeout_s: float | None = None
    ) -> Any:
        data = None if body is None else json.dumps(body).encode("utf-8")
        request = urllib.request.Request(self.url + path, data=data, method=method)
        request.add_header("Authorization", f"Bearer {self.token}")
        if data is not None:
            request.add_header("Content-Type", "application/json")
        try:
            with self._opener.open(request, timeout=timeout_s or self.timeout_s) as response:
                return json.loads(response.read() or b"null")
        except urllib.error.HTTPError as e:
            raise RetakeError(_error_message(e)) from None
        except (urllib.error.URLError, OSError) as e:
            raise RetakeError(f"cannot reach Retake at {self.url}: {e}") from None

    def hello(self) -> Hello:
        reply = self._call("GET", "/_retake/hello")
        theirs = (int(reply["protocol"]["min"]), int(reply["protocol"]["max"]))
        self.version = pick_version(theirs)
        return Hello(
            retake=reply.get("retake", "?"),
            version=self.version,
            mode=reply.get("mode", "?"),
            inflight_timeout_s=reply.get("inflight_timeout_ms", 120_000) / 1000,
        )

    def begin(
        self, test_id: str, take_name: str | None = None, options: dict | None = None
    ) -> dict:
        body: dict[str, Any] = {"id": test_id}
        if take_name is not None:
            body["cassette_name"] = take_name
        if options:
            body["options"] = options
        return self._call("POST", f"/_retake/v{self.version}/test/begin", body)

    def end(self, test_id: str, outcome: str, timeout_s: float) -> EndResult:
        reply = self._call(
            "POST",
            f"/_retake/v{self.version}/test/end",
            {"id": test_id, "outcome": outcome},
            timeout_s=timeout_s,
        )
        return EndResult(
            take=reply.get("take", ""),
            result=reply.get("result", ""),
            failures=list(reply.get("failures", [])),
        )


def _error_message(e: urllib.error.HTTPError) -> str:
    try:
        body = json.loads(e.read())
        return f"{body['error']['message']} ({body['error']['type']}, HTTP {e.code})"
    except Exception:
        return f"HTTP {e.code} from Retake"
