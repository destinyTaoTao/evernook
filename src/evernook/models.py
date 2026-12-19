from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from enum import IntEnum
import json
import re


class MemoryFailure(ValueError):
    pass


class Privacy(IntEnum):
    NORMAL = 0
    PRIVATE = 1
    SECRET = 2


@dataclass(frozen=True)
class Event:
    session: str
    source: str
    role: str
    text: str
    occurred_at: str | int | None = None
    privacy: Privacy = Privacy.NORMAL
    stream: bool = False
    branch: str = "main"
    proposal: str | None = None
    approve: bool | None = None


@dataclass(frozen=True)
class EvidenceRef:
    id: str
    start: int
    end: int
    quote: str


def identifier(value: str) -> str:
    if not isinstance(value, str) or not re.fullmatch(r"[A-Za-z0-9_.:-]{1,160}", value):
        raise MemoryFailure("invalid_identifier")
    return value


def bounded_text(value: str, maximum: int, *, empty: bool = False) -> str:
    if not isinstance(value, str) or (not empty and not value.strip()):
        raise MemoryFailure("invalid_text")
    try:
        size = len(value.encode("utf-8"))
    except UnicodeError:
        raise MemoryFailure("invalid_text") from None
    if size > maximum or "\0" in value:
        raise MemoryFailure("invalid_text")
    return value


def timestamp(value: str | None = None) -> str:
    try:
        moment = datetime.now(UTC) if value is None else datetime.fromisoformat(value)
        if moment.utcoffset() is None:
            raise ValueError
        return moment.astimezone(UTC).isoformat(timespec="microseconds")
    except (ValueError, TypeError, OverflowError):
        raise MemoryFailure("invalid_timestamp") from None


def capture_time(value: str | int | None) -> tuple[str | None, str | None]:
    """Return the canonical instant plus the original local calendar when the source supplied one."""
    if value is None:
        return None, None
    if isinstance(value, str):
        return timestamp(value), datetime.fromisoformat(value).isoformat()
    if type(value) is int:
        try:
            instant = datetime(1970, 1, 1, tzinfo=UTC) + timedelta(milliseconds=value)
        except OverflowError:
            raise MemoryFailure("invalid_timestamp") from None
        return instant.isoformat(timespec="microseconds"), None
    raise MemoryFailure("invalid_timestamp")


def encode(value: object) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)


def terminal_value(value: object) -> str:
    """Quote untrusted values, including terminal control and bidi characters."""
    return re.sub(r"[\x7f-\x9f\u2028-\u202e\u2066-\u2069]", lambda m: ascii(m[0])[1:-1], encode(value))
