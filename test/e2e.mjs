// End-to-end test: real tmux, real git, real MCP. Claude and Codex are replaced by fake scripts that only
// echo what gets typed into their pane; the agents' "thinking" is played by this test through MCP clients.
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const CLI = path.resolve(here, "../dist/cli.js");
/** Binary under test. Unset: the Node build (dist/cli.js). Set AGENT_BUS_BIN to test another build, e.g. the Rust one. */
const BIN = process.env.AGENT_BUS_BIN ? path.resolve(process.env.AGENT_BUS_BIN) : null;
const CMD = BIN ? [BIN] : [process.execPath, CLI];
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "agent-bus-e2e-"));
const repo = path.join(tmp, "repo");
const bin = path.join(tmp, "bin");
const SESSION = "abtest";
fs.mkdirSync(repo);
fs.mkdirSync(bin);
fs.mkdirSync(path.join(tmp, "tmux"));

const env = {
  ...process.env,
  TMUX_TMPDIR: path.join(tmp, "tmux"), // private tmux server for the test
  AGENT_BUS_CLAUDE_BIN: path.join(bin, "fake-claude"),
  AGENT_BUS_CODEX_BIN: path.join(bin, "fake-codex"),
  AGENT_BUS_ENTER_DELAY_MS: "100",
};
delete env.TMUX;

// A broken build can hang a tool call (e.g. a server stuck in a loop). Fail instead of hanging CI.
const E2E_TIMEOUT_MS = 180_000;
const watchdog = setTimeout(() => {
  console.error(`\n❌ E2E FAILED: no result after ${E2E_TIMEOUT_MS / 1000} s, something hangs`);
  spawnSync("tmux", ["kill-server"], { env });
  fs.rmSync(tmp, { recursive: true, force: true });
  process.exit(1);
}, E2E_TIMEOUT_MS);
const clients = [];

const fake = (name, tag) =>
  fs.writeFileSync(
    path.join(bin, name),
    `#!/usr/bin/env bash\nprintf '%s\\n' "$@" > "$PWD/.${name}-args" 2>/dev/null || true\necho "${tag} started in $PWD"\nwhile IFS= read -r line; do echo "${tag} GOT: $line"; done\n`,
    { mode: 0o755 },
  );
fake("fake-claude", "LEAD");
fake("fake-codex", "CODEX");

const sh = (cmd, args, cwd = repo) => execFileSync(cmd, args, { cwd, env, encoding: "utf8" });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const tmux = (...a) => sh("tmux", a);
const capture = (pane) => tmux("capture-pane", "-p", "-J", "-t", pane, "-S", "-50");
async function waitFor(fn, what, ms = 8000) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) throw new Error(`Timed out waiting for: ${what}`);
    await sleep(150);
  }
}
const busDir = path.join(repo, ".agent-bus");
const cli = (...a) => spawnSync(CMD[0], [...CMD.slice(1), ...a], { cwd: repo, env: { ...env, AGENT_BUS_DIR: busDir }, encoding: "utf8" });

async function client(name) {
  const c = new Client({ name: `test-${name}`, version: "0" });
  clients.push(c);
  await c.connect(
    new StdioClientTransport({ command: CMD[0], args: [...CMD.slice(1), "mcp"], env: { ...env, AGENT_NAME: name, AGENT_BUS_DIR: busDir }, stderr: "inherit" }),
  );
  return c;
}
async function call(c, tool, args = {}) {
  const r = await c.callTool({ name: tool, arguments: args });
  const text = r.content.map((x) => x.text).join("\n");
  if (r.isError) throw new Error(`${tool} failed: ${text}`);
  return text;
}
/** Call a tool that is expected to fail; returns the error text. */
async function callErr(c, tool, args = {}) {
  const r = await c.callTool({ name: tool, arguments: args });
  const text = r.content.map((x) => x.text).join("\n");
  if (!r.isError) throw new Error(`${tool} was expected to fail but returned: ${text}`);
  return text;
}
const step = (s) => console.log(`\n▶ ${s}`);

