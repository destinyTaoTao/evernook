"""Run the installed dsh host against an isolated EverNook ledger and synthetic evidence."""

import argparse
from datetime import UTC, datetime, timedelta
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread

from evernook import Event, Ledger
from evernook.dsh import run_headless, run_turn
from evernook.service import Application, Client, server_for


def run_case(root: Path, entry: Path, *, recall: bool) -> str:
    ledger = Ledger.create(root)
    writer = ledger.pair("fixture-previous-host", {"capture"})
    dsh = ledger.pair("fixture-dsh", {"capture", "recall"})
    recorded = (datetime.now(UTC) - timedelta(days=1)).isoformat()
    evidence = ledger.capture(writer, Event("day-before", "number", "user",
                                            "合成记忆：蓝色纸样盒的唯一编号是 EVC-621。", recorded))
    question = "蓝色纸样盒的唯一编号是什么？仅从记忆证据复制该编号。没有证据就只答“未知”。"
    with server_for(Application(Ledger(root)), 0) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            client = Client(server.server_address[1], dsh)
            context = client.call("context", query=question, budget=8192)
            assert any(evidence == item["id"] for item in context["evidence"]), "Source was not retrieved"

            def generate(prompt: str) -> str:
                assert ("EVC-621" in prompt) == recall
                return run_headless(entry, prompt)

            result = run_turn(client, "pilot", "question", question, generate, recall=recall)
            replay = run_turn(client, "pilot", "question", question, generate, recall=recall)
            assert replay["replayed"] and replay["assistant_id"] == result["assistant_id"]
            assert replay["text"] == result["text"]
            return str(result["text"])
        finally:
            server.shutdown()
            thread.join()


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("entry", type=Path)
    args = parser.parse_args()
    entry = args.entry.absolute()
    with TemporaryDirectory(prefix="evernook-dsh-cross-host-") as temporary:
        root = Path(temporary)
        # Each arm has the same historical source and no dialogue from the other arm.
        without = run_case(root / "without", entry, recall=False)
        with_memory = run_case(root / "with", entry, recall=True)
        assert "EVC-621" not in without and "未知" in without, without[:80]
        assert "EVC-621" in with_memory, with_memory[:80]
        print("verified", {"native_dsh": True, "recall_on": True, "recall_off": True, "replayed": True})


if __name__ == "__main__":
    main()
