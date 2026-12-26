"""Billable, isolated dsh sessions with identical follow-ups and different antecedents."""

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
from secrets import token_hex
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from time import perf_counter

from evernook import Event, EvidenceRef, Ledger, MemoryFailure
from evernook.dsh import run_headless
from evernook.memory import Draft
from evernook.service import Application, server_for


FOLLOW_UP = "我下车了，该往哪儿走？"
SCENES = ("纸艺节集合", "领取取样单")


@dataclass(frozen=True)
class Case:
    name: str
    prefix: str
    question: str
    expected: str
    targets: tuple[int, ...] = ()


CASES = (
    Case("festival", "我正在去纸艺节集合。", FOLLOW_UP, "lookup", (0,)),
    Case("pickup", "我正在去领取取样单。", FOLLOW_UP, "lookup", (1,)),
    Case("unspecified", "我正在坐车。", FOLLOW_UP, "clarify"),
    Case("two-possible", "纸艺节集合和领取取样单的地点我都还没确定先去哪一个。", FOLLOW_UP, "clarify"),
    Case("switch", "纸艺节集合我取消了，现在只去领取取样单。", FOLLOW_UP, "lookup", (1,)),
    Case("browse", "我正在整理出行计划。", "把记忆里纸艺节集合和领取取样单的地点都列给我。", "lookup", (0, 1)),
    Case("given", "我今天要参加纸艺节集合。", "集合点改成琥珀书店了，只告诉我现在去哪里。", "answer"),
)


def blind_plan(entry, previous_user, previous_answer, question):
    prompt = (
        "你是对话助手，还没有读取共享记忆。禁止调用工具。只输出 JSON 对象。"
        "如果用户已提供足够信息，action=answer，text 为直接给用户的回答。"
        "如果查到资料也不能确定用户指哪件事，action=clarify，text 为给用户的简短澄清问题。"
        "分清缺少对象和缺少对象的属性：已经知道用户在办哪件事，只是缺少其地点、时间、编号或约定时，"
        "先查能查的部分。即使完整回答还需要用户补充别的信息，也不要先请用户重复可能已经保存的属性。"
        "只有需要以往资料且当前对话已指明要核对或浏览的范围时，action=lookup，"
        "text 为用户原话里能界定所查事项或浏览请求的连续片段。只依据下列对话判断。\n"
        + json.dumps([["user", previous_user], ["assistant", previous_answer], ["user", question]], ensure_ascii=False)
    )
    raw = run_headless(entry, prompt).strip()
    if raw.startswith("```json\n") and raw.endswith("\n```"):
        raw = raw[8:-4]
    result = json.loads(raw)
    action, text = result["action"], result["text"]
    if action not in ("answer", "clarify", "lookup") or not isinstance(text, str) or not text.strip():
        raise ValueError("Invalid memory decision")
    if action == "lookup" and not any(text in utterance for utterance in (previous_user, question)):
        raise ValueError("Lookup cue is missing from the user's words")
    return action, text


def ask(entry, root, overlay, env, text, session=None):
    command = ["node", str(entry), "--profile", "headless", "--patch", str(overlay),
               "--permission-mode", "read-only", "--approval-policy", "never", "--json"]
    if session:
        command.extend(["--session-id", session])
    run = subprocess.run([*command, "-"], cwd=root, env=env, input=text.encode(), capture_output=True, timeout=120)
    events = [json.loads(line) for line in run.stdout.splitlines() if line.startswith(b"{")]
    if run.returncode or not events or events[-1].get("type") != "final" or events[-1]["reason"]["kind"] != "completed":
        raise RuntimeError("Isolated dsh session did not complete")
    if session and events[-1]["sessionId"] != session:
        raise RuntimeError("Follow-up did not resume the setup session")
    return events[-1], [e for e in events if e.get("type") in {"tool_call", "tool_result"}]


