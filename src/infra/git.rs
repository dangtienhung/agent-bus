use crate::infra::shell::{must, run, RunOptions};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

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
    Ok(must(
        "git",
        &["rev-parse", "--show-toplevel"],
        &RunOptions {
            cwd: Some(cwd),
            ..Default::default()
        },
    )?
    .trim()
    .to_owned())
}
pub fn head(cwd: &Path) -> anyhow::Result<String> {
    Ok(must(
        "git",
        &["rev-parse", "HEAD"],
        &RunOptions {
            cwd: Some(cwd),
            ..Default::default()
        },
    )?
    .trim()
    .to_owned())
}
pub fn has_commits(cwd: &Path) -> bool {
    run(
        "git",
        &["rev-parse", "--verify", "HEAD"],
        &RunOptions {
            cwd: Some(cwd),
            ..Default::default()
        },
    )
    .ok
}
pub fn current_branch(cwd: &Path) -> Option<String> {
    let r = run(
        "git",
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        &RunOptions {
            cwd: Some(cwd),
            ..Default::default()
        },
    );
    r.ok.then(|| r.stdout.trim().to_owned())
}
pub fn branch_exists(root: &Path, branch: &str) -> bool {
    run(
        "git",
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
        &RunOptions {
            cwd: Some(root),
            ..Default::default()
        },
    )
    .ok
}
pub fn is_merged_into_head(root: &Path, branch: &str) -> bool {
    run(
        "git",
        &["merge-base", "--is-ancestor", branch, "HEAD"],
        &RunOptions {
            cwd: Some(root),
            ..Default::default()
        },
    )
    .ok
}
pub fn delete_merged_branch(root: &Path, branch: &str) -> bool {
    run(
        "git",
        &["branch", "-d", branch],
        &RunOptions {
            cwd: Some(root),
            ..Default::default()
        },
    )
    .ok
}
pub fn exclude_locally(root: &Path, entry: &str) -> anyhow::Result<()> {
    let rel = must(
        "git",
        &["rev-parse", "--git-path", "info/exclude"],
        &RunOptions {
            cwd: Some(root),
            ..Default::default()
        },
    )?;
    let file = root.join(rel.trim());
    fs::create_dir_all(file.parent().expect("exclude has a parent"))?;
    let current = if file.exists() {
        fs::read_to_string(&file)?
    } else {
        String::new()
    };
    if !current.split('\n').any(|line| line == entry) {
        let mut out = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)?;
        let separator = if current.is_empty() || current.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        writeln!(out, "{separator}{entry}")?;
    }
    Ok(())
}
pub fn add_worktree(root: &Path, dir: &Path, branch: &str, base: &str) -> anyhow::Result<()> {
    must(
        "git",
        &[
            "worktree",
            "add",
            "-b",
            branch,
            &dir.to_string_lossy(),
            base,
        ],
        &RunOptions {
            cwd: Some(root),
            ..Default::default()
        },
    )?;
    Ok(())
}
pub fn remove_worktree(root: &Path, dir: &Path) {
    let opts = RunOptions {
        cwd: Some(root),
        ..Default::default()
    };
    if dir.exists() {
        run(
            "git",
            &["worktree", "remove", "--force", &dir.to_string_lossy()],
            &opts,
        );
    }
    run("git", &["worktree", "prune"], &opts);
}
pub fn uncommitted(dir: &Path) -> anyhow::Result<Vec<String>> {
    Ok(must(
        "git",
        &["status", "--porcelain"],
        &RunOptions {
            cwd: Some(dir),
            ..Default::default()
        },
    )?
    .split('\n')
    .filter(|line| !line.is_empty())
    .map(str::to_owned)
    .collect())
}
pub fn is_clean(dir: &Path) -> anyhow::Result<bool> {
    Ok(must(
        "git",
        &["status", "--porcelain"],
        &RunOptions {
            cwd: Some(dir),
            ..Default::default()
        },
    )?
    .trim()
    .is_empty())
}
pub fn reset_to(dir: &Path, commit: &str) -> anyhow::Result<()> {
    must(
        "git",
        &["reset", "--hard", commit],
        &RunOptions {
            cwd: Some(dir),
            ..Default::default()
        },
    )?;
    Ok(())
}
pub fn checkout(dir: &Path, target: &str, detached: bool) -> anyhow::Result<()> {
    let mut args = vec!["checkout"];
    if detached {
        args.push("--detach");
    }
    args.push(target);
    must(
        "git",
        &args,
        &RunOptions {
            cwd: Some(dir),
            ..Default::default()
        },
    )?;
    Ok(())
}

