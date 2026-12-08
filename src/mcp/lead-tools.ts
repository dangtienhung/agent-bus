import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { z } from "zod";
import { ctx } from "../core/context.js";
import {
  countUnread,
  createTask,
  getAgent,
  getTask,
  listTasks,
  OPEN_TASK_STATUSES,
  postMessage,
  readInbox,
  setCurrentTask,
  updateTask,
  WORKING_TASK_STATUSES,
  type Task,
} from "../core/db.js";
import { LEAD, deliver } from "../core/delivery.js";
import { activeWorkers, launchWorker, prepareWorker, refreshWorktree, reusable, stopWorker } from "../core/workers.js";
import { commitAll, mergeBranch, worktreeDiff } from "../infra/git.js";
import { sleep } from "../infra/shell.js";
import { fail, fmtMessages, fmtTask, requireTask, safe, text } from "./result.js";

const POLL_MS = 2500;

export function registerLeadTools(server: McpServer) {
  server.registerTool(
    "delegate_task",
    {
      description:
        "Assign a self-contained task to a Codex worker. Omit `worker` to reuse an idle worker or spawn a new one " +
        "(new tmux pane + git worktree). The worker cannot see your conversation: include goal, files, constraints, " +
        "acceptance criteria and how to test.",
      inputSchema: {
        title: z.string().min(3).describe("Short task title"),
        brief: z.string().min(20).describe("Full self-contained instructions for the worker"),
        worker: z.string().optional().describe("Existing worker name, e.g. codex-1"),
      },
    },
    safe(async ({ title, brief, worker }: { title: string; brief: string; worker?: string }) => {
      const c = ctx();
      let agentName: string;
      let base: string;
      let fresh = false;

      if (worker) {
        const a = getAgent(c.db, worker);
        if (!a) return fail(`No worker named '${worker}'.`);
        const r = reusable(a);
        if (!r.ok) return fail(`Cannot assign to ${worker}: ${r.why}.`);
        base = refreshWorktree(a);
        agentName = a.name;
      } else {
        const idle = activeWorkers().find((a) => reusable(a).ok);
        if (idle) {
          base = refreshWorktree(idle);
          agentName = idle.name;
        } else {
          if (activeWorkers().length >= c.maxWorkers) {
            return fail(`All ${c.maxWorkers} workers are busy. Wait (wait_for_tasks) or stop a worker.`);
          }
          const p = prepareWorker();
          agentName = p.agent.name;
          base = p.base;
          fresh = true;
        }
      }

      const id = createTask(c.db, { title, brief, worker: agentName, base });
      setCurrentTask(c.db, agentName, id);

      if (fresh) {
        // A new worker's start prompt already tells it to call get_task.
        launchWorker(getAgent(c.db, agentName)!);
      } else {
        postMessage(c.db, { from: LEAD, to: agentName, kind: "task_assigned", taskId: id, body: title });
        await deliver(agentName);
      }
      const a = getAgent(c.db, agentName)!;
      return text(
        `Task #${id} assigned to ${agentName}${fresh ? " (new worker)" : ""}. Pane ${a.pane_id}, worktree ${a.worktree}, ` +
          `branch ${a.branch}, base ${base.slice(0, 10)}. Use wait_for_tasks to wait for the result.`,
      );
    }),
  );

  server.registerTool(
    "wait_for_tasks",
    {
      description:
        "Block until at least one task needs you (status done or blocked), a worker sends a message or stops, or the timeout passes. " +
        "Returns immediately if something is already waiting. Call again after a timeout.",
      inputSchema: {
        task_ids: z.array(z.number().int()).optional().describe("Only watch these tasks (default: all active tasks)"),
        timeout_sec: z.number().int().min(5).max(1500).default(600),
      },
    },
    safe(async ({ task_ids, timeout_sec }: { task_ids?: number[]; timeout_sec: number }) => {
      const c = ctx();
      const deadline = Date.now() + timeout_sec * 1000;
      for (;;) {
        const tasks: Task[] = task_ids?.length
          ? task_ids.map((id) => getTask(c.db, id)).filter((t): t is Task => !!t)
          : listTasks(c.db, { statuses: OPEN_TASK_STATUSES });
        const ready = tasks.filter((t) => t.status === "done" || t.status === "blocked");
        const dead = tasks.filter((t) => {
          if (!WORKING_TASK_STATUSES.includes(t.status)) return false;
          const w = getAgent(c.db, t.worker);
          return !w || w.status === "stopped" || (w.pane_id !== null && !c.tmux.paneAlive(w.pane_id));
        });
        const unread = countUnread(c.db, LEAD, { excludeKinds: ["task_done", "task_blocked"] });

        if (ready.length || dead.length || unread > 0 || tasks.length === 0 || Date.now() >= deadline) {
          const inbox = readInbox(c.db, LEAD);
          const lines: string[] = [];
          if (tasks.length === 0) lines.push("No tasks are running.");
          for (const t of ready) {
            if (t.status === "done") {
              lines.push(`✔ Task #${t.id} "${t.title}" (${t.worker}) is done and needs review.\nWorker summary:\n${t.summary ?? "(none)"}`);
            } else {
              const q = inbox.filter((m) => m.task_id === t.id && m.kind === "task_blocked").pop();
              lines.push(`⚠ Task #${t.id} "${t.title}" (${t.worker}) is blocked. Question: ${q?.body ?? t.summary ?? "(see read_inbox)"}`);
            }
          }
          for (const t of dead) lines.push(`✖ Worker ${t.worker} stopped while task #${t.id} is still ${t.status}.`);
          const chat = inbox.filter((m) => m.kind !== "task_done" && m.kind !== "task_blocked");
          if (chat.length) lines.push(`Messages:\n${fmtMessages(chat)}`);
          if (!ready.length && !dead.length && !chat.length && tasks.length) {
            lines.push(`${timeout_sec}s passed and no task has finished. Call wait_for_tasks again (or peek_worker to check progress).`);
          }
          lines.push(`\nStatus:\n${tasks.map(fmtTask).join("\n") || "(none)"}`);
          return text(lines.join("\n\n"));
        }
        await sleep(POLL_MS);
      }
    }),
  );

  server.registerTool(
    "get_task_diff",
    {
      description: "Show the worker's changes for a task (diff vs. the task's base commit, including new files) plus its worktree path.",
      inputSchema: {
        task_id: z.number().int(),
        max_chars: z.number().int().min(1000).max(400000).default(60000),
      },
    },
    safe(({ task_id, max_chars }: { task_id: number; max_chars: number }) => {
      const c = ctx();
      const t = requireTask(task_id);
      const w = getAgent(c.db, t.worker);
      if (!w?.worktree) return fail(`Worker ${t.worker} has no worktree.`);
      const d = worktreeDiff(w.worktree, t.base_commit, max_chars);
      return text(
        `Task #${t.id} "${t.title}": worker ${t.worker}, status ${t.status}, round ${t.review_round}\n` +
          `Worktree (read files / run tests here): ${w.worktree}\nBase: ${t.base_commit}\n\n` +
          `Worker summary:\n${t.summary ?? "(none)"}\n\nFiles:\n${d.stat || "(no changes)"}\n` +
          `${d.truncated ? `\n(Diff truncated at ${max_chars} characters: read the files in the worktree directly.)\n` : ""}\n${d.diff}`,
      );
    }),
  );

  server.registerTool(
    "request_changes",
    {
      description: "Send review feedback to the worker and ask it to fix the task. Be concrete and numbered.",
      inputSchema: { task_id: z.number().int(), feedback: z.string().min(10) },
    },
    safe(async ({ task_id, feedback }: { task_id: number; feedback: string }) => {
      const c = ctx();
      const t = requireTask(task_id);
      if (!["done", "blocked"].includes(t.status)) return fail(`Task #${t.id} is ${t.status}; changes can only be requested on a done or blocked task.`);
      if (t.review_round >= c.maxRounds) {
        return fail(`Task #${t.id} has used all ${c.maxRounds} review rounds. Fix the rest yourself, approve it, or ask the user.`);
      }
      updateTask(c.db, t.id, {
        status: "changes_requested",
        feedback,
        review_round: t.review_round + 1,
        stall_nudges: 0,
      });
      postMessage(c.db, { from: LEAD, to: t.worker, kind: "changes_requested", taskId: t.id, body: feedback });
      const sent = await deliver(t.worker);
      return text(`Sent round ${t.review_round + 1} feedback to ${t.worker}${sent ? "" : " (worker is busy; it will get it when its turn ends)"}.`);
    }),
  );

  server.registerTool(
    "approve_task",
    {
      description: "Approve a finished task: commit the worker's changes on its branch and (by default) merge into the main branch.",
      inputSchema: {
        task_id: z.number().int(),
        merge: z.boolean().default(true),
        commit_message: z.string().optional(),
      },
    },
    safe(({ task_id, merge, commit_message }: { task_id: number; merge: boolean; commit_message?: string }) => {
      const c = ctx();
      const t = requireTask(task_id);
      if (t.status !== "done") return fail(`Task #${t.id} is ${t.status}; only a done task can be approved.`);
      const w = getAgent(c.db, t.worker)!;
      const committed = commitAll(w.worktree!, commit_message ?? `${t.title}\n\nagent-bus task #${t.id} by ${t.worker}`);
      let note = committed ? `Committed on ${w.branch}.` : `Nothing to commit.`;
      let status: Task["status"] = "approved";
      if (merge && committed) {
        const m = mergeBranch(c.root, w.branch!, `Merge ${w.branch}: task #${t.id} ${t.title}`);
        if (m.ok) {
          status = "merged";
          note += ` Merged into ${c.mainBranch}.`;
        } else {
          note += `\n${m.detail}\nBranch ${w.branch} keeps the commit; merge it or resolve the conflict in the main repo yourself.`;
        }
      } else if (merge) {
        status = "merged";
      }
      updateTask(c.db, t.id, { status });
      setCurrentTask(c.db, t.worker, null);
      return text(`Task #${t.id} → ${status}. ${note}`);
    }),
  );

  server.registerTool(
    "peek_worker",
    {
      description: "Read the last lines of a worker's terminal (tmux pane) to check progress.",
      inputSchema: { worker: z.string(), lines: z.number().int().min(10).max(400).default(60) },
    },
    safe(({ worker, lines }: { worker: string; lines: number }) => {
      const c = ctx();
      const a = getAgent(c.db, worker);
      if (!a?.pane_id || !c.tmux.paneAlive(a.pane_id)) return fail(`${worker}'s pane is gone.`);
      return text(c.tmux.capture(a.pane_id, lines));
    }),
  );

  server.registerTool(
    "stop_worker",
    {
      description: "Close a worker's pane. Optionally remove its worktree (and branch if fully merged).",
      inputSchema: { worker: z.string(), remove_worktree: z.boolean().default(false) },
    },
    safe(({ worker, remove_worktree }: { worker: string; remove_worktree: boolean }) => text(stopWorker(worker, remove_worktree))),
  );
}
