import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { BUS_DIR_NAME, paths } from "../core/context.js";
import { openDb, setMeta } from "../core/db.js";
import { currentBranch, excludeLocally, gitRoot, hasCommits, uncommitted } from "../infra/git.js";
import { resolveBin, shq, which } from "../infra/shell.js";
import { Tmux } from "../infra/tmux.js";
import { leadPrompt } from "../prompts/lead.js";
import { flag, intOpt, opt } from "./args.js";

/**
 * Absolute path of the CLI entry point (dist/cli.js). It is baked into the generated launch scripts,
 * MCP config and hooks, so every agent process runs the same build.
 */
const CLI_ENTRY = fileURLToPath(new URL("../cli.js", import.meta.url));

/**
 * Agents run unattended, so by default neither of them asks for permission: an approval prompt in a
 * pane nobody watches would stall the whole team. `--safe` (or AGENT_BUS_SAFE_MODE=1) brings back
 * Codex's sandbox and Claude's normal permission prompts.
 */
export const BYPASS_CODEX_ARGS = "--dangerously-bypass-approvals-and-sandbox";
export const SAFE_CODEX_ARGS = "-s workspace-write -a never";
/** How long `approve_task` lets the check command run. */
export const DEFAULT_CHECK_TIMEOUT_SEC = 600;
export const BYPASS_CLAUDE_ARGS = "--dangerously-skip-permissions";

export function isSafeMode(args: string[]): boolean {
  return flag(args, "--safe") || process.env.AGENT_BUS_SAFE_MODE === "1";
}

export function attach(tmuxBin: string, session: string): void {
  const inside = !!process.env.TMUX;
  spawnSync(tmuxBin, inside ? ["switch-client", "-t", session] : ["attach-session", "-t", session], { stdio: "inherit" });
}

function writeJson(file: string, value: unknown): void {
  fs.writeFileSync(file, JSON.stringify(value, null, 2));
}

