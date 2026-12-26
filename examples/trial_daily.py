"""Owner-only local review of a dedicated dsh trial. No dialogue or answer text is read."""

import argparse
from collections import Counter, defaultdict
from contextlib import closing, contextmanager
from datetime import date, timedelta
import json
import os
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
from time import monotonic
from urllib.parse import urlsplit

from evernook import Ledger, MemoryFailure, Privacy
from evernook.models import timestamp
from evernook.platform.paths import external, provision_private_directory, verify_private_directory
from evernook.platform.trial import normal_followers, web_mode
from evernook.providers import ModelRouter
from evernook.service import Client


DAYS = 14
PORT = 18766
SCRIPTS = Path(__file__).resolve().parent
WEB_LABELS = {
    "idle": "Web 尚未启动",
    "starting": "正在启动 Web，等待服务确认",
    "off": "本机服务在线    ·    云端整理已关闭",
    "normal": "本机服务在线    ·    Normal 云端整理已开启，可能逐轮计费",
    "configured": "本机服务在线    ·    请在启动窗口核对模型配置",
    "occupied": "端口已占用    ·    无法核实当前服务的整理模式",
    "unknown": "无法验证本机服务    ·    请检查启动窗口和试用目录",
}
CONSOLES = {
    "chat": ("Web 与记忆服务", "可最小化。关闭会停止 Web 和后台整理。退出前请先停采集。"),
    "capture": ("会话采集", "可最小化。关闭会停止跟读。误关后重新选择原会话和原级别即可补读。"),
    "watch": ("观察任务", "关闭只会退出观察。"),
    "inbox": ("核对提案", "请对照引文核对，不确定时可以跳过。"),
}
METRICS = {
    "asked": "记忆问题", "correct": "答对", "missed": "应查未查", "irrelevant": "无关召回",
    "stale": "误用旧值", "corrections": "手动纠正", "useful": "正确沉淀", "omitted": "漏提",
    "wrong": "误提", "duplicates": "重复", "merges": "误合并", "minutes": "审核分钟",
    "extra": "不当提醒", "absent": "漏提醒",
}
CHECKS = {
    "paired": "消息成对", "replay": "补读无重复", "recall": "跨会话召回", "change": "更正后现值",
    "previous": "上一版及引文", "display": "桌宠展示", "quiet": "勿扰生效", "source": "来源吻合",
}
CHOICES = ("未核对", "通过", "异常", "未发生")


def validate(values):
    if not isinstance(values, dict) or values.keys() - (METRICS | CHECKS).keys():
        raise ValueError("记录中含有未知字段")
    for key, value in values.items():
        if key in CHECKS:
            if value not in CHOICES[1:]:
                raise ValueError("请检查核对选项")
        elif type(value) is not int or not 0 <= value <= 9999:
            raise ValueError("请填写 0 到 9999 的整数，未核对的可留空")
    if ("asked" in values) != ("correct" in values):
        raise ValueError("记忆问题和答对数需要同时填写，也可以都留空")
    for key in ("correct", "missed", "irrelevant", "stale"):
        if key in values and ("asked" not in values or values[key] > values["asked"]):
            raise ValueError(f"请核对记忆问题数和{METRICS[key]}数")
    if not values:
        raise ValueError("至少填写一项核对结果")
    return values


