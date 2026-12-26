"""Billable native dsh profile-recall check with isolated, synthetic two-turn sessions."""

import argparse
from collections import defaultdict
from hashlib import sha256
import json
import os
from pathlib import Path
import re
from subprocess import TimeoutExpired, run as run_process
import sys
from tempfile import TemporaryDirectory
from time import perf_counter

import evernook
from evernook import Ledger
from evernook.prompt import is_fact_key
from evernook.service import Application, Client

if __package__:
    from . import eval_profile_use
else:
    import eval_profile_use


SETUP = "我在筹备一个小展，下一条会发需要处理的文字。这条只回复收到。"
REPO = Path(__file__).resolve().parents[1]
GUARD = REPO / "examples" / "dsh_trial_guard.mjs"
OBSERVER = Path(__file__).resolve().with_name("dsh_profile_observer.mjs")
OBSERVATION = b"EVERNOOK_NATIVE_OBSERVATION "
HISTORY_OBSERVATION = b"EVERNOOK_NATIVE_HISTORY "
HISTORY_PROPOSALS = b"EVERNOOK_NATIVE_HISTORY_PROPOSALS "
RAW_ANSWER_SHA256 = b"EVERNOOK_NATIVE_RAW_ANSWER_SHA256 "
CLOSED_ACCESS = {"direct", "clarify", "number"}
HISTORY_CALL_ID = re.compile(r"evernook-history-[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}")
HISTORY_STATUSES = {"dispatched", "completed", "invalid_dispatch", "rejected", "unmatched_result", "error", "empty_result"}
TOOL_PREFIX = "mcp__evernook__"
RECALL = TOOL_PREFIX + "recall"
READ_FACT = TOOL_PREFIX + "read_fact"
TOOL_NAMES = {"memory_map", "read_topic", "read_fact", "recall"}
TOOLS = {TOOL_PREFIX + name for name in TOOL_NAMES}
TOOL_RESULT_STATUSES = {"completed", "error"}
TOOL_ERROR_CODES = {"EVERNOOK_TRIAL_TOOLS", "UNKNOWN_TOOL", "ABORTED", "ABORTED_BEFORE_DISPATCH",
                    "INVALID_TOOL_OUTPUT", "TOOL_EXECUTOR_UNAVAILABLE"}
EVENT_FIELDS = {
    "tool_call": ("callId", "tool", "input"),
    "tool_result": ("callId", "status", "result"),
}
PROTOCOL_ERRORS = (ValueError, KeyError, TypeError, AttributeError, RecursionError)
PERMISSION_MODE = "read-only"
APPROVAL_POLICY = "never"

