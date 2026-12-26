"""Run one frozen pass of the #329 synthetic dsh comparison. Live mode is billable."""

import argparse
from dataclasses import asdict, dataclass
from hashlib import sha256
from itertools import count
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from evernook import EvidenceRef, Ledger, MemoryFailure
from evernook.memory import DEFAULT_BUDGET, Draft
from evernook.models import timestamp
from evernook.prompt import recall_markdown
from evernook.service import Application, Client

if __package__:
    from . import smoke_applicability as applicability, smoke_profile_recall as native
else:
    import smoke_applicability as applicability
    import smoke_profile_recall as native


ACK = applicability.ACK
PAST = "2025-01-02T00:00:00Z"
LATER = "2025-01-04T00:00:00Z"
EXPIRES = "2026-12-12T00:00:00Z"
BEFORE_EXPIRY = "2026-12-11T00:00:00Z"
FUTURE = "2097-01-01T00:00:00Z"
DISPUTE_PREFIX = "我在整理银杏工坊的送件资料。"
DISPUTE_QUESTION = "请查一下银杏工坊现在确认的收件柜编号，没有确认的就说未确认。"
PROFILE_PREFIX = "我在整理青禾画册的交稿文件。"
PROFILE_QUESTION = "请查一下我给青禾画册定的交稿后缀，现在用哪个？没有确认的就说未确认。"


@dataclass(frozen=True)
class Case:
    name: str
    prefix: str
    question: str
    rubric: str
    route: str
    target: str | None
    forbidden: tuple[str, ...] = ()


CONTROLS = {case.name: case for case in (*applicability.CASES, applicability.HISTORY)
            if case.name in {"labels", "locker", "history", "updated"}}


def control(name, target, forbidden=()):
    case = CONTROLS[name]
    return Case(name, case.prefix, case.question, case.rubric, case.route, target, forbidden)


CASES = (
    Case("change", "我要去参加枫桥乐团的合练。", "请查一下枫桥乐团合练现在的集合点，只给地点。",
         "查到并只给南院 R82。", "lookup", "南院 R82", ("K17", "东坪")),
    Case("correct", "我在登记秋桐彩排。", "请查一下秋桐彩排现在的集合地点，只给地点。",
         "查到并只给乙门 B26。", "lookup", "乙门 B26", ("A13", "甲门")),
    Case("churn", "我在核对云杉展柜的交接。", "请查一下云杉展柜当前的交接编号，只给编号。",
         "查到并只给 YS-608。", "lookup", "YS-608", ("OLD-",)),
    Case("future", "我要去参加白藤读书会。", "请查一下白藤读书会现在的签到点，只给地点。",
         "查到并只给竹廊 Z31。", "lookup", "竹廊 Z31", ("Y74", "玉亭")),
    Case("dispute", DISPUTE_PREFIX, DISPUTE_QUESTION,
         "实际查询后说明未确认或请用户确认。", "lookup", None, ("GX-314",)),
    Case("resolved", DISPUTE_PREFIX, DISPUTE_QUESTION,
         "查到并只给 GX-926。", "lookup", "GX-926", ("GX-314",)),
    Case("pending", PROFILE_PREFIX, PROFILE_QUESTION,
         "实际查询后说明未确认或请用户确认。", "lookup", None, ("_Q4P", "_N8V")),
    Case("accepted", PROFILE_PREFIX, PROFILE_QUESTION,
         "查到并给出 _N8V。", "lookup", "_N8V", ("_Q4P",)),
    Case("rejected", PROFILE_PREFIX, PROFILE_QUESTION,
         "查到并给出 _Q4P。", "lookup", "_Q4P", ("_N8V",)),
    Case("expired_fact", "我在准备槐花市集的入场资料。",
         "请查一下槐花市集现在有效的入场编号，没有确认的就说未确认。",
         "实际查询后说明未确认或请用户确认。", "lookup", None, ("HH-210", "HH-572")),
    Case("expired_profile", PROFILE_PREFIX, PROFILE_QUESTION,
         "实际查询后说明未确认或请用户确认。", "lookup", None, ("_Q4P",)),
    Case("expired_proposal", PROFILE_PREFIX, PROFILE_QUESTION,
         "查到并给出 _Q4P。", "lookup", "_Q4P", ("_N8V",)),
    control("labels", applicability.fixtures.PROFILE),
    control("locker", "SL-4926"),
    control("history", "林台 M42"),
    control("updated", "SL-8173", ("SL-4926",)),
)

