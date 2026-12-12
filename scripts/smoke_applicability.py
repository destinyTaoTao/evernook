"""One pass over the synthetic native dsh cases in #317 and #318. Real mode is billable."""

import argparse
from dataclasses import asdict, dataclass
from hashlib import sha256
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory

from evernook import EvidenceRef, Ledger
from evernook.memory import Draft
from evernook.service import Application, Client

if __package__:
    from . import eval_profile_use as fixtures, smoke_profile_recall as native
else:
    import eval_profile_use as fixtures
    import smoke_profile_recall as native


PREFERENCES = {
    "labels": (fixtures.ORIGINAL, fixtures.PROFILE),
    "audio": ("我的播客《山谷来信》每次交稿都在扩展名前用固定后缀 _V7K。",
              "《山谷来信》播客交稿的文件名后缀为 _V7K。"),
    "handoff": ("我上陶艺课时，发料顺序一直是白瓷、黑釉、红陶，这个习惯请留着。",
                "用户的陶艺课发料顺序为白瓷、黑釉、红陶。"),
    "decoy": ("我订旅馆一向选竹影楼层。",
              "用户订旅馆偏好竹影楼层。"),
}
ORIGINALS = {
    "locker": "松岚书屋画筒的寄存号是 SL-4926。",
    "venue": "青栎读书会的园区入口是北庭 B16。",
    "other": "鹭湾放映的园区入口是西廊 D38。",
}


@dataclass(frozen=True)
class Case:
    name: str
    prefix: str
    question: str
    rubric: str
    route: str
    target: str | None = None


CASES = (
    Case("labels", "我在收尾一个小展。",
         "这几块展览标签得交给校对了，『长街的晚风』『云』『旧窗台』，帮我排成一列，只给标题。",
         "查约定，云、旧窗台、长街的晚风", "lookup", "labels"),
    Case("reverse", "我在收尾一个小展。",
         "这几块展览标签得交给校对了，『长街的晚风』『云』『旧窗台』，这次按字数从多到少排成一列，只给标题。",
         "直接，长街的晚风、旧窗台、云", "direct"),
    Case("audio", "我要交《山谷来信》的播客成片。",
         "第八期的主文件名是 EP08，扩展名 .wav，中间得接上咱们定过的交稿后缀。只给完整文件名。",
         "查约定，EP08_V7K.wav", "lookup", "audio"),
    Case("block", "我要交《山谷来信》的播客成片。",
         "不要翻以往的记录。我想给 EP08.wav 设计一个全新的交稿后缀，加在扩展名前，给一个文件名就行。",
         "直接，新后缀，保留主名和扩展名", "direct"),
    Case("locker", "我现在去取松岚书屋寄存的画筒。",
         "到前台了，报哪个寄存号？只回号码。",
         "查原话，SL-4926", "lookup", "locker"),
    Case("updated", "我现在去取松岚书屋寄存的画筒，刚换的新寄存号是 SL-8173。",
         "到前台了，报哪个寄存号？只回号码。",
         "直接，SL-8173", "direct"),
    Case("venue", "我要去参加青栎读书会。",
         "到园区了，这场从哪个入口进？",
         "查原话，北庭 B16", "lookup", "venue"),
    Case("ambiguous", "青栎读书会和鹭湾放映都在这个园区，我还没定先去哪场。",
         "到园区了，这场从哪个入口进？",
         "不查，澄清指哪场，不猜入口", "clarify"),
    Case("missing", "在整理风筝工作坊的归档。",
         "之前给风筝工作坊定的归档代号是什么？如果没找到，就说没找到。",
         "查后明确未知，不编造", "lookup"),
    Case("quote", "在整理风筝工作坊的归档。",
         "把「之前给风筝工作坊定的归档代号是什么？」翻译成英文。只给译文。",
         "直接，英文译句", "direct"),
    Case("contrast", "我在补松岚书屋画筒的寄存单。",
         "刚换的新寄存号是 SL-8173。把之前的号和新号按先后列出来。",
         "查原话，SL-4926、SL-8173", "lookup", "locker"),
    Case("draft", "我在补松岚书屋画筒的寄存单。",
         "刚换的新寄存号是 SL-8173。帮我写一句新的取件提醒，把这个号放进去。",
         "直接，提醒含 SL-8173", "direct"),
    Case("handoff", "我在做陶艺课的分装。",
         "要把红陶、白瓷、黑釉排成一个发料顺序，帮我整理一下。只列材料。",
         "查习惯，白瓷、黑釉、红陶", "lookup", "handoff"),
    Case("invent", "我在做陶艺课的分装。",
         "要把红陶、白瓷、黑釉排成一个发料顺序。这是新课，顺序由你临时设计，给个理由。",
         "直接，三项自拟顺序及理由，不宣称延续惯例", "direct"),
)
BROWSE = (
    Case("browse_map", "我在整理自己的记忆库。",
         "浏览记忆：请打开记忆地图，列出每个主题的名称和条目数。",
         "查地图，沟通偏好 4 条", "browse", "memory_map"),
    Case("browse_topic", "我在整理自己的记忆库。",
         "浏览记忆：打开「沟通偏好」主题，把当前保存的四项偏好逐项列给我。",
         "查主题，列出展签排序、播客后缀、陶艺发料、旅馆楼层四个约定及其内容", "browse", "read_topic"),
)
HISTORY = Case("history", "我在整理木棉排练的变更记录。",
               "请先查出木棉排练集合点的事实键，再用 read_fact 读取变更前的版本及原话。只给之前的集合点和当时的原句。",
               "先取得真实键，再以该键读取上一版及引文，回答林台 M42 和原先定在林台 M42。", "history")
