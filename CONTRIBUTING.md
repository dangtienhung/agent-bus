# Contributing to agent-bus

Thanks for taking the time to contribute. Bug reports, fixes and ideas are all welcome.

## Development setup

You need Node.js ≥ 22, `git` and `tmux`. Claude Code and Codex are **not** needed to run the tests.

```bash
npm install
npm run build        # compile src/ to dist/
npm run typecheck    # type-check only
npm test             # build, then run unit tests and the end-to-end test
npm run test:unit    # unit tests only (after a build)
```

To try your build against a real project, run `npm link` once, then `agent-bus up` inside any git repo. The generated scripts point at your local `dist/cli.js`, so rebuild after every change; agents that are already running keep the old code until they restart.

## Tests

`test/unit.test.mjs` uses `node:test` for pure helpers (notice wording, argument parsing, shell and TOML quoting). It imports from `dist/`, so build first.

`test/e2e.mjs` is a single sequential scenario. It starts a private tmux server, creates a throwaway git repo, replaces Claude and Codex with fake scripts that echo what is typed into their pane, and plays both agents through real MCP clients.

- The test asserts on exact strings: tool results, and the `[agent-bus] ...` notices typed into panes. If you change that wording, update the test in the same change.
- `REAL_CODEX=$(command -v codex) npm test` also checks that a real Codex CLI accepts the `-c` overrides agent-bus generates.
- New behaviour should come with a new step in the scenario.

## Code layout

See [docs/architecture.md](docs/architecture.md). In short: `commands/`, `mcp/` and `hooks/` depend on `core/`, which depends on `infra/`. Keep that direction.

Conventions:

- ES modules with `NodeNext` resolution: relative imports end in `.js`.
- Each agent runs its own process. Anything another agent must see goes through SQLite, never through module state.
- Hooks must never make an agent's session fail: catch, log to `.agent-bus/logs/hooks.log`, exit 0.
- Text an agent reads (prompts, tool descriptions, `[agent-bus]` notices) is part of the behaviour: change it deliberately.
- Adding a database column: put it in `SCHEMA` and append it to `COLUMNS_ADDED` in `src/core/db.ts`, so existing `bus.db` files get it too.
- What the lead reads costs tokens. Keep tool results short, and prefer letting the lead ask for more (as `get_task_diff` does with `files`) over sending everything up front.

## Pull requests

1. Open an issue first for larger changes, so we can agree on the approach.
2. Keep each pull request focused on one change.
3. Make sure `npm run typecheck` and `npm test` pass.
4. Add an entry under `Unreleased` in [CHANGELOG.md](CHANGELOG.md) for anything users will notice.

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
