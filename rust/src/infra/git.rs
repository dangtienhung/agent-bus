#![allow(dead_code, unused_variables)]

use std::path::Path;

pub struct TreeDiff {
    pub stat: String,
    pub files: Vec<String>,
    pub diff: String,
    pub total_chars: usize,
    pub truncated: bool,
}
pub struct MergePreview {
    pub clean: bool,
    pub conflicts: Vec<String>,
    pub tree: String,
    pub commit: String,
}
pub struct MergeResult {
    pub ok: bool,
    pub detail: String,
}

pub fn git_root(cwd: &Path) -> anyhow::Result<String> {
    todo!("Task 2")
}
pub fn head(cwd: &Path) -> anyhow::Result<String> {
    todo!("Task 2")
}
pub fn has_commits(cwd: &Path) -> bool {
    todo!("Task 2")
}
pub fn current_branch(cwd: &Path) -> Option<String> {
    todo!("Task 2")
}
pub fn branch_exists(root: &Path, branch: &str) -> bool {
    todo!("Task 2")
}
pub fn is_merged_into_head(root: &Path, branch: &str) -> bool {
    todo!("Task 2")
}
pub fn delete_merged_branch(root: &Path, branch: &str) -> bool {
    todo!("Task 2")
}
pub fn exclude_locally(root: &Path, entry: &str) -> anyhow::Result<()> {
    todo!("Task 2")
}
pub fn add_worktree(root: &Path, dir: &Path, branch: &str, base: &str) -> anyhow::Result<()> {
    todo!("Task 2")
}
pub fn remove_worktree(root: &Path, dir: &Path) {
    todo!("Task 2")
}
pub fn uncommitted(dir: &Path) -> Vec<String> {
    todo!("Task 2")
}
pub fn is_clean(dir: &Path) -> bool {
    todo!("Task 2")
}
pub fn reset_to(dir: &Path, commit: &str) -> anyhow::Result<()> {
    todo!("Task 2")
}
pub fn discard_changes(dir: &Path, commit: &str) -> anyhow::Result<()> {
    todo!("Task 2")
}
/// git add -A + write-tree on a temporary copy of the index (GIT_INDEX_FILE). Never touches the real index.
pub fn snapshot_tree(dir: &Path) -> anyhow::Result<String> {
    todo!("Task 2")
}
pub fn object_exists(dir: &Path, rev: &str) -> bool {
    todo!("Task 2")
}
pub fn tree_diff(
    dir: &Path,
    from: &str,
    to: &str,
    max_chars: usize,
    only: Option<&[String]>,
) -> anyhow::Result<TreeDiff> {
    todo!("Task 2")
}
pub fn rev_parse(cwd: &Path, rev: &str) -> anyhow::Result<String> {
    todo!("Task 2")
}
pub fn merge_preview(
    dir: &Path,
    base: &str,
    target: &str,
    tree: &str,
) -> anyhow::Result<Option<MergePreview>> {
    todo!("Task 2")
}
pub fn move_changes_onto(
    dir: &Path,
    base: &str,
    target: &str,
    target_label: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    todo!("Task 2")
}
pub fn commit_all(dir: &Path, message: &str) -> anyhow::Result<bool> {
    todo!("Task 2")
}
pub fn merge_branch(root: &Path, branch: &str, message: &str) -> MergeResult {
    todo!("Task 2")
}
