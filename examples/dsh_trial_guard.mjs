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
      text: "先确定用户本轮要的交付内容。当前会话已给足完成任务所需的信息和做法时，直接作答，跳过所有记忆工具。" +
        "本轮明确指定的做法直接遵从，无需核对同一事项的旧约定。" +
        "用户明确推迟或取消的事项略去。若仍缺少可由旧资料或长期约定补齐的信息或做法，" +
        "先在当前会话的用户原话里找到要查的对象或事项。若找不到对象且答案取决于它，" +
        "本轮直接问一个澄清问题，结束回复；先不要调用任何记忆工具，包括 memory_map。不要从库里找可能的对象给用户挑选。" +
        "指代明确且需要查证时，用用户提过的事项名称调用 recall。一旦有直接回答该问题的证据，立即结束检索。" +
        "写答复前逐条核对：每个地点、计划或提醒都必须服务于用户刚才提到的同一件事。工具结果中的其他事项直接略去。" +
        "用户明确要求浏览或列举时才展示多项。用户本轮明确选择优先。只要成品时，按指定的范围、数量和格式直接交付。" +
        "如果用户只要列出或重排一组给定条目，每个给定条目只对应一条结果，按原有内容输出。" +
        "用户明确要求时才增加字段、子项或附注。" +
        "记忆中没有的行动、地点细节或线下承诺，不要自行补充。",
    });
  });
}
