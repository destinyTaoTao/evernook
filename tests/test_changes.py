from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from evernook import Event, EvidenceRef, Ledger, MemoryFailure, Privacy
from evernook.backup import backup, restore
from evernook.catalog import query
from evernook.changes import checkpoint, query_changes
from evernook.memory import Draft, Memory


class ChangeTests(TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.ledger = Ledger.create(self.root / "data")
        self.memory = Memory(self.ledger)
        self.writer = self.ledger.pair("example", {"capture"})

    def checkpoint(self, ceiling=0):
        with self.ledger.transaction() as db:
            return checkpoint(db, ceiling)

    def poll(self, cursor, ceiling=0, *, limit=50):
        with self.ledger.transaction() as db:
            return query_changes(db, ceiling, cursor=cursor, limit=limit)

    def source(self, name, privacy=Privacy.NORMAL):
        evidence = self.ledger.capture(self.writer, Event("test", name, "user", name, privacy=privacy))
        return EvidenceRef(evidence, 0, len(name), name)

    def visible_ids(self):
        with self.ledger.transaction() as db:
            return {item["id"] for item in query(db, 0, "memories", state="all")["items"]}

    def test_snapshot_boundary_retry_rollback_and_resume(self):
        first = self.source("original")
        with self.ledger.transaction() as db:
            cut = checkpoint(db, 0)
            self.ledger.hide(first.id, purge=True)
            second = self.source("replacement")
            self.source("replacement")
            self.assertEqual([item["id"] for item in query(db, 0, "evidence")["items"]], [first.id])
        with self.assertRaises(RuntimeError):
            with self.ledger.transaction(write=True) as db:
                db.execute("UPDATE evidence SET hidden=1 WHERE id=?", (second.id,))
                raise RuntimeError
        page = self.poll(cut, limit=1)
        self.assertEqual(page, self.poll(cut, limit=1))
        self.assertTrue(page["has_more"])
        self.assertEqual(page["items"], [{"resource": "evidence", "operation": "remove", "id": first.id}])
        self.ledger = Ledger(self.ledger.root)
        last = self.poll(page["next_cursor"])
        self.assertFalse(last["has_more"])
        self.assertEqual(last["items"], [{"resource": "evidence", "operation": "upsert", "id": second.id}])
        self.assertFalse(self.poll(last["next_cursor"])["refresh_memories"])

    def test_private_and_secret_activity_does_not_move_normal_cursor(self):
        public, private = self.checkpoint(), self.checkpoint(1)
        item = self.source("private-example", Privacy.PRIVATE)
        self.ledger.init_vault("synthetic-vault-example")
        secret = self.source("sealed-example", Privacy.SECRET)
        self.ledger.hide(secret.id, purge=True)
        self.assertEqual(public, self.checkpoint())
        self.assertEqual(self.poll(public)["items"], [])
        self.assertEqual(self.poll(private, 1)["items"], [{"resource": "evidence", "operation": "upsert", "id": item.id}])
        with self.assertRaisesRegex(MemoryFailure, "invalid_cursor"):
            self.poll(private)
        with self.assertRaisesRegex(MemoryFailure, "invalid_cursor"):
            self.poll(public[:-1] + ("0" if public[-1] != "0" else "1"))
        with self.ledger.transaction() as db:
            for row in db.execute("SELECT * FROM catalog_changes"):
                self.assertNotIn(secret.id, tuple(row))
                self.assertNotIn(item.quote, tuple(row))

    def test_hidden_uncited_basis_and_receipt_evict_cached_memories(self):
        quoted, basis = self.source("quoted-example"), self.source("input-example")
        with self.ledger.transaction(write=True) as db:
            key = self.memory._propose(db, Draft("episode", "slot", "synthetic-summary", (quoted,)),
                                       materialize=True, basis=frozenset({basis.id}))
        proposal = self.memory.propose(Draft("soul", "voice", "synthetic-voice", (quoted,)))
        pending = self.checkpoint()
        self.memory.owner_decide(proposal, accept=True)
        approved = self.poll(pending)
        self.assertEqual(approved["items"], [{"resource": "memory", "operation": "upsert", "id": proposal}])
        with self.ledger.transaction() as db:
            receipt = db.execute("SELECT approval FROM memories WHERE id=?", (proposal,)).fetchone()[0]
        cache = self.visible_ids()
        self.assertEqual(cache, {key, proposal})
        self.ledger.hide(basis.id)
        changed = self.poll(approved["next_cursor"])
        if changed["refresh_memories"]:
            cache = self.visible_ids()  # Replace a complete authorized collection, including absentee IDs.
        self.assertEqual(cache, {proposal})
        self.ledger.hide(receipt)
        hidden = self.poll(changed["next_cursor"])
        self.assertTrue(hidden["refresh_memories"])
        self.assertNotIn(receipt, str(hidden))
        self.assertEqual(self.visible_ids(), set())
        self.ledger.hide(basis.id, purge=True)
        purged = self.poll(hidden["next_cursor"])
        self.assertTrue(purged["refresh_memories"])
        self.assertNotIn("synthetic-summary", str(purged))
        self.assertNotIn(key, str(purged))

    def test_private_correction_invalidates_public_head_without_exposing_private_id(self):
        origin = self.source("location-origin")
        first = self.memory.propose(Draft("fact", "location", origin.quote, (origin,)))
        self.memory.owner_decide(first, accept=True)
        later = self.source("location-update", Privacy.PRIVATE)
        change = self.memory.propose(Draft("fact", "location", later.quote, (later,), action="correct", target=first))
        prior = self.checkpoint()
        self.memory.owner_decide(change, accept=True)
        updates = self.poll(prior)
        self.assertEqual(updates["items"], [{"resource": "projection", "operation": "invalidate", "id": None}])
        with self.ledger.transaction() as db:
            self.assertEqual(query(db, 0, "memory_detail", id=first)["current"], False)
        self.assertNotIn(change, str(updates))
        self.assertNotIn(later.id, str(updates))

    def test_expiry_invalidates_on_first_poll_after_boundary_without_writes(self):
        ref = self.source("example")
        key = self.memory.propose(Draft("soul", "voice", ref.quote, (ref,), expires_at="2098-01-01T00:00:00Z"))
        self.memory.owner_decide(key, accept=True)
        marker = self.checkpoint()
        with patch("evernook.changes.timestamp", return_value="2099-01-01T00:00:00.000000+00:00"):
            updates = self.poll(marker)
            self.assertEqual(updates["items"], [])
            self.assertTrue(updates["refresh_memories"])
            self.assertFalse(self.poll(updates["next_cursor"])["refresh_memories"])

    def test_purged_future_fact_invalidates_only_the_ceiling_that_loses_a_readable_fact(self):
        def scheduled_purge(slot, privacy, effective):
            origin = self.source(slot + "-old", privacy)
            first = self.memory.propose(Draft("fact", slot, origin.quote, (origin,)))
            self.memory.owner_decide(first, accept=True)
            later = self.source(slot + "-new", privacy)
            version = self.memory.propose(Draft("fact", slot, later.quote, (later,), action="change",
                                                target=first, valid_at=effective))
            self.memory.owner_decide(version, accept=True)
            self.ledger.hide(later.id, purge=True)
            return first

        first = scheduled_purge("public", Privacy.NORMAL, "2098-03-01T00:00:00Z")
        scheduled_purge("private", Privacy.PRIVATE, "2098-02-01T00:00:00Z")
        normal, private = self.checkpoint(), self.checkpoint(1)
        with self.ledger.transaction() as db:
            self.assertTrue(query(db, 0, "memory_detail", id=first)["current"])
        with patch("evernook.changes.timestamp", return_value="2098-02-01T00:00:00.000000+00:00"):
            self.assertFalse(self.poll(normal)["refresh_memories"])
            self.assertTrue(self.poll(private, 1)["refresh_memories"])
        crossed = "2098-03-01T00:00:00.000000+00:00"
        with patch("evernook.changes.timestamp", return_value=crossed), patch("evernook.catalog.timestamp", return_value=crossed):
            changed = self.poll(normal)
            self.assertEqual(changed["items"], [])
            self.assertTrue(changed["refresh_memories"])
            self.assertFalse(self.poll(changed["next_cursor"])["refresh_memories"])
            with self.ledger.transaction() as db:
                self.assertFalse(query(db, 0, "memory_detail", id=first)["current"])

    def test_restore_and_old_layout_require_an_initial_scan(self):
        self.source("before-snapshot")
        old = self.checkpoint()
        snapshot = self.root / "snapshot.bin"
        backup(self.ledger, snapshot, "synthetic-restore-example")
        self.ledger = restore(snapshot, self.root / "restored", "synthetic-restore-example")
        with self.assertRaisesRegex(MemoryFailure, "invalid_cursor"):
            self.poll(old)
        with self.ledger.transaction(write=True) as db:
            installed = db.execute("SELECT type,name FROM sqlite_master WHERE name LIKE 'catalog_%' "
                                   "ORDER BY CASE type WHEN 'trigger' THEN 0 WHEN 'index' THEN 1 ELSE 2 END").fetchall()
            for kind, name in installed:
                db.execute(f'DROP {kind} "{name}"')
        self.ledger = Ledger(self.ledger.root)
        with self.ledger.transaction() as db:
            self.assertEqual(query(db, 0, "evidence")["items"][0]["text"], "before-snapshot")
            self.assertEqual(query_changes(db, 0)["items"], [])
        with self.assertRaisesRegex(MemoryFailure, "invalid_cursor"):
            self.poll(old)
