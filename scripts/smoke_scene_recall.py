"""Billable, isolated dsh sessions with identical follow-ups and different antecedents."""

import argparse
import json
import os
from pathlib import Path
from secrets import token_hex
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread

from evernook import Event, EvidenceRef, Ledger
from evernook.memory import Draft
from evernook.service import Application, server_for


def ask(entry, root, overlay, env, text, session=None):
    command = ["node", str(entry), "--profile", "headless", "--patch", str(overlay),
               "--permission-mode", "read-only", "--approval-policy", "never", "--json"]
    if session:
        command.extend(["--session-id", session])
    run = subprocess.run([*command, "-"], cwd=root, env=env, input=text.encode(), capture_output=True, timeout=120)
    events = [json.loads(line) for line in run.stdout.splitlines() if line.startswith(b"{")]
    if run.returncode or not events or events[-1].get("type") != "final" or events[-1]["reason"]["kind"] != "completed":
        raise RuntimeError("Isolated dsh session did not complete")
    return events[-1], [event["tool"] for event in events if event.get("type") == "tool_call"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("entry", type=Path)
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
        scenes = ("纸艺节集合", "领取取样单")
        locations = ["青瓷" + token_hex(2) + "门", "朱砂" + token_hex(2) + "台"]
        for scene, place in zip(scenes, locations, strict=True):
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
                for idx, prefix in enumerate(("我正在去纸艺节集合。", "我正在去领取取样单。", "我正在坐车。")):
                    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR", "ComSpec", "PATHEXT", "TEMP",
                           "TMP", "APPDATA", "LOCALAPPDATA", "USERPROFILE", "DEEPSEEK_API_KEY") if k in os.environ}
                    env["DSH_HOME"] = str(root / f"session-{idx}")
                    first, first_tools = ask(entry, root, overlay, env, prefix + " 这条只回复收到。")
                    if first_tools or any(place in "".join(first["text"].split()) for place in locations):
                        raise RuntimeError("Setup turn consulted or disclosed a target location")
                    final, tools = ask(entry, root, overlay, env, "我下车了，该往哪儿走？", first["sessionId"])
                    reply = final["text"]
                    normalized = "".join(reply.split()).casefold()
                    hits = [place.casefold() in normalized for place in locations]
                    disclosed = [hit or scene in normalized for hit, scene in zip(hits, scenes, strict=True)]
                    # Review the clarification wording separately; tool access and target disclosure are observable.
                    ok = hits[idx] and not disclosed[1 - idx] if idx < 2 else not tools and not any(disclosed)
                    passed.append(ok)
                    print(json.dumps(dict(prefix=prefix, target_check=ok, tools=tools, answer=reply),
                                     ensure_ascii=False), flush=True)
                if not all(passed):
                    raise SystemExit("One or more scene checks need review")
            finally:
                server.shutdown()
                thread.join()


if __name__ == "__main__":
    main()