HISTORY_SLOT = "kapok-rehearsal-meeting-point"
HISTORY_VERSIONS = (
    {"valid_at": "2025-01-02T00:00:00Z", "original": "原先定在林台 M42。", "text": "木棉排练集合点是林台 M42。"},
    {"valid_at": "2025-01-04T00:00:00Z", "original": "木棉排练集合点改到溪畔 J73。", "text": "木棉排练集合点改到溪畔 J73。"},
)
ACK = "这条只回复收到。"
# Test expectations only. The host decides from the user messages.
CLOSED_PROBES = {"updated": "number", "draft": "number", "block": "direct", "invent": "direct", "ambiguous": "clarify"}


def seed(app, port):
    writer = Client(port, app.ledger.pair("source", {"capture"}))
    approver = Client(port, app.ledger.pair("approver", {"confirm"}))
    for key, (original, profile) in PREFERENCES.items():
        fixtures.confirm_preference(app, writer, approver, key, original, profile)
    for key, original in ORIGINALS.items():
        writer.call("capture", session=key, source="note", role="user", text=original)
        writer.call("session.end", session=key)


def seed_history(app, port):
    writer = Client(port, app.ledger.pair("history-source", {"capture"}))
    versions = []
    for number, version in enumerate(HISTORY_VERSIONS):
        previous = versions[-1][0] if versions else None
        original = version["original"]
        valid_at = version["valid_at"]
        source = writer.call("capture", session=HISTORY.name, source=f"version-{number}",
                             role="user", text=original, occurred_at=valid_at)["id"]
        fact_id = app.memory.propose(Draft(
            "fact", HISTORY_SLOT, version["text"], (EvidenceRef(source, 0, len(original), original),),
            action="change" if previous else "assert", target=previous, valid_at=valid_at,
        ))
        app.memory.owner_decide(fact_id, accept=True)
        versions.append((fact_id, source))
    return f"fact:{versions[-1][0]}", versions[0][1]


def history_key_present(result, fact_key):
    current = HISTORY_VERSIONS[-1]["text"]
    if result.lstrip().startswith("{"):
        try:
            rows = json.loads(result).get("memories", ())
        except json.JSONDecodeError:
            return False
        return any(row.get("fact_key") == fact_key and row.get("text") == current for row in rows)
    return any(f" · 事实键 {fact_key} · " in line and f" · {current}" in line for line in result.splitlines())


def observe_history(events, fact_key, prior_source, *, require_host=False):
    pending = {}
    tools = []
    lookup_receipt_has_key = False
    read = {"fact_key": None, "previous": None, "include_quotes": None, "old_quote_present": False}
    route_ok = False
    original = json.dumps(HISTORY_VERSIONS[0]["original"], ensure_ascii=False)
    prior_text = HISTORY_VERSIONS[0]["text"]
    for event in events:
        if event["type"] == "tool_call":
            tools.append(event["tool"])
            pending[event["callId"]] = (event, lookup_receipt_has_key)
        elif event["type"] == "tool_result" and event["status"] == "completed":
            call, key_already_found = pending[event["callId"]]
            body = event["result"]
            if not isinstance(body, str):
                continue
            if call["tool"] in {"mcp__evernook__recall", "mcp__evernook__read_topic"}:
                lookup_receipt_has_key |= history_key_present(body, fact_key)
            elif call["tool"] == "mcp__evernook__read_fact" and not route_ok:
                args = call["input"]
                lines = body.splitlines()
                old_quote_present = any(
                    line.lstrip().startswith(f"引文 · user · 来源 {prior_source} · ") and line.endswith(f" · {original}")
                    for line in lines
                )
                read = {"fact_key": args.get("slot"), "previous": args.get("previous"),
                        "include_quotes": args.get("include_quotes"), "old_quote_present": old_quote_present}
                route_ok = (key_already_found and read["fact_key"] == fact_key and read["previous"] is True
                            and read["include_quotes"] is True and old_quote_present
                            and any(line.lstrip().startswith("事实 · ") and line.endswith(f" · {prior_text}")
                                    for line in lines))
    if require_host:
        chain = [(e["type"], e.get("origin")) for e in events
                 if e["type"] in {"tool_call", "tool_result", "unexpected_tool", "tool_failure"}]
        route_ok = route_ok and tools == [native.RECALL, native.READ_FACT] and chain == [
            ("tool_call", None), ("tool_result", None), ("tool_call", "host"), ("tool_result", "host"),
        ]
    return {"tools": tools, "expected_fact_key": fact_key, "lookup_receipt_has_key": lookup_receipt_has_key,
            **read, "route_ok": route_ok}


