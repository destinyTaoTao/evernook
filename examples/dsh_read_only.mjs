// For an isolated, single-turn Q&A profile. Do not install in a general
// profile, or combine with the narrower turn-by-turn trial guard.
export const name = "evernook-read-only";
export const inject = ["tools"];

export function apply(ctx) {
  const permitted = new Set(["recall", "memory_map", "read_topic", "read_fact", "read_items", "entity"]
    .map(tool => "mcp__evernook__" + tool));
  ctx.on("agent/created", ({agent}) => {
    agent.ctx.tools.restrict({allow:[...permitted]});
  });
  ctx.tools.guard(({name}) => permitted.has(name) ? undefined : {
    code:"EVERNOOK_READ_ONLY", reason:"Only EverNook read tools are available in this conversation."
  });
  process.stderr.write("evernook-read-tools-ready\n");
}
