"""Trusted commands for local operation and host integration."""

import argparse
from datetime import datetime
from getpass import getpass
import json
import os
from pathlib import Path
import sqlite3
import sys
from typing import Any

from .backup import backup, restore
from . import dream_schedule
from .ledger import Ledger, SCOPES
from .meditation import Meditation
from .memory import Memory
from .models import MemoryFailure, Privacy, encode, terminal_value as _terminal_value
from .providers import ModelRouter
from .service import Client, serve
from .vector import VectorSearch


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="evernook")
    commands = parser.add_subparsers(dest="command", required=True)
    local = commands.add_parser("local", help="Start a local-only service, read-only viewer and terminal menu")
    local.add_argument("root", type=Path)
    local.add_argument("--port", type=int, default=18765)
    local.add_argument("--no-open", action="store_true", help="Print the temporary viewing link without opening it")
    desktop = commands.add_parser("desktop", help="Run local services for the desktop process over private pipes")
    desktop.add_argument("root", type=Path)
    desktop.add_argument("--port", type=int, default=18765)
    note = commands.add_parser("note", help="Save a verbatim note from UTF-8 stdin on this computer")
    note.add_argument("root", type=Path)
    note.add_argument("--id", help="Stable source ID for safe retries")
    note.add_argument("--topic", default="共同经历")
    note.add_argument("--privacy", choices=("normal", "private"), default="normal")
    connect = commands.add_parser("connect", help="Prepare an isolated host profile and configuration snippets")
    connect.add_argument("root", type=Path)
    connect.add_argument("host", choices=("codex", "claude", "opencode", "dsh", "generic"))
    connect.add_argument("--port", type=int, default=8764)
    connect.add_argument("--capture", choices=("normal", "private"), help="Opt into storing completed text turns")
    connect.add_argument("--name", help="Optional distinct entry for another host or workspace")
    for operation in ("agent-hook", "agent-status", "agent-submit", "agent-flush", "agent-sync"):
        cmd = commands.add_parser(operation)
        cmd.add_argument("profile", type=Path)
        if operation == "agent-sync":
            cmd.add_argument("log", type=Path, help="One explicitly selected dsh v4 session log")
            cmd.add_argument("--follow", action="store_true")
    for name in ("init", "pair", "review", "inbox", "vault-init", "vault-reveal", "hide", "purge", "export", "import",
                 "run-jobs", "backfill-long", "ann-rebuild", "status", "backup", "restore", "serve", "watch"):
        sub = commands.add_parser(name)
        sub.add_argument("root", type=Path)
        if name == "watch":
            sub.add_argument("--jobs", action="store_true", help="Include aggregate diagnostics for all job partitions")
        elif name in {"backup", "restore"}:
            sub.add_argument("snapshot", type=Path)
        elif name == "pair":
            sub.add_argument("entry")
            sub.add_argument("scopes", choices=sorted(SCOPES), nargs="+")
        elif name in {"vault-reveal", "hide", "purge", "review", "backfill-long"}:
            sub.add_argument("id")
            if name == "purge":
                sub.add_argument("--confirm", required=True)
        elif name == "import":
            sub.add_argument("view", choices=("SOUL", "USER"))
        elif name in {"serve", "run-jobs", "ann-rebuild"}:
            sub.add_argument("--models", type=Path, required=name == "ann-rebuild")
            if name == "serve":
                sub.add_argument("--port", type=int, default=8764)
            elif name == "run-jobs":
                sub.add_argument("--daily", action="store_true")
            else:
                sub.add_argument("--private", action="store_true")
    schedule = commands.add_parser("dream-schedule", help="Show or change the ledger's local daily schedule")
    schedule.add_argument("root", type=Path)
    setting = schedule.add_mutually_exclusive_group()
    setting.add_argument("--at", metavar="HH:MM")
    setting.add_argument("--off", action="store_true")
    dream = commands.add_parser("run-dream", help="Queue today's dream and process one eligible dream")
    dream.add_argument("root", type=Path)
    dream.add_argument("--models", type=Path)
    dsh = commands.add_parser("dsh-turn")
    dsh.add_argument("--dsh-entry", type=Path, required=True)
    dsh.add_argument("--port", type=int, default=8764)
    dsh.add_argument("--no-recall", action="store_true")
    dsh.add_argument("session")
    dsh.add_argument("turn")
    sync = commands.add_parser("dsh-sync", help="Capture completed text turns from one dsh v4 session log")
    sync.add_argument("log", type=Path)
    sync.add_argument("--privacy", choices=("normal", "private"), required=True)
    sync.add_argument("--port", type=int, default=8764)
    sync.add_argument("--follow", action="store_true", help="Keep reading appended turns until interrupted")
    for host in (dsh, sync):
        host.add_argument("--maneki-token-file", type=Path, help="Show new Normal replies via a Maneki express-only pairing")
    rpc = commands.add_parser("rpc")
    rpc.add_argument("operation")
    rpc.add_argument("--port", type=int, default=8764)
    mcp = commands.add_parser("mcp")
    mcp.add_argument("--port", type=int, default=8764)
    mcp.add_argument("--compact", action="store_true", help="Use turn-local source labels for model input")
    mcp.add_argument("--matched-profiles", action="store_true", help="Return only query-matched profiles in general recall")
    mcp.add_argument("--token-file", type=Path, help="Read the paired token from a trusted local file")
    return parser


