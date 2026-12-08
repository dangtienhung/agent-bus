import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { ctx } from "../core/context.js";
import { getAgent } from "../core/db.js";
import { BUS, LEAD } from "../core/delivery.js";
import { VERSION } from "../version.js";
import { registerLeadTools } from "./lead-tools.js";
import { registerSharedTools } from "./shared-tools.js";
import { registerWorkerTools } from "./worker-tools.js";

/**
 * Stdio MCP server. Each agent spawns its own copy; AGENT_NAME picks the tool set
 * (lead or worker) and identifies the caller in every message it posts.
 */
export async function runMcp(): Promise<void> {
  const me = process.env.AGENT_NAME;
  if (!me) throw new Error("AGENT_NAME is not set.");
  const c = ctx();
  const isLead = me === LEAD;
  if (!isLead && getAgent(c.db, me)?.role !== "worker") throw new Error(`Agent '${me}' is not registered.`);

  const server = new McpServer(
    { name: "agent-bus", version: VERSION },
    {
      instructions: isLead
        ? "agent-bus lead tools: delegate_task → wait_for_tasks → get_task_diff → request_changes | approve_task."
        : `You are worker ${me}. Use get_task, then report_done or report_blocked. ${BUS} messages tell you when to call get_task/read_inbox.`,
    },
  );
  if (isLead) registerLeadTools(server);
  else registerWorkerTools(server, me);
  registerSharedTools(server, me);
  await server.connect(new StdioServerTransport());
}
