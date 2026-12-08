import fs from "node:fs";
import path from "node:path";
import type Database from "better-sqlite3";
import { busDir, getMeta, openDb, requireMeta } from "./db.js";
import { gitRoot } from "../infra/git.js";
import { Tmux } from "../infra/tmux.js";

/** Name of the state directory created at the root of the target repo. */
export const BUS_DIR_NAME = ".agent-bus";

/**
 * Per-process view of the current agent-bus session, built from env (AGENT_BUS_DIR) and the `meta`
 * table written by `agent-bus up`. Every agent runs its own process, so this is not shared state:
 * anything other agents must see goes through the database.
 */
export interface Ctx {
  dir: string;
  db: Database.Database;
  tmux: Tmux;
  root: string;
  mainBranch: string;
  maxWorkers: number;
  maxRounds: number;
  /** Shell command `approve_task` runs in the worktree before merging; "" when none. */
  checkCmd: string;
  checkTimeoutSec: number;
  /** Type urgent notices into a busy worker's pane (Codex injects them into the running turn). */
  steerWorkers: boolean;
  /** PATH of the user's shell when `up` ran. */
  pathEnv: string;
}

let cached: Ctx | null = null;

export function ctx(): Ctx {
  if (cached) return cached;
  const dir = busDir();
  const db = openDb(dir);
  cached = {
    dir,
    db,
    tmux: new Tmux(getMeta(db, "tmux_socket") ?? null, getMeta(db, "tmux_bin") ?? "tmux"),
    root: requireMeta(db, "root"),
    mainBranch: requireMeta(db, "main_branch"),
    maxWorkers: Number(getMeta(db, "max_workers") ?? 3),
    maxRounds: Number(getMeta(db, "max_rounds") ?? 3),
    checkCmd: getMeta(db, "check_cmd") ?? "",
    checkTimeoutSec: Number(getMeta(db, "check_timeout_sec") ?? 600),
    steerWorkers: (getMeta(db, "codex_steer") ?? "1") !== "0",
    pathEnv: getMeta(db, "path_env") ?? process.env.PATH ?? "",
  };
  return cached;
}

/** Files and folders inside the state directory. */
export const paths = (dir: string) => ({
  db: path.join(dir, "bus.db"),
  worktrees: path.join(dir, "worktrees"),
  run: path.join(dir, "run"),
  logs: path.join(dir, "logs"),
  leadPrompt: path.join(dir, "lead-prompt.md"),
  mcpConfig: path.join(dir, "claude-mcp.json"),
  claudeSettings: path.join(dir, "claude-settings.json"),
});

/**
 * For user-facing commands run outside the session (`status`, `down`): find the state directory of
 * the repo in the current directory and export it as AGENT_BUS_DIR.
 */
export function locateBusDir(): string {
  if (process.env.AGENT_BUS_DIR) return process.env.AGENT_BUS_DIR;
  const dir = path.join(gitRoot(process.cwd()), BUS_DIR_NAME);
  if (!fs.existsSync(paths(dir).db)) throw new Error(`No ${BUS_DIR_NAME} in this repo yet. Run \`agent-bus up\` first.`);
  process.env.AGENT_BUS_DIR = dir;
  return dir;
}
