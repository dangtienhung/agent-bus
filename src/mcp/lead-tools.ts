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
  setAgentStatus,
  setCurrentTask,
  updateTask,
  WORKING_TASK_STATUSES,
  type Task,
} from "../core/db.js";
import { LEAD, deliver } from "../core/delivery.js";
import { cancelTask } from "../core/tasks.js";
import {
  activeWorkers,
  launchWorker,
  prepareWorker,
  refreshWorktree,
  reportWorkerStopped,
  reusable,
  stopWorker,
} from "../core/workers.js";
import {
  commitAll,
  currentBranch,
  mergeBranch,
  mergePreview,
  moveChangesOnto,
  objectExists,
  revParse,
  snapshotTree,
  treeDiff,
} from "../infra/git.js";
import { runShell, sleep } from "../infra/shell.js";
import { fail, fmtMessages, fmtTask, requireTask, safe, text } from "./result.js";

const POLL_MS = 2500;
/**
 * Default wait. Claude Code only hands the lead what the user typed once the running tool call returns,
 * so this bounds how long the user waits to be heard. Kept under 2 minutes, where Claude Code may move
 * a long MCP call to the background. Each extra call costs a little (mostly cached context).
 */
export const WAIT_TIMEOUT_SEC = 110;
/** Patches up to this size (~3k tokens) come inline; larger ones only as a file list, to save the lead's context. */
export const INLINE_DIFF_CHARS = 12000;

/** How much of a failed check's output goes back to the lead (the end, where the errors usually are). */
export const CHECK_OUTPUT_CHARS = 4000;

type DiffScope = "auto" | "full" | "since_review";

interface MergeCheck {
  /** One line for the lead. */
  line: string;
  conflicts: string[];
}

/**
 * Would the task's changes (snapshot `tree`) still merge into the main branch? Other tasks may have
 * been merged since this one started.
 */
