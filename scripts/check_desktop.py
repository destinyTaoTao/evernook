"""Smoke-test a bundled core with synthetic data only. Run using the test environment with MCP."""

import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread, Timer
from time import monotonic, sleep
from urllib.parse import urlsplit
from urllib.request import build_opener, ProxyHandler, Request

import anyio
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client


def isolated_env():
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR", "TEMP", "TMP", "HOME", "USERPROFILE",
                                      "APPDATA", "LOCALAPPDATA", "TMPDIR") if k in os.environ}
    env["PATH"] = os.path.join(env["SystemRoot"], "System32") if sys.platform == "win32" else "/usr/bin:/bin"
    if sys.platform == "win32" and shutil.which("python", path=env["PATH"]):
        raise RuntimeError("python_on_test_path")
    return env


def command(core, *args):
    if core.samefile(sys.executable):
        return [core, "-I", "-B", "-m", "evernook.cli", *args]
    return [core, *args]


@contextmanager
def running(core, root, env):
    with subprocess.Popen(command(core, "desktop", root, "--port", "0"), cwd=root.parent, env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
        timer = Timer(90, process.kill)
        timer.start()
        try:
            def request(**data):
                process.stdin.write(json.dumps(data).encode() + b"\n")
                process.stdin.flush()
                answer = json.loads(process.stdout.readline())
                if answer.get("error"):
                    raise RuntimeError(answer["error"])
                return answer

            ready = process.stdout.readline()
            if not ready:
                raise RuntimeError("worker_start_failed", process.stderr.read(128))
            yield json.loads(ready), request
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=12)
            finally:
                timer.cancel()
                if process.poll() is None:
                    process.kill()
        if process.returncode or process.stderr.read():
            raise RuntimeError("unclean_worker_exit")


