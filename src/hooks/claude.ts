import fs from "node:fs";
import { ctx } from "../core/context.js";
import { markDelivered, setAgentStatus, undelivered } from "../core/db.js";
import { LEAD, summarize } from "../core/delivery.js";

/** Claude Code passes the hook input as JSON on stdin; drain it even when unused. */
function readStdin(): string {
  try {
    return fs.readFileSync(0, "utf8");
  } catch {
    return "";
  }
}

/**
 * Claude Code `Stop` hook (lead). If messages are waiting for the lead, block the stop and hand them
 * over as the "reason", so Claude keeps working on them. Otherwise mark the lead idle.
 */
export function claudeStop(): void {
  readStdin();
  const c = ctx();
  const msgs = undelivered(c.db, LEAD);
  if (msgs.length) {
    markDelivered(
      c.db,
      msgs.map((m) => m.id),
    );
    setAgentStatus(c.db, LEAD, "busy");
    process.stdout.write(JSON.stringify({ decision: "block", reason: summarize(msgs, true) }));
    return;
  }
  setAgentStatus(c.db, LEAD, "idle");
}

/** Claude Code `UserPromptSubmit` hook: the lead starts a new turn. */
export function claudeBusy(): void {
  readStdin();
  setAgentStatus(ctx().db, LEAD, "busy");
}
