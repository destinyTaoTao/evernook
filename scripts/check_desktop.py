"""Smoke-test a bundled core with synthetic data only. Run using the test environment with MCP."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Timer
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


@contextmanager
def running(core, root, env):
    with subprocess.Popen([core, "desktop", root, "--port", "0"], cwd=root.parent, env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
        timer = Timer(90, process.kill)
        timer.start()
        try:
            def request(**data):
                process.stdin.write(json.dumps(data).encode() + b"\n")
                process.stdin.flush()
                answer = json.loads(process.stdout.readline())
                if "error" in answer:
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
                               ("Stop", {"last_assistant_message": "样张收到"})):
            hook = hooks[event][0]["hooks"][0]
            payload = dict(session_id="local", prompt_id="one", hook_event_name=event, **details)
            assert core.samefile(hook["command"])
            result = subprocess.run([hook["command"], *hook["args"]], cwd=root.parent, env=env,
                                    input=json.dumps(payload).encode(), capture_output=True, timeout=10)
            if result.returncode or json.loads(result.stdout) != {}:
                raise RuntimeError("bundled_hook_failed", result.returncode, result.stderr[:128])
        assert core.samefile(config["command"])
        config["env"] = env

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
                        subprocess.run([core, "hide", root, public["id"]], env=env, cwd=root.parent,
                                       capture_output=True, timeout=10, check=True)
                        hidden = await session.call_tool("recall", {"query": "NK-521"})
                        assert not hidden.is_error and "NK-521" not in str(hidden.content)

        anyio.run(recall)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("core", type=Path)
    args = parser.parse_args()
    if not __debug__:
        raise RuntimeError("enable_assertions")
    with TemporaryDirectory(prefix="en-smoke-") as home:
        check(args.core.resolve(strict=True), Path(home) / "临时 账本")
    print("PASS: desktop, viewer assets, note, hooks, MCP, privacy and withdrawal")
