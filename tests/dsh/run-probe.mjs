// A fresh process gives each original dsh probe its own module state, stderr,
// observer settings and hard timeout, including for a synchronous host loop.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

export function runProbe(name, extension, timeout, env = {}, args = []) {
  const script = fileURLToPath(new URL("./probes/" + name + ".mjs", import.meta.url));
  const result = spawnSync(process.execPath, [script, extension.href, ...args], {
    encoding: "utf8",
    env,
    timeout,
    windowsHide: true,
    stdio: ["ignore", "pipe", "pipe"],
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stdout + result.stderr);
  return result.stderr;
}
