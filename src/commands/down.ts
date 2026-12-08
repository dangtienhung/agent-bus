import { ctx, locateBusDir } from "../core/context.js";
import { getMeta, listAgents, setAgentStatus } from "../core/db.js";
import { stopWorker } from "../core/workers.js";
import { flag } from "./args.js";

export function down(args: string[]): void {
  locateBusDir();
  const c = ctx();
  const session = getMeta(c.db, "session");
  const removeWt = flag(args, "--remove-worktrees");
  for (const a of listAgents(c.db)) {
    if (a.role === "worker" && removeWt) console.log(stopWorker(a.name, true));
    else setAgentStatus(c.db, a.name, "stopped");
  }
  if (session) c.tmux.run(["kill-session", "-t", `=${session}`]);
  console.log(`✔ Closed session ${session ?? ""}.${removeWt ? "" : " Worktrees are kept in .agent-bus/worktrees."}`);
}
