from __future__ import annotations

from dataclasses import replace
from collections.abc import Callable, Iterator
from pathlib import Path
import subprocess
import sys
import sqlite3
import struct
import math
from contextlib import closing, contextmanager
import tempfile
import threading
from typing import Any
import unittest
from unittest.mock import patch

from evernook import Access, Capture, Change, EmbeddingSpace, Event, MemoryFailure, MemoryRuntime, SemanticRecall, Source, initialize
from evernook.models import SearchHit
from evernook.purge import PurgeDecision, PurgeWorkflow
from evernook.semantic import _SemanticCandidates


class SyntheticEmbedding:
    space = EmbeddingSpace("synthetic-only", "v1", 3, "synthetic-digest", 64, 16)

    def __init__(self) -> None:
        self.calls: list[tuple[str, ...]] = []
        self.error: str | None = None
        self.hook: Callable[[], object] | None = None
        self.invalid: tuple[float, ...] | None = None
        self.none_for: str | None = None

    def embed(self, texts: tuple[str, ...], *, timeout: float, cancel: threading.Event | None = None) -> tuple[tuple[float, ...] | None, ...]:
        self.calls.append(texts)
        if self.hook:
            self.hook()
        if self.error:
            raise MemoryFailure(self.error)
        if self.invalid is not None:
            return tuple(self.invalid for _ in texts)
        return tuple(None if self.none_for is not None and self.none_for in text else
                     (1.0, 0.0, 0.0) if any(word in text for word in ("辛辣", "饮食偏好", "终点", "跨年承诺"))
                     else (0.0, 1.0, 0.0) if "账单" in text else (0.0, 0.0, 1.0) for text in texts)


class RoleEmbedding(SyntheticEmbedding):
    space = replace(SyntheticEmbedding.space, encoding='asymmetric-synthetic-v1')

    def __init__(self) -> None:
        super().__init__()
        self.roles: list[tuple[str, float, threading.Event | None]] = []

    def embed_documents(self, texts: tuple[str, ...], *, timeout: float, cancel: threading.Event | None = None) -> tuple[tuple[float, ...] | None, ...]:
        self.roles.append(('documents', timeout, cancel))
        return super().embed(texts, timeout=timeout, cancel=cancel)

    def embed_query(self, texts: tuple[str, ...], *, timeout: float, cancel: threading.Event | None = None) -> tuple[tuple[float, ...] | None, ...]:
        self.roles.append(('query', timeout, cancel))
        return super().embed(texts, timeout=timeout, cancel=cancel)


class SemanticTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory(prefix="evernook-semantic-")
        self.addCleanup(temporary.cleanup)
        self.config, self.access = initialize(Path(temporary.name) / "data", client_id="synthetic", entry="test")
        self.runtime = MemoryRuntime(self.config)
        self.backend = SyntheticEmbedding()
        self.workflow = SemanticRecall(self.runtime, self.backend)
        self.sequence = 0

    def save(self, text: str, when: str | None = "2021-01-01T00:00:00Z", *, sensitive: bool = False) -> str:
        self.sequence += 1
        return self.runtime.submit(self.access, Event(Source("test", "session", "main", str(self.sequence)),
            "user", self.sequence, when, "complete", text, sensitive)).message_id

    def test_candidate_index_preserves_recall_and_tracks_live_writes_and_controls(self) -> None:
        target = self.save("合成：特别喜欢辛辣。" * 15)
        self.save("合成：另一个辛辣食物。", when=None)
        self.save("合成投影。", sensitive=True)
        self.save("")
        generated = self.runtime.submit_capture(self.access, Capture(
            Event(Source("test", "session", "main", "generated"), "tool", 5, None, "complete", "合成辛辣食物。"),
            "tool_result", input_id=target, tool_name="evernook_memory_reflect"))
        self.runtime.refresh_lexical(self.access)
        self.workflow.refresh(self.access)
        def page() -> object:
            return self.workflow.recall(self.access, "辛辣食物", as_of="2025-01-01T00:00:00Z",
                                        recent_target_chars=64, limit=20)
        before = page()
        self.assertTrue(self.workflow.configure_candidate_index(self.access, enabled=True))
        self.workflow = SemanticRecall(MemoryRuntime(self.config), self.backend)
        self.assertEqual(self.workflow.status(self.access).source_messages, 2)
        scoped = self.workflow.recall(self.access, "辛辣食物", as_of="2025-01-01T00:00:00Z",
                                     since="2020-01-01T00:00:00Z", current_input_id=target)
        self.assertEqual(scoped.hits, ())
        self.assertNotIn(generated.message.message_id, {hit.evidence.message_id for hit in
            self.workflow.recall(self.access, "辛辣食物").hits})
        self.assertEqual(page(), before)
        self.save("合成：新的辛辣食物。", when="2024-12-31T00:00:00Z")
        instruction = self.save("合成：抑制。")
        self.runtime.change(self.access, Change("suppress-index-target", target, 1, "suppress", instruction, "合成"))
        during = page()
        self.assertTrue(self.workflow.configure_candidate_index(self.access, enabled=True, rebuild=True))
        self.assertEqual(page(), during)
        self.assertFalse(self.workflow.configure_candidate_index(self.access, enabled=False))
        self.assertEqual(page(), during)

    def test_candidate_index_maintenance_preserves_an_active_lexical_checkpoint(self) -> None:
        self.save("合成覆盖。" * 4)
        self.runtime.refresh_lexical(self.access)
        self.workflow.refresh(self.access)
        self.runtime.configure_lexical_id_acceleration(self.access, enabled=True)
        self.runtime.configure_lexical_checkpoint(self.access, enabled=True)
        for active, rebuild in ((True, False), (True, True), (False, False)):
            self.workflow.configure_candidate_index(self.access, enabled=active, rebuild=rebuild)
            self.assertTrue(self.runtime.lexical_checkpoint_enabled(self.access))

    def test_candidate_index_can_add_coverage_for_an_existing_source_and_time_pair(self) -> None:
        from evernook import recall_index

        name = "evernook_recall_chunk_version_v1"
        def coverage_index_exists() -> bool:
            with self.runtime._connection() as db:
                return db.execute("SELECT 1 FROM sqlite_schema WHERE name=? AND type='index'", (name,)).fetchone() is not None

        self.workflow.configure_candidate_index(self.access, enabled=True)
        self.assertFalse(coverage_index_exists())
        self.save("合成辛辣" * 100)
        self.workflow.refresh(self.access, limit=1)
        baseline = self.workflow.status(self.access)
        self.assertEqual((baseline.state, baseline.stored_vectors), ("behind", 1))
        self.assertTrue(self.workflow.candidate_index_enabled(self.access))
        self.assertFalse(coverage_index_exists())

        self.workflow.configure_candidate_index(self.access, enabled=True)
        self.assertTrue(coverage_index_exists())
        self.assertEqual(self.workflow.status(self.access), baseline)
        with self.runtime._connection() as db:
            db.execute(f"CREATE TRIGGER {name} AFTER UPDATE ON messages BEGIN SELECT 1; END")
            self.assertTrue(recall_index.enabled(db))
        for active in (True, False):
            with self.assertRaisesRegex(MemoryFailure, "recall_candidate_index_conflict"):
                self.workflow.configure_candidate_index(self.access, enabled=active)
        with self.runtime._connection() as db:
            db.execute(f"DROP TRIGGER {name}")
        self.workflow.configure_candidate_index(self.access, enabled=True, rebuild=True)
        self.assertTrue(coverage_index_exists())
        self.assertEqual(self.workflow.status(self.access), baseline)
        self.workflow.configure_candidate_index(self.access, enabled=False)
        self.assertFalse(coverage_index_exists())
        self.assertEqual(self.workflow.status(self.access), baseline)

    def test_candidate_index_preserves_the_span_for_tied_vector_chunks(self) -> None:
        message_id = self.save("合成辛辣" * 40)
        self.workflow.refresh(self.access)
        self.workflow.configure_candidate_index(self.access, enabled=True)
        from evernook import recall_index
        with self.runtime._connection() as db:
            db.execute(f"DROP INDEX {recall_index.BY_CHUNK_VERSION}")
            # Two refresh attempts may publish the first chunk last. Its
            # rowid order must not choose a different citation on equal scores.
            first = db.execute("SELECT * FROM semantic_chunks_v1 WHERE message_id=? AND start=0", (message_id,)).fetchone()
            db.execute("INSERT OR REPLACE INTO semantic_chunks_v1 VALUES(?,?,?,?,?,?,?)", tuple(first))

        baseline = self.workflow.recall(self.access, "饮食偏好", as_of="2025-01-01T00:00:00Z")
        self.assertGreater(baseline.semantic_scanned_chunks, 1)
        self.assertEqual(baseline.hits[0].evidence.spans[0].start, 0)
        self.workflow.configure_candidate_index(self.access, enabled=True)
        self.assertEqual(self.workflow.recall(self.access, "饮食偏好", as_of="2025-01-01T00:00:00Z"), baseline)

    def test_literal_channels_share_the_lexical_coverage_snapshot(self) -> None:
        from evernook import lexical_checkpoint

        latest = self.save("合成 风铃", when="2025-01-01T00:00:00Z")
        self.save("合成的旧风铃")
        self.runtime.refresh_lexical(self.access)
        for checkpoint_enabled in (False, True):
            with self.subTest(checkpoint=checkpoint_enabled):
                if checkpoint_enabled:
                    self.runtime.configure_lexical_id_acceleration(self.access, enabled=True)
                    self.runtime.configure_lexical_checkpoint(self.access, enabled=True)
                with patch.object(lexical_checkpoint, "search_state", wraps=lexical_checkpoint.search_state) as state:
                    page = self.workflow.recall(self.access, "合成 风铃", as_of="2025-01-02T00:00:00Z")
                self.assertEqual(state.call_count, 1)
                self.assertEqual(page.lexical.state, "ready")
                self.assertEqual(page.hits[0].evidence.message_id, latest)
                self.assertTrue({"exact", "lexical", "recent_lexical"}.issubset(page.hits[0].channels))

    def test_literal_fallback_cannot_reuse_coverage_after_the_snapshot_is_lost(self) -> None:
        target = self.save("合成：旧风铃")
        self.runtime.refresh_lexical(self.access)
        search_hits = self.runtime._search_hits

        for lose_snapshot in (False, True):
            with self.subTest(lose_snapshot=lose_snapshot):
                calls = 0

                def fail_first(db: sqlite3.Connection, *args: Any, **kwargs: Any) -> list[Any]:
                    nonlocal calls
                    calls += 1
                    if calls == 1:
                        if lose_snapshot:
                            db.execute("ROLLBACK")
                        raise sqlite3.OperationalError("synthetic lexical fault")
                    return search_hits(db, *args, **kwargs)

                with patch.object(self.runtime, "_search_hits", side_effect=fail_first):
                    if lose_snapshot:
                        with self.assertRaisesRegex(MemoryFailure, "storage_unavailable"):
                            self.workflow.recall(self.access, "风铃")
                        self.assertEqual(calls, 1)
                    else:
                        page = self.workflow.recall(self.access, "风铃")
                        self.assertIn("index_unavailable", page.degraded)
                        self.assertEqual(page.hits[0].evidence.message_id, target)

    def test_literal_coverage_fails_closed_if_the_status_read_loses_its_snapshot(self) -> None:
        self.save("合成：风铃")
        self.runtime.refresh_lexical(self.access)
        real_connect = sqlite3.connect

        class LoseCoverageSnapshot(sqlite3.Connection):
            def execute(self, sql: str, parameters: Any = (), /) -> sqlite3.Cursor:
                if sql.startswith("SELECT count(*),max(messages.received)"):
                    super().execute("ROLLBACK")
                    raise sqlite3.OperationalError("synthetic lexical coverage fault")
                return super().execute(sql, parameters)

        with patch("sqlite3.connect", side_effect=lambda *args, **kwargs: real_connect(
            *args, **kwargs, factory=LoseCoverageSnapshot
        )):
            with self.assertRaisesRegex(MemoryFailure, "storage_unavailable"):
                self.workflow.recall(self.access, "风铃")

    def test_partial_or_conflicting_candidate_index_uses_original_recall(self) -> None:
        from evernook import recall_index
        self.save("合成：喜欢辛辣。")
        self.runtime.refresh_lexical(self.access)
        self.workflow.refresh(self.access)
        def page() -> object:
            return self.workflow.recall(self.access, "饮食偏好", as_of="2025-01-01T00:00:00Z")
        baseline = page()
        self.workflow.configure_candidate_index(self.access, enabled=True)
        with self.runtime._connection() as db:
            db.execute(f"DROP INDEX {recall_index.BY_SOURCE}")
        self.assertFalse(self.workflow.candidate_index_enabled(self.access))
        self.assertEqual(page(), baseline)
        with self.runtime._connection() as db:
            db.execute(f"CREATE INDEX {recall_index.BY_SOURCE} ON messages(received)")
        self.assertFalse(self.workflow.candidate_index_enabled(self.access))
        self.assertEqual(page(), baseline)
        for enabled in (True, False):
            with self.assertRaisesRegex(MemoryFailure, "recall_candidate_index_conflict"):
                self.workflow.configure_candidate_index(self.access, enabled=enabled)

    def test_candidate_index_rejects_duplicate_schema_names_in_either_order(self) -> None:
        from evernook import recall_index
        self.workflow.configure_candidate_index(self.access, enabled=True)
        with self.runtime._connection() as db:
            name = recall_index.BY_SOURCE
            (definition,) = db.execute("SELECT sql FROM sqlite_master WHERE name=?", (name,)).fetchone()
            for trigger_first in (True, False):
                with self.subTest(trigger_first=trigger_first):
                    if trigger_first:
                        db.execute(f"DROP INDEX {name}")
                    db.execute(f"CREATE TRIGGER {name} AFTER UPDATE ON messages BEGIN SELECT 1; END")
                    if trigger_first:
                        db.execute(definition)
                    self.assertFalse(recall_index.enabled(db))
                    with self.assertRaisesRegex(MemoryFailure, "recall_candidate_index_conflict"):
                        recall_index.configure(db, enabled=False, rebuild=False)
                    db.execute(f"DROP TRIGGER {name}")
                    self.assertTrue(recall_index.enabled(db))

    def test_candidate_rebuild_failure_preserves_both_indexes_and_evidence(self) -> None:
        from evernook import recall_index
        original = self.save("合成可验证原文。")
        self.workflow.configure_candidate_index(self.access, enabled=True)
        real_connect = sqlite3.connect
        def connect(*args: Any, **kwargs: Any) -> sqlite3.Connection:
            db: sqlite3.Connection = real_connect(*args, **kwargs)
            db.set_authorizer(lambda action, name, _table, _schema, _trigger:
                sqlite3.SQLITE_DENY if action == sqlite3.SQLITE_CREATE_INDEX and name == recall_index.BY_TIME
                else sqlite3.SQLITE_OK)
            return db
        with patch("sqlite3.connect", side_effect=connect), self.assertRaisesRegex(MemoryFailure, "storage_unavailable"):
            self.workflow.configure_candidate_index(self.access, enabled=True, rebuild=True)
        self.assertTrue(self.workflow.candidate_index_enabled(self.access))
        self.assertEqual(self.workflow.status(self.access).source_messages, 1)
        self.assertIsNotNone(self.runtime.read(self.access, original))

    def test_semantic_paraphrase_fuses_with_lexical_and_references_exact_source(self) -> None:
        target = self.save("合成：小林喜欢辛辣的食物🙂。")
        self.save("合成：账单37.50元。")
        self.assertEqual(self.workflow.refresh(self.access).state, "ready")
        self.runtime.refresh_lexical(self.access)
        self.assertEqual(self.runtime.search(self.access, "饮食偏好").hits, ())
        result = self.workflow.recall(self.access, "饮食偏好", as_of="2026-10-30T00:00:00Z")
        self.assertEqual(result.hits[0].evidence.message_id, target)
        self.assertIn("semantic", result.hits[0].channels)
        for span in result.hits[0].evidence.spans:
            saved = self.runtime.read(self.access, target)
            assert saved is not None
            self.assertEqual(saved.event.text[span.start:span.end], span.text)
        literal = self.workflow.recall(self.access, "辛辣")
        self.assertIn("exact", literal.hits[0].channels)

    def test_current_receipt_is_excluded_before_fusion_in_built_and_unbuilt_channels(self) -> None:
        earlier = self.save("合成：喜欢辛辣的食物。")
        current = self.save("合成：饮食偏好是什么？")
        for indexed in (False, True):
            if indexed:
                self.workflow.refresh(self.access)
                self.runtime.refresh_lexical(self.access)
            result = self.workflow.recall(self.access, "饮食偏好", limit=1, current_input_id=current)
            self.assertNotIn(current, [hit.evidence.message_id for hit in result.hits])
            if indexed:
                self.assertEqual(result.hits[0].evidence.message_id, earlier)
                self.assertIn("semantic", result.hits[0].channels)
            else:
                self.assertEqual(result.hits, ())

    def test_partial_chunks_resume_after_restart_and_preserve_unicode_coordinates(self) -> None:
        target = self.save("甲🙂e\u0301" * 70 + "合成终点")
        status = self.workflow.refresh(self.access, limit=1)
        self.assertEqual((status.state, status.pending_messages), ("behind", 1))
        restarted = SemanticRecall(MemoryRuntime(self.config), self.backend)
        self.assertEqual(restarted.refresh(self.access).state, "ready")
        hit = restarted.recall(self.access, "饮食偏好").hits[0].evidence
        self.assertEqual(hit.message_id, target)
        self.assertIn("终点", hit.spans[0].text)
        self.assertEqual(restarted.refresh(self.access).indexed_messages, 1)

    def test_status_reports_actual_vectors_before_a_multichunk_message_is_complete(self) -> None:
        self.save("甲" * 160)  # 64/16 configured space: [0,64), [48,112), [96,160).
        initial = self.workflow.status(self.access)
        self.assertEqual(initial.stored_vectors, 0)
        partial = self.workflow.refresh(self.access, limit=1)
        self.assertEqual(partial.indexed_messages, 0)
        self.assertEqual(partial.stored_vectors, 1)
        restarted = SemanticRecall(MemoryRuntime(self.config), self.backend)
        complete = restarted.refresh(self.access)
        self.assertEqual(complete.indexed_messages, 1)
        self.assertEqual(complete.stored_vectors, 3)

    def test_status_and_recall_keep_legacy_vectors_without_a_failure_table(self) -> None:
        target = self.save("合成：特别喜欢辛辣。")
        self.assertEqual(self.workflow.refresh(self.access).state, "ready")
        database = self.config.parent / "memory.sqlite3"
        with closing(sqlite3.connect(database, isolation_level=None)) as db:
            db.execute("DROP TABLE semantic_failures_v1")
            schema_version = db.execute("PRAGMA user_version").fetchone()[0]

        restarted = SemanticRecall(MemoryRuntime(self.config), self.backend)
        status = restarted.status(self.access)
        self.assertEqual((status.state, status.indexed_messages, status.failed_chunks, status.stored_vectors),
                         ("ready", 1, 0, 1))
        page = restarted.recall(self.access, "饮食偏好")
        self.assertEqual([hit.evidence.message_id for hit in page.hits], [target])
        self.assertIn("semantic", page.hits[0].channels)
        with closing(sqlite3.connect(database)) as db:
            self.assertIsNone(db.execute("SELECT 1 FROM sqlite_master WHERE name='semantic_failures_v1'").fetchone())
            self.assertEqual(db.execute("PRAGMA user_version").fetchone()[0], schema_version)

    def test_sparse_recent_window_expands_by_content_dense_window_keeps_global_history(self) -> None:
        target = self.save("合成：跨年承诺，喜欢辛辣。")
        self.save("合成：近期短记录", "2026-10-29T00:00:00Z")
        self.workflow.refresh(self.access)
        sparse = self.workflow.recall(self.access, "饮食偏好", as_of="2026-10-30T00:00:00Z", recent_target_chars=100)
        self.assertTrue(sparse.recent_expanded)
        self.assertTrue(sparse.recent_since.startswith("2021-01-01"))
        self.assertEqual(sparse.hits[0].evidence.message_id, target)
        self.save("合成无关天气" * 30, "2026-10-29T12:00:00Z")
        self.workflow.refresh(self.access)
        dense = self.workflow.recall(self.access, "饮食偏好", as_of="2026-10-30T00:00:00Z", recent_target_chars=100)
        self.assertFalse(dense.recent_expanded)
        self.assertTrue(dense.recent_since.startswith("2026-10-23"))
        self.assertEqual([hit.evidence.message_id for hit in dense.hits], [target])
        self.assertNotIn("recent_semantic", dense.hits[0].channels)

    def test_unembeddable_chunk_is_marked_explicitly_and_never_blocks_the_queue(self) -> None:
        blocked = self.save("合成：无法向量化🙂🙂🙂")
        follower = self.save("合成：账单37.50元。")
        self.backend.none_for = "🙂🙂🙂"
        status = self.workflow.refresh(self.access)
        self.assertEqual((status.state, status.failed_chunks), ("ready", 1))
        self.assertEqual(status.indexed_messages, 2)
        calls = len(self.backend.calls)
        again = self.workflow.refresh(self.access)
        self.assertEqual(len(self.backend.calls), calls)  # Failure marks are excluded from pending: no re-embed churn.
        self.assertEqual(again.failed_chunks, 1)
        page = self.workflow.recall(self.access, "账单")
        self.assertIn(follower, [hit.evidence.message_id for hit in page.hits])
        self.assertNotIn(blocked, [hit.evidence.message_id for hit in page.hits])
        # New content re-embeds the piece and clears the recorded failure.
        evidence = self.save("合成：更正上一条记录")
        self.runtime.change(self.access, Change("synthetic-correct", blocked, 1, "correct", evidence, "synthetic"))
        self.backend.none_for = None
        healed = self.workflow.refresh(self.access)
        self.assertEqual(healed.failed_chunks, 0)
        self.assertEqual(healed.state, "ready")

    def test_empty_failure_space_skips_per_document_probes_and_other_spaces_still_count(self) -> None:
        target = self.save("合成：辛辣")
        active = self.workflow.refresh(self.access)
        alternate = SyntheticEmbedding()
        alternate.space = replace(alternate.space, revision="failure-test")
        alternate.none_for = "辛辣"
        other = SemanticRecall(self.runtime, alternate)
        self.assertEqual(other.refresh(self.access).failed_chunks, 1)
        statements: list[str] = []
        connection = self.runtime._connection

        @contextmanager
        def traced(**kwargs: Any) -> Iterator[sqlite3.Connection]:
            with connection(**kwargs) as db:
                db.set_trace_callback(statements.append)
                yield db

        with patch.object(self.runtime, "_connection", side_effect=traced):
            self.assertEqual(self.workflow.status(self.access), active)
        coverage = [sql for sql in statements if sql.startswith("SELECT count(DISTINCT message_id)")]
        self.assertEqual(len(coverage), 1)
        self.assertNotIn("FROM semantic_failures_v1 f", coverage[0])
        with self.runtime._connection() as db:
            db.execute("INSERT INTO semantic_failures_v1 VALUES (?,?,?,?,?,?)",
                       (self.backend.space.key, target, 0, 2, 1, "synthetic-stale"))
        self.assertEqual(self.workflow.status(self.access), active)
        self.assertEqual(other.status(self.access).failed_chunks, 1)

    def test_recent_window_returns_verified_rows_when_the_budget_fires_at_the_scan_limit(self) -> None:
        for index in range(257):
            self.save(f"合成：近期记录{index}", "2026-10-29T00:00:00Z")
        calls = {"count": 0}

        def check() -> float:
            calls["count"] += 1
            if calls["count"] == 257:
                raise MemoryFailure("recall_canceled")
            return 1.0

        with self.runtime._connection() as db:
            db.execute("BEGIN")
            since, expanded, chars, limited = self.workflow._recent(db, "2026-10-30T00:00:00Z", 8192, 7, check=check)
        self.assertTrue(limited)
        self.assertEqual(calls["count"], 256)  # The limit return precedes the 257th budget check.
        self.assertTrue(since.startswith("2026-10-23"))  # Dense recent content keeps the full 7-day floor.
        self.assertFalse(expanded)

    def test_unknown_and_future_times_remain_global_evidence_without_recent_labels(self) -> None:
        unknown = self.save("合成：跨年承诺未知时间", None)
        future = self.save("合成：跨年承诺计划", "2030-01-01T00:00:00Z")
        self.workflow.refresh(self.access)
        result = self.workflow.recall(self.access, "饮食偏好", as_of="2026-10-30T00:00:00Z")
        self.assertEqual({hit.evidence.message_id for hit in result.hits}, {unknown, future})
        self.assertTrue(all(not any(channel.startswith("recent_") for channel in hit.channels) for hit in result.hits))

    def test_model_failure_space_change_and_disabled_mode_return_literal_evidence_with_degradation(self) -> None:
        target = self.save("合成辛辣")
        self.workflow.refresh(self.access)
        self.backend.error = "embedding_timeout"
        result = self.workflow.recall(self.access, "辛辣")
        self.assertEqual(result.hits[0].evidence.message_id, target)
        self.assertIn("embedding_timeout", result.degraded)
        other = SyntheticEmbedding()
        other.space = replace(other.space, revision="v2")
        changed = SemanticRecall(self.runtime, other)
        self.assertEqual(changed.status(self.access).indexed_messages, 0)
        self.assertEqual(changed.recall(self.access, "饮食偏好").hits, ())
        self.assertEqual(changed.refresh(self.access).state, "ready")
        disabled = SemanticRecall(self.runtime).recall(self.access, "辛辣")
        self.assertEqual(disabled.hits[0].evidence.message_id, target)
        self.assertIn("semantic_disabled", disabled.degraded)

    def test_role_aware_backend_isolated_from_symmetric_space(self) -> None:
        target = self.save('合成辛辣')
        self.workflow.refresh(self.access)
        backend = RoleEmbedding()
        workflow = SemanticRecall(self.runtime, backend)
        assert workflow.space is not None and self.workflow.space is not None
        self.assertNotEqual(workflow.space.key, self.workflow.space.key)
        self.assertEqual(workflow.status(self.access).indexed_messages, 0)
        signal = threading.Event()
        self.assertEqual(workflow.refresh(self.access, timeout=20, cancel=signal).state, 'ready')
        page = workflow.recall(self.access, '饮食偏好', timeout=20, cancel=signal)
        self.assertEqual(page.hits[0].evidence.message_id, target)
        self.assertEqual([role for role, _, _ in backend.roles], ['documents', 'query'])
        self.assertTrue(all(0 < budget <= 20 and cancel is signal for _, budget, cancel in backend.roles))
        self.assertEqual(self.workflow.status(self.access).indexed_messages, 1)
        self.assertEqual(self.workflow.recall(self.access, '饮食偏好').hits[0].evidence.message_id, target)

    def test_incomplete_or_unversioned_role_backend_is_rejected(self) -> None:
        class Partial(SyntheticEmbedding):
            def embed_query(self, texts: tuple[str, ...], *, timeout: float, cancel: threading.Event | None = None) -> tuple[tuple[float, ...] | None, ...]:
                return super().embed(texts, timeout=timeout, cancel=cancel)

        with self.assertRaisesRegex(MemoryFailure, 'invalid_embedding_backend'):
            SemanticRecall(self.runtime, Partial())
        backend = RoleEmbedding()
        backend.space = SyntheticEmbedding.space
        with self.assertRaisesRegex(MemoryFailure, 'invalid_embedding_backend'):
            SemanticRecall(self.runtime, backend)

    def test_symmetric_backend_cannot_claim_role_aware_vector_space(self) -> None:
        self.save('合成：喜欢辛辣')
        symmetric = SyntheticEmbedding()
        symmetric.space = RoleEmbedding.space
        self.assertEqual(symmetric.space.key, RoleEmbedding.space.key)
        with self.assertRaisesRegex(MemoryFailure, 'invalid_embedding_backend'):
            SemanticRecall(self.runtime, symmetric)
        role_aware = SemanticRecall(self.runtime, RoleEmbedding())
        self.assertEqual(role_aware.status(self.access).indexed_messages, 0)

    def test_role_aware_document_cancellation_cannot_publish_stale_vectors(self) -> None:
        self.save('合成辛辣')
        backend = RoleEmbedding()
        workflow = SemanticRecall(self.runtime, backend)
        signal = threading.Event()
        backend.hook = signal.set
        with self.assertRaisesRegex(MemoryFailure, 'semantic_refresh_canceled'):
            workflow.refresh(self.access, cancel=signal)
        self.assertEqual(workflow.status(self.access).stored_vectors, 0)
        signal.clear()
        backend.hook = None
        self.assertEqual(workflow.refresh(self.access, cancel=signal).state, 'ready')

    def test_suppression_during_embedding_rolls_back_and_old_vectors_never_reappear(self) -> None:
        target = self.save("合成辛辣")
        evidence = self.save("合成：不再召回上一条")
        self.backend.hook = lambda: self.runtime.change(self.access, Change("synthetic-change", target, 1, "suppress", evidence, "synthetic"))
        with self.assertRaisesRegex(MemoryFailure, "stale_source"):
            self.workflow.refresh(self.access)
        self.backend.hook = None
        self.workflow.refresh(self.access)
        self.assertEqual(self.workflow.recall(self.access, "饮食偏好").hits, ())
        self.assertEqual(self.workflow.status(self.access).source_messages, 1)

    def test_existing_vectors_filter_suppression_and_no_query_cache_revives_evidence(self) -> None:
        target = self.save("合成辛辣")
        evidence = self.save("合成：不再召回上一条")
        self.workflow.refresh(self.access)
        self.assertTrue(self.workflow.recall(self.access, "饮食偏好").hits)
        self.runtime.change(self.access, Change("synthetic-change", target, 1, "suppress", evidence, "synthetic"))
        self.assertEqual(self.workflow.recall(self.access, "饮食偏好").hits, ())
        status = self.workflow.status(self.access)
        self.assertEqual((status.state, status.source_messages, status.indexed_messages, status.stored_vectors),
                         ("ready", 1, 1, 2))

    def test_suppression_during_recall_does_not_report_complete_no_match(self) -> None:
        target = self.save("合成：辛辣")
        confirmation = self.save("合成：确认不再召回上一条")
        self.runtime.refresh_lexical(self.access)
        self.workflow.refresh(self.access)
        baseline = self.workflow.recall(self.access, "辛辣")
        self.assertEqual([hit.evidence.message_id for hit in baseline.hits], [target])
        self.assertEqual(baseline.degraded, ())

        other = MemoryRuntime(self.config)
        self.backend.hook = lambda: other.change(
            self.access, Change("recall-hide", target, 1, "suppress", confirmation, "synthetic"))
        result = self.workflow.recall(self.access, "辛辣")
        self.assertEqual(result.hits, ())
        self.assertEqual(result.evidence_state, "incomplete")
        self.assertIn("source_changed_during_recall", result.degraded)

        self.backend.hook = None
        self.assertEqual(self.workflow.recall(self.access, "辛辣").evidence_state, "no_matching_evidence")

    def test_purge_during_recall_allows_lower_ranked_current_evidence(self) -> None:
        target = self.save("合成：辛辣")
        keeper = self.save("合成：饮食偏好")
        purge = PurgeWorkflow(MemoryRuntime(self.config))
        preview = purge.preview(self.access, "recall-purge", (target,))
        confirmation = self.save("合成：确认彻底删除预览来源")
        self.runtime.refresh_lexical(self.access)
        self.workflow.refresh(self.access)
        baseline = self.workflow.recall(self.access, "辛辣", limit=1)
        self.assertEqual([hit.evidence.message_id for hit in baseline.hits], [target])

        self.backend.hook = lambda: purge.purge(self.access, PurgeDecision(preview.request_id, confirmation))
        result = self.workflow.recall(self.access, "辛辣", limit=1)
        self.assertEqual([hit.evidence.message_id for hit in result.hits], [keeper])
        self.assertEqual(result.evidence_state, "candidates")
        self.assertIn("source_changed_during_recall", result.degraded)
        self.assertIsNone(self.runtime.read(self.access, target))

    def test_projections_protected_queries_and_invalid_vectors_never_reach_success(self) -> None:
        protected = self.save("synthetic opaque protected", sensitive=True)
        self.runtime.refresh_lexical(self.access)
        self.assertEqual(self.workflow.refresh(self.access).source_messages, 0)
        self.assertEqual(self.backend.calls, [])
        self.assertEqual([hit.message_id for hit in self.runtime.search(self.access, "protected").hits], [protected])
        page = self.workflow.recall(self.access, "protected")
        self.assertEqual((page.hits, page.evidence_state, page.degraded), ((), "no_matching_evidence", ()))
        calls = len(self.backend.calls)
        with self.assertRaisesRegex(MemoryFailure, "protected_query"):
            self.workflow.recall(self.access, "password=synthetic-secret")
        self.assertEqual(len(self.backend.calls), calls)
        self.save("合成辛辣")
        for invalid in [(0.0, 0.0, 0.0), (float("nan"), 0.0, 1.0), (1.0,)]:
            self.backend.invalid = invalid
            with self.assertRaisesRegex(MemoryFailure, "invalid_embedding"):
                self.workflow.refresh(self.access)
            self.assertEqual(self.workflow.status(self.access).indexed_messages, 0)

    def test_embedding_holds_no_write_transaction_and_every_operation_authenticates(self) -> None:
        self.save("合成辛辣")
        self.backend.hook = lambda: self.save("合成：并发新消息")
        self.workflow.refresh(self.access)
        self.backend.hook = None
        pending = self.workflow.status(self.access).pending_messages
        assert pending is not None
        self.assertGreater(pending, 0)
        wrong = Access(self.access.client_id, "synthetic-wrong-token")
        calls = len(self.backend.calls)
        for operation in (lambda: self.workflow.status(wrong), lambda: self.workflow.refresh(wrong),
                          lambda: self.workflow.recall(wrong, "饮食偏好")):
            with self.assertRaisesRegex(MemoryFailure, "unauthorized"):
                operation()
        self.assertEqual(len(self.backend.calls), calls)

    def test_process_exit_before_or_after_vector_commit_recovers_without_losing_original(self) -> None:
        worker = Path(__file__).with_name("crash_worker.py")
        interrupted = subprocess.run([sys.executable, str(worker), str(self.config), "semantic_before_commit"],
                                     capture_output=True, timeout=30)
        self.assertEqual(interrupted.returncode, 86, interrupted.stderr)
        self.assertEqual(self.workflow.status(self.access).indexed_messages, 0)
        self.assertEqual(self.runtime.status(self.access).messages, 1)
        self.assertEqual(self.workflow.refresh(self.access).state, "ready")
        committed = subprocess.run([sys.executable, str(worker), str(self.config), "semantic_after_commit"],
                                   capture_output=True, timeout=30)
        self.assertEqual(committed.returncode, 87, committed.stderr)
        self.assertEqual(self.workflow.status(self.access).indexed_messages, 1)
        self.assertEqual(len(self.workflow.recall(self.access, "合成中断片段").hits), 1)

    def test_unavailable_semantic_metadata_does_not_block_literal_evidence(self) -> None:
        target = self.save("合成辛辣")
        self.workflow.refresh(self.access)
        with closing(sqlite3.connect(self.config.parent / "memory.sqlite3")) as db:
            db.execute("ALTER TABLE semantic_documents_v1 RENAME COLUMN chunk_count TO synthetic_broken_column")
        result = self.workflow.recall(self.access, "辛辣")
        self.assertEqual(result.hits[0].evidence.message_id, target)
        self.assertIn("semantic_unavailable", result.degraded)
        self.assertEqual(result.semantic.state, "unavailable")

    def test_full_history_candidate_beyond_ten_thousand_chunks_is_reachable(self) -> None:
        self.backend.space = replace(self.backend.space, chunk_size=32, overlap=31)
        self.workflow = SemanticRecall(self.runtime, self.backend)
        text = "x" * 10040 + "合成终点"
        target = self.save(text)
        self.workflow.refresh(self.access, limit=1)
        starts = list(range(0, len(text) - 31))
        positions = {0: (1., 0., 0.), 5002: (0., 1., 0.), starts[-1]: (0., 0., 1.)}
        with self.runtime._connection() as db:
            db.executemany("INSERT OR REPLACE INTO semantic_chunks_v1 VALUES (?,?,?,?,?,?,?)", [
                (self.backend.space.key, target, start, min(len(text), start + 32), 1, 1,
                 struct.pack("<3f", *positions.get(start, (-1 / math.sqrt(3),) * 3))) for start in starts])
            db.execute("UPDATE semantic_documents_v1 SET chunk_count=?", (len(starts),))
        result = self.workflow.recall(self.access, "合成第三类查询", as_of="2026-10-30T00:00:00Z", recent_target_chars=1)
        self.assertEqual(result.hits[0].evidence.message_id, target)
        self.assertGreater(result.hits[0].evidence.spans[0].start, 9999)
        self.assertFalse(result.semantic_scan_limited)
        for position, vector in positions.items():
            candidates = self.workflow._semantic(self.access, vector, since=None, until=None, minimum=.4)
            self.assertEqual(candidates.global_hits[0][0].spans[0].start, position)
            self.assertEqual(candidates.scanned, len(starts))

    def test_long_input_keeps_explicit_intent_and_checks_the_entire_original(self) -> None:
        target = self.save("合成：辛辣的食物")
        self.workflow.refresh(self.access)
        result = self.workflow.recall(self.access, "irrelevant " * 100 + "最终问题：饮食偏好？", query_intent="饮食偏好")
        self.assertEqual(result.hits[0].evidence.message_id, target)
        calls = len(self.backend.calls)
        with self.assertRaisesRegex(MemoryFailure, "protected_query"):
            self.workflow.recall(self.access, "password=synthetic-secret " + "x" * 400, query_intent="饮食偏好")
        self.assertEqual(len(self.backend.calls), calls)

    def test_bounded_tail_is_checked_again_before_embedding(self) -> None:
        from evernook.query_plan import plan_query
        from evernook.safety import credential_signal

        synthetic = "a" + "sk-" + "z" * 12 + " " + "x" * 240
        self.assertFalse(credential_signal(synthetic))
        self.assertTrue(credential_signal(plan_query(synthetic).query))
        self.save("合成：辛辣")
        self.workflow.refresh(self.access)
        calls = list(self.backend.calls)
        with self.assertRaisesRegex(MemoryFailure, "protected_query"):
            self.workflow.recall(self.access, synthetic)
        self.assertEqual(self.backend.calls, calls)

    def test_long_input_without_explicit_intent_discloses_bounded_tail_plan(self) -> None:
        target = self.save("合成：辛辣的食物")
        self.workflow.refresh(self.access)
        result = self.workflow.recall(self.access, "无关背景。" * 100 + "真正的问题：饮食偏好？")
        self.assertEqual(result.hits[0].evidence.message_id, target)
        self.assertIn("query_coverage_limited", result.degraded)
        assert result.query_plan is not None
        self.assertEqual(result.query_plan.kind, "bounded_tail")

    def test_optional_native_and_python_search_agree_without_a_second_index(self) -> None:
        self.save("合成：辛辣")
        self.save("合成：账单")
        self.workflow.refresh(self.access)
        native = self.workflow.recall(self.access, "饮食偏好")
        with patch("evernook.vector_distance.importlib.import_module", side_effect=ImportError):
            fallback = self.workflow.recall(self.access, "饮食偏好")
        self.assertEqual(native.hits, fallback.hits)
        self.assertEqual(fallback.semantic_search_backend, "python-exact")
        self.assertEqual(native.semantic_scanned_chunks, fallback.semantic_scanned_chunks)
        self.assertFalse(fallback.semantic_scan_limited)

    def test_sql_search_deduplicates_source_chunks_before_candidate_limit(self) -> None:
        first = self.save("辛辣" * 3300)
        second = self.save("合成：辛辣")
        while self.workflow.status(self.access).pending_messages:
            self.workflow.refresh(self.access)
        result = self.workflow.recall(self.access, "饮食偏好")
        self.assertEqual({hit.evidence.message_id for hit in result.hits}, {first, second})

    def test_sql_rank_counts_eligible_chunks_without_a_separate_source_scan(self) -> None:
        when = "2021-02-01T00:00:00Z"
        target = self.save("辛辣" * 49, when)  # Two chunks in this embedding space.
        self.save("合成：账单", when)  # Scanned, even below the similarity threshold.
        current = self.save("合成：当前输入辛辣", when)
        hidden = self.save("合成：已撤回辛辣", when)
        self.save("合成：更早的辛辣", "2020-01-01T00:00:00Z")
        self.save("合成：未知时间的辛辣", None)
        self.assertEqual(self.workflow.refresh(self.access).state, "ready")
        self.runtime.change(self.access, Change("semantic-hide", hidden, 1, "suppress", target, "synthetic"))

        statements: list[str] = []
        real_connect = sqlite3.connect

        def connect(*args: Any, **kwargs: Any) -> sqlite3.Connection:
            db: sqlite3.Connection = real_connect(*args, **kwargs)
            db.set_trace_callback(statements.append)
            return db

        with patch("sqlite3.connect", side_effect=connect):
            candidates = self.workflow._semantic(self.access, (1., 0., 0.),
                since="2021-01-01T00:00:00Z", until="2022-01-01T00:00:00Z", minimum=.4,
                recent=(when, "2021-02-02T00:00:00Z"), current_input_id=current)
        self.assertEqual([hit.message_id for hit, _ in candidates.global_hits], [target])
        self.assertEqual(candidates.recent_hits, candidates.global_hits)
        self.assertEqual(candidates.scanned, 3)
        scans = [sql for sql in statements if "FROM semantic_chunks_v1 c" in sql and "JOIN messages" in sql]
        self.assertEqual(len(scans), 1)

    def test_recall_shares_distance_calls_and_keeps_recent_candidates_outside_global_top(self) -> None:
        for index in range(101):
            self.save("辛辣" * 49 if index == 0 else f"合成：辛辣食品{index}")
        recent = self.save("合成：账单", "2025-01-01T00:00:00Z")
        while self.workflow.status(self.access).pending_messages:
            self.workflow.refresh(self.access)

        calls = 0

        def distance(db: sqlite3.Connection, vector: tuple[float, ...], *,
                     check: Callable[[], float] | None) -> tuple[str, bytes, str]:
            def cosine(raw: bytes, _: bytes) -> float:
                nonlocal calls
                calls += 1
                return 0.25 if struct.unpack("<3f", raw)[1] else 0.0

            db.create_function("counted_distance", 2, cosine)
            return "counted_distance", b"", "counted-test"

        for indexed in (False, True):
            with self.subTest(indexed=indexed):
                self.workflow.configure_candidate_index(self.access, enabled=indexed)
                calls = 0
                with patch("evernook.semantic.distance_function", side_effect=distance):
                    page = self.workflow.recall(self.access, "饮食偏好", as_of="2025-01-02T00:00:00Z",
                                                recent_target_chars=1, limit=10)
                self.assertEqual(calls, 103)
                self.assertEqual(page.semantic_scanned_chunks, calls)
                hits = {hit.evidence.message_id: hit for hit in page.hits}
                self.assertIn(recent, hits)
                self.assertEqual(hits[recent].channels, ("recent_semantic",))

    def test_physical_vector_scan_preserves_both_rankings_and_skips_ineligible_bad_blobs(self) -> None:
        old, now, later = ("2021-01-01T00:00:00Z", "2025-01-01T00:00:00Z", "2026-01-01T00:00:00Z")
        # More than 100 tied old sources fill the global list independently of
        # insertion order. A weaker recent source must still win its own channel.
        receipts = self.runtime.submit_many(self.access, tuple(
            Event(Source("test", "tied", "main", str(i)), "user", i, old, "complete", "合成辛辣。")
            for i in range(100)))
        tied = [r.message_id for r in receipts] + [self.save("合成辛辣。", old)]
        recent = self.save("合成账单。", now)
        unknown = self.save("合成账单。", None)
        hidden, stale, current = (self.save("合成辛辣。", now) for _ in range(3))
        while self.workflow.status(self.access).pending_messages:
            self.workflow.refresh(self.access)
        self.runtime.change(self.access, Change("physical-hide", hidden, 1, "suppress", recent, "synthetic"))
        with self.runtime._connection() as db:
            db.execute("UPDATE semantic_chunks_v1 SET content_version=0 WHERE message_id=?", (stale,))
            db.executemany("UPDATE semantic_chunks_v1 SET vector=x'00' WHERE message_id=?",
                           [(hidden,), (stale,), (current,)])

        def run(since: str | None, until: str | None) -> _SemanticCandidates:
            return self.workflow._semantic(self.access, (1., 0., 0.), since=since, until=until,
                                           recent=(now, later), minimum=-1, current_input_id=current)

        before = [run(None, None), run(now, later)]
        self.workflow.configure_candidate_index(self.access, enabled=True)
        statements: list[str] = []
        connection = self.runtime._connection

        @contextmanager
        def traced(**kwargs: Any) -> Iterator[sqlite3.Connection]:
            with connection(**kwargs) as db:
                db.set_trace_callback(statements.append)
                yield db

        with patch.object(self.runtime, "_connection", side_effect=traced):
            self.assertEqual(run(None, None), before[0])
            with patch("evernook.recall_index.single_chunk_space") as shape:
                self.assertEqual(run(now, later), before[1])
                run(now, None)
                run(None, later)
                shape.assert_not_called()
        self.assertEqual(sum("c.rowid=eligible.chunk_rowid" in sql for sql in statements), 1)
        all_time, focused = before
        self.assertEqual(all_time.scanned, len(tied) + 2)
        self.assertEqual([hit.message_id for hit, _ in all_time.global_hits], sorted(tied)[:100])
        self.assertEqual([hit.message_id for hit, _ in all_time.recent_hits], [recent])
        self.assertEqual(focused.scanned, 1)
        self.assertEqual(focused.global_hits, all_time.recent_hits)
        self.assertNotIn(unknown, [hit.message_id for hit, _ in focused.global_hits])

        for reason in ("recall_canceled", "recall_timeout"):
            statements.clear()

            def interrupt() -> float:
                if statements and "c.rowid=eligible.chunk_rowid" in statements[-1]:
                    raise MemoryFailure(reason)
                return 10.

            with self.subTest(reason=reason), patch.object(self.runtime, "_connection", side_effect=traced):
                with self.assertRaisesRegex(MemoryFailure, reason):
                    self.workflow._semantic(self.access, (1., 0., 0.), since=None, until=None,
                                            minimum=-1, check=interrupt)

    def test_physical_scan_proves_uniqueness_on_a_repaired_table_without_primary_key(self) -> None:
        from evernook import recall_index

        target = self.save("合成辛辣。")
        self.workflow.refresh(self.access)
        with self.runtime._connection() as db:
            db.execute("CREATE TABLE repaired_chunks AS SELECT * FROM semantic_chunks_v1")
            db.execute("DROP TABLE semantic_chunks_v1")
            db.execute("ALTER TABLE repaired_chunks RENAME TO semantic_chunks_v1")
        self.workflow.configure_candidate_index(self.access, enabled=True)
        with self.runtime._connection() as db:
            db.execute("UPDATE semantic_chunks_v1 SET start=1 WHERE message_id=?", (target,))
            self.assertTrue(recall_index.single_chunk_space(db, self.backend.space.key))
            db.execute("INSERT INTO semantic_chunks_v1 SELECT * FROM semantic_chunks_v1")
            self.assertFalse(recall_index.single_chunk_space(db, self.backend.space.key))

    def test_repaired_chunk_table_without_implicit_rowid_retains_exact_fallback(self) -> None:
        from evernook import recall_index

        self.save("合成辛辣。")
        self.save("合成账单。")
        self.workflow.refresh(self.access)

        def candidates() -> _SemanticCandidates:
            return self.workflow._semantic(self.access, (1., 0., 0.), since=None, until=None, minimum=-1)

        reference = candidates()
        self.workflow.configure_candidate_index(self.access, enabled=True)
        with self.runtime._connection() as db:
            schema = db.execute("SELECT sql FROM sqlite_schema WHERE name='semantic_chunks_v1'").fetchone()[0]
            db.execute("ALTER TABLE semantic_chunks_v1 ADD COLUMN RoWiD INTEGER DEFAULT 7")
            self.assertFalse(recall_index.single_chunk_space(db, self.backend.space.key))
        self.assertEqual(candidates(), reference)
        with self.runtime._connection() as db:
            db.execute(schema.replace("semantic_chunks_v1", "repaired_chunks") + " WITHOUT ROWID")
            db.execute("""INSERT INTO repaired_chunks SELECT space_id,message_id,start,end,
                state_version,content_version,vector FROM semantic_chunks_v1""")
            db.execute("DROP TABLE semantic_chunks_v1")
            db.execute("ALTER TABLE repaired_chunks RENAME TO semantic_chunks_v1")
        self.workflow.configure_candidate_index(self.access, enabled=True)
        with self.runtime._connection() as db:
            self.assertFalse(recall_index.single_chunk_space(db, self.backend.space.key))
        self.assertEqual(candidates(), reference)

    def test_sql_scan_rechecks_cancellation_and_preserves_its_error_code(self) -> None:
        self.save("辛辣" * 3300)
        while self.workflow.status(self.access).pending_messages:
            self.workflow.refresh(self.access)
        scanning = False
        real_connect = sqlite3.connect

        class CancelDuringScan(sqlite3.Connection):
            def execute(self, sql: str, parameters: Any = (), /) -> sqlite3.Cursor:
                nonlocal scanning
                scanning = "FROM semantic_chunks_v1 c" in sql and "JOIN messages" in sql
                try:
                    return super().execute(sql, parameters)
                finally:
                    scanning = False

        def connect(*args: Any, **kwargs: Any) -> sqlite3.Connection:
            db: sqlite3.Connection = real_connect(*args, **kwargs, factory=CancelDuringScan)
            return db

        def check() -> float:
            if scanning:
                raise MemoryFailure("recall_canceled")
            return 10.

        with patch("sqlite3.connect", side_effect=connect):
            for native in (True, False):
                with patch("evernook.vector_distance.importlib.import_module", side_effect=ImportError) if not native else patch.dict("os.environ", {}):
                    with self.assertRaisesRegex(MemoryFailure, "recall_canceled"):
                        self.workflow._semantic(self.access, (1., 0., 0.), since=None, until=None, minimum=.4, check=check)

    def test_corrupt_vector_does_not_count_as_complete_no_matching_evidence(self) -> None:
        self.save("合成：辛辣")
        self.workflow.refresh(self.access)
        with self.runtime._connection() as db:
            db.execute("UPDATE semantic_chunks_v1 SET vector=?", (struct.pack("<3f", 0., 0., 0.),))
        result = self.workflow.recall(self.access, "饮食偏好")
        self.assertTrue(result.degraded)
        self.assertEqual(result.evidence_state, "incomplete")

    def test_explicit_time_focus_filters_before_top_k_but_unknown_year_keeps_global_opportunity(self) -> None:
        old = self.save("合成：跨年承诺", "2019-01-01T00:00:00Z")
        current = self.save("合成：跨年承诺", "2025-01-01T00:00:00Z")
        unknown = self.save("合成：跨年承诺", None)
        self.workflow.refresh(self.access)
        focused = self.workflow.recall(self.access, "饮食偏好", since="2024-01-01T00:00:00Z", until="2026-01-01T00:00:00Z")
        self.assertEqual({hit.evidence.message_id for hit in focused.hits}, {current})
        unfocused = self.workflow.recall(self.access, "饮食偏好")
        self.assertEqual({hit.evidence.message_id for hit in unfocused.hits}, {old, current, unknown})

    def test_cancel_after_source_validation_prevents_small_batch_vector_or_failure_commit(self) -> None:
        self.save("合成辛辣")
        original_state = self.runtime._state
        for unembeddable in (False, True):
            canceled = threading.Event()
            def stop_after_validation(db: sqlite3.Connection, message_id: str) -> object:
                state = original_state(db, message_id)
                canceled.set()
                return state
            self.backend.none_for = "合成辛辣" if unembeddable else None
            with patch.object(self.runtime, "_state", side_effect=stop_after_validation):
                with self.assertRaisesRegex(MemoryFailure, "semantic_refresh_canceled"):
                    self.workflow.refresh(self.access, limit=1, cancel=canceled)
            status = self.workflow.status(self.access)
            self.assertEqual(status.stored_vectors, 0)
            self.assertEqual(status.failed_chunks, 0)

    def test_ready_keywords_retrieve_a_natural_question_below_the_semantic_threshold(self) -> None:
        target = self.save("合成：我在银叶桥学会了独木舟。")
        self.runtime.refresh_lexical(self.access)
        without_model = SemanticRecall(self.runtime)
        result = without_model.recall(self.access, "我在哪里学会水上划行？")
        self.assertEqual(result.hits[0].evidence.message_id, target)
        self.assertIn("keyword", result.hits[0].channels)
        confirmation = self.save("合成：确认不再召回")
        self.runtime.change(self.access, Change("keyword-hide", target, 1, "suppress", confirmation, "synthetic"))
        self.assertEqual(without_model.recall(self.access, "我在哪里学会水上划行？").hits, ())

    def test_capture_before_recall_retains_valid_indexed_keywords_and_reports_pending(self) -> None:
        target = self.save("合成：预算37元。")
        stale = self.save("合成：预算单草稿。")
        self.runtime.refresh_lexical(self.access)
        with self.runtime._connection() as db:
            db.execute("UPDATE lexical_docs SET content_version=0 WHERE message_id=?", (stale,))
        query = "我之前说的预算是多少来着？"
        current = self.save(query)
        recall = SemanticRecall(self.runtime)
        page = recall.recall(self.access, query, current_input_id=current)
        self.assertEqual(page.lexical.state, "behind")
        self.assertIn("index_behind", page.degraded)
        self.assertEqual([(hit.evidence.message_id, hit.channels) for hit in page.hits], [(target, ("keyword",))])
        confirmation = self.save("合成：确认隐藏旧金额。")
        self.runtime.change(self.access, Change("hide-partially-indexed", target, 1, "suppress", confirmation, "synthetic"))
        self.assertEqual(recall.recall(self.access, query, current_input_id=current).hits, ())

    def test_keyword_channel_filters_time_before_top_k_and_ignores_question_stopwords(self) -> None:
        old = self.save("合成：在银叶桥学会了独木舟。", "2019-01-01T00:00:00Z")
        new = self.save("合成：在星湖学会了独木舟。", "2025-01-01T00:00:00Z")
        self.runtime.refresh_lexical(self.access)
        recall = SemanticRecall(self.runtime)
        page = recall.recall(self.access, "我在哪里学会水上划行？", since="2024-01-01T00:00:00Z")
        self.assertEqual({hit.evidence.message_id for hit in page.hits}, {new})
        self.assertNotIn(old, [hit.evidence.message_id for hit in page.hits])
        self.assertEqual(recall.recall(self.access, "我在哪里？").hits, ())

    def test_duplicate_fts_rows_do_not_take_candidate_seats_or_add_rrf_votes(self) -> None:
        first = self.save("合成：学会。")
        second = self.save("合成：我曾在银叶桥旁的夏季训练营学会了独木舟。")
        self.runtime.refresh_lexical(self.access)
        with self.runtime._connection() as db:
            db.executemany("INSERT INTO lexical(message_id,terms) SELECT message_id,terms FROM lexical WHERE message_id=? LIMIT 1", [(first,)] * 110)
        self.assertEqual(self.runtime.lexical_status(self.access).state, "ready")
        result = SemanticRecall(self.runtime).recall(self.access, "我在哪里学会水上划行？")
        self.assertEqual({hit.evidence.message_id for hit in result.hits}, {first, second})
        self.assertTrue(all(hit.channels.count("keyword") == 1 for hit in result.hits))
        self.assertTrue(all(hit.score < .02 for hit in result.hits))

    def test_keyword_prefix_keeps_exact_ties_and_falls_back_for_sparse_eligibility(self) -> None:
        from evernook.lexical import index_terms

        old_date, recent_date = "2020-01-01T00:00:00Z", "2025-01-01T00:00:00Z"
        receipts = self.runtime.submit_many(self.access, tuple(
            Event(Source("test", "keyword-prefix", "main", str(number)), "user", number,
                  old_date if number < 60 else recent_date, "complete", "合成：风铃。")
            for number in range(80)
        )) + self.runtime.submit_many(self.access, tuple(
            Event(Source("test", "keyword-prefix", "main", str(number)), "user", number,
                  recent_date, "complete", "合成：风铃。")
            for number in range(80, 130)
        ))
        self.assertEqual(self.runtime.refresh_lexical_window(self.access, transaction_size=80).state, "ready")
        self.workflow.configure_candidate_index(self.access, enabled=True)
        all_ids = sorted(receipt.message_id for receipt in receipts)

        def keyword(*, since: str | None = None, until: str | None = None,
                    current: str | None = None) -> tuple[SearchHit, ...]:
            return self.workflow._keyword(self.access, "风铃", since=since, until=until,
                                          check=lambda: 10.0, current_input_id=current)

        statements: list[str] = []
        connection = self.runtime._connection

        @contextmanager
        def traced(**kwargs: Any) -> Iterator[sqlite3.Connection]:
            with connection(**kwargs) as db:
                db.set_trace_callback(statements.append)
                yield db

        def fell_back() -> bool:
            return any(sql.startswith("WITH ranked AS MATERIALIZED") for sql in statements)

        with patch.object(self.runtime, "_connection", side_effect=traced):
            with patch("evernook.semantic._KEYWORD_PREFIX_SIZE", 104):
                tied = keyword()
        self.assertEqual([hit.message_id for hit in tied], all_ids[:100])
        self.assertFalse(fell_back())

        recent_ids = sorted(receipt.message_id for receipt in receipts[60:])
        hidden, stale, current, stronger = recent_ids[:3] + recent_ids[-1:]
        self.runtime.change(self.access, Change("hide-keyword-prefix", hidden, 1, "suppress", stronger, "synthetic"))
        with self.runtime._connection() as db:
            db.execute("UPDATE lexical_docs SET content_version=content_version+1 WHERE message_id=?", (stale,))
            db.executemany("INSERT INTO lexical(message_id,terms) VALUES (?,?)",
                [(stronger, index_terms("风铃风铃"))] * 110)
        statements.clear()
        with patch.object(self.runtime, "_connection", side_effect=traced):
            with patch("evernook.semantic._KEYWORD_PREFIX_SIZE", 104):
                focused = keyword(since=recent_date, current=current)
        self.assertTrue(fell_back())
        with patch("evernook.semantic._KEYWORD_PREFIX_SIZE", 1):
            exact = keyword(since=recent_date, current=current)
        self.assertEqual(focused, exact)
        self.assertEqual([hit.message_id for hit in focused], [stronger, *recent_ids[3:-1]])
        exclusive_end = "2025-01-02T00:00:00Z"
        boundary_id = self.runtime.submit(self.access, Event(Source("test", "keyword-prefix", "main", "end"),
            "user", 131, exclusive_end, "complete", "合成：风铃。")).message_id
        self.runtime.refresh_lexical(self.access)
        statements.clear()
        with patch.object(self.runtime, "_connection", side_effect=traced):
            scoped = keyword(since=recent_date, until=exclusive_end, current=current)
        self.assertTrue(any("json_each" in sql for sql in statements))
        self.assertFalse(any(sql.startswith("WITH keyword_prefix") for sql in statements))
        with patch("evernook.semantic._KEYWORD_WINDOW_SOURCES", 4), patch("evernook.semantic._KEYWORD_PREFIX_SIZE", 1):
            exact = keyword(since=recent_date, until=exclusive_end, current=current)
        self.assertEqual(scoped, exact)
        self.assertNotIn(boundary_id, [hit.message_id for hit in scoped])

    def test_keyword_falls_back_if_an_ineligible_fts_row_cannot_be_scored(self) -> None:
        from evernook.lexical import index_terms

        target = self.save("合成：风铃。")
        self.runtime.refresh_lexical(self.access)
        with self.runtime._connection() as db:
            orphan = db.execute("INSERT INTO lexical(message_id,terms) VALUES (?,?)",
                                ("synthetic-orphan", index_terms("风铃"))).lastrowid
            db.execute("DELETE FROM lexical_docsize WHERE id=?", (orphan,))
        page = SemanticRecall(self.runtime).recall(self.access, "风铃")
        self.assertNotIn("keyword_unavailable", page.degraded)
        self.assertEqual(page.hits[0].evidence.message_id, target)
        self.assertIn("keyword", page.hits[0].channels)
        with self.runtime._connection() as db:
            db.execute("DELETE FROM lexical_docsize WHERE id IN (SELECT rowid FROM lexical WHERE message_id=?)", (target,))
        damaged = SemanticRecall(self.runtime).recall(self.access, "风铃")
        self.assertIn("keyword_unavailable", damaged.degraded)
        self.assertNotIn("keyword", damaged.hits[0].channels)


if __name__ == "__main__":
    unittest.main()
