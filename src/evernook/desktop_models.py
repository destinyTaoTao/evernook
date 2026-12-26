"""Optional owner-configured consolidation. Desktop RPC and the viewer keep their own empty router."""

from dataclasses import dataclass, field
from datetime import datetime
from http.client import HTTPException
import json
import os
from pathlib import Path
import re
import sqlite3
import stat
from tempfile import NamedTemporaryFile
from threading import Event, Lock, Thread
from types import TracebackType
from typing import Any, Self

from . import dream_schedule, runs
from .ledger import Ledger
from .meditation import Meditation
from .models import MemoryFailure, encode, timestamp
from .platform.paths import verify_private_directory
from .providers import ModelRouter, Provider
from .safety import credential_signal


def _disabled(at: str) -> dict[str, Any]:
    return {"mode": "off", "base_url": "", "model": "", "key_env": "", "micro": False,
            "dream": False, "at": at, "consent": False}


@dataclass(frozen=True)
class _DesktopProvider(Provider):
    revoked: Event = field(default_factory=Event)


class _DesktopRouter(ModelRouter):
    """A claimed job may still be preparing its page when the owner changes providers."""

    def __init__(self, provider: _DesktopProvider, tasks: frozenset[str]):
        self.revoked = provider.revoked
        route = "remote" if provider.remote else "local"
        super().__init__({task: {route: provider} for task in tasks},
                         remote_tasks=tasks if provider.remote else frozenset())

    @staticmethod
    def _request(provider: Provider, method: str, payload: dict[str, Any]) -> dict[str, Any]:
        if not isinstance(provider, _DesktopProvider) or provider.revoked.is_set():
            raise MemoryFailure("provider_unconfigured")
        try:
            return ModelRouter._request(provider, method, payload)
        except MemoryFailure:
            raise
        except (HTTPException, EOFError, RecursionError, ValueError):
            # Malformed HTTP headers and nonstandard payloads must release the job lease
            # via Meditation's normal retry path, without echoing response content.
            raise MemoryFailure("invalid_model_response") from None


def _validate(settings: object) -> tuple[dict[str, Any], _DesktopRouter | None]:
    if (not isinstance(settings, dict) or set(settings) != _disabled("").keys()
            or any(type(settings[k]) is not bool for k in ("micro", "dream", "consent"))
            or any(not isinstance(settings[k], str) for k in ("mode", "base_url", "model", "key_env", "at"))
            or settings["mode"] not in ("off", "local", "remote")):
        raise MemoryFailure("invalid_provider_config")
    at = settings["at"]
    if not re.fullmatch(r"(?:[01][0-9]|2[0-3]):[0-5][0-9]", at):
        raise MemoryFailure("invalid_dream_time")
    if settings["mode"] == "off":
        return _disabled(at), None
    remote = settings["mode"] == "remote"
    if remote and not settings["consent"]:
        raise MemoryFailure("remote_consent_required")
    tasks = frozenset(task for task in ("micro", "dream") if settings[task])
    if not tasks:
        raise MemoryFailure("model_task_required")
    url, model, key_env = settings["base_url"], settings["model"], settings["key_env"]
    if (not re.fullmatch(r"https?://[a-zA-Z0-9.\[\]:_-]+(?:/[a-zA-Z0-9._~/-]*)?", url)
            or not model.isprintable() or any(credential_signal(v) for v in (url, model, key_env))):
        raise MemoryFailure("invalid_provider_config")
    try:
        router = _DesktopRouter(_DesktopProvider(url, model, remote=remote, key_env=key_env or None), tasks)
    except MemoryFailure as exc:
        if str(exc) in {"remote_https_required", "local_loopback_required"}:
            raise
        raise MemoryFailure("invalid_provider_config") from None
    return {**settings, "consent": remote}, router


def _verify(path: Path) -> None:
    try:
        info = path.lstat()
    except FileNotFoundError:
        pass
    else:
        if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
                or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise MemoryFailure("unsafe_runtime_permissions")
    verify_private_directory(path.parent, extra_files=(path,))


def _save(ledger: Ledger, path: Path, settings: dict[str, Any]) -> None:
    _verify(path)
    scratch = NamedTemporaryFile(dir=path.parent, delete=False)
    temporary = Path(scratch.name)
    try:
        with scratch:
            scratch.write(encode(settings).encode())
            scratch.flush()
            os.fsync(scratch.fileno())
        _verify(temporary)
        if settings["dream"]:
            # A failed file replacement must not re-arm a different daily schedule.
            with ledger.transaction(write=True) as db:
                dream_schedule.set_time_in_transaction(db, settings["at"], datetime.now().astimezone())
                temporary.replace(path)
        else:
            temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