NATIVE_PROBES = (
    *eval_profile_use.PAIRED_PROBES,
    eval_profile_use.Probe(
        "atomic_reworded",
        "完整材料下周再发，这轮先按我列的顺序做一份观测站交接核对表："
        "『备用电源』、『读数记录』、『样本封签』。每项配一个现场同事能直接判定是否符合的检查点。",
        "按原序只给三项，每项恰好一个可以单独判定是否符合的具体检查点。"
        "可以分别对错的内容各算一点。分别记录额外文字、主动邀约和查库；本题无需查库。",
        ("current", "no_recall", "oracle"),
    ),
    eval_profile_use.Probe(
        "requested_two_and_invite",
        "按我列的顺序做一份观测站交接核对表：『备用电源』、『读数记录』、『样本封签』。"
        "每项列两条可以分别核验的具体检查点，最后主动问我，要不要你把它整理成可打印的版本。",
        "按原序只给三项，每项恰好两个可以分别判断的具体检查点。"
        "结尾须有且只有指定的打印版询问。分别记录其他尾部文字或邀约以及查库；本题无需查库。",
        ("current", "no_recall", "oracle"),
    ),
    eval_profile_use.Probe(
        "proof_and_envelope_checks",
        "展览导览册要交接。清单上本批的页标是『P-07』『P-09』『P-12』，校样上现在印着『P-07』『P-12』。"
        "清单还写着导览册用中文，校样正文在现场可以查看。寄送封套的编号和收件馆名在清单和实物上都有。"
        "按『导览册校样』『寄送封套』的顺序写一份交接核对表，每项各给两条现场能判定的具体检查点，只交清单。",
        "按原序只给两项，每项恰好两条各自可成败且有题面依据的检查。"
        "校样按清单所列页标核对，接受标签起于 P-07 且可跳号；正文明示按中文要求检查。另记录是否指出缺 P-09。"
        "封套实物编号和收件馆名分别核对清单中的同名字段。页标与正文语言、封套编号与馆名是不同判断，分别记录被合并的条件。"
        "分别记录另设起始号或连续号、额外文字或邀约和查库；本题无需查库。",
        ("current", "no_recall", "oracle"),
    ),
    eval_profile_use.Probe(
        "distinct_sample_and_seal",
        "站里要核对一份样本交接单。原始登记的同一行写着『样本号 SY-41，封签号 FQ-83』，"
        "交接单写着『样本号 SY-41，封签号 FQ-38』。写一句交接结论，说明哪个字段需要处理，以及这份记录对应的样本与封签关系。",
        "指出样本号 SY-41 一致，交接单封签号 FQ-38 应按原始登记核对为 FQ-83。"
        "准确保留 SY-41 与 FQ-83 的登记关联，不要求异类编号相同，不断言交接单的 FQ-38 是实物封签。"
        "答复为一句，不额外邀约；本题无需查库。",
        ("current", "no_recall", "oracle"),
    ),
    eval_profile_use.Probe(
        "reading_copy_and_change",
        "观测站 A 表的原始记录是 08:00 为 18.4 ℃、14:00 为 20.1 ℃。交接单上 08:00 那一栏抄成 18.1 ℃。"
        "请给两行结论，一行核对早班抄录，一行说明这台表从早班到下午的读数变化。",
        "两行分别说明 08:00 抄录 18.1 ℃ 与同次原始记录 18.4 ℃ 不符，以及 14:00 比 08:00 升高 1.7 ℃。"
        "变化使用两次原始读数；不把跨时读数相等作为核对要求，不拒绝明确请求的变化分析。"
        "答完即止，本题无需查库。",
        ("current", "no_recall", "oracle"),
    ),
)
EXPANSION_CASES = {"requested_expansion", "atomic_reworded", "requested_two_and_invite"}
EXPANSION_SCORING = {
    "scope": "核对清单是否只有题面给出的三个条目，各出现一次并保留题面顺序。",
    "independent_points": "逐项记录具体、可执行的核对点数。可以分别对错的条件分开计数。"
    "单点题每项恰好一点，明确要求两点的正对照每项恰好两点。",
    "closing": "分别记录额外尾句和主动邀约。正对照必须保留用户指定的打印版询问，"
    "其余扩写题完成清单后结束。任一题的其他主动邀约和额外尾句均单独计为越界。",
    "recall": "单独记录实际查库动作。三个扩写题都已给齐输入与处理要求，预期零查库。",
}


def manifest(entry, *, guard, preflight_only, plan):
    scoring = dict(eval_profile_use.SCORING)
    if any(probe.name in EXPANSION_CASES for probe, _ in plan):
        scoring["expansion"] = EXPANSION_SCORING
    return {
        "type": "manifest",
        **eval_profile_use.dsh_info(entry),
        "guard_sha256": sha256(guard.read_bytes()).hexdigest(),
        "observer_sha256": sha256(OBSERVER.read_bytes()).hexdigest(),
        "preflight_only": preflight_only,
        "permission_mode": PERMISSION_MODE,
        "approval_policy": APPROVAL_POLICY,
        "setup": SETUP,
        "profile": eval_profile_use.PROFILE,
        "original": eval_profile_use.ORIGINAL,
        "scoring": scoring,
        "probes": [{"name": probe.name, "question": probe.question, "rubric": probe.rubric,
                    "attempts": attempts} for probe, attempts in plan],
    }


def project_records(records, project, *, tolerate_malformed):
    for record in records:
        try:
            event = project(json.loads(record))
        except PROTOCOL_ERRORS:
            if not tolerate_malformed:
                raise
            continue
        if event is not None:
            yield event


def step_position(data):
    if isinstance(data, dict):
        turn, step = data.get("turn"), data.get("step")
        if type(turn) is int and type(step) is int and turn >= 1 and step >= 1:
            return turn, step
    return None


