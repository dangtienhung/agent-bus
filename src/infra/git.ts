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

/** Paths with uncommitted changes (`git status --porcelain`), untracked files included. */
export function uncommitted(dir: string): string[] {
  return must("git", ["status", "--porcelain"], { cwd: dir }).split("\n").filter(Boolean);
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

export function revParse(cwd: string, rev: string): string {
  return must("git", ["rev-parse", "--verify", `${rev}^{commit}`], { cwd }).trim();
}

export interface MergePreview {
  clean: boolean;
  /** Paths that would conflict. */
  conflicts: string[];
  /** The merged tree; conflicting files contain conflict markers. */
  tree: string;
  /** The throwaway commit wrapping the snapshot (named in conflict markers). */
  commit: string;
}

/**
 * Three-way merge of `tree` (changes made on top of commit `base`) into commit `target`, computed in
 * the object store only: no worktree, index or ref changes. Returns null when git is too old for
 * `merge-tree --write-tree` (git < 2.38).
 */
export function mergePreview(dir: string, base: string, target: string, tree: string): MergePreview | null {
  // merge-tree takes commits: wrap the snapshot in a throwaway (unreachable) commit on top of base.
  const commit = must("git", [...identityArgs(dir), "commit-tree", tree, "-p", base, "-m", "agent-bus snapshot"], { cwd: dir }).trim();
  const r = run("git", ["merge-tree", "--write-tree", "--name-only", "--no-messages", target, commit], { cwd: dir });
  if (r.code !== 0 && r.code !== 1) return null;
  const [merged = "", ...rest] = r.stdout.split("\n");
  return { clean: r.code === 0, conflicts: rest.filter(Boolean), tree: merged.trim(), commit };
}

/**
 * Move a worktree's uncommitted changes onto commit `target`: snapshot them, merge them into
 * `target`, hard-reset the worktree (and its branch) to `target`, and write the merged files back as
 * uncommitted changes. Conflicting files keep conflict markers for the worker to resolve.
 * `base` must be the commit the changes were made on. Returns the conflicting paths.
 */
export function moveChangesOnto(dir: string, base: string, target: string, targetLabel = target): string[] {
  target = revParse(dir, target);
  const snapshot = snapshotTree(dir);
  const m = mergePreview(dir, base, target, snapshot);
  if (!m) throw new Error("Moving changes needs git 2.38 or later (git merge-tree --write-tree).");
  must("git", ["reset", "-q", "--hard", target], { cwd: dir });
  // Index and files become the merged tree (untracked files in the way are overwritten: they are in it)...
  must("git", ["read-tree", "-u", "--reset", m.tree], { cwd: dir });
  // ...then the index goes back to HEAD, so the work shows as uncommitted changes again.
  must("git", ["reset", "-q"], { cwd: dir });
  // Markers name the merged commits by hash; name them so the worker knows which side is which.
  const label = new RegExp(`^(<<<<<<<|>>>>>>>) (${target}|${m.commit})`, "gm");
  for (const rel of m.conflicts) {
    const file = path.join(dir, rel);
    if (!fs.existsSync(file) || !fs.statSync(file).isFile()) continue;
    const before = fs.readFileSync(file, "utf8");
    const after = before.replace(label, (_, mark: string, rev: string) => `${mark} ${rev === target ? targetLabel : "your changes"}`);
    if (after !== before) fs.writeFileSync(file, after);
  }
  return m.conflicts;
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
