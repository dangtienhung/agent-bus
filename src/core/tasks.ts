import { ctx } from "./context.js";
import { getAgent, OPEN_TASK_STATUSES, postMessage, setCurrentTask, updateTask, type Task } from "./db.js";
import { LEAD, deliver } from "./delivery.js";
import { discardChanges } from "../infra/git.js";

/**
 * Cancel an open task: close it, free its worker, throw away the worker's changes so the worker can be
 * reused, and tell the worker to stop. Committed work is never touched (workers do not commit).
 */
export async function cancelTask(t: Task, reason: string): Promise<string> {
  const c = ctx();
  if (!OPEN_TASK_STATUSES.includes(t.status)) throw new Error(`Task #${t.id} is ${t.status}; only an open task can be cancelled.`);
  updateTask(c.db, t.id, { status: "cancelled" });

  const w = getAgent(c.db, t.worker);
  let note = `Task #${t.id} cancelled.`;
  if (!w) return note;
  if (w.current_task === t.id) setCurrentTask(c.db, w.name, null);
  if (w.worktree) {
    discardChanges(w.worktree, t.base_commit);
    note += ` Discarded ${w.name}'s uncommitted changes.`;
  }
  if (w.status !== "stopped") {
    postMessage(c.db, {
      from: LEAD,
      to: w.name,
      kind: "task_cancelled",
      taskId: t.id,
      body: `Task #${t.id} was cancelled by the lead${reason ? `: ${reason}` : ""}. Stop working on it and wait.`,
    });
    const sent = await deliver(w.name);
    note += sent ? ` ${w.name} was told.` : ` ${w.name} will be told when its current turn ends.`;
  }
  return note;
}
