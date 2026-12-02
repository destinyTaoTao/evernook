export const name = "evernook-trial-tools";
export const inject = ["tools"];

const allowed = new Set([
  "mcp__evernook__memory_map",
  "mcp__evernook__read_topic",
  "mcp__evernook__read_fact",
  "mcp__evernook__recall",
]);

export function apply(ctx) {
  ctx.tools.guard(({ name }) => allowed.has(name)
    ? undefined
    : { reason: "This memory trial only enables EverNook read tools.", code: "EVERNOOK_TRIAL_TOOLS" });
  ctx.inject(["systemPrompt"], ({ systemPrompt }) => {
    systemPrompt.section({
      name: "evernook:use-shared-memory",
      order: systemPrompt.getSectionOrder("DEPLOYMENT_PERSONA_SUFFIX"),
      text: "共享记忆读取规则：先在当前会话的用户原话里找到要查的对象或事项。若找不到对象且答案取决于它，" +
        "本轮直接问一个澄清问题，结束回复；先不要调用任何记忆工具，包括 memory_map。不要从库里找可能的对象给用户挑选。" +
        "指代明确后，用用户提过的事项名称调用 recall。一旦有直接回答该问题的证据，立即结束检索。" +
        "写答复前逐条核对：每个地点、计划或提醒都必须服务于用户刚才提到的同一件事。工具结果中的其他事项直接略去。" +
        "用户明确要求浏览或列举时才展示多项。用户本轮明确选择优先；" +
        "记忆中没有的行动、地点细节或线下承诺，不要自行补充。",
    });
  });
}
