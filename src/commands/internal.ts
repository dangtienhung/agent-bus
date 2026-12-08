/**
 * Commands that agent-bus calls on itself from generated scripts and hooks. Not meant for users.
 */
import { ctx } from "../core/context.js";
import { setAgentStatus, setMeta } from "../core/db.js";
import { LEAD, deliver } from "../core/delivery.js";
import { reportWorkerStopped } from "../core/workers.js";
import { claudeBusy, claudeStop } from "../hooks/claude.js";
import { codexNotify } from "../hooks/codex.js";
import { opt } from "./args.js";

/** `hook <kind> ...`: entry point for Codex `notify` and Claude Code hooks. */
export async function hook(args: string[]): Promise<void> {
  const kind = args[0];
  if (kind === "codex-notify") return codexNotify(opt(args, "--agent") ?? "", args[args.length - 1] ?? "");
  if (kind === "claude-stop") return claudeStop();
  if (kind === "claude-busy") return claudeBusy();
  throw new Error(`Unknown hook: ${kind}`);
}

/** `register-lead --pane %N`: run by lead.sh inside tmux, before Claude starts. */
export function registerLead(args: string[]): void {
  const pane = opt(args, "--pane");
  const c = ctx();
  c.db
    .prepare(
      `INSERT INTO agents(name, role, pane_id, status) VALUES(?, 'lead', ?, 'idle')
       ON CONFLICT(name) DO UPDATE SET pane_id = excluded.pane_id, status = 'idle', updated_at = datetime('now')`,
    )
    .run(LEAD, pane ?? null);
  if (pane) {
    setMeta(c.db, "lead_pane", pane);
    c.tmux.label(pane, "lead (claude)");
  }
}

/** `mark-stopped <name>`: run by a launch script after its agent exits. */
export async function markStopped(args: string[]): Promise<void> {
  const name = args[0];
  setAgentStatus(ctx().db, name, "stopped");
  // A worker that exits mid-task will never report: tell the lead now rather than at its next wait.
  if (name !== LEAD && reportWorkerStopped(name)) await deliver(LEAD);
}