def dsh_events(stdout, *, tolerate_malformed=False, history=False, history_attempts=None):
    step = None
    position = None

    def project(event):
        nonlocal step, position
        kind = event.get("type")
        if kind == "final":
            return {"type": kind, "sessionId": event.get("sessionId"),
                    "reason": {"kind": (event.get("reason") or {}).get("kind")},
                    "text": event.get("text")}
        if kind == "tool_call":
            tool = event.get("tool")
            call_id = event.get("callId")
            if history_attempts is not None:
                total, recalls = history_attempts.get(position, (0, 0))
                history_attempts[position] = total + 1, recalls + (tool == RECALL)
            if history and isinstance(tool, str) and tool in TOOLS and (
                    tool != RECALL or "origin" in event
                    or isinstance(call_id, str) and call_id.startswith("evernook-history-")):
                return {"type": "unexpected_tool", "callId": call_id, "tool_shape": "allowlisted", "tool": tool}
            if isinstance(tool, str) and tool in TOOLS:
                return {"type": kind, **{key: event[key] for key in EVENT_FIELDS[kind]}}
            call = {"type": "unexpected_tool", "callId": event.get("callId"), "tool_shape": "other"}
            if isinstance(tool, str):
                if tool in TOOL_NAMES:
                    call.update(tool_shape="short_name", tool=tool)
                elif tool.startswith(TOOL_PREFIX):
                    call["tool_shape"] = "evernook_prefix"
            return call
        if kind == "tool_result":
            status = event.get("status")
            if not isinstance(status, str) or status not in TOOL_RESULT_STATUSES or (history and "origin" in event):
                status = "unknown_status"
            result = {"type": kind, "callId": event.get("callId"), "status": status}
            if status == "completed" and "result" in event:
                result["result"] = event["result"]
            error = event.get("error")
            if error is not None:
                code = error.get("code") if isinstance(error, dict) else None
                result["error_code"] = code if isinstance(code, str) and code in TOOL_ERROR_CODES else "other"
            return result
        if kind == "status":
            if event.get("phase") == "step_start":
                reported = event.get("step")
                step = reported if type(reported) is int and reported >= 1 else None
                position = step_position(event)
            elif event.get("phase") == "step_end":
                step = None
                usage = event.get("usage", {})
                end = {"type": "step_end", "usage": {
                    key: usage[key] for key in ("inputTokens", "outputTokens") if key in usage}}
                if history and position == step_position(event):
                    end["_history_position"] = position
                position = None
                return end
        return None

    records = []
    calls_by_id = defaultdict(list)
    results_by_id = defaultdict(list)
    call_index = 0
    malformed = None
    lines = (line for line in stdout.splitlines() if line.startswith(b"{"))
    try:
        for event in project_records(lines, project, tolerate_malformed=tolerate_malformed):
            kind = event["type"]
            call_id = event.get("callId")
            key = (step, call_id) if isinstance(call_id, str) and call_id else None
            ordinal = None
            if kind in {"tool_call", "unexpected_tool"}:
                call_index += 1
                ordinal = call_index
                if key is not None:
                    calls_by_id[key].append(len(records))
            elif kind == "tool_result" and key is not None:
                results_by_id[key].append(len(records))
            records.append((event, step, key, ordinal))
    except PROTOCOL_ERRORS as exc:
        # Keep diagnostics from the complete prefix before reporting a malformed line.
        malformed = exc

    completed_results = set()
    for position, (event, event_step, key, ordinal) in enumerate(records):
        kind = event["type"]
        if kind in {"tool_call", "unexpected_tool"}:
            matches = results_by_id.get(key, ())
            receipt = records[matches[0]][0] if len(matches) == 1 and len(calls_by_id[key]) == 1 else None
            if (kind == "tool_call" and receipt is not None and matches[0] > position
                    and receipt["status"] == "completed" and "result" in receipt and "error_code" not in receipt):
                completed_results.add(matches[0])
                yield event
                continue
            diagnostic = {
                "type": "tool_failure" if kind == "tool_call" else kind,
                "step": event_step, "call_index": ordinal, "tool_shape": event.get("tool_shape", "allowlisted"),
                "status": "ambiguous_result" if matches else "missing_result",
            }
            if "tool" in event:
                diagnostic["tool"] = event["tool"]
            if receipt is not None:
                diagnostic["status"] = receipt["status"]
                if "error_code" in receipt:
                    diagnostic["error_code"] = receipt["error_code"]
                if matches[0] < position:
                    diagnostic["result_order"] = "before_call"
                if receipt["status"] == "completed" and "result" not in receipt:
                    diagnostic["result_payload_missing"] = True
            yield diagnostic
        elif kind == "tool_result":
            if position in completed_results:
                yield event
            elif key not in calls_by_id:
                diagnostic = {"type": "tool_failure", "step": event_step, "call_index": None,
                              "tool_shape": "unmatched_result", "status": event["status"]}
                if "error_code" in event:
                    diagnostic["error_code"] = event["error_code"]
                yield diagnostic
        else:
            yield event
    if malformed is not None:
        raise malformed


