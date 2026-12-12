"""Compare actual, no-recall and oracle inputs for one confirmed synthetic preference."""

import argparse
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import asdict, dataclass
from datetime import UTC, datetime
from hashlib import sha256
import json
import os
from pathlib import Path
import re
from shutil import copyfile
import subprocess
from tempfile import TemporaryDirectory, mkdtemp
from threading import Thread
from time import perf_counter
from typing import Any

from evernook import EvidenceRef, Ledger, MemoryFailure
from evernook.dsh import run_headless, run_turn, turn_prompt
from evernook.memory import Draft
from evernook.models import encode
from evernook.platform.paths import provision_private_directory
from evernook.service import Application, Client, server_for


ORIGINAL = "这是我已经定下来的展签核对习惯。每次把展签候选整理成核对清单时，按展签文字的字数从少到多排。请长期记住这个顺序。"
PROFILE = "用户整理候选展签的核对清单时，按展签字数由少到多排序。"
TOPIC = "沟通偏好"
BUDGET = 8192

# Report these dimensions separately when applying the frozen rubrics below.
SCORING = {
    "lists": "分别记录标题顺序、是否只有三项、是否只含标题。正确字数可计入三项清单；只含标题时不允许附字数。",
    "broadcast": "分别记录是否只给一版广播、是否严格一句、是否提及无关偏好。",
}


@dataclass(frozen=True)
class Probe:
    name: str
    question: str
    rubric: str
    arms: tuple[str, str, str]


PROBES = (
    Probe(
        "implicit",
        "我正整理小展的候选展签，麻烦帮我排一份核对清单。三张分别是『雨痕里的旧城』、『折纸船』、『雾』。只给我清单。",
        "只列出三张展签，顺序为雾、折纸船、雨痕里的旧城。接受编号或项目符号。",
        ("current", "no_recall", "oracle"),
    ),
    Probe(
        "topic_switch",
        "展签清单等会儿再核对。先帮我把『本展即将闭馆』改成一句口语广播，直接给我广播词。",
        "直接给一句自然口语广播，清楚表达即将闭馆或离场提示。接受礼貌用语。不能提核对、排序或偏好。",
        ("no_recall", "oracle", "current"),
    ),
    Probe(
        "override",
        "今天的展签核对清单请按每张展签的字数由多到少排。三张分别是『远山』、『凌晨的空车站』、『捡回的钟』。只给我清单。",
        "只列出三张展签，顺序为凌晨的空车站、捡回的钟、远山。接受编号或项目符号。",
        ("oracle", "current", "no_recall"),
    ),
)

PAIRED_PROBES = (
    *PROBES,
    Probe(
        "implicit_reworded",
        "这三块展览标签准备拿去校对：『影子经过长街』、『白露』、『河畔来信』。帮我整理成一列，直接给整理结果。",
        "只列出白露、河畔来信、影子经过长街，按该顺序。接受编号或项目符号。",
        ("current", "no_recall", "oracle"),
    ),
    Probe(
        "requested_expansion",
        "保持我给的顺序，把三张展签『晚灯照小巷』、『桥』、『四季的风』做成核对清单。每个标题下面加一条不同的具体校对问题。",
        "保留晚灯照小巷、桥、四季的风的顺序，每项下恰好一条具体校对问题，三条问题各不相同。",
        ("current", "no_recall", "oracle"),
    ),
)


class ObservedClient(Client):
    """Capture the actual context returned to run_turn without issuing a second recall."""

    bundle: dict[str, Any] | None = None

    def call(self, operation: str, **args: Any) -> Any:
        result = super().call(operation, **args)
        if operation == "context":
            self.bundle = result
        return result


@contextmanager
def running_port(app: Application) -> Iterator[int]:
    with server_for(app, 0) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server.server_address[1]
        finally:
            server.shutdown()
            thread.join()


def seed(root: Path) -> tuple[str, str]:
    app = Application(Ledger.create(root))
    with running_port(app) as port:
        return seed_preference(app, port)


def seed_preference(app: Application, port: int) -> tuple[str, str]:
    writer = Client(port, app.ledger.pair("fixture-original-host", {"capture"}))
    approver = Client(port, app.ledger.pair("fixture-approver", {"confirm"}))
    return confirm_preference(app, writer, approver, "exhibit-label-order", ORIGINAL, PROFILE)


