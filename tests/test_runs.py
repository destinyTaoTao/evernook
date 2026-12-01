import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from evernook import Event, Ledger, MemoryFailure, Privacy
from evernook.meditation import Meditation
from evernook.providers import ModelRouter, Provider
from evernook.runs import query_runs


class RunHistoryTests(TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.ledger = Ledger.create(Path(temporary.name) / "memory")
        self.token = self.ledger.pair("fixture", {"capture"})
        provider = Provider("http://127.0.0.1:1", "synthetic")
        self.router = ModelRouter({task: {"local": provider} for task in ("micro", "dream")})

    def query(self, ceiling=0, **kwargs):
        with self.ledger.transaction() as db:
            db.execute("PRAGMA query_only=ON")
            return query_runs(db, ceiling, **kwargs)

    def capture(self, source, privacy=Privacy.NORMAL):
        return self.ledger.capture(self.token, Event("fixture-session", str(source), "user", f"合成样例 {source}",
                                                      privacy=privacy))

    @staticmethod
    def draft(task, privacy, rows, **kwargs):
        first = rows[0]
        return [{"kind": "episode" if task == "micro" else "insight", "slot": "fixture", "text": first["text"],
                 "sources": [{"id": first["id"], "quote": first["text"]}]}]

    def test_legacy_latest_outcome_does_not_invent_an_attempt(self):
        self.assertEqual(self.query(), {"items": [], "total": 0, "next_cursor": None, "recorded_since": None})
        worker = Meditation(self.ledger, self.router)
        self.capture(1)
        job = worker.end_session(self.token, "fixture-session")
        with self.ledger.transaction(write=True) as db:
            db.execute("INSERT INTO job_outcomes VALUES (?,'completed','old','old',7,2,NULL)", (job,))
        self.assertIsNone(self.query()["recorded_since"])
        self.assertEqual(self.query()["total"], 0)

    def test_retry_then_pages_have_independent_inputs_outputs_and_rejection_counts(self):
        worker = Meditation(self.ledger, self.router)
        sources = [self.capture(i) for i in range(26)]
        worker.end_session(self.token, "fixture-session")
        with patch.object(self.router, "summarize", side_effect=MemoryFailure("confidential_identifier")):
            with self.assertRaises(MemoryFailure):
                worker.run_due()
        with self.ledger.transaction(write=True) as db:
            db.execute("UPDATE jobs SET retry=NULL")

        def generate(task, privacy, rows, **kwargs):
            drafts = self.draft(task, privacy, rows)
            return [*drafts, {"kind": "unsupported"}, {**drafts[0], "kind": "fact", "action": "invalid"}]

        with patch.object(self.router, "summarize", side_effect=generate):
            self.assertEqual(worker.run_due(), "partial")
            self.assertEqual(Meditation(self.ledger, self.router).run_due(), "completed")
        first = self.query(limit=2)
        second = self.query(limit=2, cursor=first["next_cursor"])
        completed, partial, retry = first["items"] + second["items"]
        self.assertEqual([completed["state"], partial["state"], retry["state"]], ["completed", "partial", "retry"])
        self.assertEqual((first["total"], second["total"], second["next_cursor"]), (3, 3, None))
        self.assertEqual(first["recorded_since"], retry["started_at"])
        self.assertEqual(completed["input_ids"], sources[24:])
        self.assertEqual(partial["input_ids"], sources[:24])
        self.assertEqual(retry["input_ids"], sources[:24])
        self.assertEqual((retry["error"], retry["output_ids"], retry["accepted"]), ("model_failed", [], 0))
        self.assertTrue(retry["retry_at"])
        for page in (partial, completed):
            self.assertEqual(page["rejection_counts"], {"conversion": 1, "validation": 1})
            self.assertEqual(page["rejection_reasons"], {"invalid_draft": 2})
            self.assertEqual((page["accepted"], len(page["output_ids"]), page["rejected"]), (1, 1, 2))
            self.assertEqual(self.query(run_id=page["id"])["items"], [page])
        self.assertNotEqual(partial["output_ids"], completed["output_ids"])
        self.assertEqual(self.query(state="partial", kind="micro")["items"], [partial])
        self.assertEqual(self.query(kind="dream")["total"], 0)
        with self.assertRaises(MemoryFailure):
            self.query(cursor="9" * 500)

    def test_current_visibility_governs_every_link_including_daily_context(self):
        worker = Meditation(self.ledger, self.router)
        normal = self.capture("visible")
        private = self.capture("private", Privacy.PRIVATE)
        self.ledger.init_vault("synthetic-passphrase")
        secret = self.capture("secret", Privacy.SECRET)
        worker.end_session(self.token, "fixture-session")
        with patch.object(self.router, "summarize", side_effect=self.draft):
            self.assertEqual(worker.run_due(), "completed")
            self.assertTrue(worker.queue_daily())
            self.assertEqual(worker.run_due(), "completed")
        day, micro = self.query()["items"]
        private_day, private_micro = self.query(1)["items"]
        self.assertEqual(day["context_ids"], micro["output_ids"])
        self.assertEqual(private_day["context_ids"], private_micro["output_ids"])
        self.assertEqual((day["input_ids"], day["accepted"], len(day["output_ids"])), ([normal], 2, 1))
        self.assertCountEqual(private_day["input_ids"], [normal, private])
        private_only = set(private_micro["output_ids"] + private_day["output_ids"]) - set(micro["output_ids"] + day["output_ids"])
        self.assertEqual(len(private_only), 2)
        for identifier in [private, secret, *private_only]:
            self.assertNotIn(identifier, json.dumps(self.query()))
        self.assertNotIn(secret, json.dumps(self.query(1)))
        self.ledger.hide(normal)
        for page in self.query()["items"]:
            self.assertEqual((page["input_ids"], page["context_ids"], page["output_ids"]), ([], [], []))
            self.assertEqual(page["accepted"], 2)
        self.ledger.hide(private, purge=True)
        for page in self.query(1)["items"]:
            self.assertEqual((page["input_ids"], page["context_ids"], page["output_ids"]), ([], [], []))
        with self.assertRaises(MemoryFailure):
            self.query(2)

    def test_expired_lease_view_remains_provisional_until_result_commits(self):
        worker = Meditation(self.ledger, self.router)
        self.capture("slow")
        worker.end_session(self.token, "fixture-session")

        def slow(task, privacy, rows, **kwargs):
            with self.ledger.transaction(write=True) as db:
                db.execute("UPDATE jobs SET lease_until='2000-01-01' WHERE lease IS NOT NULL")
            run, = self.query()["items"]
            self.assertEqual((run["state"], run["finalized"], run["at"]), ("interrupted", False, None))
            return self.draft(task, privacy, rows)

        with patch.object(self.router, "summarize", side_effect=slow):
            self.assertEqual(worker.run_due(), "completed")
        run, = self.query()["items"]
        self.assertEqual((run["state"], run["finalized"]), ("completed", True))

    def test_superseded_lease_cannot_publish_a_result_or_replace_latest_diagnostics(self):
        worker = Meditation(self.ledger, self.router)
        first = self.capture("before")
        worker.end_session(self.token, "fixture-session")

        def replaced(task, privacy, rows, **kwargs):
            self.assertEqual(self.query()["items"][0]["state"], "running")
            self.capture("after")
            worker.end_session(self.token, "fixture-session")
            return self.draft(task, privacy, rows)

        with patch.object(self.router, "summarize", side_effect=replaced):
            self.assertEqual(worker.run_due(), "stale")
        stale, = self.query()["items"]
        self.assertEqual((stale["input_ids"], stale["output_ids"], stale["accepted"]), ([first], [], 0))
        self.assertEqual(worker.status()["recent"], [])
        with patch.object(self.router, "summarize", side_effect=self.draft):
            self.assertEqual(worker.run_due(), "completed")
        completed, previous = self.query()["items"]
        self.assertEqual(previous, stale)
        self.assertEqual((len(completed["input_ids"]), len(completed["output_ids"])), (2, 1))

    def test_unconfigured_partition_does_not_claim_sources_were_sent(self):
        worker = Meditation(self.ledger, ModelRouter({}))
        private = self.capture("local-only", Privacy.PRIVATE)
        worker.end_session(self.token, "fixture-session")
        self.assertEqual(worker.run_due(), "model_unconfigured")
        run, = self.query(1)["items"]
        self.assertEqual((run["state"], run["input_ids"], run["accepted"]), ("model_unconfigured", [], 0))
        self.assertTrue(run["retry_at"])
        self.assertNotIn(private, json.dumps(self.query()))

    def test_commit_failure_rolls_back_results_and_keeps_recoverable_attempt(self):
        worker = Meditation(self.ledger, self.router)
        source = self.capture("rollback")
        worker.end_session(self.token, "fixture-session")
        with self.ledger.transaction(write=True) as db:
            db.execute("""CREATE TRIGGER result_failure BEFORE INSERT ON run_results
                       BEGIN SELECT RAISE(ABORT,'simulated failure'); END""")
        with patch.object(self.router, "summarize", side_effect=self.draft):
            with self.assertRaises(sqlite3.IntegrityError):
                worker.run_due()
            attempt, = self.query()["items"]
            self.assertEqual((attempt["state"], attempt["at"], attempt["accepted"], attempt["input_ids"]),
                             ("running", None, None, [source]))
            with self.ledger.transaction(write=True) as db:
                for table in ("memories", "micro_processed", "job_outcomes"):
                    self.assertEqual(db.execute(f"SELECT count(*) FROM {table}").fetchone()[0], 0)
                db.execute("DROP TRIGGER result_failure")
                db.execute("UPDATE jobs SET lease_until='2000-01-01'")
            self.assertEqual(self.query()["items"][0]["state"], "interrupted")
            self.assertEqual(worker.run_due(), "completed")
        done, interrupted = self.query()["items"]
        self.assertEqual([done["state"], interrupted["state"]], ["completed", "interrupted"])
        self.assertEqual((len(done["output_ids"]), interrupted["output_ids"]), (1, []))
