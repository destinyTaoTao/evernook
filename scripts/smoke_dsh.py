"""Run the installed dsh host against an isolated EverNook ledger and synthetic evidence."""

import argparse
from datetime import UTC, datetime, timedelta
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread

from evernook import Event, Ledger
from evernook.dsh import run_headless, run_turn
from evernook.service import Application, Client, server_for


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("entry", type=Path)
    args = parser.parse_args()
    entry = args.entry.absolute()
    with TemporaryDirectory(prefix="evernook-dsh-cross-host-") as temporary:
        ledger = Ledger.create(Path(temporary) / "memory")
        writer = ledger.pair("fixture-previous-host", {"capture"})
        dsh = ledger.pair("fixture-dsh", {"capture", "recall"})
        secret = "EVC-621"
        recorded = (datetime.now(UTC) - timedelta(days=1)).isoformat()
        ledger.capture(writer, Event("day-before", "number", "user",
                                      "合成记忆：蓝色纸样盒的唯一编号是 EVC-621。", recorded))
        question = "蓝色纸样盒的唯一编号是什么？仅从记忆证据复制该编号。没有证据就只答“未知”。"
        with server_for(Application(ledger), 0) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                client = Client(server.server_address[1], dsh)

                def generate(prompt: str) -> str:
                    return run_headless(entry, prompt)

                context = client.call("context", query=question, budget=8192)
                assert any(secret in item["text"] for item in context["evidence"]), "Source was not retrieved"
                without = run_turn(client, "control", "question", question, generate, recall=False)
                with_memory = run_turn(client, "memory", "question", question, generate)
                replay = run_turn(client, "memory", "question", question, generate)
            finally:
                server.shutdown()
                thread.join()
        assert secret not in without["text"]
        assert "未知" in without["text"]
        assert secret in with_memory["text"], with_memory["text"][:80]
        assert replay["replayed"] and replay["assistant_id"] == with_memory["assistant_id"]
        print("verified", {"native_dsh": True, "recall_on": True, "recall_off": True, "replayed": True})


if __name__ == "__main__":
    main()