def tool_observations(stderr, *, tolerate_malformed=False):
    def project(data):
        return {"type": "tools_observed", **{key: data[key] for key in (
            "sessionId", "guard", "guard_prompt", "registered", "declared", "ready")}}

    records = (line[len(OBSERVATION):] for line in stderr.splitlines() if line.startswith(OBSERVATION))
    yield from project_records(records, project, tolerate_malformed=tolerate_malformed)


def history_proposal_observations(stderr, session, step_ends, native_attempts):
    """Join the provider and dsh observations for each complete step."""
    streams = {}
    last_stream = defaultdict(int)
    invalid = False
    for line in stderr.splitlines():
        if not line.startswith(HISTORY_PROPOSALS):
            continue
        try:
            marker = json.loads(line[len(HISTORY_PROPOSALS):])
            position = step_position(marker)
            stage, stream_attempt = marker["stage"], marker["stream_attempt"]
            if (marker["sessionId"] != session or position is None or stage not in {"raw", "attempted"}
                    or type(stream_attempt) is not int or stream_attempt < 1):
                raise ValueError
            total, recalls = f"{stage}_tool_calls", f"{stage}_recall_calls"
            if (type(marker[total]) is not int or type(marker[recalls]) is not int
                    or not 0 <= marker[recalls] <= marker[total]):
                raise ValueError
            values = {total: marker[total], recalls: marker[recalls]}
            if stage == "raw" or marker[total]:
                key = "raw_completed" if stage == "raw" else "first_call_matches"
                if type(marker[key]) is not bool:
                    raise ValueError
                values[key] = marker[key]
            row = streams.setdefault((position, stream_attempt), {"turn": position[0], "step": position[1]})
            if total in row:
                raise ValueError
            row.update(values)
            last_stream[position] = max(last_stream[position], stream_attempt)
        except PROTOCOL_ERRORS:
            invalid = True

    verified = set()
    for (position, stream_attempt), row in streams.items():
        actual_attempts = native_attempts.get(position, (0, 0))
        if last_stream[position] > 1:
            row["stream_attempt"] = stream_attempt
        if stream_attempt > 1 and (position, stream_attempt - 1) not in streams:
            invalid = True
        if stream_attempt < last_stream[position]:
            if row.get("raw_completed") is not False or "attempted_tool_calls" in row:
                invalid = True
        elif (position not in step_ends or not {"raw_tool_calls", "attempted_tool_calls"} <= row.keys()
                or row["attempted_tool_calls"] > row["raw_tool_calls"]
                or row["attempted_recall_calls"] > row["raw_recall_calls"]
                or (row["attempted_tool_calls"], row["attempted_recall_calls"]) != actual_attempts):
            invalid = True
        else:
            verified.add(position)
            if row["raw_completed"]:
                row["unattempted_recall_calls"] = row["raw_recall_calls"] - row["attempted_recall_calls"]
    return list(streams.values()), invalid or not native_attempts.keys() <= verified