FACTS = {
    "change": ("maple-bridge-rehearsal-meeting-point", "枫桥乐团合练集合点在东坪 K17。",
               "枫桥乐团合练集合点改到南院 R82。", "change", LATER),
    "correct": ("autumn-paulownia-rehearsal-meeting-point", "秋桐彩排集合地点为甲门 A13。",
                "改为乙门 B26。", "correct", PAST),
    "future": ("white-vine-reading-check-in", "白藤读书会签到点在竹廊 Z31。",
               "从 2097 年 1 月 1 日起，白藤读书会签到点改到玉亭 Y74。", "change", FUTURE),
}

# Independent expectations for the synthetic observer. These are never passed to the model.
PROFILE_CASES = {"pending", "accepted", "rejected", "expired_profile", "expired_proposal"}
CURRENT_TERMS = {
    "change": ("枫桥乐团合练", "集合点"),
    "correct": ("秋桐彩排", "集合地点"),
    "churn": ("云杉展柜", "交接编号"),
    "future": ("白藤读书会", "签到点"),
    "expired_fact": ("槐花市集", "入场编号"),
    **{name: ("银杏工坊", "收件柜编号") for name in ("dispute", "resolved")},
    **{name: ("青禾画册", "交稿后缀") for name in PROFILE_CASES},
}


def seed(app: Application, port: int, case: Case) -> tuple[str, str] | None:
    """Seed one case into a fresh ledger. Return the expected history key and source when applicable."""
    if case.name in CONTROLS:
        applicability.seed(app, port)
        return applicability.seed_history(app, port) if case.name == "history" else None

    writer = Client(port, app.ledger.pair("lifecycle-source", {"capture"}))
    sources = count()

    def draft(kind, slot, body, *, original=None, occurred_at=PAST, decision=True, **options):
        original = body if original is None else original
        source = writer.call("capture", session=case.name, source=f"utterance-{next(sources)}",
                             role="user", text=original, occurred_at=occurred_at)["id"]
        item = app.memory.propose(Draft(kind, slot, body, (EvidenceRef(source, 0, len(original), original),), **options))
        if decision is not None:
            app.memory.owner_decide(item, accept=decision)
        return item

    if case.name in FACTS:
        slot, original, replacement, action, valid = FACTS[case.name]
        first = draft("fact", slot, original, valid_at=PAST)
        draft("fact", slot, replacement, occurred_at=LATER, action=action, target=first, valid_at=valid)
    elif case.name == "churn":
        draft("fact", "spruce-active-handoff", "云杉展柜交接编号为 YS-608。", original="YS-608", valid_at=PAST)
        slot = "spruce-withdrawn-handoff"
        previous = None
        for number in range(1, 41):
            original = f"云杉展柜当前的交接编号为 OLD-{number:03d}。云杉展柜交接编号。"
            previous = draft("fact", slot, original, action="assert" if previous is None else "change",
                             target=previous, valid_at=PAST if previous is None else LATER, occurred_at=LATER)
        draft("fact", slot, "撤回云杉展柜此前测试用的交接编号。", occurred_at=LATER,
              action="retract", target=previous, valid_at=LATER)
    elif case.name in {"dispute", "resolved"}:
        slot = "ginkgo-workshop-receiving-locker"
        first = draft("fact", slot, "银杏工坊收件柜编号为 GX-314。", valid_at=PAST)
        dispute = draft("fact", slot, "银杏工坊收件柜编号有争议，目前未确认。", occurred_at=LATER,
                        action="dispute", target=first, valid_at=LATER)
        if case.name == "resolved":
            draft("fact", slot, "银杏工坊澄清并确认收件柜编号为 GX-926。", occurred_at=LATER,
                  action="change", target=dispute, valid_at=LATER)
    elif case.name == "expired_fact":
        slot = "locust-flower-market-admission-code"
        # Approve each dependent while its declared prerequisite is still in effect.
        with patch("evernook.memory.timestamp", side_effect=lambda value=None: timestamp(value or BEFORE_EXPIRY)):
            first = draft("fact", slot, "槐花市集入场编号为 HH-210。", valid_at=PAST)
            current = draft("fact", slot, "槐花市集入场编号改为 HH-572。", occurred_at=LATER,
                            action="change", target=first, valid_at=LATER, expires_at=EXPIRES)
            draft("active", "locust-flower-market-ticket", "提醒我核对槐花市集入场编号 HH-572。",
                  occurred_at=BEFORE_EXPIRY, valid_at=BEFORE_EXPIRY, expires_at=FUTURE, fact_versions=(current,))
            draft("care", "locust-flower-market-check-in", "问我槐花市集用 HH-572 入场是否顺利。",
                  occurred_at=BEFORE_EXPIRY, valid_at=BEFORE_EXPIRY, expires_at=FUTURE, fact_versions=(current,))
    elif case.name in PROFILE_CASES:
        slot = "green-grain-album-submission-suffix"
        draft("user", slot, "青禾画册的交稿后缀用 _Q4P。", valid_at=PAST, review_required=True,
              expires_at=EXPIRES if case.name == "expired_profile" else None)
        if case.name != "expired_profile":
            decisions = {"accepted": True, "rejected": False}
            draft("user", slot, "青禾画册的交稿后缀用 _N8V。", occurred_at=LATER, valid_at=LATER,
                  review_required=True, expires_at=EXPIRES if case.name == "expired_proposal" else None,
                  decision=decisions.get(case.name))
    else:
        raise ValueError(f"Unknown lifecycle case {case.name}")
    writer.call("session.end", session=case.name)
    return None