function checkMerge(t: Task, worktree: string, tree: string): MergeCheck {
  const c = ctx();
  const main = revParse(c.root, `refs/heads/${c.mainBranch}`);
  if (main === t.base_commit) return { line: `Merge check: ${c.mainBranch} has not moved since the task started.`, conflicts: [] };
  const m = mergePreview(worktree, t.base_commit, main, tree);
  if (!m) return { line: "Merge check: unavailable (needs git 2.38 or later).", conflicts: [] };
  if (m.clean) {
    return { line: `Merge check: ${c.mainBranch} moved since the task started; the change still merges cleanly.`, conflicts: [] };
  }
  return {
    line:
      `⚠ Merge check: ${c.mainBranch} moved since the task started and the change would CONFLICT in: ${m.conflicts.join(", ")}. ` +
      `approve_task would fail: call request_changes with update_base: true so the worker resolves it on top of ${c.mainBranch}.`,
    conflicts: m.conflicts,
  };
}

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
        try {
          launchWorker(getAgent(c.db, agentName)!);
        } catch (e) {
          // Do not leave a task and a worker that will never start behind: they would hold a slot forever.
          stopWorker(agentName, true);
          throw e;
        }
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
        "Returns immediately if something is already waiting. Call again after a timeout. The short default timeout lets " +
        "you see messages the user typed while you were waiting: handle them before waiting again.",
      inputSchema: {
        task_ids: z.array(z.number().int()).optional().describe("Only watch these tasks (default: all active tasks)"),
        timeout_sec: z.number().int().min(5).max(1500).default(WAIT_TIMEOUT_SEC),
      },
    },
    safe(async ({ task_ids, timeout_sec }: { task_ids?: number[]; timeout_sec: number }, call) => {
      const c = ctx();
      const deadline = Date.now() + timeout_sec * 1000;
      for (;;) {
        // The lead cancelled this call (e.g. Esc): stop before readInbox marks messages read, or the
        // events would be consumed by a result nobody receives.
        if (call.signal?.aborted) return fail("wait_for_tasks was cancelled.");
        const tasks: Task[] = task_ids?.length
          ? task_ids.map((id) => getTask(c.db, id)).filter((t): t is Task => !!t)
          : listTasks(c.db, { statuses: OPEN_TASK_STATUSES });
        // A worker whose pane died never reports: turn that into a (one-time) message for the lead.
        let inFlight = 0;
        for (const t of tasks) {
          if (!WORKING_TASK_STATUSES.includes(t.status)) continue;
          const w = getAgent(c.db, t.worker);
          if (!w || w.status === "stopped" || (w.pane_id !== null && !c.tmux.paneAlive(w.pane_id))) {
            if (w) {
              setAgentStatus(c.db, w.name, "stopped");
              reportWorkerStopped(w.name);
            }
          } else {
            inFlight++;
          }
        }
        // Return on NEW events only (unread messages). Tasks already reported but not yet reviewed are
        // listed in the result, but they do not make this call return at once again.
        const unread = countUnread(c.db, LEAD);
        const nothingToWaitFor = inFlight === 0;

        if (unread > 0 || nothingToWaitFor || Date.now() >= deadline) {
          const inbox = readInbox(c.db, LEAD);
          const fresh = (t: Task, kind: string) => inbox.some((m) => m.task_id === t.id && m.kind === kind);
          const lines: string[] = [];
          if (tasks.length === 0) lines.push("No tasks are running.");
          for (const t of tasks) {
            if (t.status === "done" && fresh(t, "task_done")) {
              lines.push(`✔ Task #${t.id} "${t.title}" (${t.worker}) is done and needs review.\nWorker summary:\n${t.summary ?? "(none)"}`);
            } else if (t.status === "blocked" && fresh(t, "task_blocked")) {
              const q = inbox.filter((m) => m.task_id === t.id && m.kind === "task_blocked").pop();
              lines.push(`⚠ Task #${t.id} "${t.title}" (${t.worker}) is blocked. Question: ${q?.body ?? "(see read_inbox)"}`);
            }
          }
          const chat = inbox.filter((m) => m.kind !== "task_done" && m.kind !== "task_blocked");
          if (chat.length) lines.push(`Messages:\n${fmtMessages(chat)}`);
          const pending = tasks.filter((t) => (t.status === "done" && !fresh(t, "task_done")) || (t.status === "blocked" && !fresh(t, "task_blocked")));
          if (pending.length) {
            lines.push(`Still waiting for you: ${pending.map((t) => `#${t.id} (${t.status})`).join(", ")}. Review or answer them.`);
          }
          if (!inbox.length && tasks.some((t) => WORKING_TASK_STATUSES.includes(t.status))) {
            lines.push(`${timeout_sec}s passed with no new event. Call wait_for_tasks again (or peek_worker to check progress).`);
          }
          lines.push(`\nStatus:\n${tasks.map(fmtTask).join("\n") || "(none)"}`);
          return text(lines.join("\n\n"));
        }
        await sleep(POLL_MS, call.signal);
      }
    }),
  );

  server.registerTool(
    "get_task_diff",
    {
      description:
        "Show a task's changes (new files included). Lists the changed files with line counts; small diffs come inline, " +
        "larger ones only as the list: then call again with `files` for the patches you need. After request_changes, the " +
        "default scope shows only what changed since your last review; use scope 'full' for everything since the task began.",
      inputSchema: {
        task_id: z.number().int(),
        files: z.array(z.string()).optional().describe("Only return the patch for these paths (as listed, relative to the repo root)"),
        scope: z
          .enum(["auto", "full", "since_review"])
          .default("auto")
          .describe("auto = since_review when the task has been reviewed before, else full"),
        max_chars: z.number().int().min(1000).max(400000).default(60000).describe("Cut the patch after this many characters"),
      },
    },
    safe(({ task_id, files, scope, max_chars }: { task_id: number; files?: string[]; scope: DiffScope; max_chars: number }) => {
      const c = ctx();
      const t = requireTask(task_id);
      const w = getAgent(c.db, t.worker);
      if (!w?.worktree) return fail(`Worker ${t.worker} has no worktree.`);

      let from = t.base_commit;
      let label = `task base ${t.base_commit.slice(0, 10)} → current worktree`;
      const reviewed = t.review_tree && objectExists(w.worktree, t.review_tree);
      if (scope === "since_review" && !reviewed) {
        return fail(`Task #${t.id} has no review snapshot yet. Use scope 'full'.`);
      }
      if (scope !== "full" && reviewed) {
        from = t.review_tree!;
        label = `your last review (round ${t.review_round}) → current worktree. Use scope 'full' for the whole change`;
      }
      const tree = snapshotTree(w.worktree);
      const d = treeDiff(w.worktree, from, tree, max_chars, files);
      const merge = checkMerge(t, w.worktree, tree);

      const head =
        `Task #${t.id} "${t.title}": worker ${t.worker}, status ${t.status}, round ${t.review_round}\n` +
        `Worktree (read files / run tests here): ${w.worktree}\n` +
        `Comparing: ${label}\n` +
        `${merge.line}\n\n` +
        `Worker summary:\n${t.summary ?? "(none)"}\n\n` +
        `Changed files (${d.files.length}):\n${d.stat || "(no changes)\n"}`;

      if (!files?.length && d.totalChars > INLINE_DIFF_CHARS) {
        return text(
          `${head}\nThe patch is ${d.totalChars} characters, so it is not shown. Call get_task_diff again with ` +
            `\`files\` for the paths you want to review, or read them in the worktree.`,
        );
      }
      const cut = d.truncated ? `\n(Patch cut at ${max_chars} of ${d.totalChars} characters: ask for fewer files, or read them in the worktree.)\n` : "";
      return text(`${head}${cut}\n${d.diff || "(empty patch)"}`);
    }),
  );

  server.registerTool(
    "request_changes",
    {
      description:
        "Send review feedback to the worker and ask it to fix the task. Be concrete and numbered. With update_base, the " +
        "bus first moves the worker's changes onto the latest main branch (when get_task_diff reports a conflict); " +
        "conflicting files get conflict markers and the worker is told to resolve them.",
      inputSchema: {
        task_id: z.number().int(),
        feedback: z.string().min(10),
        update_base: z.boolean().default(false).describe("Move the worker's changes onto the latest main branch first"),
      },
    },
    safe(async ({ task_id, feedback, update_base }: { task_id: number; feedback: string; update_base: boolean }) => {
      const c = ctx();
      const t = requireTask(task_id);
      if (!["done", "blocked"].includes(t.status)) return fail(`Task #${t.id} is ${t.status}; changes can only be requested on a done or blocked task.`);
      if (t.review_round >= c.maxRounds) {
        return fail(`Task #${t.id} has used all ${c.maxRounds} review rounds. Fix the rest yourself, approve it, or ask the user.`);
      }
      // Remember what the lead has reviewed, so the next get_task_diff can show only what changed since.
      const w = getAgent(c.db, t.worker);
      let reviewTree = w?.worktree ? snapshotTree(w.worktree) : null;
      let base = t.base_commit;
      let moved = "";
      if (update_base) {
        if (!w?.worktree) return fail(`Worker ${t.worker} has no worktree.`);
        const main = revParse(c.root, `refs/heads/${c.mainBranch}`);
        if (main === t.base_commit) return fail(`${c.mainBranch} has not moved since task #${t.id} started: nothing to update. Drop update_base.`);
        const conflicts = moveChangesOnto(w.worktree, t.base_commit, main, c.mainBranch);
        base = main;
        // The old review snapshot was taken on the old base; diffing from it would show other tasks' work.
        reviewTree = null;
        const files = conflicts.length ? ` Resolve the conflict markers (<<<<<<< ======= >>>>>>>) in: ${conflicts.join(", ")}.` : "";
        feedback = `${c.mainBranch} moved on: the bus moved your changes onto it (${main.slice(0, 10)}).${files}\n\n${feedback}`;
        moved = ` Moved its changes onto ${c.mainBranch} ${main.slice(0, 10)}${conflicts.length ? `; conflicts to resolve in: ${conflicts.join(", ")}` : ", no conflicts"}.`;
      }
      updateTask(c.db, t.id, {
        status: "changes_requested",
        feedback,
        review_round: t.review_round + 1,
        stall_nudges: 0,
        review_tree: reviewTree,
        base_commit: base,
      });
      postMessage(c.db, { from: LEAD, to: t.worker, kind: "changes_requested", taskId: t.id, body: feedback });
      const sent = await deliver(t.worker);
      return text(
        `Sent round ${t.review_round + 1} feedback to ${t.worker}${sent ? "" : " (worker is busy; it will get it when its turn ends)"}.${moved}`,
      );
    }),
  );

  server.registerTool(
    "approve_task",
    {
      description:
        "Approve a finished task: run the project check (if configured), commit the worker's changes on its branch and " +
        "(by default) merge into the main branch. Refuses when the check fails or the merge would conflict.",
      inputSchema: {
        task_id: z.number().int(),
        merge: z.boolean().default(true),
        commit_message: z.string().optional(),
        skip_check: z.boolean().default(false).describe("Do not run the project check (only when its failure is not caused by this task)"),
      },
    },
    safe(async (a: { task_id: number; merge: boolean; commit_message?: string; skip_check: boolean }, call) => {
      const { task_id, merge, commit_message, skip_check } = a;
      const c = ctx();
      const t = requireTask(task_id);
      if (t.status !== "done") return fail(`Task #${t.id} is ${t.status}; only a done task can be approved.`);
      if (merge) {
        const branch = currentBranch(c.root);
        if (branch !== c.mainBranch) {
          return fail(
            `The main repo is on ${branch ?? "a detached HEAD"}, not ${c.mainBranch}. ` +
              `Ask the user to check out ${c.mainBranch} again, or approve with merge=false and merge by hand.`,
          );
        }
      }
      const w = getAgent(c.db, t.worker)!;
      if (merge) {
        // Find a conflict before committing, while the worker can still fix it (request_changes + update_base).
        const m = checkMerge(t, w.worktree!, snapshotTree(w.worktree!));
        if (m.conflicts.length) return fail(`Not merged: nothing was committed.\n${m.line}`);
      }
      let checked = "";
      if (c.checkCmd && !skip_check) {
        const r = await runShell(c.checkCmd, {
          cwd: w.worktree!,
          env: { PATH: c.pathEnv },
          timeoutMs: c.checkTimeoutSec * 1000,
          signal: call.signal,
          keepChars: CHECK_OUTPUT_CHARS,
        });
        if (r.cancelled) return fail("approve_task was cancelled while the check was running. Nothing was committed.");
        if (!r.ok) {
          const why = r.timedOut ? `did not finish within ${c.checkTimeoutSec} s` : `failed (exit code ${r.code})`;
          return fail(
            `Not approved: the check \`${c.checkCmd}\` ${why} in ${w.worktree}. Nothing was committed.\n` +
              `Last output:\n${r.output.trim() || "(none)"}\n\n` +
              `Send the failure to the worker with request_changes. Use skip_check only if the failure is not caused by this task.`,
          );
        }
        checked = ` Check \`${c.checkCmd}\` passed.`;
      } else if (c.checkCmd) {
        checked = ` Check skipped.`;
      }
      const committed = commitAll(w.worktree!, commit_message ?? `${t.title}\n\nagent-bus task #${t.id} by ${t.worker}`);
      let note = (committed ? `Committed on ${w.branch}.` : `Nothing to commit.`) + checked;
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
    "amend_task",
    {
      description:
        "Add or change requirements of a task the worker is still working on (e.g. the user added something). " +
        "The note is kept with the task (get_task shows it after the brief) and the worker is told. The worker cannot " +
        "report_done until it has read it. For a task that is already done, use request_changes instead.",
      inputSchema: {
        task_id: z.number().int(),
        note: z.string().min(5).describe("Self-contained: what to add or change, and what it replaces"),
      },
    },
    safe(async ({ task_id, note }: { task_id: number; note: string }) => {
      const c = ctx();
      const t = requireTask(task_id);
      if (t.status === "done") return fail(`Task #${t.id} is already done: put the change in request_changes instead.`);
      if (!WORKING_TASK_STATUSES.includes(t.status) && t.status !== "blocked") {
        return fail(`Task #${t.id} is ${t.status}; only a task in progress can be amended.`);
      }
      if (t.status === "blocked") updateTask(c.db, t.id, { status: "in_progress", stall_nudges: 0 });
      postMessage(c.db, { from: LEAD, to: t.worker, kind: "task_amended", taskId: t.id, body: note });
      const sent = await deliver(t.worker);
      return text(
        `Task #${t.id} updated. ${t.worker} ${sent ? "was told now" : "is busy: it will be told when its turn ends, and cannot report done before reading the update"}.`,
      );
    }),
  );

  server.registerTool(
    "cancel_task",
    {
      description:
        "Cancel an open task (e.g. its worker died, or the plan changed). Frees the worker, DISCARDS its uncommitted " +
        "changes in the worktree, and tells it to stop. Delegate the work again afterwards if it is still needed.",
      inputSchema: { task_id: z.number().int(), reason: z.string().default("") },
    },
    safe(async ({ task_id, reason }: { task_id: number; reason: string }) => text(await cancelTask(requireTask(task_id), reason))),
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
