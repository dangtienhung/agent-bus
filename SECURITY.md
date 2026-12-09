# Security policy

## What agent-bus runs on your machine

agent-bus starts AI coding agents that read and write files and run commands in your repository, unattended. Before using it, be aware that:

- **By default, no agent asks for permission.** The Claude lead runs with `--dangerously-skip-permissions`, and Codex workers run with `--dangerously-bypass-approvals-and-sandbox`: no approvals, no sandbox, network allowed. Agents can run any command your user account can.
- `agent-bus up --safe` (or `AGENT_BUS_SAFE_MODE=1`) restores Claude's permission prompts and runs Codex with `-s workspace-write -a never`: Codex can only write inside its worktree and has no network.
- Approved work is committed and merged into the branch you were on when you ran `agent-bus up`. Nothing is pushed.

Use it on a machine and repository you are willing to let the agents change, preferably a disposable VM or container, and review what agents merge before you push it.

## Reporting a vulnerability

Please do not open a public issue for security problems. Use GitHub's private vulnerability reporting ("Report a vulnerability" under the repository's **Security** tab) and include:

- what an attacker can do, and under which conditions;
- steps to reproduce;
- the agent-bus, Claude Code and Codex versions involved (and the Rust toolchain version for source builds).

You should get a first answer within a week.