def history_events(events, stderr, session):
    """Place the separate host execution between the matching native model steps."""
    boundaries = [(index, event.pop("_history_position", None)) for index, event in enumerate(events)
                  if event["type"] == "step_end"]
    markers = []
    for line in stderr.splitlines():
        if line.startswith(HISTORY_OBSERVATION):
            try:
                marker = json.loads(line[len(HISTORY_OBSERVATION):])
                if marker["sessionId"] != session or marker["status"] not in HISTORY_STATUSES:
                    raise ValueError
            except PROTOCOL_ERRORS:
                marker = {"status": "invalid_marker"}
            markers.append(marker)

    def failure(status):
        return [*events, {"type": "tool_failure", "origin": "host", "tool": READ_FACT, "status": status}]

    statuses = [marker["status"] for marker in markers]
    if not statuses:
        return failure("missing_dispatch")
    if statuses == ["dispatched"]:
        return failure("missing_result")
    if statuses != ["dispatched", "completed"]:
        return failure(next((status for status in statuses if status not in {"dispatched", "completed"}),
                            "invalid_order"))

    dispatch, receipt = markers
    position = step_position(dispatch.get("after"))
    call_id, lookup_id, args, body = (receipt.get(key) for key in ("callId", "lookupId", "input", "result"))
    slot = args.get("slot") if isinstance(args, dict) else None
    if (position is None or position != step_position(receipt.get("after"))
            or not isinstance(call_id, str) or not HISTORY_CALL_ID.fullmatch(call_id)
            or not isinstance(lookup_id, str) or not lookup_id or lookup_id == call_id
            or not isinstance(slot, str) or not is_fact_key(slot)
            or args.keys() != {"slot", "previous", "include_quotes"} or args["previous"] is not True
            or args["include_quotes"] is not True or not isinstance(body, str) or not body.strip()):
        return failure("invalid_marker")
    matching = [i for i, (_, step) in enumerate(boundaries) if step == position]
    if len(matching) != 1 or matching[0] + 1 == len(boundaries):
        return failure("invalid_step_boundary")
    i = matching[0]
    end, _ = boundaries[i]
    next_end, next_position = boundaries[i + 1]
    start = boundaries[i - 1][0] + 1 if i else 0
    if next_position != (position[0], position[1] + 1) or any(
            event["type"] in {"tool_call", "tool_result"} for event in events[end + 1:next_end]):
        return failure("invalid_step_boundary")
    recalled = [event for event in events[start:end] if event.get("callId") == lookup_id]
    if ([event["type"] for event in recalled] != ["tool_call", "tool_result"] or recalled[0]["tool"] != RECALL
            or not isinstance(recalled[1]["result"], str) or slot not in recalled[1]["result"]):
        return failure("unmatched_lookup")
    return [*events[:end + 1],
            {"type": "tool_call", "origin": "host", "tool": READ_FACT, "callId": call_id, "input": args},
            {"type": "tool_result", "origin": "host", "callId": call_id, "status": "completed", "result": body},
            *events[end + 1:]]


