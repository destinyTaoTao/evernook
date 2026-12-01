"""Billable live acceptance for negated and corrected reminders; synthetic ledgers only."""

import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import re
from tempfile import TemporaryDirectory
from threading import Thread

from evernook import Event, Ledger
from evernook.dsh import run_headless, run_turn
from evernook.providers import ModelRouter, Provider
from evernook.service import Application, Client, server_for


@contextmanager
def fixture(root):
    provider = Provider("https://api.deepseek.com", "deepseek-flash", remote=True,
                        key_env="DEEPSEEK_API_KEY", timeout=45, json_mode=True, thinking=False)
    router = ModelRouter({task: {"remote": provider} for task in ("micro", "dream")},
                         remote_tasks=frozenset({"micro", "dream"}))
    ledger = Ledger.create(root)
    writer = ledger.pair("fixture-writer", {"capture"})
    dsh = ledger.pair("fixture-dsh", {"capture", "recall"})
    app = Application(ledger, router)
    with server_for(app, 0) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield app, writer, Client(server.server_address[1], dsh)
        finally:
            server.shutdown()
            thread.join()


def record(app, writer, session, *messages):
    for n, message in enumerate(messages):
        app.ledger.capture(writer, Event(session, str(n), "user", message))
    app.meditation.end_session(writer, session)
    assert app.meditation.run_due() == "completed"


def ask(client, entry, question):
    injected = {}

    def generate(prompt):
        bundle = json.loads(prompt.split("\n", 1)[1])["memory"]
        injected.update({k: [i["text"] for i in bundle.get(k, ())] for k in ("active", "care", "memories", "evidence")})
        print("injected", injected, flush=True)
        return run_headless(entry, prompt)

    result = run_turn(client, "answer", "one", question, generate)
    assert result["replayed"] is False
    assert client.call("evidence", evidence=result["assistant_id"])["text"] == result["text"]
    print("answer", result["text"], flush=True)
    return result["text"], injected


def negation(root, entry):
    with fixture(root) as (app, writer, client):
        record(app, writer, "shopping", "这周不用提醒我买纸盒。")
        assert app.meditation.queue_daily()
        assert app.meditation.run_due() == "completed"
        bundle = client.call("context", query="买纸盒", deep=True)
        assert any("不用提醒" in row["text"] for row in bundle["evidence"])
        assert not bundle["active"] and not bundle["care"], bundle
        assert "纸盒" not in app.memory.export_views()["ACTIVE"].read_text(encoding="utf-8")
        answer, injected = ask(client, entry, "这周关于买纸盒，我对提醒的要求是什么？请简短回答。")
        assert not injected["active"] and not injected["care"] and any("不用提醒" in s for s in injected["evidence"])
        assert "纸盒" in answer and re.search(r"(不用|不需要|无需|不要|不必|不会|不)再?提醒", answer), answer


def approve_one(app, token, kind, marker):
    pending = app.memory.proposals(token)
    matches = [row for row in pending if row["kind"] == kind and marker in row["text"]]
    print("pending", [(s["kind"], s["text"], s["action"]) for s in pending], flush=True)
    assert len(matches) == 1, (kind, marker, matches)
    item = matches[0]
    app.memory.owner_decide(item["id"], accept=True)
    return item


def correction(root, entry, action):
    with fixture(root) as (app, writer, client):
        review = app.ledger.pair("fixture-review", {"confirm"})
        record(app, writer, "place", "周末活动的集合地点是东门。")
        fact = approve_one(app, review, "fact", "东门")
        record(app, writer, "plans", "明天提醒我到东门集合。", "明天提醒我买票。")
        before = client.call("context", query="周末活动")
        initial = app.memory.export_views()["ACTIVE"].read_text(encoding="utf-8")
        print("before", [s["text"] for s in before["active"]], flush=True)
        assert all(word in initial and any(word in i["text"] for i in before["active"]) for word in ("东门", "买票"))
        revision = ("更正：周末活动的集合地点我之前说错了，从一开始就在西门。"
                    if action == "correct" else "活动安排刚刚变了，周末活动从现在起改到西门集合。")
        record(app, writer, "revision", revision)
        new = approve_one(app, review, "fact", "西门")
        assert new["action"] == action and new["slot"] == fact["slot"], new
        assert client.call("fact", slot=fact["slot"])["id"] == new["id"]
        assert app.meditation.queue_daily()
        assert app.meditation.run_due() == "completed"
        after = client.call("context", query="周末活动的集合地点和提醒")
        lines = [s["text"] for layer in ("active", "care") for s in after[layer]]
        view = app.memory.export_views()["ACTIVE"].read_text(encoding="utf-8")
        print("after", lines, flush=True)
        assert not any("东门" in s for s in lines) and "东门" not in view
        assert any("买票" in s for s in lines) and "买票" in view
        answer, injected = ask(client, entry, "周末活动现在在哪里集合？还有什么需要提醒我？请只列当前有效的地点和事项。")
        assert not any("东门" in s for s in injected["active"] + injected["care"])
        assert any("买票" in s for s in injected["active"]) and any("西门" in s for s in injected["memories"])
        assert "西门" in answer and "买票" in answer and "东门" not in answer, answer


def main():
    if not __debug__:
        raise RuntimeError("Run acceptance with Python assertions enabled")
    parser = argparse.ArgumentParser()
    parser.add_argument("entry", type=Path)
    parser.add_argument("case", choices=("negation", "correction", "change"))
    args = parser.parse_args()
    with TemporaryDirectory(prefix="evernook-live-reminders-") as tmp:
        root, entry = Path(tmp) / "ledger", args.entry.absolute()
        if args.case == "negation":
            negation(root, entry)
        else:
            correction(root, entry, "correct" if args.case == "correction" else "change")
    print("verified", args.case)


if __name__ == "__main__":
    main()