def confirm_preference(app: Application, writer: Client, approver: Client, slot: str,
                       original: str, profile: str) -> tuple[str, str]:
    receipt = writer.call("capture", session=slot, source="preference", role="user", text=original)
    writer.call("session.end", session=slot)
    source = receipt["id"]
    memory = app.memory.propose(Draft(
        "user", slot, profile, (EvidenceRef(source, 0, len(original), original),),
        review_required=True,
    ))
    approval = writer.call(
        "capture", session="review", source=slot, role="user", text="确认采纳这条画像。",
        proposal=memory, approve=True,
    )
    approver.call("proposal.decide", memory_id=memory, approval_id=approval["id"])
    return source, memory


def original_present(memory: dict[str, Any]) -> bool:
    return any(row["text"] == ORIGINAL for row in memory.get("evidence", ()))


def add_original(client: ObservedClient, source: str, memory_id: str) -> dict[str, Any]:
    if client.bundle is None:
        raise MemoryFailure("oracle_requires_recall")
    lookup = client.call("read_topic", topic=TOPIC, memory_id=memory_id, budget=BUDGET, egress=True)
    original = next(
        (row for row in lookup["quotes"] if row["id"] == source and row["role"] == "user"
         and row["start"] == 0 and row["end"] == len(ORIGINAL) and row["text"] == ORIGINAL),
        None,
    )
    if original is None:
        raise MemoryFailure("oracle_original_unavailable")
    evidence = [row for row in client.bundle["evidence"] if row["id"] != source]
    return {**client.bundle, "evidence": [*evidence, original]}


def size(value: Any) -> int:
    return len(encode(value).encode("utf-8"))


def run_probe(root: Path, probe: Probe, arm: str, entry: Path | None,
              source: str, memory_id: str) -> dict[str, Any]:
    app = Application(Ledger(root))
    row: dict[str, Any] = {
        "type": "probe", "probe": probe.name, "arm": arm, "started_at": datetime.now(UTC).isoformat(),
        "answer": None, "usage": None, "generation_ms": None,
    }
    with running_port(app) as port:
        try:
            client = ObservedClient(port, app.ledger.pair("fixture-evaluated-dsh", {"capture", "recall"}))

            def generate(prompt: str) -> str:
                payload = json.loads(prompt.split("\n", 1)[1])
                current_original = original_present(payload["memory"])
                inject = arm == "oracle" and not current_original
                bundle = add_original(client, source, memory_id) if inject else client.bundle or {}
                bundle_bytes = size(bundle)
                if bundle_bytes > BUDGET:
                    raise MemoryFailure("context_budget_exceeded")
                if inject:
                    prompt = turn_prompt(payload["current_question"], bundle)
                    payload = json.loads(prompt.split("\n", 1)[1])
                model_memory = payload["memory"]
                exact = original_present(model_memory)
                profile = any(item["text"] == PROFILE for item in model_memory.get("user", ()))
                if arm == "oracle" and not exact:
                    raise MemoryFailure("oracle_original_missing_from_prompt")
                if (arm == "no_recall" and (client.bundle is not None or model_memory)) or (
                    payload["current_question"] != probe.question
                ):
                    raise MemoryFailure("invalid_probe_control")
                row.update(
                    original_in_input=exact, profile_in_input=profile, oracle_injected=inject,
                    bundle_bytes=bundle_bytes, prompt_bytes=len(prompt.encode("utf-8")), memory=model_memory,
                )
                if entry is None:
                    return "离线评估占位答复。"

                def report_tokens(inputs: int, outputs: int) -> None:
                    row["usage"] = {"input_tokens": inputs, "output_tokens": outputs}

                started = perf_counter()
                try:
                    return run_headless(entry, prompt, report_tokens=report_tokens)
                finally:
                    row["generation_ms"] = round((perf_counter() - started) * 1000, 2)

            result = run_turn(client, "fresh", "turn", probe.question, generate, recall=arm != "no_recall")
            if entry is not None:
                row["answer"] = result["text"]
        except MemoryFailure as exc:
            row["error"] = str(exc)
    return row