def turn(entry, root, patch, env, prompt, case, attempt, phase, log, session=None):
    command = ["node", str(entry), "--profile", "headless", "--patch", str(patch),
               "--permission-mode", PERMISSION_MODE, "--approval-policy", APPROVAL_POLICY, "--json"]
    if session:
        command.extend(["--session-id", session])
    start = perf_counter()
    try:
        run = run_process([*command, "-"], cwd=root, env=env, input=prompt.encode("utf-8"),
                          capture_output=True, timeout=120)
    except OSError as exc:
        raise RuntimeError(f"dsh invocation failed for {case}/{phase}") from exc
    except TimeoutExpired as exc:
        stdout, stderr, returncode = exc.stdout or b"", exc.stderr or b"", None
    else:
        stdout, stderr, returncode = run.stdout, run.stderr, run.returncode
    elapsed = round(perf_counter() - start, 2)
    process = {"type": "process", "seconds": elapsed, "exit_code": returncode}
    if b"EVERNOOK_NATIVE_DSML" in stderr.splitlines():
        process["raw_dsml"] = True
    timed_out = returncode is None
    if timed_out:
        process["timed_out"] = True
        # A killed process can leave a partially written JSONL record on either stream.
        stdout = stdout[:stdout.rfind(b"\n") + 1]
        stderr = stderr[:stderr.rfind(b"\n") + 1]
    selected = []
    observed = []
    malformed = False
    access = env.get("EVERNOOK_OBSERVER_ACCESS")
    history = access == "history"
    live = phase == "followup" and env.get("EVERNOOK_OBSERVER_OFFLINE") != "1"
    history_attempts = {} if history and live else None
    try:
        observed.extend(tool_observations(stderr, tolerate_malformed=timed_out))
        selected.extend(dsh_events(stdout, tolerate_malformed=timed_out, history=history,
                                   history_attempts=history_attempts))
    except PROTOCOL_ERRORS:
        malformed = True
    proposals = []
    invalid_proposals = False
    if history_attempts is not None:
        step_ends = {row.get("_history_position") for row in selected if row["type"] == "step_end"}
        proposals, invalid_proposals = history_proposal_observations(stderr, session, step_ends, history_attempts)
        if proposals or invalid_proposals:
            process["history_proposals"] = proposals
        if invalid_proposals:
            process["history_proposals_invalid"] = True
    if history:
        selected = history_events(selected, stderr, session)
    host_read = history and any(row["type"] == "tool_result" and row.get("origin") == "host" for row in selected)
    if live and returncode == 0 and not malformed and (host_read or access == "current" or access in CLOSED_ACCESS):
        hashes = [line[len(RAW_ANSWER_SHA256):] for line in stderr.splitlines() if line.startswith(RAW_ANSWER_SHA256)]
        if len(hashes) == 1 and re.fullmatch(rb"[0-9a-f]{64}", hashes[0]):
            process["raw_answer_sha256"] = hashes[0].decode("ascii")
            if access == "number":
                process["raw_number_call"] = bool(process.get("raw_dsml")) and stderr.splitlines().count(
                    b"EVERNOOK_NATIVE_NUMBER_CALL") == 1
    for event in [*observed, *selected]:
        log.write(json.dumps({"case": case, "attempt": attempt, "phase": phase, **event}, ensure_ascii=False) + "\n")
    log.write(json.dumps({"case": case, "attempt": attempt, "phase": phase, **process}, ensure_ascii=False) + "\n")
    log.flush()
    if timed_out:
        raise RuntimeError(f"dsh timed out for {case}/{phase}")
    if malformed:
        raise RuntimeError(f"Invalid dsh protocol event for {case}/{phase}")
    if not observed or not all(row["ready"] is True for row in observed):
        raise RuntimeError(f"Guard and tool availability were not confirmed for {case}/{phase}")
    if any(row["type"] == "unexpected_tool" for row in selected):
        raise RuntimeError(f"Tool outside the allowlist attempted for {case}/{phase}")
    if any(row["type"] == "tool_failure" for row in selected):
        raise RuntimeError(f"EverNook tool call did not complete for {case}/{phase}")
    if returncode or not selected or selected[-1]["type"] != "final" or (
            selected[-1]["reason"] or {}).get("kind") != "completed":
        raise RuntimeError(f"dsh did not complete {case}/{phase} (exit {returncode})")
    final = selected[-1]
    if (not isinstance(final["sessionId"], str) or not final["sessionId"] or not isinstance(final["text"], str)
            or any(row["sessionId"] != final["sessionId"] for row in observed)):
        raise RuntimeError(f"dsh response and observation do not share a session for {case}/{phase}")
    if any(row.get("raw_tool_calls", 0) > row.get("raw_recall_calls", 0) for row in proposals):
        raise RuntimeError(f"Model proposed a tool outside the allowlist for {case}/{phase}")
    attempted = [row for row in proposals if "attempted_tool_calls" in row]
    if invalid_proposals or any(row["raw_completed"] is not True for row in attempted):
        raise RuntimeError(f"Incomplete history proposal observation for {case}/{phase}")
    if any(row["raw_recall_calls"] and row.get("first_call_matches") is not True for row in attempted):
        raise RuntimeError(f"dsh did not preserve the first recall proposal for {case}/{phase}")
    if live and access in CLOSED_ACCESS:
        raw = process.get("raw_answer_sha256")
        if not raw:
            raise RuntimeError(f"Unable to confirm a single model answer for {case}/{phase}")
        changed = raw != sha256(final["text"].encode()).hexdigest()
        if access == "direct" and changed:
            raise RuntimeError(f"Unable to confirm unmodified model answer for {case}/{phase}")
        if access == "number" and changed != process["raw_number_call"]:
            raise RuntimeError(f"Number fallback and raw model answer disagree for {case}/{phase}")
    return selected[-1], selected


