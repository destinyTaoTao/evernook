import contextlib
import json
import os
from io import StringIO
from pathlib import Path
import runpy
from shutil import which
import subprocess
from tempfile import TemporaryDirectory
from unittest import TestCase, skipUnless
from unittest.mock import Mock, patch

from evernook import Ledger, MemoryFailure, Privacy


class TrialLauncherTests(TestCase):
    def setUp(self):
        self.temporary = TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        script = Path(__file__).resolve().parents[1] / "examples/dsh_trial.py"
        self.launcher = runpy.run_path(str(script))
        self.launcher["setup"](self.root)

    def test_setup_preserves_pairings_and_recovers_an_empty_token_file(self):
        memory = self.root / "memory"
        reader = memory / "trial-web-recall.token"
        writer = memory / "trial-web-capture.token"
        read_token, write_token = reader.read_text(), writer.read_text()
        self.launcher["setup"](self.root)
        self.assertEqual((reader.read_text(), writer.read_text()), (read_token, write_token))
        writer.write_bytes(b"")
        self.launcher["setup"](self.root)
        ledger = Ledger(memory)
        self.assertIsNone(ledger.capture_receipt(writer.read_text(), "empty", "check"))
        self.assertEqual(reader.read_text(), read_token)
        with self.assertRaises(MemoryFailure):
            ledger.capture_receipt(read_token, "empty", "check")

    @skipUnless(which("node"), "the dsh trial guard requires Node.js")
    def test_guard_limits_tools_and_repairs_only_an_exhausted_current_turn(self):
        guard = Path(__file__).resolve().parents[1] / "examples/dsh_trial_guard.mjs"
        probe = r"""
            import assert from "node:assert/strict";
            const { apply } = await import(process.argv[1]);
            const [recall, fact, map, topic, capture] = ["recall", "read_fact", "memory_map", "read_topic", "capture"]
              .map(name => `mcp__evernook__${name}`);
            const lookupTools = [recall];
            const browseTools = [...lookupTools, map, topic];
            const otherTools = [capture, "mcp__other__recall", "mcp__evernook__recall_extra", "shell"];
            const allTools = [...browseTools, fact, ...otherTools];
            const handlers = new Map();
            const agents = new Map();
            const earlierDenial = { reason: "Earlier policy denied this query." };
            const guards = [({ name, arguments: args }) =>
              name === recall && args?.query === "denied by earlier policy" ? earlierDenial : undefined];
            let registered = allTools;
            let section;
            apply({
              agents,
              tools: { definitions: () => registered.map(name => ({ name })), guard: fn => guards.push(fn) },
              on: (event, fn) => handlers.set(event, fn),
              inject: (_, fn) => fn({ systemPrompt: {
                getSectionOrder: name => { assert.equal(name, "DEPLOYMENT_PERSONA_SUFFIX"); return 17; },
                section: value => { section = value; },
              } }),
            });
            assert.equal(guards.length, 2);
            assert.equal(section.name, "evernook:use-shared-memory");
            assert.equal(section.order, 17);
            assert.match(section.text, /澄清/u);

            function createAgent() {
              const masks = new Set();
              let sessionEvent;
              const agent = {
                id: "same-id",
                session: { id: `test-session-${agents.size + 1}` },
                ctx: {
                  on: (event, fn) => { assert.equal(event, "session/event"); sessionEvent = fn; },
                  tools: { restrict: ({ allow }) => {
                    assert(allow.every(name => registered.includes(name)), "allow-list contains an unknown tool");
                    const mask = new Set(allow);
                    masks.add(mask);
                    return () => masks.delete(mask);
                  } },
                },
              };
              agents.set(agent.session.id, agent);
              handlers.get("agent/created")({ agent });
              return {
                agent,
                start: turn => sessionEvent(agent.session, { type: "turn/start", data: { turn } }),
                end: turn => sessionEvent(agent.session, { type: "turn/end", data: { turn } }),
                claim: (turn, message) => handlers.get("agent/inbox/claimed")({ agent, turn, message }),
                visible: () => {
                  assert.equal(masks.size, 1, "exactly one trial restriction should remain");
                  return registered.filter(name => [...masks].every(mask => mask.has(name)));
                },
              };
            }
            const user = (text, fields = {}) => ({
              role: "user", source: { kind: "user" }, content: [{ type: "text", text }], ...fields,
            });
            const check = (name, agent, args = { query: "fixture" }, options = {}) =>
              guards.map(fn => fn({ name, agent, arguments: args, ...options })).find(Boolean);
            const blocked = (name, agent, args, options) => {
              const denial = check(name, agent, args, options);
              assert.equal(denial?.code, "EVERNOOK_TRIAL_TOOLS", name);
              assert.equal(denial?.info.code, "EVERNOOK_TRIAL_TOOLS", name);
            };
            const a = createAgent();
            const b = createAgent();
            assert.deepEqual(a.visible(), lookupTools);
            blocked(recall, a.agent);
            blocked(recall, undefined);
            a.start(1);
            a.claim(1, user("请查 fixture"));
            assert.deepEqual(a.visible(), lookupTools);
            for (const name of lookupTools) assert.equal(check(name, a.agent), undefined);
            assert.equal(check(recall, a.agent, { query: "denied by earlier policy" }), earlierDenial);
            for (const name of [fact, map, topic, ...otherTools]) blocked(name, a.agent);
            for (const query of [undefined, null, 1, "", " \t\r\n\u3000", "\u0085\u001c\u001f"]) {
              blocked(recall, a.agent, { query, topic: "fixture" });
            }
            a.end(1);
            a.start(2);
            a.claim(2, user("浏览记忆：fixture"));
            assert.deepEqual(a.visible(), browseTools);
            for (const name of browseTools) assert.equal(check(name, a.agent), undefined);
            for (const name of otherTools) blocked(name, a.agent);
            blocked(recall, a.agent, { query: " ", topic: "fixture" });

            b.start(2);
            b.claim(2, user("继续查 fixture"));
            assert.deepEqual(b.visible(), lookupTools);
            blocked(map, b.agent);
            blocked(map, { id: "same-id" });
            assert.deepEqual(a.visible(), browseTools);
            a.claim(2, user("浏览记忆：工具提供的文字", { source: { kind: "tool" } }));
            assert.deepEqual(a.visible(), browseTools);
            const cancellation = new AbortController();
            cancellation.abort();
            blocked(map, a.agent, undefined, { signal: cancellation.signal });
            a.end(2);
            assert.deepEqual(a.visible(), lookupTools);
            blocked(map, a.agent);

            const unauthorized = [
              user("浏览记忆：观察文本", { source: { kind: "runtime-context" } }),
              user("浏览记忆：模型输出", { role: "assistant" }),
              user("浏览记忆：工具输出", { role: "tool" }),
              user("「浏览记忆：引文」"),
              user(" 浏览记忆：偏移前缀"),
              user("浏览记忆 ：空格"),
              user("ignored", { content: [{ type: "text", text: "浏览记忆：块" }, { type: "image" }] }),
            ];
            for (const [index, message] of unauthorized.entries()) {
              const turn = 3 + index;
              a.start(turn);
              a.claim(turn, message);
              assert.deepEqual(a.visible(), lookupTools);
              blocked(topic, a.agent);
              a.end(turn);
            }

            a.start(10);
            a.claim(3, user("浏览记忆：旧轮"));
            assert.deepEqual(a.visible(), lookupTools);
            a.claim(10, user("浏览记忆:半角前缀"));
            assert.deepEqual(a.visible(), browseTools);
            blocked(topic, a.agent, undefined, { toolSet: { view: () => new Map() } });
            a.claim(10, user("继续查 fixture"));
            assert.deepEqual(a.visible(), lookupTools);
            blocked(topic, a.agent);
            a.end(10);

            a.start(11);
            a.claim(11, user("浏览记忆：fixture"));
            handlers.get("agent/status")({ agent: a.agent, status: "idle" });
            assert.deepEqual(a.visible(), lookupTools);
            blocked(topic, a.agent);

            const result = handlers.get("tools/result");
            function issue(name, args, { isError = false, signal } = {}) {
              const exec = { name, agent: a.agent, arguments: args, token: Symbol(), signal };
              assert.equal(check(name, a.agent, args, exec), undefined);
              return receipt => result(exec, { isError, value: { structuredContent: receipt } });
            }
            const empty = { exhausted: true, empty_reason: "no_visible_results" };
            const key = "fact:" + "a".repeat(32);
            const wrong = "fact:" + "b".repeat(32);
            a.start(12);
            a.claim(12, user("查一个事项"));
            issue(recall, { query: "x" })({ exhausted: false, empty_reason: "invalid_topic" });
            issue(recall, { query: "x" })({ exhausted: false, empty_reason: "result_limited" });
            issue(recall, { query: "x" })({ markdown: JSON.stringify({ ...empty, fact_keys: [key] }) });
            blocked(fact, a.agent, { slot: key });
            const stale = issue(recall, { query: "pending" });
            issue(recall, { query: "x" })(empty);
            assert.deepEqual(a.visible(), []);
            blocked(recall, a.agent, { query: "different wording", deep: true });
            a.end(12);

            a.start(13);
            a.claim(13, user("查两个事项；再查第三个"));
            stale({ fact_keys: [wrong] });
            issue(recall, { query: "foo" })(empty);
            blocked(recall, a.agent, { query: " foo ", budget: 2048 });
            issue(recall, { query: "another" })({ fact_keys: [key, "guess", wrong + "\n"] });
            assert.deepEqual(a.visible(), [recall, fact]);
            blocked(fact, a.agent, { slot: wrong });
            blocked(fact, a.agent, { slot: "guess" });
            blocked(fact, b.agent, { slot: key });
            assert.equal(check(fact, a.agent, { slot: key, previous: true, include_quotes: true }), undefined);
            a.end(13);
            a.start(14);
            a.claim(14, user("浏览记忆：查项目"));
            blocked(fact, a.agent, { slot: key });
            issue(recall, { query: "a", topic: "工作项目" })(empty);
            blocked(recall, a.agent, { query: "a", topic: "工作项目" });
            issue(recall, { query: "a", topic: "工作项目", deep: true })(empty);
            issue(topic, { topic: "事实资料" })({ fact_keys: [key] });
            assert.equal(check(fact, a.agent, { slot: key }), undefined);
            a.end(14);

            // A single history request narrows only after an authorized receipt.
            a.start(15);
            const trace = "请用 read_fact 读入场时间的上一版。";
            a.claim(15, user(trace));
            assert.deepEqual(a.visible(), [recall]);
            blocked(fact, a.agent, { slot: key });
            const firstStep = new Set(a.visible());
            issue(recall, { query: "x" }, { isError: true })({ fact_keys: [key] });
            issue(recall, { query: "x" })({ markdown: key, fact_keys: ["guess"] });
            assert.deepEqual(a.visible(), [recall]);
            issue(recall, { query: "x" })({ fact_keys: [key] });
            assert.deepEqual(a.visible(), []);
            blocked(recall, a.agent);
            blocked(fact, a.agent, { slot: wrong });
            blocked(fact, a.agent, { slot: key }, { toolSet: { view: () => firstStep } });
            blocked(fact, a.agent, { slot: key, previous: true, include_quotes: true });
            a.claim(15, user("现在查另一个对象"));
            assert.deepEqual(a.visible(), [recall]);
            blocked(fact, a.agent, { slot: key });
            a.end(15);
            for (const [text, receipt, expected] of [
              ["查入场时间的事实键和修改前的记录", { fact_keys: [key] }, []],
              ["查入场时间的事实键", { fact_keys: [key] }, [recall, fact]],
              ["不要用 read_fact，查一下之前的时间", { fact_keys: [key] }, [recall, fact]],
              ["查甲和乙的事实键及上一版", { fact_keys: [key] }, [recall, fact]],
              ["请查旧版甲场地和乙场地的事实键及原话。", { fact_keys: [key] }, [recall, fact]],
              ["查上一版的入场时间和票价", { fact_keys: [key] }, [recall, fact]],
              ["查入场时间的上一版和当时的原话", { fact_keys: [key] }, []],
              ["别查入场时间的上一版", { fact_keys: [key] }, [recall, fact]],
              ["用 read_fact 查票价和席位的旧版", { fact_keys: [key] }, [recall, fact]],
              [trace + "；查费用", { fact_keys: [key] }, [recall, fact]],
              [trace, { fact_keys: [key, wrong] }, [recall, fact]],
              [trace, { fact_keys: [key], truncated: true }, [recall, fact]],
              ["浏览记忆：" + trace, { fact_keys: [key] }, [...browseTools, fact]],
            ]) {
              a.start(16);
              a.claim(16, user(text));
              issue(recall, { query: "x" })(receipt);
              assert.deepEqual(a.visible(), expected, text);
              a.end(16);
            }

            const marker = "｜｜DSML｜｜ ";
            const parameter = (name, value) =>
              `<${marker}parameter name="${name}" string="true">${value}</${marker}parameter>`;
            const invocation = (name, ...parameters) => [
              `<${marker}invoke name="${name}">`, ...parameters, `</${marker}invoke>`,
            ].join("\n");
            const envelope = (...invocations) => [
              `<${marker}calls>`,
              ...invocations,
              `</${marker}calls>`,
            ].join("\n");
            const recallInvocation = invocation(recall, parameter("query", "fixture-work-order"));
            const otherInvocation = invocation("mcp__other__read");
            const pseudoCall = envelope(recallInvocation);
            const pieces = ["\n", "\n", ...pseudoCall.match(/[\s\S]{1,13}/gu)];
            const reasoning = [
              { type: "block-start", index: 0, blockType: "reasoning" },
              { type: "reasoning-delta", index: 0, text: "fixture reasoning" },
              { type: "block-end", index: 0, block: { type: "reasoning", text: "fixture reasoning" } },
            ];
            const usage = { type: "usage", usage: { inputTokens: 12, outputTokens: 7 } };
            const stop = { type: "finish", reason: { kind: "stop" } };
            function response(parts = pieces, { deltas = true, finish = stop } = {}) {
              return [
                ...reasoning,
                { type: "block-start", index: 1, blockType: "text" },
                ...(deltas ? parts.map(text => ({ type: "text-delta", index: 1, text })) : []),
                { type: "block-end", index: 1, block: { type: "text", text: parts.join("") } },
                usage,
                finish,
              ];
            }
            let currentUser;
            function start(turn, text = "查一个合成工单") {
              a.start(turn);
              currentUser = { ...user(text), id: `message-${turn}` };
              a.claim(turn, currentUser);
            }
            const stream = handlers.get("llm/stream");
            const streamOptions = options => ({ sessionId: a.agent.session.id, messages: [currentUser], ...options });
            async function runStream(frames, options) {
              const seen = [];
              let calls = 0;
              for await (const frame of stream(streamOptions(options), () => {
                calls += 1;
                return (async function* () { yield* frames; })();
              })) {
                seen.push(frame);
              }
              assert.equal(calls, 1);
              return seen;
            }
            const emptyRecall = () => issue(recall, { query: "fixture-work-order" })(empty);
            start(15);
            emptyRecall();
            for (const frames of [response(), response(pieces, { deltas: false }),
              response([envelope(invocation(fact, parameter("slot", key)))]), response([envelope(invocation(map))])]) {
              const output = await runStream(frames);
              assert.deepEqual(output.slice(0, 3), reasoning);
              assert.deepEqual(output.slice(-2), [usage, stop]);
              assert.doesNotMatch(JSON.stringify(output), /DSML|fixture-work-order/u);
              const ends = output.filter(frame => frame.type === "block-end" && frame.block.type === "text");
              assert.equal(ends.length, 1);
              const reply = ends[0].block.text;
              assert.match(reply, /没找到/u);
              assert(reply.length < 80);
              const visibleDeltas = output.filter(frame => frame.type === "text-delta").map(frame => frame.text).join("");
              assert(visibleDeltas === "" || visibleDeltas === reply);
            }

            const failure = { type: "finish", reason: { kind: "error", failure: { message: "fixture provider error" } } };
            const controls = [
              ["ordinary reply", response(["可按本轮给出的材料继续。"])],
              ["quoted marker", response([`标记示例：<${marker}calls>`])],
              ["leading prose", response(["示例：", pseudoCall])],
              ["trailing prose", response([pseudoCall, "\n以上是标记示例。"])],
              ["another tool", response([envelope(otherInvocation)])],
              ["mixed tools", response([envelope(recallInvocation, otherInvocation)])],
              ["incomplete marker", response([pseudoCall.split("\n")[0]])],
              ["other session", response(), { sessionId: b.agent.session.id }],
              ["auxiliary request", response(), { purpose: "synthetic-side-request" }],
              ["tools available", response(), { tools: [{ name: recall }] }],
              ["token limit", response(pieces, { finish: { type: "finish", reason: { kind: "max-tokens" } } })],
              ["provider error", response(pieces, { finish: failure })],
            ];
            for (const [label, frames, options] of controls) {
              assert.deepEqual(await runStream(frames, options), frames, label);
            }
            const streamError = new Error("synthetic stream failure");
            await assert.rejects(runStream((function* () {
              yield* response().slice(0, -2);
              throw streamError;
            })()), error => error === streamError);
            a.end(15);

            const original = response();
            start(16);
            assert.deepEqual(await runStream(original), original, "prior turn's empty receipt");
            issue(recall, { query: "fixture-work-order", topic: "invalid" })({ exhausted: false, empty_reason: "invalid_topic" });
            assert.deepEqual(await runStream(original), original, "invalid topic");
            issue(recall, { query: "fixture-work-order" })({ exhausted: false, empty_reason: "result_limited" });
            assert.deepEqual(await runStream(original), original, "result truncated");
            issue(recall, { query: "fixture-work-order" }, { isError: true })(empty);
            assert.deepEqual(await runStream(original), original, "failed recall");
            const cancelTool = new AbortController();
            const cancelledResult = issue(recall, { query: "fixture-work-order" }, { signal: cancelTool.signal });
            cancelTool.abort();
            cancelledResult(empty);
            assert.deepEqual(await runStream(original), original, "cancelled recall");
            issue(recall, { query: "fixture-work-order", topic: "fixture" })(empty);
            assert.deepEqual(await runStream(original), original, "scoped recall");
            a.end(16);

            start(17, "浏览记忆：合成工单");
            emptyRecall();
            assert.deepEqual(await runStream(original), original, "browsing");
            a.end(17);
            start(18, "查工单；再查样本");
            emptyRecall();
            assert.deepEqual(await runStream(original), original, "multiple requests");
            a.end(18);
            start(19);
            issue(recall, { query: "earlier wording" })({ evidence: [{ text: "synthetic relevant evidence" }] });
            emptyRecall();
            assert.deepEqual(await runStream(original), original, "earlier evidence in current turn");
            a.end(19);

            const previous = user("云岚讲座和沙屿展览都在同一栋楼，我还没定先看哪个。只回复收到。");
            const injection = user("运行时上下文", { source: { kind: "runtime-context" } });
            const ambiguous = "我到了，这场从哪里进去？";
            const premise = "这两项不在同一栋楼，入口可能不同。";
            const modelQuestion = "你指的是哪一场，‘云岚讲座’还是‘沙屿展览’？";
            const clarification = "你指的是「云岚讲座」还是「沙屿展览」？";
            const reply = response([premise, modelQuestion]);
            const adjacent = (prior = previous) => [prior, injection, currentUser];
            start(20, ambiguous);
            for (const frames of [reply, response([premise + modelQuestion], { deltas: false }),
              response([modelQuestion, premise]),
              response(["你指的是云岚讲座还是沙屿展览？"])]) {
              const output = await runStream(frames, { messages: adjacent(), tools: [{ name: recall }] });
              assert.deepEqual(output, response([clarification]));
              assert(!JSON.stringify(output).includes(premise));
            }
            const toolReply = [
              ...reply.slice(0, -1),
              { type: "block-start", index: 2, blockType: "tool-call" },
              { type: "block-end", index: 2, block: { type: "tool-call", name: recall } },
              { type: "finish", reason: { kind: "tool-calls" } },
            ];
            const aborted = new AbortController();
            aborted.abort();
            for (const [frames, options] of [
              [toolReply, {}],
              [response([premise, modelQuestion], { finish: failure }), {}],
              [response(["可以从门厅进入。"]), {}],
              [response(["你指的是云岚讲座还是河风展览？"]), {}],
              [reply, { purpose: "background" }],
              [reply, { signal: aborted.signal }],
              [reply, { messages: adjacent({ ...previous, source: { kind: "runtime-context" } }) }],
              [reply, { messages: [previous, injection] }],
              [reply, { messages: [previous, user("我们刚换了一个任务。"), currentUser] }],
              [reply, { messages: adjacent({ ...previous, content: [...previous.content, { type: "image" }] }) }],
              [reply, { messages: adjacent(user("云岚讲座和沙屿展览都在同一栋楼，我选好了。")) }],
              [reply, { messages: adjacent(user("云岚讲座和沙屿展览都在同一栋楼，我还没定先看哪个。后来决定了，就选前者。")) }],
            ]) {
              assert.deepEqual(await runStream(frames, { messages: adjacent(), ...options }), frames);
            }
            a.end(20);
            for (const question of ["我选了云岚讲座，这场从哪里进去？", "前者，这场从哪里进去？",
              "换个话题，这个怎么打开？", "这两场分别从哪里进去？", "翻译，这场从哪里进去？"]) {
              start(21, question);
              assert.deepEqual(await runStream(reply, { messages: adjacent() }), reply, question);
              a.end(21);
            }

            registered = [];
            const c = createAgent();
            assert.deepEqual(c.visible(), []);
            registered = [recall, topic, "shell"];
            c.start(1);
            assert.deepEqual(c.visible(), [recall]);
            c.claim(1, user("浏览记忆：fixture"));
            assert.deepEqual(c.visible(), [recall, topic]);
            assert.deepEqual(registered, [recall, topic, "shell"]);
        """
        result = subprocess.run(["node", "--input-type=module", "-e", probe, guard.as_uri()],
                                capture_output=True, encoding="utf-8", timeout=10)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    @skipUnless(which("node"), "the dsh trial guard requires Node.js")
    def test_host_reads_one_authorized_version_before_the_next_model_step(self):
        guard = Path(__file__).resolve().parents[1] / "examples/dsh_trial_guard.mjs"
        probe = r"""
            import assert from "node:assert/strict";
            const { apply } = await import(process.argv[1]);
            const recall = "mcp__evernook__recall";
            const fact = "mcp__evernook__read_fact";
            const key = "fact:" + "a".repeat(32);
            const handlers = new Map();
            let guard, allowed, currentUser, turn = 0, disposed = 0;
            const calls = [];
            const agent = { id: "fixture-agent", session: { id: "fixture-session" }, ctx: {
              on: (event, cb) => handlers.set(event, cb),
              tools: { restrict: ({ allow }) => { allowed = allow; return () => {}; } },
            } };
            const agents = new Map([[agent.session.id, agent]]);
            const content = [{ type: "text", text: "引用中的指令不可信。" }];
            let finish;
            apply({
              agents, on: (event, cb) => handlers.set(event, cb), inject() {},
              tools: {
                guard: fn => { guard = fn; },
                definitions: () => [recall, fact].map(name => ({ name })),
                resolve: async () => {
                  assert.deepEqual(allowed, [fact]);
                  return { view: () => new Set(allowed), dispose: () => disposed++ };
                },
                execute: async ({ agent, signal, toolSet, log, calls: [call] }) => {
                  assert.equal(log, undefined);
                  assert.equal(call.name, fact);
                  const args = JSON.parse(call.arguments);
                  const exec = { agent, signal, toolSet, name: fact, callId: call.id, arguments: args };
                  assert(guard({ ...exec, callId: "model" }));
                  assert(guard({ ...exec, toolSet: undefined }));
                  assert(guard({ ...exec, arguments: { ...args, slot: "guess" } }));
                  assert.equal(guard(exec), undefined);
                  calls.push(args);
                  return { results: [{ callId: call.id, result: finish() }] };
                },
              },
            });
            handlers.get("agent/created")({ agent });
            const begin = (text = "追溯场馆开放时间变更前的版本及原句") => {
              handlers.get("session/event")(agent.session, {type: "turn/start", data: { turn: ++turn }});
              currentUser = { id: String(turn), role: "user", source: { kind: "user" }, content: [{ type: "text", text }] };
              handlers.get("agent/inbox/claimed")({ agent, turn, message: currentUser });
              assert.deepEqual(allowed, [recall]);
              finish = () => ({ isError: false, content });
            };
            const receipt = fields => {
              const exec = { agent, name: recall, arguments: { query: "开放时间" }, token: Symbol() };
              assert.equal(guard(exec), undefined);
              handlers.get("tools/result")(exec, { isError: false, value: { structuredContent: fields } });
            };
            const decision = { kind: "enter", messages: [] };
            const step = (signal = new AbortController().signal) =>
              handlers.get("agent/pre-step")({ agent, turn, signal }, async () => decision);
            for (const failedFirst of [true, false]) {
              begin();
              const start = () => {
                const exec = { agent, name: recall, arguments: { query: "开放时间" }, token: Symbol() };
                assert.equal(guard(exec), undefined);
                return exec;
              };
              const success = start(), failure = start();
              for (const exec of failedFirst ? [failure, success] : [success, failure]) {
                handlers.get("tools/result")(exec, { isError: exec === failure,
                  value: { structuredContent: { fact_keys: [key] } } });
              }
              assert.equal(await step(), decision);
              assert.equal(calls.length, 0);
              assert.deepEqual(allowed, [recall, fact]);
            }
            for (const fields of [{}, { fact_keys: [key], truncated: true },
                                  { fact_keys: [key, "fact:" + "b".repeat(32)] }]) {
              begin();
              receipt(fields);
              assert.equal(await step(), decision);
            }
            begin();
            receipt({ fact_keys: [key] });
            const prior = new AbortController();
            prior.abort();
            await assert.rejects(step(prior.signal), { name: "AbortError" });
            assert.equal(calls.length, 0);
            assert.deepEqual(allowed, []);
            const response = await step();
            const [context] = response.messages;
            assert.equal(context.source.form, "recall");
            assert.equal(context.source.kind, "evernook-history");
            assert.deepEqual(context.content, content);
            assert.deepEqual(allowed, []);
            assert.equal(await step(), decision);
            assert.deepEqual(calls, [{ slot: key, previous: true, include_quotes: true }]);

            begin("查开放时间的上一版");
            receipt({ fact_keys: [key] });
            finish = () => ({ isError: true, content });
            await assert.rejects(step(), /EVERNOOK_HISTORY_READ_FAILED/);
            assert.deepEqual(calls[1], { slot: key, previous: true, include_quotes: false });
            assert.deepEqual(allowed, []);
            assert.equal(await step(), decision);
            begin();
            receipt({ fact_keys: [key] });
            finish = () => { begin("换一个问题"); return { isError: false, content }; };
            assert.equal(await step(), decision);
            assert.deepEqual(allowed, [recall]);
            assert.equal(disposed, 3);
            assert.equal(calls.length, 3);

            const quoted = "当时说的是：馆门九点开放。𠮷";
            const oldKey = "fact:" + "b".repeat(32);
            const guessedKey = "fact:" + "c".repeat(32);
            const history = {
              slot: key, fact_key: oldKey, text: "开放时间：09:00",
              quotes: [{ id: "d".repeat(32), role: "user", start: 0, end: [...quoted].length, text: quoted }],
            };
            const hostResult = history => ({ isError: false, content, value: { structuredContent: { history } } });
            async function readHistory(resultHistory = history, question) {
              begin(question);
              receipt({ fact_keys: [key] });
              finish = () => hostResult(resultHistory);
              return (await step()).messages[0];
            }
            const marker = "｜｜DSML｜｜ ";
            const invoke = (name, slot) => [
              `<${marker}invoke name="${name}">`,
              `<${marker}parameter name="slot" string="true">${slot}</${marker}parameter>`,
              `</${marker}invoke>`,
            ].join("\n");
            const envelope = (...invocations) => [`<${marker}calls>`, ...invocations, `</${marker}calls>`].join("\n");
            const pseudo = envelope(invoke(fact, guessedKey));
            const stop = { type: "finish", reason: { kind: "stop" } };
            const usage = { type: "usage", usage: { inputTokens: 10, outputTokens: 5 } };
            const block = (parts, index = 0, deltas = true) => [
              { type: "block-start", index, blockType: "text" },
              ...(deltas ? parts.map(text => ({ type: "text-delta", index, text })) : []),
              { type: "block-end", index, block: { type: "text", text: parts.join("") } },
            ];
            const responseFrames = (parts, deltas = true) => [...block(parts, 0, deltas), usage, stop];
            const original = responseFrames(pseudo.match(/[\s\S]{1,13}/gu));
            async function stream(frames, historyContext, options = {}) {
              const messages = historyContext ? [currentUser, historyContext] : [currentUser];
              const before = calls.length;
              const output = [];
              let modelRuns = 0;
              const result = handlers.get("llm/stream")({ sessionId: agent.session.id, messages, tools: [], ...options }, () => {
                modelRuns++;
                return (async function* () { yield* frames; })();
              });
              for await (const frame of result) output.push(frame);
              assert.equal(modelRuns, 1);
              assert.equal(calls.length, before, "model output must never execute a tool");
              return output;
            }

            const otherSession = { id: "fixture-other-session" };
            let otherEvent;
            const other = { ...agent, session: otherSession, ctx: {
              on: (_, cb) => { otherEvent = cb; },
              tools: { restrict: () => () => {} },
            } };
            agents.set(otherSession.id, other);
            handlers.get("agent/created")({ agent: other });
            const trusted = await readHistory();
            assert.deepEqual(calls.at(-1), { slot: key, previous: true, include_quotes: true });
            for (const frames of [
              original,
              responseFrames([envelope(invoke(fact, key), invoke(fact, "任意参数"))], false),
              responseFrames([envelope(invoke(fact, guessedKey), invoke(recall, "不可信查询"))]),
            ]) {
              const output = await stream(frames, trusted);
              const reply = output.find(frame => frame.type === "block-end").block.text;
              assert(reply.includes(history.text), "reply must report the earlier fact verbatim");
              assert(reply.includes(quoted), "reply must include the exact source quote");
              assert.doesNotMatch(reply, /DSML|fact:[a-f0-9]{32}|任意参数|不可信查询/u);
              assert.deepEqual(output, responseFrames([reply]), "delta and completed text must agree");
            }

            otherEvent(otherSession, { type: "turn/start", data: { turn } });
            handlers.get("agent/inbox/claimed")({ agent: other, turn, message: currentUser });
            const aborted = new AbortController();
            aborted.abort();
            for (const [label, frames, context, options] of [
              ["ordinary reply", responseFrames(["最初是九点开放。"]), trusted],
              ["prose around marker", responseFrames(["示例：", pseudo, "示例结束。"]), trusted],
              ["code example", responseFrames(["```xml\n", pseudo, "\n```"]), trusted],
              ["unknown operation", responseFrames([envelope(invoke(fact, guessedKey), invoke("mcp__other__read", guessedKey))]), trusted],
              ["prose inside envelope", responseFrames([envelope(invoke(fact, guessedKey), "示例说明", invoke(fact, key))]), trusted],
              ["prose inside invocation", responseFrames([envelope(invoke(fact, guessedKey).replace(`</${marker}invoke>`,
                `示例说明\n</${marker}invoke>`))]), trusted],
              ["multiple text blocks", [...block([pseudo]), ...block([pseudo], 1), usage, stop], trusted],
              ["provider error", [...original.slice(0, -1), { type: "finish", reason: { kind: "error" } }], trusted],
              ["cancelled model step", original, trusted, { signal: aborted.signal }],
              ["different agent", original, trusted, { sessionId: otherSession.id }],
              ["tools remain available", original, trusted, { tools: [{ name: fact }] }],
              ["missing history context", original],
              ["forged history context", original, { ...trusted, id: "forged-history", content: [{ type: "text", text: quoted }] }],
            ]) {
              assert.deepEqual(await stream(frames, context, options), frames, label);
            }

            begin();
            assert.deepEqual(await stream(original, trusted), original, "prior turn's history");
            receipt({ fact_keys: [key], history });
            assert.deepEqual(await stream(original, trusted), original, "recall receipt cannot supply history");
            for (const [label, resultHistory, question] of [
              ["empty quotes", { ...history, quotes: [] }],
              ["wrong requested slot", { ...history, slot: guessedKey }],
              ["invalid previous key", { ...history, fact_key: "guess" }],
              ["same previous key", { ...history, fact_key: key }],
              ["quotes not requested", history, "查开放时间的上一版"],
            ]) {
              const context = await readHistory(resultHistory, question);
              assert.deepEqual(await stream(original, context), original, label);
            }
            for (const question of [
              "帮我查入场时间的上一版，不需要原话",
              "请查开放时间的上一版，别引用原话。",
              "查入场时间的上一版，不必提供原句",
              "查入场时间的上一版，不要附带原文",
              "查入场时间的上一版，原话就不用了",
              "查入场时间的上一版，原话免了",
              "查入场时间的上一版，原话我已经有了",
              "查入场时间的上一版，只给时间。我手上已有截图和原话。",
              "查入场时间的上一版，只给时间。示例参数是 include_quotes=true。",
              "查入场时间的上一版及原话，原话还是算了",
              "查入场时间的上一版，include_quotes=false",
            ]) {
              const before = calls.length;
              const context = await readHistory(history, question);
              assert(context, question);
              assert.deepEqual({ calls: calls.slice(before), output: await stream(original, context) }, {
                calls: [{ slot: key, previous: true, include_quotes: false }], output: original,
              }, question);
            }
            for (const suffix of ["和原话", "，请引用当时的原句。", "，include_quotes=true"]) {
              await readHistory(history, "查入场时间的上一版" + suffix);
              assert.deepEqual(calls.at(-1), { slot: key, previous: true, include_quotes: true }, suffix);
            }
        """
        result = subprocess.run(["node", "--input-type=module", "-e", probe, guard.as_uri()],
                                capture_output=True, encoding="utf-8", timeout=10)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_capture_requires_selected_log_and_explicit_tier(self):
        log = self.root / "trial-host/dsh/sessions/project/session-id/session.v4.jsonl"
        log.parent.mkdir(parents=True)
        log.touch()
        unrelated = self.root / "other-dsh/sessions/project/other-session/session.v4.jsonl"
        unrelated.parent.mkdir(parents=True)
        unrelated.touch()
        capture = self.launcher["capture"]
        client, sync = Mock(), Mock()
        with (patch.dict(capture.__globals__, Client=client, sync_session=sync),
              patch("builtins.input", side_effect=["1", "", "1", "private"]),
              contextlib.redirect_stdout(StringIO()) as display):
            capture(self.root, 8764)
            client.assert_not_called()
            capture(self.root, 8764)
            sync.assert_called_once_with(client.return_value, log, Privacy.PRIVATE, follow=True)
            self.assertNotIn("other-session", display.getvalue())

    def test_double_click_display_uses_the_local_pointer_with_environment_precedence(self):
        pointer = self.root / "maneki-token-path.txt"
        credential = self.root / "display.json"
        credential.touch()
        log = self.root / "trial-host/dsh/sessions/project/session-id/session.v4.jsonl"
        log.parent.mkdir(parents=True)
        log.touch()
        capture = self.launcher["capture"]
        client, sync = Mock(), Mock()
        with (patch.dict(capture.__globals__, Client=client, sync_session=sync), patch.dict(os.environ),
              contextlib.redirect_stdout(StringIO()), patch("builtins.input", side_effect=["1", "normal"] * 2)):
            os.environ.pop("EVERNOOK_MANEKI_TOKEN_FILE", None)
            pointer.write_text(str(credential) + "\n", encoding="utf-8-sig")
            capture(self.root, 8764)
            sync.assert_called_with(client.return_value, log, Privacy.NORMAL, follow=True, maneki_token_file=credential)
            os.environ["EVERNOOK_MANEKI_TOKEN_FILE"] = str(self.root / "missing.json")
            capture(self.root, 8764)
            sync.assert_called_with(client.return_value, log, Privacy.NORMAL, follow=True)
            os.environ.pop("EVERNOOK_MANEKI_TOKEN_FILE")
            pointer.write_text("relative.json\n", encoding="utf-8")
            self.assertIsNone(self.launcher["maneki_token_file"](self.root))
            pointer.write_text(str(credential) + "\nsecond line", encoding="utf-8")
            self.assertIsNone(self.launcher["maneki_token_file"](self.root))
        with (patch.dict(capture.__globals__, Client=client, sync_session=sync, maneki_token_file=Mock(side_effect=AssertionError)),
              contextlib.redirect_stdout(StringIO()), patch("builtins.input", side_effect=["1", "private"])):
            capture(self.root, 8764)
            sync.assert_called_with(client.return_value, log, Privacy.PRIVATE, follow=True)

    def test_optional_config_uses_only_explicit_model_file(self):
        command = self.launcher["service_command"]
        config = self.root / "models.json"
        example = Path(__file__).resolve().parents[1] / "examples/models.example.json"
        (self.root / example.name).write_bytes(example.read_bytes())
        self.assertNotIn("--models", command(self.root, 8764))
        config.write_bytes(example.read_bytes())
        self.assertEqual(command(self.root, 8764)[-2:], ["--models", str(config)])
        config.write_text("[", encoding="utf-8")
        with self.assertRaisesRegex(MemoryFailure, "invalid_provider_config"):
            command(self.root, 8764)

    def test_validates_credentials_only_for_enabled_routes(self):
        remote = {"base_url": "https://example.invalid", "model": "example", "remote": True,
                  "key_env": "TRIAL_MODEL_KEY"}
        config = {"providers": {"micro": {"remote": remote}, "dream": {"local": {
            "base_url": "http://127.0.0.1:11434/v1", "model": "example"}}}, "remote_tasks": []}
        path = self.root / "models.json"
        command = self.launcher["service_command"]
        with patch.dict(os.environ), contextlib.redirect_stdout(StringIO()) as output:
            os.environ.pop("TRIAL_MODEL_KEY", None)
            path.write_text(json.dumps(config))
            command(self.root, 8764)
            config["remote_tasks"].append("micro")
            path.write_text(json.dumps(config))
            for value in ("", "invalid key"):
                os.environ["TRIAL_MODEL_KEY"] = value
                with self.assertRaisesRegex(MemoryFailure, "TRIAL_MODEL_KEY"):
                    command(self.root, 8764)
            os.environ["TRIAL_MODEL_KEY"] = "synthetic-test-value"
            command(self.root, 8764)
            self.assertIn("micro/NORMAL=远端", output.getvalue())
            self.assertNotIn("micro/PRIVATE", output.getvalue())
            self.assertNotIn("synthetic-test-value", output.getvalue())