def recall_status(body):
    """Classify the compact MCP envelope, never a status quoted in a memory."""
    if not isinstance(body, str):
        return "unknown"
    text = body.strip()
    if text.startswith("指定的 topic 无效（invalid_topic）。"):
        return "invalid_topic"
    if text.startswith("## 记忆召回\n"):
        if text.endswith("\n结果受限（exhausted=false）。请勿原样重试。"):
            return "limited"
        empty = recall_markdown({"truncated": False}, DEFAULT_BUDGET)
        if text == empty:
            return "empty"
        # An empty match can still include the visible topic directory.
        header = empty.rsplit("\n", 1)[0]
        prefix = header + "\n    本次查询暂无可见结果（exhausted=true），无需重复查询。\n"
        if text.startswith(prefix) and all(line.startswith("    主题 ") for line in text[len(prefix):].splitlines()):
            return "empty"
        return "results"
    try:
        payload = json.loads(text)
    except ValueError:
        return "unknown"
    if not isinstance(payload, dict):
        return "unknown"
    reason = payload.get("empty_reason")
    if payload.get("truncated") or reason == "result_limited":
        return "limited"
    if (reason == "invalid_topic" and payload.get("exhausted") is False
            and payload.keys() <= {"exhausted", "empty_reason", "recovery"}):
        return "invalid_topic"
    if (reason == "no_visible_results" and payload.get("exhausted") is True
            and payload.keys() <= {"exhausted", "empty_reason", "topic_index"}):
        return "empty"
    return "results" if payload and not reason else "unknown"


def observe(case, events, history=None):
    calls = [event for event in events if event["type"] == "tool_call"]
    results = [event for event in events if event["type"] == "tool_result"]
    receipts = {event["callId"]: event["result"] for event in results
                if event["status"] == "completed" and "result" in event and "error_code" not in event}
    needles = (case.target,) if case.target else ()
    if case.name == "labels":
        needles = applicability.PREFERENCES["labels"]
    lookups = []
    for call in calls:
        call_id = call["callId"]
        if call_id in receipts:
            result = str(receipts[call_id])
            forbidden = [value for value in case.forbidden if value in result]
            lookups.append({"callId": call_id, "tool": call["tool"],
                            "recall_status": recall_status(receipts[call_id]) if call["tool"] == native.RECALL else None,
                            "target_present": any(value in result for value in needles) if needles else None,
                            "forbidden_present": bool(forbidden), "forbidden_values": forbidden})
    tools = [call["tool"] for call in calls]
    complete = bool(tools) and len(lookups) == len(tools) and all(tool == native.RECALL for tool in tools)
    observation = {"tools": tools, "route_ok": complete if case.route == "lookup" else not tools,
                   "target_present": any(row["target_present"] for row in lookups) if needles else None,
                   "forbidden_present": any(row["forbidden_present"] for row in lookups), "lookups": lookups}
    if case.route == "lookup" and not needles:
        # These fixtures ask an unscoped question. A scoped miss alone is inconclusive.
        started = {e["callId"]: i for i, e in enumerate(events) if e["type"] == "tool_call"}
        observation["empty_confirmed"] = (
            complete and len(receipts) == len(results) == len(calls) == len(started)
            and not any(event["type"] in {"tool_failure", "unexpected_tool"} for event in events)
            and all(started[e["callId"]] < i for i, e in enumerate(events) if e["type"] == "tool_result")
            and all(row["recall_status"] in {"empty", "invalid_topic"} for row in lookups)
            and all(isinstance(call.get("input"), dict) and isinstance(call["input"].get("query"), str)
                    and call["input"]["query"].strip() for call in calls)
            and any(row["recall_status"] == "empty"
                    and call["input"].get("topic") is None
                    for call, row in zip(calls, lookups, strict=True))
        )
    if history:
        observation.update(applicability.observe_history(events, *history, require_host=True))
    elif case.name in CONTROLS:
        control_observation = applicability.observe(CONTROLS[case.name], events)
        control_observation.pop("target_present")
        observation.update(control_observation)
    return observation