@contextmanager
def local_model():
    """A deterministic loopback provider. Require a real quote from the paired writer."""
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append((self.path, body))
            sources = json.loads(body["messages"][-1]["content"])["sources"]
            drafts = [
                {"kind": "fact", "slot": "sample", "text": row["text"],
                 "sources": [{"id": row["id"], "quote": row["text"]}]}
                for row in sources if row["role"] == "user" and "VP-993" in row["text"]
            ]
            answer = json.dumps({"choices": [{"message": {"content": json.dumps({"drafts": drafts})}}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(answer)))
            self.end_headers()
            self.wfile.write(answer)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever, args=(.1,), daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1", requests
        finally:
            server.shutdown()
            thread.join()


def consolidate(send):
    assert send(op="model_status")["config"]["mode"] == "off"
    assert not send(op="review", state="pending", search="")["items"]
    with local_model() as (url, requests):
        options = dict(op="configure", at="21:00", key_env="", dream=False)
        send(**options, mode="local", base_url=url, model="synthetic", micro=True, consent=True)
        send(op="organize")
        deadline = monotonic() + 12
        while not (items := send(op="review", state="pending", search="")["items"]):
            if monotonic() >= deadline:
                raise RuntimeError("model_proposal_missing", send(op="model_status")["recent"])
            sleep(.1)
        send(**options, mode="off", base_url="", model="", micro=False, consent=False)
        assert len(requests) == 1 and requests[0][0] == "/v1/chat/completions"
    proposal, = items
    assert proposal["kind"] == "fact" and "VP-993" in proposal["text"]
    source, = send(op="inspect", id=proposal["id"])["sources"]
    assert source["role"] == "user" and "VP-993" in source["text"]
    assert not send(op="review", state="current", search="VP-993")["items"]
    assert send(op="decide", id=proposal["id"], accept=True)["accepted"]
    return proposal["id"], source["id"]


async def verify_revisions(session, send, current, source):
    async def read(op, **params):
        reply = await session.call_tool(op, params)
        assert not reply.is_error
        return reply.content[0].text

    async def fact(expected, previous=False):
        found = await session.call_tool("recall", {"query": "合成样张编号"})
        assert not found.is_error
        key, = found.structured_content["fact_keys"]
        assert key == "fact:" + expected
        return await read("read_fact", slot=key, previous=previous, include_quotes=True)

    assert "VP-993" in await fact(current)
    for action, number in (("correct", "VP-994"), ("change", "VP-995")):
        new = send(op="revise", id=current, action=action, text="合成样张编号 " + number)
        assert new["state"] == "pending"
        assert send(op="inspect", id=new["id"])["target"]["id"] == current
        assert number not in await fact(current)
        current = new["id"]
        assert send(op="decide", id=current, accept=True)["accepted"]
        assert number in await fact(current)
        history = await fact(current, previous=True)
        assert "VP-993" not in history and ("VP-994" in history) == (action == "change")
        for deep in (False, True):
            hits = await read("recall", query="合成样张编号", deep=deep)
            assert number in hits and "VP-993" not in hits
            if action == "change":
                assert "VP-994" not in hits
    partner = send(op="inspect", id=source)["partner"]
    assert partner["role"] == "assistant" and "VP-993" in partner["text"]
    assert send(op="withdraw", id=source, partner=partner["id"])["hidden"] == 2
    assert not send(op="review", state="evidence", search="VP-993")["items"]
    assert "VP-993" not in await read("recall", query="VP-993", deep=True)


def check(core, root):
    env = isolated_env()
    with running(core, root, env) as (info, send):
        public = send(op="note", text="纸样编号 NK-521", id="once", privacy="normal")
        send(op="note", text="私密纸样 NK-521 临时材料", id="secret", privacy="private")
        url = urlsplit(info["viewer"])
        opener = build_opener(ProxyHandler({}))
        for resource in ("/", "/watch.js", "/watch.css", "/explorer.js", "/graph.js", "/snapshot"):
            req = Request(f"http://{url.netloc}{resource}", headers={"Authorization": "Bearer " + url.fragment})
            with opener.open(req, timeout=5) as response:
                body = response.read().decode()
                assert body
                if resource == "/snapshot":
                    assert "NK-521" in body and "临时材料" not in body
        reader = send(op="connect", host="generic", capture="off")
        config = json.loads((Path(reader["profile"]) / "mcp.json").read_bytes())["mcpServers"]["evernook"]
        writer = send(op="connect", host="claude", capture="normal")
        hooks = json.loads((Path(writer["profile"]) / "settings.json").read_bytes())["hooks"]
        for event, details in (("UserPromptSubmit", {"prompt": "合成样张编号 VP-993"}),
                               ("Stop", {"last_assistant_message": "已收到合成样张编号 VP-993"})):
            hook = hooks[event][0]["hooks"][0]
            payload = dict(session_id="local", prompt_id="one", hook_event_name=event, **details)
            assert core.samefile(hook["command"])
            result = subprocess.run([hook["command"], *hook["args"]], cwd=root.parent, env=env,
                                    input=json.dumps(payload).encode(), capture_output=True, timeout=10)
            if result.returncode or json.loads(result.stdout) != {}:
                raise RuntimeError("bundled_hook_failed", result.returncode, result.stderr[:128])
        assert core.samefile(config["command"])
        config["env"] = env
        current, source = consolidate(send)

        async def recall():
            with anyio.fail_after(35):
                async with stdio_client(StdioServerParameters(**config)) as (read, write):
                    async with ClientSession(read, write) as session:
                        await session.initialize()
                        tools = (await session.list_tools()).tools
                        assert {t.name for t in tools} == {"recall", "read_fact", "read_topic", "memory_map"}
                        assert all(t.annotations.read_only_hint for t in tools)
                        for key in ("VP-993", "NK-521"):
                            reply = await session.call_tool("recall", {"query": key})
                            assert not reply.is_error and key in reply.content[0].text
                            assert "临时材料" not in str(reply)
                        subprocess.run(command(core, "hide", root, public["id"]), env=env, cwd=root.parent,
                                       capture_output=True, timeout=10, check=True)
                        hidden = await session.call_tool("recall", {"query": "NK-521"})
                        assert not hidden.is_error and "NK-521" not in str(hidden.content)
                        await verify_revisions(session, send, current, source)

        anyio.run(recall)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("core", type=Path, nargs="?", help="Frozen EverNookCore")
    target.add_argument("--installed", action="store_true", help="Use this interpreter with EverNook installed")
    args = parser.parse_args()
    if not __debug__:
        raise RuntimeError("enable_assertions")
    with TemporaryDirectory(prefix="en-smoke-") as home:
        check(Path(sys.executable) if args.installed else args.core.resolve(strict=True), Path(home) / "临时 账本")
    print("PASS: desktop, viewer, note, hooks, local model, review, MCP, correction, history, privacy, withdrawal")
