import Database from "better-sqlite3";
import fs from "node:fs";
import path from "node:path";

export type AgentStatus = "busy" | "idle" | "stopped";
export type TaskStatus =
  | "assigned"
  | "in_progress"
  | "done"
  | "blocked"
  | "changes_requested"
  | "approved"
  | "merged"
  | "cancelled";

export interface Agent {
  name: string;
  role: "lead" | "worker";
  pane_id: string | null;
  worktree: string | null;
  branch: string | null;
  status: AgentStatus;
  current_task: number | null;
  last_output: string | null;
  created_at: string;
  updated_at: string;
}

export interface Task {
  id: number;
  title: string;
  brief: string;
  worker: string;
  status: TaskStatus;
  base_commit: string;
  summary: string | null;
  feedback: string | null;
  review_round: number;
  stall_nudges: number;
  /** Snapshot tree of the worktree when the lead last requested changes (see snapshotTree). */
  review_tree: string | null;
  created_at: string;
  updated_at: string;
}

export interface Message {
  id: number;
  from_agent: string;
  to_agent: string;
  kind: string;
  task_id: number | null;
  body: string;
  created_at: string;
  delivered_at: string | null;
  read_at: string | null;
}

/** Tasks that are not finished yet (still need a worker or the lead). */
export const OPEN_TASK_STATUSES: TaskStatus[] = ["assigned", "in_progress", "done", "blocked", "changes_requested"];
/** Tasks a worker is expected to be working on right now. */
export const WORKING_TASK_STATUSES: TaskStatus[] = ["assigned", "in_progress", "changes_requested"];

/** State directory: <repo>/.agent-bus */
export function busDir(): string {
  const dir = process.env.AGENT_BUS_DIR;
  if (!dir) throw new Error("AGENT_BUS_DIR is not set. Start agents through `agent-bus up`.");
  return dir;
}

// CREATE IF NOT EXISTS only covers new databases: columns added later go in COLUMNS_ADDED below too.
const SCHEMA = `
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS agents (
  name TEXT PRIMARY KEY,
  role TEXT NOT NULL,
  pane_id TEXT,
  worktree TEXT,
  branch TEXT,
  status TEXT NOT NULL DEFAULT 'busy',
  current_task INTEGER,
  last_output TEXT,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE IF NOT EXISTS tasks (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  brief TEXT NOT NULL,
  worker TEXT NOT NULL,
  status TEXT NOT NULL,
  base_commit TEXT NOT NULL,
  summary TEXT,
  feedback TEXT,
  review_round INTEGER NOT NULL DEFAULT 0,
  stall_nudges INTEGER NOT NULL DEFAULT 0,
  review_tree TEXT,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE IF NOT EXISTS messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  from_agent TEXT NOT NULL,
  to_agent TEXT NOT NULL,
  kind TEXT NOT NULL,
  task_id INTEGER,
  body TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  delivered_at TEXT,
  read_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_msg_to ON messages(to_agent, delivered_at, read_at);
`;

/** Columns added after a table was first released: [table, column, SQL type]. Append, never edit. */
const COLUMNS_ADDED: [string, string, string][] = [["tasks", "review_tree", "TEXT"]];

/** Bring a bus.db created by an older version up to date by adding missing columns. */
function migrate(db: Database.Database): void {
  for (const [table, column, type] of COLUMNS_ADDED) {
    const cols = db.prepare(`PRAGMA table_info(${table})`).all() as { name: string }[];
    if (cols.some((c) => c.name === column)) continue;
    try {
      db.exec(`ALTER TABLE ${table} ADD COLUMN ${column} ${type}`);
    } catch (e) {
      // Another agent's process opened the same database and added it first.
      if (!/duplicate column/i.test(String(e))) throw e;
    }
  }
}

let cached: Database.Database | null = null;

export function openDb(dir = busDir()): Database.Database {
  if (cached) return cached;
  fs.mkdirSync(dir, { recursive: true });
  const db = new Database(path.join(dir, "bus.db"));
  // Every agent runs its own MCP process against this file: WAL + busy timeout for concurrent writers.
  db.pragma("journal_mode = WAL");
  db.pragma("busy_timeout = 10000");
  db.exec(SCHEMA);
  migrate(db);
  cached = db;
  return db;
}

// ── meta ──────────────────────────────────────────────────────────────

export function getMeta(db: Database.Database, key: string): string | undefined {
  const row = db.prepare("SELECT value FROM meta WHERE key = ?").get(key) as { value: string } | undefined;
  return row?.value;
}

export function requireMeta(db: Database.Database, key: string): string {
  const v = getMeta(db, key);
  if (v === undefined) throw new Error(`Missing meta '${key}'. Run \`agent-bus up\` again.`);
  return v;
}

export function setMeta(db: Database.Database, key: string, value: string): void {
  db.prepare("INSERT INTO meta(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value").run(key, value);
}

// ── agents ────────────────────────────────────────────────────────────

export function getAgent(db: Database.Database, name: string): Agent | undefined {
  return db.prepare("SELECT * FROM agents WHERE name = ?").get(name) as Agent | undefined;
}

export function listAgents(db: Database.Database): Agent[] {
  return db.prepare("SELECT * FROM agents ORDER BY role, created_at").all() as Agent[];
}

export function setAgentStatus(db: Database.Database, name: string, status: AgentStatus): void {
  db.prepare("UPDATE agents SET status = ?, updated_at = datetime('now') WHERE name = ?").run(status, name);
}

export function setCurrentTask(db: Database.Database, name: string, taskId: number | null): void {
  db.prepare("UPDATE agents SET current_task = ?, updated_at = datetime('now') WHERE name = ?").run(taskId, name);
}

