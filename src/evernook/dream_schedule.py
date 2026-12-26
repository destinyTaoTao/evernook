"""Owner-controlled local wall-clock schedule and durable daily cursor."""

from datetime import date, datetime, timedelta
import re
import sqlite3

from .ledger import Ledger
from .models import MemoryFailure


TABLE = {"dream_schedule": """CREATE TABLE IF NOT EXISTS dream_schedule(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), at TEXT, last_day TEXT NOT NULL)"""}
DEFAULT_AT = "21:00"


def read(db: sqlite3.Connection) -> tuple[str | None, str | None]:
    row = db.execute("SELECT at,last_day FROM dream_schedule WHERE singleton=1").fetchone()
    return (row["at"], row["last_day"]) if row else (DEFAULT_AT, None)


def set_time(ledger: Ledger, at: str | None, local: datetime) -> None:
    with ledger.transaction(write=True) as db:
        set_time_in_transaction(db, at, local)


def set_time_in_transaction(db: sqlite3.Connection, at: str | None, local: datetime) -> None:
    if at is not None and not re.fullmatch(r"(?:[01][0-9]|2[0-3]):[0-5][0-9]", at):
        raise MemoryFailure("invalid_dream_time")
    old, last = read(db)
    if old == at and last is not None:
        return
    # Changing the time arms the next occurrence, including the current minute.
    day = local.date()
    if at is not None and local.strftime("%H:%M") <= at:
        day -= timedelta(days=1)
    db.execute("INSERT OR REPLACE INTO dream_schedule VALUES (1,?,?)", (at, day.isoformat()))


def latest_slot(at: str, local: datetime) -> date:
    day = local.date()
    return day if local.strftime("%H:%M") >= at else day - timedelta(days=1)


def pending(db: sqlite3.Connection, local: datetime) -> bool:
    at, last = read(db)
    return at is not None and (last is None or latest_slot(at, local).isoformat() > last)


def advance(db: sqlite3.Connection, local: datetime) -> tuple[str, datetime] | None:
    """Called inside the same write transaction that enqueues the dream."""
    at, last = read(db)
    if at is None:
        return None
    slot = latest_slot(at, local)
    if last is not None and slot.isoformat() <= last:
        return None
    db.execute("INSERT OR REPLACE INTO dream_schedule VALUES (1,?,?)", (at, slot.isoformat()))
    if last is None and slot < local.date():
        return None  # First startup before today's time arms today.
    # After extended downtime, include evidence recorded before the machine slept.
    days = 7 if last is None else max(7, (local.date() - date.fromisoformat(last)).days + 1)
    return slot.isoformat(), local - timedelta(days=days)
