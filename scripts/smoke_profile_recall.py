"""Billable native dsh profile-recall check with isolated, synthetic two-turn sessions."""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
from subprocess import TimeoutExpired, run as run_process
import sys
from tempfile import TemporaryDirectory
from time import perf_counter

import evernook
from evernook import Ledger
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
TOOLS = {"mcp__evernook__" + name for name in ("memory_map", "read_topic", "read_fact", "recall")}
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


def dsh_events(stdout, *, tolerate_malformed=False):
    allowed_call_ids = set()

    def project(event):
        kind = event.get("type")
        if kind == "final":
            return {"type": kind, "sessionId": event.get("sessionId"),
                    "reason": {"kind": (event.get("reason") or {}).get("kind")},
                    "text": event.get("text")}
        elif kind == "tool_call":
            if event.get("tool") in TOOLS:
                call = {key: event[key] for key in EVENT_FIELDS[kind]}
                allowed_call_ids.add(call["callId"])
                return {"type": kind, **call}
            return {"type": "unexpected_tool"}
        elif kind == "tool_result" and event.get("callId") in allowed_call_ids:
            if event.get("status") == "completed":
                return {"type": kind, **{key: event[key] for key in EVENT_FIELDS[kind]}}
            return {"type": kind, "callId": event["callId"], "status": "error"}
        elif kind == "status" and event.get("phase") == "step_end":
            usage = event.get("usage", {})
            return {"type": "step_end", "usage": {
                key: usage[key] for key in ("inputTokens", "outputTokens") if key in usage}}
        return None

    yield from project_records((line for line in stdout.splitlines() if line.startswith(b"{")),
                               project, tolerate_malformed=tolerate_malformed)


def tool_observations(stderr, *, tolerate_malformed=False):
    def project(data):
        return {"type": "tools_observed", **{key: data[key] for key in (
            "sessionId", "guard", "guard_prompt", "registered", "declared", "ready")}}

    records = (line[len(OBSERVATION):] for line in stderr.splitlines() if line.startswith(OBSERVATION))
    yield from project_records(records, project, tolerate_malformed=tolerate_malformed)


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
    timed_out = returncode is None
    if timed_out:
        process["timed_out"] = True
        # A killed process can leave a partially written JSONL record on either stream.
        stdout = stdout[:stdout.rfind(b"\n") + 1]
        stderr = stderr[:stderr.rfind(b"\n") + 1]
    selected = []
    observed = []
    malformed = False
    try:
        observed.extend(tool_observations(stderr, tolerate_malformed=timed_out))
        selected.extend(dsh_events(stdout, tolerate_malformed=timed_out))
    except PROTOCOL_ERRORS:
        malformed = True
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
    call_ids = {row["callId"] for row in selected if row["type"] == "tool_call"}
    completed_ids = {row["callId"] for row in selected
                     if row["type"] == "tool_result" and row["status"] == "completed"}
    if call_ids != completed_ids:
        raise RuntimeError(f"EverNook tool call did not complete for {case}/{phase}")
    if returncode or not selected or selected[-1]["type"] != "final" or (
            selected[-1]["reason"] or {}).get("kind") != "completed":
        raise RuntimeError(f"dsh did not complete {case}/{phase} (exit {returncode})")
    final = selected[-1]
    if (not isinstance(final["sessionId"], str) or not final["sessionId"] or not isinstance(final["text"], str)
            or any(row["sessionId"] != final["sessionId"] for row in observed)):
        raise RuntimeError(f"dsh response and observation do not share a session for {case}/{phase}")
    return selected[-1], selected


def run_case(entry, root, setup, recall, env, probe, attempt, log):
    name = probe.name
    env["DSH_HOME"] = str(root / f"{name}-{attempt}")
    env["EVERNOOK_OBSERVER_RECALL"] = "0"
    first, first_events = turn(entry, root, setup, env, SETUP, name, attempt, "setup", log)
    if (any(event["type"] in {"tool_call", "tool_result"} for event in first_events)
            or any(cue in first["text"] for cue in ("展签", "字数", "排序", "评分", "清单"))):
        raise RuntimeError(f"Unexpected setup response for {name}")
    env["EVERNOOK_OBSERVER_RECALL"] = "1"
    final, events = turn(entry, root, recall, env, probe.question, name, attempt, "followup", log, first["sessionId"])
    if final["sessionId"] != first["sessionId"]:
        raise RuntimeError(f"Follow-up did not resume the setup session for {name}")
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

        setup = root / "setup.json"
        recall = root / "recall.json"
        guard = {"id": "trial-guard", "name": guard_path.as_posix()}
        observer = {"id": "profile-observer", "name": OBSERVER.as_posix()}
        setup.write_text(json.dumps([{"insert": [guard, observer]}]), encoding="utf-8")
        recall.write_text(json.dumps([{"insert": [guard, {
            "id": "memory", "name": "@deepseek-ai/dsh-mcp-client",
            "config": {"serverName": "evernook", "transport": "stdio", "command": sys.executable,
                       "failOnStartupError": True,
                       "args": ["-B", "-m", "evernook.cli", "mcp", "--compact", "--port", str(port),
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
        failed = False
        for probe, repeats in plan:
            for attempt in range(1, repeats + 1):
                try:
                    row = {"type": "sample", **run_case(entry, root, setup, recall, env, probe, attempt, log)}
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
