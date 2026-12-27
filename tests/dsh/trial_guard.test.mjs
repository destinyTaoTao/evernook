// Migrated from tests/test_trial_launcher.py, class TrialLauncherTests.
import test from "node:test";
import { runProbe } from "./run-probe.mjs";

const guard = new URL("../../examples/dsh_trial_guard.mjs", import.meta.url);

test("test_guard_limits_tools_and_repairs_only_an_exhausted_current_turn", () => {
  runProbe("guard-access", guard, 10_000);
});

test("test_host_reads_one_authorized_version_before_the_next_model_step", () => {
  runProbe("guard-history", guard, 10_000);
});
