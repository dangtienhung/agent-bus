#!/usr/bin/env bash
# Try agent-bus on a small sample project, with real Claude Code and Codex.
#
#   npm run demo                      # sample repo in ~/agent-bus-demo, then opens the tmux session
#   npm run demo -- ~/somewhere       # another location
#   npm run demo -- --reset           # throw the sample repo away and start again
#   npm run demo -- --safe            # any other flag is passed to `agent-bus up`
#
# The agents run inside the sample repo only. Nothing is pushed anywhere.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dir="$HOME/agent-bus-demo"
reset=0
up_args=()
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
  a="${args[$i]}"
  case "$a" in
    --reset) reset=1 ;;
    -h | --help) sed -n '2,9p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; exit 0 ;;
    # Flags of `agent-bus up` that take a value: keep the value with the flag.
    --max-workers | --max-rounds | --session | --check) up_args+=("$a" "${args[$((i + 1))]:-}"); i=$((i + 1)) ;;
    -*) up_args+=("$a") ;;
    *) dir="$a" ;;
  esac
done
has_arg() { local x; for x in ${up_args[@]+"${up_args[@]}"}; do [[ "$x" == "$1" ]] && return 0; done; return 1; }
has_arg --check || up_args+=(--check "npm test")
has_arg --max-workers || up_args+=(--max-workers 2)

say() { printf '\033[1m%s\033[0m\n' "$*"; }
die() { printf '\033[31m✘ %s\033[0m\n' "$*" >&2; exit 1; }

# ── Requirements
say "▶ Checking requirements"
command -v node >/dev/null || die "Node.js is not installed (need 22 or later)."
major="$(node -p 'process.versions.node.split(".")[0]')"
((major >= 22)) || die "Node.js $(node --version) is too old: the sample project needs 22 or later."
command -v cargo >/dev/null || die "Rust is not installed. Install the Rust toolchain from https://rustup.rs/."
command -v git >/dev/null || die "git is not installed."
command -v tmux >/dev/null || die "tmux is not installed (macOS: brew install tmux, Debian/Ubuntu: apt install tmux)."

# `claude` is often a shell alias or function, which agent-bus cannot run: find the real binary.
if [[ -z "${AGENT_BUS_CLAUDE_BIN:-}" ]]; then
  claude_bin="$(command -v claude 2>/dev/null || true)"
  if [[ -z "$claude_bin" || "$claude_bin" != /* ]]; then
    claude_bin="$(zsh -ic 'whence -p claude' 2>/dev/null | tail -1 || true)"
  fi
  if [[ -z "$claude_bin" || ! -x "$claude_bin" ]]; then
    for c in "$HOME/.local/bin/claude" "$HOME/.claude/local/claude" /opt/homebrew/bin/claude /usr/local/bin/claude; do
      [[ -x "$c" ]] && { claude_bin="$c"; break; }
    done
  fi
  [[ -n "$claude_bin" && -x "$claude_bin" ]] ||
    die "Claude Code CLI not found. Install it, or set AGENT_BUS_CLAUDE_BIN=/path/to/claude."
  export AGENT_BUS_CLAUDE_BIN="$claude_bin"
fi
if [[ -z "${AGENT_BUS_CODEX_BIN:-}" ]]; then
  command -v codex >/dev/null || die "Codex CLI not found. Install Codex, then codex login (or set AGENT_BUS_CODEX_BIN)."
fi
echo "  node $(node --version), $(git --version), $(tmux -V)"
echo "  claude: $AGENT_BUS_CLAUDE_BIN"
echo "  codex:  ${AGENT_BUS_CODEX_BIN:-$(command -v codex)}"

# ── Build agent-bus
say "▶ Building agent-bus"
cd "$here"
cargo build --release
cli="$here/target/release/agent-bus"

# ── Sample repo
marker=".git/agent-bus-demo"
if [[ -e "$dir" && ! -e "$dir/$marker" ]] && [[ -n "$(ls -A "$dir" 2>/dev/null)" ]]; then
  die "$dir exists and is not an agent-bus demo. Pass another folder: npm run demo -- /path/to/new/folder"
fi
if ((reset)) && [[ -e "$dir/$marker" ]]; then
  say "▶ Removing the old sample repo"
  (cd "$dir" && "$cli" down --remove-worktrees >/dev/null 2>&1) || true
  rm -rf "$dir"
fi

if [[ ! -e "$dir/$marker" ]]; then
  say "▶ Creating the sample repo in $dir"
  mkdir -p "$dir/src" "$dir/test"
  cd "$dir"
  cat >package.json <<'EOF'
{
  "name": "agent-bus-demo",
  "private": true,
  "type": "module",
  "scripts": { "test": "node --test \"test/**/*.test.js\"" }
}
EOF
  cat >README.md <<'EOF'
# agent-bus demo

A tiny project for trying agent-bus. No dependencies: `npm test` runs Node's built-in test runner.

- `src/math.js`: arithmetic helpers
- `src/strings.js`: string helpers
EOF
  cat >src/math.js <<'EOF'
export const add = (a, b) => a + b;
export const sub = (a, b) => a - b;
EOF
  cat >src/strings.js <<'EOF'
export const capitalize = (s) => s.charAt(0).toUpperCase() + s.slice(1);
EOF
  cat >test/math.test.js <<'EOF'
import { test } from "node:test";
import assert from "node:assert/strict";
import { add, sub } from "../src/math.js";

test("add", () => assert.equal(add(2, 3), 5));
test("sub", () => assert.equal(sub(5, 3), 2));
EOF
  cat >test/strings.test.js <<'EOF'
import { test } from "node:test";
import assert from "node:assert/strict";
import { capitalize } from "../src/strings.js";

test("capitalize", () => assert.equal(capitalize("hello"), "Hello"));
EOF
  printf 'node_modules/\n' >.gitignore
  git init -q -b main
  git add -A
  git -c user.name="${GIT_AUTHOR_NAME:-agent-bus demo}" -c user.email="${GIT_AUTHOR_EMAIL:-demo@agent-bus.local}" \
    commit -q -m "Sample project"
  touch "$marker"
fi
cd "$dir"

# ── Start
say "▶ Starting agent-bus in $dir"
cat <<'EOF'

  The tmux session opens next. Claude (the lead) is on the left; Codex workers appear on the right.
  - The first time, Claude may ask you to trust the folder and to accept --dangerously-skip-permissions.
  - Then type a request into the lead pane, for example:

      Add mul(a, b) and div(a, b) to src/math.js (div throws on division by zero) and
      slugify(s) to src/strings.js, each with tests. Split the work between 2 workers.

  - Before each merge, `npm test` runs in the worker's worktree (--check).
  - Watch from another terminal:  cd DIR && CLI status
  - Detach: Ctrl-b d.  Stop everything: cd DIR && CLI down --remove-worktrees
  - Start over: npm run demo -- --reset

EOF
echo "  (DIR = $dir, CLI = $cli)"
echo
exec "$cli" up "${up_args[@]}"
