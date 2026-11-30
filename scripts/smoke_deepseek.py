"""Explicit, billable remote smoke test using only synthetic dialogue."""

from datetime import UTC, datetime, timedelta
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread

from evernook import Event, Ledger
from evernook.meditation import Meditation
from evernook.providers import ModelRouter, Provider
from evernook.service import Application, Client, server_for

CONVERSATIONS = (
    ("这是合成演练，我在制作纸盒记录器。", "我喜欢详细的回答。", "纸样放在蓝色笔记本旁。",
     "周末先核对三张插图。", "把原型预算设为七十元。", "绿色指示灯还要检查。",
     "校验流程是先复制纸样，再核对版本号。", "如果纸样错页，先比较页码。",
     "今天还没核对三张插图。", "我偏好使用Python。"),
    ("今天开始我更喜欢简洁的回答。", "七十元是我说错了，预算从起初就是七十七元。",
     "三张插图都已核对。", "绿色指示灯还没检查，下次可以问我进度。",
     "先比较页码成功找到了错页。", "作为我的助理请始终用温和直接的口吻，先写结论。",
     "蓝色笔记本现在在测试桌右边。", "我计划明天检查绿色指示灯。",
     "第二次测试也靠页码和版本号找到了错页。", "我偏好列表格式。"),
)


def main() -> None:
    if not os.environ.get("DEEPSEEK_API_KEY"):
        raise SystemExit("DEEPSEEK_API_KEY is required")
    provider = Provider("https://api.deepseek.com", "deepseek-flash", remote=True,
                        key_env="DEEPSEEK_API_KEY", timeout=35, json_mode=True, thinking=False)
    router = ModelRouter({task: {"remote": provider} for task in ("micro", "dream")},
                         remote_tasks=frozenset({"micro", "dream"}))
    with TemporaryDirectory(prefix="evernook-synthetic-deepseek-") as temporary:
        ledger = Ledger.create(Path(temporary) / "memory")
        capture = ledger.pair("synthetic-dsh", {"capture", "recall"})
        recall = ledger.pair("synthetic-maneki", {"recall"})
        confirm = ledger.pair("synthetic-review", {"confirm"})
        worker = Meditation(ledger, router)
        for offset, lines in enumerate(CONVERSATIONS):
            session = f"session-{offset}"
            day = datetime.now(UTC) - timedelta(days=2 - offset)
            for index, text in enumerate(lines):
                moment = day + timedelta(minutes=index)
                ledger.capture(capture, Event(session, str(index), "user", text, moment.isoformat()))
            worker.end_session(capture, session)
            assert worker.run_due() == "completed"
        assert worker.queue_daily()
        assert worker.run_due() == "completed"
        print("diagnostics", [(row["kind"], row["accepted"], row["rejected"]) for row in worker.status()["recent"]])
        proposals = worker.memory.proposals(confirm)
        persona = next((row for row in proposals if row["kind"] == "soul" and
                        ("温和" in row["text"] or "结论" in row["text"])), None)
        print("proposals", sorted(row["kind"] for row in proposals))
        assert persona is not None, "No expected synthetic persona proposal"
        assert not worker.memory.context(recall, "")["soul"]
        receipt = ledger.capture(capture, Event("synthetic-review", "accept", "user", "同意这个合成提案。",
                                                proposal=persona["id"], approve=True))
        worker.memory.decide(confirm, persona["id"], receipt)
        views = worker.memory.export_views()
        assert persona["text"] in views["SOUL"].read_text(encoding="utf-8")
        with server_for(Application(Ledger(ledger.root)), 0) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                context = Client(server.server_address[1], recall).call("context", query="早安，蓝色笔记本在哪？", deep=True)
            finally:
                server.shutdown()
                thread.join()
        assert persona["id"] in {item["id"] for item in context["soul"]}
        assert any("蓝色笔记本" in item["text"] for item in context["evidence"])
        print("verified", {"views": sorted(views), "persona": len(context["soul"]), "care": len(context["care"]),
                           "synthetic_messages": sum(map(len, CONVERSATIONS))})


if __name__ == "__main__":
    main()
