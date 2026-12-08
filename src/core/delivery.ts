import { ctx } from "./context.js";
import { getAgent, markDelivered, setAgentStatus, TASK_NOTICE_KINDS, undelivered, type Message } from "./db.js";

export const LEAD = "lead";
/** Sender name for messages the bus itself generates (reminders). */
export const BUS = "agent-bus";

/** Message kinds that a worker answers by calling `get_task` (everything else: `read_inbox`). */
const TASK_KINDS = new Set(TASK_NOTICE_KINDS);

/**
 * Kinds typed into a worker's pane even while it is busy. In Codex's TUI, Enter during a running turn
 * injects the text into that turn ("steer"), so the worker sees the change at its next step instead
 * of after it has finished (and reported) the old version. Other kinds only matter between turns.
 */
export const STEER_KINDS: readonly string[] = ["task_amended", "task_cancelled", "message"];

function describe(m: Message): string {
  const t = m.task_id ? ` task #${m.task_id}` : "";
  switch (m.kind) {
    case "task_done":
      return `${m.from_agent} finished${t}`;
    case "task_blocked":
      return `${m.from_agent} is blocked on${t}`;
    case "worker_stalled":
      return `${m.from_agent} stopped without reporting${t}`;
    case "worker_stopped":
      return `${m.from_agent} exited${t}`;
    case "task_assigned":
      return `new${t}`;
    case "changes_requested":
      return `review feedback for${t}`;
    case "reminder":
      return `reminder about${t}`;
    case "task_cancelled":
      return `the lead cancelled${t}`;
    case "task_amended":
      return `the lead updated the requirements of${t}`;
    default:
      return `message from ${m.from_agent}${t}`;
  }
}

/**
 * One-line notice typed into an agent's pane, or returned as the reason of the lead's Stop hook.
 * Agents see it as user input, hence the "[agent-bus]" prefix that the prompts explain.
 */
export function summarize(msgs: Message[], forLead: boolean): string {
  const items = msgs.map(describe).join("; ");
  if (forLead) {
    return `[agent-bus] ${items}. Call wait_for_tasks (it returns immediately) and/or read_inbox, then continue the review workflow.`;
  }
  const needTask = msgs.some((m) => TASK_KINDS.has(m.kind));
  const needInbox = msgs.some((m) => !TASK_KINDS.has(m.kind));
  const calls = [needTask ? "get_task" : null, needInbox ? "read_inbox" : null].filter(Boolean).join(" and ");
  return `[agent-bus] ${items}. Call ${calls} now.`;
}

/**
 * Wake an agent up: if it is idle and has undelivered messages, type a one-line notice into its pane
 * and mark it busy. A busy agent keeps its messages queued until a hook reports it idle again, except
 * that a busy worker gets STEER_KINDS at once (unless steering is off), mid-turn.
 * The claim runs in an IMMEDIATE transaction so two processes never deliver the same messages.
 */
export async function deliver(name: string): Promise<boolean> {
  const c = ctx();
  const claim = c.db
    .transaction(() => {
      const a = getAgent(c.db, name);
      if (!a || (a.status !== "idle" && a.status !== "busy")) return null;
      const steer = a.status === "busy";
      if (steer && (a.role === "lead" || !c.steerWorkers)) return null;
      let msgs = undelivered(c.db, name);
      if (steer) msgs = msgs.filter((m) => STEER_KINDS.includes(m.kind));
      if (msgs.length === 0) return null;
      if (!c.tmux.paneAlive(a.pane_id)) {
        setAgentStatus(c.db, name, "stopped");
        return null;
      }
      setAgentStatus(c.db, name, "busy");
      markDelivered(
        c.db,
        msgs.map((m) => m.id),
      );
      return { pane: a.pane_id as string, text: summarize(msgs, a.role === "lead") };
    })
    .immediate();
  if (!claim) return false;
  await c.tmux.type(claim.pane, claim.text);
  return true;
}
