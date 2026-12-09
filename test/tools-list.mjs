#!/usr/bin/env node
// Usage: node test/tools-list.mjs [binary]   (no binary: dist/cli.js under Node)
// Prints {lead: [...], worker: [...]} with name, description and inputSchema of every tool, sorted.
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import Database from "better-sqlite3";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const bin = process.argv[2] ? path.resolve(process.argv[2]) : null;
const cmd = bin ? [bin] : [process.execPath, path.resolve(here, "../dist/cli.js")];

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "ab-tools-"));
const db = new Database(path.join(dir, "bus.db"));
db.exec(`CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE agents (name TEXT PRIMARY KEY, role TEXT NOT NULL, pane_id TEXT, worktree TEXT, branch TEXT,
  status TEXT NOT NULL DEFAULT 'busy', current_task INTEGER, last_output TEXT,
  created_at TEXT NOT NULL DEFAULT (datetime('now')), updated_at TEXT NOT NULL DEFAULT (datetime('now')));`);
for (const [k, v] of [["root", dir], ["main_branch", "main"]]) db.prepare("INSERT INTO meta VALUES (?, ?)").run(k, v);
db.prepare("INSERT INTO agents(name, role, status) VALUES ('codex-1', 'worker', 'idle')").run();
db.close();

const sortKeys = (v) =>
  Array.isArray(v) ? v.map(sortKeys) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, sortKeys(v[k])])) : v;

async function list(name) {
  const c = new Client({ name: "tools-list", version: "0" });
  await c.connect(new StdioClientTransport({ command: cmd[0], args: [...cmd.slice(1), "mcp"], env: { ...process.env, AGENT_NAME: name, AGENT_BUS_DIR: dir } }));
  const { tools } = await c.listTools();
  await c.close();
  return tools.map((t) => sortKeys({ name: t.name, description: t.description, inputSchema: t.inputSchema })).sort((a, b) => a.name.localeCompare(b.name));
}

try {
  console.log(JSON.stringify({ lead: await list("lead"), worker: await list("codex-1") }, null, 2));
} finally {
  fs.rmSync(dir, { recursive: true, force: true });
}
