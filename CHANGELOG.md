# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed

- **Agents run without permission prompts by default:** Claude with `--dangerously-skip-permissions`, Codex with `--dangerously-bypass-approvals-and-sandbox`. Use `agent-bus up --safe` (or `AGENT_BUS_SAFE_MODE=1`) for the previous behaviour.
- `wait_for_tasks` only returns on new events. Previously a task waiting for review made every later call return at once, so the lead could not wait for its other tasks.
- `stop_worker` cancels the worker's open task, so `wait_for_tasks` no longer keeps reporting it.
- All user-facing text, comments and docs are now in English.
- Source split into `commands/`, `core/`, `mcp/`, `hooks/`, `prompts/` and `infra/`.
- Requires Node.js ≥ 22 (needed by `better-sqlite3` 13).

### Added

- `cancel_task` lead tool: frees the worker, discards its uncommitted changes and tells it to stop.
- The lead is told (once) when a worker exits or its pane disappears mid-task.
- Unit tests (`npm run test:unit`).
- `agent-bus --version`.
- `--max-workers` and `--max-rounds` reject values that are not positive integers.

### Fixed

- `approve_task` refuses to merge when the main repo is no longer on the branch `agent-bus up` started on.
- `delegate_task` cleans up the new worktree, branch and task when the worker's pane cannot be opened.

## [0.1.0]

### Added

- First MVP: Claude Code lead, Codex CLI workers in tmux panes and git worktrees, SQLite-backed MCP bus, review rounds, merge on approval.
