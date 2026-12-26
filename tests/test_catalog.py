from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase

from evernook import Event, EvidenceRef, Ledger, Privacy
from evernook.catalog import query
from evernook.memory import Draft, Memory
from evernook.models import MemoryFailure, encode


class CatalogTests(TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.ledger = Ledger.create(Path(temp.name) / "synthetic")
        self.writer = self.ledger.pair("demo", {"capture"})
        self.memory = Memory(self.ledger)

    def source(self, key, text="合成资料", *, level=Privacy.NORMAL, session="fixture", branch="main"):
        eid = self.ledger.capture(self.writer, Event(session, key, "user", text, privacy=level, branch=branch))
        return EvidenceRef(eid, 0, len(text), text)

    def read(self, resource, ceiling=0, **args):
        with self.ledger.transaction() as db:
            db.execute("PRAGMA query_only=ON")
            return query(db, ceiling, resource, **args)

    def publish(self, draft):
        key = self.memory.propose(draft)
        self.memory.owner_decide(key, accept=True)
        return key

    def test_evidence_and_sessions_keysets_filters_and_full_detail(self):
        long = "示例" * 400
        source = self.source("first", long)
        self.source("next", branch="topic")
        private = self.source("private", level=Privacy.PRIVATE, session="private")
        self.publish(Draft("soul", "tone", "合成风格", (source,)))
        with self.ledger.transaction() as db:
            receipt = db.execute("SELECT evidence FROM approval_intents").fetchone()[0]
        self.assertEqual(self.read("sessions")["total"], 2)
        first = self.read("sessions", limit=1)
        next_page = self.read("sessions", limit=1, cursor=first["next_cursor"])
        self.assertEqual([first["items"][0]["branch"], next_page["items"][0]["branch"]], ["main", "topic"])
        self.assertIsNone(next_page["next_cursor"])
        for key in [receipt, private.id, "missing"]:
            with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
                self.read("evidence_detail", id=key)
        self.ledger.init_vault("synthetic-passphrase")
        sealed = self.source("sealed", level=Privacy.SECRET, session="vault-only")
        self.assertNotIn("vault-only", encode(self.read("sessions", 1)))
        for resource in ("related", "evidence_detail"):
            with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
                self.read(resource, 1, id=sealed.id)
        self.assertEqual(self.read("evidence", 1)["total"], 3)
        detail = self.read("evidence_detail", id=source.id)
        self.assertEqual(detail["text"], long)
        self.assertEqual(detail["privacy"], 0)
        filtered = self.read("evidence", entry="demo", session="fixture", branch="main",
                             since=detail["recorded_at"], until=detail["recorded_at"])
        self.assertEqual(filtered["total"], 1)
        self.assertTrue(filtered["items"][0]["clipped"])
        self.ledger.hide(source.id)
        self.assertEqual(self.read("evidence", branch="main")["total"], 0)
        self.assertEqual(self.read("sessions")["total"], 1)

    def test_complete_current_distribution_and_opaque_keysets_under_new_inserts(self):
        ref = self.source("common")
        with self.ledger.transaction(write=True) as db:
            for i in range(61):
                self.memory._propose(db, Draft("episode", f"slot-{i}", f"合成摘要 {i}", (ref,)), materialize=True)
        self.assertEqual(self.read("distribution")["counts"]["episode"], 61)
        args = {"kind": "episode", "entry": "demo", "session": "fixture", "limit": 14}
        page = self.read("memories", **args)
        ids = [r["id"] for r in page["items"]]
        with self.ledger.transaction(write=True) as db:
            inserted = self.memory._propose(db, Draft("episode", "later", "新插入", (ref,)), materialize=True)
        while page["next_cursor"]:
            page = self.read("memories", cursor=page["next_cursor"], **args)
            ids.extend(r["id"] for r in page["items"])
        self.assertEqual(len(ids), 61)
        self.assertEqual(len(set(ids)), 61)
        self.assertNotIn(inserted, ids)
        self.assertEqual(self.read("distribution", branch="other")["total"], 0)
        item = self.read("memory_detail", id=inserted)
        self.assertEqual(self.read("memories", since=item["created_at"], until=item["created_at"])["total"], 1)
        self.assertEqual(self.read("distribution")["total"], 62)

    def test_memory_search_keeps_version_privacy_origin_and_cursor_filters(self):
        phrase = "竹影 AB-108"
        long = "画卷。" * 232 + phrase
        ref = self.source("before")
        old = self.publish(Draft("fact", "pass", "旧：" + phrase, (ref,)))
        self.publish(Draft("fact", "pass", "已经换成云门。", (self.source("after"),), action="change", target=old))
        source = self.source("independent", long)
        first = self.publish(Draft("episode", "display", long, (source,)))
        second = self.publish(Draft("episode", "ticket", phrase, (self.source("ticket"),)))
        private = self.publish(Draft("episode", "private", phrase, (self.source("secret", level=Privacy.PRIVATE),)))
        waiting = self.memory.propose(Draft("fact", "new", phrase, (ref,)))
        args = dict(search="竹影 Ab-108", entry="demo", limit=1)
        page = self.read("memories", **args)
        self.assertEqual(page["total"], 2)
        self.assertEqual(page["items"][0]["id"], second)
        tail = self.read("memories", **args, cursor=page["next_cursor"])
        self.assertIsNone(tail["next_cursor"])
        item, = tail["items"]
        self.assertEqual(item["id"], first)
        self.assertIn(phrase, item["text"])
        self.assertEqual(item["match_start"], long.index(phrase))
        self.assertEqual(item["match_end"], len(long))
        self.assertEqual(self.read("memories", state="pending", **args)["items"][0]["id"], waiting)
        self.assertEqual(self.read("memories", kind="fact", state="historical", **args)["items"][0]["id"], old)
        self.assertEqual(self.read("memories", branch="elsewhere", **args)["total"], 0)
        self.assertEqual(self.read("memories", 1, **args)["items"][0]["id"], private)
        self.ledger.hide(ref.id)
        self.assertEqual(self.read("memories", state="all", **args)["total"], 2)
        self.ledger.hide(source.id)
        self.assertEqual(self.read("memories", state="all", **args)["total"], 1)

    def test_basis_vs_citations_and_approval_provenance(self):
        ref = self.source("citation")
        basis = self.source("input", "时间背景", branch="background")
        adopted = self.publish(Draft("fact", "place", "合成地点", (ref,)))
        receipt = self.read("memory_detail", id=adopted)["approval_id"]
        with self.ledger.transaction(write=True) as db:
            summary = self.memory._propose(db, Draft("episode", "event", "合成日程", (ref,)), materialize=True,
                                           basis=frozenset((ref.id, basis.id, receipt)))
        details = self.read("memory_detail", id=summary)
        self.assertEqual({s["id"] for s in details["basis"]}, {ref.id, basis.id})
        self.assertEqual([(s["id"], s["start"], s["end"], s["quote"]) for s in details["sources"]],
                         [(ref.id, 0, len(ref.quote), ref.quote)])
        self.assertNotIn(receipt, encode(details))
        for eid, relation in [(ref.id, "citation"), (basis.id, "basis")]:
            found = next(m for m in self.read("related", id=eid)["items"] if m["id"] == summary)
            self.assertEqual(found["relation"], relation)
        self.assertEqual(self.read("memories", branch="background")["total"], 1)
        self.assertEqual(self.read("memories", entry="@owner")["total"], 0)
        with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
            self.read("related", id=receipt)
        with self.ledger.transaction() as db:
            body = db.execute("SELECT body FROM evidence WHERE id=?", (receipt,)).fetchone()[0]
        quoted_receipt = self.memory.propose(Draft("episode", "invalid", body,
                                                   (EvidenceRef(receipt, 0, len(body), body),)))
        with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
            self.read("memory_detail", id=quoted_receipt)
        self.ledger.hide(basis.id)
        self.assertNotIn(summary, encode(self.read("related", id=ref.id)))
        with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
            self.read("memory_detail", id=summary)
        self.ledger.hide(receipt)
        self.assertEqual(self.read("distribution")["total"], 0)

    def test_versions_security_and_effective_dependencies_on_legacy_ledger(self):
        ref = self.source("first")
        original = self.publish(Draft("fact", "route", "旧安排", (ref,)))
        action = self.publish(Draft("active", "go", "合成提醒", (ref,), fact_versions=(original,)))
        pending = self.memory.propose(Draft("soul", "style", "提案", (ref,)))
        self.assertEqual(self.read("memories", state="pending")["items"][0]["id"], pending)
        self.memory.owner_decide(pending, accept=False)
        self.assertEqual(self.read("memories", state="rejected")["items"][0]["id"], pending)
        with self.ledger.transaction(write=True) as db:
            db.execute("DROP TABLE action_facts")
        self.assertEqual(self.read("memory_detail", id=action)["fact_versions"], [original])
        self.assertEqual([r["id"] for r in self.read("fact_dependencies", id=action)["items"]], [original])
        # Read-only queries must not create the upgrade table.
        with self.ledger.transaction() as db:
            self.assertFalse(db.execute("SELECT 1 FROM sqlite_master WHERE name='action_facts'").fetchone())
        self.memory = Memory(self.ledger)
        secret = self.source("revision", level=Privacy.PRIVATE)
        newer = self.publish(Draft("fact", "route", "私有安排", (secret,), target=original, action="correct"))
        self.assertEqual(self.read("distribution")["total"], 0)
        self.assertEqual(self.read("fact_versions", slot="route")["items"][0]["state"], "historical")
        self.assertEqual([m["id"] for m in self.read("fact_versions", 1, slot="route")["items"]], [newer, original])
        for level in (0, 1):
            with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
                self.read("memory_detail", level, id=action)
        self.ledger.hide(secret.id, purge=True)
        self.assertEqual(self.read("distribution", 1)["total"], 0)

    def test_catalog_pages_use_constant_sql_and_seek_by_cursor(self):
        ref = self.source("scale")
        with self.ledger.transaction(write=True) as db:
            # One short synthetic summary and citation per slot. Give every row the same time to
            # exercise the ID tiebreaker, including the first item of each subsequent page.
            now = "2025-01-01T00:00:00.000000+00:00"
            db.executemany("""INSERT INTO memories(id,kind,slot,body,action,privacy,valid,known,state,decided)
                VALUES (?,'episode',?,'合成日程','assert',0,?,?,'active',?)""",
                ((f"memory-{i:05d}", f"slot-{i}", now, now, now) for i in range(5000)))
            db.execute("INSERT INTO refs SELECT id,?,0,? FROM memories", (ref.id, len(ref.quote)))
        with self.ledger.transaction() as db:
            statements = []
            db.set_trace_callback(statements.append)
            first = query(db, 0, "memories", limit=1)
            self.assertLessEqual(len(statements), 3)
            self.assertEqual(sum(s.lstrip().startswith("WITH") for s in statements), 1)
            self.assertEqual((first["total"], first["items"][0]["id"]), (5000, "memory-04999"))
            statements.clear()
            second = query(db, 0, "memories", limit=1, cursor=first["next_cursor"])
            self.assertLessEqual(len(statements), 4)
            self.assertEqual((second["total"], second["items"][0]["id"]), (5000, "memory-04998"))
            statements.clear()
            graph = query(db, 0, "graph", state="current", limit=20)
            self.assertEqual(sum(s.lstrip().startswith("WITH") for s in statements), 1)
            self.assertEqual((graph["total_memories"], graph["shown_memories"]), (5000, 20))
            db.set_trace_callback(None)
            # Re-verify cursor page uses the ordered seek index directly.
            statements.clear()
            db.set_trace_callback(statements.append)
            query(db, 0, "memories", limit=1, cursor=first["next_cursor"])
            db.set_trace_callback(None)
            plan = [r["detail"] for r in db.execute("EXPLAIN QUERY PLAN " + statements[-1])]
            self.assertTrue(any("SEARCH m USING INDEX catalog_memory_order" in step for step in plan), plan)

    def test_set_projection_matches_individual_visibility_and_classification(self):
        from evernook.catalog import _classifier, readable_memory

        ref = self.source("common")
        other = self.source("plan", "提醒我查看合成测试")
        private = self.source("local", level=Privacy.PRIVATE)
        approved = self.publish(Draft("fact", "location", "合成 A", (ref,)))
        action = self.publish(Draft("active", "uses", "合成事项", (ref,), fact_versions=(approved,)))
        proposal = self.memory.propose(Draft("soul", "style", "合成候选", (ref,)))
        self.memory.propose(Draft("care", "uncertain", "合成提示", (other,)))
        self.publish(Draft("user", "interest", "旧设置", (ref,)))
        self.memory.propose(Draft("user", "interest", "待确认的新设置", (other,)))
        with self.ledger.transaction(write=True) as db:
            self.memory._propose(db, Draft("active", "literal", other.quote, (other,)), materialize=True)
            self.memory._propose(db, Draft("episode", "has-basis", "合成摘要", (ref,)),
                                 materialize=True, basis=frozenset([other.id]))
        self.memory.owner_decide(proposal, accept=False)
        # Confirmations may govern a version but their raw text is never a public citation.
        receipt = self.read("memory_detail", id=approved)["approval_id"]
        with self.ledger.transaction() as db:
            body = db.execute("SELECT body FROM evidence WHERE id=?", (receipt,)).fetchone()[0]
        sensitive_fact = self.publish(Draft("fact", "receipt", "合成回执关联事实",
                                            (EvidenceRef(receipt, 0, len(body), body),)))
        dependent = self.publish(Draft("care", "receipt-dependent", "合成关联事项",
                                       (other,), fact_versions=(sensitive_fact,)))
        self.publish(Draft("episode", "expired", "过期摘要", (ref,), valid_at="2020-01-01T00:00:00+00:00",
                           expires_at="2021-01-01T00:00:00+00:00"))

        def verify():
            with self.ledger.transaction() as db:
                for ceiling in (0, 1):
                    classify = _classifier(db, ceiling)
                    expected = {row["id"]: classify(row) for row in db.execute("SELECT * FROM memories")
                                if readable_memory(db, ceiling, row["id"]) is not None}
                    for state in ("all", "current", "historical", "pending", "rejected", "adopted"):
                        rows = query(db, ceiling, "memories", state=state)
                        wanted = {key: status for key, status in expected.items() if state in ("all", status)
                                  or state == "adopted" and status in ("historical", "current")}
                        self.assertEqual({r["id"]: r["state"] for r in rows["items"]}, wanted)
                        self.assertEqual(rows["total"], len(wanted))
            return expected

        current = verify()
        self.assertEqual(current[action], "current")
        self.assertNotIn(dependent, current)
        self.assertNotIn(sensitive_fact, current)
        correction = self.publish(Draft("fact", "location", "合成 B", (private,), action="correct", target=approved))
        self.assertNotIn(action, verify())
        self.publish(Draft("fact", "location", "待定", (private,), action="dispute", target=correction))
        verify()
        self.ledger.hide(other.id)
        verify()
        self.ledger.hide(private.id, purge=True)
        verify()

    def test_invalid_shapes_fail_closed(self):
        for resource, args in [("unknown", {}), ("memories", {"state": []}), ("evidence", {"limit": True}),
                               ("sessions", {"cursor": []}), ("memories", {"kind": {}}), ("memory_detail", {}),
                               ("evidence", {"since": None}), ("evidence", {"session": "\ud800"}),
                               ("evidence", {"cursor": "eyJ4IjoiYSJ9"}), ("sessions", {"unverified": True})]:
            with self.subTest(resource=resource, args=args), self.assertRaises(MemoryFailure):
                self.read(resource, **args)
        for ceiling in (2, -1, True):
            with self.assertRaises(MemoryFailure):
                self.read("evidence", ceiling)

    def test_graph_projects_provenance_chains_and_respects_privacy_and_visibility(self):
        from evernook import consolidation

        self.ledger.ensure_tables(consolidation.TABLE)
        first = self.source("first", "合成展会在东门集合")
        second = self.source("second", "合成展会改到北门签到，编号 CY-123")
        bg = self.source("bg", "背景日程参考")
        private = self.source("priv", "私密备忘 X-999", level=Privacy.PRIVATE)

        f1 = self.publish(Draft("fact", "gate", "合成展会在东门集合", (first,), topic="工作项目"))
        f2 = self.publish(Draft("fact", "gate", "合成展会改到北门签到，编号 CY-123", (second,),
                                action="change", target=f1, topic="工作项目"))
        task = self.publish(Draft("active", "prep", "提前到北门核对签到台", (second,),
                                  fact_versions=(f2,), topic="工作项目"))
        with self.ledger.transaction(write=True) as db:
            ep1 = self.memory._propose(db, Draft("episode", "e1", "首次勘察东门", (first,), topic="共同经历"),
                                       materialize=True, basis=frozenset((first.id, bg.id)))
            ep2 = self.memory._propose(db, Draft("episode", "e2", "改签北门确认", (second,), topic="共同经历"),
                                       materialize=True)
            insight = self.memory._propose(db, Draft("insight", "gate-merge", "展会入口变更为北门", (first, second),
                                                     topic="共同经历"), materialize=True)
            db.execute("INSERT INTO dream_merges VALUES (?,?)", (insight, ep1))
            db.execute("INSERT INTO dream_merges VALUES (?,?)", (insight, ep2))
        self.publish(Draft("fact", "secret-slot", "私密事实 X-999", (private,), topic="工作项目"))

        graph = self.read("graph")
        node_ids = {n["id"] for n in graph["nodes"]}
        edges = {(e["source"], e["target"], e["relation"]) for e in graph["edges"]}
        self.assertIn("m:" + f1, node_ids)
        self.assertIn("m:" + f2, node_ids)
        self.assertIn("m:" + task, node_ids)
        self.assertIn("m:" + insight, node_ids)
        self.assertIn("e:" + first.id, node_ids)
        self.assertIn("e:" + bg.id, node_ids)
        self.assertIn("t:工作项目", node_ids)
        self.assertNotIn("X-999", encode(graph))
        self.assertNotIn("@owner", encode(graph))
        self.assertIn(("e:" + first.id, "m:" + f1, "cite"), edges)
        self.assertIn(("e:" + bg.id, "m:" + ep1, "basis"), edges)
        self.assertIn(("m:" + f1, "m:" + f2, "revise"), edges)
        self.assertIn(("m:" + f2, "m:" + task, "depend"), edges)
        self.assertIn(("m:" + ep1, "m:" + insight, "merge"), edges)
        self.assertIn(("t:工作项目", "m:" + f2, "topic"), edges)

        # Filtering by topic and current-only state narrows nodes cleanly.
        work_current = self.read("graph", topic="工作项目", state="current")
        work_ids = {n["raw_id"] for n in work_current["nodes"] if n["type"] == "memory"}
        self.assertEqual(work_ids, {f2, task})

        # Private ceiling sees private fact; hiding evidence removes dependent nodes/edges.
        self.assertIn("X-999", encode(self.read("graph", ceiling=1)))
        self.ledger.hide(bg.id)
        after_hide = self.read("graph")
        self.assertNotIn("e:" + bg.id, {n["id"] for n in after_hide["nodes"]})
        self.assertNotIn("m:" + ep1, {n["id"] for n in after_hide["nodes"]})

        # Invalid arguments fail closed.
        for bad in ({"limit": 0}, {"limit": 121}, {"limit": True}, {"topic": "不存在主题"}, {"state": "bad"},
                    {"focus_id": "missing"}, {"focus_id": private.id}):
            with self.subTest(bad=bad), self.assertRaises(MemoryFailure):
                self.read("graph", **bad)

    def test_graph_focus_id_locates_older_memory_or_evidence_beyond_recent_limit(self):
        old_ev = self.source("old-ev", "历史纸样编号 OLD-808")
        old_f1 = self.publish(Draft("fact", "old_code", "旧编号 OLD-808", (old_ev,), topic="工作项目"))
        old_ev2 = self.source("old-ev2", "更正为 NEW-909")
        old_f2 = self.publish(Draft("fact", "old_code", "新编号 NEW-909", (old_ev2,),
                                    action="change", target=old_f1, topic="工作项目"))
        old_task = self.publish(Draft("active", "old_task", "核对 NEW-909 纸样", (old_ev2,),
                                      fact_versions=(old_f2,), topic="工作项目"))
        # Add newer unrelated memories so the old chain falls outside limit=2.
        filler = self.source("filler", "近期无关记录")
        with self.ledger.transaction(write=True) as db:
            for i in range(6):
                self.memory._propose(db, Draft("episode", f"recent-{i}", f"近期摘要 {i}", (filler,)), materialize=True)

        recent_only = self.read("graph", limit=2)
        self.assertNotIn("m:" + old_f1, {n["id"] for n in recent_only["nodes"]})

        # Focusing on the older fact pulls its entire 3-hop chain (revision + dependent task + citations).
        focused = self.read("graph", focus_id=old_f1, limit=10)
        self.assertEqual(focused["focus"], "m:" + old_f1)
        f_ids = {n["id"] for n in focused["nodes"]}
        self.assertTrue({"m:" + old_f1, "m:" + old_f2, "m:" + old_task, "e:" + old_ev.id, "e:" + old_ev2.id} <= f_ids)
        self.assertNotIn("e:" + filler.id, f_ids)

        # Focusing directly on raw evidence (including an un-consolidated one) works cleanly.
        unlinked = self.source("raw-only", "独立未沉淀原话")
        ev_focused = self.read("graph", focus_id=unlinked.id)
        self.assertEqual(ev_focused["focus"], "e:" + unlinked.id)
        self.assertEqual([n["id"] for n in ev_focused["nodes"]], ["e:" + unlinked.id])

        # Hidden evidence or approval receipt fails closed with item_unavailable.
        receipt = self.read("memory_detail", id=old_f1)["approval_id"]
        with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
            self.read("graph", focus_id=receipt)
        self.ledger.hide(unlinked.id)
        with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
            self.read("graph", focus_id=unlinked.id)

    def test_graph_applies_final_limit_and_focus_filters_to_visible_revisions(self):
        first = self.source("first")
        old = self.publish(Draft("fact", "route", "旧路线", (first,), topic="工作项目"))
        new = self.publish(Draft("fact", "route", "新路线", (self.source("next"),),
                                 action="change", target=old, topic="日常生活"))

        def ids(graph):
            return [n["raw_id"] for n in graph["nodes"] if n["type"] == "memory"]

        for args, expected in (({}, new), ({"focus_id": old}, old), ({"focus_id": first.id}, old)):
            with self.subTest(args=args):
                result = self.read("graph", limit=1, **args)
                self.assertEqual(ids(result), [expected])
                self.assertEqual((result["shown_memories"], result["total_memories"], result["truncated"]),
                                 (1, 2, True))
        for filters in ({"state": "current"}, {"topic": "日常生活"}, {"kind": "episode"}):
            with self.subTest(filters=filters):
                with self.assertRaisesRegex(MemoryFailure, "item_unavailable"):
                    self.read("graph", focus_id=old, **filters)
                isolated = self.read("graph", focus_id=first.id, **filters)
                self.assertEqual([n["id"] for n in isolated["nodes"]], ["e:" + first.id])
                self.assertFalse(isolated["truncated"])
        current = self.read("graph", focus_id=new, state="current", kind="fact", limit=1)
        self.assertEqual(ids(current), [new])
        self.assertFalse(current["truncated"])
        self.assertEqual(set(ids(self.read("graph", focus_id=new, state="adopted"))), {old, new})

    def test_graph_ignores_private_and_withdrawn_neighbors_before_truncating(self):
        common = self.source("common")
        private = self.source("private", level=Privacy.PRIVATE)
        withdrawn = self.source("withdrawn")
        with self.ledger.transaction(write=True) as db:
            anchor = self.memory._propose(db, Draft("episode", "anchor", "公开", (common,)),
                                          draft_id="a", materialize=True)
        before = self.read("graph", focus_id=common.id, limit=1)
        with self.ledger.transaction(write=True) as db:
            for i in range(24):
                self.memory._propose(db, Draft("episode", f"other-{i}", "不可见", (common, private)),
                                     draft_id=f"b{i}", materialize=True)
            self.memory._propose(db, Draft("episode", "hidden", "撤回", (common, withdrawn)),
                                 draft_id="c", materialize=True)
        self.ledger.hide(withdrawn.id)
        self.assertEqual(self.read("graph", focus_id=common.id, limit=1), before)
        self.assertFalse(self.read("graph", focus_id=anchor, limit=1)["truncated"])
        self.assertTrue(self.read("graph", ceiling=1, focus_id=anchor, limit=1)["truncated"])
        sibling = self.publish(Draft("episode", "sibling", "第二条公开记忆", (common,)))
        focused = self.read("graph", focus_id=anchor, limit=2)
        self.assertEqual({n["raw_id"] for n in focused["nodes"] if n["type"] == "memory"},
                         {anchor, sibling})
        self.assertFalse(focused["truncated"])

    def test_graph_keeps_every_quote_range_for_the_same_evidence(self):
        source = self.source("several", "甲📚乙，丙丁")
        refs = (EvidenceRef(source.id, 4, 6, "丙丁"), EvidenceRef(source.id, 0, 3, "甲📚乙"))
        with self.ledger.transaction(write=True) as db:
            key = self.memory._propose(db, Draft("episode", "several", "两处引文", refs),
                                       materialize=True, basis=frozenset({source.id}))
        graph = self.read("graph", focus_id=source.id)
        edge, = [e for e in graph["edges"] if e["source"] == "e:" + source.id]
        self.assertEqual((edge["relation"], edge["target"], edge["start"], edge["end"]),
                         ("cite", "m:" + key, 0, 3))
        self.assertEqual(edge["ranges"], [[0, 3], [4, 6]])
