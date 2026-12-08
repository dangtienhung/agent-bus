#!/usr/bin/env node
import fs from "node:fs";
import path from "node:path";
import { down } from "./commands/down.js";
import { hook, markStopped, registerLead } from "./commands/internal.js";
import { status } from "./commands/status.js";
import { BYPASS_CLAUDE_ARGS, BYPASS_CODEX_ARGS, DEFAULT_CHECK_TIMEOUT_SEC, SAFE_CODEX_ARGS, up } from "./commands/up.js";
import { runMcp } from "./mcp/server.js";
import { VERSION } from "./version.js";

const HELP = `agent-bus ${VERSION}: a Claude Code lead delegates to Codex CLI workers in tmux, then reviews and merges their work.

Usage (run inside your project's git repository):
  agent-bus up [--max-workers 3] [--max-rounds 3] [--session NAME] [--no-attach] [--safe] [--check CMD]
        Open the tmux session. The left pane is the Claude lead; Codex workers appear on the right.
        Agents run without permission prompts or sandbox unless --safe is given.
        --check CMD: shell command run in the worker's worktree before a task is merged (e.g. "npm test");
        the merge is refused when it fails.
  agent-bus status
        Show agents and tasks.
  agent-bus down [--remove-worktrees]
        Close the tmux session (optionally remove worker worktrees and merged branches).
  agent-bus --version

Environment (read by \`up\`):
  AGENT_BUS_SAFE_MODE=1     same as --safe
  AGENT_BUS_CODEX_BIN       default: codex
  AGENT_BUS_CODEX_ARGS      default: "${BYPASS_CODEX_ARGS}" ("${SAFE_CODEX_ARGS}" with --safe)
  AGENT_BUS_CLAUDE_BIN      default: claude
  AGENT_BUS_CLAUDE_ARGS     extra Claude flags, e.g. "--model opus" (${BYPASS_CLAUDE_ARGS} is added unless --safe)
  AGENT_BUS_CODEX_TRUST=0   do not mark worker worktrees as trusted in Codex
  AGENT_BUS_CODEX_STEER=0   hold task updates for a busy worker until its turn ends (default: typed at once)
  AGENT_BUS_ENTER_DELAY_MS  default: 700, pause before Enter when typing into a pane
  AGENT_BUS_CHECK_CMD       same as --check
  AGENT_BUS_CHECK_TIMEOUT_SEC  default: ${DEFAULT_CHECK_TIMEOUT_SEC}, the check command is killed after this

Internal commands: mcp, hook <codex-notify|claude-stop|claude-busy>, register-lead, mark-stopped <name>`;

async function main(): Promise<void> {
  const [cmd, ...args] = process.argv.slice(2);
  switch (cmd) {
    case "up":
      return up(args);
    case "status":
      return status();
    case "down":
      return down(args);
    case "mcp":
      return runMcp();
    case "hook":
      return hook(args);
    case "register-lead":
      return registerLead(args);
    case "mark-stopped":
      return markStopped(args);
    case "--version":
    case "-v":
      console.log(VERSION);
      return;
    case undefined:
    case "help":
    case "--help":
    case "-h":
      console.log(HELP);
      return;
    default:
      throw new Error(`Unknown command: ${cmd}\n\n${HELP}`);
  }
}

main().catch((e) => {
  const msg = e instanceof Error ? e.message : String(e);
  // A hook must never break the agent's session: log the error and exit 0.
  if (process.argv[2] === "hook") {
    try {
      fs.appendFileSync(path.join(process.env.AGENT_BUS_DIR ?? ".", "logs", "hooks.log"), `${new Date().toISOString()} ${msg}\n`);
    } catch {}
    process.exit(0);
  }
  console.error(`agent-bus: ${msg}`);
  process.exit(1);
});