try {
  // ── Sample repo
  sh("git", ["init", "-q", "-b", "main"]);
  sh("git", ["config", "user.email", "t@t"]);
  sh("git", ["config", "user.name", "tester"]);
  fs.writeFileSync(path.join(repo, "app.js"), "export const add = (a, b) => a + b;\n");
  sh("git", ["add", "."]);
  sh("git", ["commit", "-qm", "init"]);

  step("agent-bus up");
  // Project check run by approve_task: fails while a file named CHECK_FAIL exists in the worktree.
  const CHECK = 'test ! -e CHECK_FAIL || { echo "lint: CHECK_FAIL must not exist"; exit 1; }';
  const upOut = cli("up", "--no-attach", "--session", SESSION, "--max-workers", "2", "--check", CHECK);
  assert.equal(upOut.status, 0, upOut.stderr);
  console.log(upOut.stdout.trim());
  assert.match(fs.readFileSync(path.join(repo, ".git/info/exclude"), "utf8"), /\.agent-bus\//);

  const db = () => JSON.parse(spawnSync("node", ["-e", `
    const D=require(${JSON.stringify(path.resolve(here, "../node_modules/better-sqlite3"))});
    const d=new D(${JSON.stringify(path.join(busDir, "bus.db"))},{readonly:true});
    console.log(JSON.stringify({agents:d.prepare('select * from agents').all(),tasks:d.prepare('select * from tasks').all(),meta:d.prepare('select * from meta').all()}))`], { encoding: "utf8" }).stdout);
  const lead = await waitFor(() => db().agents.find((a) => a.name === "lead" && a.pane_id), "lead registers its pane");
  await waitFor(() => capture(lead.pane_id).includes("LEAD started"), "fake claude starts");
  const leadArgs = fs.readFileSync(path.join(repo, ".fake-claude-args"), "utf8");
  assert.match(leadArgs, /--mcp-config/);
  assert.match(leadArgs, /you are the LEAD agent/);
  assert.match(leadArgs, /--dangerously-skip-permissions/);
  assert.match(leadArgs, /first runs the project check/);
  assert.match(upOut.stdout, /without permission prompts/);
  assert.equal(db().meta.find((m) => m.key === "cli").value, BIN ?? CLI, "meta.cli must point at the binary under test");
  console.log(`  lead pane ${lead.pane_id}, claude got --mcp-config/--settings/--append-system-prompt ✓`);

  const L = await client("lead");
  const tools = (await L.listTools()).tools.map((t) => t.name);
  console.log("  lead tools:", tools.join(", "));
  assert.ok(tools.includes("delegate_task") && !tools.includes("report_done"));

  step("Lead delegates task #1 → worker codex-1 is spawned");
  let out = await call(L, "delegate_task", {
    title: "Add sub",
    brief: "Add a sub(a, b) function to app.js, exported like add. Write a test if you can.",
  });
  console.log(" ", out);
  let w = db().agents.find((a) => a.name === "codex-1");
  assert.ok(w?.pane_id);
  const wt = w.worktree;
  await waitFor(() => capture(w.pane_id).includes("CODEX started"), "fake codex starts");
  const codexArgs = fs.readFileSync(path.join(wt, ".fake-codex-args"), "utf8");
  for (const needle of ["mcp_servers.agent_bus.command=", "AGENT_NAME=\"codex-1\"", "notify=[", "trust_level=\"trusted\"", "default_tools_approval_mode=\"approve\"", "--dangerously-bypass-approvals-and-sandbox", "get_task"]) {
    assert.ok(codexArgs.includes(needle), `codex args are missing ${needle}`);
  }
  // Codex rejects -a together with the bypass flag.
  assert.ok(!codexArgs.split("\n").includes("-a"), "codex args must not combine -a with the bypass flag");
  if (process.env.REAL_CODEX) {
    // Let the real Codex parse the -c overrides that agent-bus generates.
    const lines = codexArgs.trim().split("\n");
    const overrides = lines.flatMap((l, i) => (lines[i - 1] === "-c" ? ["-c", l] : []));
    const r = spawnSync(process.env.REAL_CODEX, ["features", "list", ...overrides], { encoding: "utf8", env });
    assert.equal(r.status, 0, `Real Codex rejected the config: ${r.stderr}`);
    console.log(`  real Codex accepts ${overrides.length / 2} -c overrides ✓`);
  }
  fs.rmSync(path.join(wt, ".fake-codex-args"));
  const layout = tmux("list-panes", "-t", SESSION, "-F", "#{pane_id} #{@agent}");
  console.log("  panes:\n" + layout.trim().replace(/^/gm, "    "));
  assert.match(layout, /codex-1/);

  step("Worker codex-1 gets the task, works, report_done");
  const W = await client("codex-1");
  const wtools = (await W.listTools()).tools.map((t) => t.name);
  assert.ok(wtools.includes("get_task") && !wtools.includes("approve_task"));
  out = await call(W, "get_task");
  assert.match(out, /Add sub/);
  fs.appendFileSync(path.join(wt, "app.js"), "export const sub = (a, b) => a + b; // deliberate bug\n");
  fs.writeFileSync(path.join(wt, "app.test.js"), "// test\n");

  // The lead cancels a wait (Esc). The server must stop, not consume the event that arrives afterwards.
  const ac = new AbortController();
  const cancelledWait = L.callTool({ name: "wait_for_tasks", arguments: { timeout_sec: 60 } }, undefined, { signal: ac.signal }).catch(() => "aborted");
  await sleep(300);
  ac.abort();
  assert.equal(await cancelledWait, "aborted");

  out = await call(W, "report_done", { task_id: 1, summary: "Added sub to app.js, added app.test.js" });
  // The lead is idle → the bus types a notice into the lead's pane
  await waitFor(() => capture(lead.pane_id).includes("LEAD GOT: [agent-bus] codex-1 finished task #1"), "lead is told the task is done");
  console.log("  lead pane got: '[agent-bus] codex-1 finished task #1 ...' ✓");
  await sleep(3000); // longer than one poll: a wait loop still running after the abort would consume task_done now

  step("Lead wait_for_tasks + get_task_diff");
  out = await call(L, "wait_for_tasks", { timeout_sec: 5 });
  assert.match(out, /Task #1 "Add sub" \(codex-1\) is done/, "the cancelled wait must not have consumed the event");
  console.log("  a cancelled wait_for_tasks did not swallow the task_done event ✓");
  out = await call(L, "get_task_diff", { task_id: 1 });
  assert.match(out, /app\.test\.js/);
  assert.match(out, /\+export const sub/);
  assert.match(out, /Comparing: task base/);
  assert.match(out, /Merge check: main has not moved since the task started/);
  // The snapshot uses a temporary index: the worker's own index is untouched (new file still untracked).
  assert.match(sh("git", ["status", "--porcelain"], wt), /^\?\? app\.test\.js$/m);
  console.log("  diff includes app.js + new file app.test.js, worker index untouched ✓");

  step("wait_for_tasks does not report the same done task again (no busy loop)");
  let t0 = Date.now();
  out = await call(L, "wait_for_tasks", { timeout_sec: 5 });
  assert.doesNotMatch(out, /is done and needs review/);
  assert.match(out, /Still waiting for you: #1 \(done\)/);
  assert.ok(Date.now() - t0 < 4000, "nothing is in flight, so it should return at once");
  console.log("  second wait lists #1 as pending review instead of reporting it again ✓");

  step("Codex ends its turn (notify hook) → idle; lead request_changes → notice typed into the worker");
  let h = cli("hook", "codex-notify", "--agent", "codex-1", JSON.stringify({ type: "agent-turn-complete", "last-assistant-message": "Done." }));
  assert.equal(h.status, 0);
  assert.equal(db().agents.find((a) => a.name === "codex-1").status, "idle");
  out = await call(L, "request_changes", { task_id: 1, feedback: "1. sub adds instead of subtracting: change it to a - b." });
  console.log(" ", out);
  await waitFor(() => capture(w.pane_id).includes("CODEX GOT: [agent-bus] review feedback for task #1. Call get_task now."), "worker gets the feedback");
  console.log("  codex-1 pane got: '[agent-bus] review feedback for task #1. Call get_task now.' ✓");

  out = await call(W, "get_task");
  assert.match(out, /Review feedback \(round 1\)/);
  fs.writeFileSync(path.join(wt, "app.js"), "export const add = (a, b) => a + b;\nexport const sub = (a, b) => a - b;\n");
  await call(W, "report_done", { task_id: 1, summary: "Fixed sub to a - b" });

  step("Lead approve_task → commit + merge into main");
  out = await call(L, "wait_for_tasks", { timeout_sec: 5 });
  assert.match(out, /is done/);

  out = await call(L, "get_task_diff", { task_id: 1 });
  assert.match(out, /Comparing: your last review \(round 1\)/);
  assert.match(out, /-export const sub = \(a, b\) => a \+ b/);
  assert.match(out, /\+export const sub = \(a, b\) => a - b/);
  assert.doesNotMatch(out, /app\.test\.js/, "unchanged since the review, so not shown again");
  out = await call(L, "get_task_diff", { task_id: 1, scope: "full", files: ["app.test.js"] });
  assert.match(out, /\+\/\/ test/);
  assert.doesNotMatch(out, /\+export const sub/, "files limits the patch");
  console.log("  round 2 diff shows only the fix; files/scope select the rest ✓");

  sh("git", ["checkout", "-q", "-b", "elsewhere"]);
  out = await callErr(L, "approve_task", { task_id: 1 });
  assert.match(out, /on elsewhere, not main/);
  sh("git", ["checkout", "-q", "main"]);
  console.log("  approve refuses to merge while the main repo is on another branch ✓");
  fs.writeFileSync(path.join(wt, "CHECK_FAIL"), "x\n");
  out = await callErr(L, "approve_task", { task_id: 1 });
  assert.match(out, /Not approved: the check `.+` failed \(exit code 1\)/);
  assert.match(out, /lint: CHECK_FAIL must not exist/);
  assert.equal(db().tasks.find((t) => t.id === 1).status, "done");
  assert.equal(sh("git", ["rev-list", "--count", "main..agent/codex-1"]).trim(), "0", "nothing was committed");
  fs.rmSync(path.join(wt, "CHECK_FAIL"));
  console.log("  approve refused while the project check fails, with the check's output ✓");
  out = await call(L, "approve_task", { task_id: 1 });
  console.log(" ", out);
  assert.match(out, /merged/);
  assert.match(out, /Check `.+` passed/);
  assert.match(fs.readFileSync(path.join(repo, "app.js"), "utf8"), /a - b/);
  assert.ok(fs.existsSync(path.join(repo, "app.test.js")));
  console.log("  " + sh("git", ["log", "--oneline", "-3"]).trim().replace(/\n/g, "\n  "));

  step("Task #2: codex-1 is reused (its worktree moves to the new HEAD)");
  cli("hook", "codex-notify", "--agent", "codex-1", JSON.stringify({ type: "agent-turn-complete", "last-assistant-message": "waiting" }));
  out = await call(L, "delegate_task", { title: "Add mul", brief: "Add a mul(a, b) function to app.js, exported like the others." });
  assert.match(out, /Task #2 assigned to codex-1/);
  await waitFor(() => capture(w.pane_id).includes("new task #2"), "worker gets task #2");
  assert.match(fs.readFileSync(path.join(wt, "app.js"), "utf8"), /a - b/);
  console.log("  codex-1 got task #2 and its worktree has the merged code ✓");

  step("Worker asks the lead (report_blocked) while the lead is busy → Claude's Stop hook blocks and hands it over");
  await call(W, "get_task");
  cli("hook", "claude-busy");
  await call(W, "report_blocked", { task_id: 2, question: "Does mul need BigInt support?" });
  h = cli("hook", "claude-stop");
  const decision = JSON.parse(h.stdout);
  assert.equal(decision.decision, "block");
  assert.match(decision.reason, /codex-1 is blocked on task #2/);
  console.log("  Stop hook →", h.stdout);
  h = cli("hook", "claude-stop");
  assert.equal(h.stdout, "");
  assert.equal(db().agents.find((a) => a.name === "lead").status, "idle");

  step("Lead answers with send_message → task back to in_progress; worker ends its turn without reporting → reminder");
  out = await call(L, "wait_for_tasks", { timeout_sec: 5 });
  assert.match(out, /BigInt/);
  cli("hook", "codex-notify", "--agent", "codex-1", JSON.stringify({ type: "agent-turn-complete", "last-assistant-message": "waiting" }));
  await call(L, "send_message", { to: "codex-1", task_id: 2, text: "No BigInt needed, numbers only." });
  await waitFor(() => capture(w.pane_id).includes("message from lead task #2. Call read_inbox now."), "worker gets the message");
  assert.equal(db().tasks.find((t) => t.id === 2).status, "in_progress");
  assert.match(await call(W, "read_inbox"), /No BigInt needed/);
  cli("hook", "codex-notify", "--agent", "codex-1", JSON.stringify({ type: "agent-turn-complete", "last-assistant-message": "ok" }));
  await waitFor(() => capture(w.pane_id).includes("reminder about task #2. Call get_task now."), "worker is reminded to report");
  console.log("  codex-1 pane got the reminder ✓");

  step("User adds a requirement mid-task → amend_task reaches the busy worker at once; report_done refused until read");
  assert.equal(db().agents.find((a) => a.name === "codex-1").status, "busy", "the worker is mid-turn");
  out = await call(L, "amend_task", { task_id: 2, note: "Also export a default object with all functions." });
  assert.match(out, /Task #2 updated\. codex-1 was told now/);
  // Typed into the running turn (Codex's Enter = steer), not held until the turn ends.
  await waitFor(() => capture(w.pane_id).includes("CODEX GOT: [agent-bus] the lead updated the requirements of task #2. Call get_task now."), "busy worker gets the update mid-turn");
  assert.equal(db().agents.find((a) => a.name === "codex-1").status, "busy");
  out = await callErr(W, "report_done", { task_id: 2, summary: "Added mul to app.js" });
  assert.match(out, /added 1 update\(s\) to task #2/);
  out = await call(W, "get_task");
  assert.match(out, /## Updates from the lead[^\n]*\n1\. Also export a default object/);
  await call(W, "report_done", { task_id: 2, summary: "Added mul and a default export" });
  out = await callErr(L, "amend_task", { task_id: 2, note: "One more thing." });
  assert.match(out, /already done: put the change in request_changes/);
  console.log("  update kept with the task, worker could not report before reading it ✓");

  step("main moves under task #2 → conflict reported before approval; update_base moves the work onto main");
  fs.appendFileSync(path.join(wt, "app.js"), "export const mul = (a, b) => a * b;\n");
  fs.appendFileSync(path.join(repo, "app.js"), "export const mod = (a, b) => a % b;\n");
  sh("git", ["commit", "-qam", "user adds mod"]);
  out = await call(L, "get_task_diff", { task_id: 2 });
  assert.match(out, /Merge check: main moved since the task started and the change would CONFLICT in: app\.js/);
  out = await callErr(L, "approve_task", { task_id: 2 });
  assert.match(out, /Not merged: nothing was committed/);
  out = await call(L, "request_changes", { task_id: 2, feedback: "Keep both mod and mul.", update_base: true });
  assert.match(out, /Moved its changes onto main [0-9a-f]{10}; conflicts to resolve in: app\.js/);
  assert.match(fs.readFileSync(path.join(wt, "app.js"), "utf8"), /<<<<<<< main\nexport const mod[^]*=======\nexport const mul[^]*>>>>>>> your changes/);
  out = await call(W, "get_task");
  assert.match(out, /Resolve the conflict markers \(<<<<<<< ======= >>>>>>>\) in: app\.js/);
  fs.writeFileSync(path.join(wt, "app.js"), "export const add = (a, b) => a + b;\nexport const sub = (a, b) => a - b;\nexport const mod = (a, b) => a % b;\nexport const mul = (a, b) => a * b;\n");
  await call(W, "report_done", { task_id: 2, summary: "Kept mod and mul" });
  out = await call(L, "get_task_diff", { task_id: 2 });
  assert.match(out, /Comparing: task base/, "the old review snapshot was on the old base");
  assert.match(out, /Merge check: main has not moved/);
  assert.match(out, /\+export const mul/);
  assert.doesNotMatch(out, /\+export const mod/, "main's change is part of the new base, not of the task");
  console.log("  conflict found before approval, work moved onto main, worker resolved it ✓");

  step("peek_worker + list_status + CLI status");
  out = await call(L, "peek_worker", { worker: "codex-1", lines: 20 });
  assert.match(out, /CODEX GOT/);
  console.log(cli("status").stdout);

  step("Large diffs come as a file list; patches on request");
  fs.writeFileSync(path.join(wt, "big.txt"), "BIG-MARKER " + "x".repeat(20000) + "\n");
  out = await call(L, "get_task_diff", { task_id: 2 });
  assert.match(out, /big\.txt/);
  assert.match(out, /so it is not shown/);
  assert.doesNotMatch(out, /BIG-MARKER/);
  out = await call(L, "get_task_diff", { task_id: 2, files: ["big.txt"] });
  assert.match(out, /\+BIG-MARKER/);
  console.log("  20 KB patch withheld until asked for by file ✓");

  step("cancel_task discards the worker's changes, frees it and tells it");
  fs.writeFileSync(path.join(wt, "stray.js"), "x\n");
  fs.appendFileSync(path.join(wt, "app.js"), "// work in progress\n");
  out = await call(L, "cancel_task", { task_id: 2, reason: "plan changed" });
  assert.match(out, /Task #2 cancelled/);
  assert.equal(sh("git", ["status", "--porcelain"], wt), "");
  assert.equal(db().tasks.find((t) => t.id === 2).status, "cancelled");
  assert.equal(db().agents.find((a) => a.name === "codex-1").current_task, null);
  cli("hook", "codex-notify", "--agent", "codex-1", JSON.stringify({ type: "agent-turn-complete", "last-assistant-message": "ok" }));
  await waitFor(() => capture(w.pane_id).includes("the lead cancelled task #2. Call read_inbox now."), "worker is told about the cancellation");
  console.log("  worktree clean, task cancelled, codex-1 told ✓");

  step("A worker dies mid-task → wait_for_tasks reports it once; cancel_task cleans up");
  out = await call(L, "delegate_task", { title: "Add div", brief: "Add a div(a, b) function to app.js, exported like the others." });
  assert.match(out, /Task #3 assigned to codex-1/);
  tmux("kill-pane", "-t", w.pane_id);
  out = await call(L, "wait_for_tasks", { timeout_sec: 5 });
  assert.match(out, /codex-1 stopped while task #3/);
  t0 = Date.now();
  out = await call(L, "wait_for_tasks", { timeout_sec: 5 });
  assert.doesNotMatch(out, /stopped while/);
  assert.ok(Date.now() - t0 < 4000, "a dead worker's task is not waited on");
  out = await call(L, "cancel_task", { task_id: 3 });
  assert.match(out, /Task #3 cancelled/);
  console.log("  dead worker reported once, then task #3 cancelled ✓");

  step("agent-bus down --remove-worktrees");
  await L.close();
  await W.close();
  out = cli("down", "--remove-worktrees");
  console.log(out.stdout.trim(), out.stderr.trim());
  assert.equal(spawnSync("tmux", ["has-session", "-t", `=${SESSION}`], { env }).status === 0, false);

  console.log("\n✅ E2E PASSED");
} catch (e) {
  console.error("\n❌ E2E FAILED:", e);
  try {
    for (const line of execFileSync("tmux", ["list-panes", "-s", "-t", SESSION, "-F", "#{pane_id}"], { env, encoding: "utf8" }).trim().split("\n")) {
      console.error(`--- pane ${line} ---\n` + capture(line));
    }
  } catch {}
  process.exitCode = 1;
} finally {
  clearTimeout(watchdog);
  await Promise.all(clients.map((c) => c.close().catch(() => {})));
  spawnSync("tmux", ["kill-server"], { env });
  fs.rmSync(tmp, { recursive: true, force: true });
}