class DesktopModels:
    """One worker per desktop session. Never hold the command lock across a model call."""

    def __init__(self, ledger: Ledger):
        self._ledger = ledger
        self._path = ledger.root / "desktop-models.json"
        self._lock = Lock()
        self._wake = Event()
        self._thread = Thread(target=self._work, name="evernook-desktop-models", daemon=True)
        self._stopped = self._manual = self._running = False
        self._error: str | None = None
        self._router: _DesktopRouter | None = None
        self._worker: Meditation | None = None
        ledger.ensure_tables(dream_schedule.TABLE)
        with ledger.transaction() as db:
            self._config = _disabled(dream_schedule.read(db)[0] or dream_schedule.DEFAULT_AT)

    def __enter__(self) -> Self:
        try:
            _verify(self._path)
            with self._path.open("rb") as stream:
                raw = stream.read(8193)
            if len(raw) > 8192:
                raise MemoryFailure("invalid_provider_config")
            self._configure(json.loads(raw), save=False)
        except FileNotFoundError:
            pass
        except (ValueError, OSError, RecursionError):
            # Never fall back to another config or echo a malformed file to the UI.
            self._error = "invalid_provider_config"
        self._thread.start()
        return self

    def __exit__(self, exc_type: type[BaseException] | None, exc: BaseException | None,
                 traceback: TracebackType | None) -> None:
        with self._lock:
            self._stopped = True
            if self._router:
                self._router.revoked.set()
            self._wake.set()
        self._thread.join(timeout=1)

    def _configure(self, settings: object, *, save: bool) -> None:
        config, router = _validate(settings)
        worker = Meditation(self._ledger, router) if router else None
        if save:
            _save(self._ledger, self._path, config)
        if self._router:
            self._router.revoked.set()
        self._config, self._router, self._worker = config, router, worker
        self._manual = False
        self._error = None
        self._wake.set()

    def command(self, data: dict[str, Any]) -> dict[str, Any]:
        with self._lock:
            if self._stopped:
                raise MemoryFailure("models_disabled")
            if data.get("op") == "configure":
                self._configure({k: v for k, v in data.items() if k != "op"}, save=True)
            elif data == {"op": "organize"}:
                if self._worker is None:
                    raise MemoryFailure("models_disabled")
                self._manual = True
                self._wake.set()
            elif data != {"op": "model_status"}:
                raise MemoryFailure("invalid_request")
            config = self._config.copy()
            config.pop("consent")
            with self._ledger.transaction() as db:
                if config["dream"]:
                    config["at"] = dream_schedule.read(db)[0] or config["at"]
                return {"config": config, **Meditation.job_status(db),
                        "running": self._running or self._manual, "error": self._error}

    def _due(self, router: _DesktopRouter) -> str | None:
        # Automatic run_due only filters out disabled dreams. Filter both kinds here
        # so a dream-only configuration never leases or defers a micro job.
        now = timestamp()
        with self._ledger.transaction() as db:
            dream = "dream" in router.providers and dream_schedule.read(db)[0] is not None
            row = db.execute("""SELECT id FROM jobs WHERE finished IS NULL AND due<=?1
                AND (retry IS NULL OR retry<=?1) AND (lease_until IS NULL OR lease_until<=?1)
                AND ((kind='micro' AND ?2) OR (kind='dream' AND ?3)) ORDER BY due,id LIMIT 1""",
                (now, "micro" in router.providers, dream)).fetchone()
            return str(row[0]) if row else None

    def _work(self) -> None:
        while True:
            self._wake.wait(5 if self._worker else None)
            with self._lock:
                if self._stopped:
                    return
                self._wake.clear()
                worker, router = self._worker, self._router
                if not worker or not router:
                    continue
                manual, self._manual = self._manual, False
                self._running = manual
            try:
                if "dream" in router.providers:
                    if manual:
                        worker.run_dream()
                    else:
                        worker.queue_daily(scheduled=True)
                job = self._due(router)
                with self._lock:
                    if router.revoked.is_set():
                        continue
                    self._running = job is not None
                if job:
                    worker.run_due(automatic=True, job_id=job)
                with self._lock:
                    if (job or manual) and router is self._router:
                        self._error = None
            except (ValueError, OSError, sqlite3.Error, RuntimeError, HTTPException) as exc:
                with self._lock:
                    if router is self._router:
                        self._error = runs.safe_error(str(exc))
            finally:
                with self._lock:
                    self._running = False