def activity(ledger):
    """Group by receipt day, not the date of an imported or replayed message."""
    counts = defaultdict(Counter)
    with ledger.transaction() as db:
        if not db.execute("SELECT 1 FROM ledger WHERE identity=?", (ledger.identity,)).fetchone():
            raise MemoryFailure("trial_ledger_changed")
        for day, role, total in db.execute("""
                SELECT date(recorded,'localtime'),role,count(*) FROM evidence
                WHERE entry='trial-web-capture' AND privacy=0 AND hidden=0
                AND role IN ('user','assistant') GROUP BY 1,2"""):
            counts[date.fromisoformat(day)][role] = total
        if db.execute("SELECT 1 FROM sqlite_master WHERE name='run_attempts'").fetchone():
            # A result covers the entire attempt, including other input partitions.
            # Purge cascades remove input links. Older attempts can no longer prove attribution.
            for day, kind, state, own, accepted, rejected in db.execute("""
                    WITH inputs AS (
                        SELECT i.run, e.entry='trial-web-capture' AND e.hidden=0 AND e.privacy=0 AS visible
                        FROM run_inputs i JOIN evidence e ON e.id=i.evidence)
                    SELECT date(a.started,'localtime'), j.kind, coalesce(r.state,
                        CASE WHEN j.lease=a.lease AND j.lease_until>? THEN 'running' ELSE 'interrupted' END),
                        min(i.visible) AND a.started>coalesce((SELECT max(recorded) FROM controls WHERE kind='purge'),''),
                        r.accepted, r.conversion_rejected + r.validation_rejected
                    FROM run_attempts a JOIN inputs i ON i.run=a.seq JOIN jobs j ON j.id=a.job
                    LEFT JOIN run_results r ON r.run=a.seq GROUP BY a.seq HAVING max(i.visible)""", (timestamp(),)):
                counter = counts[date.fromisoformat(day)]
                counter[kind] += 1
                counter[kind + "_done" if state == "completed" else f"{kind}_{state}"] += 1
                if accepted is None:
                    continue
                if not own:
                    counter[kind + "_unattributed"] += 1
                elif state in ("completed", "partial") or accepted or rejected:
                    counter[kind + "_reported"] += 1
                    counter[kind + "_accepted"] += accepted
                    counter[kind + "_rejected"] += rejected
                    if state == "completed" and not accepted and not rejected:
                        counter[kind + "_empty"] += 1
    return counts


def task_text(counts):
    lines = []
    for kind, title in (("micro", "微沉淀"), ("dream", "每日整理")):
        if not counts[kind]:
            lines.append(title + "    暂无关联尝试")
            continue
        parts = [title, f"完成 {counts[kind + '_done']}/{counts[kind]}"]
        if counts[kind + "_reported"]:
            parts += [f"入库 {counts[kind + '_accepted']} 条", f"拒收 {counts[kind + '_rejected']} 条",
                      f"空结果 {counts[kind + '_empty']} 次"]
        if unassigned := counts[kind + "_unattributed"]:
            parts.append(f"产出未计 {unassigned} 次")
        for state, name in (("running", "处理中"), ("partial", "部分"), ("retry", "重试"),
                            ("interrupted", "中断"), ("stale", "失效"), ("model_unconfigured", "缺模型"),
                            ("no_evidence", "缺来源")):
            if n := counts[kind + "_" + state]:
                parts.append(f"{name} {n}")
        lines.append("   ".join(parts))
    return "\n".join(lines)


@contextmanager
def diary(ledger, first=None):
    folder = ledger.root.parent / "trial-checks"
    if not folder.exists():
        try:
            provision_private_directory(folder)
        except FileExistsError:
            pass
    path = folder / "daily.sqlite3"
    files = [path, *(folder / (path.name + suffix) for suffix in ("-journal", "-wal", "-shm"))]
    if any(item.is_symlink() or item.is_junction() for item in files):
        raise MemoryFailure("unsafe_runtime_path")
    verify_private_directory(folder, extra_files=tuple(files))
    with closing(sqlite3.connect(path, isolation_level=None)) as db, db:
        db.execute("BEGIN IMMEDIATE")
        db.execute("CREATE TABLE IF NOT EXISTS trial (id INTEGER PRIMARY KEY, ledger TEXT, start TEXT)")
        db.execute("CREATE TABLE IF NOT EXISTS reviews (day TEXT PRIMARY KEY, revision INTEGER, values_json TEXT)")
        if first is not None:
            db.execute("INSERT OR IGNORE INTO trial VALUES(1,?,?)", (ledger.identity, first.isoformat()))
        row = db.execute("SELECT ledger,start FROM trial WHERE id=1").fetchone()
        if row and (row[0] != ledger.identity or not isinstance(row[1], str)):
            raise MemoryFailure("核对表属于另一本账本")
        yield db, date.fromisoformat(row[1]) if row else None


