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
}
