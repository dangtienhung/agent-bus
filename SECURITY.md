# Security policy

## What agent-bus runs on your machine

agent-bus starts AI coding agents that read and write files and run commands in your repository. Before using it, be aware that:

- Codex workers run with `-s workspace-write -a never` by default: they can write inside their worktree without asking, and have no network access. Changing `AGENT_BUS_CODEX_ARGS` changes that sandbox.
- The Claude lead runs with your normal Claude Code permissions, plus permission to call the `agent-bus` MCP tools without asking.
- Approved work is committed and merged into the branch you were on when you ran `agent-bus up`. Nothing is pushed.

Review what agents merge before you push it.

## Reporting a vulnerability

Please do not open a public issue for security problems. Use GitHub's private vulnerability reporting ("Report a vulnerability" under the repository's **Security** tab) and include:

- what an attacker can do, and under which conditions;
- steps to reproduce;
- the agent-bus, Node.js, Claude Code and Codex versions involved.

You should get a first answer within a week.