export function up(args: string[]): void {
  for (const bin of ["tmux", "git"]) {
    if (!which(bin)) throw new Error(`'${bin}' is not installed. Install it first (macOS: brew install ${bin}).`);
  }
  const codexBin = process.env.AGENT_BUS_CODEX_BIN ?? "codex";
  const claudeBin = process.env.AGENT_BUS_CLAUDE_BIN ?? "claude";
  for (const bin of [codexBin, claudeBin]) {
    if (!which(bin)) console.warn(`⚠ '${bin}' was not found in PATH.`);
  }

  const root = gitRoot(process.cwd());
  if (!hasCommits(root)) throw new Error("The repository has no commits yet. Commit at least once first.");
  const branch = currentBranch(root);
  if (!branch) throw new Error("HEAD is detached. Check out a branch first.");

  const dir = path.join(root, BUS_DIR_NAME);
  process.env.AGENT_BUS_DIR = dir;
  const p = paths(dir);
  for (const d of [p.worktrees, p.run, p.logs]) fs.mkdirSync(d, { recursive: true });
  excludeLocally(root, `${BUS_DIR_NAME}/`);
  const dirty = uncommitted(root).length;
  if (dirty > 0) {
    console.warn(
      `⚠ ${dirty} uncommitted change(s) in ${root}. Workers start from the last commit and will not see them, and ` +
        `approved work is merged into this checkout. Commit or stash first, or try agent-bus in a separate worktree:\n` +
        `  git worktree add -b agent-bus-try ../${path.basename(root)}-agent-bus && cd ../${path.basename(root)}-agent-bus && agent-bus up`,
    );
  }

  const session = opt(args, "--session") ?? `agents-${path.basename(root).replace(/[^A-Za-z0-9_-]/g, "_")}`;
  const tmuxBin = resolveBin("tmux");
  const tmux = new Tmux(null, tmuxBin);
  if (tmux.hasSession(session)) {
    console.log(`Session '${session}' is already running; attaching.`);
    if (!flag(args, "--no-attach")) attach(tmuxBin, session);
    return;
  }

  const db = openDb(dir);
  const node = process.execPath;
  const maxWorkers = intOpt(args, "--max-workers", 3);
  const maxRounds = intOpt(args, "--max-rounds", 3);
  const safe = isSafeMode(args);
  const checkCmd = (opt(args, "--check") ?? process.env.AGENT_BUS_CHECK_CMD ?? "").trim();
  const checkTimeoutSec = Number(process.env.AGENT_BUS_CHECK_TIMEOUT_SEC ?? DEFAULT_CHECK_TIMEOUT_SEC);
  if (!Number.isInteger(checkTimeoutSec) || checkTimeoutSec <= 0) {
    throw new Error("AGENT_BUS_CHECK_TIMEOUT_SEC must be a positive integer (seconds).");
  }
  const meta: Record<string, string> = {
    root,
    main_branch: branch,
    max_workers: String(maxWorkers),
    max_rounds: String(maxRounds),
    node,
    cli: CLI_ENTRY,
    tmux_bin: tmuxBin,
    codex_bin: codexBin,
    codex_args: process.env.AGENT_BUS_CODEX_ARGS ?? (safe ? SAFE_CODEX_ARGS : BYPASS_CODEX_ARGS),
    codex_trust: process.env.AGENT_BUS_CODEX_TRUST ?? "1",
    codex_steer: process.env.AGENT_BUS_CODEX_STEER ?? "1",
    path_env: process.env.PATH ?? "",
    session,
    permission_mode: safe ? "safe" : "bypass",
    check_cmd: checkCmd,
    check_timeout_sec: String(checkTimeoutSec),
  };
  for (const [k, v] of Object.entries(meta)) setMeta(db, k, v);

  // Everything Claude needs is passed through CLI flags; the user's own config files are never touched.
  fs.writeFileSync(p.leadPrompt, leadPrompt({ maxWorkers, maxRounds, mainBranch: branch, checkCmd }));
  writeJson(p.mcpConfig, {
    mcpServers: {
      "agent-bus": { type: "stdio", command: node, args: [CLI_ENTRY, "mcp"], env: { AGENT_NAME: "lead", AGENT_BUS_DIR: dir } },
    },
  });
  const hookCmd = (kind: string) => `AGENT_BUS_DIR=${shq(dir)} ${shq(node)} ${shq(CLI_ENTRY)} hook ${kind}`;
  writeJson(p.claudeSettings, {
    hooks: {
      Stop: [{ hooks: [{ type: "command", command: hookCmd("claude-stop") }] }],
      UserPromptSubmit: [{ hooks: [{ type: "command", command: hookCmd("claude-busy") }] }],
    },
    permissions: { allow: ["mcp__agent-bus"] },
  });

  const claudeArgs = [safe ? "" : BYPASS_CLAUDE_ARGS, process.env.AGENT_BUS_CLAUDE_ARGS ?? ""].filter(Boolean).join(" ");
  const leadScript = `#!/usr/bin/env bash
# Generated by agent-bus: Claude lead
cd ${shq(root)}
export AGENT_BUS_DIR=${shq(dir)}
export MCP_TOOL_TIMEOUT="\${MCP_TOOL_TIMEOUT:-1800000}"
${shq(node)} ${shq(CLI_ENTRY)} register-lead --pane "$TMUX_PANE"
${shq(claudeBin)} ${claudeArgs} \\
  --mcp-config ${shq(p.mcpConfig)} \\
  --settings ${shq(p.claudeSettings)} \\
  --append-system-prompt "$(cat ${shq(p.leadPrompt)})"
status=$?
${shq(node)} ${shq(CLI_ENTRY)} mark-stopped lead >/dev/null 2>&1
echo
echo "[agent-bus] Claude lead exited (exit $status)."
echo "[agent-bus] Restart it here: bash .agent-bus/run/lead.sh   (or close everything: agent-bus down)"
exec "\${SHELL:-bash}"
`;
  const leadFile = path.join(p.run, "lead.sh");
  fs.writeFileSync(leadFile, leadScript, { mode: 0o755 });

  tmux.must(["new-session", "-d", "-s", session, "-x", "240", "-y", "60", "-c", root, `bash ${shq(leadFile)}`]);
  // Saved so that processes without $TMUX (MCP servers under Codex, hooks) reach the same tmux server.
  const socket = tmux.must(["display-message", "-p", "-t", `=${session}:`, "#{socket_path}"]).trim();
  setMeta(db, "tmux_socket", socket);
  const t = new Tmux(socket, tmuxBin);
  t.run(["set-option", "-t", session, "mouse", "on"]);
  t.run(["set-option", "-w", "-t", session, "pane-border-status", "top"]);
  t.run(["set-option", "-w", "-t", session, "pane-border-format", " #{?@agent,#{@agent},#{pane_current_command}} "]);

  console.log(`✔ Opened tmux session '${session}'. The left pane is the Claude lead: type your request there.`);
  if (!safe) {
    console.log(`⚠ Agents run without permission prompts or sandbox (${BYPASS_CLAUDE_ARGS}, ${BYPASS_CODEX_ARGS}).`);
    console.log(`  Use \`agent-bus up --safe\` to keep Codex sandboxed and Claude asking for permission.`);
  }
  console.log(`  Codex workers appear on the right when the lead delegates work. Quit with: agent-bus down`);
  if (!flag(args, "--no-attach")) attach(tmuxBin, session);
}
