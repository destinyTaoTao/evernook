"""Local-only starter. Owner actions stay in the terminal, never in the viewer."""

from collections.abc import Iterator
from contextlib import contextmanager
from datetime import datetime
from http.server import ThreadingHTTPServer
from io import TextIOWrapper
from pathlib import Path
import re
import secrets
import sqlite3
import sys
from threading import Thread
from typing import Any
import webbrowser

from .agent_capture import Agent
from .catalog import query
from .connections import connect
from .ledger import Ledger
from .memory import Memory
from .models import MemoryFailure, Privacy, terminal_value
from .providers import ModelRouter
from .service import host
from .watch import viewer_server


@contextmanager
def _running(server: ThreadingHTTPServer) -> Iterator[None]:
    thread = Thread(target=server.serve_forever, args=(0.1,), daemon=True)
    thread.start()
    try:
        yield
    finally:
        server.shutdown()
        thread.join()


def _open(url: str, open_browser: bool) -> None:
    if not open_browser or not webbrowser.open(url):
        print("请在本机浏览器打开此临时链接，勿转发。\n" + url, flush=True)


def _connect(ledger: Ledger, port: int) -> None:
    hosts = {"1": "codex", "2": "claude", "3": "opencode", "4": "dsh", "5": "generic"}
    selected = input("1  Codex   2  Claude Code   3  OpenCode   4  dsh   5  通用   回车取消 > ").strip()
    if selected not in hosts:
        return
    host_name = hosts[selected]
    print("MCP 始终只读。启用采集后，Normal 可对外召回，Private 仅供本机授权查看。")
    modes = {"": None, "1": "normal", "2": "private"}
    mode = input("新入口直接回车只读，或输入 1 采集 Normal、2 采集 Private > ").strip()
    if mode not in modes:
        return
    name = input(f"入口名，回车使用 {host_name}。已有同名配置会保留原权限 > ").strip()
    profile = connect(ledger, host_name, name or None, port, modes[mode])
    print("配置目录", profile["profile"])
    print("采集", "已关闭" if profile["capture"] == "off" else profile["capture"].title())
    print("仅将这些配置片段合入专用宿主", "、".join(profile["files"]))
    print("未修改宿主配置。不要分享 .token 文件或整个目录。")
    if profile["capture"] != "off":
        print({"codex": "在 Codex 的 /hooks 中核对并信任生成的钩子。",
               "claude": "在可信试用会话中用 --settings 载入生成的钩子。",
               "dsh": "用 agent-sync 指定单份 dsh v4 日志。"
               }.get(host_name, "完成一轮对话后由宿主通过 agent-submit 主动提交。"))


def profiles(ledger: Ledger, port: int, *, flush: bool, automatic: bool = False) -> list[dict[str, Any]]:
    # Only inspect connectors provisioned below this ledger. Never follow host paths.
    results: list[dict[str, Any]] = []
    for folder in sorted(ledger.root.glob("agent-*")):
        if (not re.fullmatch(r"agent-[a-z0-9][a-z0-9_-]{0,47}", folder.name)
                or not folder.is_dir() or folder.is_symlink() or folder.is_junction()):
            continue
        if automatic and not (folder / "outbox.sqlite3").is_file():
            continue
        row: dict[str, Any] = {"entry": folder.name.removeprefix("agent-")}
        results.append(row)
        try:
            agent = Agent(folder)
            if agent.port != port:
                row["error"] = "port_mismatch"
                continue
            if flush and agent.writer:
                row.update(agent.flush())
            if not automatic:
                row.update(agent.status())
        except MemoryFailure as exc:
            row["error"] = str(exc)
        except (OSError, ValueError, sqlite3.Error):
            row["error"] = "invalid_agent_profile"
    return results


def _profiles(ledger: Ledger, port: int, *, automatic: bool) -> None:
    rows = profiles(ledger, port, flush=True, automatic=automatic)
    for row in rows:
        name = row["entry"]
        if row.get("error") == "port_mismatch":
            print(name, "配对端口与本次启动端口不同，已跳过。")
        elif "error" in row:
            print(name, "接入异常", row["error"])
        else:
            if row.get("delivered") or row.get("source_deleted") or row.get("source_conflict"):
                print(name, "已送达", row["delivered"], "已删除", row["source_deleted"], "来源冲突", row["source_conflict"])
            if not automatic:
                read = "可用" if row["recall"] == "ok" else "异常 " + row["recall"]
                write = "可用" if row["writer"] == "ok" else "异常 " + row["writer"]
                mode = f"{row['capture'].title()} 采集{write}" if row["writer"] != "off" else "未开启采集"
                print(f"{name}  召回{read} · {mode} · 待答 {row['pending']} · 待发 {row['ready']}")
    if not automatic and not rows:
        print("还没有配对。选择 2 生成宿主配置。")