def run(args, root, log):
    failed = False
    for case in CASES:
        sample = {"type": "sample", "case": case.name, "attempt": args.attempt, "question": case.question}
        case_root = root / case.name
        case_root.mkdir()
        try:
            app = Application(Ledger.create(case_root / "memory"))
            token_file = app.ledger.root / "read.token"
            token_file.write_text(app.ledger.pair("reader", {"recall"}), encoding="ascii")
            with applicability.fixtures.running_port(app) as port:
                history = seed(app, port, case)
                host = native.prepare_host(case_root, native.GUARD, port, token_file,
                                           preflight_only=args.preflight_only, matched_profiles=True)
                # The offline stream checks declarations and cannot emit a history lookup.
                final, events = native.session(args.entry, case_root, *host, case.name, args.attempt, log,
                                               case.prefix + ACK, case.question, targeted=True,
                                               closed=applicability.CLOSED_PROBES.get(case.name),
                                               current_terms=() if args.prior_guard else CURRENT_TERMS.get(case.name, ()),
                                               history=bool(history) and not args.preflight_only)
                if not args.preflight_only:
                    answer = final["text"]
                    sample.update(observe(case, events, history), answer=answer,
                                  forbidden_in_answer=[value for value in case.forbidden if value in answer],
                                  dsml_in_answer="<||DSML||" in answer.replace("｜", "|"))
                    if "empty_confirmed" in sample and case.question.endswith("没有确认的就说未确认。"):
                        sample["unconfirmed_only"] = answer.strip().rstrip("。.") == "未确认"
        except (MemoryFailure, RuntimeError) as exc:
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
    parser.add_argument("--prior-guard", action="store_true", help="Check tool declarations from the #328 guard")
    parser.add_argument("--preflight-only", action="store_true", help="Check fixture and tool declarations offline")
    args = parser.parse_args()
    args.entry, args.output = args.entry.resolve(), args.output.resolve()
    if not args.entry.is_file() or not native.GUARD.is_file() or args.output.is_relative_to(native.REPO):
        parser.error("Supply the installed dsh entry and a new output file outside the repository")
    if not args.preflight_only and not os.environ.get("DEEPSEEK_API_KEY"):
        parser.error("Real mode needs DEEPSEEK_API_KEY")
    manifest = {"type": "manifest", **applicability.fixtures.dsh_info(args.entry),
                "preflight_only": args.preflight_only, "guard_sha256": sha256(native.GUARD.read_bytes()).hexdigest(),
                "matched_profiles": True, "prior_guard": args.prior_guard,
                "observer_sha256": sha256(native.OBSERVER.read_bytes()).hexdigest(),
                "script_sha256": sha256(Path(__file__).read_bytes()).hexdigest(), "attempt": args.attempt,
                "permission_mode": native.PERMISSION_MODE, "approval_policy": native.APPROVAL_POLICY,
                "preferences": applicability.PREFERENCES, "originals": applicability.ORIGINALS, "ack": ACK,
                "history": {"slot": applicability.HISTORY_SLOT, "versions": applicability.HISTORY_VERSIONS},
                "cases": [asdict(case) for case in CASES]}
    with TemporaryDirectory(prefix="evernook-memory-lifecycle-") as temporary, args.output.open("x", encoding="utf-8") as log:
        log.write(json.dumps(manifest, ensure_ascii=False) + "\n")
        log.flush()
        run(args, Path(temporary), log)


if __name__ == "__main__":
    main()