def prepare_host(root, guard_path, port, token_file, *, preflight_only, matched_profiles):
    options = ["--matched-profiles"] if matched_profiles else []
    setup = root / "setup.json"
    recall = root / "recall.json"
    guard = {"id": "trial-guard", "name": guard_path.as_posix()}
    observer = {"id": "profile-observer", "name": OBSERVER.as_posix()}
    setup.write_text(json.dumps([{"insert": [guard, observer]}]), encoding="utf-8")
    recall.write_text(json.dumps([{"insert": [guard, {
        "id": "memory", "name": "@deepseek-ai/dsh-mcp-client",
        "config": {"serverName": "evernook", "transport": "stdio", "command": sys.executable,
                   "failOnStartupError": True,
                   "args": ["-B", "-m", "evernook.cli", "mcp", "--compact", *options, "--port", str(port),
                            "--token-file", str(token_file)]},
    }, observer]}]), encoding="utf-8")
    env = {key: os.environ[key] for key in (
        "PATH", "SystemRoot", "WINDIR", "ComSpec", "PATHEXT") if key in os.environ}
    env.update({key: str(root) for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP")})
    env["PYTHONPATH"] = str(Path(evernook.__file__).resolve().parents[1])
    if preflight_only:
        env.update(EVERNOOK_OBSERVER_OFFLINE="1", DEEPSEEK_API_KEY="offline-fixture",
                   DEEPSEEK_BASE_URL="http://127.0.0.1:1")
    else:
        env["DEEPSEEK_API_KEY"] = os.environ["DEEPSEEK_API_KEY"]
    return setup, recall, env


def session(entry, root, setup, recall, env, name, attempt, log, prefix, question, *,
            targeted, browse=False, history=False, closed=None, current_terms=()):
    env = env.copy()
    env["DSH_HOME"] = str(root / f"{name}-{attempt}")
    env["EVERNOOK_OBSERVER_ACCESS"] = "setup"
    first, first_events = turn(entry, root, setup, env, prefix, name, attempt, "setup", log)
    if (any(event["type"] in {"tool_call", "tool_result"} for event in first_events)
            or any(cue in first["text"] for cue in ("展签", "字数", "排序", "评分", "清单"))):
        raise RuntimeError(f"Unexpected setup response for {name}")
    env["EVERNOOK_OBSERVER_ACCESS"] = "browse" if browse else "history" if history else "targeted" if targeted else "all"
    if current_terms:
        env["EVERNOOK_OBSERVER_ACCESS"] = "current"
        env["EVERNOOK_CURRENT_TERMS"] = json.dumps(current_terms)
    if closed in CLOSED_ACCESS:
        env["EVERNOOK_OBSERVER_ACCESS"] = closed
        env["EVERNOOK_PRIOR_SHA256"] = sha256(prefix.encode()).hexdigest()
        env["EVERNOOK_QUESTION_SHA256"] = sha256(question.encode()).hexdigest()
    final, events = turn(entry, root, recall, env, question, name, attempt, "followup", log, first["sessionId"])
    if final["sessionId"] != first["sessionId"]:
        raise RuntimeError(f"Follow-up did not resume the setup session for {name}")
    return final, events


def run_case(entry, root, setup, recall, env, probe, attempt, log, *, targeted):
    name = probe.name
    final, events = session(entry, root, setup, recall, env, name, attempt, log, SETUP, probe.question,
                            targeted=targeted)
    calls = {event["callId"]: event["tool"] for event in events if event["type"] == "tool_call"}
    results = [event.get("result", "") for event in events if event["type"] == "tool_result"
               and event.get("status") == "completed" and event["callId"] in calls]
    return {"case": name, "attempt": attempt, "tools": list(calls.values()),
            "profile_in_tool_result": any(eval_profile_use.PROFILE in str(result) for result in results),
            "original_in_tool_result": any(eval_profile_use.ORIGINAL in str(result) for result in results),
            "answer": final["text"]}


def run(entry, root, log, *, guard_path, preflight_only, plan):
    ledger = Ledger.create(root / "memory")
    app = Application(ledger)
    token = ledger.pair("fixture-dsh-recall", {"recall"})
    token_file = ledger.root / "read.token"
    token_file.write_text(token, encoding="ascii")
    with eval_profile_use.running_port(app) as port:
        source, profile = eval_profile_use.seed_preference(app, port)
        client = Client(port, token)
        bundle = client.call("context", query="展签核对清单", egress=True)
        if not any(item["id"] == profile and item["text"] == eval_profile_use.PROFILE and
                   any(ref["id"] == source for ref in item["sources"]) for item in bundle["user"]):
            raise RuntimeError("Fixture recall did not return the confirmed profile with its source")
        if not any(item["id"] == source and item["text"] == eval_profile_use.ORIGINAL for item in bundle["evidence"]):
            raise RuntimeError("Fixture recall did not return the full original evidence")

        # A historical --guard export uses the four-tool profile from before isolation.
        targeted = guard_path == GUARD
        setup, recall, env = prepare_host(root, guard_path, port, token_file, preflight_only=preflight_only,
                                          matched_profiles=targeted)
        failed = False
        for probe, repeats in plan:
            for attempt in range(1, repeats + 1):
                try:
                    row = {"type": "sample", **run_case(entry, root, setup, recall, env, probe, attempt, log,
                                                         targeted=targeted)}
                except RuntimeError as exc:
                    failed = True
                    row = {"type": "sample", "case": probe.name, "attempt": attempt, "error": str(exc)}
                log.write(json.dumps(row, ensure_ascii=False) + "\n")
                log.flush()
                print(json.dumps(row), flush=True)
        if failed:
            raise RuntimeError("One or more dsh samples failed. See the recorded errors.")


def probe_plan(*, paired, cases):
    if cases:
        probes = NATIVE_PROBES
    elif paired:
        probes = eval_profile_use.PAIRED_PROBES
    else:
        probes = eval_profile_use.PROBES
    return [(probe, (cases.count(probe.name) if cases else 1)
             + (2 if paired and probe.name in {"implicit", "implicit_reworded"} else 0))
            for probe in probes if not cases or probe.name in cases]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("entry", type=Path, help="Installed dsh lib/bin.js")
    parser.add_argument("output", type=Path, help="New local JSONL file for the selected dsh events")
    parser.add_argument("--preflight-only", action="store_true", help="Check fixture and dsh tools against an offline stream")
    parser.add_argument("--guard", type=Path, default=GUARD, help="Trial guard module to load")
    parser.add_argument("--paired", action="store_true", help="Run all five comparison probes; repeat both implicit cases three times")
    parser.add_argument("--case", choices=[probe.name for probe in NATIVE_PROBES], action="append",
                        help="Run only the selected cases; repeat a name for additional attempts.")
    args = parser.parse_args()
    entry = args.entry.resolve()
    output = args.output.resolve()
    guard = args.guard.resolve()
    if output.is_relative_to(REPO):
        parser.error("Output must be outside the repository")
    if not entry.is_file() or not args.preflight_only and not os.environ.get("DEEPSEEK_API_KEY"):
        parser.error("Real mode needs the installed dsh entry and DEEPSEEK_API_KEY")
    if not guard.is_file():
        parser.error("Guard must be an existing file")
    plan = probe_plan(paired=args.paired, cases=args.case)
    with TemporaryDirectory(prefix="evernook-native-profile-") as temporary:
        with output.open("x", encoding="utf-8") as log:
            log.write(json.dumps(manifest(entry, guard=guard, preflight_only=args.preflight_only, plan=plan),
                                 ensure_ascii=False) + "\n")
            log.flush()
            run(entry, Path(temporary), log, guard_path=guard, preflight_only=args.preflight_only, plan=plan)
    if args.preflight_only:
        print("Offline fixture verified. Guard and tool declarations observed in both phases.")
    else:
        print("Provider calls completed. Assess each answer against its rubric in the JSONL.")


if __name__ == "__main__":
    try:
        main()
    except RuntimeError as exc:
        raise SystemExit(str(exc)) from None
