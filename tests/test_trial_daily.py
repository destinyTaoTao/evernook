"""Isolated trial ledger and numeric review, never a real chat."""
from datetime import date, timedelta
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest import TestCase, skipUnless
from unittest.mock import Mock, patch

from evernook import Event, EvidenceRef, Ledger, MemoryFailure, Privacy
from evernook import runs
from evernook.memory import Draft, Memory
from evernook.platform.paths import provision_private_directory
from evernook.platform.trial import normal_following, web_mode, web_running


@skipUnless(sys.platform == "win32", "dedicated Windows dsh trial")
class DailyTest(TestCase):
    def setUp(self):
        self.home = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.ledger = Ledger.create(self.home / "memory")
        self.writer = self.ledger.pair("trial-web-capture", {"capture"})
        source = Path(__file__).resolve().parents[1] / "examples" / "trial_daily.py"
        spec = importlib.util.spec_from_file_location("daily", source)
        self.daily = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.daily)
        self.today = date.today()

    def capture(self):
        event = Event("sample", "dsh-1", "user", "synthetic question")
        source = self.ledger.capture(self.writer, event)
        self.assertEqual(source, self.ledger.capture(self.writer, event))
        self.ledger.capture(self.writer, Event("sample", "dsh-2", "assistant", "synthetic answer"))
        return source

    def test_first_visible_selected_normal_starts_a_fixed_window_not_opening_or_replay(self):
        self.assertEqual(self.daily.read_days(self.ledger, self.today), [])
        another = self.ledger.pair("other", {"capture"})
        self.ledger.capture(another, Event("other", "x", "user", "synthetic question"))
        self.ledger.capture(self.writer, Event("private", "p", "user", "synthetic private", privacy=Privacy.PRIVATE))
        first = self.ledger.capture(self.writer, Event("withdrawn", "w", "user", "synthetic"))
        self.ledger.hide(first)
        self.assertEqual(self.daily.read_days(self.ledger, self.today), [])
        evidence = self.capture()
        days = self.daily.read_days(self.ledger, self.today)
        self.assertEqual(len(days), 14)
        self.assertEqual(days[0], (self.today, {"user": 1, "assistant": 1}, 0, {}))
        self.assertEqual(days[-1][0], self.today + timedelta(days=13))
        self.ledger.hide(evidence)
        later = self.daily.read_days(self.ledger, self.today + timedelta(days=18))
        self.assertEqual(later[0][0], self.today)
        self.assertNotIn("user", later[0][1])
        self.assertEqual(later[-1][3], {})
        self.assertEqual(self.daily.totals(later), {})
        path = self.home / "trial-checks" / "daily.sqlite3"
        self.assertNotIn(b"synthetic", path.read_bytes())

    def test_task_attempts_deduplicated_across_inputs_exclude_other_partitions(self):
        source = self.capture()
        hidden = self.ledger.capture(self.writer, Event("other", "j", "user", "ignore", privacy=Privacy.PRIVATE))
        self.ledger.ensure_tables(runs.RUN_TABLES)
        with self.ledger.transaction(write=True) as db:
            partner = db.execute("SELECT id FROM evidence WHERE role='assistant'").fetchone()[0]
            now = db.execute("SELECT recorded FROM evidence WHERE id=?", (source,)).fetchone()[0]
            for kind in ("micro", "dream"):
                db.execute("INSERT INTO jobs(id,kind,due,cutoff) VALUES(?,?,?,?)", (kind, kind, now, now))
                for state, ids in [("completed", [source, partner]), ("retry", [source]), ("completed", [hidden])]:
                    attempt = runs.start(db, kind, state, now)
                    db.executemany("INSERT INTO run_inputs VALUES (?,?)", [(attempt, item) for item in ids])
                    runs.finish(db, attempt, state, now, [], 0, 0, None, None)
        activity = self.daily.activity(self.ledger)[self.today]
        for kind in ("micro", "dream"):
            self.assertEqual((activity[kind + "_done"], activity[kind]), (1, 2))
            self.assertEqual((activity[kind + "_empty"], activity[kind + "_retry"]), (1, 1))

    def test_outputs_distinguish_accepted_rejected_empty_partial_and_unfinished(self):
        source = self.capture()
        text = "synthetic question"
        ref = EvidenceRef(source, 0, len(text), text)
        item = Memory(self.ledger).propose(Draft("fact", "trial", text, (ref,)))
        self.ledger.ensure_tables(runs.RUN_TABLES)
        with self.ledger.transaction(write=True) as db:
            now = db.execute("SELECT recorded FROM evidence WHERE id=?", (source,)).fetchone()[0]
            db.execute("""INSERT INTO jobs(id,kind,due,cutoff,lease,lease_until)
                       VALUES ('job','micro',?,?,'current','2999-01-01')""", (now, now))
            for state, outputs, conversion, validation in [
                    ("completed", [], 0, 0), ("completed", [], 2, 1), ("partial", [item], 0, 0),
                    ("retry", [], 0, 0), ("old", [], 0, 0), ("current", [], 0, 0)]:
                seq = runs.start(db, "job", state, now)
                db.execute("INSERT INTO run_inputs VALUES (?,?)", (seq, source))
                if state not in ("current", "old"):
                    runs.finish(db, seq, state, now, outputs, conversion, validation, None, None)
        day = self.daily.activity(self.ledger)[self.today]
        self.assertEqual((day["micro_done"], day["micro"]), (2, 6))
        status = self.daily.task_text(day)
        for expected in ("入库 1 条", "拒收 3 条", "空结果 1 次", "部分 1", "重试 1", "处理中 1", "中断 1"):
            self.assertIn(expected, status)
        self.assertNotIn(text, status)
        self.assertNotIn("入库", self.daily.task_text(day).splitlines()[-1])

    def test_outputs_cannot_be_attributed_after_mixed_input_hide_or_purge(self):
        source = self.capture()
        private = self.ledger.capture(self.writer, Event("p", "m", "user", "test", privacy=Privacy.PRIVATE))
        other = self.ledger.pair("another", {"capture"})
        foreign = self.ledger.capture(other, Event("n", "m", "user", "test"))
        self.ledger.ensure_tables(runs.RUN_TABLES)
        with self.ledger.transaction(write=True) as db:
            now = db.execute("SELECT recorded FROM evidence WHERE id=?", (foreign,)).fetchone()[0]
            partner = db.execute("SELECT id FROM evidence WHERE role='assistant'").fetchone()[0]
            db.execute("INSERT INTO jobs(id,kind,due,cutoff) VALUES ('job','dream',?,?)", (now, now))
            for second in (private, foreign, partner):
                seq = runs.start(db, "job", "lease", now)
                db.executemany("INSERT INTO run_inputs VALUES (?,?)", [(seq, source), (seq, second)])
                runs.finish(db, seq, "completed", now, [], 7, 2, None, None)
        day = self.daily.activity(self.ledger)[self.today]
        self.assertEqual((day["dream_rejected"], day["dream_unattributed"]), (9, 2))
        self.ledger.hide(partner)
        for purge in (False, True):
            if purge:
                self.ledger.hide(private, purge=True)
            day = self.daily.activity(self.ledger)[self.today]
            self.assertEqual((day["dream_done"], day["dream_unattributed"]), (3, 3))
            self.assertIn("产出未计 3 次", self.daily.task_text(day))
            self.assertNotIn("拒收", self.daily.task_text(day))
            self.assertNotIn("空结果", self.daily.task_text(day))

    def test_automatic_receipts_keep_the_unsaved_form_and_its_original_revision(self):
        import tkinter as tk
        window = tk.Tk()
        self.addCleanup(window.destroy)
        window.withdraw()
        with patch.object(self.daily, "web_status", return_value="idle"):
            panel = self.daily.Panel(window, self.ledger)
            self.assertFalse(panel.days)
            self.capture()
            panel.poll_web()
            self.assertEqual(panel.selected, 0)
            self.assertEqual(panel.tree.item("0", "values")[1], "1 / 1")
            panel.tree.selection_set("1")
            panel.choose(None)
            panel.poll_web()
            self.assertEqual(panel.selected, 1)
            self.assertTrue(panel.save_button.instate(("disabled",)))
            panel.tree.selection_set("0")
            panel.choose(None)
            panel.variables["asked"].set("4")
            with patch.object(self.ledger, "identity", "replacement"):
                panel.poll_web()
                self.assertIn("自动更新失败", panel.tasks.get())
            self.daily.save(self.ledger, self.today, 0, {"asked": 1, "correct": 0}, self.today)
            self.ledger.capture(self.writer, Event("sample", "dsh-3", "user", "next"))
            panel.poll_web()
            self.assertEqual(panel.tree.item("0", "values")[1], "2 / 1")
            self.assertNotIn("自动更新失败", panel.tasks.get())
            self.assertEqual(panel.variables["asked"].get(), "4")
            panel.variables["correct"].set("3")
            panel.submit()
            self.assertIn("另一个窗口", panel.status.get())
            self.assertEqual(self.daily.read_days(self.ledger, self.today)[0][3], {"asked": 1, "correct": 0})

    def test_keep_unknown_separate_from_zero_weight_by_questions_and_prevent_stale_overwrite(self):
        self.capture()
        later = self.today + timedelta(days=14)
        self.daily.read_days(self.ledger, later)
        for offset in (-1, 1, 14):
            with self.assertRaises(ValueError):
                self.daily.save(self.ledger, self.today + timedelta(days=offset), 0, {"asked": 0, "correct": 0},
                                self.today if offset == 1 else later)
        self.daily.save(self.ledger, self.today, 0, {"asked": 0, "correct": 0, "paired": "通过"}, self.today)
        with self.assertRaises(ValueError):
            self.daily.save(self.ledger, self.today, 0, {"asked": 5, "correct": 2}, self.today)
        self.daily.save(self.ledger, self.today + timedelta(days=2), 0, {"asked": 3, "correct": 2}, later)
        self.daily.save(self.ledger, self.today + timedelta(days=13), 0, {"asked": 7, "correct": 7}, later)
        days = self.daily.read_days(self.ledger, later)
        self.assertEqual(days[0][3]["asked"], 0)
        self.assertEqual(days[1][3], {})
        self.assertEqual(self.daily.totals(days), {"asked": 10, "correct": 9, "days": 3})
        self.daily.save(self.ledger, self.today, 1, {"asked": 1, "correct": 0}, later)
        self.assertEqual(self.daily.totals(self.daily.read_days(self.ledger, later))["asked"], 11)
        for invalid in [{}, {"correct": 0}, {"asked": 2, "correct": 3}, {"asked": True, "correct": 1},
                        {"wrong": -1}, {"replay": "notes"}, {"reason": "synthetic"}, {"missed": 1}]:
            with self.assertRaises(ValueError):
                self.daily.validate(invalid)
        with self.assertRaises(MemoryFailure):
            self.daily.read_days(Ledger.create(self.home / "replacement"), later)

    def test_invalid_saved_data_does_not_start_a_new_trial(self):
        self.capture()
        self.daily.read_days(self.ledger, self.today)
        with self.daily.diary(self.ledger) as (db, _):
            db.execute("INSERT INTO reviews VALUES(?,1,NULL)", (self.today.isoformat(),))
        with self.assertRaises(ValueError):
            self.daily.read_days(self.ledger, self.today)
        with self.daily.diary(self.ledger) as (db, start):
            self.assertEqual(start, self.today)
            self.assertIsNone(db.execute("SELECT values_json FROM reviews").fetchone()[0])

    def test_launch_commands_use_isolated_port_and_explicit_processing(self):
        command = self.daily.command_for
        self.assertEqual(command(self.home, "chat")[-4:], ["--port", "18766", "--processing", "off"])
        self.assertEqual(command(self.home, "chat", normal=True)[-2:], ["--processing", "normal"])
        self.assertEqual(command(self.home, "capture", normal=True)[-2:], ["--port", "18766"])
        for action in ("watch", "inbox"):
            args = command(self.home, action)
            self.assertIn(str(self.ledger.root), args)
            self.assertEqual("--jobs" in args, action == "watch")
        with self.assertRaises(ValueError):
            command(self.home, "unexpected")

    def test_runtime_releases_on_process_death_and_does_not_trust_an_unauthenticated_marker(self):
        host = self.home / "trial-host"
        provision_private_directory(host)
        code = """
import os, sys
from pathlib import Path
from evernook.platform.trial import web_mode, web_running
root = Path(sys.argv[1])
with web_running(root, 19001, 'normal'):
    assert web_mode(root, 19001) == 'normal'
    os._exit(0)
"""
        subprocess.run([sys.executable, "-I", "-B", "-c", code, self.home], check=True, timeout=10)
        self.assertIsNone(web_mode(self.home, 19001))
        with web_running(self.home, 19001, "off"):
            self.assertEqual(web_mode(self.home, 19001), "off")
            self.assertIsNone(web_mode(self.home, 19002))
            self.assertEqual(self.daily.web_status(self.home, 19001), "unknown")
        self.assertEqual((host / "web-19001.lock").read_bytes(), bytes(3))
        with web_running(self.home, 19001, "configured"):
            self.assertEqual(web_mode(self.home, 19001), "configured")
            with web_running(self.home, 19001, "normal"):
                self.assertEqual(self.daily.web_status(self.home, 19001), "unknown")
        (host / "web-19001.lock").write_bytes(b"bad")
        self.assertEqual(self.daily.web_status(self.home, 19001), "unknown")

    def test_running_mode_is_independent_of_start_setting_and_form_draft(self):
        panel = object.__new__(self.daily.Panel)
        panel.root = self.home
        panel.saw_normal = False
        panel.starting_until = 0
        panel.web, panel.follow, panel.normal, panel.option = Mock(), Mock(), Mock(), Mock()
        panel.actions = {"chat": Mock()}
        panel.reload = Mock()
        (self.home / "models.normal.json").write_text("{}", encoding="utf-8")
        for mode in ("normal", "off", "configured", "occupied", "unknown"):
            with patch.object(self.daily, "web_status", return_value=mode), patch.object(self.daily, "launch") as launch:
                panel.start("chat")
                launch.assert_not_called()
                panel.actions["chat"].configure.assert_called_with(state="disabled")
                self.assertEqual(panel.option.configure.call_args.kwargs["state"], "disabled")
                self.assertEqual(panel.web.configure.call_args.kwargs["text"], self.daily.WEB_LABELS[mode])
                panel.normal.set.assert_called_with(False)
        with patch.object(self.daily, "web_status", return_value="idle"):
            self.assertEqual(panel.show_web(), "idle")
            panel.actions["chat"].configure.assert_called_with(state="normal")
        panel.reload.assert_not_called()

    def test_following_is_separate_from_a_verified_web_mode(self):
        panel = object.__new__(self.daily.Panel)
        panel.root = self.home
        panel.saw_normal = False
        panel.follow = Mock()
        with patch.object(self.daily, "normal_followers", return_value=1):
            panel.show_followers("normal")
            self.assertIn("Normal 跟读窗口 1 个", panel.follow.configure.call_args.kwargs["text"])
            panel.show_followers("idle")
            self.assertIn("检查服务", panel.follow.configure.call_args.kwargs["text"])
        with patch.object(self.daily, "normal_followers", return_value=0):
            panel.show_followers("occupied")
            self.assertIn("原采集窗口", panel.follow.configure.call_args.kwargs["text"])
        with patch.object(self.daily, "normal_followers", side_effect=MemoryFailure("unsafe_runtime_path")):
            panel.show_followers("off")
            self.assertIn("无法核实", panel.follow.configure.call_args.kwargs["text"])

    def test_closing_the_last_normal_console_is_distinct_from_never_starting_one(self):
        provision_private_directory(self.home / "trial-host")
        panel = object.__new__(self.daily.Panel)
        panel.root = self.home
        panel.follow = Mock()
        panel.saw_normal = False

        def report(mode="occupied"):
            panel.show_followers(mode)
            return panel.follow.configure.call_args.kwargs["text"]

        with patch.object(self.daily, "launch") as launch:
            self.assertIn("未检测到", report())
            with normal_following(self.home, self.daily.PORT):
                with normal_following(self.home, self.daily.PORT):
                    self.assertIn("2 个", report())
                self.assertIn("1 个", report())
                with patch.object(self.daily, "normal_followers", side_effect=OSError()):
                    self.assertIn("无法核实", report())
            self.assertIn("新版 Normal 跟读已停止", report())
            self.assertIn("原采集窗口", report())
            self.assertIn("已停止", report("normal"))
            with normal_following(self.home, self.daily.PORT):
                self.assertNotIn("已停止", report("normal"))
                self.assertIn("1 个", report("normal"))
            launch.assert_not_called()

    def test_console_roles_are_distinct_even_when_the_terminal_ignores_titles(self):
        with patch("ctypes.windll.kernel32.SetConsoleTitleW") as title, \
                patch("sys.stdout.isatty", return_value=True), patch("builtins.print") as output:
            for action, role in (("chat", "Web 与记忆服务"), ("capture", "会话采集"),
                                 ("watch", "观察任务"), ("inbox", "核对提案")):
                self.daily.console_banner(action)
                self.assertIn(role, title.call_args.args[0])
                self.assertIn(role, output.call_args.args[0])
                if action in ("chat", "capture"):
                    self.assertIn("最小化", output.call_args.args[0])
                    self.assertIn("关闭", output.call_args.args[0])
            self.assertEqual(title.call_count, 4)

    def test_follower_can_exit_during_inspection_without_masking_bad_permissions(self):
        from evernook.platform import trial

        host = self.home / "trial-host"
        provision_private_directory(host)
        marker = host / "normal-19001-probe.lock"
        marker.touch()

        def inspect(directory, *, extra_files=()):
            if extra_files:
                if exiting:
                    marker.unlink()
                raise MemoryFailure("unsafe_runtime_permissions")

        with patch.object(trial, "verify_private_directory", side_effect=inspect):
            exiting = False
            with self.assertRaises(MemoryFailure):
                trial.normal_followers(self.home, 19001)
            exiting = True
            self.assertEqual(trial.normal_followers(self.home, 19001), 0)

    def test_confirmation_shows_only_normal_destinations_and_refuses_unusable_config(self):
        route = {"model": "unit", "remote": True, "key_env": "TRIAL_KEY"}
        settings = {"providers": {kind: {"remote": dict(route, base_url=f"https://{kind}.example.invalid/v1")}
                                  for kind in ("dream", "micro")}, "remote_tasks": ["dream", "micro"]}
        config = self.home / "models.normal.json"
        config.write_text(json.dumps(settings), encoding="utf-8")
        self.assertEqual(self.daily.destinations(self.home), "dream.example.invalid、micro.example.invalid")
        del settings["providers"]["micro"]
        config.write_text(json.dumps(settings), encoding="utf-8")
        with self.assertRaises(MemoryFailure):
            self.daily.destinations(self.home)

    @patch("subprocess.Popen")
    def test_real_console_opt_in_applies_to_this_chat_only(self, popen):
        self.daily.launch(self.home, "chat")
        self.assertEqual(popen.call_args.args[0][-2:], ["--console", "chat"])
        self.daily.launch(self.home, "chat", normal=True)
        self.assertEqual(popen.call_args.args[0][-3:], ["--console", "chat", "--normal"])
        self.daily.launch(self.home, "capture", normal=True)
        self.assertEqual(popen.call_args.args[0][-2:], ["--console", "capture"])
        with patch.dict(os.environ, EVERNOOK_MANEKI_TOKEN_FILE="other-host"), patch("builtins.input") as pause, \
                patch("subprocess.call", return_value=0) as call:
            self.assertEqual(self.daily.console(self.home, "capture", False), 0)
            self.assertNotIn("EVERNOOK_MANEKI_TOKEN_FILE", call.call_args.kwargs["env"])
            pause.assert_called_once()
            self.assertEqual(self.daily.console(self.home, "inbox", False), 0)
            self.assertEqual(pause.call_count, 2)
            self.assertEqual(self.daily.console(self.home, "chat", False), 0)
            self.assertEqual(pause.call_count, 2)
