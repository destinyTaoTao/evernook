from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase

from evernook import Event, EvidenceRef, Ledger, MemoryFailure, Privacy
from evernook.consolidation import history_candidates
from evernook.memory import Draft, Memory
from evernook.models import encode, timestamp
from evernook.prompt import compact_context, recall_markdown
from evernook.service import Application


class MemoryTests(TestCase):
    def test_directed_originals_do_not_recycle_unsolicited_assistant_identifiers(self):
        asked = self.evidence("画册交稿后缀确认了吗？")
        echo = self.evidence("画册交稿后缀用 `_D9K`。", role="assistant")
        neutral = self.evidence("画册规格是 12cm。", role="assistant")

        def directed(query):
            return self.memory.context(self.reader, query, deep=True, egress=True, matched_profiles=True)

        query = "画册 交稿后缀"
        plain = self.memory.context(self.reader, query, deep=True, egress=True)
        self.assertIn(echo.id, encode(plain))
        self.assertEqual({i["id"] for i in directed(query)["evidence"]}, {asked.id, neutral.id})
        self.assertNotIn(echo.id, encode(directed(query + " _D9K3")))
        self.assertIn(echo.id, encode(directed("_D9K")))
        self.assertEqual(self.ledger.read(self.reader, echo.id)["text"], echo.quote)
        with self.assertRaisesRegex(MemoryFailure, "not_found"):
            self.ledger.pin(self.writer, echo.id)
        original = self.evidence("封底的图案用 _F3V。")
        self.ledger.pin(self.writer, original.id)
        self.assertIn(original.id, {i["id"] for i in directed(query)["evidence"] if i["pinned"]})

    def test_directed_old_code_lookup_does_not_revive_a_later_assistant_echo(self):
        original = self.evidence("木盒收据号是 RC-735。")
        first = self.accept(Draft("fact", "receipt", original.quote, (original,)))
        repeated = self.ledger.capture_turn(self.writer, session="s", turn="asked-later",
                                             user="到前台了，报哪个号？", assistant="RC-735")
        echo = repeated["ids"]["assistant"]
        change = self.evidence("改为 NH-486。")
        current = self.accept(Draft("fact", "receipt", change.quote, (change,), action="correct", target=first))
        for deep, budget in ((True, 8192), (False, 640)):
            result = self.memory.context(self.reader, "RC-735", egress=True, matched_profiles=True,
                                         deep=deep, budget=budget)
            self.assertEqual([item["id"] for item in result["memories"]], [current])
            self.assertNotIn("RC-735", encode(result))
            self.assertNotIn(echo, encode(result))
            self.assertLessEqual(len(encode(result).encode()), budget)
        self.assertEqual(self.ledger.read(self.reader, echo)["text"], "RC-735")
        other = self.evidence("另一门票仍使用 RC-735。")
        exact = self.memory.context(self.reader, "RC-735", egress=True, matched_profiles=True, deep=True)
        self.assertIn(other.id, encode(exact))
        self.assertNotIn(echo, encode(exact))
        self.ledger.hide(original.id)
        self.assertNotIn(current, encode(self.memory.context(self.reader, "RC-735", egress=True, matched_profiles=True)))

    def test_directed_comparison_suppresses_only_replies_repeating_obsolete_or_unsolicited_codes(self):
        raw = self.evidence("收据号是 EH-321。")
        first = self.accept(Draft("fact", "receipt", raw.quote, (raw,)))
        stale = self.evidence("EH-321", role="assistant")
        change = self.evidence("收据改用 EH-654。")
        latest = self.accept(Draft("fact", "receipt", change.quote, (change,), action="change", target=first))
        current = self.evidence("收据号 EH-654，宽 12cm。", role="assistant")
        independent = self.evidence("另有入场券号 CC-408。", role="assistant")
        both = self.evidence("收据号 EH-654 或 EH-321。", role="assistant")
        for query in ("EH-321 和 EH-654 哪个有效？", "EH-654 还是 ｅｈ－３２１？", "只查 EH-654"):
            with self.subTest(query=query):
                pack = self.memory.context(self.reader, query, matched_profiles=True, egress=True, deep=True)
                self.assertEqual([m["id"] for m in pack["memories"]], [latest])
                self.assertNotIn("EH-321", encode(pack))
                self.assertIn(current.id, encode(pack))
        result = self.memory.context(self.reader, "EH-321 CC-408", matched_profiles=True, egress=True, deep=True)
        self.assertIn(independent.id, encode(result))
        self.assertNotIn(stale.id, encode(result))
        self.assertNotIn(both.id, encode(result))
        self.assertEqual(self.ledger.read(self.reader, both.id)["text"], both.quote)
        self.assertIn(stale.id, encode(self.memory.context(self.reader, "EH-321 EH-654", egress=True, deep=True)))

    def test_mixed_lookup_compares_only_codes_visible_on_each_side_of_a_revision(self):
        raw = self.evidence("编号 KC-450，附件 https://example.org/KK-501")
        first = self.accept(Draft("fact", "case", raw.quote, (raw,)))
        change = self.evidence("编号 KC-730，附件 https://example.org/KC-450")
        latest = self.accept(Draft("fact", "case", change.quote, (change,), action="correct", target=first))
        echo = self.evidence("KC-450", role="assistant")
        independent = self.evidence("KK-501", role="assistant")
        query = "KC-730 KC-450 KK-501"
        result = self.memory.context(self.reader, query, matched_profiles=True, egress=True, deep=True)
        self.assertIn(latest, encode(result))
        self.assertIn(independent.id, encode(result))
        self.assertNotIn(echo.id, encode(result))
        self.assertNotIn("KC-450", encode(result))
        self.assertNotIn("https://", encode(result))

    def test_directed_echoes_cannot_bypass_the_code_or_candidate_limit(self):
        raw = self.evidence("寄存编号 WL-709。" + "其他说明。" * 40)
        old = self.accept(Draft("fact", "storage", raw.quote, (raw,)))
        echo = self.evidence("WL-709", role="assistant")
        change = self.evidence("取件请用 KT-623。")
        self.accept(Draft("fact", "storage", change.quote, (change,), action="correct", target=old))
        many = "WL-709 " + " ".join(f"AA-{i}" for i in range(10, 18))
        with self.subTest(limit="codes"):
            result = self.memory.context(self.reader, many, egress=True, matched_profiles=True, deep=True)
            self.assertNotIn(echo.id, encode(result))
        other = self.evidence("WL-709")
        for i in range(33):
            self.accept(Draft("episode", f"other-{i}", other.quote, (other,)))
        with self.subTest(limit="candidates"):
            result = self.memory.context(self.reader, "WL-709", egress=True, matched_profiles=True, deep=True)
            self.assertEqual([item["id"] for item in result["evidence"]], [other.id])

    def test_withdrawing_latest_fact_does_not_restore_a_cross_turn_echo_of_an_old_code(self):
        raw = self.evidence("书架入库单号为 SH-141。")
        first = self.accept(Draft("fact", "shelf", raw.quote, (raw,)))
        echo = self.ledger.capture_turn(self.writer, session="s", turn="later",
                                         user="单号是多少？", assistant="SH-141")["ids"]["assistant"]
        fixed = self.evidence("更正，单号是 SH-242。")
        second = self.accept(Draft("fact", "shelf", fixed.quote, (fixed,), action="correct", target=first))
        latest = self.evidence("单号改为 SH-343。")
        self.accept(Draft("fact", "shelf", latest.quote, (latest,), action="change", target=second))
        self.ledger.hide(latest.id)
        for query, deep, budget in (("SH-141", False, 640), ("书架 SH-141 现在是哪个？", True, 8192)):
            with self.subTest(query=query):
                result = self.memory.context(self.reader, query, deep=deep, budget=budget, egress=True,
                                             matched_profiles=True)
                self.assertFalse(result["memories"])
                self.assertNotIn(echo, encode(result))
                self.assertNotIn("SH-141", encode(result))
        self.assertIn(echo, encode(self.memory.context(self.reader, "SH-141", egress=True)))
        self.assertEqual(self.ledger.read(self.reader, echo)["text"], "SH-141")
        independent = self.evidence("收件单用 SH-141。")
        result = self.memory.context(self.reader, "SH-141", egress=True, matched_profiles=True)
        self.assertEqual([item["id"] for item in result["evidence"]], [independent.id])
        self.ledger.pin(self.writer, raw.id)
        self.assertIn(raw.id, encode(self.memory.context(self.reader, "SH-141", egress=True, matched_profiles=True)))

    def test_reusing_a_retired_slot_does_not_reinstate_its_original_code(self):
        original = self.evidence("门卡用 KD-251")
        first = self.accept(Draft("fact", "door", original.quote, (original,)))
        echo = self.evidence("KD-251", role="assistant")
        closed = self.accept(Draft("fact", "door", "作废", (self.evidence("作废"),), action="retract", target=first))
        new = self.evidence("新门卡用 XC-623")
        second = self.accept(Draft("fact", "door", new.quote, (new,), action="change", target=closed))
        result = self.memory.context(self.reader, "KD-251", egress=True, matched_profiles=True)
        self.assertNotIn(echo.id, encode(result))
        again = self.evidence("门卡又换回 KD-251")
        latest = self.accept(Draft("fact", "door", again.quote, (again,), action="change", target=second))
        result = self.memory.context(self.reader, "KD-251", egress=True, matched_profiles=True)
        self.assertIn(latest, encode(result))
        self.assertIn(echo.id, encode(result))

    def test_stale_code_check_requires_an_eligible_fact_matching_the_whole_code(self):
        def selected(code, **kwargs):
            return encode(self.memory.context(self.reader, code, matched_profiles=True, egress=True, **kwargs))

        for i, mode in enumerate(("expired", "dispute", "retract", "private", "future", "hidden")):
            with self.subTest(mode=mode):
                code = f"SA-{450 + i}"
                echo = self.evidence(code, role="assistant")
                text = "寄件码为 " + code
                eid = self.ledger.capture(self.writer, Event("s", mode, "user", text,
                                          privacy=Privacy.PRIVATE if mode == "private" else Privacy.NORMAL))
                ref = EvidenceRef(eid, 0, len(text), text)
                valid = "2097-01-01T00:00:00Z" if mode == "future" else "2025-01-01T00:00:00Z"
                expires = "2025-03-01T00:00:00Z" if mode == "expired" else None
                first = self.memory.propose(Draft("fact", mode, text, (ref,), valid_at=valid, expires_at=expires))
                self.memory.owner_decide(first, accept=True)
                if mode in ("dispute", "retract"):
                    self.accept(Draft("fact", mode, "暂不使用", (self.evidence("暂不使用"),), action=mode, target=first))
                if mode == "hidden":
                    self.ledger.hide(eid)
                if mode in ("expired", "dispute", "retract"):
                    self.assertNotIn(echo.id, selected(code))
                    self.assertIn(echo.id, selected(code, exclude_evidence=eid))
                else:
                    self.assertIn(echo.id, selected(code))
                longer = self.evidence(code + "Z", role="assistant")
                self.assertIn(longer.id, selected(code + "Z"))

    def test_directed_originals_reserve_room_for_user_after_repeated_assistant_codes(self):
        raw = self.evidence("取件编号请用 JA-428。" + "说明。" * 20)
        for i in range(15):
            self.ledger.capture_turn(self.writer, session="echo", turn=str(i),
                                     user="帮忙看一下。", assistant=f"取件编号可能是 BY-{100+i}。")
        for deep in (False, True):
            result = self.memory.context(self.reader, "取件编号", deep=deep, egress=True, matched_profiles=True)
            self.assertEqual([item["id"] for item in result["evidence"]], [raw.id])

    def test_new_user_original_beats_other_projects_even_without_an_older_target_summary(self):
        for name in ("古琴排练", "手作课程"):
            self.memory.note(name + "的集合地点在南门。")
        target = self.evidence("枫桥纸展的集合地点在东门。")
        self.evidence("泥塑讲座的集合地点改在北门。")
        for query in ("枫桥纸展 集合地点", "枫桥纸展的集合地点在哪里？"):
            with self.subTest(query=query):
                pack = self.memory.context(self.reader, query, egress=True, matched_profiles=True)
                self.assertEqual([row["id"] for row in pack["evidence"]], [target.id])
                self.assertEqual(pack["memories"], [])

    def test_new_user_evidence_also_supplements_cited_episodes(self):
        query = "铜版画展的集合地点"
        sources = [self.evidence(query + "在" + gate + "。") for gate in ("前厅", "后院")]
        latest = self.evidence(query + "改到东侧。")
        # Delayed consolidation must not turn old source material into a newer event.
        for i, ref in enumerate(sources):
            self.accept(Draft("episode", f"episode-{i}", ref.quote, (ref,)))
        pack = self.memory.context(self.reader, query + "在哪里？", egress=True)
        self.assertEqual([row["id"] for row in pack["evidence"]], [latest.id])
        self.assertEqual(len(pack["memories"]), 2)
        self.assertTrue(all(row["kind"] == "episode" for row in pack["memories"]))

    def test_new_user_evidence_remains_visible_with_zero_one_or_two_older_notes(self):
        for count, name in enumerate(("青瓷展会", "木雕讲座", "写生环节")):
            query = name + "的集合地点"
            for gate in ("南门", "北门")[:count]:
                self.memory.note(query + "是" + gate + "。")
            turn = self.ledger.capture_turn(self.writer, session="demo", turn=str(count),
                                            user=query + "又改了，现在定在东门。", assistant="已记录。")
            for budget in (512, 1024, 16384):
                with self.subTest(notes=count, budget=budget):
                    pack = self.memory.context(self.reader, query, egress=True, matched_profiles=True, budget=budget)
                    self.assertEqual([row["id"] for row in pack["evidence"] if row["role"] == "user"][:1],
                                     [turn["ids"]["user"]])
                    self.assertLessEqual(len(encode(pack).encode()), budget)
                    self.assertFalse(any(item["kind"] == "fact" for item in pack["memories"]))
                    if budget == 16384:
                        self.assertEqual(len(pack["memories"]), count)
                        self.assertTrue(all(name in item["text"] for item in pack["memories"] + pack["evidence"]))

    def test_new_user_original_with_notes_is_directed_and_does_not_widen_topic_access(self):
        query = "青瓷展会的集合地点"
        for i in range(14):
            self.memory.note(query + f"在第{i}号门。")
        latest = self.evidence(query + "改成东门。")
        self.evidence(query + "应该在别处。", role="assistant")
        self.memory.note("木雕讲座的集合地点在南门。")
        for i in range(14):
            self.evidence(f"木雕讲座的集合地点在第{i}号厅。")
        for phrase in (query, "青瓷展会 集合地点"):
            for budget in (640, 2048, 16384):
                with self.subTest(query=phrase, budget=budget):
                    pack = self.memory.context(self.reader, phrase, egress=True, matched_profiles=True, budget=budget)
                    self.assertEqual([row["id"] for row in pack["evidence"]], [latest.id])
                    self.assertNotIn("木雕讲座", encode(pack))
                    self.assertLessEqual(len(encode(pack).encode()), budget)
        scoped = self.memory.context(self.reader, query, egress=True, deep=True, topic="共同经历")
        self.assertNotIn(latest.id, encode(scoped))

    def test_user_original_before_notes_obeys_visibility_time_and_revisions(self):
        query = "青瓷展会的集合地点"
        for gate in ("南门", "北门"):
            self.memory.note(query + "是" + gate + "。")
        old = self.evidence(query + "在石桥。")
        fact = self.accept(Draft("fact", "location", old.quote, (old,)))
        corrected = self.evidence("从一开始就在花园。")
        self.accept(Draft("fact", "location", corrected.quote, (corrected,), action="correct", target=fact))
        visible = self.evidence(query + "改到东门。")
        hidden = self.evidence(query + "已改到西门。")
        self.ledger.hide(hidden.id)
        self.ledger.capture(self.writer, Event("s", "secret-place", "user", query + "在水榭。", privacy=Privacy.PRIVATE))
        self.ledger.capture(self.writer, Event("s", "late-delivery", "user", query + "在东亭。",
                                              occurred_at="2020-01-01T00:00:00Z"))

        def recall(**options):
            return self.memory.context(self.reader, query, egress=True, matched_profiles=True, **options)

        self.assertEqual([row["id"] for row in recall()["evidence"]], [visible.id])
        self.assertNotIn(visible.id, encode(recall(exclude_evidence=visible.id)))
        self.ledger.hide(visible.id)
        self.assertEqual(recall()["evidence"], [])

    def test_new_user_original_checks_visible_text_and_preserves_full_deep_read(self):
        for gate in ("南门", "北门"):
            self.memory.note("青瓷展会的集合地点是" + gate + "。")
        query = "青瓷展会 集合地点"
        text = "还有几点细节。" * 100 + "青瓷展会的集合地点改到东门。"
        latest = self.evidence(text)
        self.evidence("https://example.invalid/青瓷展会 集合地点在西门。")
        short = self.memory.context(self.reader, query, egress=True, matched_profiles=True, budget=1024)
        self.assertLessEqual(len(encode(short).encode()), 1024)
        self.assertEqual([row["id"] for row in short["evidence"]], [latest.id])
        excerpt = short["evidence"][0]
        self.assertTrue(excerpt["excerpt"])
        self.assertIn("东门", excerpt["text"])
        self.assertEqual(excerpt["text"], text[excerpt["start"]:excerpt["end"]])
        full = self.memory.context(self.reader, query, egress=True, matched_profiles=True, deep=True)
        self.assertEqual([row["text"] for row in full["evidence"] if row["id"] == latest.id], [text])

    def test_action_with_separate_citation_checks_declared_fact_version(self):
        raw = self.evidence("集合地点在东门")
        gate = self.accept(Draft("fact", "gate", raw.quote, (raw,)))
        request = self.evidence("明天提醒我提前到集合地点")
        task = self.accept(Draft("active", "meet", "明天提前到东门", (request,), fact_versions=(gate,)))
        self.assertIn(task, {i["id"] for i in self.memory.context(self.reader, "")["active"]})
        new = self.evidence("集合地点改到西门")
        self.accept(Draft("fact", "gate", new.quote, (new,), action="change", target=gate))
        self.assertEqual(self.memory.context(self.reader, "")["active"], [])
        self.ledger.hide(new.id, purge=True)
        self.assertEqual(self.memory.context(self.reader, "")["active"], [])
        self.ledger.hide(raw.id, purge=True)
        with self.ledger.transaction() as db:
            self.assertIsNone(db.execute("SELECT 1 FROM memories WHERE id=?", (task,)).fetchone())
        self.assertEqual(self.ledger.read(self.reader, request.id)["text"], request.quote)

    def test_gate_correction_withdraws_only_dependent_active_item(self):
        location = self.evidence("合成场馆在东门集合")
        fact = self.accept(Draft("fact", "gate", location.quote, (location,)))
        dependent = self.accept(Draft("active", "meet", "明天提醒我到东门集合", (location,)))
        ticket = self.accept(Draft("active", "ticket", "明天买票", (self.evidence("明天买票"),)))
        # Reopen an existing ledger from before the fact-dependency table existed.
        with self.ledger.transaction(write=True) as db:
            db.execute("DROP TABLE action_facts")
        self.memory = Memory(Ledger(self.ledger.root))
        new = self.evidence("更正，合成场馆从一开始就在西门集合")
        correction = self.memory.propose(Draft("fact", "gate", new.quote, (new,), action="correct", target=fact))
        self.assertIn(dependent, {i["id"] for i in self.memory.context(self.reader, "")["active"]})
        self.memory.owner_decide(correction, accept=True)
        self.assertEqual(self.memory.fact(self.reader, "gate")["id"], correction)
        self.assertEqual([i["id"] for i in self.memory.context(self.reader, "")["active"]], [ticket])
        self.assertNotIn("东门", self.memory.export_views()["ACTIVE"].read_text(encoding="utf-8"))
        self.assertEqual(self.ledger.read(self.reader, location.id)["text"], location.quote)

    def test_complete_code_precedes_more_than_a_page_of_near_matches_across_hosts(self):
        original = self.evidence("梧桐交接时凭 ZX-613 去后门。")
        target = self.accept(Draft("fact", "hand-off", original.quote, (original,)))
        for i in range(1, 45):
            other = self.evidence(f"展览编号是 ZX-613{i}。")
            self.accept(Draft("fact", f"display-{i}", other.quote, (other,)))
        for query in ("ZX-613", "展览编号 ZX-613", "ZX-613 在哪里领", "查一下ＺＸ－６１３"):
            with self.subTest(query=query):
                bundle = self.memory.context(self.reader, query, budget=2048, deep=True, egress=True)
                self.assertEqual(bundle["memories"][0]["id"], target)
                self.assertEqual(bundle["evidence"][0]["id"], original.id)
                self.assertLessEqual(len(encode(bundle).encode()), 2048)

    def test_code_from_an_authorized_prior_version_promotes_only_its_current_value(self):
        old = self.evidence("旧名册凭 12-QX7 到内场。")
        previous = self.accept(Draft("fact", "credential", old.quote, (old,)))
        now = self.evidence("已改为新凭证 RT-549。")
        current = self.accept(Draft("fact", "credential", now.quote, (now,), action="change", target=previous))
        for n in range(35):
            fragment = self.evidence(f"12-QX7{n}")
            self.accept(Draft("episode", f"other-{n}", fragment.quote, (fragment,)))

        def recall(**options):
            return self.memory.context(self.reader, "查12-QX7", egress=True, deep=True, **options)

        for budget in (640, 2048):
            pack = recall(budget=budget)
            self.assertEqual(pack["memories"][0]["id"], current)
            self.assertNotIn(previous, encode(pack))
            self.assertNotIn(old.id, encode(pack))
            self.assertLessEqual(len(encode(pack).encode()), budget)
        direct = self.evidence("另一份独立凭证 12-QX7。")
        primary = self.accept(Draft("fact", "direct", direct.quote, (direct,)))
        self.assertEqual([m["id"] for m in recall()["memories"][:2]], [primary, current])
        for excluded in (old.id, now.id):
            self.assertNotIn(current, encode(recall(exclude_evidence=excluded)))
        self.ledger.hide(old.id)
        self.assertNotIn(current, encode(recall()))

    def test_only_raw_code_survives_when_shorter_summaries_match_just_the_prefix(self):
        original = self.evidence("这是一份简报。" * 19 + "凭 GK-629 领取蓝袋。")
        for n in range(6):
            decoy = self.evidence(f"GK-629{n}")
            self.accept(Draft("episode", f"other-{n}", decoy.quote, (decoy,)))
        for budget in (640, 1024, 1536):
            with self.subTest(budget=budget):
                pack = self.memory.context(self.reader, "GK-629", budget=budget, egress=True)
                self.assertIn(original.id, {r["id"] for r in pack["evidence"]})
                self.assertIn("GK-629 领取", pack["evidence"][0]["text"])
                self.assertLessEqual(len(encode(pack).encode()), budget)

    def test_code_in_long_original_wins_over_repeated_fragments_and_preserves_offsets(self):
        text = ("㍿📐 ZX-6138 梧桐取件登记编号。" * 190 +
                "再核对 https://example.com/ZX-613 后面的数据。" + "其它记录。" * 94 +
                "请凭ＺＸ－６１３去蓝门。" + "更多内容。" * 60)
        target = self.evidence(text)
        for n in range(20):
            self.evidence(f"梧桐取件登记编号 ZX-613{n}")
        for budget in (768, 1024, 2048):
            data = self.memory.context(self.reader, "梧桐取件登记编号 ZX-613", egress=True, budget=budget)
            excerpt = data["evidence"][0]
            self.assertEqual(excerpt["id"], target.id)
            self.assertTrue(excerpt["excerpt"])
            self.assertIn("凭ＺＸ－６１３去蓝门", excerpt["text"])
            self.assertEqual(excerpt["text"], text[excerpt["start"]:excerpt["end"]])
            self.assertLessEqual(len(encode(data).encode()), budget)
        self.ledger.hide(target.id)
        self.assertNotIn(target.id, encode(self.memory.context(self.reader, "ZX-613", egress=True)))

    def test_hybrid_and_small_budgets_keep_the_only_complete_code_ahead_of_near_matches(self):
        exact = self.evidence("合成北场门票为 KJ-861。")
        fact = self.accept(Draft("fact", "ticket", exact.quote, (exact,)))
        near = self.evidence("KJ-861-X")
        other = self.accept(Draft("episode", "similar", near.quote, (near,)))
        for budget in (512, 640, 2048):
            with self.subTest(budget=budget):
                result = self.memory.context(self.reader, "KJ-861", egress=True, budget=budget,
                                             vector_ids=(other, fact), deep=True)
                self.assertEqual(result["retrieval"], "hybrid")
                shown = [item["id"] for layer in ("memories", "evidence") for item in result[layer]]
                self.assertTrue(shown)
                self.assertIn(shown[0], {fact, exact.id})
                self.assertLessEqual(len(encode(result).encode()), budget)

    def test_code_prefers_the_right_visible_interval_inside_a_partially_retired_message(self):
        before = "北门取件登记编号 HW-7108。"
        obsolete = "原地点在灰庭。"
        after = "凭 HW-710 进入。"
        source = self.evidence(before + obsolete + after)
        quote = EvidenceRef(source.id, len(before), len(before + obsolete), obsolete)
        old = self.accept(Draft("fact", "venue", obsolete, (quote,)))
        new = self.evidence("地点改到橙庭。")
        self.accept(Draft("fact", "venue", new.quote, (new,), action="change", target=old))
        pack = self.memory.context(self.reader, "北门取件登记编号 HW-710", deep=True, egress=True)
        original, = pack["evidence"]
        self.assertEqual((original["text"], original["start"], original["end"]),
                         (after, len(before + obsolete), len(source.quote)))
        self.assertNotIn(obsolete, encode(pack))
        self.assertNotIn(source.id, encode(self.memory.context(
            self.reader, "HW-710", deep=True, egress=True, exclude_evidence=source.id)))

    def test_code_priority_never_uses_private_excluded_or_redacted_text(self):
        raw = self.evidence("联系地址 https://example.org/LB-448 上有附件。")
        masked = self.accept(Draft("fact", "masked", raw.quote, (raw,)))
        hidden = self.evidence("内场票 LB-448。")
        erased = self.accept(Draft("fact", "hidden", hidden.quote, (hidden,)))
        self.ledger.hide(hidden.id, purge=True)
        secured = self.ledger.capture(self.writer, Event("local", "private", "user", "LB-448", privacy=Privacy.PRIVATE))
        visible = self.evidence("外场票 LB-448。")
        public = self.accept(Draft("fact", "public", visible.quote, (visible,)))
        for n in range(34):
            clue = self.evidence(f"LB-448{n}")
            self.accept(Draft("episode", f"decoy-{n}", clue.quote, (clue,)))
        reader = self.ledger.pair("local", {"recall", "private"})
        cloud = self.memory.context(reader, "LB-448", egress=True, deep=True, budget=2048)
        self.assertEqual(cloud["memories"][0]["id"], public)
        self.assertEqual(cloud["evidence"][0]["id"], visible.id)
        for denied in (secured, erased, hidden.id, "https://", raw.id, masked):
            self.assertNotIn(denied, encode(cloud))
        local = self.memory.context(reader, "LB-448", egress=False, deep=True, exclude_evidence=visible.id)
        self.assertNotIn(visible.id, encode(local))
        self.assertNotIn(public, encode(local))
        self.assertEqual(local["memories"][0]["id"], masked)
        self.assertIn(secured, {item["id"] for item in local["evidence"]})

    def test_exact_lookup_returns_original_alongside_two_related_summaries(self):
        original = self.evidence("蓝色纸样盒的唯一编号是 EVC-621。")
        for i in range(2):
            note = self.evidence(f"蓝色纸样盒外观检查第{i}次")
            self.accept(Draft("episode", f"box{i}", note.quote, (note,)))
        bundle = self.memory.context(self.reader, "蓝色纸样盒唯一编号", egress=True)
        self.assertEqual(len(bundle["memories"]), 2)
        hit = next(row for row in bundle["evidence"] if row["id"] == original.id)
        self.assertEqual((hit["text"], hit["role"]), (original.quote, "user"))
        self.ledger.hide(original.id)
        after = self.memory.context(self.reader, "蓝色纸样盒唯一编号", egress=True)
        self.assertNotIn(original.id, {row["id"] for row in after["evidence"]})

    def test_current_recall_resolves_old_wording_without_granting_the_old_key(self):
        old = self.evidence("远岚剧团的服装领取点为青台 X13。")
        first = self.accept(Draft("fact", "stage", old.quote, (old,)))
        self.accept(Draft("episode", "prior-notes", old.quote, (old,)))
        new = self.evidence("改为白阁 P62。")
        current = self.accept(Draft("fact", "stage", new.quote, (new,), action="correct", target=first))
        query = "远岚剧团 服装领取点"
        for excluded in (None, old.id, new.id):
            bundle = self.memory.context(self.reader, query, egress=True, deep=True,
                                         exclude_evidence=excluded, vector_ids=(first,))
            self.assertEqual([m["fact_key"] for m in bundle["memories"]],
                             [] if excluded else ["fact:" + current])
            self.assertNotIn("X13", encode(bundle))
            self.assertNotIn(first, encode(bundle))
        scoped = self.memory.context(self.reader, query, egress=True, topic="事实资料", deep=True)
        self.assertEqual([m["id"] for m in scoped["memories"]], [current])
        self.assertNotIn("X13", encode(scoped))
        self.assertEqual(self.memory.context(self.reader, query, egress=True, topic="共同经历")["memories"], [])
        self.assertEqual(self.memory.context(self.reader, query, egress=True, topic="事实资料",
                                             exclude_evidence=old.id)["memories"], [])
        self.ledger.hide(new.id)
        self.assertFalse(self.memory.context(self.reader, query, egress=True)["memories"])
        self.assertNotIn("X13", encode(self.memory.context(self.reader, query, egress=True)))
        self.assertEqual(self.ledger.read(self.reader, old.id)["text"], old.quote)

    def test_current_recall_keeps_verified_subspans_and_omits_comparisons_from_revision_sources(self):
        first_part = "北辰赛场的取件柜编号是 NX12。"
        tag = "展台标签为 AY26。"
        source = self.evidence(first_part + tag)
        old = self.accept(Draft("fact", "cabinet", first_part, (source,)))
        other = EvidenceRef(source.id, len(first_part), len(source.quote), tag)
        self.accept(Draft("fact", "tag", "已登记标签", (other,)))
        self.accept(Draft("episode", "tag-notes", tag, (other,)))
        correction = self.evidence("北辰赛场的取件柜编号从 NX12 改成 BT53。另有一张独立票据 PJ73。")
        start = correction.quote.index("BT53")
        new = EvidenceRef(correction.id, start, start + 4, "BT53")
        self.accept(Draft("fact", "cabinet", "北辰赛场的取件柜编号是 BT53。", (new,), action="change", target=old))
        result = self.memory.context(self.reader, "北辰赛场 取件柜编号", egress=True, deep=True)
        self.assertNotIn("NX12", encode(result))
        self.assertIn("BT53", encode(result))
        self.assertIn("PJ73", encode(self.memory.context(self.reader, "独立票据", egress=True)))
        independent = self.memory.context(self.reader, "展台标签", egress=True, deep=True)
        hit, = independent["evidence"]
        self.assertEqual((hit["text"], hit["start"], hit["end"]), (tag, other.start, other.end))
        self.assertIn(tag, [item["text"] for item in independent["memories"]])
        self.assertEqual(self.ledger.read(self.reader, correction.id)["text"], correction.quote)

    def test_verbatim_revision_does_not_expand_a_partial_quote_into_a_comparison(self):
        old = self.evidence("鹭湾入口在北厅 K43。")
        first = self.accept(Draft("fact", "entry", old.quote, (old,)))
        raw = self.evidence("鹭湾入口由北厅 K43 改为南楼 D28，另有票据 TK92。")

        def span(quote):
            start = raw.quote.index(quote)
            return EvidenceRef(raw.id, start, start + len(quote), quote)

        current, ticket = span("南楼 D28"), span("另有票据 TK92。")
        self.accept(Draft("fact", "entry", raw.quote, (current,), action="change", target=first))
        self.accept(Draft("fact", "ticket", ticket.quote, (ticket,)))
        for ref in (current, ticket):
            with self.subTest(query=ref.quote):
                bundle = self.memory.context(self.reader, ref.quote, egress=True, deep=True)
                hit, = bundle["evidence"]
                self.assertEqual((hit["id"], hit["text"], hit.get("start"), hit.get("end")),
                                 (ref.id, ref.quote, ref.start, ref.end))
        self.assertEqual(self.memory.fact(self.reader, "entry")["text"], raw.quote)
        self.assertEqual(self.ledger.read(self.reader, raw.id)["text"], raw.quote)

    def test_verbatim_narrow_revision_remains_current_only_while_its_sources_are_visible(self):
        prior = self.evidence("北辰凭证原用 K43。")
        first = self.accept(Draft("fact", "pass", prior.quote, (prior,)))
        quote = "现用凭证 D28"
        prefix = "旧编号 K43。🎟 "
        raw = self.evidence(prefix + quote + "，请签到时领取。")
        narrow = EvidenceRef(raw.id, len(prefix), len(prefix) + len(quote), quote)
        support = self.evidence(quote)
        self.accept(Draft("fact", "pass", quote, (narrow, support), action="change", target=first))
        summary = self.accept(Draft("episode", "pass-note", quote, (narrow,)))

        def check(current, exclude=None):
            for topic in (None, "共同经历"):
                with self.subTest(topic=topic, current=current, exclude=exclude):
                    result = self.memory.context(self.reader, "D28", topic=topic, deep=True, egress=True,
                                                 exclude_evidence=exclude)
                    self.assertEqual(summary in {m["id"] for m in result["memories"]}, current)
                    hits = [(e["start"], e["end"], e["text"]) for e in result["evidence"] if e["id"] == raw.id]
                    self.assertEqual(hits, [(narrow.start, narrow.end, quote)] if current else [])
                    if topic is None:
                        counts = {m["topic"]: m["count"] for m in result["topic_index"]}
                        self.assertEqual(counts.get("共同经历", 0), int(current))

        check(True)
        check(False, support.id)
        check(True)
        self.ledger.hide(support.id)
        check(False)

    def test_same_narrow_range_with_a_different_revision_body_still_blocks_summaries(self):
        old = self.evidence("旧编号 K43。")
        prior = self.accept(Draft("fact", "pass", old.quote, (old,)))
        other = self.accept(Draft("fact", "other-pass", old.quote, (old,)))
        quote = "现用凭证 D28。"
        raw = self.evidence("旧编号 K43。" + quote)
        narrow = EvidenceRef(raw.id, len(old.quote), len(raw.quote), quote)
        self.accept(Draft("fact", "pass", quote, (narrow,), action="change", target=prior))
        summary = self.accept(Draft("episode", "pass-note", quote, (narrow,)))

        self.assertEqual([m["id"] for m in self.memory.context(
            self.reader, "", topic="共同经历", egress=True)["memories"]], [summary])
        self.accept(Draft("fact", "other-pass", "现用凭证 Z88。", (narrow,), action="change", target=other))
        for topic in (None, "共同经历"):
            with self.subTest(topic=topic):
                result = self.memory.context(self.reader, "D28", topic=topic, deep=True, egress=True)
                self.assertNotIn(summary, {m["id"] for m in result["memories"]})
                self.assertNotIn(raw.id, {e["id"] for e in result["evidence"]})
        result = self.memory.context(self.reader, "", egress=True)
        self.assertNotIn("共同经历", {m["topic"] for m in result["topic_index"]})

    def test_a_separate_old_range_on_a_verbatim_revision_source_stays_out_of_the_topic(self):
        old = self.evidence("旧编号 K43。")
        first = self.accept(Draft("fact", "pass", old.quote, (old,)))
        quote = "现用凭证 D28。"
        raw = self.evidence(old.quote + quote)
        narrow = EvidenceRef(raw.id, len(old.quote), len(raw.quote), quote)
        self.accept(Draft("fact", "pass", quote, (narrow,), action="change", target=first))
        current = self.accept(Draft("episode", "pass-note", quote, (narrow,)))
        stale_range = EvidenceRef(raw.id, 0, narrow.start, old.quote)
        stale = self.accept(Draft("episode", "old-note", stale_range.quote, (stale_range,)))

        for topic in (None, "共同经历"):
            with self.subTest(topic=topic):
                result = self.memory.context(self.reader, "凭证 D28", topic=topic, deep=True, egress=True)
                self.assertIn(current, {m["id"] for m in result["memories"]})
                self.assertNotIn(stale, {m["id"] for m in result["memories"]})
                hit, = [e for e in result["evidence"] if e["id"] == raw.id]
                self.assertEqual((hit["start"], hit["end"], hit["text"]), (narrow.start, narrow.end, quote))
        result = self.memory.context(self.reader, "", egress=True)
        counts = {m["topic"]: m["count"] for m in result["topic_index"]}
        self.assertEqual(counts["共同经历"], 1)

    def test_repeated_old_identifier_is_filtered_across_sentences(self):
        previous = self.evidence("The sample studio entrance was North Hall K43.")
        first = self.accept(Draft("fact", "entry", previous.quote, (previous,)))
        raw = self.evidence("North Hall K43 was the old entrance. It has moved to South Hall D28. "
                            "Ticket code TK92 is unchanged.")
        quote = "South Hall D28"
        start = raw.quote.index(quote)
        current = EvidenceRef(raw.id, start, start + len(quote), quote)
        self.accept(Draft("fact", "entry", raw.quote, (current,), action="change", target=first))
        for topic in (None, "事实资料"):
            with self.subTest(topic=topic):
                old = self.memory.context(self.reader, "North Hall K43", topic=topic, egress=True, deep=True)
                self.assertNotIn("K43", encode(old["evidence"]))
                ticket = self.memory.context(self.reader, "Ticket code TK92", topic=topic, egress=True, deep=True)
                hit, = ticket["evidence"]
                self.assertIn("TK92", hit["text"])
                self.assertEqual(raw.quote[hit["start"]:hit["end"]], hit["text"])

    def test_partial_revision_does_not_return_a_repeated_former_identifier(self):
        cases = (("12-AB9", "12-AB9"), ("24CD8", "24cd8"), ("EF-2790", "ef-2790"),
                 ("编号 12AB", "12ab"), ("QR‑914", "qr‑914"), ("编号９０‑ＡＢ７", "90‐ab7"),
                 ("Serial number: 12CD", "12cd"), ("80-ED1", "80‑ED1"),
                 ("Serial number is 12AZ", "12az"), ("编号为 37XY", "37xy"), ("12-CODE-1", "12-code-1"))
        for index, (code, repeated) in enumerate(cases):
            with self.subTest(code=code):
                slot = f"number-{index}"
                previous = f"OLD {code}."
                present = "NEW SH-4560."
                comparison = f"Previous number was {repeated}."
                raw = self.evidence(f"{previous} {present} {comparison}")
                before = EvidenceRef(raw.id, 0, len(previous), previous)
                start = len(previous) + 1
                after = EvidenceRef(raw.id, start, start + len(present), present)
                old = self.accept(Draft("fact", slot, previous, (before,)))
                current = self.accept(Draft("fact", slot, present, (after,), action="change", target=old))
                query = f"{comparison} {present}"

                for topic in (None, "事实资料"):
                    with self.subTest(topic=topic):
                        result = self.memory.context(self.reader, query, topic=topic, egress=True, deep=True)
                        self.assertIn(current, {m["id"] for m in result["memories"]})
                        hit, = (item for item in result["evidence"] if item["id"] == raw.id)
                        self.assertEqual((hit["start"], hit["end"], hit["text"]), (after.start, after.end, present))
                self.assertEqual(self.ledger.read(self.reader, raw.id)["text"], raw.quote)

    def test_partial_code_citation_cannot_renew_a_replaced_number(self):
        for index, (code, replacement, offset) in enumerate((("12-AB9", "12-AB90", 0), ("24CD8", "124CD8", 1))):
            with self.subTest(code=code):
                slot = f"gate-{index}"
                previous = self.evidence(f"Old identifier {code}.")
                first = self.accept(Draft("fact", slot, previous.quote, (previous,)))
                new = f"Current number is {replacement}."
                repeat = f"Previous number was {code}."
                raw = self.evidence(f"{new} {repeat}")
                start = raw.quote.index(replacement) + offset
                clipped = EvidenceRef(raw.id, start, start + len(code), code)
                current = self.accept(Draft("fact", slot, new, (clipped,), action="change", target=first))
                for topic in (None, "事实资料"):
                    result = self.memory.context(self.reader, repeat, topic=topic, egress=True, deep=True)
                    self.assertIn(current, {item["id"] for item in result["memories"]})
                    self.assertNotIn(raw.id, {item["id"] for item in result["evidence"]})
                self.assertEqual(self.ledger.read(self.reader, raw.id)["text"], raw.quote)

    def test_revision_with_trailing_space_keeps_the_next_independent_citation(self):
        prior = self.evidence("Old number 12-AB9.")
        first = self.accept(Draft("fact", "badge", prior.quote, (prior,)))
        changed = "New number 12-CD9. "
        separate = "Separate receipt 12-AB9. "
        raw = self.evidence(changed + separate)
        ref = EvidenceRef(raw.id, 0, len(changed), changed)
        self.accept(Draft("fact", "badge", changed, (ref,), action="change", target=first))
        receipt = EvidenceRef(raw.id, len(changed), len(raw.quote), separate)
        self.accept(Draft("fact", "ticket", separate, (receipt,)))
        item = self.accept(Draft("episode", "receipt", separate, (receipt,)))
        result = self.memory.context(self.reader, separate, egress=True, deep=True)
        self.assertIn(item, {hit["id"] for hit in result["memories"]})
        hit, = result["evidence"]
        self.assertEqual((hit["start"], hit["end"], hit["text"]), (receipt.start, receipt.end, separate))

    def test_quantities_with_units_do_not_block_an_unrelated_confirmed_receipt(self):
        units = (("12-kg", "12-kg"), ("12m²", "12m2"), ("2cm3", "2cm³"), ("12-lb", "12-lb"))
        for index, (unit, repeated) in enumerate(units):
            with self.subTest(unit=unit):
                slot = f"carrier-{index}"
                prior = self.evidence(f"Crate {unit} used carrier AB-90.")
                first = self.accept(Draft("fact", slot, prior.quote, (prior,)))
                changed = "New carrier SH-4560."
                separate = f"Move the separate {repeated} crate."
                raw = self.evidence(f"{changed} {separate}")
                ref = EvidenceRef(raw.id, 0, len(changed), changed)
                self.accept(Draft("fact", slot, changed, (ref,), action="change", target=first))
                receipt = EvidenceRef(raw.id, len(changed) + 1, len(raw.quote), separate)
                item = self.accept(Draft("episode", slot, separate, (receipt,)))
                for topic in (None, "共同经历"):
                    result = self.memory.context(self.reader, separate, egress=True, topic=topic, deep=True)
                    self.assertIn(item, {hit["id"] for hit in result["memories"]})
                    self.assertIn(separate, encode(result["evidence"]))

    def test_private_revision_cannot_retire_a_public_receipt_for_a_normal_reader(self):
        text = "Restricted label 19-AB7."
        key = self.ledger.capture(self.writer, Event("private", "one", "user", text, privacy=Privacy.PRIVATE))
        first = self.memory.propose(Draft("fact", "label", text, (EvidenceRef(key, 0, len(text), text),)))
        self.memory.owner_decide(first, accept=True)
        public = "Public notice."
        ticket = "Separate receipt 19-AB7."
        raw = self.evidence(f"{public} {ticket}")
        notice = EvidenceRef(raw.id, 0, len(public), public)
        revision = self.memory.propose(Draft("fact", "label", public, (notice,), action="change", target=first))
        self.memory.owner_decide(revision, accept=True)
        quote = EvidenceRef(raw.id, len(public) + 1, len(raw.quote), ticket)
        episode = self.accept(Draft("episode", "receipt", ticket, (quote,)))
        for topic in (None, "共同经历"):
            result = self.memory.context(self.reader, ticket, egress=True, deep=True, topic=topic)
            self.assertIn(episode, {item["id"] for item in result["memories"]})
            self.assertIn(ticket, encode(result["evidence"]))
            for restricted in (first, revision, key, text):
                self.assertNotIn(restricted, encode(result))
        app = Application(self.ledger)
        self.assertEqual([row["id"] for row in app.read_topic(self.reader, "共同经历")["items"]], [episode])
        with self.ledger.transaction() as db:
            now = timestamp()
            self.assertEqual([r["id"] for r in history_candidates(db, Privacy.NORMAL, now, now)], [episode])

    def test_revision_excludes_a_repeated_former_identifier_from_current_summaries(self):
        old = self.evidence("Old serial 85-TR4 was logged in 2026 at 12kg.")
        first = self.accept(Draft("fact", "serial", old.quote, (old,), valid_at="2025-01-01T00:00:00Z"))
        current = "NEW VX-7301."
        comparison = "Superseded mapping ８５-ｔｒ４."
        badge = "Separate badge 85-TR40 was recorded in 2026 at 12kg."
        ticket = "Ticket receipt 85-TR4 accepted."
        raw = self.evidence(" ".join((current, comparison, badge, ticket)))
        spans = {
            quote: EvidenceRef(raw.id, raw.quote.index(quote), raw.quote.index(quote) + len(quote), quote)
            for quote in (current, comparison, badge, ticket)
        }
        self.accept(Draft("fact", "serial", current, (spans[current],), action="change", target=first,
                          valid_at="2025-02-01T00:00:00Z"))
        former = self.accept(Draft("episode", "comparison", comparison, (spans[comparison],)))
        unrelated = self.accept(Draft("episode", "badge", badge, (spans[badge],)))
        self.accept(Draft("fact", "ticket", ticket, (spans[ticket],)))
        receipt = self.accept(Draft("episode", "receipt", ticket, (spans[ticket],)))

        for topic in (None, "共同经历"):
            with self.subTest(topic=topic):
                bundle = self.memory.context(self.reader, comparison, topic=topic, egress=True, deep=True)
                self.assertNotIn(former, encode(bundle))
                self.assertNotIn(comparison, encode(bundle))
                for quote, key in ((badge, unrelated), (ticket, receipt)):
                    result = self.memory.context(self.reader, quote, topic=topic, egress=True, deep=True)
                    self.assertIn(key, {item["id"] for item in result["memories"]})
                    hit, = (item for item in result["evidence"] if item["id"] == raw.id)
                    self.assertEqual(hit["text"].strip(), quote)
                    self.assertEqual(raw.quote[hit["start"]:hit["end"]], hit["text"])

        app = Application(self.ledger)
        read_topic = app.read_topic(self.reader, "共同经历")
        self.assertEqual({item["id"] for item in read_topic["items"]}, {unrelated, receipt})
        self.assertEqual(app.read_topic(self.reader, "共同经历", memory_id=former)["quotes"], [])
        quote, = app.read_topic(self.reader, "共同经历", memory_id=unrelated)["quotes"]
        self.assertEqual((quote["text"], quote["start"], quote["end"]),
                         (badge, spans[badge].start, spans[badge].end))
        with self.ledger.transaction() as db:
            now = timestamp()
            self.assertEqual({row["id"] for row in history_candidates(db, Privacy.NORMAL, now, now)},
                             {unrelated, receipt})

        history = app.read_fact(self.reader, "serial", previous=True, include_quotes=True)
        self.assertEqual(history["fact"]["id"], first)
        self.assertEqual(history["quotes"][0]["text"], old.quote)
        private = self.ledger.capture(self.writer, Event(
            "s", "private", "user", "Private sample for VX-7301.", privacy=Privacy.PRIVATE))
        local_reader = self.ledger.pair("local-reader", {"recall", "private"})
        for reader, egress, visible in ((self.reader, False, False), (local_reader, True, False),
                                        (local_reader, False, True)):
            result = self.memory.context(reader, "Private sample VX-7301", deep=True, egress=egress)
            self.assertEqual(private in {item["id"] for item in result["evidence"]}, visible)
        local = self.memory.context(local_reader, comparison, topic="事实资料", deep=True, egress=False)
        self.assertIn(raw.quote, [item["text"] for item in local["evidence"]])
        excluded = self.memory.context(local_reader, comparison, deep=True, egress=True, exclude_evidence=raw.id)
        self.assertNotIn(raw.id, encode(excluded))

    def test_revision_preserves_an_independent_receipt_but_not_a_former_number(self):
        previous = self.evidence("The workshop entrance was East Hall K43.")
        first = self.accept(Draft("fact", "entry", previous.quote, (previous,)))
        ticket = "the separately assigned ticket is TK822."
        raw = self.evidence("The workshop entrance changed from K43 to D28, and " + ticket)
        start = raw.quote.index("D28")
        current = EvidenceRef(raw.id, start, start + 3, "D28")
        self.accept(Draft("fact", "entry", raw.quote, (current,), action="change", target=first))
        side = EvidenceRef(raw.id, raw.quote.index(ticket), len(raw.quote), ticket)
        independent = self.accept(Draft("episode", "ticket", ticket, (side,)))
        old = EvidenceRef(raw.id, 0, start - 4, raw.quote[:start - 4])
        stale = self.accept(Draft("episode", "old", old.quote, (old,)))
        result = self.memory.context(self.reader, "separately assigned ticket TK822", egress=True, deep=True)
        self.assertIn(independent, {r["id"] for r in result["memories"]})
        self.assertNotIn(stale, {r["id"] for r in result["memories"]})
        hit, = result["evidence"]
        self.assertIn(ticket, hit["text"])
        self.assertNotIn("K43", hit["text"])
        self.assertEqual(hit["text"], raw.quote[hit["start"]:hit["end"]])
        self.assertEqual({r["id"] for r in self.memory.context(
            self.reader, "", topic="共同经历", egress=True)["memories"]}, {independent})
        with self.ledger.transaction() as db:
            approval = db.execute("SELECT approval FROM memories WHERE id=?", (independent,)).fetchone()[0]
        for hide in (False, True):
            if hide:
                self.ledger.hide(approval)
            for topic in (None, "共同经历"):
                filtered = self.memory.context(self.reader, "TK822", egress=True, deep=True, topic=topic,
                                               exclude_evidence=None if hide else approval)
                self.assertNotIn(independent, encode(filtered))
                self.assertNotIn("TK822", encode(filtered["evidence"]))

    def test_different_identifier_after_a_comma_needs_independent_evidence(self):
        previous = self.evidence("入场编号是 A13。")
        first = self.accept(Draft("fact", "pass", previous.quote, (previous,)))
        current = "入场编号改为 B27"
        raw = self.evidence(current + "，更早用过 Q39。")
        ref = EvidenceRef(raw.id, 0, len(current), current)
        self.accept(Draft("fact", "pass", current, (ref,), action="change", target=first))
        result = self.memory.context(self.reader, "入场编号 Q39", egress=True, deep=True)
        self.assertNotIn("Q39", encode(result))
        self.assertIn("B27", encode(result["evidence"]))
        other = self.memory.context(self.reader, "更早用过 Q39", egress=True, deep=True)
        self.assertNotIn("Q39", encode(other))
        tail = "更早用过 Q39。"
        ref = EvidenceRef(raw.id, raw.quote.index(tail), len(raw.quote), tail)
        with self.ledger.transaction(write=True) as db:
            automatic = self.memory._propose(db, Draft("episode", "generated", tail, (ref,)), materialize=True)
        for topic in (None, "共同经历"):
            result = self.memory.context(self.reader, "更早用过 Q39", egress=True, deep=True, topic=topic)
            self.assertNotIn(automatic, encode(result))
            self.assertNotIn("Q39", encode(result))

    def test_shared_year_and_quantity_are_not_by_themselves_obsolete_identifiers(self):
        previous = self.evidence("2026 年嘉年华入口号是 A13，样架承重 12kg。")
        first = self.accept(Draft("fact", "entry", previous.quote, (previous,)))
        current = "改用 B27。"
        note = "2026 年嘉年华表演票 TK92 附带的包裹重量为 12kg。"
        raw = self.evidence(current + note)
        ref = EvidenceRef(raw.id, 0, len(current), current)
        self.accept(Draft("fact", "entry", current, (ref,), action="change", target=first))
        result = self.memory.context(self.reader, "表演票 TK92", egress=True, deep=True)
        self.assertIn(note, encode(result["evidence"]))

    def test_whole_confirmed_revision_keeps_its_complete_multi_part_quote(self):
        previous = self.evidence("入场编号是 A13。")
        first = self.accept(Draft("fact", "pass", previous.quote, (previous,)))
        raw = self.evidence("入场编号改为 B27，取票凭据为 P62。")
        self.accept(Draft("fact", "pass", raw.quote, (raw,), action="change", target=first))
        live = self.accept(Draft("episode", "ticket", raw.quote, (raw,)))
        result = self.memory.context(self.reader, "取票凭据 P62", egress=True, deep=True)
        self.assertIn(live, {r["id"] for r in result["memories"]})
        self.assertIn(raw.quote, encode(result["evidence"]))

    def test_repeated_code_detection_keeps_confirmed_multi_span_and_cross_sentence_quotes(self):
        for slot, previous, text, quotes in (
                ("desk", "展台 A13 的入口是 K43。", "展台 A13。现入口 D28。", ("展台 A13。", "现入口 D28。")),
                ("door", "Old code A13.", "A13 became B27. Confirmed.", ("B27. Confirmed.",))):
            with self.subTest(slot=slot):
                first = self.accept(Draft("fact", slot, previous, (self.evidence(previous),)))
                raw = self.evidence(text)
                parts = tuple(EvidenceRef(raw.id, text.index(q), text.index(q) + len(q), q) for q in quotes)
                self.accept(Draft("fact", slot, "".join(quotes), parts, action="change", target=first))
                live = self.accept(Draft("episode", slot, quotes[0], (parts[0],)))
                for topic in (None, "共同经历"):
                    result = self.memory.context(self.reader, quotes[0], topic=topic, deep=True, egress=True)
                    self.assertIn(live, {r["id"] for r in result["memories"]})
                    item, = [r for r in result["evidence"] if r["id"] == raw.id]
                    self.assertIn(quotes[0], item["text"])
                    if slot == "door":
                        self.assertNotIn("A13", item["text"])

    def test_other_slot_reusing_a_code_does_not_restore_an_old_statement(self):
        original = self.evidence("The entrance was A13.")
        first = self.accept(Draft("fact", "entry", original.quote, (original,)))
        raw = self.evidence("Old entrance code A13. Entrance now D28. Ticket A13.")
        start = raw.quote.index("D28")
        current = EvidenceRef(raw.id, start, start + 3, "D28")
        self.accept(Draft("fact", "entry", "Entrance now D28.", (current,), action="change", target=first))
        ticket = EvidenceRef(raw.id, raw.quote.index("Ticket"), len(raw.quote), "Ticket A13.")
        self.accept(Draft("fact", "ticket", ticket.quote, (ticket,)))
        old = EvidenceRef(raw.id, 0, raw.quote.index(".") + 1, "Old entrance code A13.")
        stale = self.accept(Draft("episode", "prior", old.quote, (old,)))
        live = self.accept(Draft("episode", "receipt", ticket.quote, (ticket,)))
        for topic in (None, "共同经历"):
            prior = self.memory.context(self.reader, old.quote, egress=True, deep=True, topic=topic)
            self.assertNotIn(old.quote, encode(prior))
            self.assertNotIn(stale, encode(prior))
            present = self.memory.context(self.reader, ticket.quote, egress=True, deep=True, topic=topic)
            self.assertIn(live, encode(present["memories"]))
            self.assertIn(ticket.quote, encode(present["evidence"]))

    def test_confirmed_clause_can_be_independent_without_an_identifier(self):
        first = self.accept(Draft("fact", "entry", "入口在北厅。", (self.evidence("入口在北厅。"),)))
        side = "演出时请保管好票根。"
        text = "入口从北厅改为南楼，" + side
        raw = self.evidence(text)
        start = text.index("南楼")
        door = EvidenceRef(raw.id, start, start + 2, "南楼")
        self.accept(Draft("fact", "entry", "入口改为南楼。", (door,), action="change", target=first))
        ticket = EvidenceRef(raw.id, text.index(side), len(text), side)
        live = self.accept(Draft("episode", "ticket", side, (ticket,)))
        for topic in (None, "共同经历"):
            result = self.memory.context(self.reader, "保管好票根", topic=topic, deep=True, egress=True)
            self.assertIn(live, {r["id"] for r in result["memories"]})
            self.assertIn(side, encode(result["evidence"]))
            self.assertNotIn("北厅", encode(result["evidence"]))

    def test_current_recall_never_uses_an_alias_to_grant_a_private_or_receipt_backed_fact(self):
        local = self.ledger.pair("device", {"recall", "private"})
        for slot in ("private", "receipt"):
            origin = self.evidence(f"南星剧院的登记地点 {slot} 为东台 V21。")
            first = self.accept(Draft("fact", slot, origin.quote, (origin,)))
            if slot == "private":
                text = "改为南台 N62。"
                key = self.ledger.capture(self.writer, Event("s", slot, "user", text, privacy=Privacy.PRIVATE))
            else:
                with self.ledger.transaction() as db:
                    key, text = db.execute("""SELECT e.id,e.body FROM memories m JOIN evidence e ON m.approval=e.id
                                           WHERE m.id=?""", (first,)).fetchone()
            update = self.memory.propose(Draft("fact", slot, "替换值", (EvidenceRef(key, 0, len(text), text),),
                                               action="correct", target=first))
            self.memory.owner_decide(update, accept=True)
        for topic in (None, "事实资料"):
            bundle = self.memory.context(local, "南星剧院 登记地点", topic=topic, egress=True, deep=True)
            self.assertFalse(bundle["memories"] or bundle["evidence"])

    def test_current_recall_preserves_independent_spans_and_explicit_pins(self):
        premise = "枣林茶会集合处是石亭 L56。"
        ticket = "枣林茶会的票根编号 ZC-825。"
        source = self.evidence(premise + ticket)
        first = self.accept(Draft("fact", "meeting", premise, (EvidenceRef(source.id, 0, len(premise), premise),)))
        changed = self.evidence("茶会地点尚未确定。")
        self.accept(Draft("fact", "meeting", changed.quote, (changed,), action="dispute", target=first))
        for budget in (1024, 4096):
            bundle = self.memory.context(self.reader, "枣林茶会 票根编号", egress=True, deep=True, budget=budget)
            self.assertNotIn("L56", encode(bundle))
            self.assertLessEqual(len(encode(bundle).encode()), budget)
            hit, = bundle["evidence"]
            self.assertEqual((hit["id"], hit["text"], hit["start"], hit["end"]),
                             (source.id, ticket, len(premise), len(source.quote)))
        self.assertEqual(self.memory.context(self.reader, "石亭", egress=True)["evidence"], [])
        self.ledger.pin(self.writer, source.id)
        pinned, = self.memory.context(self.reader, "石亭", egress=True)["evidence"]
        self.assertTrue(pinned["pinned"])
        self.assertEqual(pinned["text"], source.quote)

    def test_current_recall_caps_live_slots_and_sources_after_retiring_versions(self):
        independent = self.evidence("溪谷合唱团 衣柜号为 V435。")
        keep = self.accept(Draft("fact", "locker", independent.quote, (independent,)))
        previous = None
        for number in range(35):
            ref = self.evidence(f"溪谷合唱团衣柜号 X{number:03d}。")
            previous = self.accept(Draft("fact", "retired", ref.quote, (ref,), target=previous,
                                         action="change" if previous else "assert"))
        self.accept(Draft("fact", "retired", "作废", (self.evidence("作废"),), target=previous, action="retract"))
        bundle = self.memory.context(self.reader, "溪谷合唱团衣柜号", deep=True, egress=True)
        self.assertEqual([i["id"] for i in bundle["memories"]], [keep])
        self.assertEqual([i["id"] for i in bundle["evidence"]], [independent.id])

    def test_current_recall_keeps_competing_values_out_of_automatic_originals(self):
        old, new = self.evidence("松溪图集归档后缀用 _R7。"), self.evidence("松溪图集归档后缀用 _P2。")
        self.accept(Draft("user", "album", old.quote, (old,)))
        pending = self.memory.propose(Draft("user", "album", new.quote, (new,)))
        for matched in (True, False):
            bundle = self.memory.context(self.reader, "松溪图集 归档后缀", matched_profiles=matched, egress=True)
            self.assertFalse(bundle["user"] or bundle["evidence"])
        self.memory.owner_decide(pending, accept=False)
        bundle = self.memory.context(self.reader, "松溪图集 归档后缀", egress=True)
        self.assertEqual([i["text"] for i in bundle["user"]], [old.quote])
        self.assertEqual([i["id"] for i in bundle["evidence"]], [old.id])

    def test_over_budget_original_returns_traceable_query_excerpt(self):
        label = "青瓷纸样盒的编号是 EVC-721。"
        body = "这部分记录灯光调试。" * 300 + label + "已签收。" * 100
        source = self.evidence(body)
        bundle = self.memory.context(self.reader, "青瓷纸样盒编号", budget=2048, egress=True)
        hit, = bundle["evidence"]
        self.assertEqual(hit["id"], source.id)
        self.assertIn(label, hit["text"])
        self.assertEqual(hit["text"], body[hit["start"]:hit["end"]])
        self.assertTrue(hit["excerpt"])
        self.assertTrue(bundle["truncated"])
        self.assertLessEqual(len(encode(bundle).encode()), 2048)
        compact, = compact_context(bundle)["evidence"]
        self.assertEqual((compact["start"], compact["end"]), (hit["start"], hit["end"]))
        self.assertIn("节选", recall_markdown(bundle, 2048))
        self.ledger.hide(source.id)
        self.assertFalse(self.memory.context(self.reader, "青瓷纸样盒编号", budget=2048)["evidence"])

    def test_topic_excerpt_redacts_a_url_crossing_the_window_boundary(self):
        marker = "归档清单"
        body = "说明。" * 900 + marker + " https://example.invalid/" + "sensitivepath" * 120
        source = self.evidence(body)
        start = body.index(marker)
        ref = EvidenceRef(source.id, start, start + len(marker), marker)
        self.accept(Draft("episode", "archive", marker, (ref,), topic="工作项目"))
        bundle = self.memory.context(self.reader, marker, topic="工作项目", budget=2048, egress=True, deep=True)
        # A short redacted original may fit; this fixture's long non-URL prefix still forces an excerpt.
        hit, = bundle["evidence"]
        self.assertTrue(hit["excerpt"])
        self.assertIn(marker, hit["text"])
        self.assertIn("[redacted]", hit["text"])
        self.assertNotIn("sensitivepath", hit["text"])
        self.assertLess(hit["end"], len(body))

    def test_original_that_fits_second_pass_is_returned_in_full(self):
        body = "普通内容。" * 85 + "青瓷批号的编号是 EVC-721。"
        source = self.evidence(body)
        hit, = self.memory.context(self.reader, "青瓷批号编号", budget=2048, egress=True)["evidence"]
        self.assertEqual((hit["id"], hit["text"]), (source.id, body))
        self.assertNotIn("excerpt", hit)

    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.ledger = Ledger.create(Path(temporary.name) / "memory")
        self.memory = Memory(self.ledger)
        self.writer = self.ledger.pair("dsh", {"capture"})
        self.reader = self.ledger.pair("maneki", {"recall"})
        self.confirm = self.ledger.pair("human-ui", {"confirm"})
        self.counter = 0

    def evidence(self, text="我喜欢简洁", role="user", *, proposal=None):
        self.counter += 1
        key = self.ledger.capture(self.writer, Event("s", str(self.counter), role, text,
                                  proposal=proposal, approve=True if proposal else None))
        return EvidenceRef(key, 0, len(text), text)

    def accept(self, draft):
        key = self.memory.propose(draft)
        self.memory.decide(self.confirm, key, self.evidence("确认此提案", proposal=key).id)
        return key

    def test_persona_requires_originating_confirmation_and_loses_hidden_source(self):
        origin = self.evidence()
        key = self.memory.propose(Draft("soul", "voice", "先说结论", (origin,)))
        self.assertEqual(self.memory.context(self.reader, "先说结论")["soul"], [])
        consent = self.evidence("确认修改", proposal=key)
        with self.assertRaisesRegex(MemoryFailure, "permission_denied"):
            self.memory.decide(self.writer, key, consent.id)
        self.memory.decide(self.confirm, key, consent.id)
        self.assertEqual(self.memory.context(self.reader, "先说结论")["soul"][0]["text"], "先说结论")
        self.ledger.hide(origin.id)
        self.assertEqual(self.memory.context(self.reader, "先说结论")["soul"], [])

    def test_fact_change_and_correction_keep_both_time_axes(self):
        first = self.accept(Draft("fact", "city", "旧地点", (self.evidence("旧地点"),),
                                  valid_at="2025-01-01T00:00:00Z"))
        second = self.accept(Draft("fact", "city", "后来地点", (self.evidence("后来地点"),),
                                   action="change", target=first, valid_at="2025-06-01T00:00:00Z"))
        before_correction = self.memory.fact(self.reader, "city", valid_at="2025-07-01T00:00:00Z")["known_at"]
        third = self.accept(Draft("fact", "city", "修正地点", (self.evidence("修正地点"),),
                                  action="correct", target=second, valid_at="2025-06-01T00:00:00Z"))
        self.assertEqual(self.memory.fact(self.reader, "city", valid_at="2025-02-01T00:00:00Z")["id"], first)
        self.assertEqual(self.memory.fact(self.reader, "city", valid_at="2025-07-01T00:00:00Z",
                                          known_at=before_correction)["id"], second)
        self.assertEqual(self.memory.fact(self.reader, "city", valid_at="2025-07-01T00:00:00Z")["id"], third)

    def test_fact_purge_keeps_earlier_valid_time_and_blocks_later_revival(self):
        old = self.accept(Draft("fact", "route", "旧路线", (self.evidence("旧路线"),),
                                valid_at="2025-01-01T00:00:00Z"))
        new = self.evidence("新路线")
        self.accept(Draft("fact", "route", new.quote, (new,), action="change", target=old,
                          valid_at="2025-06-01T00:00:00Z"))
        self.ledger.hide(new.id, purge=True)
        self.assertEqual(self.memory.fact(self.reader, "route", valid_at="2025-02-01T00:00:00Z")["id"], old)
        self.assertIsNone(self.memory.fact(self.reader, "route", valid_at="2025-07-01T00:00:00Z"))

    def test_purge_of_latest_confirmation_does_not_revive_previous_profile(self):
        first = self.accept(Draft("user", "style", "普通语气", (self.evidence("普通语气"),)))
        later = self.memory.propose(Draft("user", "style", "温和语气", (self.evidence("温和语气"),)))
        consent = self.evidence("同意用新语气", proposal=later)
        self.memory.decide(self.confirm, later, consent.id)
        self.ledger.hide(consent.id, purge=True)
        self.assertEqual(self.memory.context(self.reader, "")["user"], [])
        with self.ledger.transaction() as db:
            self.assertIsNone(db.execute("SELECT 1 FROM memories WHERE id=?", (later,)).fetchone())
            self.assertIsNotNone(db.execute("SELECT 1 FROM memories WHERE id=?", (first,)).fetchone())

    def test_old_or_reused_confirmation_is_rejected(self):
        old = self.evidence("此前同意")
        key = self.memory.propose(Draft("soul", "tone", "温和", (self.evidence("希望温和"),)))
        with self.assertRaisesRegex(MemoryFailure, "invalid_confirmation"):
            self.memory.decide(self.confirm, key, old.id)
        second = self.memory.propose(Draft("soul", "greeting", "轻声", (self.evidence("希望轻声"),)))
        unrelated = self.evidence("同意讨论别的主题")
        with self.assertRaisesRegex(MemoryFailure, "invalid_confirmation"):
            self.memory.decide(self.confirm, key, unrelated.id)
        consent = self.evidence("现在同意", proposal=key)
        self.memory.decide(self.confirm, key, consent.id)
        with self.assertRaisesRegex(MemoryFailure, "invalid_confirmation"):
            self.memory.decide(self.confirm, second, consent.id)

    def test_conflicting_direct_preference_waits_for_clarification(self):
        first = self.evidence("我喜欢简洁")
        self.memory.propose(Draft("user", "answer_detail", first.quote, (first,)))
        self.assertEqual(self.memory.context(self.reader, "")["user"][0]["text"], first.quote)
        second = self.evidence("我更喜欢详细")
        key = self.memory.propose(Draft("user", "answer_detail", second.quote, (second,)))
        self.assertEqual(self.memory.context(self.reader, "")["user"], [])
        self.memory.decide(self.confirm, key, self.evidence("改用详细回答", proposal=key).id)
        self.assertEqual(self.memory.context(self.reader, "")["user"][0]["text"], second.quote)

    def test_matched_profiles_keeps_fts_and_contiguous_han_pairs(self):
        direct = self.evidence("清洗刷具宜换温水")
        related = self.evidence("底漆宜薄涂")
        scattered = self.evidence("底色及面漆要一致")
        unrelated = self.evidence("仅在晴日晒纸")
        direct_id = self.accept(Draft("user", "brush", direct.quote, (direct,)))
        related_id = self.accept(Draft("user", "primer", related.quote, (related,)))
        scattered_id = self.accept(Draft("user", "paint", scattered.quote, (scattered,)))
        unrelated_id = self.accept(Draft("user", "paper", unrelated.quote, (unrelated,)))

        query = "怎样涂刷底漆 怎么清洗刷具"
        standard = self.memory.context(self.reader, query)
        filtered = self.memory.context(self.reader, query, matched_profiles=True)
        self.assertEqual([row["id"] for row in filtered.pop("user")], [direct_id, related_id])
        self.assertCountEqual([row["id"] for row in standard.pop("user")],
                              [direct_id, related_id, scattered_id, unrelated_id])
        self.assertIn(direct.id, {row["id"] for row in filtered["evidence"]})
        self.assertEqual(filtered, standard)
        for unrelated_query in ("", "风", "玄武岩"):
            with self.subTest(query=unrelated_query):
                result = self.memory.context(self.reader, unrelated_query, matched_profiles=True)
                self.assertEqual(result["user"], [])

        topic = self.memory.context(self.reader, "", topic="沟通偏好")
        self.assertCountEqual([row["id"] for row in topic["memories"]],
                              [direct_id, related_id, scattered_id, unrelated_id])
        self.assertEqual(self.memory.context(self.reader, "", topic="沟通偏好", matched_profiles=True), topic)
        with self.assertRaisesRegex(MemoryFailure, "invalid_matched_profiles"):
            self.memory.context(self.reader, query, matched_profiles=1)
        self.ledger.hide(related.id)
        self.assertEqual(self.memory.context(self.reader, "底漆", matched_profiles=True)["user"], [])

    def test_matched_profiles_use_bounded_ordered_han_pairs_as_a_fallback(self):
        single_skip = self.evidence("空气调节宜先通风")
        double_skip = self.evidence("计算机科学资料按主题收纳")
        reverse = self.evidence("科计资料另记")
        too_far = self.evidence("计及其余科目")
        punctuation = self.evidence("计、算机科目分开")
        for key, source in (("reverse", reverse), ("too-far", too_far), ("punctuation", punctuation)):
            self.accept(Draft("user", key, source.quote, (source,)))
        single_id = self.accept(Draft("user", "air", single_skip.quote, (single_skip,)))
        double_id = self.accept(Draft("user", "computing", double_skip.quote, (double_skip,)))

        for query, expected in (("空调", single_id), ("怎样查找计科", double_id), ("计科", double_id)):
            with self.subTest(query=query):
                bundle = self.memory.context(self.reader, query, matched_profiles=True)
                self.assertEqual([row["id"] for row in bundle["user"]], [expected])
                self.assertEqual(bundle["evidence"], [])

        abbreviation = self.evidence("计科另看目录")
        abbreviation_id = self.accept(Draft("user", "abbreviation", abbreviation.quote, (abbreviation,)))
        for query in ("计科", "怎样查找计科"):
            with self.subTest(query=query):
                bundle = self.memory.context(self.reader, query, matched_profiles=True)
                self.assertEqual([row["id"] for row in bundle["user"]], [abbreviation_id])

        self.ledger.hide(double_skip.id)
        self.ledger.hide(punctuation.id)
        bundle = self.memory.context(self.reader, "计算机科学", matched_profiles=True)
        self.assertEqual([row["id"] for row in bundle["user"]], [abbreviation_id])

    def test_matched_profile_backfill_respects_source_visibility_and_exclusion(self):
        for term in ("底漆", "底层漆"):
            with self.subTest(term=term):
                withdrawn = self.evidence(f"{term}另记调色时间")
                excluded = self.evidence(f"{term}按色号记录")
                self.accept(Draft("user", "primer-time", withdrawn.quote, (withdrawn,)))
                self.accept(Draft("user", "primer-number", excluded.quote, (excluded,)))
                query = "怎样涂刷底漆"
                self.assertEqual(len(self.memory.context(self.reader, query, matched_profiles=True)["user"]), 2)
                self.ledger.hide(withdrawn.id)
                bundle = self.memory.context(self.reader, query, matched_profiles=True, exclude_evidence=excluded.id)
                self.assertEqual(bundle["user"], [])

    def test_two_distinct_abbreviations_survive_a_competing_direct_match(self):
        for key, text in (("tools", "空调和电扇分别贴条码"), ("other", "仓库雨伞按架摆放")):
            source = self.evidence(text)
            self.accept(Draft("user", key, text, (source,)))
        result = self.memory.context(self.reader, "仓库 空气调节 电风扇", matched_profiles=True)
        self.assertEqual([row["text"] for row in result["user"]], ["仓库雨伞按架摆放", "空调和电扇分别贴条码"])

    def test_profile_selection_uses_object_support_before_packing_profiles_and_originals(self):
        primary = self.evidence("胶片冲洗记录的格式为横版")
        other = self.evidence("我保存邮票时格式为竖版，票据 VQ907")
        independent = self.evidence("备忘录的格式随意")
        first = self.accept(Draft("user", "film", primary.quote, (primary,)))
        second = self.accept(Draft("user", "stamps", "邮票格式为竖版", (other,)))
        for query in ("胶片冲洗 格式", "胶片冲洗记录格式要求", "胶片冲洗 格式 原话"):
            with self.subTest(query=query):
                result = self.memory.context(self.reader, query, matched_profiles=True, deep=True)
                self.assertEqual([row["id"] for row in result["user"]], [first])
                self.assertNotIn(other.id, {row["id"] for row in result["evidence"]})
        for query in ("胶片冲洗 格式", "胶片冲洗和邮票 格式", "邮票、胶片冲洗 格式"):
            result = self.memory.context(self.reader, query, matched_profiles=True)
            ids = {row["id"] for row in result["evidence"]}
            self.assertIn(independent.id, ids)
            self.assertIn(primary.id, ids)
            if "邮票" in query:
                self.assertEqual({row["id"] for row in result["user"]}, {first, second})
                self.assertIn(other.id, ids)
        standard = self.memory.context(self.reader, "胶片冲洗 格式")
        self.assertIn(other.id, {row["id"] for row in standard["evidence"]})
        self.assertIn(second, {row["id"] for row in standard["user"]})
        by_number = self.memory.context(self.reader, "胶片冲洗 格式 VQ907", matched_profiles=True)
        self.assertIn(other.id, {row["id"] for row in by_number["evidence"]})
        self.assertNotIn(second, {row["id"] for row in by_number["user"]})

    def test_weak_overlaps_do_not_suppress_an_independent_object_or_shared_evidence(self):
        shared = self.evidence("剧场票根按年份保存，车票另放")
        project = self.evidence("我的 Cobalt 笔记用纸质记录")
        for slot, text, source in (("stage", "剧场票根按年份保存", shared),
                                   ("train", "车票按年份分类", shared),
                                   ("notes", project.quote, project)):
            self.accept(Draft("user", slot, text, (source,)))
        bundle = self.memory.context(self.reader, "剧场票根 年份 Cobalt", matched_profiles=True)
        self.assertEqual({row["slot"] for row in bundle["user"]}, {"stage", "notes"})
        self.assertIn(shared.id, {row["id"] for row in bundle["evidence"]})
        both = self.memory.context(self.reader, "剧场票根与车票", matched_profiles=True)
        self.assertEqual({row["slot"] for row in both["user"]}, {"stage", "train"})

    def test_profile_source_selection_compares_covered_original_hits_in_both_directions(self):
        labels = self.evidence("这是我已经定下来的展签核对习惯。每次把展签候选整理成核对清单时，"
                               "按展签文字的字数从少到多排。请长期记住这个顺序。")
        handoff = self.evidence("我上陶艺课时，发料顺序一直是白瓷、黑釉、红陶，这个习惯请留着。")
        label_profile = self.accept(Draft("user", "labels", "用户整理候选展签的核对清单时，按展签字数由少到多排序。",
                                          (labels,)))
        handoff_profile = self.accept(Draft("user", "handoff", "用户的陶艺课发料顺序为白瓷、黑釉、红陶。", (handoff,)))
        independent = self.evidence("讲座入场按登记顺序。")

        for query, profile, competing in (("陶艺课 分装 发料 顺序 排列约定", handoff_profile, labels),
                                          ("展览标签 排列 顺序 约定", label_profile, handoff),
                                          ("展览标签 排序 排列 顺序 校对 习惯", label_profile, handoff)):
            with self.subTest(query=query):
                ordinary = self.memory.context(self.reader, query, egress=True)
                selected = self.memory.context(self.reader, query, matched_profiles=True, egress=True)
                self.assertEqual({row["id"] for row in ordinary["evidence"]}, {labels.id, handoff.id, independent.id})
                self.assertEqual([row["id"] for row in selected["user"]], [profile])
                self.assertEqual(selected["evidence"], [row for row in ordinary["evidence"] if row["id"] != competing.id])

        both = self.memory.context(self.reader, "陶艺课 展览标签 顺序 习惯", matched_profiles=True)
        self.assertTrue({labels.id, handoff.id} <= {row["id"] for row in both["evidence"]})
        ordinary = self.memory.context(self.reader, "", topic="沟通偏好", deep=True)
        self.assertEqual(self.memory.context(self.reader, "", topic="沟通偏好", deep=True, matched_profiles=True), ordinary)

    def test_abbreviated_subject_and_split_attribute_need_independent_support(self):
        main = self.evidence("考卷的编号从一开始。")
        other = self.evidence("库房序号按楼层排。")
        self.accept(Draft("user", "exam", main.quote, (main,)))
        self.accept(Draft("user", "store", other.quote, (other,)))

        def slots(query):
            data = self.memory.context(self.reader, query, matched_profiles=True)
            return {row["slot"] for row in data["user"]}

        for query in ("考试试卷 编排 序号", "考试试卷  编排\t序号 习惯"):
            with self.subTest(query=query):
                self.assertEqual(slots(query), {"exam"})
        for query in ("考试试卷 记录 序号", "考试试卷 编排、序号", "考试试卷 编排 序号 和 库房",
                      "讲义册 编排 序号", "序号", "考试试卷 编排 序号 库房",
                      "考试试卷 编排\n序号", "考试试卷 编排 序号 和 备注"):
            with self.subTest(query=query):
                self.assertIn("store", slots(query))
        self.ledger.hide(main.id)
        for slot, text in (("separate", "考卷请放在门口。"), ("code", "挂锁编号在背面。")):
            source = self.evidence(text)
            self.accept(Draft("user", slot, text, (source,)))
        self.assertEqual(slots("考试试卷 编排 序号"), {"store"})

    def test_profile_source_selection_preserves_pins_and_independent_literals(self):
        main = self.evidence("银杏书签从左到右依摆放顺序归档，这个习惯继续保留。")
        other = self.evidence("枫叶卡片的摆放顺序也从左到右，记录 HB291，这个习惯请保留。")
        self.accept(Draft("user", "bookmark", "银杏书签按摆放顺序归档。", (main,)))
        self.accept(Draft("user", "cards", "枫叶卡片由左到右存放。", (other,)))
        query = "银杏书签 摆放 顺序 习惯"
        single = self.memory.context(self.reader, query, matched_profiles=True)
        self.assertEqual([row["id"] for row in single["evidence"]], [main.id])
        for suffix in (" HB291", " 枫叶卡片", "和枫叶卡片"):
            with self.subTest(suffix=suffix):
                bundle = self.memory.context(self.reader, query + suffix, matched_profiles=True)
                self.assertEqual({row["id"] for row in bundle["evidence"]}, {main.id, other.id})
        self.ledger.pin(self.writer, other.id)
        pinned = self.memory.context(self.reader, query, matched_profiles=True)["evidence"]
        self.assertEqual((pinned[0]["id"], pinned[0]["pinned"]), (other.id, True))

    def test_profile_source_selection_requires_visible_profiles_and_visible_source_support(self):
        main = self.evidence("见 https://example.invalid/桂花糖盒 ，先定摆放位置，再看颜色顺序。")
        other = self.evidence("山茶茶罐依材质顺序，分别摆放在托盘。")
        support = self.evidence("山茶茶罐的旧约定已收到。")
        self.accept(Draft("user", "sugar", "桂花糖盒按颜色顺序摆放。", (main,)))
        self.accept(Draft("user", "tea", "山茶茶罐以材质分类。", (other, support)))
        query = "桂花糖盒 顺序 摆放"
        local = self.memory.context(self.reader, query, matched_profiles=True)
        self.assertEqual([row["id"] for row in local["evidence"]], [main.id])
        for options in ({"egress": True}, {"exclude_evidence": support.id}):
            with self.subTest(options=options):
                limited = self.memory.context(self.reader, query, matched_profiles=True, **options)
                self.assertEqual({row["id"] for row in limited["evidence"]}, {main.id, other.id})
        self.ledger.hide(support.id)
        withdrawn = self.memory.context(self.reader, query, matched_profiles=True)
        self.assertEqual({row["id"] for row in withdrawn["evidence"]}, {main.id, other.id})

        self.accept(Draft("user", "expired-tea", "山茶茶罐以材质分类。", (other,),
                          valid_at="2020-01-01T00:00:00Z", expires_at="2021-01-01T00:00:00Z"))
        expired = self.memory.context(self.reader, query, matched_profiles=True)
        self.assertEqual({row["id"] for row in expired["evidence"]}, {main.id, other.id})

        private_text = "我另有只保存在本机的茶罐说明。"
        private = self.ledger.capture(self.writer, Event("s", "private-tea", "user", private_text, privacy=Privacy.PRIVATE))
        private_ref = EvidenceRef(private, 0, len(private_text), private_text)
        proposal = self.memory.propose(Draft("user", "private-tea", "山茶茶罐以材质分类。", (other, private_ref)))
        self.memory.owner_decide(proposal, accept=True)
        public = self.memory.context(self.reader, query, matched_profiles=True)
        self.assertEqual({row["id"] for row in public["evidence"]}, {main.id, other.id})
        private_reader = self.ledger.pair("local-tea", {"recall", "private"})
        scoped = self.memory.context(private_reader, query, matched_profiles=True)
        self.assertEqual([row["id"] for row in scoped["evidence"]], [main.id])

    def test_profile_source_selection_preserves_sources_shared_with_the_selected_profile(self):
        main = self.evidence("青藤画本按版面顺序归档，这个习惯继续保留。")
        shared = self.evidence("同样的习惯：白桦资料册依编号顺序排放。")
        self.accept(Draft("user", "drawings", "青藤画本按版面顺序归档。", (main, shared)))
        self.accept(Draft("user", "folders", "白桦资料册依编号排放。", (shared,)))
        selected = self.memory.context(self.reader, "青藤画本 版面 顺序 习惯", matched_profiles=True)
        self.assertEqual([row["slot"] for row in selected["user"]], ["drawings"])
        self.assertEqual({row["id"] for row in selected["evidence"]}, {main.id, shared.id})

    def test_profile_source_selection_preserves_other_hits_when_the_selected_source_cannot_fit(self):
        cited = "银杏书签按颜色归档，先定摆放位置，再看排列顺序。"
        main = self.ledger.capture(self.writer, Event("s" * 160, "long-bookmark", "user",
                                   cited + "补充说明请耐心阅读。" * 200, branch="b" * 160))
        other = self.evidence("枫叶卡片依材质顺序，分别摆放在托盘。")
        tone = self.evidence("回覆时先说明已确认的事项。")
        self.accept(Draft("soul", "tone", tone.quote, (tone,)))
        profile = self.accept(Draft("user", "main", "银杏书签按颜色归档。", (EvidenceRef(main, 0, len(cited), cited),)))
        self.accept(Draft("user", "other", "枫叶卡片以材质分类。", (other,)))
        query = "银杏书签 顺序 摆放"
        small = self.memory.context(self.reader, query, matched_profiles=True, budget=1375)
        self.assertEqual([row["id"] for row in small["user"]], [profile])
        self.assertEqual([row["id"] for row in small["evidence"]], [other.id])
        self.assertTrue(small["truncated"])
        roomy = self.memory.context(self.reader, query, matched_profiles=True, budget=8192)
        self.assertEqual([row["id"] for row in roomy["evidence"]], [main])

    def test_directed_code_lookups_separate_similar_named_objects_in_both_directions(self):
        a = self.evidence("我去取竹海营地存放的帐篷，新领取号是 ZH-307。")
        b = self.evidence("星湖营地帐篷的领取号是 XH-506。")
        ep = self.accept(Draft("episode", "outing", "用户前往竹海营地取帐篷，领取号为 ZH-307。", (a,)))
        fact = self.accept(Draft("fact", "tent", b.quote, (b,)))
        for name, keep, key, drop in (("竹海", a, ep, "XH-506"), ("星湖", b, fact, "ZH-307")):
            for suffix in ("营地 帐篷 领取号", "营地帐篷的领取号"):
                query = name + suffix
                with self.subTest(query=query):
                    pack = self.memory.context(self.reader, query, matched_profiles=True, deep=True, egress=True)
                    self.assertEqual([m["id"] for m in pack["memories"]], [key])
                    self.assertEqual([e["id"] for e in pack["evidence"]], [keep.id])
                    self.assertNotIn(drop, encode(pack))
                    ordinary = self.memory.context(self.reader, query, deep=True, egress=True)
                    self.assertIn(drop, encode(ordinary))
        self.assertEqual(self.memory.fact(self.reader, "tent")["text"], b.quote)
        self.ledger.pin(self.writer, b.id)
        pinned = self.memory.context(self.reader, "竹海营地 帐篷 领取号", matched_profiles=True, egress=True)
        self.assertEqual([e["id"] for e in pinned["evidence"] if e["pinned"]], [b.id])

    def test_directed_code_lookup_avoids_the_sole_code_for_another_named_object(self):
        source = self.evidence("我准备去取竹海营地保管的帐篷，刚换的领取号是 ZH-307。")
        fact = self.accept(Draft("fact", "tent", "竹海营地保管帐篷的新领取号是 ZH-307。", (source,)))

        def selected(query):
            return self.memory.context(self.reader, query, matched_profiles=True, deep=True, egress=True)

        for query in ("星湖营地 帐篷 领取号", "星湖营地帐篷的领取号"):
            with self.subTest(query=query):
                result = selected(query)
                self.assertFalse(result["memories"] or result["evidence"])
                self.assertNotIn("ZH-307", encode(result))
        for query in ("这个营地 帐篷 领取号", "营地 帐篷 领取号", "星湖营地 领取号",
                      "竹海营地 帐篷 领取号", "星湖营地 帐篷 领取号 ZH-307"):
            with self.subTest(query=query):
                self.assertIn(fact, encode(selected(query)))
        self.assertEqual(self.ledger.read(self.reader, source.id)["text"], source.quote)

    def test_directed_code_lookups_keep_followups_shared_sources_and_explicit_requests(self):
        wanted = self.evidence("星湖营地帐篷的领取号是 XH-506。")
        rival = self.evidence("竹海营地帐篷的领取号是 ZH-307。")
        more = self.evidence("更正，这个营地帐篷的领取号换成 XH-682。")
        both = self.evidence("竹海营地帐篷的领取号 ZH-307 与星湖营地不同。")
        for name, ref in (("lake", wanted), ("forest", rival)):
            self.accept(Draft("fact", name, ref.quote, (ref,)))

        def selected(query, **kwargs):
            return self.memory.context(self.reader, query, matched_profiles=True, deep=True, egress=True, **kwargs)

        query = "星湖营地 帐篷 领取号"
        self.assertEqual({r["id"] for r in selected(query)["evidence"]}, {wanted.id, more.id, both.id})
        for broad in ("领取号", "星湖营地和竹海营地 帐篷 领取号", "星湖营地 竹海营地 领取号", query + " ZH-307"):
            with self.subTest(broad=broad):
                self.assertIn(rival.id, encode(selected(broad)))
        self.assertIn(rival.id, encode(selected(query, topic="事实资料")))
        self.ledger.hide(wanted.id)
        self.ledger.hide(both.id)
        self.assertIn(rival.id, encode(selected(query)))

    def test_original_selection_preserves_order_and_same_object_details(self):
        primary = self.evidence("紫藤摄影展的东区入口在竹庭。")
        other = self.evidence("山海讲座的东区入口在石阶。")
        complement = self.evidence("紫藤摄影展散场后，从入口旁的阶梯离开。")
        general = self.evidence("入口旁开放饮水点。")
        for query, generic_match in (("紫藤摄影展 入口", True), ("紫藤摄影展 东区入口", False),
                                     ("紫藤摄影展 东区 入口 指示牌", True)):
            with self.subTest(query=query):
                standard = self.memory.context(self.reader, query, egress=True)["evidence"]
                selected = self.memory.context(self.reader, query, matched_profiles=True, egress=True)["evidence"]
                expected = {primary.id, other.id, complement.id}
                if generic_match:
                    expected.add(general.id)
                self.assertEqual({row["id"] for row in standard}, expected)
                self.assertEqual(selected, [row for row in standard if row["id"] != other.id])
                self.assertIn(primary.quote, {row["text"] for row in selected})

        self.ledger.pin(self.writer, other.id)
        pinned = self.memory.context(self.reader, "紫藤摄影展 入口", matched_profiles=True)["evidence"]
        self.assertEqual((pinned[0]["id"], pinned[0]["pinned"]), (other.id, True))

    def test_original_selection_preserves_broad_and_independent_matches(self):
        primary = self.evidence("紫藤摄影展的到达时间为九点。")
        other = self.evidence("山海讲座的到达时间为十点，记录 ZX421。")
        for query in ("紫藤摄影展 到达时间", "紫藤摄影展 到达 时间"):
            with self.subTest(query=query):
                selected = self.memory.context(self.reader, query, matched_profiles=True)["evidence"]
                self.assertEqual([row["id"] for row in selected], [primary.id])
        for query in ("到达时间", "紫藤摄影展和山海讲座 到达时间", "紫藤摄影展、山海讲座 到达时间",
                      "紫藤摄影展 山海讲座 到达时间", "紫藤摄影展 到达时间 ZX421"):
            with self.subTest(query=query):
                selected = self.memory.context(self.reader, query, matched_profiles=True)["evidence"]
                self.assertEqual({row["id"] for row in selected}, {primary.id, other.id})

    def test_original_selection_keeps_follow_up_corrections_without_an_independent_subject(self):
        primary = self.evidence("紫藤摄影展的东区入口在竹庭。")
        correction = self.evidence("更正，这场的东区入口在石阶。")
        indirect = self.evidence("这次展览的东区入口在水榭。")
        detail = self.evidence("东区入口在闭馆前半小时停止通行。")
        other = self.evidence("山海讲座的东区入口在前廊。")
        for query in ("紫藤摄影展 东区入口", "紫藤摄影展 东区 入口 编号"):
            with self.subTest(query=query):
                ordinary = self.memory.context(self.reader, query, egress=True)["evidence"]
                selected = self.memory.context(self.reader, query, matched_profiles=True, egress=True)["evidence"]
                self.assertEqual({row["id"] for row in ordinary},
                                 {primary.id, correction.id, indirect.id, detail.id, other.id})
                self.assertEqual(selected, [row for row in ordinary if row["id"] != other.id])

    def test_original_selection_uses_visible_text_and_respects_exclusion(self):
        redacted = self.evidence("东区入口提示：https://example.invalid/紫藤摄影展 该活动的东区入口在竹庭。")
        other = self.evidence("山海讲座的东区入口在石阶。")
        query = "紫藤摄影展 东区 入口"
        local = self.memory.context(self.reader, query, matched_profiles=True)["evidence"]
        self.assertEqual([row["id"] for row in local], [redacted.id])
        remote = self.memory.context(self.reader, query, matched_profiles=True, egress=True)["evidence"]
        self.assertEqual({row["id"] for row in remote}, {redacted.id, other.id})
        self.assertNotIn("紫藤摄影展", " ".join(row["text"] for row in remote))
        excluded = self.memory.context(self.reader, query, matched_profiles=True, exclude_evidence=redacted.id)
        self.assertEqual([row["id"] for row in excluded["evidence"]], [other.id])
        self.ledger.hide(redacted.id)
        hidden = self.memory.context(self.reader, query, matched_profiles=True)
        self.assertEqual([row["id"] for row in hidden["evidence"]], [other.id])
        private = self.ledger.capture(self.writer, Event("s", "private-entry", "user",
                                      "紫藤摄影展的东区入口在竹庭。", privacy=Privacy.PRIVATE))
        public = self.memory.context(self.reader, query, matched_profiles=True)
        self.assertEqual([row["id"] for row in public["evidence"]], [other.id])
        private_reader = self.ledger.pair("private-entry", {"recall", "private"})
        scoped = self.memory.context(private_reader, query, matched_profiles=True)
        self.assertEqual([row["id"] for row in scoped["evidence"]], [private])

    def test_original_selection_keeps_hits_when_object_evidence_cannot_fit(self):
        query = "紫藤摄影展 东区 入口"
        primary = self.ledger.capture(self.writer, Event("s" * 160, "large", "user",
                                      "紫藤摄影展的东区入口在竹庭。" + "该处设有指示标识。" * 100,
                                      branch="b" * 160))
        other = self.evidence("山海讲座的东区入口在石阶。")
        selected = self.memory.context(self.reader, query, matched_profiles=True, budget=640)
        self.assertEqual([row["id"] for row in selected["evidence"]], [other.id])
        self.assertTrue(selected["truncated"])
        larger = self.memory.context(self.reader, query, matched_profiles=True, budget=8192)
        self.assertEqual([row["id"] for row in larger["evidence"]], [primary])

    def test_original_selection_compares_evidence_across_exact_passes(self):
        primary = self.evidence("紫藤摄影展的东区入口在竹庭。")
        other = self.evidence("山海讲座的东区入口在石阶。" + "已经贴有标识。" * 55)
        query = "紫藤摄影展 东区 入口 编号"
        standard = self.memory.context(self.reader, query, budget=2048, egress=True)["evidence"]
        self.assertEqual([row["id"] for row in standard], [primary.id, other.id])
        self.assertEqual(standard[-1]["text"], other.quote)
        selected = self.memory.context(self.reader, query, matched_profiles=True, budget=2048, egress=True)
        self.assertEqual(selected["evidence"], standard[:1])
        self.assertLessEqual(len(encode(selected).encode()), 2048)

    def test_private_proposal_requires_dedicated_scope_or_local_owner(self):
        private_text = "本地偏好详情"
        source = self.ledger.capture(self.writer, Event("s", "private", "user", private_text, privacy=Privacy.PRIVATE))
        key = self.memory.propose(Draft("user", "local_preference", private_text,
                                        (EvidenceRef(source, 0, len(private_text), private_text),)))
        self.assertEqual(self.memory.proposals(self.confirm), [])
        private_confirm = self.ledger.pair("private-ui", {"private_confirm"})
        self.assertEqual(self.memory.proposals(private_confirm)[0]["id"], key)
        consent = self.evidence("同意保存到本机")
        with self.assertRaisesRegex(MemoryFailure, "proposal_unavailable"):
            self.memory.decide(self.confirm, key, consent.id)
        self.assertEqual(self.memory.owner_proposal(key)["text"], private_text)
        self.memory.owner_decide(key, accept=True)
        self.assertEqual(self.memory.context(self.reader, private_text)["user"], [])
        local = self.ledger.pair("local", {"recall", "private"})
        self.assertEqual(self.memory.context(local, private_text)["user"][0]["text"], private_text)
        for query in ("讲讲偏好", "讲讲本偏"):
            with self.subTest(query=query):
                for reader, egress in ((self.reader, False), (local, True)):
                    filtered = self.memory.context(reader, query, matched_profiles=True, egress=egress)
                    self.assertEqual(filtered["user"], [])
                filtered = self.memory.context(local, query, matched_profiles=True)
                self.assertEqual([row["text"] for row in filtered["user"]], [private_text])

    def test_automatic_view_refresh_preserves_pending_local_edit(self):
        path = self.memory.export_views(automatic=True)["SOUL"]
        edited = path.read_text(encoding="utf-8").replace("<!-- end edit -->", "我的草稿\n<!-- end edit -->")
        path.write_text(edited, encoding="utf-8")
        self.memory.export_views(automatic=True)
        self.assertEqual(path.read_text(encoding="utf-8"), edited)
        self.memory.import_view("SOUL")
        new_persona = self.accept(Draft("soul", "tone", "不催促", (self.evidence("请不要催促"),)))
        self.memory.export_views(automatic=True)
        self.assertIn("不催促", path.read_text(encoding="utf-8"))
        self.assertIn("我的草稿", path.read_text(encoding="utf-8"))
        self.assertIn(new_persona, {item["id"] for item in self.memory.context(self.reader, "")["soul"]})

    def test_heat_flush_persists_and_purge_removes(self):
        source = self.evidence("记事办法")
        key = self.accept(Draft("experience", "notes", source.quote, (source,)))
        for _ in range(3):
            self.memory.context(self.reader, "记事办法")
        self.memory.flush_heat()
        reopened = Ledger(self.ledger.root)
        with reopened.transaction() as db:
            self.assertEqual(db.execute("SELECT hits FROM recall_heat WHERE id=?", (key,)).fetchone()[0], 3)
        reopened.hide(source.id, purge=True)
        with reopened.transaction() as db:
            self.assertIsNone(db.execute("SELECT hits FROM recall_heat WHERE id=?", (key,)).fetchone())

    def test_views_round_trip_and_conflict(self):
        paths = self.memory.export_views()
        soul = paths["SOUL"]
        old = soul.read_text(encoding="utf-8")
        soul.write_text(old.replace("<!-- end edit -->", "保留口吻\n<!-- end edit -->"), encoding="utf-8")
        self.memory.import_view("SOUL")
        self.assertEqual(self.memory.context(self.reader, "")["soul"][0]["text"], "保留口吻")
        with self.assertRaisesRegex(MemoryFailure, "view_revision_conflict"):
            self.memory.import_view("SOUL")
