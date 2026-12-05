"""Billable native dsh profile-recall check with isolated, synthetic two-turn sessions."""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import perf_counter

from evernook import Ledger
from evernook.service import Application, Client

from eval_profile_use import ORIGINAL, PROFILE, PROBES, SCORING, dsh_info, running_port, seed_preference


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


def manifest(entry, *, preflight_only, cases):
    return {
        "type": "manifest",
        **dsh_info(entry),
        "guard_sha256": sha256(GUARD.read_bytes()).hexdigest(),
        "observer_sha256": sha256(OBSERVER.read_bytes()).hexdigest(),
        "preflight_only": preflight_only,
        "setup": SETUP,
        "profile": PROFILE,
        "original": ORIGINAL,
        "scoring": SCORING,
        "probes": [{"name": probe.name, "question": probe.question, "rubric": probe.rubric}
                   for probe in PROBES if not cases or probe.name in cases],
    }


def turn(entry, root, patch, env, prompt, case, phase, log, session=None):
    command = ["node", str(entry), "--profile", "headless", "--patch", str(patch),
               "--permission-mode", "read-only", "--approval-policy", "never", "--json"]
    if session:
        command.extend(["--session-id", session])
    start = perf_counter()
    try:
        run = subprocess.run([*command, "-"], cwd=root, env=env, input=prompt.encode("utf-8"),
                             capture_output=True, timeout=120)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise RuntimeError(f"dsh invocation failed for {case}/{phase}") from exc
    elapsed = round(perf_counter() - start, 2)
    selected = []
    allowed_call_ids = set()
    for line in run.stdout.splitlines():
        if not line.startswith(b"{"):
            continue
        event = json.loads(line)
        kind = event.get("type")
        if kind == "final":
            selected.append({"type": kind, "sessionId": event.get("sessionId"),
                             "reason": {"kind": (event.get("reason") or {}).get("kind")},
                             "text": event.get("text")})
        elif kind == "tool_call":
            if event.get("tool") in TOOLS:
                allowed_call_ids.add(event["callId"])
                selected.append({"type": kind, **{key: event[key] for key in EVENT_FIELDS[kind]}})
            else:
                selected.append({"type": "unexpected_tool"})
        elif kind == "tool_result" and event.get("callId") in allowed_call_ids:
            if event.get("status") == "completed":
                selected.append({"type": kind, **{key: event[key] for key in EVENT_FIELDS[kind]}})
            else:
                selected.append({"type": kind, "callId": event["callId"], "status": "error"})
        elif kind == "status" and event.get("phase") == "step_end":
            usage = event.get("usage", {})
            selected.append({"type": "step_end", "usage": {
                key: usage[key] for key in ("inputTokens", "outputTokens") if key in usage}})
    observed = []
    for line in run.stderr.splitlines():
        if line.startswith(OBSERVATION):
            data = json.loads(line[len(OBSERVATION):])
            observed.append({"type": "tools_observed", **{key: data[key] for key in (
                "sessionId", "guard", "guard_prompt", "registered", "declared", "ready")}})
    for event in [*observed, *selected]:
        log.write(json.dumps({"case": case, "phase": phase, **event}, ensure_ascii=False) + "\n")
    log.write(json.dumps({"case": case, "phase": phase, "type": "process", "seconds": elapsed,
                          "exit_code": run.returncode}, ensure_ascii=False) + "\n")
    log.flush()
    if not observed or not all(row["ready"] for row in observed):
        raise RuntimeError(f"Guard and tool availability were not confirmed for {case}/{phase}")
    if any(row["type"] == "unexpected_tool" for row in selected):
        raise RuntimeError(f"Tool outside the allowlist attempted for {case}/{phase}")
    if allowed_call_ids != {row["callId"] for row in selected if row["type"] == "tool_result"
                            and row["status"] == "completed"}:
        raise RuntimeError(f"EverNook tool call did not complete for {case}/{phase}")
    if run.returncode or not selected or selected[-1]["type"] != "final" or (
            selected[-1]["reason"] or {}).get("kind") != "completed":
        raise RuntimeError(f"dsh did not complete {case}/{phase} (exit {run.returncode})")
    final = selected[-1]
    if (not isinstance(final["sessionId"], str) or not final["sessionId"] or not isinstance(final["text"], str)
            or any(row["sessionId"] != final["sessionId"] for row in observed)):
        raise RuntimeError(f"dsh response and observation do not share a session for {case}/{phase}")
    return selected[-1], selected


