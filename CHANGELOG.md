# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed

- All user-facing text, comments and docs are now in English.
- Source split into `commands/`, `core/`, `mcp/`, `hooks/`, `prompts/` and `infra/`.
- Requires Node.js ≥ 22 (needed by `better-sqlite3` 13).

### Added

- `agent-bus --version`.
- `--max-workers` and `--max-rounds` reject values that are not positive integers.

## [0.1.0]

### Added

- First MVP: Claude Code lead, Codex CLI workers in tmux panes and git worktrees, SQLite-backed MCP bus, review rounds, merge on approval.
