import { ctx } from "../core/context.js";
import { getAgent, getTask, postMessage, undelivered, updateTask, WORKING_TASK_STATUSES } from "../core/db.js";
import { BUS, LEAD, deliver } from "../core/delivery.js";

/** Reminders sent to a worker that ends its turn without reporting, before the lead is told. */
const MAX_REMINDERS = 2;

/**
 * Codex runs its `notify` command at the end of every turn, passing JSON as the last argument:
 * {"type":"agent-turn-complete","turn-id":...,"input-messages":[...],"last-assistant-message":"..."}
 */
export async function codexNotify(agent: string, payload: string): Promise<void> {
  let data: Record<string, unknown> = {};
  try {
    data = JSON.parse(payload);
  } catch {
    return;
  }
  if (data.type !== "agent-turn-complete") return;
  const c = ctx();
  const a = getAgent(c.db, agent);
  if (!a) return;

  const last = String(data["last-assistant-message"] ?? "").slice(0, 2000);
  c.db
    .prepare("UPDATE agents SET status = 'idle', last_output = ?, updated_at = datetime('now') WHERE name = ?")
    .run(last, agent);

  // The worker ended its turn without reporting: remind it, then tell the lead once reminders run out.
  const t = a.current_task ? getTask(c.db, a.current_task) : undefined;
  const pendingUndelivered = undelivered(c.db, agent).length > 0;
  if (t && WORKING_TASK_STATUSES.includes(t.status) && !pendingUndelivered) {
    if (t.stall_nudges < MAX_REMINDERS) {
      updateTask(c.db, t.id, { stall_nudges: t.stall_nudges + 1 });
      postMessage(c.db, {
        from: BUS,
        to: agent,
        kind: "reminder",
        taskId: t.id,
        body: "You ended your turn without report_done / report_blocked.",
      });
    } else if (t.stall_nudges === MAX_REMINDERS) {
      updateTask(c.db, t.id, { stall_nudges: t.stall_nudges + 1 });
      postMessage(c.db, {
        from: agent,
        to: LEAD,
        kind: "worker_stalled",
        taskId: t.id,
        body: `${agent} stopped without reporting task #${t.id}. Its last output: ${last.slice(0, 600) || "(empty)"}`,
      });
      await deliver(LEAD);
    }
  }
  await deliver(agent);
}
