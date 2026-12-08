import fs from "node:fs";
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

/** Mark untracked files as intent-to-add so that `git diff` shows them. */
function intentToAddUntracked(dir: string): void {
  const out = must("git", ["ls-files", "--others", "--exclude-standard", "-z"], { cwd: dir });
  const files = out.split("\0").filter(Boolean);
  if (files.length) run("git", ["add", "--intent-to-add", "--", ...files], { cwd: dir });
}

export interface DiffResult {
  stat: string;
  diff: string;
  truncated: boolean;
  files: string[];
}

/** Diff of a worktree (uncommitted changes and new files included) against the task's base commit. */
export function worktreeDiff(dir: string, base: string, maxChars: number): DiffResult {
  intentToAddUntracked(dir);
  const stat = must("git", ["diff", "--stat", base], { cwd: dir });
  const files = must("git", ["diff", "--name-only", base], { cwd: dir }).split("\n").filter(Boolean);
  const full = must("git", ["diff", base], { cwd: dir });
  const truncated = full.length > maxChars;
  return { stat, files, diff: truncated ? full.slice(0, maxChars) : full, truncated };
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
