// Unit tests for pure helpers, run against the compiled build (npm run build first).
import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import Database from "better-sqlite3";
import { openDb } from "../dist/core/db.js";
import { summarize } from "../dist/core/delivery.js";
import { intOpt, opt } from "../dist/commands/args.js";
import { mergePreview, moveChangesOnto, snapshotTree, treeDiff } from "../dist/infra/git.js";
import { runShell, shq, sleep, tomlStr } from "../dist/infra/shell.js";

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

test("summarize: task updates send the worker back to get_task", () => {
  assert.equal(
    summarize([msg("task_amended", { from_agent: "lead" })], false),
    "[agent-bus] the lead updated the requirements of task #7. Call get_task now.",
  );
});

test("sleep returns early when its signal aborts", async () => {
  const ac = new AbortController();
  const t0 = Date.now();
  setTimeout(() => ac.abort(), 50);
  await sleep(10000, ac.signal);
  assert.ok(Date.now() - t0 < 1000);
  await sleep(10000, ac.signal); // already aborted: returns at once
  assert.ok(Date.now() - t0 < 1000);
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

test("openDb adds columns missing from a bus.db created by an older version", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "agent-bus-db-"));
  try {
    const old = new Database(path.join(dir, "bus.db"));
    old.exec(`CREATE TABLE tasks (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, brief TEXT NOT NULL,
      worker TEXT NOT NULL, status TEXT NOT NULL, base_commit TEXT NOT NULL, summary TEXT, feedback TEXT,
      review_round INTEGER NOT NULL DEFAULT 0, stall_nudges INTEGER NOT NULL DEFAULT 0,
      created_at TEXT NOT NULL DEFAULT (datetime('now')), updated_at TEXT NOT NULL DEFAULT (datetime('now')))`);
    old.prepare("INSERT INTO tasks(title, brief, worker, status, base_commit) VALUES('t', 'b', 'codex-1', 'done', 'abc')").run();
    old.close();

    const db = openDb(dir);
    const cols = db.prepare("PRAGMA table_info(tasks)").all().map((c) => c.name);
    assert.ok(cols.includes("review_tree"));
    assert.equal(db.prepare("SELECT review_tree FROM tasks WHERE id = 1").get().review_tree, null, "existing rows are kept");
    db.close();
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("snapshotTree + treeDiff: new files, literal paths, incremental diffs, index untouched", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "agent-bus-unit-"));
  const git = (...a) => execFileSync("git", a, { cwd: dir, encoding: "utf8" });
  try {
    git("init", "-q", "-b", "main");
    git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "init");
    const base = git("rev-parse", "HEAD").trim();
    fs.writeFileSync(path.join(dir, "a.txt"), "one\n");
    fs.writeFileSync(path.join(dir, "*.txt"), "glob-looking name\n");
    fs.writeFileSync(path.join(dir, ".gitignore"), "ignored.log\n");
    fs.writeFileSync(path.join(dir, "ignored.log"), "noise\n");
    const statusBefore = git("status", "--porcelain");

    const t1 = snapshotTree(dir);
    assert.equal(git("status", "--porcelain"), statusBefore, "the worker's index must not change");
    let d = treeDiff(dir, base, t1, 100000);
    assert.deepEqual(d.files.sort(), ["*.txt", ".gitignore", "a.txt"]);
    assert.doesNotMatch(d.diff, /noise/, "ignored files are not part of the snapshot");

    d = treeDiff(dir, base, t1, 100000, ["*.txt"]);
    assert.match(d.diff, /glob-looking name/);
    assert.doesNotMatch(d.diff, /\+one/, "paths are literal, not globs");

    fs.writeFileSync(path.join(dir, "a.txt"), "two\n");
    d = treeDiff(dir, t1, snapshotTree(dir), 100000);
    assert.deepEqual(d.files, ["a.txt"]);
    assert.match(d.diff, /-one\n\+two/);

    d = treeDiff(dir, base, snapshotTree(dir), 10);
    assert.ok(d.truncated && d.diff.length === 10 && d.totalChars > 10);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("mergePreview + moveChangesOnto: conflicts are found before merging, then left as markers", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "agent-bus-merge-"));
  const repo = path.join(dir, "repo");
  const wt = path.join(dir, "wt");
  fs.mkdirSync(repo);
  const git = (cwd, ...a) => execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...a], { cwd, encoding: "utf8" });
  try {
    git(repo, "init", "-q", "-b", "main");
    fs.writeFileSync(path.join(repo, "a.txt"), "one\ntwo\nthree\n");
    git(repo, "add", "-A");
    git(repo, "commit", "-q", "-m", "base");
    const base = git(repo, "rev-parse", "HEAD").trim();
    git(repo, "worktree", "add", "-q", "-b", "agent/w", wt, base);

    // Another task lands on main and changes line 1.
    fs.writeFileSync(path.join(repo, "a.txt"), "ONE (main)\ntwo\nthree\n");
    git(repo, "commit", "-q", "-am", "main moves");
    const main = git(repo, "rev-parse", "HEAD").trim();

    // The worker changes line 3 only: merges cleanly.
    fs.writeFileSync(path.join(wt, "a.txt"), "one\ntwo\nTHREE (worker)\n");
    fs.writeFileSync(path.join(wt, "new.txt"), "new\n");
    let m = mergePreview(wt, base, main, snapshotTree(wt));
    assert.deepEqual([m.clean, m.conflicts], [true, []]);

    // Now it changes line 1 too: conflict, and nothing in the worktree or main moved.
    fs.writeFileSync(path.join(wt, "a.txt"), "one (worker)\ntwo\nTHREE (worker)\n");
    m = mergePreview(wt, base, main, snapshotTree(wt));
    assert.deepEqual([m.clean, m.conflicts], [false, ["a.txt"]]);
    assert.equal(git(wt, "rev-parse", "HEAD").trim(), base);
    assert.equal(git(repo, "rev-parse", "HEAD").trim(), main);

    const conflicts = moveChangesOnto(wt, base, main, "main");
    assert.deepEqual(conflicts, ["a.txt"]);
    assert.equal(git(wt, "rev-parse", "HEAD").trim(), main, "the worktree now sits on main");
    const a = fs.readFileSync(path.join(wt, "a.txt"), "utf8");
    assert.match(a, /^<<<<<<< main\nONE \(main\)\n=======\none \(worker\)\n>>>>>>> your changes\n/);
    assert.match(a, /THREE \(worker\)/, "the non-conflicting part is merged");
    assert.equal(fs.readFileSync(path.join(wt, "new.txt"), "utf8"), "new\n", "new files are kept");
    assert.equal(git(wt, "diff", "--cached", "--name-only"), "", "the work is left uncommitted and unstaged");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("runShell: exit code, output tail, timeout, abort", async () => {
  const cwd = os.tmpdir();
  let r = await runShell("echo hello; echo oops >&2", { cwd, timeoutMs: 5000 });
  assert.equal(r.ok, true);
  assert.match(r.output, /hello/);
  assert.match(r.output, /oops/);

  r = await runShell("seq 1 5000; exit 3", { cwd, timeoutMs: 5000, keepChars: 100 });
  assert.deepEqual([r.ok, r.code], [false, 3]);
  assert.ok(r.output.length <= 100 && r.output.trim().endsWith("5000"), "keeps the end of the output");

  let t0 = Date.now();
  r = await runShell("sleep 30", { cwd, timeoutMs: 200 });
  assert.deepEqual([r.ok, r.timedOut], [false, true]);
  assert.ok(Date.now() - t0 < 5000);

  const ac = new AbortController();
  setTimeout(() => ac.abort(), 100);
  t0 = Date.now();
  r = await runShell("sleep 30", { cwd, timeoutMs: 60000, signal: ac.signal });
  assert.deepEqual([r.ok, r.cancelled], [false, true]);
  assert.ok(Date.now() - t0 < 5000);
});