def _token() -> str:
    token = os.environ.get("EVERNOOK_TOKEN")
    if not token:
        raise MemoryFailure("token_required")
    return token


def _inbox(memory: Memory) -> dict[str, int]:
    counts = {"approved": 0, "rejected": 0, "skipped": 0, "unavailable": 0}
    for key in memory.owner_pending_ids():
        try:
            proposal = memory.owner_proposal(key)
            print(f"\n提案 {key} [{proposal['kind']} / {proposal['slot']} / {proposal['action']}]")
            print("建议：", _terminal_value(proposal["text"]))
            print("隐私：", Privacy(proposal["privacy"]).name, " 生效：", proposal["valid_at"])
            if proposal["expires_at"]:
                print("到期：", proposal["expires_at"])
            for original in proposal["originals"]:
                print(f"原话 ({original['role']}, {original['occurred_at']})：", _terminal_value(original["text"]))
            while True:
                try:
                    answer = input("同意 y / 拒绝 n / 跳过 Enter 或 s / 退出 q：").strip().lower()
                except EOFError:
                    return counts
                if answer in {"", "s", "q", "y", "n"}:
                    break
            if answer == "q":
                return counts
            if answer in {"", "s"}:
                counts["skipped"] += 1
                continue
            memory.owner_decide(key, accept=answer == "y")
            counts["approved" if answer == "y" else "rejected"] += 1
        except MemoryFailure as exc:
            if str(exc) not in {"proposal_unavailable", "proposal_revision_conflict"}:
                raise
            print("提案或依据已变化，跳过本条。")
            counts["unavailable"] += 1
    return counts


