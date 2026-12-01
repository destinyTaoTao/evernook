"""Project an authorized read transaction for both paired hosts and the local viewer."""

from datetime import UTC, date, datetime, time, timedelta
import sqlite3
from typing import Any

from .catalog import query
from .changes import checkpoint, query_changes
from .models import MemoryFailure
from .runs import query_runs


def browse(db: sqlite3.Connection, ceiling: int, jobs: bool, request: dict[str, Any]) -> dict[str, Any]:
    args = request.copy()
    resource = args.pop("resource", None)
    if not isinstance(resource, str) or {"db", "ceiling", "jobs", "request"} & args.keys():
        raise MemoryFailure("invalid_arguments")
    if resource == "runs" and not jobs:
        raise MemoryFailure("permission_denied")
    if "day" in args:
        if resource != "evidence" or {"since", "until"} & args.keys():
            raise MemoryFailure("invalid_arguments")
        try:
            day = date.fromisoformat(args.pop("day"))
            args["since"] = datetime.combine(day, time.min).astimezone(UTC).isoformat()
            end = datetime.combine(day + timedelta(days=1), time.min).astimezone(UTC)
            args["until"] = (end - timedelta(microseconds=1)).isoformat()
        except (TypeError, ValueError, OverflowError, OSError):
            raise MemoryFailure("invalid_timestamp") from None
    try:
        if resource == "changes":
            return query_changes(db, ceiling, **args)
        stamp = checkpoint(db, ceiling)
        page = query_runs(db, ceiling, **args) if resource == "runs" else query(db, ceiling, resource, **args)
    except TypeError:
        raise MemoryFailure("invalid_arguments") from None
    return {**page, "checkpoint": stamp}
