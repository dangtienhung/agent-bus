import { ctx, locateBusDir } from "../core/context.js";
import { listAgents, listTasks } from "../core/db.js";

export function status(): void {
  locateBusDir();
  const c = ctx();
  console.log("AGENTS");
  for (const a of listAgents(c.db)) {
    const gone = a.pane_id && !c.tmux.paneAlive(a.pane_id) ? " (pane closed)" : "";
    console.log(
      `  ${a.name.padEnd(10)} ${a.role.padEnd(7)} ${a.status.padEnd(8)} ${a.current_task ? `task #${a.current_task}` : "-"}  ${a.pane_id ?? ""}${gone}`,
    );
  }
  console.log("\nTASKS");
  const tasks = listTasks(c.db);
  for (const t of tasks) {
    console.log(`  #${String(t.id).padEnd(3)} ${t.status.padEnd(18)} ${t.worker.padEnd(10)} r${t.review_round}  ${t.title}`);
  }
  if (!tasks.length) console.log("  (none yet)");
}
