"""Measure synthetic loopback writes and replay after losing a committed RPC response."""

import argparse
from contextlib import contextmanager
import json
from math import ceil
from multiprocessing import get_context
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from time import perf_counter_ns

from evernook import Ledger, MemoryFailure
from evernook.service import Application, Client, server_for


def serve_fixture(root, ready, interrupt):
    class FixtureApp(Application):
        def capture(self, token, **payload):
            receipt = super().capture(token, **payload)
            if interrupt and payload["source"] == "lost-reply":
                os._exit(91)  # Only this temporary child, after commit and before RPC serialization.
            return receipt

    with server_for(FixtureApp(Ledger(root)), 0) as server:
        ready.send(server.server_port)
        ready.close()
        server.serve_forever()


@contextmanager
def fixture(root, interrupt=False):
    context = get_context("spawn")
    parent, child = context.Pipe(duplex=False)
    process = context.Process(target=serve_fixture, args=(root, child, interrupt), daemon=True)
    process.start()
    child.close()
    try:
        if not parent.poll(30):
            raise TimeoutError("Temporary ledger worker did not start")
        yield parent.recv(), process
    finally:
        parent.close()
        if process.is_alive():
            process.terminate()
        process.join(10)
        if process.is_alive():
            process.kill()
            process.join()
        process.close()


def timed(samples, method, *args, **kwargs):
    start = perf_counter_ns()
    result = method(*args, **kwargs)
    samples.append((perf_counter_ns() - start) / 1e6)
    return result


def summary(samples):
    ordered = sorted(samples)
    return {key: round(ordered[ceil(len(ordered) * fraction) - 1], 2)
            for key, fraction in (("p50_ms", 0.50), ("p95_ms", 0.95))}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--count", type=int, default=1000)
    args = parser.parse_args()
    if not 1 <= args.count <= 10000:
        parser.error("count must be in 1..10000")
    with TemporaryDirectory(prefix="evernook-recovery-") as tmp:
        root = Path(tmp) / "ledger"
        ledger = Ledger.create(root)
        writer = ledger.pair("synthetic-writer", {"capture"})
        reader = ledger.pair("synthetic-reader", {"recall"})
        events = [dict(session=f"s{i // 20}", source=f"row-{i}", role="user", text=f"合成纸样批次 EV{i:05}。")
                  for i in range(args.count)]
        lost = dict(session="interrupted", source="lost-reply", role="user", text="合成未送达回执")
        writes, replay, reads, ids = [], [], [], []
        with fixture(root, interrupt=True) as (port, process):
            client = Client(port, writer)
            for event in events:
                ids.append(timed(writes, client.call, "capture", **event)["id"])
            try:
                client.call("capture", **lost)
            except MemoryFailure as exc:
                if str(exc) != "service_unavailable":
                    raise
            else:
                raise RuntimeError("Expected the response to be lost")
            process.join(10)
            if process.exitcode != 91:
                raise RuntimeError("Worker did not reach the after-commit interruption")
        with fixture(root) as (port, _):
            client, second_host = Client(port, writer), Client(port, reader)
            original = client.call("capture.receipt", session=lost["session"], source=lost["source"])
            recovered = client.call("capture", receipt_details=True, **lost)
            if original is None or recovered["created"] or recovered["id"] != original["id"]:
                raise RuntimeError("Lost-response retry did not recover the committed event")
            if second_host.call("evidence", evidence=recovered["id"])["text"] != lost["text"]:
                raise RuntimeError("Another host could not verify the recovered event")
            for i in range(0, len(events), max(1, ceil(len(events) / 100))):
                receipt = timed(replay, client.call, "capture", receipt_details=True, **events[i])
                if receipt["created"] or receipt["id"] != ids[i]:
                    raise RuntimeError(f"Receipt mismatch at event {i}")
                result = timed(reads, second_host.call, "context", query=f"EV{i:05}", deep=True)
                if not any(row["id"] == ids[i] for row in result["evidence"]):
                    raise RuntimeError(f"Missing original in cross-host lookup at event {i}")
        with ledger.transaction() as db:
            if db.execute("SELECT count(*) FROM evidence").fetchone()[0] != len(events) + 1:
                raise RuntimeError("Unexpected number of committed events")
            if not db.execute("SELECT 1 FROM jobs WHERE session='interrupted' AND kind='micro' AND finished IS NULL").fetchone():
                raise RuntimeError("Lost the pending consolidation job")
        print(json.dumps(dict(writes=len(writes), sampled_reads=len(reads), lost_reply_recovered=True,
                              capture=summary(writes), replay=summary(replay), cross_host_recall=summary(reads))))


if __name__ == "__main__":
    main()
