"""Optional local Maneki v2 presentation of a newly saved Normal assistant reply."""

import hashlib
import hmac
from http.client import HTTPConnection, HTTPException, HTTPResponse
import json
from pathlib import Path
import re
import secrets
from typing import Any
import unicodedata

from .models import MemoryFailure, encode
from .providers import redact_for_egress
from .service import Client


def capture_for_display(client: Client, enabled: bool, **event: Any) -> Any:
    if enabled:
        try:
            return client.call("capture", receipt_details=True, **event)
        except MemoryFailure as exc:
            if str(exc) != "invalid_arguments":
                raise
            # Older servers still capture; their receipt cannot authorize presentation.
    return client.call("capture", **event)


def normal_receipt(value: object, *, fresh: bool = False) -> bool:
    return (isinstance(value, dict) and isinstance(value.get("id"), str)
            and re.fullmatch("[0-9a-f]{32}", value["id"]) is not None
            and value.get("saved") is True and value.get("normal_visible") is True
            and type(value.get("created")) is bool and (not fresh or value["created"] is True))


def _json(response: HTTPResponse) -> dict[str, Any]:
    data = response.read(4097)
    if len(data) > 4096 or not isinstance(value := json.loads(data), dict):
        raise ValueError("invalid_maneki_response")
    return value


def say(token_file: Path, answer: str) -> bool:
    """Return Runtime acceptance. Never reconnect, retry, or propagate a display failure."""
    connection: HTTPConnection | None = None
    try:
        text = redact_for_egress(answer)
        text = " ".join("".join(c if c.isprintable() and unicodedata.category(c) != "Cf" else " "
                                for c in text).split())
        # Runtime uses JavaScript string length (UTF-16 code units).
        raw = text.encode("utf-16-le")
        if len(raw) > 320:
            text = raw[:318].decode("utf-16-le", errors="ignore").rstrip() + "…"
        if token_file.drive.startswith("\\\\"):
            return False
        path = token_file.resolve(strict=True)
        if not text or path.name.lower() == "root-token" or not path.is_file():
            return False
        with path.open("rb") as stream:
            data = stream.read(4097)
        if len(data) > 4096 or not isinstance(cred := json.loads(data), dict) or cred.get("scopes") != ["express"]:
            return False
        instance, client, token = cred["instanceId"], cred["clientId"], cred["token"]
        endpoint = re.fullmatch(r"http://127\.0\.0\.1:([1-9][0-9]{0,4})/?",
                                cred.get("baseUrl", "http://127.0.0.1:18100"))
        if (not endpoint or not re.fullmatch(r"rt-[A-Za-z0-9_-]{12}", instance)
                or not re.fullmatch(r"client-[0-9a-f]{12}", client) or not re.fullmatch(r"[A-Za-z0-9_-]{32,}", token)):
            return False
        port = int(endpoint[1])
        if port > 65535:
            return False
        connection = HTTPConnection("127.0.0.1", port, timeout=1)
        connection.connect()
        connection.auto_open = 0  # Bind the bearer and answer to the socket that proved its identity.
        sock = connection.sock
        challenge = secrets.token_urlsafe(32)
        connection.request("GET", "/v1/health", headers={"x-maneki-client-id": client, "x-maneki-challenge": challenge})
        response = connection.getresponse()
        if response.status != 200:
            return False
        health = _json(response)
        message = encode(["maneki-client-proof-v2", client, challenge, instance, port]).encode()
        expected = hmac.digest(hashlib.sha256(token.encode()).digest(), message, "sha256").hex()
        if (connection.sock is not sock or health.get("status") != "ok" or health.get("protocolVersion") != 2
                or health.get("instanceId") != instance or not hmac.compare_digest(expected, health.get("clientProof", ""))):
            return False
        connection.request("POST", "/v1/expressions/say", body=encode({"text": text}).encode(),
                           headers={"authorization": f"Bearer {token}", "content-type": "application/json"})
        response = connection.getresponse()
        return response.status == 202 and _json(response).get("accepted") is True
    except (OSError, ValueError, TypeError, KeyError, RecursionError, HTTPException):
        return False
    finally:
        if connection is not None:
            connection.close()