def read_days(ledger, today):
    counts = activity(ledger)
    first = min((d for d, c in counts.items() if d <= today and c["user"]), default=None)
    with diary(ledger, first) as (db, start):
        saved = {}
        for day, revision, data in db.execute("SELECT day,revision,values_json FROM reviews"):
            if not start or type(revision) is not int or revision <= 0 or type(data) is not str:
                raise ValueError("核对表格式不正确")
            saved[date.fromisoformat(day)] = revision, validate(json.loads(data))
    if not start:
        return []
    result = []
    for i in range(DAYS):
        day = start + timedelta(days=i)
        revision, values = saved.get(day, (0, {}))
        result.append((day, counts[day], revision, values))
    return result


def save(ledger, day, revision, values, today):
    data = json.dumps(validate(values), ensure_ascii=False)
    with diary(ledger) as (db, start):
        if start is None or not start <= day < start + timedelta(days=DAYS) or day > today:
            raise ValueError("只能记录试用期内已经到达的日期")
        current = db.execute("SELECT revision FROM reviews WHERE day=?", (day.isoformat(),)).fetchone()
        if (current[0] if current else 0) != revision:
            raise ValueError("另一个窗口已保存这一天，请刷新再核对")
        db.execute("INSERT OR REPLACE INTO reviews VALUES(?,?,?)", (day.isoformat(), revision + 1, data))


def totals(days):
    result = Counter()
    for _, _, _, values in days:
        for key in values.keys() & METRICS.keys():
            result[key] += values[key]
        if "asked" in values:
            result["days"] += 1
    return result


def summary_text(days):
    total = totals(days)
    lines = ["只统计填过的项目。括号内是已填天数。"]
    for key, title in METRICS.items():
        n = sum(key in values for _, _, _, values in days)
        if n:
            lines.append(f"{title}    {total[key]}  （{n} 天）")
    for key, title in CHECKS.items():
        observations = Counter(values[key] for _, _, _, values in days if key in values)
        if observations:
            lines.append(f"{title}    " + "    ".join(f"{c} {observations[c]}" for c in CHOICES if observations[c]))
    return "\n".join(lines) if len(lines) > 1 else "尚无手动核对结果。"


def destinations(root):
    router = ModelRouter.from_file(root / "models.normal.json")
    hosts = set()
    for task in ("micro", "dream"):
        provider = router.selected(task, Privacy.NORMAL)
        if not provider or not provider.remote:
            raise MemoryFailure("missing_remote_provider")
        hosts.add(urlsplit(provider.base_url).netloc)
    return "、".join(sorted(hosts))


def web_status(root, port):
    """Never infer consent from a checkbox, an occupied port, or a config file."""
    try:
        mode = web_mode(root, port)
        if mode is None:
            with socket.socket() as probe:
                probe.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
                try:
                    probe.bind(("127.0.0.1", port))
                except OSError:
                    return "occupied"
            return "idle"
        token = root / "memory/trial-web-capture.token"
        verify_private_directory(token.parent, extra_files=(token,))
        client = Client(port, token.read_text(encoding="ascii").strip(), timeout=0.5)
        client.call("capture.receipt", session="trial-readiness", source="check")
        return mode
    except (MemoryFailure, OSError, ValueError):
        return "unknown"


def open_trial(root):
    """An explicitly selected directory supplies data and pairings, never executable code."""
    if not root.is_absolute() or len(root.drive) != 2 or root != external(root):
        raise MemoryFailure("unsafe_trial_path")
    verify_private_directory(root / "trial-host")
    memory = root / "memory"
    if memory.is_symlink() or memory.is_junction():
        raise MemoryFailure("unsafe_trial_path")
    tokens = {scope: memory / f"trial-web-{scope}.token" for scope in ("capture", "recall")}
    if any(path.is_symlink() or not path.is_file() or not 0 < path.stat().st_size <= 128
           for path in tokens.values()):
        raise MemoryFailure("invalid_trial_pairing")
    verify_private_directory(memory, extra_files=tuple(tokens.values()))
    ledger = Ledger(memory)
    with ledger.transaction() as db:
        for scope, path in tokens.items():
            entry, scopes = ledger.authorize(db, path.read_text(encoding="ascii").strip(), scope)
            if entry != f"trial-web-{scope}" or scopes != {scope}:
                raise MemoryFailure("invalid_trial_pairing")
    return ledger


