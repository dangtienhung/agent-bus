import { ctx } from "../core/context.js";
import { getTask, listAgents, listTasks, type Message, type Task } from "../core/db.js";

export type ToolResult = { content: { type: "text"; text: string }[]; isError?: boolean };

export const text = (t: string): ToolResult => ({ content: [{ type: "text", text: t }] });
export const fail = (t: string): ToolResult => ({ content: [{ type: "text", text: t }], isError: true });

/** The part of the SDK's per-request context the tools use: aborted when the client cancels the call. */
export interface CallContext {
  signal?: AbortSignal;
}

/** Wrap a tool handler so that thrown errors come back to the agent as an error result. */
export function safe<A>(fn: (a: A, call: CallContext) => Promise<ToolResult> | ToolResult) {
  return async (a: A, call: CallContext = {}): Promise<ToolResult> => {
    try {
      return await fn(a, call);
    } catch (e) {
      return fail(e instanceof Error ? e.message : String(e));
    }
  };
}

export function requireTask(id: number): Task {
  const t = getTask(ctx().db, id);
  if (!t) throw new Error(`No task #${id}.`);
  return t;
}

export function fmtTask(t: Task): string {
  return `#${t.id} [${t.status}] ${t.title} → ${t.worker} (review round ${t.review_round})`;
}

export function fmtMessages(msgs: Message[]): string {
  if (msgs.length === 0) return "(no unread messages)";
  return msgs
    .map((m) => `- [${m.kind}] from ${m.from_agent}${m.task_id ? ` (task #${m.task_id})` : ""}: ${m.body}`)
    .join("\n");
}

export function statusReport(): string {
  const c = ctx();
  const agents = listAgents(c.db)
    .map(
      (a) =>
        `- ${a.name} (${a.role}) status=${a.status}${a.current_task ? ` task=#${a.current_task}` : ""}${a.pane_id ? ` pane=${a.pane_id}` : ""}`,
    )
    .join("\n");
  const tasks = listTasks(c.db, { newestFirst: true, limit: 30 }).map(fmtTask).join("\n");
  return `Agents:\n${agents || "(none)"}\n\nTasks (newest first):\n${tasks || "(none)"}`;
}
