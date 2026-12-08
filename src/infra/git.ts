import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { must, run } from "./shell.js";

export function gitRoot(cwd: string): string {
  return must("git", ["rev-parse", "--show-toplevel"], { cwd }).trim();
}

export function head(cwd: string): string {
  return must("git", ["rev-parse", "HEAD"], { cwd }).trim();
}

export function hasCommits(cwd: string): boolean {
  return run("git", ["rev-parse", "--verify", "HEAD"], { cwd }).ok;
}

export function currentBranch(cwd: string): string | null {
  const r = run("git", ["symbolic-ref", "--quiet", "--short", "HEAD"], { cwd });
  return r.ok ? r.stdout.trim() : null;
}

export function branchExists(root: string, branch: string): boolean {
  return run("git", ["show-ref", "--verify", "--quiet", `refs/heads/${branch}`], { cwd: root }).ok;
}

/** Whether `branch` is fully merged into the commit checked out at `root`. */
export function isMergedIntoHead(root: string, branch: string): boolean {
  return run("git", ["merge-base", "--is-ancestor", branch, "HEAD"], { cwd: root }).ok;
}

/** Delete a branch only if it is fully merged (`git branch -d`). */
export function deleteMergedBranch(root: string, branch: string): boolean {
  return run("git", ["branch", "-d", branch], { cwd: root }).ok;
}

/** Add `entry` to the repo's `.git/info/exclude` (local ignore, never committed). */
export function excludeLocally(root: string, entry: string): void {
  const rel = must("git", ["rev-parse", "--git-path", "info/exclude"], { cwd: root }).trim();
  const file = path.isAbsolute(rel) ? rel : path.join(root, rel);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const cur = fs.existsSync(file) ? fs.readFileSync(file, "utf8") : "";
  if (!cur.split("\n").includes(entry)) {
    fs.appendFileSync(file, `${cur.endsWith("\n") || cur === "" ? "" : "\n"}${entry}\n`);
  }
}

export function addWorktree(root: string, dir: string, branch: string, base: string): void {
  must("git", ["worktree", "add", "-b", branch, dir, base], { cwd: root });
}

export function removeWorktree(root: string, dir: string): void {
  if (fs.existsSync(dir)) run("git", ["worktree", "remove", "--force", dir], { cwd: root });
  run("git", ["worktree", "prune"], { cwd: root });
}

export function isClean(dir: string): boolean {
  return must("git", ["status", "--porcelain"], { cwd: dir }).trim() === "";
}

/** Hard-reset a worktree to `commit`. Callers must check it is clean first. */
export function resetTo(dir: string, commit: string): void {
  must("git", ["reset", "--hard", commit], { cwd: dir });
}

/** Throw away every change in a worktree, untracked files included, and move it to `commit`. */
export function discardChanges(dir: string, commit: string): void {
  must("git", ["reset", "--hard", commit], { cwd: dir });
  must("git", ["clean", "-fd"], { cwd: dir });
}

/**
 * Snapshot the whole worktree (tracked changes and new, non-ignored files) as a git tree object, and
 * return its hash. Works on a temporary copy of the index, so the worker's own index and files are
 * left untouched. The tree is unreachable and survives until `git gc` prunes it (2 weeks by default).
 */
export function snapshotTree(dir: string): string {
  const rel = must("git", ["rev-parse", "--git-path", "index"], { cwd: dir }).trim();
  const realIndex = path.resolve(dir, rel);
  const tmpIndex = path.join(os.tmpdir(), `agent-bus-index-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2)}`);
  const env = { GIT_INDEX_FILE: tmpIndex };
  try {
    // Starting from a copy of the real index keeps git's stat cache, so unchanged files are not re-hashed.
    if (fs.existsSync(realIndex)) fs.copyFileSync(realIndex, tmpIndex);
    else must("git", ["read-tree", "HEAD"], { cwd: dir, env });
    must("git", ["add", "-A"], { cwd: dir, env });
    return must("git", ["write-tree"], { cwd: dir, env }).trim();
  } finally {
    fs.rmSync(tmpIndex, { force: true });
  }
}

/** Whether an object (commit or tree) still exists, e.g. a snapshot that `git gc` may have pruned. */
export function objectExists(dir: string, rev: string): boolean {
  return run("git", ["cat-file", "-e", rev], { cwd: dir }).ok;
}

export interface TreeDiff {
  /** `git diff --stat` output for the whole change (not limited by `files`). */
  stat: string;
  /** Every changed path. */
  files: string[];
  /** Patch text, limited to `files` when given, cut at `maxChars`. */
  diff: string;
  /** Length of the patch before it was cut. */
  totalChars: number;
  truncated: boolean;
}

/**
 * Diff between two tree-ish objects (a commit or a snapshot tree). Paths in `only` are taken literally
 * (no globs). Callers decide whether to show the patch or just the stat.
 */
export function treeDiff(dir: string, from: string, to: string, maxChars: number, only?: string[]): TreeDiff {
  const git = (args: string[]) => must("git", ["--literal-pathspecs", ...args], { cwd: dir });
  const stat = git(["diff", "--stat=120", from, to]);
  const files = git(["diff", "--name-only", from, to]).split("\n").filter(Boolean);
  const full = git(["diff", from, to, ...(only?.length ? ["--", ...only] : [])]);
  const truncated = full.length > maxChars;
  return { stat, files, diff: truncated ? full.slice(0, maxChars) : full, totalChars: full.length, truncated };
}

/** Fallback identity for repos (e.g. CI) that have no user.email configured. */
function identityArgs(cwd: string): string[] {
  const email = run("git", ["config", "user.email"], { cwd });
  return email.ok && email.stdout.trim() ? [] : ["-c", "user.name=agent-bus", "-c", "user.email=agent-bus@localhost"];
}

/** Commit every change in the worktree. Returns false when there is nothing to commit. */
export function commitAll(dir: string, message: string): boolean {
  must("git", ["add", "-A"], { cwd: dir });
  if (run("git", ["diff", "--cached", "--quiet"], { cwd: dir }).ok) return false;
  must("git", [...identityArgs(dir), "commit", "-m", message], { cwd: dir });
  return true;
}

export interface MergeResult {
  ok: boolean;
  detail: string;
}

/** Merge a worker branch into the branch checked out at `root`. On conflict, abort the merge. */
export function mergeBranch(root: string, branch: string, message: string): MergeResult {
  const r = run("git", [...identityArgs(root), "merge", "--no-ff", "-m", message, branch], { cwd: root });
  if (r.ok) return { ok: true, detail: r.stdout.trim() };
  const conflicts = run("git", ["diff", "--name-only", "--diff-filter=U"], { cwd: root }).stdout.trim();
  run("git", ["merge", "--abort"], { cwd: root });
  return {
    ok: false,
    detail: `Merge failed and was aborted.\n${conflicts ? `Conflicting files:\n${conflicts}\n` : ""}${r.stderr.trim() || r.stdout.trim()}`,
  };
}
