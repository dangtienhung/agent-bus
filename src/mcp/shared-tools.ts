import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { z } from "zod";
import { ctx } from "../core/context.js";
import { getAgent, getTask, postMessage, readInbox, updateTask } from "../core/db.js";
import { LEAD, deliver } from "../core/delivery.js";
import { fail, fmtMessages, safe, statusReport, text } from "./result.js";

export function registerSharedTools(server: McpServer, me: string) {
  server.registerTool(
    "send_message",
    {
      description: "Send a chat message to another agent ('lead' or a worker name such as codex-1).",
      inputSchema: {
        to: z.string(),
        text: z.string().min(1),
        task_id: z.number().int().optional(),
      },
    },
    safe(async ({ to, text: body, task_id }: { to: string; text: string; task_id?: number }) => {
      const c = ctx();
      if (!getAgent(c.db, to)) return fail(`No agent named '${to}'.`);
      if (to === me) return fail("You cannot message yourself.");
      // The lead answering a blocked worker unblocks its task.
      if (task_id && me === LEAD) {
        const t = getTask(c.db, task_id);
        if (t?.status === "blocked") updateTask(c.db, task_id, { status: "in_progress", stall_nudges: 0 });
      }
      postMessage(c.db, { from: me, to, kind: "message", taskId: task_id ?? null, body });
      const sent = await deliver(to);
      return text(`Sent to ${to}${sent ? "" : " (busy; it will get it when its current turn ends)"}.`);
    }),
  );

  server.registerTool(
    "read_inbox",
    { description: "Read (and mark as read) your unread messages.", inputSchema: {} },
    safe(() => text(fmtMessages(readInbox(ctx().db, me)))),
  );

  server.registerTool(
    "list_status",
    { description: "List agents and recent tasks with their status.", inputSchema: {} },
    safe(() => text(statusReport())),
  );
}
