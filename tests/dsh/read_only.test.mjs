import {test} from "node:test";
import assert from "node:assert/strict";
import {apply} from "../../examples/dsh_read_only.mjs";

test("single-turn dsh limits both advertised and executable tools for each agent", () => {
  let created, check;
  apply({
    on(event, handler) {
      assert.equal(event, "agent/created");
      created = handler;
    },
    tools:{guard(handler) { check = handler; }}
  });
  const expected = ["entity", "memory_map", "read_fact", "read_items", "read_topic", "recall"]
    .map(name => "mcp__evernook__" + name);
  for (let i = 0; i < 2; ++i) {
    let names;
    created({agent:{ctx:{tools:{restrict({allow}) { names = allow; }}}}});
    assert.deepEqual(names.sort(), expected);
    names.push("shell");
    for (const name of expected) assert.equal(check({name}), undefined);
    for (const name of [
      "shell",
      "mcp__other__recall",
      "mcp__evernook__write",
      "mcp__evernook__remember",
      "mcp__evernook__propose_fact",
      "mcp__evernook__forget",
      "recall",
      "",
    ]) {
      assert.equal(check({name}).code, "EVERNOOK_READ_ONLY");
    }
  }
});
