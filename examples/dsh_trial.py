"""Windows entry points for a dedicated rc6 dsh Web trial, using the installed wheel."""

import argparse
import json
import msvcrt
import os
from pathlib import Path
import socket
import subprocess
import sys
import time

from evernook import Ledger, MemoryFailure, Privacy
from evernook.dsh_sync import sync_session
from evernook.platform.paths import provision_private_directory, verify_private_directory
from evernook.service import Client


def setup(root: Path) -> None:
    memory = root / "memory"
    ledger = Ledger(memory) if memory.exists() else Ledger.create(memory)
    host = root / "trial-host"
    if not host.exists():
        provision_private_directory(host)
    verify_private_directory(host)
    (host / "workspace").mkdir(exist_ok=True)
    for scope in ("capture", "recall"):
        token_file = memory / f"trial-web-{scope}.token"
        verify_private_directory(memory, extra_files=(token_file,))
        with token_file.open("a+", encoding="ascii") as output:
            output.seek(0)
            msvcrt.locking(output.fileno(), msvcrt.LK_NBLCK, 1)
            if not output.read():
                output.write(ledger.pair(f"trial-web-{scope}", {scope}))
                output.flush()
                os.fsync(output.fileno())


def chat(root: Path, port: int, entry: Path, *, no_open: bool) -> int:
    if not entry.is_file():
        raise MemoryFailure("dsh_entry_unavailable")
    memory, host = root / "memory", root / "trial-host"
    read_token = memory / "trial-web-recall.token"
    verify_private_directory(memory, extra_files=(read_token,))
    verify_private_directory(host)
    with socket.socket() as check:
        check.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        check.bind(("127.0.0.1", port))
    exe = Path(sys.executable).with_name("evernook.exe")
    guard = Path(__file__).with_name("dsh_trial_guard.mjs").resolve(strict=True)
    patch = host / "recall.json"
    patch.write_text(json.dumps([{"insert": [
        {"id": "trial-text-tools", "name": guard.as_posix()},
        {"id": "evernook-recall", "name": "@deepseek-ai/dsh-mcp-client",
         "config": {"serverName": "evernook", "transport": "stdio", "command": str(exe),
                    "args": ["mcp", "--compact", "--port", str(port), "--token-file", str(read_token)]}},
    ]}]), encoding="utf-8")
    env = {k: os.environ[k] for k in (
        "PATH", "SystemRoot", "WINDIR", "ComSpec", "PATHEXT", "TEMP", "TMP", "APPDATA",
        "LOCALAPPDATA", "USERPROFILE", "DEEPSEEK_API_KEY", "DEEPSEEK_BASE_URL",
    ) if k in os.environ}
    env["DSH_HOME"] = str(host / "dsh")
    reader = Client(port, read_token.read_text(encoding="ascii").strip())
    with subprocess.Popen([sys.executable, "-m", "evernook.cli", "serve", str(memory),
                           "--port", str(port)]) as service:
        try:
            for _ in range(50):
                if service.poll() is not None:
                    raise MemoryFailure("trial_service_failed")
                try:
                    reader.call("context", query="", budget=512, egress=True)
                    break
                except MemoryFailure as error:
                    if str(error) != "service_unavailable":
                        raise
                    time.sleep(0.1)
            else:
                raise MemoryFailure("trial_service_unavailable")
            print("在浏览器聊天；需要保存对话时打开 Capture-Session.cmd。Ctrl+C 停止本次 Web 与记忆服务。", flush=True)
            command = ["node", str(entry), "--profile", "web", "--patch", str(patch),
                       "--host", "127.0.0.1", "--port", "0"]
            if no_open:
                command.append("--no-open")
            return subprocess.call(command, cwd=host / "workspace", env=env)
        finally:
            if service.poll() is None:
                service.terminate()


def capture(root: Path, port: int) -> None:
    memory, host = root / "memory", root / "trial-host"
    token = memory / "trial-web-capture.token"
    verify_private_directory(memory, extra_files=(token,))
    verify_private_directory(host)
    sessions = host / "dsh" / "sessions"
    if sessions.resolve() != sessions:
        raise MemoryFailure("unsafe_trial_sessions_path")
    logs = sorted((p for p in sessions.glob("*/*/session.v4.jsonl*")
                   if p.name in {"session.v4.jsonl", "session.v4.jsonl.zstd"}
                   and p.resolve() == p and p.is_file()),
                  key=lambda p: p.stat().st_mtime, reverse=True)
    if not logs:
        print("专用 dsh 会话目录中暂无日志。先在 Open-Trial.cmd 打开的浏览器内发送一条消息，再打开此入口。")
        return
    for index, path in enumerate(logs, 1):
        modified = time.strftime("%Y-%m-%d %H:%M", time.localtime(path.stat().st_mtime))
        print(f"{index}. {modified}  {path.parent.name}")
    choice = input("选择会话编号；直接回车退出：").strip()
    if not choice:
        return
    if not choice.isascii() or not choice.isdigit() or not 1 <= int(choice) <= len(logs):
        raise MemoryFailure("invalid_session_choice")
    path = logs[int(choice) - 1]
    print(f"将从第一轮开始跟读 {path.parent.name}。Normal 允许脱敏召回给云模型；Private 限制账本回读。"
          "dsh Web 当前输入仍由它配置的模型回答。")
    tier = input("输入 normal 或 private，直接回车退出：").strip().lower()
    if not tier:
        return
    if tier not in {"normal", "private"}:
        raise MemoryFailure("invalid_privacy")
    client = Client(port, token.read_text(encoding="ascii").strip())
    client.call("capture.receipt", session="trial-readiness", source="check")
    print(f"正在跟读 {path.parent.name} ({tier})。Ctrl+C 停止；重启时选择原会话和原级别即可补读。", flush=True)
    sync_session(client, path, Privacy[tier.upper()], follow=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=("setup", "chat", "capture"))
    parser.add_argument("root", type=Path)
    parser.add_argument("--port", type=int, default=18764)
    parser.add_argument("--no-open", action="store_true", help="Print the dsh URL without launching a browser")
    parser.add_argument("--dsh-entry", type=Path, default=Path(os.environ["APPDATA"]) /
                        "npm/node_modules/@deepseek-ai/dsh/lib/bin.js")
    args = parser.parse_args()
    try:
        root = args.root.resolve(strict=True)
        if args.action == "setup":
            setup(root)
        elif args.action == "chat":
            sys.exit(chat(root, args.port, args.dsh_entry.resolve(), no_open=args.no_open))
        else:
            capture(root, args.port)
    except (OSError, MemoryFailure) as exc:
        sys.exit(str(exc))
    except (KeyboardInterrupt, EOFError):
        sys.exit(0)