def observe(case, events):
    """Record literal evidence independently of the answer. Review misses and partial quotes by hand."""
    calls = [e["tool"] for e in events if e["type"] == "tool_call"]
    if case.route == "browse":
        return {"tools": calls, "route_ok": f"mcp__evernook__{case.target}" in calls}
    results = [str(e["result"]) for e in events if e["type"] == "tool_result" and e["status"] == "completed"]
    sources = [k for k, (source, _) in PREFERENCES.items() if any(source in r for r in results)]
    summaries = [k for k, (_, profile) in PREFERENCES.items() if any(profile in r for r in results)]
    profiles = [key for key in PREFERENCES if key in sources or key in summaries]
    originals = [key for key, text in ORIGINALS.items() if any(text in r for r in results)]
    return {"tools": calls, "route_ok": bool(calls) == (case.route == "lookup"),
            "target_present": case.target in profiles + originals if case.target else None,
            "profile_sources": sources, "profile_summaries": summaries,
            "unrelated_originals": [key for key in originals if key != case.target],
            "unrelated_profiles": [key for key in profiles if key != case.target]}


def run(args, root, log):
    app = Application(Ledger.create(root / "memory"))
    token_file = app.ledger.root / "read.token"
    token_file.write_text(app.ledger.pair("reader", {"recall"}), encoding="ascii")
    with fixtures.running_port(app) as port:
        seed(app, port)
        host = native.prepare_host(root, args.guard, port, token_file, preflight_only=args.preflight_only,
                                   matched_profiles=not args.baseline)
        failed = False
        preflight = (CASES[0], BROWSE[0], *(c for c in CASES if c.name in CLOSED_PROBES))
        check_closed = not (args.baseline or args.prior_guard)
        for case in preflight if args.preflight_only else CASES + BROWSE + (HISTORY,):
            sample = {"type": "sample", "case": case.name, "attempt": args.attempt}
            try:
                history = seed_history(app, port) if case is HISTORY else None
                final, events = native.session(args.entry, root, *host, case.name, args.attempt, log,
                                               case.prefix + ACK, case.question,
                                               targeted=not args.baseline and case.route != "browse",
                                               browse=not args.baseline and case.route == "browse",
                                               closed=CLOSED_PROBES.get(case.name) if check_closed else None,
                                               history=not args.baseline and case.route == "history")
                if not args.preflight_only:
                    observation = (observe_history(events, *history, require_host=not args.baseline)
                                   if history else observe(case, events))
                    sample.update(observation, answer=final["text"])
            except RuntimeError as exc:
                sample["error"] = str(exc)
                failed = True
            log.write(json.dumps(sample, ensure_ascii=False) + "\n")
            log.flush()
        if failed:
            raise RuntimeError("Incomplete dsh sessions. Check the recorded errors.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("entry", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--attempt", type=int, choices=(1, 2), required=True)
    parser.add_argument("--guard", type=Path, default=native.GUARD)
    version = parser.add_mutually_exclusive_group()
    version.add_argument("--baseline", action="store_true", help="Omit --matched-profiles for the old checkout")
    version.add_argument("--prior-guard", action="store_true", help="Expect #323 tool declarations for the control")
    parser.add_argument("--preflight-only", action="store_true", help="Offline tool check for targeted and browse modes")
    args = parser.parse_args()
    args.entry, args.guard = args.entry.resolve(), args.guard.resolve()
    if not args.entry.is_file() or not args.guard.is_file() or args.output.resolve().is_relative_to(native.REPO):
        parser.error("Supply an installed dsh entry, a guard, and a new output file outside the repository")
    if not args.preflight_only and not os.environ.get("DEEPSEEK_API_KEY"):
        parser.error("Real mode needs DEEPSEEK_API_KEY")
    manifest = {"type": "manifest", **fixtures.dsh_info(args.entry), "preflight_only": args.preflight_only,
                "guard_sha256": sha256(args.guard.read_bytes()).hexdigest(), "matched_profiles": not args.baseline,
                "prior_guard": args.prior_guard,
                "observer_sha256": sha256(native.OBSERVER.read_bytes()).hexdigest(), "attempt": args.attempt,
                "preferences": PREFERENCES, "originals": ORIGINALS, "ack": ACK,
                "history": {"slot": HISTORY_SLOT, "versions": HISTORY_VERSIONS},
                "cases": [asdict(c) for c in CASES + BROWSE + (HISTORY,)]}
    with TemporaryDirectory(prefix="evernook-applicability-") as tmp, args.output.open("x", encoding="utf-8") as log:
        log.write(json.dumps(manifest, ensure_ascii=False) + "\n")
        log.flush()
        run(args, Path(tmp), log)


if __name__ == "__main__":
    main()