def _run(args: argparse.Namespace) -> Any:
    command = args.command
    if command in ("agent-hook", "agent-status", "agent-submit", "agent-flush", "agent-sync"):
        from .agent_capture import Agent
        agent = Agent(args.profile.absolute())
        if command == "agent-status":
            return agent.status()
        if command == "agent-flush":
            return agent.flush()
        if command == "agent-sync":
            from .dsh_sync import sync_session
            if agent.host != "dsh":
                raise MemoryFailure("unsupported_hook")
            if not agent.writer:
                raise MemoryFailure("capture_not_enabled")
            return sync_session(agent.writer, args.log, Privacy[agent.capture.upper()], follow=args.follow)
        raw = sys.stdin.buffer.read(524289)
        if len(raw) > 524288:
            raise MemoryFailure("invalid_request")
        data = json.loads(raw)
        if not isinstance(data, dict):
            raise MemoryFailure("invalid_request")
        return agent.hook(data) if command == "agent-hook" else agent.submit(data)
    if command == "dsh-sync":
        from .dsh_sync import sync_session
        return sync_session(Client(args.port, _token()), args.log, Privacy[args.privacy.upper()], follow=args.follow,
                            maneki_token_file=args.maneki_token_file)
    if command == "dsh-turn":
        from .dsh import run_headless, run_turn
        question = sys.stdin.buffer.read(4097).decode("utf-8")
        entry = args.dsh_entry.absolute()
        return run_turn(Client(args.port, _token()), args.session, args.turn, question,
                        lambda prompt: run_headless(entry, prompt), recall=not args.no_recall,
                        maneki_token_file=args.maneki_token_file)
    if command == "rpc":
        body = sys.stdin.buffer.read(524289)
        if len(body) > 524288:
            raise MemoryFailure("invalid_request")
        payload = json.loads(body or "{}")
        if not isinstance(payload, dict):
            raise MemoryFailure("invalid_request")
        return Client(args.port, _token()).call(args.operation, **payload)
    if command == "mcp":
        from .mcp_server import serve_stdio
        if sys.platform == "darwin" and args.token_file:
            from .platform.paths import external, verify_private_directory
            path = args.token_file.absolute()
            verify_private_directory(external(path.parent), extra_files=(path,))
        token = args.token_file.read_text(encoding="utf-8-sig").strip() if args.token_file else _token()
        serve_stdio(args.port, token, compact=args.compact, matched_profiles=args.matched_profiles)
        return None
    root: Path = args.root.absolute()
    if command == "desktop":
        from .desktop import run
        run(root, args.port)
        return None
    if command == "local":
        from .local import launch
        launch(root, args.port, open_browser=not args.no_open)
        return None
    if command == "init":
        ledger = Ledger.create(root)
        return {"root": str(ledger.root)}
    if command in {"backup", "restore"}:
        if not sys.stdin.isatty() or not sys.stdout.isatty():
            raise MemoryFailure("trusted_terminal_required")
        password = getpass("Snapshot passphrase: ")
        snapshot = args.snapshot.absolute()
        if command == "backup":
            if password != getpass("Repeat passphrase: "):
                raise MemoryFailure("passphrase_mismatch")
            backup(Ledger(root), snapshot, password)
            return {"snapshot": str(snapshot)}
        return {"root": str(restore(snapshot, root, password).root)}
    if command == "serve":
        serve(root, args.port, args.models)
        return None
    ledger = Ledger(root)
    if command == "note":
        body = sys.stdin.buffer.read(4099).decode("utf-8")
        text = body.removesuffix("\r\n") if body.endswith("\r\n") else body.removesuffix("\n")
        return Memory(ledger).note(text, source=args.id, topic=args.topic, privacy=Privacy[args.privacy.upper()])
    if command == "connect":
        from .connections import connect
        return connect(ledger, args.host, args.name, args.port, args.capture)
    if command == "watch":
        from .watch import watch
        watch(ledger, jobs=args.jobs)
        return None
    if command == "pair":
        token = ledger.pair(args.entry, set(args.scopes))
        return {"entry": args.entry, "token": token}
    if command in {"vault-init", "vault-reveal"}:
        if not sys.stdin.isatty() or not sys.stdout.isatty():
            raise MemoryFailure("trusted_terminal_required")
        password = getpass("Vault passphrase: ")
        if command == "vault-init":
            if password != getpass("Repeat passphrase: "):
                raise MemoryFailure("passphrase_mismatch")
            ledger.init_vault(password)
        else:
            print(ledger.reveal(args.id, password))
        return None
    if command in {"hide", "purge"}:
        if command == "purge" and args.confirm != args.id:
            raise MemoryFailure("purge_confirmation_required")
        ledger.hide(args.id, purge=command == "purge")
        return {"id": args.id, "status": command}
    if command in {"review", "inbox"}:
        if not sys.stdin.isatty() or not sys.stdout.isatty():
            raise MemoryFailure("trusted_terminal_required")
        memory = Memory(ledger)
        if command == "inbox":
            return _inbox(memory)
        proposal = memory.owner_proposal(args.id)
        # Escape terminal control characters before presenting untrusted model text.
        print(_terminal_value(proposal))
        answer = input(f"Type 'approve {args.id}' or 'reject {args.id}': ").strip()
        if answer not in {f"approve {args.id}", f"reject {args.id}"}:
            raise MemoryFailure("confirmation_required")
        memory.owner_decide(args.id, accept=answer.startswith("approve "))
        return {"id": args.id, "status": answer.split()[0]}
    if command == "export":
        return {kind: str(path) for kind, path in Memory(ledger).export_views().items()}
    if command == "import":
        return {"id": Memory(ledger).import_view(args.view)}
    if command == "status":
        return Meditation(ledger, ModelRouter()).status()
    if command == "backfill-long":
        return {"status": Meditation(ledger, ModelRouter()).backfill_long(args.id)}
    if command == "dream-schedule":
        ledger.ensure_tables(dream_schedule.TABLE)
        if args.off or args.at is not None:
            dream_schedule.set_time(ledger, args.at, datetime.now().astimezone())
        with ledger.transaction() as db:
            at, last = dream_schedule.read(db)
        return {"enabled": at is not None, "at": at, "timezone": "local", "last_slot_day": last}
    router = ModelRouter.from_file(args.models) if args.models else ModelRouter()
    if command == "ann-rebuild":
        return {"indexed": VectorSearch(ledger, router).rebuild(Privacy.PRIVATE if args.private else Privacy.NORMAL)}
    meditation = Meditation(ledger, router)
    if command == "run-dream":
        return meditation.run_dream()
    if args.daily:
        meditation.queue_daily()
    return {"status": meditation.run_due()}


def main() -> int:
    args = _parser().parse_args()
    try:
        result = _run(args)
        if result is not None:
            sys.stdout.buffer.write(encode(result).encode("utf-8") + b"\n")
        return 0
    except MemoryFailure as failure:
        print(str(failure), file=sys.stderr)
        return 1
    except (OSError, sqlite3.Error, ValueError):
        print("local_operation_failed", file=sys.stderr)
        return 1
    except ImportError:
        print("optional_dependency_unavailable", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
