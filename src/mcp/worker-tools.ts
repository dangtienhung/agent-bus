import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { z } from "zod";
import { ctx } from "../core/context.js";
import { countUnread, getAgent, markTaskNoticesRead, postMessage, updateTask, WORKING_TASK_STATUSES } from "../core/db.js";
import { LEAD, deliver } from "../core/delivery.js";
import { WORKER_RULES } from "../prompts/worker.js";
import { fail, requireTask, safe, text } from "./result.js";

export function registerWorkerTools(server: McpServer, me: string) {
  server.registerTool(
    "get_task",
    {
      description: "Get your current task (and the lead's review feedback, if any). Call this first and whenever the bus tells you to.",
      inputSchema: {},
    },
    safe(() => {
      const c = ctx();
      const a = getAgent(c.db, me)!;
      if (!a.current_task) return text("You have no task. Stop and wait for an [agent-bus] notification.");
      const t = requireTask(a.current_task);
      if (["assigned", "changes_requested", "blocked"].includes(t.status)) updateTask(c.db, t.id, { status: "in_progress" });
      markTaskNoticesRead(c.db, me, t.id);
      const unread = countUnread(c.db, me);
      const parts = [
        `Task #${t.id}: ${t.title}`,
        `Worktree: ${a.worktree} (branch ${a.branch})`,
        t.review_round > 0 && t.feedback
          ? `## Review feedback (round ${t.review_round}) — fix these, then call report_done again\n${t.feedback}`
          : null,
        `## Brief\n${t.brief}`,
        WORKER_RULES,
        unread ? `You also have ${unread} unread message(s): call read_inbox.` : null,
      ];
      return text(parts.filter(Boolean).join("\n\n"));
    }),
  );

  server.registerTool(
    "report_done",
    {
      description: "Tell the lead you finished the task. Include files changed, key decisions, how you tested, open issues.",
      inputSchema: { task_id: z.number().int(), summary: z.string().min(10) },
    },
    safe(async ({ task_id, summary }: { task_id: number; summary: string }) => {
      const c = ctx();
      const t = requireTask(task_id);
      if (t.worker !== me) return fail(`Task #${task_id} is not yours.`);
      if (!WORKING_TASK_STATUSES.includes(t.status)) return fail(`Task #${task_id} is ${t.status}.`);
      updateTask(c.db, t.id, { status: "done", summary });
      postMessage(c.db, { from: me, to: LEAD, kind: "task_done", taskId: t.id, body: summary });
      await deliver(LEAD);
      return text("The lead has been told. Stop and wait: the lead will review and may send feedback through [agent-bus].");
    }),
  );

  server.registerTool(
    "report_blocked",
    {
      description: "Ask the lead a question / report a blocker for your task, then stop and wait for the answer.",
      inputSchema: { task_id: z.number().int(), question: z.string().min(5) },
    },
    safe(async ({ task_id, question }: { task_id: number; question: string }) => {
      const c = ctx();
      const t = requireTask(task_id);
      if (t.worker !== me) return fail(`Task #${task_id} is not yours.`);
      updateTask(c.db, t.id, { status: "blocked" });
      postMessage(c.db, { from: me, to: LEAD, kind: "task_blocked", taskId: t.id, body: question });
      await deliver(LEAD);
      return text("Your question was sent to the lead. Stop and wait for the answer: [agent-bus] → read_inbox.");
    }),
  );
}