pub fn discard_review_changes(dir: &Path, commit: &str) -> anyhow::Result<()> {
    let opts = RunOptions {
        cwd: Some(dir),
        ..Default::default()
    };
    must("git", &["checkout", "--detach", "--force", commit], &opts)?;
    must("git", &["clean", "-fd"], &opts)?;
    Ok(())
}

pub fn review_commit(dir: &Path, tree: &str, parent: &str) -> anyhow::Result<String> {
    let mut args = identity_args(dir);
    args.extend([
        "commit-tree",
        tree,
        "-p",
        parent,
        "-m",
        "agent-bus review snapshot",
    ]);
    Ok(must(
        "git",
        &args,
        &RunOptions {
            cwd: Some(dir),
            ..Default::default()
        },
    )?
    .trim()
    .to_owned())
}

pub fn discard_changes(dir: &Path, commit: &str) -> anyhow::Result<()> {
    let opts = RunOptions {
        cwd: Some(dir),
        ..Default::default()
    };
    must("git", &["reset", "--hard", commit], &opts)?;
    must("git", &["clean", "-fd"], &opts)?;
    Ok(())
}
/// git add -A + write-tree on a temporary copy of the index (GIT_INDEX_FILE). Never touches the real index.
pub fn snapshot_tree(dir: &Path) -> anyhow::Result<String> {
    let rel = must(
        "git",
        &["rev-parse", "--git-path", "index"],
        &RunOptions {
            cwd: Some(dir),
            ..Default::default()
        },
    )?;
    let real_index = dir.join(rel.trim());
    // A temporary directory reserves the temporary index path without adding a runtime dependency.
    static NEXT_INDEX: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = std::env::temp_dir().join(format!(
        "agent-bus-index-{}-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
        NEXT_INDEX.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir(&temp)?;
    let index = temp.join("index");
    let opts = RunOptions {
        cwd: Some(dir),
        env: vec![(
            "GIT_INDEX_FILE".to_owned(),
            index.to_string_lossy().into_owned(),
        )],
        ..Default::default()
    };
    let result = (|| {
        if real_index.exists() {
            fs::copy(&real_index, &index)?;
        } else {
            must("git", &["read-tree", "HEAD"], &opts)?;
        }
        must("git", &["add", "-A"], &opts)?;
        Ok(must("git", &["write-tree"], &opts)?.trim().to_owned())
    })();
    fs::remove_dir_all(temp)?;
    result
}
pub fn object_exists(dir: &Path, rev: &str) -> bool {
    run(
        "git",
        &["cat-file", "-e", rev],
        &RunOptions {
            cwd: Some(dir),
            ..Default::default()
        },
    )
    .ok
}
pub fn changed_files(dir: &Path, from: &str, to: &str) -> anyhow::Result<Vec<String>> {
    Ok(must(
        "git",
        &["--literal-pathspecs", "diff", "--name-only", from, to],
        &RunOptions {
            cwd: Some(dir),
            ..Default::default()
        },
    )?
    .split('\n')
    .filter(|line| !line.is_empty())
    .map(str::to_owned)
    .collect())
}
pub fn tree_diff(
    dir: &Path,
    from: &str,
    to: &str,
    max_chars: usize,
    only: Option<&[String]>,
) -> anyhow::Result<TreeDiff> {
    let opts = RunOptions {
        cwd: Some(dir),
        ..Default::default()
    };
    let stat = must(
        "git",
        &["--literal-pathspecs", "diff", "--stat=120", from, to],
        &opts,
    )?;
    let files = changed_files(dir, from, to)?;
    let mut args = vec!["--literal-pathspecs", "diff", from, to];
    if let Some(only) = only.filter(|paths| !paths.is_empty()) {
        args.push("--");
        args.extend(only.iter().map(String::as_str));
    }
    let full = must("git", &args, &opts)?;
    // JS string lengths and slice offsets count UTF-16 code units.
    let total_chars = full.encode_utf16().count();
    let truncated = total_chars > max_chars;
    let diff = if truncated {
        String::from_utf16_lossy(&full.encode_utf16().take(max_chars).collect::<Vec<_>>())
    } else {
        full
    };
    Ok(TreeDiff {
        stat,
        files,
        diff,
        total_chars,
        truncated,
    })
}
pub fn tree_at(cwd: &Path, commit: &str) -> anyhow::Result<String> {
    Ok(must(
        "git",
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
        &RunOptions {
            cwd: Some(cwd),
            ..Default::default()
        },
    )?
    .trim()
    .to_owned())
}

pub fn rev_parse(cwd: &Path, rev: &str) -> anyhow::Result<String> {
    Ok(must(
        "git",
        &["rev-parse", "--verify", &format!("{rev}^{{commit}}")],
        &RunOptions {
            cwd: Some(cwd),
            ..Default::default()
        },
    )?
    .trim()
    .to_owned())
}
pub fn merge_preview(
    dir: &Path,
    base: &str,
    target: &str,
    tree: &str,
) -> anyhow::Result<Option<MergePreview>> {
    let opts = RunOptions {
        cwd: Some(dir),
        ..Default::default()
    };
    let mut args = identity_args(dir);
    args.extend(["commit-tree", tree, "-p", base, "-m", "agent-bus snapshot"]);
    let commit = must("git", &args, &opts)?.trim().to_owned();
    let r = run(
        "git",
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            target,
            &commit,
        ],
        &opts,
    );
    if r.code != 0 && r.code != 1 {
        return Ok(None);
    }
    let mut lines = r.stdout.split('\n');
    let tree = lines.next().unwrap_or("").trim().to_owned();
    let conflicts = lines
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    Ok(Some(MergePreview {
        clean: r.code == 0,
        conflicts,
        tree,
        commit,
    }))
}
pub fn move_changes_onto(
    dir: &Path,
    base: &str,
    target: &str,
    target_label: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    let target_label = target_label.unwrap_or(target);
    let target = rev_parse(dir, target)?;
    let snapshot = snapshot_tree(dir)?;
    let m = merge_preview(dir, base, &target, &snapshot)?.ok_or_else(|| {
        anyhow::anyhow!("Moving changes needs git 2.38 or later (git merge-tree --write-tree).")
    })?;
    let opts = RunOptions {
        cwd: Some(dir),
        ..Default::default()
    };
    must("git", &["reset", "-q", "--hard", &target], &opts)?;
    must("git", &["read-tree", "-u", "--reset", &m.tree], &opts)?;
    must("git", &["reset", "-q"], &opts)?;
    for rel in &m.conflicts {
        let file = dir.join(rel);
        if !file.exists() || !fs::metadata(&file)?.is_file() {
            continue;
        }
        // Bytes, not text: a conflicted file may be Latin-1 or binary, and by now the worktree
        // has already been reset, so an error here would leave the task's base out of date.
        let before = fs::read(&file)?;
        let mut after = Vec::with_capacity(before.len());
        for line in before.split_inclusive(|byte| *byte == b'\n') {
            let relabelled = ["<<<<<<<", ">>>>>>>"].iter().find_map(|mark| {
                [(&target, target_label), (&m.commit, "your changes")]
                    .iter()
                    .find_map(|(rev, label)| {
                        let rest = line.strip_prefix(format!("{mark} {rev}").as_bytes())?;
                        Some([format!("{mark} {label}").as_bytes(), rest].concat())
                    })
            });
            match relabelled {
                Some(relabelled) => after.extend(relabelled),
                None => after.extend(line),
            }
        }
        if after != before {
            fs::write(file, after)?;
        }
    }
    Ok(m.conflicts)
}
fn identity_args(cwd: &Path) -> Vec<&'static str> {
    let email = run(
        "git",
        &["config", "user.email"],
        &RunOptions {
            cwd: Some(cwd),
            ..Default::default()
        },
    );
    if email.ok && !email.stdout.trim().is_empty() {
        vec![]
    } else {
        vec![
            "-c",
            "user.name=agent-bus",
            "-c",
            "user.email=agent-bus@localhost",
        ]
    }
}
pub fn commit_all(dir: &Path, message: &str) -> anyhow::Result<bool> {
    let opts = RunOptions {
        cwd: Some(dir),
        ..Default::default()
    };
    must("git", &["add", "-A"], &opts)?;
    if run("git", &["diff", "--cached", "--quiet"], &opts).ok {
        return Ok(false);
    }
    let mut args = identity_args(dir);
    args.extend(["commit", "-m", message]);
    must("git", &args, &opts)?;
    Ok(true)
}
pub fn merge_branch(root: &Path, branch: &str, message: &str) -> MergeResult {
    let opts = RunOptions {
        cwd: Some(root),
        ..Default::default()
    };
    let mut args = identity_args(root);
    args.extend(["merge", "--no-ff", "-m", message, branch]);
    let r = run("git", &args, &opts);
    if r.ok {
        return MergeResult {
            ok: true,
            detail: r.stdout.trim().to_owned(),
        };
    }
    let conflicts = run("git", &["diff", "--name-only", "--diff-filter=U"], &opts).stdout;
    let conflicts = conflicts.trim();
    run("git", &["merge", "--abort"], &opts);
    let files = if conflicts.is_empty() {
        String::new()
    } else {
        format!("Conflicting files:\n{conflicts}\n")
    };
    let detail = if r.stderr.trim().is_empty() {
        r.stdout.trim()
    } else {
        r.stderr.trim()
    };
    MergeResult {
        ok: false,
        detail: format!("Merge failed and was aborted.\n{files}{detail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::shell::{must, RunOptions};
    use std::fs;

    fn git(dir: &Path, args: &[&str]) -> String {
        must(
            "git",
            args,
            &RunOptions {
                cwd: Some(dir),
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        git(dir.path(), &["config", "user.email", "t@t"]);
        git(dir.path(), &["config", "user.name", "t"]);
        dir
    }

    #[test]
    fn snapshots_preserve_index_and_diff_literal_paths_incrementally() {
        let dir = repo();
        let dir = dir.path();
        git(dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let base = git(dir, &["rev-parse", "HEAD"]).trim().to_owned();
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        fs::write(dir.join("*.txt"), "glob-looking name\n").unwrap();
        fs::write(dir.join(".gitignore"), "ignored.log\n").unwrap();
        fs::write(dir.join("ignored.log"), "noise\n").unwrap();
        let before = git(dir, &["status", "--porcelain"]);
        let first = snapshot_tree(dir).unwrap();
        assert_eq!(git(dir, &["status", "--porcelain"]), before);
        assert_eq!(git(dir, &["diff", "--cached", "--name-only"]), "");
        let mut diff = tree_diff(dir, &base, &first, 100_000, None).unwrap();
        diff.files.sort();
        assert_eq!(diff.files, ["*.txt", ".gitignore", "a.txt"]);
        assert!(!diff.diff.contains("noise"));
        let only = ["*.txt".to_owned()];
        let diff = tree_diff(dir, &base, &first, 100_000, Some(&only)).unwrap();
        assert!(diff.diff.contains("glob-looking name"));
        assert!(!diff.diff.contains("+one"));
        assert!(diff.stat.contains("a.txt"));
        assert_eq!(diff.files.len(), 3);
        fs::write(dir.join("a.txt"), "two\n").unwrap();
        let second = snapshot_tree(dir).unwrap();
        let diff = tree_diff(dir, &first, &second, 100_000, None).unwrap();
        assert_eq!(diff.files, ["a.txt"]);
        assert!(diff.diff.contains("-one\n+two"));
        let diff = tree_diff(dir, &base, &second, 10, None).unwrap();
        assert!(diff.truncated);
        assert_eq!(diff.diff.len(), 10);
        assert!(diff.total_chars > 10);
    }

    #[test]
    fn merge_preview_and_move_keep_conflicts_and_new_files_unstaged() {
        let dir = repo();
        let root = dir.path();
        let work = tempfile::tempdir().unwrap();
        let wt = work.path().join("wt");
        fs::write(root.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "base"]);
        let base = git(root, &["rev-parse", "HEAD"]).trim().to_owned();
        git(
            root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "agent/w",
                wt.to_str().unwrap(),
                &base,
            ],
        );
        fs::write(root.join("a.txt"), "ONE (main)\ntwo\nthree\n").unwrap();
        git(root, &["commit", "-q", "-am", "main moves"]);
        let main = git(root, &["rev-parse", "HEAD"]).trim().to_owned();
        fs::write(wt.join("a.txt"), "one\ntwo\nTHREE (worker)\n").unwrap();
        fs::write(wt.join("new.txt"), "new\n").unwrap();
        let preview = merge_preview(&wt, &base, &main, &snapshot_tree(&wt).unwrap())
            .unwrap()
            .unwrap();
        assert!(preview.clean);
        assert!(preview.conflicts.is_empty());
        fs::write(wt.join("a.txt"), "one (worker)\ntwo\nTHREE (worker)\n").unwrap();
        let preview = merge_preview(&wt, &base, &main, &snapshot_tree(&wt).unwrap())
            .unwrap()
            .unwrap();
        assert!(!preview.clean);
        assert_eq!(preview.conflicts, ["a.txt"]);
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]).trim(), base);
        assert_eq!(git(root, &["rev-parse", "HEAD"]).trim(), main);
        assert_eq!(
            move_changes_onto(&wt, &base, &main, Some("main")).unwrap(),
            ["a.txt"]
        );
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]).trim(), main);
        let text = fs::read_to_string(wt.join("a.txt")).unwrap();
        assert!(text.starts_with(
            "<<<<<<< main\nONE (main)\n=======\none (worker)\n>>>>>>> your changes\n"
        ));
        assert!(text.contains("THREE (worker)"));
        assert_eq!(fs::read_to_string(wt.join("new.txt")).unwrap(), "new\n");
        assert_eq!(git(&wt, &["diff", "--cached", "--name-only"]), "");
    }
    #[test]
    fn move_handles_conflicts_in_files_that_are_not_utf8() {
        let dir = repo();
        let root = dir.path();
        let work = tempfile::tempdir().unwrap();
        let wt = work.path().join("wt");
        // Latin-1 text (0xE9 is not valid UTF-8 on its own) and a binary file with NUL bytes.
        fs::write(root.join("latin1.txt"), b"caf\xe9\ntwo\n").unwrap();
        fs::write(root.join("image.bin"), b"\x00\x01base\xff").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "base"]);
        let base = git(root, &["rev-parse", "HEAD"]).trim().to_owned();
        git(
            root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "agent/w",
                wt.to_str().unwrap(),
                &base,
            ],
        );
        fs::write(root.join("latin1.txt"), b"caf\xe9 (main)\ntwo\n").unwrap();
        fs::write(root.join("image.bin"), b"\x00\x01main\xff").unwrap();
        git(root, &["commit", "-q", "-am", "main moves"]);
        let main = git(root, &["rev-parse", "HEAD"]).trim().to_owned();
        fs::write(wt.join("latin1.txt"), b"caf\xe9 (worker)\ntwo\n").unwrap();
        fs::write(wt.join("image.bin"), b"\x00\x01work\xff").unwrap();
        let mut conflicts = move_changes_onto(&wt, &base, &main, Some("main")).unwrap();
        conflicts.sort();
        assert_eq!(conflicts, ["image.bin", "latin1.txt"]);
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]).trim(), main);
        // Markers are relabelled and every other byte is kept as it was.
        assert_eq!(
            fs::read(wt.join("latin1.txt")).unwrap(),
            b"<<<<<<< main\ncaf\xe9 (main)\n=======\ncaf\xe9 (worker)\n>>>>>>> your changes\ntwo\n"
        );
        let image = fs::read(wt.join("image.bin")).unwrap();
        assert!(image == b"\x00\x01main\xff" || image == b"\x00\x01work\xff");
    }
    #[test]
    fn snapshots_preserve_staging_and_handle_a_missing_index() {
        let dir = repo();
        let dir = dir.path();
        fs::write(dir.join("a.txt"), "base\n").unwrap();
        assert!(commit_all(dir, "base").unwrap());
        fs::write(dir.join("a.txt"), "staged\n").unwrap();
        git(dir, &["add", "a.txt"]);
        fs::write(dir.join("a.txt"), "unstaged\n").unwrap();
        let index = fs::read(dir.join(".git/index")).unwrap();
        let staged = git(dir, &["diff", "--cached"]);
        snapshot_tree(dir).unwrap();
        assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
        assert_eq!(git(dir, &["diff", "--cached"]), staged);
        fs::remove_file(dir.join(".git/index")).unwrap();
        let tree = snapshot_tree(dir).unwrap();
        assert!(!dir.join(".git/index").exists());
        assert!(git(dir, &["show", &format!("{tree}:a.txt")]).contains("unstaged"));
    }

    #[test]
    fn worktree_branch_status_and_cleanup_helpers() {
        let dir = repo();
        let root = dir.path();
        assert!(!has_commits(root));
        assert!(head(root).is_err());
        assert_eq!(current_branch(root).as_deref(), Some("main"));
        fs::write(root.join("a.txt"), "base\n").unwrap();
        assert!(commit_all(root, "base").unwrap());
        assert!(!commit_all(root, "nothing").unwrap());
        assert!(has_commits(root));
        let base = head(root).unwrap();
        assert_eq!(rev_parse(root, "main").unwrap(), base);
        assert!(object_exists(root, &base));
        assert!(!object_exists(root, "missing"));
        assert_eq!(
            fs::canonicalize(git_root(root).unwrap()).unwrap(),
            fs::canonicalize(root).unwrap()
        );
        let exclude = root.join(".git/info/exclude");
        fs::write(&exclude, "existing").unwrap();
        exclude_locally(root, "ignored/").unwrap();
        exclude_locally(root, "ignored/").unwrap();
        assert_eq!(fs::read_to_string(exclude).unwrap(), "existing\nignored/\n");
        let other = tempfile::tempdir().unwrap();
        let wt = other.path().join("worker");
        add_worktree(root, &wt, "agent/w", &base).unwrap();
        assert!(branch_exists(root, "agent/w"));
        assert!(is_merged_into_head(root, "agent/w"));
        assert!(is_clean(&wt).unwrap());
        fs::write(wt.join("new.txt"), "new\n").unwrap();
        assert_eq!(uncommitted(&wt).unwrap(), ["?? new.txt"]);
        assert!(!is_clean(&wt).unwrap());
        assert!(commit_all(&wt, "worker").unwrap());
        assert!(!is_merged_into_head(root, "agent/w"));
        assert!(!delete_merged_branch(root, "agent/w"));
        let merged = merge_branch(root, "agent/w", "merge worker");
        assert!(merged.ok, "{}", merged.detail);
        assert!(is_merged_into_head(root, "agent/w"));
        reset_to(&wt, &head(root).unwrap()).unwrap();
        fs::write(wt.join("stray"), "stray").unwrap();
        fs::write(wt.join("a.txt"), "changed").unwrap();
        discard_changes(&wt, &base).unwrap();
        assert!(is_clean(&wt).unwrap());
        assert_eq!(head(&wt).unwrap(), base);
        remove_worktree(root, &wt);
        assert!(!wt.exists());
        assert!(delete_merged_branch(root, "agent/w"));
        assert!(!branch_exists(root, "agent/w"));
        assert!(uncommitted(other.path()).is_err());
        assert!(is_clean(other.path()).is_err());
    }

    #[test]
    fn conflicting_branch_merge_aborts_without_moving_head() {
        let dir = repo();
        let root = dir.path();
        fs::write(root.join("a.txt"), "base\n").unwrap();
        commit_all(root, "base").unwrap();
        let work = tempfile::tempdir().unwrap();
        let wt = work.path().join("wt");
        add_worktree(root, &wt, "agent/w", "HEAD").unwrap();
        fs::write(wt.join("a.txt"), "worker\n").unwrap();
        commit_all(&wt, "worker").unwrap();
        fs::write(root.join("a.txt"), "main\n").unwrap();
        commit_all(root, "main").unwrap();
        let before = head(root).unwrap();
        let result = merge_branch(root, "agent/w", "merge worker");
        assert!(!result.ok);
        assert!(result
            .detail
            .starts_with("Merge failed and was aborted.\nConflicting files:\na.txt\n"));
        assert_eq!(head(root).unwrap(), before);
        assert!(is_clean(root).unwrap());
        assert!(!root.join(".git/MERGE_HEAD").exists());
    }
}