// ── tasks ─────────────────────────────────────────────────────────────

export function getTask(db: Database.Database, id: number): Task | undefined {
  return db.prepare("SELECT * FROM tasks WHERE id = ?").get(id) as Task | undefined;
}

export function listTasks(db: Database.Database, opts: { statuses?: TaskStatus[]; newestFirst?: boolean; limit?: number } = {}): Task[] {
  const where = opts.statuses?.length ? `WHERE status IN (${opts.statuses.map(() => "?").join(",")})` : "";
  const order = opts.newestFirst ? "DESC" : "ASC";
  const limit = opts.limit ? `LIMIT ${Math.floor(opts.limit)}` : "";
  return db.prepare(`SELECT * FROM tasks ${where} ORDER BY id ${order} ${limit}`).all(...(opts.statuses ?? [])) as Task[];
}

export function createTask(db: Database.Database, t: { title: string; brief: string; worker: string; base: string }): number {
  const r = db
    .prepare("INSERT INTO tasks(title, brief, worker, status, base_commit) VALUES(?, ?, ?, 'assigned', ?)")
    .run(t.title, t.brief, t.worker, t.base);
  return Number(r.lastInsertRowid);
}

export function updateTask(db: Database.Database, id: number, fields: Partial<Task>): void {
  const keys = Object.keys(fields);
  if (keys.length === 0) return;
  const sets = keys.map((k) => `${k} = @${k}`).join(", ");
  db.prepare(`UPDATE tasks SET ${sets}, updated_at = datetime('now') WHERE id = @id`).run({ ...fields, id });
}

// ── messages ──────────────────────────────────────────────────────────

export function postMessage(
  db: Database.Database,
  msg: { from: string; to: string; kind: string; taskId?: number | null; body: string },
): number {
  const r = db
    .prepare("INSERT INTO messages(from_agent, to_agent, kind, task_id, body) VALUES(?, ?, ?, ?, ?)")
    .run(msg.from, msg.to, msg.kind, msg.taskId ?? null, msg.body);
  return Number(r.lastInsertRowid);
}

export function undelivered(db: Database.Database, to: string): Message[] {
  return db
    .prepare("SELECT * FROM messages WHERE to_agent = ? AND delivered_at IS NULL ORDER BY id")
    .all(to) as Message[];
}

export function markDelivered(db: Database.Database, ids: number[]): void {
  const stmt = db.prepare("UPDATE messages SET delivered_at = datetime('now') WHERE id = ? AND delivered_at IS NULL");
  const tx = db.transaction((list: number[]) => list.forEach((id) => stmt.run(id)));
  tx(ids);
}

/** Message kinds that `get_task` answers: reading the task marks them read. */
export const TASK_NOTICE_KINDS = ["task_assigned", "changes_requested", "reminder", "task_amended"];

/** Mark the task-related notifications (assignment, feedback, reminders, updates) for `to` as read. */
export function markTaskNoticesRead(db: Database.Database, to: string, taskId: number): void {
  db.prepare(
    `UPDATE messages SET read_at = datetime('now'), delivered_at = COALESCE(delivered_at, datetime('now'))
     WHERE to_agent = ? AND task_id = ? AND kind IN (${TASK_NOTICE_KINDS.map(() => "?").join(",")}) AND read_at IS NULL`,
  ).run(to, taskId, ...TASK_NOTICE_KINDS);
}

/** Every message of `kind` about `taskId` sent to `to`, oldest first (read or not). */
export function taskMessages(db: Database.Database, m: { to: string; kind: string; taskId: number }): Message[] {
  return db
    .prepare("SELECT * FROM messages WHERE to_agent = ? AND kind = ? AND task_id = ? ORDER BY id")
    .all(m.to, m.kind, m.taskId) as Message[];
}

/** Whether a message of `kind` about `taskId` was ever sent to `to` (used to report an event once). */
export function hasMessage(db: Database.Database, m: { to: string; kind: string; taskId: number }): boolean {
  return !!db.prepare("SELECT 1 FROM messages WHERE to_agent = ? AND kind = ? AND task_id = ? LIMIT 1").get(m.to, m.kind, m.taskId);
}

export function countUnread(
  db: Database.Database,
  to: string,
  opts: { excludeKinds?: string[]; kind?: string; taskId?: number } = {},
): number {
  const ex = opts.excludeKinds ?? [];
  const where = ["to_agent = ?", "read_at IS NULL"];
  const params: (string | number)[] = [to];
  if (ex.length) {
    where.push(`kind NOT IN (${ex.map(() => "?").join(",")})`);
    params.push(...ex);
  }
  if (opts.kind !== undefined) {
    where.push("kind = ?");
    params.push(opts.kind);
  }
  if (opts.taskId !== undefined) {
    where.push("task_id = ?");
    params.push(opts.taskId);
  }
  const row = db.prepare(`SELECT COUNT(*) AS n FROM messages WHERE ${where.join(" AND ")}`).get(...params) as { n: number };
  return row.n;
}

/** Read every unread message for `to` and mark it read (which also counts as delivered). */
export function readInbox(db: Database.Database, to: string): Message[] {
  const rows = db
    .prepare("SELECT * FROM messages WHERE to_agent = ? AND read_at IS NULL ORDER BY id")
    .all(to) as Message[];
  const stmt = db.prepare(
    "UPDATE messages SET read_at = datetime('now'), delivered_at = COALESCE(delivered_at, datetime('now')) WHERE id = ?",
  );
  const tx = db.transaction((list: Message[]) => list.forEach((m) => stmt.run(m.id)));
  tx(rows);
  return rows;
}