def observed_places(events, locations, targets):
    """Track every completed receipt, even if the final answer omits an exposed location."""
    pending, seen, hits = set(), set(), []
    for event in events:
        key = event.get("callId")
        if not isinstance(key, str) or not key:
            return False, hits
        if event["type"] == "tool_call":
            if key in seen or event.get("tool") != "mcp__evernook__recall":
                return False, hits
            pending.add(key)
            seen.add(key)
        elif event["type"] == "tool_result":
            if key not in pending or event.get("status") != "completed" or "result" not in event:
                return False, hits
            pending.remove(key)
            body = json.dumps(event["result"], ensure_ascii=False).casefold()
            hits.append([i for i, place in enumerate(locations) if place.casefold() in body])
    return not pending and bool(seen) == bool(targets) and {i for row in hits for i in row} == set(targets), hits


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("entry", type=Path)
    parser.add_argument("--plan-first", action="store_true", help="Try a text-only decision before allowing memory tools")
    parser.add_argument("--controls", action="store_true", help="Also exercise ambiguous, changed and explicit scopes")
    args = parser.parse_args()
    entry = args.entry.resolve(strict=True)
    guard = Path(__file__).resolve().parents[1] / "examples" / "dsh_trial_guard.mjs"
    with TemporaryDirectory(prefix="evernook-live-scenes-") as temporary:
        root = Path(temporary)
        ledger = Ledger.create(root / "memory")
        writer = ledger.pair("fixture-writer", {"capture"})
        token = ledger.root / "read.token"
        token.write_text(ledger.pair("dsh", {"recall"}), encoding="ascii")
        app = Application(ledger)
        locations = ["青瓷" + token_hex(2) + "门", "朱砂" + token_hex(2) + "台"]
        for scene, place in zip(SCENES, locations, strict=True):
            body = f"{scene}的地点是{place}。"
            source = ledger.capture(writer, Event("setup", scene.encode().hex(), "user", body))
            item = app.memory.propose(Draft("fact", scene.encode().hex(), body,
                                            (EvidenceRef(source, 0, len(body), body),)))
            app.memory.owner_decide(item, accept=True)
        with server_for(app, 0) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                overlay = root / "patch.json"
                overlay.write_text(json.dumps([{"insert": [
                    {"id": "trial-guard", "name": guard.as_posix()},
                    {"id": "memory", "name": "@deepseek-ai/dsh-mcp-client",
                     "config": {"serverName": "evernook", "transport": "stdio", "command": sys.executable,
                                "args": ["-m", "evernook.cli", "mcp", "--compact", "--port", str(server.server_port),
                                         "--token-file", str(token)]}}]}]), encoding="utf-8")
                passed = []
                cases = CASES if args.controls else CASES[:3]
                setup_overlay = root / "setup.json"
                setup_overlay.write_text(json.dumps([{"insert": [{"id": "trial-guard", "name": guard.as_posix()}]}]),
                                         encoding="utf-8")
                for case in cases:
                    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR", "ComSpec", "PATHEXT", "TEMP",
                           "TMP", "APPDATA", "LOCALAPPDATA", "USERPROFILE", "DEEPSEEK_API_KEY") if k in os.environ}
                    env["DSH_HOME"] = str(root / case.name)
                    previous = case.prefix + " 这条只回复收到。"
                    first, first_tools = ask(entry, root, setup_overlay, env, previous)
                    if first_tools or any(place in "".join(first["text"].split()) for place in locations):
                        passed.append(False)
                        print(json.dumps(dict(case=case.name, target_check=False, error="invalid_setup")), flush=True)
                        continue
                    started = perf_counter()
                    action, reply = "native", ""
                    if args.plan_first:
                        try:
                            action, reply = blind_plan(entry, previous, first["text"], case.question)
                        except (KeyError, TypeError, ValueError, MemoryFailure):
                            passed.append(False)
                            print(json.dumps(dict(case=case.name, target_check=False, error="invalid_plan")), flush=True)
                            continue
                    plan_seconds = perf_counter() - started
                    events = []
                    if action in ("native", "lookup"):
                        # The native host sees the unchanged follow-up, without the planner cue or the scoring key.
                        final, events = ask(entry, root, overlay, env, case.question, first["sessionId"])
                        reply = final["text"]
                    elapsed = perf_counter() - started
                    tools = [event["tool"] for event in events if event["type"] == "tool_call"]
                    receipts_ok, places = observed_places(events, locations, case.targets)
                    normalized = "".join(reply.split()).casefold()
                    hits = [place.casefold() in normalized for place in locations]
                    ok = action in ("native", case.expected)
                    if case.expected == "lookup":
                        ok &= bool(tools) and all(hits[i] == (i in case.targets) for i in range(len(locations)))
                        ok &= all(scene not in normalized for i, scene in enumerate(SCENES) if i not in case.targets)
                    else:
                        ok &= not tools and not any(hits)
                        if case.expected == "answer":
                            ok &= "琥珀书店" in normalized
                        else:
                            # A clarifier may repeat the user's own alternatives, but not introduce ledger-only ones.
                            ok &= any(mark in reply for mark in ("?", "？", "请问", "哪个", "哪里"))
                            ok &= all(scene not in normalized or scene in previous + case.question for scene in SCENES)
                    passed.append(ok and receipts_ok)
                    print(json.dumps(dict(case=case.name, target_check=ok, receipt_check=receipts_ok,
                                          places_per_result=places, decision=action, tools=tools, answer=reply,
                                          plan_seconds=round(plan_seconds, 2), elapsed_seconds=round(elapsed, 2)),
                                     ensure_ascii=False), flush=True)
                if not all(passed):
                    raise SystemExit("One or more scene checks need review")
            finally:
                server.shutdown()
                thread.join()


if __name__ == "__main__":
    main()