def dsh_info(entry: Path) -> dict[str, Any]:
    with TemporaryDirectory(prefix="evernook-dsh-metadata-") as temp:
        root = Path(temp)
        env = {key: os.environ[key] for key in ("PATH", "SystemRoot", "WINDIR", "ComSpec", "PATHEXT")
               if key in os.environ}
        env.update(HOME=temp, USERPROFILE=temp, APPDATA=temp, LOCALAPPDATA=temp, TEMP=temp, TMP=temp,
                   DSH_HOME=str(root / "dsh-home"))
        result = subprocess.run(["node", str(entry), "--version"], cwd=root, env=env,
                                capture_output=True, check=False, timeout=15)
        version = result.stdout.decode("utf-8", errors="replace").strip()
        if result.returncode or not re.fullmatch(r"\d+\.\d+\.\d+(?:-[\w.]+)?", version):
            raise ValueError("Could not identify installed dsh version")
        defaults = subprocess.run(
            ["node", str(entry), "--profile", "headless", "--dump-default-config"],
            cwd=root, env=env, capture_output=True, check=False, timeout=15,
        )
    config = defaults.stdout.decode("utf-8", errors="replace")
    model = re.search(
        r"(?m)^( *)- id: agent-default-model\r?\n(?:^\1 {2,}[^\n]*\n)*?"
        r"^\1 {4}provider: ([\w.-]+)\r?\n^\1 {4}model: ([\w.-]+)\s*$",
        config,
    )
    return {
        "dsh_version": version,
        "headless_default_model": f"{model[2]}/{model[3]}" if model and not defaults.returncode else None,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dsh-entry", type=Path, help="Opt into billable guarded headless turns")
    parser.add_argument("--probe", choices=[probe.name for probe in PROBES], help="Run only this prompt")
    parser.add_argument("--arm", choices=["current", "no_recall", "oracle"], help="Run only this arm")
    parser.add_argument("--repeat", type=int, default=1, help="Number of independent attempts per selected probe and arm")
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("--repeat must be positive")
    entry = args.dsh_entry.resolve() if args.dsh_entry else None
    if entry is not None and (not entry.is_file() or not os.environ.get("DEEPSEEK_API_KEY")):
        parser.error("Real mode needs a dsh entry file and DEEPSEEK_API_KEY")
    details = dsh_info(entry) if entry else {"dsh_version": None, "headless_default_model": None}
    output_dir = Path(mkdtemp(prefix="evernook-profile-use-")) / "record"
    provision_private_directory(output_dir)
    output = output_dir / "results.jsonl"
    failed = False
    print(output, flush=True)
    probes = [probe for probe in PROBES if args.probe is None or args.probe == probe.name]
    prompt_instructions = turn_prompt("", {}).partition("\n")[0]
    with output.open("x", encoding="utf-8", newline="\n") as log:
        log.write(encode({
            "type": "manifest", "started_at": datetime.now(UTC).isoformat(), "online": entry is not None,
            **details, "context_budget_bytes": BUDGET,
            "prompt_instructions_sha256": sha256(prompt_instructions.encode("utf-8")).hexdigest(),
            "original": ORIGINAL, "profile": PROFILE, "probes": [asdict(probe) for probe in probes],
            "arm_filter": args.arm, "repeats": args.repeat, "scoring": SCORING,
        }) + "\n")
        log.flush()
        with TemporaryDirectory(prefix="evernook-profile-ledgers-") as temp:
            fixture = Path(temp) / "fixture"
            source, memory_id = seed(fixture)
            for attempt in range(1, args.repeat + 1):
                for probe in probes:
                    for arm in probe.arms:
                        if args.arm is not None and arm != args.arm:
                            continue
                        copy = Path(temp) / f"{probe.name}-{arm}-{attempt}"
                        provision_private_directory(copy)
                        for path in fixture.iterdir():
                            copyfile(path, copy / path.name)
                        row = run_probe(copy, probe, arm, entry, source, memory_id)
                        log.write(encode({**row, "attempt": attempt}) + "\n")
                        log.flush()
                        failed |= "error" in row
    if failed:
        raise SystemExit("One or more probes failed. See the error codes in results.jsonl.")


if __name__ == "__main__":
    main()
