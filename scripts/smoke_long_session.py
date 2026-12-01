"""Billable installed-wheel acceptance for paged DeepSeek consolidation and exact dsh recall."""

import argparse
from datetime import UTC, datetime, timedelta
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread

from evernook import Ledger
from evernook.dsh import run_headless, run_turn
from evernook.service import Application, Client, server_for


ANCHORS = {
    0: ("青瓷样盒", "青瓷样盒的编号是 QC-47B，标签朝左。"),
    30: ("松针色票", "松针色票的封签是 SN-82K，留白两格。"),
    59: ("琥珀挂签", "琥珀挂签的批号是 HP-39M，背面有圆点。"),
}


def verify(root, entry):
    ledger = Ledger.create(root)
    source_token = ledger.pair("fixture-writer", {"capture"})
    reader_token = ledger.pair("fixture-dsh", {"capture", "recall"})
    config = root.parent / "models.json"
    config.write_text(json.dumps({
        "providers": {"micro": {"remote": {
            "base_url": "https://api.deepseek.com", "model": "deepseek-flash", "remote": True,
            "key_env": "DEEPSEEK_API_KEY", "thinking": False, "json_mode": True, "timeout": 45,
        }}}, "remote_tasks": ["micro"],
    }), encoding="utf-8")
    app = Application(ledger)
    with server_for(app, 0) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            port = server.server_address[1]
            writer, reader = Client(port, source_token), Client(port, reader_token)
            ids = []
            yesterday = datetime.now(UTC) - timedelta(days=1)
            for i in range(60):
                role = "assistant" if i % 2 else "user"
                text = f"打样检查第{i + 1}步，纸张边缘平整。"
                if i in ANCHORS:
                    role, text = "user", ANCHORS[i][1]
                receipt = writer.call("capture", session="proofs", source=str(i), role=role, text=text,
                                      occurred_at=(yesterday + timedelta(seconds=i)).isoformat())
                ids.append(receipt["id"])
            assert len(set(ids)) == 60
            writer.call("session.end", session="proofs")
            cli = Path(sys.executable).with_name("evernook.exe")
            for end, state in ((24, "partial"), (48, "partial"), (60, "completed"), (60, "idle")):
                result = subprocess.run([cli, "run-jobs", root, "--models", config],
                                        capture_output=True, timeout=65, check=True)
                assert json.loads(result.stdout)["status"] == state, result.stdout
                with ledger.transaction() as db:
                    processed = {row[0] for row in db.execute("SELECT evidence FROM micro_processed")}
                assert processed == set(ids[:end]), (end, len(processed))
                if state != "idle":
                    outcome = app.meditation.status()["recent"][0]
                    assert outcome["accepted"] > 0, outcome
                    print(state, "processed", end, "accepted", outcome["accepted"],
                          "rejected", outcome["rejected"], flush=True)

            for i, (label, original) in ANCHORS.items():
                question = f"关于{label}，请逐字给出我当时写下的整句原话，保留编号和标点。"

                def generate(prompt):
                    bundle = json.loads(prompt.split("\n", 1)[1])["memory"]
                    raw = reader.call("context", query=question, budget=8192, egress=True)
                    assert any(row["id"] == ids[i] and row["text"] == original for row in raw["evidence"])
                    assert any(row["text"] == original and row["role"] == "user"
                               for row in bundle["evidence"]), (label, bundle["evidence"])
                    return run_headless(entry, prompt)

                answer = run_turn(reader, "questions", str(i), question, generate)
                assert not answer["replayed"] and original in answer["text"], (label, answer["text"])
                assert reader.call("evidence", evidence=answer["assistant_id"])["text"] == answer["text"]
                print("verified original at", i + 1, original, flush=True)
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run acceptance with Python assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("entry", type=Path, help="Installed dsh lib/bin.js")
    args = parser.parse_args()
    with TemporaryDirectory(prefix="evernook-long-live-") as tmp:
        verify(Path(tmp) / "ledger", args.entry.resolve(strict=True))