def command_for(root, action, *, normal=False):
    python = [sys.executable, "-I", "-B", "-X", "utf8"]
    if action in ("chat", "capture"):
        command = [*python, str(SCRIPTS / "dsh_trial.py"), action, str(root), "--port", str(PORT)]
        if action == "chat":
            command.extend(["--processing", "normal" if normal else "off"])
    elif action in ("watch", "inbox"):
        command = [*python, "-m", "evernook.cli", action, str(root / "memory")]
        if action == "watch":
            command.append("--jobs")
    else:
        raise ValueError("未知入口")
    return command


def launch(root, action, *, normal=False):
    # A separate real console keeps approval interactive and errors readable.
    args = [sys.executable, "-I", "-B", "-X", "utf8", str(SCRIPTS / "trial_daily.py"),
            "--trial-root", str(root), "--console", action]
    if action == "chat" and normal:
        args.append("--normal")
    subprocess.Popen(args, cwd=SCRIPTS, creationflags=subprocess.CREATE_NEW_CONSOLE)


def console_banner(action):
    import ctypes
    role, hint = CONSOLES[action]
    title = f"忆栖 · {role}"
    if sys.stdout.isatty():
        ctypes.windll.kernel32.SetConsoleTitleW(title)
    print(f"{title}    {hint}", flush=True)


def console(root, action, normal):
    env = os.environ.copy()
    # A process-wide setting for another host must not opt this trial into display.
    env.pop("EVERNOOK_MANEKI_TOKEN_FILE", None)
    try:
        result = subprocess.call(command_for(root, action, normal=normal), cwd=SCRIPTS, env=env)
        if result or action in ("capture", "inbox"):
            if result:
                print("启动或运行失败。请检查上方提示、Web 服务和端口 18766。")
            input("按回车关闭窗口。")
        return result
    except (KeyboardInterrupt, EOFError):
        return 0


