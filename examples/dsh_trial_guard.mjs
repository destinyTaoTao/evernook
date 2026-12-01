export const name = "evernook-trial-tools";
export const inject = ["tools"];

export function apply(ctx) {
  ctx.tools.guard(({ name }) => name === "mcp__evernook__recall"
    ? undefined
    : { reason: "This memory trial only enables EverNook recall.", code: "EVERNOOK_TRIAL_TOOLS" });
}