def _originals(ledger: Ledger, *, hide: bool) -> None:
    if not sys.stdin.isatty() or not sys.stdout.isatty():
        raise MemoryFailure("trusted_terminal_required")
    print("本机核对包含 Private 原话，请注意屏幕隐私。")
    text = input("原话的完整记录 ID，回车取消 > " if hide else "正文关键词，回车取消 > ").strip()
    if not text:
        return
    with ledger.transaction() as db:
        if hide:
            rows = [query(db, 1, "evidence_detail", id=text)]
            partner = ledger.turn_partner(db, text)
            if partner:
                rows.append(query(db, 1, "evidence_detail", id=partner))
                print("第一条是指定原话，第二条是同轮问答的另一条。")
        else:
            page = query(db, 1, "evidence", search=text, limit=10)
            rows = page["items"]
            print("匹配", page["total"], "条，显示", len(rows), "条。")
    for row in rows:
        when = datetime.fromisoformat(row["occurred_at"]).astimezone().strftime("%Y-%m-%d %H:%M")
        print(row["id"], Privacy(row["privacy"]).name, row["entry"], row["role"], when)
        print(terminal_value(row["text"]))
    if not hide:
        return
    print("隐藏会同时停用引用该原话的记忆，保留原始记录。外部已经读取的副本不受影响。")
    option = "，hide-turn 隐藏整轮" if len(rows) == 2 else ""
    action = input(f"hide 仅隐藏指定原话{option}，回车取消 > ").strip()
    if action == "hide":
        ledger.hide(text)
        print("已隐藏指定原话。")
    elif action == "hide-turn" and len(rows) == 2:
        ledger.hide_turn(text, rows[1]["id"])
        print("已隐藏整轮问答。")


def _menu(ledger: Ledger, port: int, url: str, open_browser: bool) -> None:
    memory = Memory(ledger)
    print(f"忆栖 EverNook    本机模式    127.0.0.1:{port}")
    print("已关闭模型调用。关闭本窗口将停止本次服务。")
    _profiles(ledger, port, automatic=True)
    _open(url, open_browser)
    while True:
        try:
            choice = input("\n1  记一条    2  接入宿主    3  检查与补投    4  打开观察台\n"
                           "5  本机查找  6  隐藏原话    P  私密手记      0  退出\n请选择 > ").strip().lower()
            if choice == "0":
                return
            if choice == "2":
                _connect(ledger, port)
            elif choice == "3":
                _profiles(ledger, port, automatic=False)
            elif choice == "4":
                _open(url, open_browser)
            elif choice in {"5", "6"}:
                _originals(ledger, hide=choice == "6")
            elif choice in {"1", "p"}:
                private = choice == "p"
                print("Private  仅供本机授权查看，普通观察台不可见。" if private else
                      "Normal  观察台可见，已配对的宿主可按授权召回。请勿输入凭据。")
                text = input("输入一条手记，直接回车取消 > ")
                if text.strip():
                    result = memory.note(text, privacy=Privacy.PRIVATE if private else Privacy.NORMAL)
                    print("已保存。原话 ID", result["id"])
        except (EOFError, KeyboardInterrupt):
            return
        except MemoryFailure as failure:
            print("操作未完成。", failure)
        except (OSError, sqlite3.Error):
            print("本机文件或服务不可用，请检查目录权限和磁盘空间。")


@contextmanager
def session(root: Path, port: int, *, desktop: bool) -> Iterator[tuple[Ledger, int, str]]:
    if not 0 <= port <= 65535:
        raise MemoryFailure("invalid_port")
    ledger = Ledger(root) if root.exists() else Ledger.create(root)
    access = secrets.token_urlsafe(32)
    with host(ledger, port, ModelRouter()) as rpc, viewer_server(ledger, access, local_mode=True, desktop=desktop) as viewer:
        with _running(rpc), _running(viewer):
            yield ledger, rpc.server_port, f"http://127.0.0.1:{viewer.server_port}/#{access}"


def launch(root: Path, port: int, *, open_browser: bool) -> None:
    for stream in (sys.stdin, sys.stdout):
        if isinstance(stream, TextIOWrapper) and not stream.isatty():
            stream.reconfigure(encoding="utf-8")
    with session(root, port, desktop=False) as (ledger, bound, url):
        _menu(ledger, bound, url, open_browser)