class Panel:
    def __init__(self, window, ledger):
        import tkinter as tk
        from tkinter import ttk

        self.ledger, self.root = ledger, ledger.root.parent
        self.window = window
        self.selected, self.days = None, []
        self.saved = {}
        window.title("忆栖    /    14 天日用核对")
        window.configure(bg="#eff4f2")
        style = ttk.Style(window)
        style.theme_use("clam")
        style.configure(".", font=("Microsoft YaHei UI", 10), background="#eff4f2", foreground="#193c3b")
        style.configure("Treeview", rowheight=28, borderwidth=0, fieldbackground="white", background="white")
        style.map("Treeview", background=[("selected", "#186758")], foreground=[("selected", "white")])
        style.configure("Treeview.Heading", padding=5, font=("Microsoft YaHei UI", 9, "bold"))
        style.configure("Go.TButton", background="#176956", foreground="white", padding=(12, 6))
        style.map("Go.TButton", background=[("disabled", "#72827e"), ("active", "#125445")])
        style.configure("TButton", padding=(10, 6))
        banner = tk.Frame(window, bg="#153f3d", padx=20, pady=12)
        banner.pack(fill="x")
        tk.Label(banner, text="忆栖   /   14 天日用核对", font=("Microsoft YaHei UI", 15, "bold"),
                 bg="#153f3d", fg="white").pack(side="left")
        self.summary = tk.StringVar()
        tk.Label(banner, textvariable=self.summary, font=("Microsoft YaHei UI", 10),
                 bg="#153f3d", fg="#d4efe3").pack(side="right")
        frame = ttk.Frame(window, padding=(18, 12))
        frame.pack(fill="both", expand=True)
        actions = ttk.Frame(frame)
        actions.pack(fill="x")
        self.actions = {}
        for title, action in [("启动 Web", "chat"), ("选择采集", "capture"), ("观察任务", "watch"), ("核对提案", "inbox")]:
            button = ttk.Button(actions, text=title, command=lambda a=action: self.start(a))
            button.pack(side="left", padx=(0, 8))
            self.actions[action] = button
        self.normal = tk.BooleanVar(value=False)
        self.option = ttk.Checkbutton(actions, variable=self.normal)
        self.option.pack(side="right")
        self.starting_until = 0
        self.saw_normal = False
        runtime = ttk.Frame(frame, padding=(0, 8, 0, 0))
        runtime.pack(fill="x")
        self.web = ttk.Label(runtime, font=("Microsoft YaHei UI", 10, "bold"))
        self.web.pack(side="left")
        self.follow = ttk.Label(runtime)
        self.follow.pack(side="right")
        ttk.Label(frame, text="对话会发给 dsh 的模型。误关采集后，确认 Web 运行，再点「选择采集」，用原会话和原级别从头补读。",
                  padding=(0, 10)).pack(anchor="w")
        body = ttk.Frame(frame)
        body.pack(fill="both", expand=True)
        left = ttk.Frame(body)
        left.pack(side="left", fill="both", expand=True)
        tree = self.tree = ttk.Treeview(left, columns=("day", "messages", "score", "status"), show="headings",
                                        selectmode="browse", height=DAYS)
        for col, label, width in zip(tree["columns"], ("本地日期", "问 / 答消息", "答对 / 问题", "进度"), (106, 90, 90, 80)):
            tree.heading(col, text=label)
            tree.column(col, width=width, anchor="center")
        tree.pack(fill="both", expand=True)
        tree.bind("<<TreeviewSelect>>", self.choose)
        self.guide = tk.Frame(left, bg="white", padx=18, pady=12)
        tk.Label(self.guide, text="从第一次采集开始", font=("Microsoft YaHei UI", 13, "bold"),
                 bg="white", fg="#185a4f").pack(anchor="w", pady=(0, 8))
        for instruction in (
            "1   启动 Web，在专用会话发一条消息。",
            "2   选择采集，确认会话并输入 normal。",
            "3   在此查看自动更新的问答消息数量。",
            "4   核对来源与提案，再到新会话验证。"):
            tk.Label(self.guide, text=instruction, bg="white", fg="#224541",
                     font=("Microsoft YaHei UI", 10)).pack(anchor="w", pady=5)
        self.tasks = tk.StringVar()
        ttk.Label(frame, textvariable=self.tasks, wraplength=752, padding=(0, 5)).pack(anchor="w")
        right = ttk.Frame(body, padding=(16, 0, 0, 0))
        right.pack(side="left", fill="both")
        self.title = tk.StringVar()
        ttk.Label(right, textvariable=self.title, font=("Microsoft YaHei UI", 11, "bold")).pack(anchor="w")
        ttk.Label(right, text="只填核对过的项目。空白表示未知，0 表示核对后为零。", padding=(0, 6)).pack(anchor="w")
        fields = ttk.Frame(right)
        fields.pack(fill="x")
        self.variables = {}
        self.controls = {}
        for i, (key, title) in enumerate((METRICS | CHECKS).items()):
            row, col = i // 2, i % 2 * 2
            label = title + ("  " if key not in CHECKS else "")
            ttk.Label(fields, text=label, width=10).grid(row=row, column=col, sticky="w")
            var = self.variables[key] = tk.StringVar()
            widget = (ttk.Combobox(fields, textvariable=var, state="readonly", width=8, values=CHOICES)
                      if key in CHECKS else ttk.Entry(fields, textvariable=var, width=10))
            widget.grid(row=row, column=col + 1, padx=(4, 14), pady=3, sticky="ew")
            self.controls[key] = widget
        footer = ttk.Frame(right, padding=(0, 10))
        footer.pack(fill="x")
        self.save_button = ttk.Button(footer, text="保存当天", style="Go.TButton", command=self.submit)
        self.save_button.pack(side="right")
        ttk.Button(footer, text="刷新", command=self.refresh).pack(side="right", padx=8)
        ttk.Button(footer, text="本期汇总", command=self.report).pack(side="left")
        self.status = tk.StringVar()
        ttk.Label(frame, textvariable=self.status, padding=(0, 4), foreground="#215e50").pack(anchor="w")
        window.protocol("WM_DELETE_WINDOW", self.close)
        self.reload()
        self.show_web()
        window.after(12000, self.poll_web)
        window.update_idletasks()
        window.minsize(window.winfo_reqwidth(), window.winfo_reqheight())

    def report(self):
        from tkinter import messagebox
        messagebox.showinfo("已保存的 14 天核对汇总", summary_text(self.days), parent=self.window)

    def show_web(self):
        mode = web_status(self.root, PORT)
        if mode in ("off", "normal", "configured") or monotonic() >= self.starting_until:
            self.starting_until = 0
        elif mode in ("occupied", "idle"):
            mode = "starting"
        ready = mode == "idle"
        self.web.configure(text=WEB_LABELS[mode],
                           foreground="#885222" if mode in ("occupied", "unknown") else "#185a4f")
        self.actions["chat"].configure(state="normal" if ready else "disabled")
        configured = (self.root / "models.normal.json").is_file()
        self.option.configure(state="normal" if ready and configured else "disabled",
                              text="下次启动用云端整理 Normal（可能计费）" if configured else "未配置 models.normal.json")
        if not ready or not configured:
            self.normal.set(False)
        self.show_followers(mode)
        return mode

    def show_followers(self, mode):
        verified = mode in ("normal", "off", "configured")
        try:
            count = normal_followers(self.root, PORT)
        except (OSError, MemoryFailure):
            self.follow.configure(text="无法核实跟读状态", foreground="#885222")
            return
        if count:
            self.saw_normal = True
            label = f"Normal 跟读窗口 {count} 个" + ("" if verified else "，请检查服务")
        else:
            label = "新版 Normal 跟读已停止" if self.saw_normal else "未检测到新版 Normal 跟读"
            if mode in ("occupied", "unknown"):
                label += "，旧版请查原采集窗口"
        self.follow.configure(text=label, foreground="#185a4f" if verified and count else "#885222")

    def poll_web(self):
        try:
            if self.window.state() != "iconic":
                self.show_web()
                self.update_activity()
        except (OSError, MemoryFailure, ValueError, sqlite3.Error):
            self.tasks.set("自动更新失败，列表可能已过时。请检查账本或手动刷新。")
        finally:
            self.window.after(3000 if self.starting_until else 12000, self.poll_web)

    def update_activity(self):
        counts = activity(self.ledger)
        if not self.days:
            if any(c["user"] and day <= date.today() for day, c in counts.items()):
                self.reload()
            return
        # The saved values and revision must stay paired with the form being edited.
        for i, (day, _, revision, values) in enumerate(self.days):
            self.days[i] = day, counts[day], revision, values
            self.tree.item(str(i), values=self.row(*self.days[i]))
        if self.selected is not None:
            day, current, _, _ = self.days[self.selected]
            self.tasks.set(task_text(current))
            if day <= date.today() and self.save_button.instate(("disabled",)):
                self.show(self.selected)

    def start(self, action):
        from tkinter import messagebox
        if action == "chat" and self.show_web() != "idle":
            return
        normal = action == "chat" and self.normal.get()
        try:
            if normal and not messagebox.askokcancel(
                    "启用远端整理",
                    f"本次微沉淀和每日整理将使用 {destinations(self.root)}。\n\n"
                    "将发送待处理的普通对话、相关背景和新采集的普通内容，可能逐轮计费。"
                    "Private 不参与后台发送。Web 对话仍交给 dsh 配置的模型。\n\n继续启动？",
                    parent=self.window, default="cancel"):
                return
            launch(self.root, action, normal=normal)
            if action == "chat":
                self.starting_until = monotonic() + 10
                self.show_web()
            self.status.set("已请求打开独立窗口，请在该窗口确认运行结果。此处会更新采集和整理数量。")
        except MemoryFailure:
            self.status.set("无法确认云模型地址，请检查 models.normal.json。")
        except OSError:
            self.status.set("启动失败，请核对安装目录和运行环境。")

    @staticmethod
    def row(day, counts, rev, values):
        progress = ("未到" if day > date.today() else "已核对" if "asked" in values else "已记录" if rev
                    else "待核对" if counts["user"] else "待采集" if day == date.today() else "空缺")
        count = f"{counts['user']} / {counts['assistant']}" if counts["user"] or counts["assistant"] else "—"
        result = f"{values['correct']} / {values['asked']}" if "asked" in values else "—"
        return day.isoformat(), count, result, progress

    def reload(self, focus=None):
        try:
            self.days = read_days(self.ledger, date.today())
        except (OSError, MemoryFailure, ValueError, sqlite3.Error):
            self.status.set("读取失败，请检查核对目录权限和账本是否匹配。")
            return
        summary = totals(self.days)
        asked = summary["asked"]
        score = f"{summary['correct']} / {asked}  ·  {summary['correct'] / asked:.0%}" if asked else "暂无已评分问题"
        self.summary.set(f"已评分 {summary['days']} 天      {score}")
        self.selected = None
        self.tree.delete(*self.tree.get_children())
        for i, row in enumerate(self.days):
            self.tree.insert("", "end", iid=str(i), values=self.row(*row))
        if focus is None:
            self.status.set("首晚选取 10 至 20 轮。空结果指已完成、入库和拒收都为零的尝试。记忆是否正确需核对原话。")
        if self.days:
            self.guide.place_forget()
            index = max(0, min(DAYS - 1, ((focus or date.today()) - self.days[0][0]).days))
            self.tree.selection_set(str(index))
            self.show(index)
        else:
            self.guide.place(relx=0.5, rely=0.46, anchor="center")
            self.show(None)

    def show(self, index):
        self.selected = index
        day, counts, _, values = self.days[index] if index is not None else (None, {}, 0, {})
        editable = day is not None and day <= date.today()
        self.title.set(f"第 {index+1} 天    {day}" if day else "等待首次 Normal 采集")
        self.tasks.set(task_text(counts) if day else
                       "采集首条 Normal 用户消息后自动显示。\n安装和打开此页不计天数。")
        for key, var in self.variables.items():
            var.set(str(values.get(key, CHOICES[0] if key in CHECKS else "")))
            self.controls[key].configure(state=("readonly" if key in CHECKS else "normal") if editable else "disabled")
        self.save_button.configure(state="normal" if editable else "disabled")
        self.saved = self.contents()

    def contents(self):
        return {k: var.get().strip() for k, var in self.variables.items()}

    def discard(self):
        from tkinter import messagebox
        return self.contents() == self.saved or messagebox.askyesno(
            "未保存的核对结果", "放弃尚未保存的修改？", parent=self.window)

    def choose(self, _event):
        rows = self.tree.selection()
        if not rows or int(rows[0]) == self.selected:
            return
        if not self.discard():
            self.tree.selection_set(str(self.selected))
            return
        self.show(int(rows[0]))

    def refresh(self):
        self.show_web()
        if self.discard():
            self.reload()

    def close(self):
        if self.discard():
            self.window.destroy()

    def submit(self):
        if self.selected is None:
            return
        day, _, revision, _ = self.days[self.selected]
        try:
            values = {}
            for key, value in self.contents().items():
                if key in CHECKS and value != CHOICES[0]:
                    values[key] = value
                elif key in METRICS and value:
                    if not value.isascii() or not value.isdecimal() or len(value) > 4:
                        raise ValueError("请用最多 4 位整数填写" + METRICS[key])
                    values[key] = int(value)
            save(self.ledger, day, revision, values, date.today())
        except ValueError as exc:
            self.status.set(str(exc))
            return
        except (MemoryFailure, OSError, sqlite3.Error):
            self.status.set("保存失败，请检查核对目录权限和账本是否匹配。")
            return
        self.status.set(f"已保存 {day} 的核对结果。仅留在本机。")
        self.reload(day)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--trial-root", type=Path, help="继续使用已初始化的本机专用试用目录，需绝对路径")
    parser.add_argument("--console", choices=tuple(CONSOLES))
    parser.add_argument("--normal", action="store_true")
    args = parser.parse_args()
    root = args.trial_root or SCRIPTS
    try:
        existing = open_trial(root) if args.trial_root else None
    except (OSError, MemoryFailure, ValueError, sqlite3.Error):
        parser.error("无法继续该试用。请检查专用目录的绝对路径、账本权限及两项配对。")
    if args.console:
        console_banner(args.console)
        sys.exit(console(root, args.console, args.normal))

    import tkinter as tk
    from tkinter import messagebox

    window = tk.Tk()
    try:
        Panel(window, existing or Ledger(root / "memory"))
        window.mainloop()
    except (OSError, MemoryFailure, ValueError, sqlite3.Error):
        window.withdraw()
        messagebox.showerror("无法读取核对表", "请检查是否完成试用初始化、目录权限和账本是否匹配。")
        sys.exit(1)