def run(entry, root, log, *, preflight_only, cases):
    ledger = Ledger.create(root / "memory")
    app = Application(ledger)
    token = ledger.pair("fixture-dsh-recall", {"recall"})
    token_file = ledger.root / "read.token"
    token_file.write_text(token, encoding="ascii")
    with running_port(app) as port:
        source, profile = seed_preference(app, port)
        client = Client(port, token)
        bundle = client.call("context", query="展签核对清单", egress=True)
        if not any(item["id"] == profile and item["text"] == PROFILE and
                   any(ref["id"] == source for ref in item["sources"]) for item in bundle["user"]):
            raise RuntimeError("Fixture recall did not return the confirmed profile with its source")
        if not any(item["id"] == source and item["text"] == ORIGINAL for item in bundle["evidence"]):
            raise RuntimeError("Fixture recall did not return the full original evidence")

        setup = root / "setup.json"
        recall = root / "recall.json"
        guard = {"id": "trial-guard", "name": GUARD.as_posix()}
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
        if preflight_only:
            env.update(EVERNOOK_OBSERVER_OFFLINE="1", DEEPSEEK_API_KEY="offline-fixture",
                       DEEPSEEK_BASE_URL="http://127.0.0.1:1")
        else:
            env["DEEPSEEK_API_KEY"] = os.environ["DEEPSEEK_API_KEY"]
        for probe in PROBES:
            name = probe.name
            if cases and name not in cases:
                continue
            env["DSH_HOME"] = str(root / name)
            env["EVERNOOK_OBSERVER_RECALL"] = "0"
            first, first_events = turn(entry, root, setup, env, SETUP, name, "setup", log)
            if (any(event["type"] in {"tool_call", "tool_result"} for event in first_events)
                    or any(cue in first["text"] for cue in ("展签", "字数", "排序", "评分", "清单"))):
                raise RuntimeError(f"Unexpected setup response for {name}")
            env["EVERNOOK_OBSERVER_RECALL"] = "1"
            final, events = turn(entry, root, recall, env, probe.question, name, "followup", log, first["sessionId"])
            if final["sessionId"] != first["sessionId"]:
                raise RuntimeError(f"Follow-up did not resume the setup session for {name}")
            calls = {event["callId"]: event["tool"] for event in events if event["type"] == "tool_call"}
            results = [event.get("result", "") for event in events if event["type"] == "tool_result"
                       and event.get("status") == "completed"
                       and calls.get(event["callId"], "").startswith("mcp__evernook__")]
            print(json.dumps({"case": name, "tools": list(calls.values()),
                              "profile_in_tool_result": any(PROFILE in str(result) for result in results),
                              "original_in_tool_result": any(ORIGINAL in str(result) for result in results),
                              "answer": final["text"]}), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("entry", type=Path, help="Installed dsh lib/bin.js")
    parser.add_argument("output", type=Path, help="New local JSONL file for the selected dsh events")
    parser.add_argument("--preflight-only", action="store_true", help="Check fixture and dsh tools against an offline stream")
    parser.add_argument("--case", choices=[probe.name for probe in PROBES], action="append",
                        help="Run only the selected case. May be repeated.")
    args = parser.parse_args()
    entry = args.entry.resolve()
    output = args.output.resolve()
    if output.is_relative_to(REPO):
        parser.error("Output must be outside the repository")
    if not entry.is_file() or not args.preflight_only and not os.environ.get("DEEPSEEK_API_KEY"):
        parser.error("Real mode needs the installed dsh entry and DEEPSEEK_API_KEY")
    with TemporaryDirectory(prefix="evernook-native-profile-") as temporary:
        with output.open("x", encoding="utf-8") as log:
            log.write(json.dumps(manifest(entry, preflight_only=args.preflight_only, cases=args.case),
                                 ensure_ascii=False) + "\n")
            log.flush()
            run(entry, Path(temporary), log, preflight_only=args.preflight_only, cases=args.case)
    if args.preflight_only:
        print("Offline fixture verified. Guard and tool declarations observed in both phases.")
    else:
        print("Provider calls completed. Assess each answer against its rubric in the JSONL.")


if __name__ == "__main__":
    try:
        main()
    except RuntimeError as exc:
        raise SystemExit(str(exc)) from None
