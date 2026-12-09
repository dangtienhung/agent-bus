# Contributing to agent-bus

Thanks for taking the time to contribute. Bug reports, fixes and ideas are all welcome.

## Development setup

You need the Rust toolchain with Clippy, Node.js ≥ 22 for acceptance tests, `git` and `tmux`. Claude Code and Codex are **not** needed to run the tests.

```bash
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
npm install
npm run test:e2e      # release build, then the end-to-end test
```

To try your build against a real project, run `cargo install --path .`, then `agent-bus up` inside any git repo. The generated scripts point at the absolute path of the binary you started, so rebuild or reinstall after a change and restart agents to use the new build.

## Tests

`cargo test` runs tests beside the Rust implementation, covering helpers, database migrations, git snapshots, generated commands and MCP cancellation. Filter a test by name with `cargo test notices`.

`test/e2e.mjs` is a single sequential scenario. It starts a private tmux server, creates a throwaway git repo, replaces Claude and Codex with fake scripts that echo what is typed into their pane, and plays both agents through real MCP clients.

- The test asserts on exact strings: tool results, and the `[agent-bus] ...` notices typed into panes. If you change that wording, update the test in the same change.
- `REAL_CODEX=$(command -v codex) npm run test:e2e` also checks that a real Codex CLI accepts the `-c` overrides agent-bus generates.
- New behaviour should come with a new step in the scenario.

## Code layout

See [docs/architecture.md](docs/architecture.md). In short: `commands/`, `mcp/` and `hooks/` depend on `core/`, which depends on `infra/`. Keep that direction.

Conventions:

- Use the standard Rust module layout and keep Clippy clean. Use `cargo fmt` for Rust formatting.
- Each agent runs its own process. Anything another agent must see goes through SQLite, never through module state.
- Hooks must never make an agent's session fail: catch, log to `.agent-bus/logs/hooks.log`, exit 0.
- Text an agent reads (prompts, tool descriptions, `[agent-bus]` notices) is part of the behaviour: change it deliberately.
- Adding a database column: put it in `SCHEMA` and append it to `COLUMNS_ADDED` in `src/core/db.rs`, so existing `bus.db` files get it too.
- What the lead reads costs tokens. Keep tool results short, and prefer letting the lead ask for more (as `get_task_diff` does with `files`) over sending everything up front.

## Pull requests

1. Open an issue first for larger changes, so we can agree on the approach.
2. Keep each pull request focused on one change.
3. Make sure `cargo build`, `cargo test`, `cargo clippy --all-targets -- -D warnings` and `npm run test:e2e` pass.
4. Add an entry under `Unreleased` in [CHANGELOG.md](CHANGELOG.md) for anything users will notice.

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
