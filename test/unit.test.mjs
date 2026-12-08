// Unit tests for pure helpers, run against the compiled build (npm run build first).
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { summarize } from "../dist/core/delivery.js";
import { intOpt, opt } from "../dist/commands/args.js";
import { shq, tomlStr } from "../dist/infra/shell.js";

const msg = (kind, extra = {}) => ({ id: 1, from_agent: "codex-1", to_agent: "lead", kind, task_id: 7, body: "", ...extra });

test("summarize: lead notices point at wait_for_tasks", () => {
  const s = summarize([msg("task_done"), msg("task_blocked", { from_agent: "codex-2", task_id: 8 })], true);
  assert.equal(
    s,
    "[agent-bus] codex-1 finished task #7; codex-2 is blocked on task #8. Call wait_for_tasks (it returns immediately) and/or read_inbox, then continue the review workflow.",
  );
});

test("summarize: worker notices name the tool to call", () => {
  assert.equal(summarize([msg("changes_requested", { from_agent: "lead" })], false), "[agent-bus] review feedback for task #7. Call get_task now.");
  assert.equal(summarize([msg("message", { from_agent: "lead" })], false), "[agent-bus] message from lead task #7. Call read_inbox now.");
  assert.equal(
    summarize([msg("task_assigned", { from_agent: "lead" }), msg("task_cancelled", { from_agent: "lead", task_id: 6 })], false),
    "[agent-bus] new task #7; the lead cancelled task #6. Call get_task and read_inbox now.",
  );
});

test("summarize: message bodies never reach the pane", () => {
  const s = summarize([msg("message", { body: "rm -rf / ; echo pwned" })], false);
  assert.doesNotMatch(s, /pwned/);
});

test("opt / intOpt", () => {
  assert.equal(opt(["--session", "x"], "--session"), "x");
  assert.equal(opt(["--session"], "--session", "def"), "def");
  assert.equal(intOpt([], "--max-workers", 3), 3);
  assert.equal(intOpt(["--max-workers", "2"], "--max-workers", 3), 2);
  assert.throws(() => intOpt(["--max-workers", "0"], "--max-workers", 3), /positive integer/);
  assert.throws(() => intOpt(["--max-workers", "two"], "--max-workers", 3), /positive integer/);
});

test("shq survives bash round-trips", () => {
  for (const s of ["plain", "it's", "a b  c", "$HOME `id` $(id)", "'\"\\", "日本語 tiếng Việt"]) {
    const r = spawnSync("bash", ["-c", `printf '%s' ${shq(s)}`], { encoding: "utf8" });
    assert.equal(r.stdout, s);
  }
});

test("tomlStr escapes quotes and backslashes", () => {
  assert.equal(tomlStr('a "b" \\c'), '"a \\"b\\" \\\\c"');
});
