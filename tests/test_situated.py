from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase

from scripts.eval_situated import PROBES, prepare


class SituatedTests(TestCase):
    def test_offline_pairs_keep_history_separate_from_ordinary_recall(self):
        with TemporaryDirectory() as temp:
            for index, probe in enumerate(PROBES):
                with self.subTest(scene=probe.scene, kind=probe.kind):
                    rows = prepare(Path(temp) / str(index), index, probe)
                    arms = {row["arm"]: row for _, row in rows}
                    self.assertEqual(set(arms), {"current", "oracle"})
                    self.assertTrue(arms["oracle"]["exact_original"])
                    if probe.scene == "venue":
                        historical = probe.kind == "history"
                        quote = "集合地点原定在东门。" if historical else "安排刚变了，集合地点现在改为西门。"
                        self.assertIn(quote, [e["text"] for e in arms["oracle"]["memory"]["evidence"]])
                        self.assertNotIn("东门", str(arms["current"]["memory"]))
